//! The commands on a live root. A cycle reads the rooms of the real app one
//! after another through the pinned helper, then pins and publishes what it
//! read. The loop repeats it.
use super::{Error, Health, Intent, Outcome, Pin, Progress, RelayAction, Room, Runtime, Schedule};
use crate::{
    Clock, RelayState, Result, Session, Target, dump, helper, messages, schedule::Claims, storage,
};
use std::{cell::Cell, collections::BTreeMap, path::Path, time::Duration};

/// How long a partly drawn room may take before its one other read.
const REDRAW: Duration = Duration::from_secs(2);
/// Kept free for what is added to a batch after its last room, which is the
/// time and a few short entries for each room.
const MARGIN: usize = 64 * 1024;
/// Between two turns of the loop. A due run waits at most this long, and the
/// reader calls a heartbeat stale after three minutes.
const TURN: Duration = Duration::from_secs(30);

/// Run a command on a live root with the real clock, helper and sleep. Any
/// other root is refused. Doctor, Once and Run start the pinned helper, and
/// Once and Run open rooms of the real app. Run goes on until its process
/// ends.
#[cfg(all(feature = "live", not(test)))]
pub fn run(root: &Path, action: RelayAction) -> Result<Health> {
    let clock = || {
        std::time::UNIX_EPOCH
            .elapsed()
            .map_err(|_| Error::Clock)?
            .as_millis()
            .try_into()
            .map_err(|_| Error::Clock)
    };
    // Nothing asks this loop to stop yet. Whatever ends the process leaves a
    // state that the next start goes on with.
    Collector::new(clock, helper::Cycle::start, std::thread::sleep).command(root, action, || false)
}

/// Whether an error ends the loop. The root is then damaged, or no longer
/// belongs to this relay. Any other error can pass, so it is reported and the
/// cycle is tried again.
fn ends(error: Error) -> bool {
    use Error::*;
    // There is no wildcard, so that a new error has to be placed here.
    match error {
        Storage | Conflict | Checkpoint | Marker | LiveRoot | Binding | BindingCorrupt
        | IdentityUnavailable | Isolation | NonCanonical | MissingDirectory | Incumbent => true,
        Invalid | Driver | Forbidden | OperatorToken | FileConfirmation | PublicationPending
        | StaleRevision | PortBusy | Listen | Helper | Permission | Protected | Screen
        | Selection | Busy | UnreadableMessage | MissingCapture | MessageIdentity | StaleDump
        | Expired | Clock | Paused | Exhausted | RetryLater | Registry | Recording | Blocked
        | Untrusted | Service | ServiceBinding | StartTimeout | BatchFull | PauseUnconfirmed => {
            false
        }
    }
}

impl Runtime {
    fn helper(&self) -> Result<&Pin> {
        let live = self.live.as_ref().and_then(|live| live.0.helper.as_ref());
        live.map(|pin| &pin.0).ok_or(Error::Helper)
    }
}

