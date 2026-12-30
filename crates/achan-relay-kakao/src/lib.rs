//! The Kakao relay: its replay, its live cycle and the takeover between relays.
//!
//! [`run`] and [`collect`] replay a finite, synthetic recording into a fixture
//! root. They start no helper and open no room.
//!
//! With the feature `live`, `run_live` runs the commands of a live root. It
//! starts the pinned screen helper that the settings name. It can open and read
//! the rooms managed there, once or in a loop that goes on until a termination
//! signal. While another process holds the root, `pause` and `resume` leave a
//! request for it. No released build has that feature. [`run`] stays what it is
//! with that feature, which another package of the same build can turn on.
//!
//! [`takeover`] and [`rollback`] stop both relay services through the given
//! [`ServiceManager`] and start the one that owns the bus afterwards. After a
//! failure both can stay stopped. [`collect`] needs a running new relay and
//! starts none. It stops both only when it finds that the takeover cannot be
//! trusted any more.
#![cfg(all(unix, any(test, feature = "fixture", feature = "live")))]

mod bus;
mod cycle;
mod driver;
#[cfg(any(test, feature = "live"))]
pub mod dump;
mod files;
#[cfg(any(test, feature = "live"))]
pub mod helper;
mod messages;
mod schedule;
mod session;
mod storage;

pub use bus::{RelayState, Snapshot};
pub use cycle::queue::{QueueStatus, dispatch, legacy_evidence};
#[cfg(test)]
#[path = "../tests/queue.rs"]
mod queue_tests;
#[cfg(target_os = "macos")]
pub use cycle::rollback::Host;
pub use cycle::rollback::{
    BoundManager, Export, FakeManager, Machine, Phase, Preview, Process, Role, ServiceManager,
    Status, collect, collect_noted, export, preview, preview_collection, rollback, takeover,
};
#[cfg(all(feature = "live", not(test)))]
pub use cycle::run_live;
pub use cycle::{Health, RelayAction, is_live, run};
pub use driver::{Driver, FakeDriver, Observation, Target};
pub use session::Session;

pub trait Clock {
    fn now_ms(&mut self) -> Result<u64>;
}

