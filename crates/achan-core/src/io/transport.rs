//! Opt-in executable bindings for one marked copy. A binding never grants an
//! operation. It only names the program that may serve an authorized one.
//! Bindings and programs belong to the local operator, beside the delivery
//! policy and outside the inbox and every request directory.
use super::{Effect, Provider, compare};
use crate::{
    RequestError,
    signature::read_once,
    workspace::{check_path, single},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::OsString,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::Duration,
};

pub const PROTOCOL: &str = "achan-transport/v1";
const LIMIT: u64 = 1024 * 1024;
const TELEGRAM_HELPER: &str = "telegram-helper/v1";
// An adapter that starts a real provider command. Read and import only.
const PROVIDER_COMMAND: &str = "provider-command";
const PROVIDER_SEND: &str = "provider-send";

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

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    provider: String,
    account: String,
    operation: String,
    enabled: bool,
    program: String,
    sha256: String,
    runtime: Runtime,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Runtime {
    // A provider-send binding is never usable by a fixture or a reader.
    kind: String,
    os: String,
    arch: String,
    protocol: String,
    helper: Option<String>,
}

impl Binding {
    fn supported_operation(&self) -> bool {
        if self.runtime.kind == PROVIDER_SEND {
            return Provider::parse(&self.provider).is_some_and(|p| p.outbound(&self.operation));
        }
        Provider::parse(&self.provider)
            .filter(|p| *p != Provider::Kakao)
            .and_then(|p| p.resolve(&self.operation))
            .is_some_and(|op| {
                op.name == self.operation
                    && match op.effect {
                        Effect::Read | Effect::Import => true,
                        Effect::Write | Effect::Send | Effect::Notify => {
                            self.runtime.kind != PROVIDER_COMMAND
                        }
                        _ => false,
                    }
            })
    }
}

impl Runtime {
    fn supported(&self, provider: Provider) -> bool {
        let helper = (provider == Provider::Telegram).then_some(TELEGRAM_HELPER);
        cfg!(unix)
            && matches!(
                self.kind.as_str(),
                "fixture" | PROVIDER_COMMAND | PROVIDER_SEND
            )
            && self.os == env::consts::OS
            && self.arch == env::consts::ARCH
            && self.protocol == PROTOCOL
            && self.helper.as_deref() == helper
    }

    /// The time allowed for one page and the complete environment.
    fn limits(&self) -> Result<(Duration, Vec<(&'static str, OsString)>)> {
        if self.kind == "fixture" {
            return Ok((Duration::from_secs(5), Vec::new()));
        }
        // The provider command finds its own credentials below HOME.
        let home = env::var_os("HOME")
            .filter(|home| Path::new(home).is_absolute())
            .ok_or(Refusal::Runtime)?;
        let env = vec![
            ("HOME", home),
            ("PATH", "/usr/bin:/bin:/usr/sbin:/sbin".into()),
            ("LC_ALL", "C".into()),
        ];
        Ok((Duration::from_secs(30), env))
    }
}

/// A private snapshot of the verified bytes. Replacing the original after
/// the digest check cannot change what is launched.
#[derive(Debug)]
pub struct Program {
    dir: tempfile::TempDir,
    identity: String,
    timeout: Duration,
    env: Vec<(&'static str, OsString)>,
}

impl Program {
    /// Digest of the complete binding row, including the program's SHA-256.
    pub fn identity(&self) -> &str {
        &self.identity
    }

    pub fn path(&self) -> PathBuf {
        self.dir.path().join("transport")
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Everything the program may see of the caller's environment.
    pub fn env(&self) -> &[(&'static str, OsString)] {
        &self.env
    }
}

fn present(path: &Path) -> Result<()> {
    check_path(path).map_err(|_| Refusal::Unsafe)?;
    match path.symlink_metadata() {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Err(Refusal::Unbound),
        Err(_) => Err(Refusal::Unsafe),
    }
}

// Process launch can hand a file the system refuses to start to /bin/sh.
// Every kind is therefore a plain sh script, checked by its whole first line.
const HEADER: &[u8] = b"#!/bin/sh\n";

/// Resolve the only enabled binding for this exact provider, account and
/// operation. Nothing is launched here, and every refusal precedes a launch.
pub fn resolve(root: &Path, provider: &str, account: &str, operation: &str) -> Result<Program> {
    select(root, provider, account, operation, false)
}

pub(crate) fn outbound(
    root: &Path,
    provider: &str,
    account: &str,
    operation: &str,
) -> Result<Program> {
    select(root, provider, account, operation, true)
}

fn select(
    root: &Path,
    provider: &str,
    account: &str,
    operation: &str,
    external: bool,
) -> Result<Program> {
    let operator = root.join("operator");
    let path = operator.join("transports.json");
    present(&path)?;
    let bytes = read_once(&path, LIMIT, RequestError::Io).map_err(|_| Refusal::Unsafe)?;
    let file: Bindings = serde_json::from_slice(&bytes).map_err(|_| Refusal::Invalid)?;
    let mut enabled = std::collections::BTreeSet::new();
    if file.schema != "achan-transports/v1"
        || file.transports.len() > 64
        || file.transports.iter().any(|row| {
            !row.supported_operation()
                || (row.enabled && !enabled.insert((&row.provider, &row.account, &row.operation)))
        })
    {
        return Err(Refusal::Invalid);
    }
    let binding = file
        .transports
        .iter()
        .find(|b| {
            b.enabled && b.provider == provider && b.account == account && b.operation == operation
        })
        .ok_or(Refusal::Unbound)?;
    let provider = Provider::parse(provider).ok_or(Refusal::Invalid)?;
    if (binding.runtime.kind == PROVIDER_SEND) != external || !binding.runtime.supported(provider) {
        return Err(Refusal::Runtime);
    }
    if !single(&binding.program) {
        return Err(Refusal::Unsafe);
    }
    let path = operator.join("transports").join(&binding.program);
    present(&path)?;
    let bytes = compare::read(&path).map_err(|_| Refusal::Unsafe)?;
    if format!("{:x}", Sha256::digest(&bytes)) != binding.sha256 {
        return Err(Refusal::Digest);
    }
    if !bytes.starts_with(HEADER) {
        return Err(Refusal::Runtime);
    }
    snapshot(&bytes, binding)
}

fn snapshot(bytes: &[u8], binding: &Binding) -> Result<Program> {
    let (timeout, env) = binding.runtime.limits()?;
    let mut dir = tempfile::Builder::new();
    // Private from the start, whatever the umask, so no other account can read
    // or replace the bytes between this write and the launch.
    #[cfg(unix)]
    dir.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let program = Program {
        dir: dir.tempdir().map_err(|_| Refusal::Unsafe)?,
        identity: compare::digest(binding),
        timeout,
        env,
    };
    fs::write(program.path(), bytes).map_err(|_| Refusal::Unsafe)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(program.path(), fs::Permissions::from_mode(0o500))
            .map_err(|_| Refusal::Unsafe)?;
    }
    Ok(program)
}
