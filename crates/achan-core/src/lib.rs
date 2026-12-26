//! Local intake only. Errors intentionally carry no paths, payloads or parser text.
//! One exception: `Error::Terminal` names an item directory, relative to the
//! inbox. Remove it before writing that error where no path may appear.
mod classify;
mod codec;
pub mod delivery;
mod import;
pub mod io;
mod request;
mod signature;
mod workspace;

pub use classify::{ClassifyCounts, ClassifyError, ClassifyReport, LabelCounts};
pub use codec::{Ledger, Log, Manifest};
pub use import::{Drop, Outcome};
pub use request::{RequestError, RequestStatus};
pub use workspace::{PendingDiagnostics, Report, Workspace};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Config,
    MissingWorkspaceConfig,
    NonAsciiPath(&'static str),
    DropPath {
        channel: String,
        index: usize,
        rule: &'static str,
    },
    DropPathIo {
        channel: String,
        index: usize,
    },
    Manifest,
    /// A terminal item that blocks every import. The path is relative to the inbox.
    Terminal {
        path: String,
        rule: &'static str,
    },
    Receipt,
    Cursor,
    Input,
    Channel,
    MissingReceipt,
    MissingManifest,
    AmbiguousIdentity,
    SourceChanged,
    Conflict,
    Io,
}

impl Error {
    /// Distinguish a missing workspace root or config file from other I/O failures.
    pub fn workspace_access(error: std::io::Error) -> Self {
        match error.kind() {
            std::io::ErrorKind::NotFound => Self::MissingWorkspaceConfig,
            _ => Self::Io,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Io
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// The default temporary directory of macOS lies behind a link, and the code
/// under test refuses links.
#[cfg(test)]
pub(crate) fn linkless_tempdir() -> tempfile::TempDir {
    let real = std::env::temp_dir().canonicalize().unwrap();
    tempfile::tempdir_in(real).unwrap()
}