/// The world outside of a cycle, which the tests replace.
pub(super) struct Collector<C, S, W> {
    clock: C,
    start: S,
    wait: W,
    last: u64,
    /// When a pinned batch that could not be published is tried again. It is
    /// not saved, so a new start tries at once.
    retry: Claims,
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
    schedule: &'a Schedule,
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
            retry: Claims::default(),
            limit: storage::LIMIT as usize,
        }
    }

    pub(super) fn command(
        &mut self,
        root: &Path,
        action: RelayAction,
        stop: impl FnMut() -> bool,
    ) -> Result<Health> {
        use RelayAction::*;
        match action {
            // The panel works on a recording.
            Panel(_) => return Err(Error::LiveRoot),
            // It only looks, so it also works while a loop runs.
            Status => {
                let (_, mut state) = Session::look(root, true)?.load()?;
                state.presence();
                return Ok(state.health);
            }
            // The start of a helper asks it for its state and opens no room.
            // The lock keeps it apart from the helper of a loop. Nothing is
            // written, so a new root stays unbound.
            Doctor => {
                let session = Session::held(root)?;
                let (config, mut state) = load(&session)?;
                (self.start)(config.helper()?)?;
                state.presence();
                state.health.ready = true;
                return Ok(state.health);
            }
            Once | Run | Pause | Resume => {}
        }
        let (session, (config, mut state)) = Session::acquire_after(root, load)?;
        match action {
            Run => self.repeat(&config, &session, &mut state, stop),
            Once => self.cycle(&config, &session, &mut state, true),
            _ => {
                // Without any time, only a paused relay is known to wait. One
                // that is resumed is expected to run from now on.
                if action == Resume && state.latest(&config).is_none() {
                    state.last_tick_ms = self.now()?;
                }
                let setting = |state: &Progress| (state.claims.paused, state.paused_by_gate);
                let before = setting(&state);
                state
                    .set_pause(&config, &session, action == Pause, false)
                    .map_err(|error| match load(&session) {
                        // It is saved before the status file is written.
                        Ok((_, saved)) if setting(&saved) == before => error,
                        // Nobody can tell, but nothing was to change either.
                        Err(_) if before == (action == Pause, false) => error,
                        _ => Error::PauseUnconfirmed,
                    })?;
                Ok(state.health)
            }
        }
    }

    /// Hold the root until `stop`, with a heartbeat in every turn.
    fn repeat(
        &mut self,
        config: &Runtime,
        session: &Session,
        state: &mut Progress,
        mut stop: impl FnMut() -> bool,
    ) -> Result<Health> {
        while !stop() {
            // Only this loop writes the state. Damage to it, or another one in
            // its place, is evidence, so nothing is read or published then.
            session.check_progress()?;
            self.turn(config, session, state)?;
            (self.wait)(TURN);
        }
        Ok(state.health.clone())
    }

    /// One cycle, if it is due. An error that is returned ends the loop. That
    /// is also one that the heartbeat could not be written with.
    fn turn(&mut self, config: &Runtime, session: &Session, state: &mut Progress) -> Result<()> {
        let mut result = self.attended(config, session, state, false).map(drop);
        if let Err(reason) = result
            && reason != Error::Clock
            && !ends(reason)
        {
            result = self.refuse(config, session, state, reason);
        }
        if result != Err(Error::Clock) {
            return result;
        }
        // The state only moves on once the clock has caught up with it. A clock
        // that tells no usable time leaves the heartbeat to grow stale.
        let beat = self.clock.now_ms().and_then(|at| {
            crate::schedule::kst(at)?;
            // This can be the first time that the root knows. A run that comes
            // due before the next turn is owed since then.
            if at >= self.last {
                started(state, session, at)?;
            }
            state.beat(&config.schedule, session, at, Some(Error::Clock))
        });
        match beat {
            Err(Error::Clock) => Ok(()),
            result => result,
        }
    }

    /// Save why a cycle ended before it could say so itself.
    fn refuse(
        &mut self,
        config: &Runtime,
        session: &Session,
        state: &mut Progress,
        reason: Error,
    ) -> Result<()> {
        let at = self.now()?;
        let mut ended = state.clone();
        // A turn that was not due put no run off.
        let due = ended.claims.due(&config.schedule, at, false)?;
        ended.block(at, !due, reason)?;
        // A pinned batch keeps the claims, so its delay is counted apart.
        if ended.pending.is_some() && self.retry.available(at) {
            self.retry.blocked(at)?;
        }
        ended.heartbeat(config, at)?;
        ended.finish(session, &mut || Ok(()))?;
        *state = ended;
        Ok(())
    }

    /// The clock never goes back, neither here nor behind the saved state. A
    /// time without a date is none, so it must not become the last one.
    fn now(&mut self) -> Result<u64> {
        let now = self.clock.now_ms()?;
        crate::schedule::kst(now)?;
        if now < self.last {
            return Err(Error::Clock);
        }
        self.last = now;
        Ok(now)
    }

    /// One cycle that nothing else drives. `manual` ignores the schedule and a
    /// pause.
    fn cycle(
        &mut self,
        config: &Runtime,
        session: &Session,
        state: &mut Progress,
        manual: bool,
    ) -> Result<Health> {
        self.attended(config, session, state, manual)?
    }

    /// The outer error is one of the relay itself, such as its clock or its
    /// storage. It leaves nothing pinned. The inner one is the reason of a
    /// blocked cycle, which is saved after the rooms that it did read were
    /// published.
    fn attended(
        &mut self,
        config: &Runtime,
        session: &Session,
        state: &mut Progress,
        manual: bool,
    ) -> Result<Result<Health>> {
        let schedule = &config.schedule;
        let pinned = state.pending.as_ref().map_or(0, |intent| intent.at_ms);
        self.last = self.last.max(state.last_tick_ms).max(pinned);
        let start = self.now()?;
        state.admit(manual)?;
        // This comes before anything can be due, so that a run that is cut off
        // later is known to be owed.
        started(state, session, start)?;
        let waits = (state.claims.paused && !manual)
            || match state.pending {
                Some(_) => !manual && !self.retry.available(start),
                None => !state.claims.due(schedule, start, manual)?,
            };
        if waits {
            return state.idle(config, session, start).map(Ok);
        }
        // A pinned batch is complete. It needs no helper and waits for no slot.
        // Only the heartbeat is of now.
        if state.pending.is_some() {
            let mut recovered = state.clone();
            recovered.last_tick_ms = start;
            let result = self.publish(config, session, &mut recovered)?;
            *state = recovered;
            return Ok(result);
        }
        let pin = config.helper()?;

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
                    schedule,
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
            ended.heartbeat(config, at)?;
            ended.finish(session, &mut || Ok(()))?;
            *state = ended;
            return Ok(Err(reason));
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
        self.publish(config, session, state)
    }

    /// Nothing is read again, so no source can expire while this writes.
    fn publish(
        &mut self,
        config: &Runtime,
        session: &Session,
        state: &mut Progress,
    ) -> Result<Result<Health>> {
        let health = state.publish(config, session, &mut || Ok(()))?;
        self.retry = Claims::default();
        Ok(state.blocked.map_or(Ok(health), Err))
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
        // Each call can take long, and a cycle has many of them.
        let at = self.now()?;
        known.pinned.beat(known.schedule, known.session, at, None)?;
        let mut window = match cycle.open(&room.name) {
            Ok(window) => window,
            Err(reason) => return Ok(Err((reason, false))),
        };
        let at = self.now()?;
        known.pinned.beat(known.schedule, known.session, at, None)?;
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
        // An error of the relay's own bus says nothing about the room.
        let broken = Cell::new(None);
        let stored = |ids: &[String; 2]| {
            let found = known.session.stored_messages(&room.slug, ids);
            found.inspect_err(|error| broken.set(Some(*error)))
        };
        let foreign = dump::foreign(&target, &reading.dump);
        let converted = foreign.map_or_else(
            || {
                dump::convert(
                    &target,
                    &room.slug,
                    &reading.dump,
                    &mut dedupe,
                    &known.pinned.dates,
                    &stored,
                )
            },
            Err,
        );
        let closed = window.close();
        if let Some(error) = broken.get() {
            return Err(error);
        }
        // Only the close confirms that this was still the same window.
        if let Err(reason) = closed {
            return Ok(Err((reason, false)));
        }
        match converted {
            // Without the place of each item, a row can name another sender.
            Ok(_) if dump::unplaced(&reading.dump) => Ok(Err((Error::StaleDump, true))),
            Ok((at, scan)) => Ok(Ok(Read { at, dedupe, scan })),
            // Any part of a row can be drawn last, so no refused view of this
            // read is known to be final.
            Err(reason) => Ok(Err((reason, foreign.is_none()))),
        }
    }
}

/// Save when a new root was first started.
fn started(state: &mut Progress, session: &Session, at: u64) -> Result<()> {
    let mut begun = state.clone();
    if begun.claims.started(at) {
        begun.save(session, &mut || Ok(()))?;
        *state = begun;
    }
    Ok(())
}

/// The marker may have changed since the caller chose this reader.
fn load(session: &Session) -> Result<(Runtime, Progress)> {
    if !session.is_live() {
        return Err(Error::Marker);
    }
    session.watch_progress()?;
    session.opened()?.load()
}

#[cfg(test)]
#[path = "../tests/live.rs"]
mod tests;
