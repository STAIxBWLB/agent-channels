//! The real calls against a fake helper program. Nothing here is evidence
//! about a device, a permission or the signature of a real helper.
use super::*;
use sha2::{Digest, Sha256};
use std::fs;

const FAKE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/relay/helper.sh"
);

pub(crate) struct Fake {
    /// None in a process that uses the fake helper of its parent.
    _dir: Option<tempfile::TempDir>,
    pub(crate) root: PathBuf,
}

impl Fake {
    pub(crate) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        // Copied by another process. A child of a parallel test could
        // otherwise inherit the open file and make it too busy to run.
        let mut copy = Command::new("/bin/cp");
        assert!(
            copy.arg(FAKE)
                .arg(root.join("helper"))
                .status()
                .unwrap()
                .success()
        );
        Self {
            _dir: Some(dir),
            root,
        }
    }

    pub(crate) fn at(root: PathBuf) -> Self {
        Self { _dir: None, root }
    }

    /// Replace the answer to one action.
    pub(crate) fn answer(self, action: &str, script: &str) -> Self {
        fs::write(self.root.join(action), script).unwrap();
        self
    }

    pub(crate) fn pin(&self) -> Pin {
        let path = self.root.join("helper");
        Pin {
            sha256: format!("{:x}", Sha256::digest(fs::read(&path).unwrap())),
            path,
            version: "1.0.0".into(),
            requirement: "synthetic".into(),
        }
    }

    pub(crate) fn start(&self) -> Result<Cycle> {
        Self::begin(&self.pin(), &mut || false).map(|cycle| cycle.expect("nobody ends it"))
    }

    /// Everything but the signature is checked as usual. Its requirement
    /// stands for it.
    pub(crate) fn begin(pin: &Pin, ended: &mut dyn FnMut() -> bool) -> Result<Option<Cycle>> {
        let signed = |_: &Path, requirement: &str| {
            (requirement == "synthetic")
                .then_some(())
                .ok_or(Error::Helper)
        };
        Cycle::begin(pin, signed, ended)
    }

    pub(crate) fn calls(&self) -> Vec<String> {
        let log = fs::read_to_string(self.root.join("calls")).unwrap_or_default();
        log.lines().map(Into::into).collect()
    }
}

