//! Explicit, offline intake. Recording a signed request is the only effect.
use crate::{
    Workspace,
    import::sync_dir,
    workspace::{check_path, single},
};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::File,
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::NamedTempFile;

const NAMESPACE: &str = "achan-owner-request";
pub(crate) const LEDGER: &str = "owner-requests.jsonl";

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RequestError {
    Configuration,
    Location,
    Malformed,
    Forwarded,
    Edited,
    Future,
    Expired,
    Unattributed,
    Unauthorized,
    VerifierUnavailable,
    Duplicate,
    Ledger,
    Io,
}
use RequestError::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RequestPolicy {
    identity: String,
    pub allowed_signers: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerRequest {
    schema: String,
    id: String,
    identity: String,
    created_at: String,
    expires_at: String,
    forwarded: bool,
    edited: bool,
    content: String,
    fingerprint: String,
}

fn digest(value: &str) -> String {
    format!("sha256:{:x}", Sha256::digest(value.as_bytes()))
}

impl OwnerRequest {
    fn validate(&self, policy: &RequestPolicy) -> Result<(), RequestError> {
        if self.schema != "owner-request/v1"
            || self.id.trim().is_empty()
            || self.id != self.id.trim()
            || self.content.trim().is_empty()
        {
            return Err(Malformed);
        }
        if self.identity != policy.identity {
            return Err(Unauthorized);
        }
        if self.forwarded {
            return Err(Forwarded);
        }
        if self.edited || digest(&self.content) != self.fingerprint {
            return Err(Edited);
        }
        Ok(())
    }

    fn check_time(&self, now: DateTime<Utc>) -> Result<(), RequestError> {
        let created = DateTime::parse_from_rfc3339(&self.created_at).map_err(|_| Malformed)?;
        let expires = DateTime::parse_from_rfc3339(&self.expires_at).map_err(|_| Malformed)?;
        if expires <= created {
            return Err(Malformed);
        }
        if created > now + TimeDelta::seconds(30) {
            return Err(Future);
        }
        if expires <= now {
            return Err(Expired);
        }
        Ok(())
    }
}

fn regular(path: &Path, error: RequestError) -> Result<File, RequestError> {
    check_path(path).map_err(|_| error)?;
    let metadata = path.symlink_metadata().map_err(|_| error)?;
    if !metadata.is_file() {
        return Err(error);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(error);
        }
    }
    File::open(path).map_err(|_| error)
}

fn read_once(path: &Path, limit: u64, error: RequestError) -> Result<Vec<u8>, RequestError> {
    let mut bytes = Vec::new();
    regular(path, error)?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| error)?;
    if bytes.is_empty() || bytes.len() as u64 > limit {
        return Err(error);
    }
    Ok(bytes)
}