impl<F: FnMut() -> Result<u64>> Clock for F {
    fn now_ms(&mut self) -> Result<u64> {
        self()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Error {
    Invalid,
    Driver,
    Forbidden,
    OperatorToken,
    FileConfirmation,
    PublicationPending,
    StaleRevision,
    PortBusy,
    Listen,
    Helper,
    Permission,
    Protected,
    Screen,
    Selection,
    Isolation,
    Incumbent,
    Busy,
    Binding,
    Storage,
    Conflict,
    UnreadableMessage,
    MissingCapture,
    MessageIdentity,
    NonCanonical,
    MissingDirectory,
    Marker,
    LiveRoot,
    StaleDump,
    BindingCorrupt,
    IdentityUnavailable,
    Expired,
    Clock,
    Paused,
    Exhausted,
    RetryLater,
    Registry,
    Recording,
    Checkpoint,
    Blocked,
    Untrusted,
    Service,
    ServiceBinding,
    StartTimeout,
    PauseUnconfirmed,
    BatchFull,
    Request,
}

impl Error {
    fn diagnostic(self) -> (&'static str, &'static str) {
        use Error::*;
        match self {
            Invalid => (
                "invalid",
                "Invalid fixture data. Verify schema, timestamps and input limits.",
            ),
            Driver => (
                "driver",
                "No observation available. Check the recording for a fresh scan of each managed room.",
            ),
            PublicationPending => (
                "publication_pending",
                "Room changes blocked by unfinished publication. Recover the pinned batch with Once for manual work or Resume and Run for scheduled work, then refresh status and retry.",
            ),
            FileConfirmation => (
                "file_confirmation",
                "File confirmation pending. Reconcile held files before registering a room.",
            ),
            PortBusy => (
                "port_busy",
                "Panel port already in use. Start the panel again with another port from 1024 to 65535.",
            ),
            Listen => (
                "listen",
                "Panel could not listen on the loopback address. Check that 127.0.0.1 accepts local connections, then retry with another port.",
            ),
            StaleRevision => (
                "stale_revision",
                "Relay state changed. Refresh status before submitting another action.",
            ),
            OperatorToken => (
                "operator_token",
                "Missing or invalid operator token. Configure a synthetic fixture token before starting the panel.",
            ),
            Forbidden => (
                "forbidden",
                "Unsafe operation. Use observation-only fixtures with sending and mutations disabled.",
            ),
            Helper => (
                "helper",
                "Unverified helper response. Check the recorded protocol, version, digest and signature verdict. A live cycle needs the helper in the settings of its root, and it runs only on macOS.",
            ),
            Permission => (
                "permission",
                "Permission missing. Check the recorded Accessibility and Automation grants.",
            ),
            Protected => (
                "protected",
                "Protected dialog present. Wait for operator review and a fresh clear scan.",
            ),
            Screen => (
                "screen",
                "The app cannot be read. Unlock the screen, start the app and leave it in front, then wait for the next cycle.",
            ),
            Selection => (
                "selection",
                "Unverified selection. Check the scan, unique target, foreground window and focus.",
            ),
            Isolation => (
                "isolation",
                "Unsafe local path. Use private directories and regular files without links.",
            ),
            Incumbent => (
                "incumbent",
                "Existing relay detected. Verify exclusive ownership before retrying.",
            ),
            Busy => (
                "busy",
                "Another session holds a lock. Wait for it to finish. A live run holds it until its process is stopped.",
            ),
            Binding => (
                "binding",
                "Directory identity changed. Restore the original bound directories.",
            ),
            Storage => (
                "storage",
                "Local storage failed. Check space and permissions, then retry the same recording.",
            ),
            UnreadableMessage => (
                "unreadable_message",
                "Unreadable message destination. Restore a readable message file or move the obstruction aside before retrying.",
            ),
            MissingCapture => (
                "missing_capture",
                "Previously filed message is missing. Restore the original file at its destination and retry the pending batch.",
            ),
            MessageIdentity => (
                "message_identity",
                "Message identity mismatch. Verify the room, full ID and sent time, then restore the correct destination before retrying.",
            ),
            Conflict => (
                "conflict",
                "Conflicting evidence. Reconcile the original recording and published records.",
            ),
            NonCanonical => (
                "non_canonical",
                "Linked root path. Use the canonical physical path, including the resolved temporary directory.",
            ),
            MissingDirectory => (
                "missing_directory",
                "Missing fixture directory. Check the root, local and bus directories.",
            ),
            LiveRoot => (
                "marker",
                "This is a live relay root. This command of this build only works on a recording. Use an isolated fixture root for it and keep the live marker in place.",
            ),
            StaleDump => (
                "stale_dump",
                "Incomplete, ambiguous or unsupported transcript. Discard this read. For an incomplete table, check one fresh scan. Otherwise check the row format, labels and 100-message limit.",
            ),
            Marker => (
                "marker",
                "Invalid fixture marker. Verify the isolated relay fixture root and its version.",
            ),
            BindingCorrupt => (
                "binding_corrupt",
                "Damaged binding. Restore the original verified binding and directories.",
            ),
            IdentityUnavailable => (
                "identity_unavailable",
                "Directory identity unavailable. Check filesystem support for stable creation times.",
            ),
            Expired => (
                "expired",
                "Observation expired. Obtain a fresh scan and verify the target again.",
            ),
            Clock => (
                "clock",
                "Invalid clock sequence. Check the recorded ticks and observation times. On a live root, the system clock is behind the last recorded time. Correct the clock, or wait until it has caught up.",
            ),
            Paused => (
                "paused",
                "Scheduled batch pending. Resume and run to recover it before a manual cycle.",
            ),
            Exhausted => (
                "exhausted",
                "Recording exhausted. Supply a later synthetic tick.",
            ),
            RetryLater => (
                "retry_later",
                "Scheduled batch pending. Run to recover it before a manual cycle.",
            ),
            Registry => (
                "registry",
                "Invalid room selection. Check unique names, IDs, slugs and managed flags.",
            ),
            Recording => (
                "recording",
                "Missing or invalid runtime settings. Check the schema, the limits and the recorded ticks of a fixture root, or the pinned helper of a live root. A live root cannot be replayed.",
            ),
            Blocked => (
                "blocked",
                "Step refused. Run the same command without --apply, clear the blockers it lists, then retry.",
            ),
            Untrusted => (
                "untrusted",
                "Unverified service definition or program. Restore the verified file, or check its path and SHA-256 again.",
            ),
            Service => (
                "service_tool",
                "No clear answer from the service tool or the process table. Check the tool path and both services, then run the same command without --apply. If the phase is `held`, clear the reason and roll back. Otherwise repeat the command.",
            ),
            StartTimeout => (
                "start_timeout",
                "The service is loaded, but its program did not run in time. Check the conditions under which its definition starts the program. Then run the same command without --apply. In the phase `held`, clear the reason and roll back.",
            ),
            ServiceBinding => (
                "service_binding",
                "Unusable service binding. As the relay's own user and never as root, check its schema, the two service names, and an absolute path and SHA-256 for each of six different files. After a takeover, keep using its service names and paths.",
            ),
            PauseUnconfirmed => (
                "pause_unconfirmed",
                "The pause setting may already have changed, but the command did not finish. Check it with `status` before a restart. Then repeat the command, which names what is wrong.",
            ),
            BatchFull => (
                "batch_full",
                "Too much is new for one batch. The rooms read so far are published. The next cycle reads the other rooms, so let it run. If this repeats, check that the reader still accepts the bus: it refuses more than 8 MiB of messages in its window.",
            ),
            Request => (
                "request",
                "A pause or resume that waits for the relay cannot be read, so the relay does not go on. Run `pause` or `resume` again. It replaces the damaged request.",
            ),
            Checkpoint => (
                "checkpoint",
                "Invalid relay state. Restore the verified local checkpoint with its bus.",
            ),
        }
    }

    pub fn code(self) -> &'static str {
        self.diagnostic().0
    }
    pub fn advice(self) -> &'static str {
        self.diagnostic().1
    }
}
pub type Result<T> = std::result::Result<T, Error>;

impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Storage
    }
}

#[cfg(test)]
#[path = "../tests/compat.rs"]
mod compat;

#[cfg(test)]
#[path = "../tests/cycles.rs"]
mod cycles;
