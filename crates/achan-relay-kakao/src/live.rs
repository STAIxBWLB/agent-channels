//! One cycle over the real app. It reads the rooms one after another through
//! the pinned helper, then pins and publishes what it read. No command uses it.
use super::{Error, Health, Intent, Outcome, Pin, Progress, Room, Runtime};
use crate::{Clock, RelayState, Result, Session, Target, dump, helper, messages, storage};
use std::{collections::BTreeMap, time::Duration};

/// How long a partly drawn room may take before its one other read.
const REDRAW: Duration = Duration::from_secs(2);
/// Kept free for what is added to a batch after its last room, which is the
/// time and a few short entries for each room.
const MARGIN: usize = 64 * 1024;

/// Run one cycle that nothing else drives. `manual` ignores the schedule and
/// a pause.
#[cfg(any(test, feature = "live"))]
pub fn live(root: &std::path::Path, manual: bool) -> Result<Health> {
    let (session, (config, mut state)) = Session::acquire_after(root, |session| {
        let (config, state) = session.opened()?.load()?;
        if !config.is_live() {
            return Err(Error::Marker);
        }
        Ok((config, state))
    })?;
    let clock = || {
        std::time::UNIX_EPOCH
            .elapsed()
            .map_err(|_| Error::Clock)?
            .as_millis()
            .try_into()
            .map_err(|_| Error::Clock)
    };
    Collector::new(clock, helper::Cycle::start, std::thread::sleep)
        .cycle(&config, &session, &mut state, manual)
}

/// The world outside of a cycle, which the tests replace.
pub(super) struct Collector<C, S, W> {
    clock: C,
    start: S,
    wait: W,
    last: u64,
    /// The most bytes that one saved state may have.
    limit: usize,
}

/// One room whose window was confirmed again after its dump.
struct Read {
    at: u64,
    dedupe: RelayState,
    scan: messages::Scan,
}

/// The helper of a cycle, or why no other room may be opened.
struct Helper<'a> {
    pin: &'a Pin,
    cycle: Result<helper::Cycle>,
    restarted: bool,
}

/// What a read is compared with.
struct Known<'a> {
    session: &'a Session,
    pinned: &'a Progress,
    next: &'a Progress,
}

