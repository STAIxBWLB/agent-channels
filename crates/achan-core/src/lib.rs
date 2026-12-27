//! Local intake only. Errors intentionally carry no paths, payloads or parser text.
//! One exception: `Error::Terminal` names an item directory, relative to the
//! inbox. Remove it before writing that error where no path may appear.
mod classify;
mod codec;
pub mod delivery;
mod import;
pub mod io;
mod item;
mod request;
mod scan;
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

impl Workspace {
    /// A rehearsal marker is a scope guard only. Approval stays with the person.
    pub(crate) fn require_synthetic(&self) -> Result<()> {
        use sha2::{Digest, Sha256};
        let read = |name: &str, limit| {
            signature::read_once(&self.base.join(name), limit, RequestError::Io)
                .map_err(|_| Error::Config)
        };
        let expected = b"synthetic-v1\n";
        if read(".achan-filing", expected.len() as u64)? != expected
            || format!(
                "{:x}",
                Sha256::digest(read("workspace.config.yaml", 8 * 1024 * 1024)?)
            ) != self.config_digest
        {
            return Err(Error::Config);
        }
        Ok(())
    }

    pub fn item_list(
        &self,
        channel: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<serde_json::Value> {
        if channel.is_some_and(|key| !self.channels.contains_key(key)) {
            return Err(Error::Channel);
        }
        if !(1..=200).contains(&limit) {
            return Err(Error::Input);
        }
        let (_, _, mut items) = self.checked_records(|| {})?;
        items.retain(|item| channel.is_none_or(|key| item.field("channel") == key));
        items.sort_unstable_by(|a, b| a.field("id").cmp(b.field("id")));
        let rows: Vec<_> = items
            .iter()
            .skip(offset)
            .take(limit)
            .map(|item| serde_json::json!({"id":item.field("id"),"channel":item.field("channel")}))
            .collect();
        let end = offset.saturating_add(rows.len());
        Ok(
            serde_json::json!({"items":rows,"total":items.len(),"truncated":end<items.len(),
            "next_offset":(end<items.len()).then_some(end)}),
        )
    }
}
