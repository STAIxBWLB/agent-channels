//! Bound programs are shell scripts written by these tests. They stand in for
//! provider commands and leave a marker file whenever they are launched.
#![cfg(unix)]
use super::{
    read::{case, cases, command, isolated, load, manual, page, report, run, save},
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

const FILE: &str = "transports.json";
const PROGRAM: &str = "transports/fixture";

struct Fixture {
    dir: TempDir,
    // Outside the copy, so a snapshot of the copy stays comparable.
    log: TempDir,
    source: Value,
}

impl Fixture {
    fn new(case: &Value) -> Self {
        let dir = isolated(std::slice::from_ref(case));
        let log = tempfile::tempdir().unwrap();
        let source = case["source"].clone();
        fs::create_dir(dir.path().join("transports")).unwrap();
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
            "operations":[self.source["operation"]], "enabled":true, "program":"fixture",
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
        ("/provider", json!("mso"), "unbound"),
        ("/operations", json!(["drive.search"]), "unbound"),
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
    fs::remove_file(f.root().join(FILE)).unwrap();
    f.refused(&args, "unbound");
    f.bind(&[good]);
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