#[test]
fn helper_reads_one_room_at_a_time_and_closes_each() {
    let fake = Fake::new();
    let mut cycle = fake.start().unwrap();
    let mut room = cycle.open("A 'b'; $(c) *").unwrap();
    let read = room.read().unwrap();
    assert_eq!((read.window_id, read.scan_id), (3, 4));
    // Byte for byte, so the converter sees what the helper wrote.
    assert_eq!(read.dump, br#"{"rows": [1.50]}"#);
    assert_eq!(room.close(), Ok(5));
    drop(cycle.open("--title=B").unwrap());
    assert_eq!(cycle.blocked(), None);
    assert_eq!(
        fake.calls(),
        [
            "check",
            "status",
            "open|--title=A 'b'; $(c) *",
            "read|--window=3",
            "close|--window=3",
            "open|--title=--title=B",
            "close|--window=6",
        ]
    );

    // Space before the object does not lose a window that was opened.
    let padded = format!(
        r#"line=" {{\"protocol\":\"{PROTOCOL}\",\"action\":\"open\",\"result\":$result}}""#
    );
    let fake = Fake::new().answer("open", &padded);
    fake.start().unwrap().open("A").unwrap().close().unwrap();
    assert_eq!(fake.calls()[2..], ["open|--title=A", "close|--window=3"]);
}

#[test]
fn helper_is_not_run_before_its_file_and_signature_are_verified() {
    let fake = Fake::new();
    let link = fake.root.join("link");
    std::os::unix::fs::symlink(fake.root.join("helper"), &link).unwrap();
    let change: [fn(&mut Pin, &Path); 10] = [
        |pin, _| pin.sha256 = "0".repeat(64),
        |pin, _| pin.sha256.clear(),
        |pin, _| pin.version = " ".into(),
        |pin, _| pin.requirement.clear(),
        // It is there, seen from here, but the call would run it from `/`.
        |pin, _| {
            pin.path = "Cargo.toml".into();
            pin.sha256 = format!("{:x}", Sha256::digest(fs::read(&pin.path).unwrap()));
        },
        |pin, _| pin.path = PathBuf::new(),
        // The same file, spelled in another way.
        |pin, link| pin.path = link.with_file_name("./helper"),
        |pin, link| pin.path = format!("{}//helper", link.parent().unwrap().display()).into(),
        |pin, link| pin.path = link.into(),
        |pin, link| pin.path = link.with_file_name("missing"),
    ];
    for (case, change) in change.into_iter().enumerate() {
        let mut pin = fake.pin();
        change(&mut pin, &link);
        let refused = Cycle::begin(&pin, |_, _| panic!("went on to the signature"), &mut || {
            false
        });
        assert_eq!(refused.err(), Some(Error::Helper), "{case}");
    }
    let unsigned = Cycle::begin(&fake.pin(), |_, _| Err(Error::Helper), &mut || false);
    assert_eq!(unsigned.err(), Some(Error::Helper));
    // The public way in uses the system's check, which this file cannot pass.
    assert_eq!(
        Cycle::start(&fake.pin(), &mut || false).err(),
        Some(Error::Helper)
    );
    assert!(fake.calls().is_empty());

    // A cycle that was fine says nothing about the next one.
    let pin = fake.pin();
    Cycle::begin(&pin, |_, _| Ok(()), &mut || false).unwrap();
    let called = fake.calls().len();
    let mut bytes = fs::read(&pin.path).unwrap();
    bytes.push(b'\n');
    fs::write(&pin.path, bytes).unwrap();
    let changed = Cycle::begin(&pin, |_, _| Ok(()), &mut || false);
    assert_eq!(changed.err(), Some(Error::Helper));
    assert_eq!(fake.calls().len(), called);
}

#[test]
fn helper_opens_no_room_until_the_app_can_be_read() {
    let check = |v: &str, ax: bool, auto: bool| {
        format!(r#"result='{{"version":"{v}","accessibility":{ax},"automation":{auto}}}'"#)
    };
    let status = |running: bool, locked: bool, dialog: bool| {
        format!(r#"result='{{"running":{running},"locked":{locked},"protected_dialog":{dialog}}}'"#)
    };
    for (action, script, error) in [
        ("check", check("1.0.1", true, true), Error::Helper),
        ("check", check("1.0.0", false, true), Error::Permission),
        ("check", check("1.0.0", true, false), Error::Permission),
        ("status", status(false, false, false), Error::Screen),
        ("status", status(true, true, false), Error::Screen),
        ("status", status(true, false, true), Error::Protected),
    ] {
        let fake = Fake::new().answer(action, &script);
        assert_eq!(fake.start().err(), Some(error), "{script}");
        assert_eq!(fake.calls().last().unwrap(), action);
    }
}

#[test]
fn helper_refuses_every_answer_outside_the_protocol() {
    let envelope = |protocol: &str, action: &str, result: &str| {
        format!(r#"line='{{"protocol":"{protocol}","action":"{action}","result":{result}}}'"#)
    };
    let good = r#"{"running":true,"locked":false,"protected_dialog":false}"#;
    for script in [
        envelope("achan-kakao-helper/v1", "status", good),
        envelope(PROTOCOL, "check", good),
        envelope(PROTOCOL, "status", "[true,false,false]"),
        envelope(PROTOCOL, "status", r#"{"running":true,"locked":false}"#),
        envelope(PROTOCOL, "status", &good.replace('}', r#","extra":1}"#)),
        envelope(
            PROTOCOL,
            "status",
            &good.replace('}', r#","locked":false}"#),
        ),
        envelope(PROTOCOL, "status", &format!(r#"{good},"extra":1"#)),
        format!(r#"line='["{PROTOCOL}","status",{good}]'"#),
        "echo".into(),
        "echo '{}'".into(),
        "line='{}'".into(),
        "exit 0".into(),
        // No line break at the end.
        format!(
            "{}; printf '%s' \"$line\"; exit 0",
            envelope(PROTOCOL, "status", good)
        ),
        // The exit code and the answer have to agree.
        "code=1".into(),
        r#"line='{"error":"[REFUSED] x"}'"#.into(),
        "kill -9 $$".into(),
    ] {
        let fake = Fake::new().answer("status", &script);
        assert_eq!(fake.start().err(), Some(Error::Helper), "{script}");
    }
    // The table above starts from an answer that is accepted.
    let fake = Fake::new().answer("status", &envelope(PROTOCOL, "status", good));
    fake.start().unwrap();
}

#[test]
fn helper_advice_names_the_system_it_needs() {
    assert!(Error::Helper.diagnostic().1.contains("only on macOS"));
}

fn tagged(error: &str) -> String {
    format!(r#"code=1; line='{{"error":"{error}"}}'"#)
}

#[test]
fn helper_failure_of_one_room_leaves_the_others() {
    for tag in ["[AMBIGUOUS]", "[NOT_FOUND]", "[REFUSED] PRIVATE"] {
        let once = format!("[ \"$2\" = --title=A ] && {{ {}; }}", tagged(tag));
        let fake = Fake::new().answer("open", &once);
        let mut cycle = fake.start().unwrap();
        assert_eq!(cycle.open("A").err(), Some(Error::Selection), "{tag}");
        cycle.open("B").unwrap().close().unwrap();
        assert_eq!(cycle.blocked(), None);
    }
    // A title that no room can have never reaches the helper.
    let fake = Fake::new();
    let mut cycle = fake.start().unwrap();
    for title in ["", " ", "a\nb", "a\0b", &"x".repeat(257)] {
        assert_eq!(cycle.open(title).err(), Some(Error::Invalid));
    }
    assert_eq!(fake.calls().len(), 2);
}

#[test]
fn helper_failure_of_the_environment_opens_no_other_room() {
    let tags = [
        ("[NOT_FRONTMOST] x", Error::Screen),
        ("[WINDOW_NOT_READY]", Error::Screen),
        ("[UNKNOWN] x", Error::Helper),
        ("[REFUSED", Error::Helper),
        ("x [REFUSED]", Error::Helper),
        ("", Error::Helper),
    ];
    for (tag, error) in tags {
        let fake = Fake::new().answer("open", &tagged(tag));
        let mut cycle = fake.start().unwrap();
        assert_eq!(cycle.open("A").err(), Some(error), "{tag}");
        assert_eq!(cycle.open("B").err(), Some(error), "{tag}");
        assert_eq!(cycle.blocked(), Some(error));
        assert_eq!(fake.calls(), ["check", "status", "open|--title=A"]);
    }
    // A refusal needs an exit code. After a signal the state is unknown.
    let killed = r#"echo '{"error":"[REFUSED]"}'; kill -9 $$"#;
    let fake = Fake::new().answer("open", killed);
    let mut cycle = fake.start().unwrap();
    assert_eq!(cycle.open("A").err(), Some(Error::Helper));
    assert_eq!(cycle.open("B").err(), Some(Error::Helper));
    assert_eq!(fake.calls(), ["check", "status", "open|--title=A"]);

    let window = r#"result='{"window_id":0}'"#;
    let fake = Fake::new().answer("open", window);
    assert_eq!(fake.start().unwrap().open("A").err(), Some(Error::Helper));

    // The room that was opened is still closed, once.
    let other = r#"result='{"window_id":9,"scan_id":9,"dump":"{}"}'"#;
    let old = r#"result='{"window_id":3,"scan_id":0,"dump":"{}"}'"#;
    for script in [
        other,
        old,
        &tagged("[NOT_FRONTMOST]"),
        &tagged("[REFUSED]"),
        "exit 0",
    ] {
        let fake = Fake::new().answer("read", script);
        let mut cycle = fake.start().unwrap();
        let mut room = cycle.open("A").unwrap();
        let error = room.read().unwrap_err();
        assert_eq!(room.read().err(), Some(error));
        drop(room);
        assert_eq!(cycle.open("B").err(), Some(error), "{script}");
        assert_eq!(
            fake.calls()[2..],
            ["open|--title=A", "read|--window=3", "close|--window=3"]
        );
    }

    // A window that may still be open blocks, whatever the tag says.
    let other = r#"result='{"window_id":9,"scan_id":9}'"#;
    let old = r#"result='{"window_id":3,"scan_id":4}'"#;
    for script in [other, old, &tagged("[REFUSED]"), "exit 0"] {
        let fake = Fake::new().answer("close", script);
        let mut cycle = fake.start().unwrap();
        let mut room = cycle.open("A").unwrap();
        room.read().unwrap();
        let error = room.close().unwrap_err();
        assert_eq!(cycle.open("B").err(), Some(error), "{script}");
        assert_eq!(fake.calls().len(), 5, "{script}");
    }
}

fn shell(script: &str, limit: Duration, cap: usize) -> Result<(bool, Vec<u8>)> {
    let args = ["-c".into(), script.into()];
    call(Path::new("/bin/sh"), &args, limit, cap)
}

#[test]
fn helper_calls_end_at_the_limits_of_time_and_output() {
    let long = Duration::from_secs(60);
    let start = Instant::now();
    // More than a pipe holds, up to exactly the limit.
    let fill = "/usr/bin/head -c 300000 /dev/zero";
    let (success, bytes) = shell(fill, long, 300_000).unwrap();
    assert!(success && bytes.len() == 300_000);
    assert_eq!(shell(fill, long, 299_999), Err(Error::Helper));
    assert_eq!(shell("/bin/cat /dev/zero", long, 10), Err(Error::Helper));
    assert_eq!(shell("exit 3", long, 10), Ok((false, vec![])));
    assert_eq!(shell("kill -9 $$", long, 10), Err(Error::Helper));
    let bare = "echo \"${HOME-none}:$(pwd):$(/bin/cat)\"";
    assert_eq!(shell(bare, long, 99), Ok((true, b"none:/:\n".to_vec())));
    assert_eq!(
        call(Path::new("/nonexistent"), &[], long, 10),
        Err(Error::Helper)
    );

    let short = Duration::from_millis(300);
    let dir = tempfile::tempdir().unwrap();
    let late = dir.path().join("late");
    let marked = |script: &str, limit| {
        let args = ["-c".into(), script.into(), late.clone().into()];
        call(Path::new("/bin/sh"), &args, limit, 99)
    };
    for script in [
        // It still runs, with the output open or closed.
        "exec /bin/sleep 60",
        "exec >&-; exec /bin/sleep 60",
        // It has ended, but its child holds the output.
        r#"(/bin/sleep 1; echo > "$0") & echo done"#,
    ] {
        assert_eq!(marked(script, short), Err(Error::Helper), "{script}");
    }
    // It has ended well, and its child does not hold the output.
    let left = r#"(/bin/sleep 1; echo > "$0") >/dev/null & echo done"#;
    assert_eq!(marked(left, long), Ok((true, b"done\n".to_vec())));
    assert!(start.elapsed() < Duration::from_secs(30));
    sleep(Duration::from_millis(1500));
    assert!(!late.exists());

    // A refused signal fails the call only while a descendant still runs.
    let refused = |script: &str| {
        let mut group = None;
        let args = ["-c".into(), script.into()];
        let answer = call_with(Path::new("/bin/sh"), &args, long, 99, |id| {
            group = Some(id);
            Err(Errno::PERM)
        });
        (answer, group.unwrap())
    };
    let (answer, group) = refused("/bin/sleep 60 >/dev/null & echo done");
    kill_process_group(group, Signal::KILL).unwrap();
    assert_eq!(answer, Err(Error::Helper));
    assert_eq!(refused("echo done").0, Ok((true, b"done\n".to_vec())));

    // An exit in time that is only seen afterwards is late.
    let mut done = Command::new("/bin/sh").args(["-c", ":"]).spawn().unwrap();
    assert!(ended(&done, Instant::now() + long));
    assert!(!ended(&done, start));
    assert!(done.wait().unwrap().success());
}

#[test]
fn helper_signature_needs_a_verifier_that_succeeds() {
    let check = |fake: &Fake| verify(&fake.root.join("helper"), Path::new("/a b"), "c \"d\" e");
    let fake = Fake::new();
    assert_eq!(check(&fake), Ok(()));
    assert_eq!(fake.calls(), ["--verify|--strict|-R=c \"d\" e|/a b"]);
    for script in ["code=1", "code=3", "kill -9 $$"] {
        let fake = Fake::new().answer("--verify", script);
        assert_eq!(check(&fake), Err(Error::Helper), "{script}");
    }
    let missing = verify(Path::new("/nonexistent"), Path::new("/a"), "b");
    assert_eq!(missing, Err(Error::Helper));
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs the trust service of the host, which a sandbox can block"]
fn helper_signature_is_checked_by_the_system() {
    let tool = Path::new("/bin/echo");
    assert_eq!(signed(tool, "anchor apple"), Ok(()));
    let other = r#"anchor apple generic and certificate leaf[subject.OU] = "NONE""#;
    for requirement in [other, "not a requirement(", "/bin/echo"] {
        assert_eq!(signed(tool, requirement), Err(Error::Helper));
    }
    let fake = Fake::new();
    assert_eq!(signed(&fake.pin().path, "anchor apple"), Err(Error::Helper));
}
