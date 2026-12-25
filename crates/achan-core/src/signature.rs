//! Detached OpenSSH verification for distinct signing namespaces.
use crate::{request::RequestError, workspace::check_path};
use RequestError::{Configuration, Edited, Io, Unattributed, Unauthorized, VerifierUnavailable};
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
};
use tempfile::NamedTempFile;

pub(crate) fn regular(path: &Path, error: RequestError) -> Result<File, RequestError> {
    check_path(path).map_err(|_| error)?;
    let metadata = path.symlink_metadata().map_err(|_| error)?;
    if !metadata.is_file() {
        return Err(error);
    }
    let file = File::open(path).map_err(|_| error)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = file.metadata().map_err(|_| error)?;
        if opened.nlink() != 1 || opened.dev() != metadata.dev() || opened.ino() != metadata.ino() {
            return Err(error);
        }
    }
    Ok(file)
}

pub(crate) fn read_once(
    path: &Path,
    limit: u64,
    error: RequestError,
) -> Result<Vec<u8>, RequestError> {
    let bytes = read_bounded(path, limit, error)?;
    if bytes.is_empty() {
        return Err(error);
    }
    Ok(bytes)
}

fn read_bounded(path: &Path, limit: u64, error: RequestError) -> Result<Vec<u8>, RequestError> {
    let mut bytes = Vec::new();
    regular(path, error)?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| error)?;
    if bytes.len() as u64 > limit {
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

pub(crate) fn verify(
    namespace: &str,
    identity: &str,
    allowed_signers: &Path,
    signature: &Path,
    bytes: &[u8],
) -> Result<(), RequestError> {
    // OpenSSH takes a filename for -s. Both checks use this private snapshot,
    // never a second lookup of the user-supplied signature.
    let sig = read_once(signature, 64 * 1024, Unattributed)?;
    let _ = regular(allowed_signers, Configuration)?;
    verify_snapshot(namespace, identity, allowed_signers, None, &sig, bytes)
}

fn snapshot(data: &[u8]) -> Result<NamedTempFile, RequestError> {
    let mut file = NamedTempFile::new().map_err(|_| Io)?;
    file.write_all(data).map_err(|_| Io)?;
    Ok(file)
}

fn queue_keys(signers: &[u8]) -> Result<(), RequestError> {
    let mut human = None;
    let mut relay = None;
    for line in std::str::from_utf8(signers)
        .map_err(|_| Configuration)?
        .lines()
    {
        if line.chars().any(|c| c.is_control() && c != '\t') {
            return Err(Configuration);
        }
        let mut fields = line.split_ascii_whitespace();
        let slot = match fields.next() {
            Some("human") => &mut human,
            Some("relay") => &mut relay,
            _ => return Err(Configuration),
        };
        if fields.next() != Some("ssh-ed25519") {
            return Err(Configuration);
        }
        let key = fields.next().ok_or(Configuration)?;
        // The OpenSSH wire blob is the length-prefixed algorithm and a
        // length-prefixed 32-byte public key. Its 51 bytes encode uniquely
        // without padding. The first 19 bytes are fixed, including the two
        // high bits of Base64 character 26.
        if key.len() != 68
            || !key.starts_with("AAAAC3NzaC1lZDI1NTE5AAAAI")
            || !matches!(key.as_bytes()[25], b'A'..=b'P')
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
            || slot.replace(key).is_some()
        {
            return Err(Configuration);
        }
    }
    if human.is_none() || relay.is_none() || human == relay {
        return Err(Configuration);
    }
    Ok(())
}

/// Read the operator's queue trust files, or say that they are unusable.
pub(crate) fn queue_trust(
    allowed_signers: &Path,
    revoked: &Path,
) -> Result<(Vec<u8>, Vec<u8>), RequestError> {
    if allowed_signers == revoked {
        return Err(Configuration);
    }
    let signers = read_once(allowed_signers, 64 * 1024, Configuration)?;
    queue_keys(&signers)?;
    // Empty means no revocations. A missing or unreadable file never does.
    let revocations = read_bounded(revoked, 1024 * 1024, Configuration)?;
    Ok((signers, revocations))
}

fn queue_arguments(identity: &str, signature: &[u8]) -> Result<(), RequestError> {
    if !matches!(identity, "human" | "relay") {
        return Err(Configuration);
    }
    if signature.is_empty() || signature.len() > 64 * 1024 {
        return Err(Unattributed);
    }
    Ok(())
}

/// The checks of `verify_queue` for a diagnostic command, which writes no file.
/// OpenSSH reads the trust files in place, so a change to them during the check
/// yields no answer. Use `verify_queue` wherever the answer permits an action.
pub(crate) fn inspect_queue(
    namespace: &str,
    identity: &str,
    allowed_signers: &Path,
    revoked: &Path,
    signature: &[u8],
    bytes: &[u8],
) -> Result<(), RequestError> {
    queue_arguments(identity, signature)?;
    let trust = queue_trust(allowed_signers, revoked)?;
    let check = |deny: Option<&Path>| {
        verify_with(
            namespace,
            identity,
            allowed_signers,
            deny,
            Signature::Piped(signature),
            bytes,
        )
    };
    let mut verdict = check(Some(revoked));
    // OpenSSH reports a malformed text list like a revoked key. Such a list is
    // at fault when the signature passes without it and it never names the key.
    // ponytail: a malformed binary KRL still counts as a revocation. Check it
    // with `ssh-keygen -Q` if operators start to use KRL files.
    if verdict == Err(Unauthorized) && !trust.1.starts_with(b"SSHKRL\n\0") {
        let signers = String::from_utf8_lossy(&trust.0);
        let key = signers
            .lines()
            .map(|line| line.split_ascii_whitespace().collect::<Vec<_>>())
            .find(|fields| fields.first() == Some(&identity))
            .and_then(|fields| fields.get(2).copied())
            .ok_or(Configuration)?;
        if !String::from_utf8_lossy(&trust.1).contains(key) && check(None).is_ok() {
            verdict = Err(Configuration);
        }
    }
    if queue_trust(allowed_signers, revoked)? != trust {
        return Err(Io);
    }
    verdict
}

pub(crate) fn verify_queue(
    namespace: &str,
    identity: &str,
    allowed_signers: &Path,
    revoked: &Path,
    signature: &[u8],
    bytes: &[u8],
) -> Result<(), RequestError> {
    queue_arguments(identity, signature)?;
    let (signers, revocations) = queue_trust(allowed_signers, revoked)?;
    let trust = snapshot(&signers)?;
    let deny = snapshot(&revocations)?;
    verify_snapshot(
        namespace,
        identity,
        trust.path(),
        Some(deny.path()),
        signature,
        bytes,
    )
}

fn verify_snapshot(
    namespace: &str,
    identity: &str,
    allowed_signers: &Path,
    revoked: Option<&Path>,
    signature: &[u8],
    bytes: &[u8],
) -> Result<(), RequestError> {
    let copy = snapshot(signature)?;
    verify_with(
        namespace,
        identity,
        allowed_signers,
        revoked,
        Signature::Copied(copy.path()),
        bytes,
    )
}

#[derive(Clone, Copy)]
enum Signature<'a> {
    Copied(&'a Path),
    /// Handed to OpenSSH through a pipe on its unused standard output.
    Piped(&'a [u8]),
}

fn verify_with(
    namespace: &str,
    identity: &str,
    allowed_signers: &Path,
    revoked: Option<&Path>,
    signature: Signature<'_>,
    bytes: &[u8],
) -> Result<(), RequestError> {
    let pipe = Path::new("/dev/fd/1");
    if matches!(signature, Signature::Piped(_)) && !pipe.parent().is_some_and(Path::exists) {
        return Err(VerifierUnavailable);
    }
    let run = |mode: &str| -> Result<bool, RequestError> {
        let mut command = keygen();
        command.args(["-Y", mode, "-n", namespace, "-s"]);
        let feed = match signature {
            Signature::Copied(path) => {
                command.arg(path);
                None
            }
            Signature::Piped(data) => {
                let (reader, writer) = std::io::pipe().map_err(|_| Io)?;
                command.arg(pipe).stdout(reader);
                Some((writer, data))
            }
        };
        if mode == "verify" {
            command
                .arg("-f")
                .arg(allowed_signers)
                .arg("-I")
                .arg(identity);
            if let Some(path) = revoked {
                command.arg("-r").arg(path);
            }
        }
        let mut child = command
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|_| VerifierUnavailable)?;
        // Close our copy of the pipe's read end, then the write end, so that
        // neither side can wait for the other.
        drop(command);
        let fed = feed.is_none_or(|(mut writer, data)| writer.write_all(data).is_ok());
        let written = child.stdin.take().unwrap().write_all(bytes);
        let status = child.wait().map_err(|_| VerifierUnavailable)?;
        Ok(status.success() && fed && written.is_ok())
    };
    // Check support independently of the exit status for a particular file.
    let usage = keygen()
        .arg("-?")
        .stderr(Stdio::piped())
        .output()
        .map_err(|_| VerifierUnavailable)?;
    if !String::from_utf8_lossy(&usage.stderr).contains("-Y verify") {
        return Err(VerifierUnavailable);
    }
    if run("verify")? {
        return Ok(());
    }
    // A signature from a foreign key can be intact. This diagnostic
    // distinguishes it from a byte mismatch and can never grant access.
    if run("check-novalidate")? {
        Err(Unauthorized)
    } else {
        Err(Edited)
    }
}
