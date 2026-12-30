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

pub(crate) fn read_bounded(
    path: &Path,
    limit: u64,
    error: RequestError,
) -> Result<Vec<u8>, RequestError> {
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

fn keygen(namespace: &str) -> Command {
    // An external delivery approval must not use a caller-selected verifier.
    let mut command = if cfg!(unix) && namespace == crate::delivery::APPROVAL_NAMESPACE {
        let mut system = Command::new("/usr/bin/ssh-keygen");
        system.env_clear();
        system
    } else {
        Command::new("ssh-keygen")
    };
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
fn queue_trust(allowed_signers: &Path, revoked: &Path) -> Result<(Vec<u8>, Vec<u8>), RequestError> {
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

/// Whether OpenSSH can read piped input here. Windows has no `/dev/fd`, but an
/// ordinary directory can have that name. `parsed_revocations` finds a
/// `/dev/fd` that exists and does not work.
pub(crate) fn pipes() -> bool {
    cfg!(not(windows)) && Path::new("/dev/fd").exists()
}

/// Judge stored evidence for a diagnostic command. Every answer leaves through
/// the comparison at the end, because OpenSSH reads the trust files in place.
/// A change in the meantime is an `Io` error, whatever the judgment said.
pub(crate) fn with_queue_trust<T>(
    pipes: bool,
    allowed_signers: &Path,
    revoked: &Path,
    judge: impl FnOnce() -> Result<T, RequestError>,
) -> Result<T, RequestError> {
    if !pipes {
        return Err(VerifierUnavailable);
    }
    let trust = queue_trust(allowed_signers, revoked)?;
    let answer = parsed_revocations(revoked).and_then(|()| judge());
    if queue_trust(allowed_signers, revoked).ok() != Some(trust) {
        return Err(Io);
    }
    answer
}

/// Prove that OpenSSH can parse the revocation list. Its verdict on a real
/// signature cannot tell a malformed list from a revoked key.
fn parsed_revocations(revoked: &Path) -> Result<(), RequestError> {
    const NAMESPACE: &str = "achan-revocation-probe";
    // Signatures over no bytes by discarded keys, which no trust file names. A
    // malformed list refuses both. A valid list may name one of them.
    const PROBES: [(&[u8], &[u8]); 2] = [
        (
            b"probe ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIKfFiD/sSdwaaD3x3dQuPkbvJ9rLyVyv+rA0PL8DIXZh\n",
            b"-----BEGIN SSH SIGNATURE-----
U1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAgp8WIP+xJ3BpoPfHd1C4+Ru8n2s
vJXK/6sDQ8vwMhdmEAAAAWYWNoYW4tcmV2b2NhdGlvbi1wcm9iZQAAAAAAAAAGc2hhNTEy
AAAAUwAAAAtzc2gtZWQyNTUxOQAAAEBeY0lvaYvrghr/OCRh2VKmCqXPqW6wq9EMOnOgmo
kKSUqMMpEju6VTwg5wQkY5IShYU7aBfD078HIXKGkfnjcG
-----END SSH SIGNATURE-----
",
        ),
        (
            b"probe ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIDSbiEpOZBDRutMgOiKeT9izLczR6z+/5jzAEnNnex8X\n",
            b"-----BEGIN SSH SIGNATURE-----
U1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAgNJuISk5kENG60yA6Ip5P2LMtzN
HrP7/mPMASc2d7HxcAAAAWYWNoYW4tcmV2b2NhdGlvbi1wcm9iZQAAAAAAAAAGc2hhNTEy
AAAAUwAAAAtzc2gtZWQyNTUxOQAAAECBK+hvpJf5SVtNUcEsNbpG/QeJleCyjpfHuD6QvR
wsUpmWByc0sGwyJau9jYp5yIK2yCPYGkKqOnu9TlQGtQcD
-----END SSH SIGNATURE-----
",
        ),
    ];
    for (signer, signature) in PROBES {
        match verify_with(
            NAMESPACE,
            "probe",
            Input::Piped(signer),
            Some(revoked),
            Input::Piped(signature),
            b"",
        ) {
            Err(Unauthorized) => continue,
            // The signature failed on its own, before any list mattered.
            Err(Edited) => return Err(VerifierUnavailable),
            other => return other,
        }
    }
    Err(Configuration)
}

/// The checks of `verify_queue` for a diagnostic command, which writes no file.
/// Call it only inside `with_queue_trust`. Use `verify_queue` wherever the
/// answer permits an action.
pub(crate) fn inspect_queue(
    namespace: &str,
    identity: &str,
    allowed_signers: &Path,
    revoked: &Path,
    signature: &[u8],
    bytes: &[u8],
) -> Result<(), RequestError> {
    queue_arguments(identity, signature)?;
    verify_with(
        namespace,
        identity,
        Input::Stored(allowed_signers),
        Some(revoked),
        Input::Piped(signature),
        bytes,
    )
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
        Input::Stored(allowed_signers),
        revoked,
        Input::Stored(copy.path()),
        bytes,
    )
}

#[derive(Clone, Copy)]
enum Input<'a> {
    Stored(&'a Path),
    /// Handed to OpenSSH through a pipe on an unused output descriptor. Check
    /// `pipes` first.
    Piped(&'a [u8]),
}

fn verify_with(
    namespace: &str,
    identity: &str,
    allowed_signers: Input<'_>,
    revoked: Option<&Path>,
    signature: Input<'_>,
    bytes: &[u8],
) -> Result<(), RequestError> {
    let run = |mode: &str| -> Result<bool, RequestError> {
        let mut command = keygen(namespace);
        let mut feeds = Vec::new();
        command.args(["-Y", mode, "-n", namespace, "-s"]);
        match signature {
            Input::Stored(path) => {
                command.arg(path);
            }
            Input::Piped(data) => {
                let (reader, writer) = std::io::pipe().map_err(|_| Io)?;
                command.arg("/dev/fd/1").stdout(reader);
                feeds.push((writer, data));
            }
        }
        if mode == "verify" {
            command.arg("-f");
            match allowed_signers {
                Input::Stored(path) => {
                    command.arg(path);
                }
                Input::Piped(data) => {
                    let (reader, writer) = std::io::pipe().map_err(|_| Io)?;
                    command.arg("/dev/fd/2").stderr(reader);
                    feeds.push((writer, data));
                }
            }
            command.arg("-I").arg(identity);
            if let Some(path) = revoked {
                command.arg("-r").arg(path);
            }
        }
        let mut child = command
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|_| VerifierUnavailable)?;
        // Close our copies of the read ends, then each write end, so that
        // neither side can wait for the other.
        drop(command);
        let mut fed = true;
        for (mut writer, data) in feeds {
            fed &= writer.write_all(data).is_ok();
        }
        let written = child.stdin.take().unwrap().write_all(bytes);
        let status = child.wait().map_err(|_| VerifierUnavailable)?;
        // A verifier that a signal stopped refused nothing.
        if status.code().is_none() {
            return Err(VerifierUnavailable);
        }
        Ok(status.success() && fed && written.is_ok())
    };
    // Check support independently of the exit status for a particular file.
    let usage = keygen(namespace)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_pipe_support_comes_before_missing_trust_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (signers, revoked) = (root.join("signers"), root.join("revoked"));
        let judge = |pipes| with_queue_trust(pipes, &signers, &revoked, || Ok(()));
        assert_eq!(judge(false), Err(VerifierUnavailable));
        assert_eq!(judge(true), Err(Configuration));
    }
}
