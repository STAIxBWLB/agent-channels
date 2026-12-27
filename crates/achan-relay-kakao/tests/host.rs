//! The real machine with a harmless tool and a copy of this test program.
use super::*;
use std::os::unix::fs::{PermissionsExt, symlink};

fn tool(dir: &Path, body: &str) -> Host {
    let path = dir.join("tool");
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    Host::open(&path).unwrap()
}

fn folder() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

#[test]
fn host_needs_the_exact_path_of_a_tool() {
    let (_dir, root) = folder();
    tool(&root, "exit 0");
    symlink(root.join("tool"), root.join("link")).unwrap();
    for path in [
        root.join("missing"),
        root.join("link"),
        root.clone(),
        "tool".into(),
    ] {
        assert_eq!(Host::open(&path).err(), Some(Error::Service));
    }
}

#[test]
fn host_reads_only_the_exit_code_within_its_limit() {
    let (_dir, root) = folder();
    let run = |body: &str, arg: &str, limit: u64| {
        let args = [OsStr::new(arg)];
        tool(&root, body).run(&args, Duration::from_millis(limit))
    };
    let long = 60_000;
    assert_eq!(run("exit \"$1\"", "0", long), Ok(0));
    assert_eq!(run("exit \"$1\"", "113", long), Ok(113));
    // One argument, with no shell in between and no environment.
    let exact = "test \"$#:$1:${HOME-none}\" = '1:a b;$(x):none'";
    assert_eq!(run(exact, "a b;$(x)", long), Ok(0));
    assert_eq!(run("kill -9 $$", "", long), Err(Error::Service));
    let start = Instant::now();
    let late = run("exec /bin/sleep 60", "", 200);
    assert_eq!(late, Err(Error::Service));
    assert!(start.elapsed() < Duration::from_secs(30));
    // It succeeded, but is seen only after the end.
    let ended = || {
        let mut child = Command::new(root.join("tool")).spawn().unwrap();
        child.wait().unwrap();
        child
    };
    tool(&root, "exit 0");
    let now = Instant::now();
    assert_eq!(code(ended(), now + Duration::from_secs(60)), Ok(0));
    assert_eq!(code(ended(), now), Err(Error::Service));
}

/// The first process of the system belongs to root, so reading it is refused.
#[test]
fn host_leaves_out_only_a_process_that_changed_its_user() {
    // SAFETY: takes nothing and always succeeds.
    let (uid, first) = (unsafe { libc::geteuid() }, 1);
    assert_ne!(uid, 0, "root may read every process");
    let mut child = Command::new("/bin/sleep").arg("60").spawn().unwrap();
    let mine = child.id() as i32;
    // It was listed for this user, and is root's when it is read.
    let changed = look(uid, vec![first, mine]);
    // It is still listed for the same user.
    let kept = look(0, vec![first]);
    child.kill().unwrap();
    child.wait().unwrap();
    let found: Vec<_> = changed.unwrap().iter().map(|p| p.pid).collect();
    assert_eq!(found, [mine]);
    assert_eq!(kept, Err(Error::Service));
}

#[test]
#[ignore = "the program that the next test starts"]
fn host_sleeper() {
    sleep(Duration::from_secs(60));
}

#[test]
fn host_finds_a_program_by_its_executable_until_it_ends() {
    let (_dir, root) = folder();
    let host = tool(&root, "exit 0");
    let program = root.join("synthetic-program");
    fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
    let copies = || {
        let found = host.processes().unwrap();
        found
            .into_iter()
            .filter(|process| process.path.as_deref() == Some(&*program))
            .collect::<Vec<_>>()
    };
    assert_eq!(copies(), []);
    let mut child = Command::new(&program)
        .args(["--ignored", "host_sleeper"])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    let mut found = copies();
    while found.is_empty() && Instant::now() < end {
        sleep(Duration::from_millis(20));
        found = copies();
    }
    let again = copies();
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found, again);
    assert_eq!(found[0].pid, child.id() as i32);
    // The command itself is never taken for a relay with the same program.
    let own = std::process::id() as i32;
    assert!(pids(host.uid()).unwrap().contains(&own));
    assert!(host.processes().unwrap().iter().all(|p| p.pid != own));
    assert!(found[0].start > 0 && b"synthetic-program".starts_with(&found[0].name));
    assert_eq!(copies(), []);
}
