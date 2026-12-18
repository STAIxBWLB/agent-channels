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
    let mut copy = NamedTempFile::new().map_err(|_| Io)?;
    copy.write_all(&sig).map_err(|_| Io)?;
    let _ = regular(allowed_signers, Configuration)?;
    let run = |mode: &str| -> Result<bool, RequestError> {
        let mut command = keygen();
        command
            .args(["-Y", mode, "-n", namespace, "-s"])
            .arg(copy.path());
        if mode == "verify" {
            command
                .arg("-f")
                .arg(allowed_signers)
                .arg("-I")
                .arg(identity);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|_| VerifierUnavailable)?;
        let written = child.stdin.take().unwrap().write_all(bytes);
        let status = child.wait().map_err(|_| VerifierUnavailable)?;
        Ok(status.success() && written.is_ok())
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
