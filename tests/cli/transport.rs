//! Bound programs are shell scripts written by these tests. They stand in for
//! provider commands and leave a marker file whenever they are launched.
#![cfg(unix)]
use super::{
    read::{case, cases, command, isolated, load, manual, page, recordings, report, run, save},
    *,
};
use achan_core::io::{Effect, Provider};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    os::unix::fs::{PermissionsExt, symlink},
    time::{Duration, Instant},
};

const FILE: &str = "operator/transports.json";
const PROGRAM: &str = "operator/transports/fixture";

struct Fixture {
    dir: TempDir,
    // Outside the copy, so a snapshot of the copy stays comparable.
    log: TempDir,
    source: Value,
}

impl Fixture {
    fn new(case: &Value) -> Self {
        Self::after(&[], case)
    }

    /// Only the source of `case` is bound. The `unbound` ones come first.
    fn after(unbound: &[Value], case: &Value) -> Self {
        let dir = isolated(&[unbound, std::slice::from_ref(case)].concat());
        let log = tempfile::tempdir().unwrap();
        let source = case["source"].clone();
        fs::create_dir_all(dir.path().join("operator/transports")).unwrap();
        // Move the recording away. Only the program can supply the page.
        let recorded = page(dir.path(), &source, "0");
        fs::copy(&recorded, log.path().join("page")).unwrap();
        fs::remove_dir_all(dir.path().join("pages")).unwrap();
        let fixture = Self { dir, log, source };
        fixture.program(&format!("/bin/cat '{}'", fixture.logged("page").display()));
        fixture
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn logged(&self, name: &str) -> PathBuf {
        self.log.path().join(name)
    }

    fn binding(&self, script: &[u8]) -> Value {
        let provider = &self.source["provider"];
        let helper = (provider == "telegram").then_some("telegram-helper/v1");
        json!({
            "provider":provider, "account":self.source["account"],
            "operation":self.source["operation"], "enabled":true, "program":"fixture",
            "sha256":format!("{:x}", Sha256::digest(script)),
            "runtime":{"kind":"fixture", "os":std::env::consts::OS, "arch":std::env::consts::ARCH,
                "protocol":"achan-transport/v1", "helper":helper}
        })
    }

    fn program(&self, body: &str) {
        let log = self.log.path().display();
        let script = format!(
            "#!/bin/sh\necho launch >> '{log}/launches'\n/bin/cat > '{log}/request'\n\
             printf '%s\\n' \"$@\" > '{log}/args'\n/usr/bin/env > '{log}/env'\n{body}\n"
        );
        let path = self.root().join(PROGRAM);
        fs::write(&path, &script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        self.bind(&[self.binding(script.as_bytes())]);
    }

    fn bind(&self, rows: &[Value]) {
        save(
            self.root().join(FILE),
            &json!({"schema":"achan-transports/v1","transports":rows}),
        );
    }

    fn row(&self) -> Value {
        load(self.root().join(FILE))["transports"][0].clone()
    }

    fn launches(&self) -> usize {
        fs::read_to_string(self.logged("launches")).map_or(0, |s| s.lines().count())
    }

    fn args(&self) -> Vec<&str> {
        let mut args = manual(&self.source).to_vec();
        args.push("--bound");
        args
    }

    fn refused(&self, args: &[&str], reason: &str) {
        let before = snapshot(self.root());
        let launches = self.launches();
        let result = run(self.root(), args, 1);
        assert_eq!(result["error"], reason);
        assert_eq!(result["launches"], 0);
        assert_eq!(self.launches(), launches, "{reason} after a launch");
        assert_eq!(snapshot(self.root()), before);
    }
}

#[test]
fn every_read_and_import_family_runs_only_through_its_bound_program() {
    let mut covered = BTreeSet::new();
    for case in cases() {
        let f = Fixture::new(&case);
        let s = &f.source;
        let response = run(f.root(), &f.args(), 0);
        assert_eq!(response["launches"], 1);
        assert_eq!(
            response["sources"][0]["count"],
            case["envelopes"].as_array().unwrap().len()
        );
        assert_eq!(f.launches(), 1);
        let request = load(f.logged("request"));
        assert_eq!(request["schema"], "achan-transport/v1");
        for key in ["provider", "account", "operation", "resource", "team"] {
            assert_eq!(request[key], s[key], "{key}");
        }
        assert_eq!(request["token"], "0");
        assert_eq!(request["since"], "2026-01-03T12:00:00+09:00");
        assert_eq!(request["until"], "2026-01-10T12:00:00+09:00");
        let args = fs::read_to_string(f.logged("args")).unwrap();
        assert_eq!(args, "--achan-transport-v1\n");
        let env = fs::read_to_string(f.logged("env")).unwrap();
        assert!(!env.contains("PRIVATE_") && !env.contains("HOME="));
        covered.insert((
            s["provider"].clone().to_string(),
            s["operation"].to_string(),
        ));
    }
    for provider in [Provider::Gws, Provider::Mso, Provider::Telegram] {
        for op in provider.operations() {
            if matches!(op.effect, Effect::Read | Effect::Import) {
                let key = (
                    json!(provider.as_str()).to_string(),
                    json!(op.name).to_string(),
                );
                assert!(covered.contains(&key), "missing {}", op.name);
            }
        }
    }
}

/// The variables a shell adds by itself say nothing about the launch.
fn environment(f: &Fixture) -> BTreeSet<String> {
    let env = fs::read_to_string(f.logged("env")).unwrap();
    env.lines()
        .filter(|line| {
            !["PWD=", "OLDPWD=", "SHLVL=", "_="]
                .iter()
                .any(|own| line.starts_with(own))
        })
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_provider_command_reads_with_only_a_home_and_a_system_path() {
    let f = Fixture::new(&case("drive.download"));
    run(f.root(), &f.args(), 0);
    assert_eq!(environment(&f), BTreeSet::new());
    let fixture = fs::read(f.logged("request")).unwrap();

    // The adapter names a stand-in for the provider command by its path.
    let f = Fixture::new(&case("drive.download"));
    let provider = f.logged("provider");
    let body = format!(
        "#!/bin/sh\nexec /bin/cat '{}'\n",
        f.logged("page").display()
    );
    fs::write(&provider, body).unwrap();
    fs::set_permissions(&provider, fs::Permissions::from_mode(0o700)).unwrap();
    // Longer than a fixture may take.
    f.program(&format!(
        "/bin/ls -ld \"${{0%/*}}\" > '{}'\n/bin/sleep 6\nexec '{}'",
        f.logged("mode").display(),
        provider.display()
    ));
    let mut row = f.row();
    row["runtime"]["kind"] = json!("provider-command");
    f.bind(&[row]);
    // What the copy took over from its source must survive a read.
    let state = f.root().join("inbox/_state");
    let source = tempfile::tempdir().unwrap();
    for file in [
        "_state/index.jsonl",
        "_state/sync-cursors.jsonl",
        "items/done/a/raw.txt",
    ] {
        let [from, to] = [source.path(), f.root()].map(|root| root.join("inbox").join(file));
        for file in [&from, &to] {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
        }
        fs::write(&from, "{\"synthetic\":true}\n").unwrap();
        fs::copy(from, to).unwrap();
    }
    let seeded = snapshot(source.path());
    let before = snapshot(f.root());
    let with_home = |mut command: Command, home: Option<&str>| {
        match home {
            Some(home) => command.env("HOME", home),
            None => command.env_remove("HOME"),
        };
        // Run inside the source, so a write that ignores the copy shows there.
        command
            .current_dir(source.path())
            .arg("--workspace")
            .arg(f.root())
            .env("PRIVATE_TOKEN", "secret")
            .output()
            .unwrap()
    };
    let read = |home, code| report(with_home(command(f.root(), &f.args()), home), code);
    for home in [None, Some(""), Some("relative")] {
        let result = read(home, 1);
        assert_eq!(result["error"], "unsupported_runtime", "{home:?}");
        assert_eq!(result["launches"], 0);
        let mut human = achan(f.root());
        human.args(f.args());
        let text = check(with_home(human, home), 1);
        assert!(text.contains("HOME"), "{text}");
        assert!(!text.contains("fixture") && !text.contains("relative"));
    }
    assert_eq!((f.launches(), snapshot(f.root())), (0, before.clone()));
    let result = read(Some("/fixture/home"), 0);
    assert_eq!((result["launches"].clone(), f.launches()), (json!(1), 1));
    let expected = [
        "HOME=/fixture/home",
        "LC_ALL=C",
        "PATH=/usr/bin:/bin:/usr/sbin:/sbin",
    ];
    assert_eq!(environment(&f), expected.map(str::to_owned).into());
    assert_eq!(fs::read(f.logged("request")).unwrap(), fixture);
    let mode = fs::read_to_string(f.logged("mode")).unwrap();
    assert!(mode.starts_with("drwx------"), "{mode}");
    // A read takes nothing in and changes nothing that was there.
    assert_eq!(snapshot(source.path()), seeded);
    let mut after = snapshot(f.root());
    assert!(before.iter().all(|(path, bytes)| after[path] == *bytes));
    // It adds its lock and its own evidence, and nothing else.
    after.retain(|path, _| !before.contains_key(path));
    let field = |value: &Value| value.as_str().unwrap().to_owned();
    let scope = field(&result["sources"][0]["source"]);
    let handle = field(&result["sources"][0]["handles"][0]);
    let expected = [
        "achan.lock".to_owned(),
        "reads".to_owned(),
        "reads/manual".to_owned(),
        format!("reads/manual/{scope}.json"),
        "reads/artifacts".to_owned(),
        format!("reads/artifacts/{handle}"),
        format!("reads/artifacts/{handle}/message.json"),
        format!("reads/artifacts/{handle}/attachment.bin"),
        format!("reads/artifacts/{handle}/binding.json"),
    ]
    .map(|path| state.join(path));
    assert_eq!(after.into_keys().collect::<BTreeSet<_>>(), expected.into());
}

#[test]
fn a_missing_home_is_explained_after_another_source_failed_first() {
    let f = Fixture::after(&[case("drive.download")], &case("tasks.list"));
    let mut row = f.row();
    row["runtime"]["kind"] = json!("provider-command");
    f.bind(&[row]);
    let args = ["collect", "all", "--bound"];
    let mut json = command(f.root(), &args);
    let result = report(json.env_remove("HOME").output().unwrap(), 1);
    assert_eq!(result["error"], "unbound");
    assert_eq!(result["sources"][0]["error"], "unbound");
    assert_eq!(result["sources"][1]["error"], "unsupported_runtime");
    let mut human = achan(f.root());
    human.args(args).env_remove("HOME");
    let text = check(human.output().unwrap(), 1);
    assert_eq!(text.matches("HOME").count(), 1, "{text}");
    assert_eq!(f.launches(), 0);

    // The same advice follows when the missing home is the first failure.
    let f = Fixture::new(&case("drive.download"));
    let mut row = f.row();
    row["runtime"]["kind"] = json!("provider-command");
    f.bind(&[row]);
    let mut json = command(f.root(), &args);
    let result = report(json.env_remove("HOME").output().unwrap(), 1);
    assert_eq!(result["error"], "unsupported_runtime");
    let mut human = achan(f.root());
    human.args(args).env_remove("HOME");
    let text = check(human.output().unwrap(), 1);
    assert_eq!(text.matches("HOME").count(), 1, "{text}");
    assert_eq!(f.launches(), 0);
}

#[test]
fn a_provider_command_is_never_bound_to_a_mutation() {
    let f = Fixture::new(&case("drive.download"));
    let mut read = f.row();
    read["runtime"]["kind"] = json!("provider-command");
    for operation in ["drive.upload", "gmail.send", "tasks.write"] {
        let mut write = read.clone();
        write["operation"] = json!(operation);
        for enabled in [true, false] {
            write["enabled"] = json!(enabled);
            f.bind(&[read.clone(), write.clone()]);
            f.refused(&f.args(), "invalid");
        }
        // The same row is allowed for a fixture.
        write["runtime"]["kind"] = json!("fixture");
        f.bind(&[read.clone(), write]);
        assert_eq!(run(f.root(), &f.args(), 0)["launches"], 1);
    }
    // Telegram imports through its helper, but never notifies.
    let telegram = Fixture::new(&case("export.import"));
    let mut import = telegram.row();
    import["runtime"]["kind"] = json!("provider-command");
    telegram.bind(&[import.clone()]);
    assert_eq!(run(telegram.root(), &telegram.args(), 0)["launches"], 1);
    for enabled in [true, false] {
        let mut notify = import.clone();
        notify["operation"] = json!("bot.notify");
        notify["enabled"] = json!(enabled);
        telegram.bind(&[import.clone(), notify]);
        telegram.refused(&telegram.args(), "invalid");
    }
    for (pointer, value, reason) in [
        ("/sha256", json!("0".repeat(64)), "program_digest"),
        ("/program", json!("../fixture"), "unsafe"),
        ("/runtime/os", json!("other"), "unsupported_runtime"),
        ("/operation", json!("drive.search"), "unbound"),
    ] {
        let mut row = read.clone();
        *row.pointer_mut(pointer).unwrap() = value;
        f.bind(&[row]);
        f.refused(&f.args(), reason);
    }
}

#[test]
fn a_binding_alone_never_launches_without_the_flag_or_a_grant() {
    let f = Fixture::new(&case("drive.download"));
    let args = manual(&f.source);
    // The default still replays recordings, and this copy has none left.
    let result = run(f.root(), &args, 1);
    assert_eq!(result["error"], "incomplete");
    run(f.root(), &["collect", "all"], 1);
    for args in [&["io", "list"][..], &["io", "describe", "gws"], &["status"]] {
        command(f.root(), args).output().unwrap();
    }
    assert_eq!(f.launches(), 0);
    save(
        f.root().join("grants.json"),
        &json!({"schema":"achan-grants/v1","grants":[]}),
    );
    f.refused(&f.args(), "missing_grant");
}

#[test]
fn every_unusable_binding_is_refused_before_launch() {
    let f = Fixture::new(&case("drive.download"));
    let args = f.args();
    let good = f.row();
    for (pointer, value, reason) in [
        ("/enabled", json!(false), "unbound"),
        ("/account", json!("PRIVATE_OTHER"), "unbound"),
        ("/provider", json!("mso"), "invalid"),
        ("/provider", json!("kakao"), "invalid"),
        ("/operation", json!("drive.search"), "unbound"),
        ("/operation", json!("drive.upload"), "unbound"),
        ("/operation", json!("tasks.write"), "unbound"),
        ("/operation", json!("PRIVATE_UNKNOWN"), "invalid"),
        ("/program", json!("missing"), "unbound"),
        ("/program", json!("../fixture"), "unsafe"),
        ("/sha256", json!("0".repeat(64)), "program_digest"),
        ("/runtime/kind", json!("live"), "unsupported_runtime"),
        ("/runtime/os", json!("other"), "unsupported_runtime"),
        ("/runtime/arch", json!("other"), "unsupported_runtime"),
        (
            "/runtime/protocol",
            json!("achan-transport/v2"),
            "unsupported_runtime",
        ),
        (
            "/runtime/helper",
            json!("telegram-helper/v1"),
            "unsupported_runtime",
        ),
        ("/runtime/extra", json!(true), "invalid"),
    ] {
        let mut row = good.clone();
        if pointer == "/runtime/extra" {
            row["runtime"]["extra"] = value;
        } else {
            *row.pointer_mut(pointer).unwrap() = value;
        }
        f.bind(&[row]);
        f.refused(&args, reason);
        f.refused(&["collect", "all", "--bound"], reason);
    }
    f.bind(&[good.clone(), good.clone()]);
    f.refused(&args, "invalid");
    // A forbidden operation invalidates the whole file even when disabled.
    let mut write = good.clone();
    write["operation"] = json!("attachment.send");
    write["enabled"] = json!(false);
    f.bind(&[good.clone(), write]);
    f.refused(&args, "invalid");
    let file = f.root().join(FILE);
    for (bytes, reason) in [
        (&b"{"[..], "invalid"),
        (b"", "unsafe"),
        (&[b' '; 1024 * 1024 + 1], "unsafe"),
    ] {
        fs::write(&file, bytes).unwrap();
        f.refused(&args, reason);
    }
    // Programs with a provider's name on the search path stay unused.
    for name in ["gws", "m365", "telegram", "fixture"] {
        let decoy = f.root().join(name);
        let log = f.logged("launches");
        fs::write(
            &decoy,
            format!("#!/bin/sh\necho decoy >> '{}'\n", log.display()),
        )
        .unwrap();
        fs::set_permissions(&decoy, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::remove_file(&file).unwrap();
    f.refused(&args, "unbound");
    fs::create_dir(&file).unwrap();
    f.refused(&args, "unsafe");
    fs::remove_dir(&file).unwrap();
    let outside = f.logged("outside.json");
    save(
        &outside,
        &json!({"schema":"achan-transports/v1","transports":[good]}),
    );
    symlink(&outside, &file).unwrap();
    f.refused(&args, "unsafe");
    fs::remove_file(&file).unwrap();
    fs::hard_link(&outside, &file).unwrap();
    f.refused(&args, "unsafe");
    fs::remove_file(&file).unwrap();
    // The former location beside the recording is not consulted.
    fs::copy(&outside, f.root().join("transports.json")).unwrap();
    f.refused(&args, "unbound");
    let plain = b"echo launch";
    fs::write(f.root().join(PROGRAM), plain).unwrap();
    f.bind(&[f.binding(plain)]);
    f.refused(&args, "unsupported_runtime");
    f.program("exit 0");
    let program = f.root().join(PROGRAM);
    let moved = f.logged("moved");
    fs::rename(&program, &moved).unwrap();
    symlink(&moved, &program).unwrap();
    f.refused(&args, "unsafe");
    assert_eq!(f.launches(), 0);

    let telegram = Fixture::new(&case("session.read"));
    let mut row = telegram.row();
    row["runtime"]["helper"] = json!("telegram-helper/v2");
    telegram.bind(&[row]);
    telegram.refused(&telegram.args(), "unsupported_runtime");
}

#[test]
fn mutations_and_kakao_have_no_read_binding() {
    let f = Fixture::new(&case("drive.download"));
    for (provider, operation, reason) in [
        ("gws", "gmail.send", "invalid"),
        ("gws", "tasks.write", "delegated"),
        ("kakao", "message.send", "invalid"),
    ] {
        let key = f.source["key"].as_str().unwrap();
        let args = [
            "io", "read", provider, operation, "--source", key, "--bound",
        ];
        f.refused(&args, reason);
    }
}

#[test]
fn failures_are_bounded_redacted_and_commit_nothing() {
    let f = Fixture::new(&case("drive.download"));
    let collect = ["collect", "all", "--bound"];
    let started = Instant::now();
    for (body, reason) in [
        ("exit 20", "resource_denied"),
        ("exit 21", "session_expired"),
        ("exit 22", "invalid"),
        ("exit 1", "runner"),
        ("kill -9 $$", "runner"),
        ("echo PRIVATE_BODY >&2", "runner"),
        ("echo PRIVATE_BODY", "invalid"),
        (
            "/bin/dd if=/dev/zero bs=1048577 count=1 2>/dev/null",
            "output_limit",
        ),
        ("/bin/sleep 60", "timeout"),
    ] {
        f.program(body);
        let launches = f.launches();
        let result = run(f.root(), &collect, 1);
        assert_eq!(result["error"], reason, "{body}");
        assert_eq!(result["launches"], 1);
        assert_eq!(f.launches(), launches + 1, "retried {body}");
        assert_eq!(result["sources"][0]["handles"], json!([]));
        assert!(
            !f.root()
                .join("inbox/_state/reads")
                .join("artifacts")
                .exists()
        );
    }
    assert!(started.elapsed() < Duration::from_secs(40));
}

#[test]
fn failed_and_partial_runs_never_move_a_committed_cursor() {
    let f = Fixture::new(&case("drive.download"));
    let collect = ["collect", "all", "--bound"];
    assert_eq!(run(f.root(), &collect, 0)["sources"][0]["added"], 1);
    let inbox = f.root().join("inbox");
    let committed = snapshot(&inbox);
    let mut first = load(f.logged("page"));
    first["next"] = json!("1");
    first["complete"] = json!(false);
    first["rows"][0]["name"] = json!("changed.txt");
    save(f.logged("first"), &first);
    let partial = format!(
        "if /usr/bin/grep -q '\"token\":\"0\"' '{}'; then /bin/cat '{}'; else exit 1; fi",
        f.logged("request").display(),
        f.logged("first").display()
    );
    for (body, reason, launches) in [
        (partial.as_str(), "runner", 2),
        ("exit 1", "runner", 1),
        ("kill -9 $$", "runner", 1),
        ("/bin/sleep 60", "timeout", 1),
    ] {
        f.program(body);
        let result = run(f.root(), &collect, 1);
        assert_eq!(result["error"], reason, "{body}");
        assert_eq!(result["launches"], launches, "{body}");
        assert_eq!(snapshot(&inbox), committed, "{body}");
    }
}

#[test]
fn a_timeout_stops_only_the_started_group() {
    let f = Fixture::new(&case("drive.download"));
    let mut bystander = Command::new("/bin/sleep").arg("60").spawn().unwrap();
    let late = f.logged("late");
    f.program(&format!(
        "(/bin/sleep 7; echo late > '{}') &\n/bin/sleep 60",
        late.display()
    ));
    assert_eq!(run(f.root(), &f.args(), 1)["error"], "timeout");
    std::thread::sleep(Duration::from_secs(3));
    assert!(!late.exists());
    assert!(bystander.try_wait().unwrap().is_none());
    bystander.kill().unwrap();
    bystander.wait().unwrap();
}

#[test]
fn a_page_for_another_account_is_never_accepted() {
    let f = Fixture::new(&case("drive.download"));
    let file = f.logged("page");
    let mut other = load(&file);
    other["account"] = json!("PRIVATE_OTHER");
    save(&file, &other);
    let result = run(f.root(), &["collect", "all", "--bound"], 1);
    assert_eq!(result["error"], "invalid");
    assert_eq!(result["sources"][0]["handles"], json!([]));
}

#[test]
fn a_binding_withdrawn_during_a_read_discards_its_result() {
    let f = Fixture::new(&case("drive.download"));
    let binding = f.root().join(FILE);
    let page = f.logged("page");
    f.program(&format!(
        "/bin/rm '{}'\n/bin/cat '{}'",
        binding.display(),
        page.display()
    ));
    let result = run(f.root(), &["collect", "all", "--bound"], 1);
    assert_eq!(result["error"], "unbound");
    assert_eq!(f.launches(), 1);
    assert_eq!(result["sources"][0]["handles"], json!([]));
}

#[test]
fn a_descendant_cannot_outlive_the_call_or_hold_its_pipes() {
    let f = Fixture::new(&case("drive.download"));
    let late = f.logged("late");
    f.program(&format!(
        "(/bin/sleep 3; echo late > '{}') &\n/bin/cat '{}'",
        late.display(),
        f.logged("page").display()
    ));
    let started = Instant::now();
    report(command(f.root(), &f.args()).output().unwrap(), 0);
    assert!(started.elapsed() < Duration::from_secs(3));
    std::thread::sleep(Duration::from_secs(4));
    assert!(!late.exists());
}

#[test]
fn a_bound_collection_replays_without_duplicates() {
    let f = Fixture::new(&case("drive.download"));
    let collect = ["collect", "all", "--bound"];
    assert_eq!(run(f.root(), &collect, 0)["sources"][0]["added"], 1);
    let first = snapshot(f.root());
    assert_eq!(run(f.root(), &collect, 0)["sources"][0]["added"], 0);
    assert_eq!(snapshot(f.root()), first);
}

#[test]
fn files_the_system_cannot_start_never_reach_a_shell() {
    let f = Fixture::new(&case("drive.download"));
    let effect = format!("\necho launch >> '{}'\n", f.logged("launches").display());
    let long = format!("#!/{}", "x".repeat(4096));
    for header in [
        &b"\x7fELF"[..],
        b"\xcf\xfa\xed\xfe",
        b"\xca\xfe\xba\xbe",
        long.as_bytes(),
        b"#!/bin/sh -x",
        b"#!/bin/sh ",
        b"#!/usr/bin/env sh",
        b"",
    ] {
        let program = [header, effect.as_bytes()].concat();
        fs::write(f.root().join(PROGRAM), &program).unwrap();
        f.bind(&[f.binding(&program)]);
        f.refused(&f.args(), "unsupported_runtime");
    }
    assert_eq!(f.launches(), 0);
}

#[test]
fn a_valid_replacement_during_a_read_discards_its_result() {
    let f = Fixture::new(&case("drive.download"));
    let collect = ["collect", "all", "--bound"];
    let mut first = load(f.logged("page"));
    first["next"] = json!("1");
    first["complete"] = json!(false);
    save(f.logged("first"), &first);
    // The replacement is a complete, valid binding for the same operation.
    let program = f.root().join(PROGRAM);
    let binding = f.root().join(FILE);
    f.program(&format!("/bin/cat '{}'\n# new", f.logged("page").display()));
    fs::copy(&program, f.logged("new-program")).unwrap();
    fs::copy(&binding, f.logged("new-binding")).unwrap();
    // Replace it after the only page, then between two pages.
    for page in ["page", "first"] {
        f.program(&format!(
            "/bin/cp '{}' '{}'\n/bin/cp '{}' '{}'\n/bin/cat '{}'",
            f.logged("new-program").display(),
            program.display(),
            f.logged("new-binding").display(),
            binding.display(),
            f.logged(page).display()
        ));
        let launches = f.launches();
        let result = run(f.root(), &collect, 1);
        assert_eq!(result["error"], "binding_changed", "{page}");
        assert_eq!(result["launches"], 1);
        assert_eq!(f.launches(), launches + 1);
        assert_eq!(result["sources"][0]["handles"], json!([]));
    }
    // The next call accepts the replacement as its own binding.
    assert_eq!(run(f.root(), &collect, 0)["sources"][0]["added"], 1);
}

#[test]
fn bound_failures_name_the_program_and_its_limits() {
    let f = Fixture::new(&case("drive.download"));
    for body in [
        "exit 1",
        "/bin/dd if=/dev/zero bs=1048577 count=1 2>/dev/null",
        "/bin/sleep 60",
    ] {
        f.program(body);
        let out = achan(f.root()).args(f.args()).output().unwrap();
        let text = check(out, 1);
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(text.contains("Check the bound program"), "{body}");
        assert!(text.contains("5 seconds"), "{body}");
        assert!(!text.contains("recorded page"), "{body}");
    }
}

#[test]
fn a_bound_comparison_checks_the_reference_without_writing() {
    let case = case("drive.download");
    let f = Fixture::new(&case);
    let key = f.source["key"].as_str().unwrap();
    let args = ["compare", "--source", key, "--bound"];
    let proof = load(recordings().join("proof/drive.json"));
    let mut reference = json!({"proof":proof,"envelopes":case["envelopes"]});
    let file = f.root().join("references").join(format!("{key}.json"));
    fs::create_dir(file.parent().unwrap()).unwrap();
    save(&file, &reference);
    let before = snapshot(f.root());
    let result = run(f.root(), &args, 0);
    assert_eq!(result["launches"], 1);
    assert_eq!(result["sources"][0]["handles"], proof["handles"]);
    assert_eq!(result["sources"][0]["added"], 0);
    assert_eq!(snapshot(f.root()), before);
    assert_eq!(f.launches(), 1);

    reference["proof"]["handles"][0] = json!("PRIVATE_TAMPERED");
    save(&file, &reference);
    let before = snapshot(f.root());
    let result = run(f.root(), &args, 1);
    assert_eq!(result["error"], "mismatch");
    assert_eq!(result["launches"], 1);
    assert_eq!(snapshot(f.root()), before);
}

#[test]
fn invalid_transport_file_points_to_the_operator_binding() {
    let f = Fixture::new(&case("drive.download"));
    let row = f.row();
    let mut forbidden = row.clone();
    forbidden["provider"] = json!("kakao");
    for data in [
        "{".to_string(),
        json!({"schema":"achan-transports/v1","transports":[row,row]}).to_string(),
        json!({"schema":"achan-transports/v1","transports":[row,forbidden]}).to_string(),
    ] {
        fs::write(f.root().join(FILE), data).unwrap();
        for args in [f.args(), vec!["collect", "all", "--bound"]] {
            f.refused(&args, "invalid");
            let text = check(achan(f.root()).args(args).output().unwrap(), 1);
            assert!(text.contains(FILE), "{text}");
            assert!(!text.contains("page sequence"));
        }
        assert_eq!(f.launches(), 0);
    }
}

#[test]
fn a_refused_tool_read_never_uses_the_direct_skill_command() {
    let f = Fixture::new(&case("drive.download"));
    let decoy = f.root().join("gws");
    let attempted = f.logged("direct");
    fs::write(
        &decoy,
        format!("#!/bin/sh\necho called >> '{}'\n", attempted.display()),
    )
    .unwrap();
    fs::set_permissions(&decoy, fs::Permissions::from_mode(0o700)).unwrap();
    let config = f.root().join("workspace.config.yaml");
    let mut settings = load(&config);
    settings["io"]["providers"]["gws"]["gws_binary"] = json!(decoy);
    // A setting is data. It cannot promote an operation into a live tool.
    settings["io"]["providers"]["gws"]["live_route"] = json!("tool");
    save(config, &settings);
    let result: Value = serde_json::from_str(&check(
        command(
            f.root(),
            &["io", "describe", "gws", "--operation", "drive.download"],
        )
        .output()
        .unwrap(),
        0,
    ))
    .unwrap();
    assert_eq!(result["operations"][0]["live_route"], "skill");
    f.program("exit 20");
    let result = run(f.root(), &f.args(), 1);
    assert_eq!(result["error"], "resource_denied");
    assert_eq!(f.launches(), 1);
    assert!(!attempted.exists());
}
