//! The commands on a live root. A cycle reads the rooms of the real app one
//! after another through the pinned helper, then pins and publishes what it
//! read. The loop repeats it.
use super::{
    Error, Health, Intent, Outcome, Pin, Progress, REQUEST, RelayAction, Request, Room, Runtime,
    Schedule, TAKEN, ends, request,
};
use crate::{
    Clock, RelayState, Result, Session, Target, dump, helper, messages,
    schedule::Claims,
    session::{Lock, Opened},
    storage,
};
#[cfg(feature = "live")]
use signal_hook::flag;
use std::{cell::Cell, collections::BTreeMap, fs::File, io, path::Path, time::Duration};
#[cfg(feature = "live")]
use std::{
    cell::OnceCell,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

/// How long a partly drawn room may take before its one other read.
const REDRAW: Duration = Duration::from_secs(2);
/// Kept free for what is added to a batch after its last room, which is the
/// time and a few short entries for each room.
const MARGIN: usize = 64 * 1024;
/// Between two turns of the loop. A due run waits at most this long, and the
/// reader calls a heartbeat stale after three minutes.
const TURN: Duration = Duration::from_secs(30);
/// How long a sleeping loop may take to see a signal.
#[cfg(feature = "live")]
const LOOK: Duration = Duration::from_millis(250);

/// Run a command on a live root with the real clock, helper and sleep. Any
/// other root is refused. Doctor, Once and Run start the pinned helper, and
/// Once and Run open rooms of the real app. Run goes on until a signal asks
/// it to end. Such a signal asks the whole process, so a later Run ends at once
/// too. The process handles a signal itself only while a Run holds the root,
/// and then only the first one. Use one Run at a time in a process.
///
/// `None` means that another process holds the root, and that a pause or a
/// resume was only left for it as a request.
#[cfg(all(feature = "live", not(test)))]
pub fn run(root: &Path, action: RelayAction) -> Result<Option<Health>> {
    let clock = || {
        std::time::UNIX_EPOCH
            .elapsed()
            .map_err(|_| Error::Clock)?
            .as_millis()
            .try_into()
            .map_err(|_| Error::Clock)
    };
    until_signal(root, action, clock, helper::Cycle::start)
}

/// Run a command. A Run ends when a signal asks for it. Any other command is
/// short, and ends as every program does. So does a Run that is not admitted.
#[cfg(feature = "live")]
fn until_signal(
    root: &Path,
    action: RelayAction,
    clock: impl Clock,
    start: impl FnMut(&Pin, Stop) -> Result<Option<helper::Cycle>>,
) -> Result<Option<Health>> {
    let heard = OnceCell::new();
    // Without the handlers no signal could end the loop, so it does not begin.
    let ended = || match heard.get() {
        Some(Ok(signals)) => Listening::ended(signals),
        Some(Err(_)) => true,
        None => false,
    };
    // The loop asks this first when it holds the root.
    let mut stop = || {
        if action == RelayAction::Run {
            heard.get_or_init(listen);
        }
        ended()
    };
    let wait = |time| nap(time, &ended);
    let health = Collector::new(clock, start, wait).command(root, action, &mut stop);
    match heard.into_inner() {
        Some(Err(error)) => Err(error),
        _ => health,
    }
}

/// What the handlers share. Handlers add up, so every Run of a process uses
/// the same ones.
#[cfg(feature = "live")]
struct Signals {
    /// The next signal ends the process, as if nothing handled it. This holds
    /// unless a Run waits for its first signal.
    last: Arc<AtomicBool>,
    /// A signal came during a Run.
    ended: Arc<AtomicBool>,
}

#[cfg(feature = "live")]
static SIGNALS: LazyLock<Result<Signals>> = LazyLock::new(|| {
    let last = Arc::new(AtomicBool::new(true));
    let ended = Arc::<AtomicBool>::default();
    for &signal in signal_hook::consts::TERM_SIGNALS {
        // They run in this order, so the first signal of a Run finds `last`
        // unset. Until all of them are there, a signal ends the process.
        flag::register_conditional_default(signal, Arc::clone(&last))
            .and_then(|_| flag::register(signal, Arc::clone(&last)))
            .and_then(|_| flag::register(signal, Arc::clone(&ended)))
            .map_err(|_| Error::Storage)?;
    }
    Ok(Signals { last, ended })
});

/// While this lives, the first signal only asks the process to end.
// ponytail: one for all runs of a process. The end of one of two runs at a time
// makes the next signal end the other at once. Count them if that is needed.
#[cfg(feature = "live")]
struct Listening(&'static Signals);

#[cfg(feature = "live")]
fn listen() -> Result<Listening> {
    let signals = SIGNALS.as_ref().map_err(Clone::clone)?;
    // One that came during an earlier Run was the first.
    let ended = signals.ended.load(Ordering::SeqCst);
    signals.last.store(ended, Ordering::SeqCst);
    Ok(Listening(signals))
}

#[cfg(feature = "live")]
impl Listening {
    fn ended(&self) -> bool {
        self.0.ended.load(Ordering::SeqCst)
    }
}

#[cfg(feature = "live")]
impl Drop for Listening {
    fn drop(&mut self) {
        self.0.last.store(true, Ordering::SeqCst);
    }
}

/// Sleep, but not on after a signal.
#[cfg(feature = "live")]
fn nap(time: Duration, ended: &dyn Fn() -> bool) {
    let end = Instant::now() + time;
    while !ended() {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        std::thread::sleep(left.min(LOOK));
    }
}

impl Runtime {
    fn helper(&self) -> Result<&Pin> {
        let live = self.live.as_ref().and_then(|live| live.0.helper.as_ref());
        live.map(|pin| &pin.0).ok_or(Error::Helper)
    }

    /// Opening a room can mark its messages as read, so its owner has to agree.
    /// A room that only an override manages needs it as well.
    fn allowed(&self) -> Result<()> {
        let mut rooms = self.managed_rooms().into_iter();
        rooms
            .all(|room| room.read_allowed)
            .then_some(())
            .ok_or(Error::Registry)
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
    stop: Stop<'a>,
}

/// Whether the process was asked to end.
type Stop<'a> = &'a mut dyn FnMut() -> bool;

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
    S: FnMut(&Pin, Stop) -> Result<Option<helper::Cycle>>,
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
        stop: Stop,
    ) -> Result<Option<Health>> {
        use RelayAction::*;
        match action {
            // The panel works on a recording.
            Panel(_) => return Err(Error::LiveRoot),
            // It only looks, so it also works while a loop runs.
            Status => {
                let (_, mut state) = Session::look(root, true)?.load()?;
                state.presence();
                return Ok(Some(state.health));
            }
            // The start of a helper asks it for its state and opens no room.
            // The lock keeps it apart from the helper of a loop. Nothing is
            // written, so a new root stays unbound.
            Doctor => {
                let session = Session::held(root)?;
                let (config, mut state) = load(&session)?;
                (self.start)(config.helper()?, &mut || false)?;
                config.allowed()?;
                state.presence();
                state.health.ready = true;
                return Ok(Some(state.health));
            }
            Once | Run | Pause | Resume => {}
        }
        // One operator at a time. A gate holds this too while it changes the
        // owner, so nothing is left for the next one. The loop never takes it.
        let _turn = matches!(action, Pause | Resume)
            .then(|| Lock::acquire(Opened::at(root)?.root))
            .transpose()?;
        let held = Session::acquire_after(root, load);
        if held.as_ref().err() == Some(&Error::Busy) && matches!(action, Pause | Resume) {
            let dirs = Session::look(root, true)?;
            ask(&dirs.local, action == Pause, File::sync_all)?;
            return Ok(None);
        }
        let (session, (config, mut state)) = held?;
        let health = match action {
            Run => self.repeat(&config, &session, &mut state, stop)?,
            Once => {
                self.obey(&config, &session, &mut state)?;
                let result = self.attended(&config, &session, &mut state, true, stop);
                // Nothing more is saved in a damaged root.
                if let Err(error) = result
                    && ends(error)
                {
                    return Err(error);
                }
                self.obey(&config, &session, &mut state)?;
                result?.map(|_| state.health)?
            }
            _ => {
                let paused = action == Pause;
                let before = setting(&session, &state);
                self.replace(&config, &session, &mut state, paused)
                    .map_err(|error| match load(&session) {
                        // It is saved before the status file is written.
                        Ok((_, saved)) if setting(&session, &saved) == before => error,
                        // Nobody can tell, but nothing was to change either.
                        Err(_) if before == Some((paused, false)) => error,
                        _ => Error::PauseUnconfirmed,
                    })?;
                state.health
            }
        };
        Ok(Some(health))
    }

    /// Hold the root until `stop`, with a heartbeat in every turn.
    fn repeat(
        &mut self,
        config: &Runtime,
        session: &Session,
        state: &mut Progress,
        stop: Stop,
    ) -> Result<Health> {
        while !stop() {
            // Only this loop writes the state. Damage to it, or another one in
            // its place, is evidence, so nothing is read or published then.
            session.check_progress()?;
            self.turn(config, session, state, stop)?;
            (self.wait)(TURN);
        }
        // A new root that was stopped before its first turn has no state yet.
        state.presence();
        Ok(state.health.clone())
    }

    /// One cycle, if it is due. An error that is returned ends the loop. That
    /// is also one that the heartbeat could not be written with.
    fn turn(
        &mut self,
        config: &Runtime,
        session: &Session,
        state: &mut Progress,
        stop: Stop,
    ) -> Result<()> {
        // A pause that ended the cycle does not wait for the next turn.
        let mut result = self
            .obey(config, session, state)
            .and_then(|()| self.attended(config, session, state, false, stop))
            .and_then(|_| self.obey(config, session, state));
        if let Err(reason) = result
            && reason != Error::Clock
            && !ends(reason)
        {
            // What failed can last, and a request does not wait for its end.
            result = self
                .refuse(config, session, state, reason)
                .and_then(|()| self.obey(config, session, state));
        }
        if result != Err(Error::Clock) {
            return result;
        }
        // A request needs no clock, unless it has to tell the first time.
        match self.obey(config, session, state) {
            Ok(()) | Err(Error::Clock) => {}
            error => return error,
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

    /// Apply every request that waits. Each one is moved aside first, so a
    /// crash leaves it for the next start, and a newer one is never dropped
    /// with it.
    fn obey(&mut self, config: &Runtime, session: &Session, state: &mut Progress) -> Result<()> {
        let dir = &session.locks[0].0;
        loop {
            if storage::absent(dir, TAKEN) {
                if storage::absent(dir, REQUEST) {
                    return Ok(());
                }
                storage::rename(dir, REQUEST, TAKEN)?;
            }
            let paused = request(dir, TAKEN)?.ok_or(Error::Request)?;
            self.set(config, session, state, paused)?;
            storage::discard(dir, TAKEN)?;
        }
    }

    /// Pause or resume in place of every request that waits. Nobody else can
    /// leave one now, so each of them is older. The newest one stays until this
    /// choice waits too, so a crash never brings an older one back.
    fn replace(
        &mut self,
        config: &Runtime,
        session: &Session,
        state: &mut Progress,
        paused: bool,
    ) -> Result<()> {
        let dir = &session.locks[0].0;
        if !storage::absent(dir, REQUEST) {
            storage::rename(dir, REQUEST, TAKEN)?;
        }
        if storage::absent(dir, TAKEN) {
            return self.set(config, session, state, paused);
        }
        ask(dir, paused, File::sync_all)?;
        // It can be damaged, so it is not applied first.
        storage::discard(dir, TAKEN)?;
        self.obey(config, session, state)
    }

    /// Pause or resume. Without any time, only a paused relay is known to
    /// wait. One that is resumed is expected to run from now on.
    fn set(
        &mut self,
        config: &Runtime,
        session: &Session,
        state: &mut Progress,
        paused: bool,
    ) -> Result<()> {
        if !paused && state.latest(config).is_none() {
            state.last_tick_ms = self.now()?;
        }
        // The heartbeats of a cycle that ended early are not in the state.
        state.last_tick_ms = state.last_tick_ms.max(self.last);
        state.set_pause(config, session, paused, false)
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

    /// One cycle. `manual` ignores the schedule and a pause. A stop, or a pause
    /// that waits, ends it before the next room is opened.
    ///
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
        stop: Stop,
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
        config.allowed()?;
        let pin = config.helper()?;

        let mut pinned = state.clone();
        let mut next = pinned.draft(session)?;
        // The heartbeat above can take long. Nothing was read yet, so the slot
        // stays due.
        let Some(cycle) = self.begin(pin, session, stop)? else {
            let at = self.now()?;
            return state.idle(config, session, at).map(Ok);
        };
        let mut helper = Helper {
            pin,
            cycle,
            restarted: false,
            stop,
        };
        let (mut rooms, mut gaps) = (BTreeMap::new(), BTreeMap::new());
        let (mut messages, mut failed) = (Vec::new(), Vec::new());
        let (mut first, mut cut) = (None, false);
        for room in config.rooms_from(state.resume.as_deref()) {
            let slug = &room.slug;
            let outcome = if cut || helper.cycle.is_err() {
                Outcome::NotOpened
            } else {
                let known = Known {
                    session,
                    schedule,
                    pinned: &pinned,
                    next: &next,
                };
                match self.read(room, &mut helper, &known)? {
                    None => {
                        cut = true;
                        Outcome::NotOpened
                    }
                    Some(Ok(read)) => {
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
                    Some(Err(reason)) => {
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
        if cut && gaps.is_empty() {
            return state.idle(config, session, at).map(Ok);
        }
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
        } else if !cut {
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
            cut,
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
        let cut = state.pending.as_ref().is_some_and(|intent| intent.cut);
        let health = state.publish(config, session, &mut || Ok(()))?;
        self.retry = Claims::default();
        // What blocked an earlier cycle is no result of one that was cut.
        Ok(state.blocked.filter(|_| !cut).map_or(Ok(health), Err))
    }

    /// Start a helper. `None` means that the cycle was asked to end before the
    /// start or during it. A failure of that start is then no reason to block.
    fn begin(
        &mut self,
        pin: &Pin,
        session: &Session,
        stop: Stop,
    ) -> Result<Option<Result<helper::Cycle>>> {
        // The start only takes a yes or a no.
        let broken = Cell::new(None);
        let mut ended = || {
            stop()
                || halts(session).unwrap_or_else(|error| {
                    broken.set(Some(error));
                    true
                })
        };
        let started = (self.start)(pin, &mut ended);
        let ended = ended();
        if let Some(error) = broken.get() {
            return Err(error);
        }
        Ok(if ended { None } else { started.transpose() })
    }

    /// The outer error ends the cycle. The inner one is the failure of this
    /// room, and `helper` tells whether another can be opened. `None` means
    /// that the cycle was asked to end before this room gave any result.
    fn read(
        &mut self,
        room: &Room,
        helper: &mut Helper,
        known: &Known,
    ) -> Result<Option<Result<Read>>> {
        let mut reread = false;
        loop {
            let cycle = match &mut helper.cycle {
                Ok(cycle) => cycle,
                Err(reason) => return Ok(Some(Err(*reason))),
            };
            let Some(result) = self.attempt(room, cycle, known, helper.stop)? else {
                return Ok(None);
            };
            match (cycle.blocked(), result) {
                // Someone used the machine. Check everything again, once.
                (Some(_), _) if cycle.lost() && !helper.restarted => {
                    let Some(new) = self.begin(helper.pin, known.session, helper.stop)? else {
                        return Ok(None);
                    };
                    helper.restarted = true;
                    helper.cycle = new.map(|new| new.follow(cycle));
                }
                (Some(reason), _) => {
                    helper.cycle = Err(reason);
                    return Ok(Some(Err(reason)));
                }
                (None, Err((_, true))) if !reread => {
                    reread = true;
                    (self.wait)(REDRAW);
                }
                (None, result) => return Ok(Some(result.map_err(|(reason, _)| reason))),
            }
        }
    }

    /// The inner error also tells whether another read can help. `None` means
    /// that the cycle was asked to end before the room was opened, or before the
    /// call that then failed.
    fn attempt(
        &mut self,
        room: &Room,
        cycle: &mut helper::Cycle,
        known: &Known,
        stop: Stop,
    ) -> Result<Option<std::result::Result<Read, (Error, bool)>>> {
        // Each call can take long, and a cycle has many of them.
        let at = self.now()?;
        known.pinned.beat(known.schedule, known.session, at, None)?;
        // Right before the room opens. The heartbeat can take long too.
        if stop() || halts(known.session)? {
            return Ok(None);
        }
        let mut window = match cycle.open(&room.name) {
            Ok(window) => window,
            Err(reason) => return Ok(Some(Err((reason, false)))),
        };
        let at = self.now()?;
        known.pinned.beat(known.schedule, known.session, at, None)?;
        let mut asked = || -> Result<bool> { Ok(stop() || halts(known.session)?) };
        let ended = asked()?;
        let reading = match window.read() {
            Ok(reading) => reading,
            Err(_) if ended => return Ok(None),
            Err(reason) => return Ok(Some(Err((reason, false)))),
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
        let late = ended || asked()?;
        let closed = window.close();
        if let Some(error) = broken.get() {
            return Err(error);
        }
        // Only the close confirms that this was still the same window.
        if let Err(reason) = closed {
            return Ok((!late).then_some(Err((reason, false))));
        }
        let result = match converted {
            // Without the place of each item, a row can name another sender.
            Ok(_) if dump::unplaced(&reading.dump) => Err((Error::StaleDump, true)),
            Ok((at, scan)) => Ok(Read { at, dedupe, scan }),
            // Any part of a row can be drawn last, so no refused view of this
            // read is known to be final.
            Err(reason) => Err((reason, foreign.is_none())),
        };
        Ok((result.is_ok() || !ended).then_some(result))
    }
}

/// Whether a request waits that ends a cycle. One that cannot be read does so
/// too, and is then refused by `obey`. Any other error is one of the root.
fn halts(session: &Session) -> Result<bool> {
    match request(&session.locks[0].0, REQUEST) {
        Err(Error::Request) => Ok(true),
        asked => Ok(asked? == Some(true)),
    }
}

/// The setting that the next start works with, and whether a gate made it. A
/// request that waits decides it. `None` means that one cannot be read.
fn setting(session: &Session, state: &Progress) -> Option<(bool, bool)> {
    for name in [REQUEST, TAKEN] {
        match request(&session.locks[0].0, name) {
            Ok(None) => {}
            Ok(Some(paused)) => return Some((paused, false)),
            Err(_) => return None,
        }
    }
    Some((state.claims.paused, state.paused_by_gate))
}

/// Leave a request. Once it has its name the holder can apply it, so a failure
/// after that does not say that nothing changed.
fn ask(dir: &File, paused: bool, sync: impl Fn(&File) -> io::Result<()>) -> Result<()> {
    let request = storage::encode(&Request { paused })?;
    storage::put(dir, REQUEST, &request, false)?;
    sync(dir).map_err(|_| Error::PauseUnconfirmed)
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
