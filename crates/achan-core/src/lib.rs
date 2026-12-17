//! Local intake only. Errors intentionally carry no paths, payloads or parser text.
mod codec;
mod import;
mod request;
mod workspace;

pub use codec::{Ledger, Log, Manifest};
pub use import::{Drop, Outcome};
pub use request::{RequestError, RequestStatus};
pub use workspace::{Report, Workspace};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Config,
    NonAsciiPath(&'static str),
    DropPath {
        channel: String,
        index: usize,
        rule: &'static str,
    },
    Manifest,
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

impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Io
    }
}

pub type Result<T> = std::result::Result<T, Error>;