fn keygen() -> Command {
    let mut command = Command::new("ssh-keygen");
    command
        .env_remove("SSH_AUTH_SOCK")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn verify(policy: &RequestPolicy, signature: &Path, bytes: &[u8]) -> Result<(), RequestError> {
    // OpenSSH takes a filename for -s. Both checks use this private snapshot,
    // never a second lookup of the user-supplied signature.
    let sig = read_once(signature, 64 * 1024, Unattributed)?;
    let mut copy = NamedTempFile::new().map_err(|_| Io)?;
    copy.write_all(&sig).map_err(|_| Io)?;
    let _ = regular(&policy.allowed_signers, Configuration)?;
    let run = |mode: &str| -> Result<bool, RequestError> {
        let mut command = keygen();
        command
            .args(["-Y", mode, "-n", NAMESPACE, "-s"])
            .arg(copy.path());
        if mode == "verify" {
            command
                .arg("-f")
                .arg(&policy.allowed_signers)
                .arg("-I")
                .arg(&policy.identity);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|_| VerifierUnavailable)?;
        let written = child.stdin.take().unwrap().write_all(bytes);
        let status = child.wait().map_err(|_| VerifierUnavailable)?;
        Ok(status.success() && written.is_ok())
    };
    if run("verify")? {
        return Ok(());
    }
    // A failed verify can only lead to a refusal. Distinguish an older
    // ssh-keygen from a foreign key or a signature over different bytes.
    let usage = keygen()
        .arg("-?")
        .stderr(Stdio::piped())
        .output()
        .map_err(|_| VerifierUnavailable)?;
    if !String::from_utf8_lossy(&usage.stderr).contains("-Y verify") {
        return Err(VerifierUnavailable);
    }
    if run("check-novalidate")? {
        Err(Unauthorized)
    } else {
        Err(Edited)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplayEntry {
    id_hash: String,
    fingerprint: String,
    recorded_at: String,
}

fn valid_digest(hash: &str) -> bool {
    hash.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    })
}

fn history(path: &Path, id_hash: &str) -> Result<Vec<u8>, RequestError> {
    check_path(path).map_err(|_| Ledger)?;
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(Ledger),
        Ok(_) => {}
    }
    let mut bytes = Vec::new();
    regular(path, Ledger)?
        .read_to_end(&mut bytes)
        .map_err(|_| Ledger)?;
    let rows = bytes.strip_suffix(b"\n").ok_or(Ledger)?;
    let mut seen = HashSet::new();
    for line in rows.split(|&byte| byte == b'\n') {
        let row: ReplayEntry = serde_json::from_slice(line).map_err(|_| Ledger)?;
        if !valid_digest(&row.id_hash)
            || !valid_digest(&row.fingerprint)
            || DateTime::parse_from_rfc3339(&row.recorded_at).is_err()
            || !seen.insert(row.id_hash)
        {
            return Err(Ledger);
        }
    }
    if seen.contains(id_hash) {
        return Err(Duplicate);
    }
    Ok(bytes)
}

impl Workspace {
    /// Consume a signed ID once, regardless of filename or signing key rotation.
    /// No command, delivery, approval or automatic admission follows intake.
    pub fn intake_request(&self, name: &str) -> Result<(), RequestError> {
        let policy = self.owner_requests.as_ref().ok_or(Configuration)?;
        if policy.identity.is_empty()
            || !policy
                .identity
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"@._+-".contains(&c))
        {
            return Err(Configuration);
        }
        if !single(name) || !name.ends_with(".json") {
            return Err(Location);
        }
        let dir = self.root.join("requests");
        let bytes = read_once(&dir.join(name), 1024 * 1024, Location)?;
        let request: OwnerRequest = serde_json::from_slice(&bytes).map_err(|_| Malformed)?;
        request.validate(policy)?;
        verify(policy, &dir.join(format!("{name}.sig")), &bytes)?;
        request.check_time(Utc::now())?;

        let id_hash = digest(&request.id);
        let ledger = self.state.join(LEDGER);
        // A copied history may have no lock yet. Refuse a replay or damage
        // there without creating a lock, then always decide under the lock.
        if !self.state.join("achan.lock").try_exists().map_err(|_| Io)? {
            history(&ledger, &id_hash)?;
        }
        let _lock = self.lock().map_err(|_| Io)?;
        let previous = history(&ledger, &id_hash)?;
        let mut next = NamedTempFile::new_in(&self.state).map_err(|_| Io)?;
        next.write_all(&previous).map_err(|_| Io)?;
        let entry = ReplayEntry {
            id_hash,
            fingerprint: request.fingerprint.clone(),
            recorded_at: Utc::now().to_rfc3339(),
        };
        serde_json::to_writer(&mut next, &entry).map_err(|_| Io)?;
        next.write_all(b"\n").map_err(|_| Io)?;
        next.as_file().sync_all().map_err(|_| Io)?;
        request.check_time(Utc::now())?;
        next.persist(ledger).map_err(|_| Io)?;
        sync_dir(&self.state).map_err(|_| Io)
    }
}
