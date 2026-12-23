//! Opt-in executable bindings for one marked copy. A binding never grants an
//! operation. It only names the program that may serve an authorized one.
use super::{Provider, compare};
use crate::workspace::{check_path, single};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

pub const PROTOCOL: &str = "achan-transport/v1";
const TELEGRAM_HELPER: &str = "telegram-helper/v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Invalid,
    Unsafe,
    Unbound,
    Runtime,
    Digest,
}
type Result<T> = std::result::Result<T, Refusal>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bindings {
    schema: String,
    transports: Vec<Binding>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    provider: String,
    account: String,
    operations: BTreeSet<String>,
    enabled: bool,
    program: String,
    sha256: String,
    runtime: Runtime,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Runtime {
    // Only "fixture" exists. A live kind needs its own acceptance first.
    kind: String,
    os: String,
    arch: String,
    protocol: String,
    helper: Option<String>,
}

impl Runtime {
    fn supported(&self, provider: Provider) -> bool {
        let helper = (provider == Provider::Telegram).then_some(TELEGRAM_HELPER);
        cfg!(unix)
            && self.kind == "fixture"
            && self.os == env::consts::OS
            && self.arch == env::consts::ARCH
            && self.protocol == PROTOCOL
            && self.helper.as_deref() == helper
    }
}

/// A private snapshot of the verified bytes. Replacing the original after
/// the digest check cannot change what is launched.
#[derive(Debug)]
pub struct Program {
    dir: tempfile::TempDir,
}

impl Program {
    pub fn path(&self) -> PathBuf {
        self.dir.path().join("transport")
    }
}

fn load(path: &Path) -> Result<Option<Vec<u8>>> {
    check_path(path).map_err(|_| Refusal::Unsafe)?;
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Refusal::Unsafe),
        Ok(_) => {}
    }
    compare::read(path).map(Some).map_err(|e| match e {
        compare::Failure::InvalidPage => Refusal::Invalid,
        _ => Refusal::Unsafe,
    })
}

/// Resolve the only enabled binding for this exact provider, account and
/// operation. Nothing is launched here, and every refusal precedes a launch.
pub fn resolve(root: &Path, provider: &str, account: &str, operation: &str) -> Result<Program> {
    let bytes = load(&root.join("transports.json"))?.ok_or(Refusal::Unbound)?;
    let file: Bindings = serde_json::from_slice(&bytes).map_err(|_| Refusal::Invalid)?;
    if file.schema != "achan-transports/v1" || file.transports.len() > 64 {
        return Err(Refusal::Invalid);
    }
    let mut matches = file.transports.iter().filter(|b| {
        b.enabled
            && b.provider == provider
            && b.account == account
            && b.operations.contains(operation)
    });
    let binding = matches.next().ok_or(Refusal::Unbound)?;
    if matches.next().is_some() {
        return Err(Refusal::Invalid);
    }
    let provider = Provider::parse(provider).ok_or(Refusal::Invalid)?;
    if !binding.runtime.supported(provider) {
        return Err(Refusal::Runtime);
    }
    if !single(&binding.program) {
        return Err(Refusal::Unsafe);
    }
    let bytes = load(&root.join("transports").join(&binding.program))?.ok_or(Refusal::Unbound)?;
    if format!("{:x}", Sha256::digest(&bytes)) != binding.sha256 {
        return Err(Refusal::Digest);
    }
    snapshot(&bytes)
}

fn snapshot(bytes: &[u8]) -> Result<Program> {
    let dir = tempfile::tempdir().map_err(|_| Refusal::Unsafe)?;
    let program = Program { dir };
    fs::write(program.path(), bytes).map_err(|_| Refusal::Unsafe)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(program.path(), fs::Permissions::from_mode(0o500))
            .map_err(|_| Refusal::Unsafe)?;
    }
    Ok(program)
}