impl<C, S, W> Collector<C, S, W>
where
    C: Clock,
    S: FnMut(&Pin) -> Result<helper::Cycle>,
    W: FnMut(Duration),
{
    pub(super) fn new(clock: C, start: S, wait: W) -> Self {
        Self {
            clock,
            start,
            wait,
            last: 0,
            limit: storage::LIMIT as usize,
        }
    }

    /// The clock never goes back, neither here nor behind the saved state.
    fn now(&mut self) -> Result<u64> {
        let now = self.clock.now_ms()?;
        if now < self.last {
            return Err(Error::Clock);
        }
        self.last = now;
        Ok(now)
    }

    /// An error of the relay itself, such as its clock or its storage, leaves
    /// nothing pinned. A blocked cycle returns its reason after it published
    /// the rooms that it did read.
    pub(super) fn cycle(
        &mut self,
        config: &Runtime,
        session: &Session,
        state: &mut Progress,
        manual: bool,
    ) -> Result<Health> {
        let schedule = &config.schedule;
        self.last = self.last.max(state.last_tick_ms);
        let start = self.now()?;
        state.admit(manual)?;
        // This comes before anything can be due, so that a run that is cut off
        // later is known to be owed.
        let mut begun = state.clone();
        if begun.claims.started(start) {
            begun.save(session, &mut || Ok(()))?;
            *state = begun;
        }
        let paused = state.claims.paused && !manual;
        if paused || (state.pending.is_none() && !state.claims.due(schedule, start, manual)?) {
            return state.idle(schedule, session, start);
        }
        // A pinned batch is complete. It needs no helper and waits for no slot.
        if state.pending.is_some() {
            return publish(config, session, state);
        }
        let pin = &config
            .live
            .as_ref()
            .and_then(|live| live.0.helper.as_ref())
            .ok_or(Error::Helper)?
            .0;

        let mut pinned = state.clone();
        let mut next = pinned.draft(session)?;
        let mut helper = Helper {
            pin,
            cycle: (self.start)(pin),
            restarted: false,
        };
        let (mut rooms, mut gaps) = (BTreeMap::new(), BTreeMap::new());
        let (mut messages, mut failed) = (Vec::new(), Vec::new());
        let mut first = None;
        for room in config.rooms_from(state.resume.as_deref()) {
            let slug = &room.slug;
            let outcome = if helper.cycle.is_err() {
                Outcome::NotOpened
            } else {
                let known = Known {
                    session,
                    pinned: &pinned,
                    next: &next,
                };
                match self.read(room, &mut helper, &known)? {
                    Ok(read) => {
                        let (mut base, mut draft) = (pinned.clone(), next.clone());
                        let (kept, gap) = (messages.len(), read.scan.gap);
                        draft.dedupe = read.dedupe;
                        base.collect(&mut draft, session, room, read.scan, &mut messages)?;
                        let size = serde_json::to_vec(&(&base, &draft, &messages))
                            .map_err(|_| Error::Storage)?
                            .len();
                        if size + MARGIN > self.limit {
                            // One room always fits: a dump has at most 1 MiB,
                            // and the state of 32 rooms at most 3 MiB. So this
                            // one is read again after the messages before it
                            // are published.
                            messages.truncate(kept);
                            helper.cycle = Err(Error::BatchFull);
                            next.resume = Some(slug.clone());
                            failed.push(slug.clone());
                            Outcome::Failed
                        } else {
                            (pinned, next) = (base, draft);
                            gaps.insert(slug.clone(), gap);
                            Outcome::Read(read.at)
                        }
                    }
                    Err(reason) => {
                        first.get_or_insert(reason);
                        failed.push(slug.clone());
                        Outcome::Failed
                    }
                }
            };
            rooms.insert(slug.clone(), outcome);
        }

        let blocked = helper.cycle.err();
        let at = self.now()?;
        // The claim and the failures count for the entry that had passed when
        // the cycle began.
        let observed = |slug: &str| rooms.get(slug) != Some(&Outcome::NotOpened);
        if gaps.is_empty() {
            let reason = blocked.or(first).ok_or(Error::Checkpoint)?;
            let mut ended = state.clone();
            ended.block(at, manual, reason)?;
            ended.update_failures(config, start, observed, &failed)?;
            ended.heartbeat(schedule, at)?;
            ended.finish(session, &mut || Ok(()))?;
            *state = ended;
            return Err(reason);
        }
        if let Some(reason) = blocked {
            next.block(at, manual, reason)?;
        } else {
            next.claims.claim(schedule, start, manual)?;
            next.health.ready = true;
            next.blocked = None;
            next.resume = None;
        }
        next.update_failures(config, start, observed, &failed)?;
        next.seal(config, at, &gaps)?;
        let intent = Intent {
            at_ms: at,
            start_ms: Some(start),
            manual,
            gaps,
            messages,
            files: BTreeMap::new(),
            rooms,
            next: Box::new(next),
        };
        intent.validate(config, &pinned)?;
        pinned.pending = Some(intent);
        pinned.health.pending = true;
        pinned.save(session, &mut || Ok(()))?;
        *state = pinned;
        publish(config, session, state)
    }

    /// The outer error ends the cycle. The inner one is the failure of this
    /// room, and `helper` tells whether another can be opened.
    fn read(&mut self, room: &Room, helper: &mut Helper, known: &Known) -> Result<Result<Read>> {
        let mut reread = false;
        loop {
            let cycle = match &mut helper.cycle {
                Ok(cycle) => cycle,
                Err(reason) => return Ok(Err(*reason)),
            };
            let result = self.attempt(room, cycle, known)?;
            match (cycle.blocked(), result) {
                // Someone used the machine. Check everything again, once.
                (Some(_), _) if cycle.lost() && !helper.restarted => {
                    helper.restarted = true;
                    helper.cycle = (self.start)(helper.pin).map(|new| new.follow(cycle));
                }
                (Some(reason), _) => {
                    helper.cycle = Err(reason);
                    return Ok(Err(reason));
                }
                (None, Err((_, true))) if !reread => {
                    reread = true;
                    (self.wait)(REDRAW);
                }
                (None, result) => return Ok(result.map_err(|(reason, _)| reason)),
            }
        }
    }

    /// The inner error also tells whether another read can help.
    fn attempt(
        &mut self,
        room: &Room,
        cycle: &mut helper::Cycle,
        known: &Known,
    ) -> Result<std::result::Result<Read, (Error, bool)>> {
        let mut window = match cycle.open(&room.name) {
            Ok(window) => window,
            Err(reason) => return Ok(Err((reason, false))),
        };
        let reading = match window.read() {
            Ok(reading) => reading,
            Err(reason) => return Ok(Err((reason, false))),
        };
        let target = Target {
            title: room.name.clone(),
            id: room.chat_id.clone(),
            window_id: reading.window_id,
            scan_id: reading.scan_id,
            now_ms: self.now()?,
        };
        // A room that fails later must not change what is known.
        let mut dedupe = known.next.dedupe.clone();
        let foreign = dump::foreign(&target, &reading.dump);
        let converted = foreign.map_or_else(
            || {
                dump::convert(
                    &target,
                    &room.slug,
                    &reading.dump,
                    &mut dedupe,
                    &known.pinned.dates,
                    &|ids| known.session.stored_messages(&room.slug, ids),
                )
            },
            Err,
        );
        // Only the close confirms that this was still the same window.
        if let Err(reason) = window.close() {
            return Ok(Err((reason, false)));
        }
        match converted {
            // Without the place of each item, a row can name another sender.
            Ok(_) if dump::unplaced(&reading.dump) => Ok(Err((Error::StaleDump, true))),
            Ok((at, scan)) => Ok(Ok(Read { at, dedupe, scan })),
            // The relay could not read its own bus.
            Err(error @ (Error::Busy | Error::Storage)) => Err(error),
            // Any part of a row can be drawn last, so no refused view of this
            // read is known to be final.
            Err(reason) => Ok(Err((reason, foreign.is_none()))),
        }
    }
}

/// Nothing is read again, so no source can expire while this writes.
fn publish(config: &Runtime, session: &Session, state: &mut Progress) -> Result<Health> {
    let health = state.publish(config, session, &mut || Ok(()))?;
    state.blocked.map_or(Ok(health), Err)
}

#[cfg(test)]
#[path = "../tests/live.rs"]
mod tests;
