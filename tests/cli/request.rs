use super::*;
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::process::Stdio;

pub(super) const NAMESPACE: &str = "achan-owner-request";
pub(super) const FILE: &str = "sample.json";
const LEDGER: &str = "inbox/_state/owner-requests.jsonl";
const POLICY: &str =
    "  owner_requests:\n    identity: test-owner\n    allowed_signers: trust/allowed_signers\n";

pub(super) struct Fixture {
    pub(super) work: TempDir,
    keys: TempDir,
}

fn keygen(dir: &Path) -> Command {
    let mut cmd = Command::new("ssh-keygen");
    cmd.current_dir(dir)
        .env("HOME", dir)
        .env_remove("SSH_AUTH_SOCK")
        .stdin(Stdio::null())
        .arg("-q");
    cmd
}

fn generate(dir: &Path, name: &str) {
    assert!(
        keygen(dir)
            .args(["-t", "ed25519", "-N", "", "-C", "fixture", "-f", name])
            .status()
            .unwrap()
            .success()
    );
}

pub(super) fn fingerprint(content: &str) -> String {
    format!("sha256:{:x}", Sha256::digest(content.as_bytes()))
}

fn document() -> Value {
    let created = Utc::now();
    timed_document(created, created + TimeDelta::minutes(10))
}

pub(super) fn status_document(id: &str) -> Value {
    let mut doc = document();
    doc["id"] = json!(id);
    doc["content"] = json!("status");
    doc["fingerprint"] = json!(format!("sha256:{:x}", Sha256::digest(b"status")));
    doc
}

fn timed_document(created: DateTime<Utc>, expires: DateTime<Utc>) -> Value {
    json!({
        "schema":"owner-request/v1", "id":NATIVE_ID, "identity":"test-owner",
        "created_at":created.to_rfc3339(), "expires_at":expires.to_rfc3339(),
        "forwarded":false, "edited":false, "content":BODY,
        "fingerprint":format!("sha256:{:x}", Sha256::digest(BODY.as_bytes()))
    })
}

impl Fixture {
    pub(super) fn new() -> Self {
        let work = fixture();
        let keys = tempfile::tempdir().unwrap();
        generate(keys.path(), "owner");
        let root = work.path();
        fs::create_dir_all(root.join("inbox/requests")).unwrap();
        fs::create_dir(root.join("trust")).unwrap();
        let public = fs::read_to_string(keys.path().join("owner.pub")).unwrap();
        fs::write(
            root.join("trust/allowed_signers"),
            format!("test-owner {public}"),
        )
        .unwrap();
        fs::write(
            root.join("workspace.config.yaml"),
            format!(
                "{CONFIG_PREFIX}{POLICY}{}",
                CONFIG.strip_prefix(CONFIG_PREFIX).unwrap()
            ),
        )
        .unwrap();
        Self { work, keys }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.work.path().join("inbox/requests").join(name)
    }

    pub(super) fn sign(&self, doc: &Value, key: &str, namespace: &str) {
        self.sign_bytes(&doc.to_string(), key, namespace);
    }

    fn sign_bytes(&self, bytes: &str, key: &str, namespace: &str) {
        let sig = self.file("sample.json.sig");
        if sig.exists() {
            fs::remove_file(sig).unwrap();
        }
        fs::write(self.file(FILE), bytes).unwrap();
        assert!(
            keygen(self.keys.path())
                .args(["-Y", "sign", "-f", key, "-n", namespace])
                .arg(self.file(FILE))
                .status()
                .unwrap()
                .success()
        );
    }

    pub(super) fn command(&self, name: &str) -> Command {
        let mut cmd = achan(self.work.path());
        cmd.args(["request", "intake", name, "--json"]);
        cmd
    }

    pub(super) fn populate(&self) {
        let root = self.work.path().join("inbox");
        let item = root.join("items/pending/PRIVATE_ITEM");
        fs::create_dir_all(item.join("raw")).unwrap();
        fs::write(item.join("raw/PRIVATE_FILENAME.txt"), BODY).unwrap();
        fs::write(
            item.join("manifest.yaml"),
            json!({
                "schema":"inbox-item/v1", "id":"PRIVATE_ITEM", "status":"pending",
                "channel":"incoming", "provider":"local", "kind":"file",
                "received_at":"2026-01-02T03:04:05Z", "dedupe_key":"PRIVATE_KEY",
                "text":"PRIVATE_MESSAGE_TEXT", "files":[{"path":"raw/PRIVATE_FILENAME.txt"}]
            })
            .to_string(),
        )
        .unwrap();
        fs::create_dir_all(root.join("_state")).unwrap();
        fs::write(
            root.join("_state/index.jsonl"),
            r#"{"event":"intake","item_id":"PRIVATE_ITEM","note":"PRIVATE_RECEIPT"}
{"event":"legacy","message":"PRIVATE_LEGACY"}"#,
        )
        .unwrap();
        fs::write(root.join("_state/sync-cursors.jsonl"),
            r#"{"schema":"sync-cursor/v1","channel":"incoming","last_run_at":"2026-01-02T03:04:05Z","account":"PRIVATE_ACCOUNT"}"#).unwrap();
    }

    fn query(&self, json: bool, code: i32) -> String {
        let mut command = achan(self.work.path());
        command.args(["request", "status", FILE]);
        if json {
            command.arg("--json");
        }
        let out = command.output().unwrap();
        for bytes in [&out.stdout, &out.stderr] {
            let text = String::from_utf8_lossy(bytes);
            for private in [
                "PRIVATE_",
                "incoming",
                "test-owner",
                FILE,
                "2026-01-02",
                "sha256:",
            ] {
                assert!(!text.contains(private), "sensitive status output");
            }
        }
        let error = String::from_utf8(out.stderr.clone()).unwrap();
        let text = check(out, code);
        if !json && code != 0 {
            assert!(text.is_empty());
            error
        } else {
            assert!(error.is_empty());
            text
        }
    }

    fn refuse_query(&self, reason: &str) -> String {
        let before = snapshot(self.work.path());
        let result: Value = serde_json::from_str(&self.query(true, 1)).unwrap();
        assert_eq!(result["ok"], false);
        assert_eq!(result["reason"], reason);
        assert_eq!(result.as_object().unwrap().len(), 3);
        let message = result["error"].as_str().unwrap();
        assert!(!message.is_empty());
        let human = self.query(false, 1);
        assert!(human.contains("achan:"));
        assert_eq!(before, snapshot(self.work.path()));
        message.to_owned()
    }

    fn refuse(&self, mut cmd: Command, reason: &str) -> String {
        let before = snapshot(self.work.path());
        let text = check(cmd.output().unwrap(), 1);
        let result: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(result["ok"], false);
        assert_eq!(result["reason"], reason);
        assert!(result["error"].as_str().is_some_and(|msg| !msg.is_empty()));
        assert!(!text.contains("test-owner") && !text.contains(FILE));
        assert_eq!(snapshot(self.work.path()), before);
        result["error"].as_str().unwrap().to_owned()
    }
}

const CONFIG_PREFIX: &str = "inbox:\n";

#[test]
fn status_projects_only_counts_and_state_and_consumes_unavailable_queries() {
    let f = Fixture::new();
    let root = f.work.path();
    let help = check(
        achan(root)
            .args(["help", "request", "status"])
            .output()
            .unwrap(),
        0,
    );
    assert!(help.contains("request status <file.json>"));
    let answer = |id, json| {
        f.sign(&status_document(id), "owner", NAMESPACE);
        let result = f.query(json, 0);
        f.refuse_query("duplicate");
        result
    };
    assert_eq!(
        serde_json::from_str::<Value>(&answer("PRIVATE_EMPTY", true)).unwrap(),
        json!({"state":"empty","counts":{"pending":0,"receipts":0,"cursors":0}})
    );
    f.populate();
    let items = root.join("inbox/items");
    let before = snapshot(&items);
    assert_eq!(
        serde_json::from_str::<Value>(&answer("PRIVATE_QUERY", true)).unwrap(),
        json!({"state":"pending","counts":{"pending":1,"receipts":2,"cursors":1}})
    );
    assert_eq!(
        answer("PRIVATE_HUMAN", false)
            .split_whitespace()
            .collect::<Vec<_>>(),
        [
            "State:",
            "pending",
            "Pending:",
            "1",
            "Receipts:",
            "2",
            "Cursors:",
            "1"
        ]
    );
    // Missing intake evidence forces the shared-lock retry during inspection.
    fs::remove_file(root.join("inbox/_state/index.jsonl")).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&answer("PRIVATE_NO_RECEIPT", true)).unwrap(),
        json!({"state":"unavailable"})
    );
    assert_eq!(
        answer("PRIVATE_UNHEALTHY", false)
            .split_whitespace()
            .collect::<Vec<_>>(),
        ["State:", "unavailable"]
    );
    assert_eq!(snapshot(&items), before);
    assert_eq!(
        fs::read_to_string(root.join(LEDGER))
            .unwrap()
            .lines()
            .count(),
        5
    );
}

#[test]
fn status_requires_verified_exact_content_and_shares_intake_replay_history() {
    let f = Fixture::new();
    f.populate();
    let doc = status_document(NATIVE_ID);
    fs::write(f.file(FILE), doc.to_string()).unwrap();
    f.refuse_query("unattributed");
    generate(f.keys.path(), "foreign");
    f.sign(&doc, "foreign", NAMESPACE);
    f.refuse_query("unauthorized");
    f.sign(&doc, "owner", NAMESPACE);
    fs::write(f.file(FILE), format!("{doc}\n")).unwrap();
    f.refuse_query("edited");
    for (field, value, reason) in [
        ("identity", json!("PRIVATE_OTHER"), "unauthorized"),
        ("forwarded", json!(true), "forwarded"),
        ("edited", json!(true), "edited"),
        ("fingerprint", json!("PRIVATE_WRONG"), "edited"),
        ("selector", json!("PRIVATE_ITEM"), "malformed"),
    ] {
        let mut changed = doc.clone();
        changed[field] = value;
        f.sign(&changed, "owner", NAMESPACE);
        f.refuse_query(reason);
    }
    let mut expired = doc.clone();
    let now = Utc::now();
    expired["created_at"] = json!((now - TimeDelta::minutes(5)).to_rfc3339());
    expired["expires_at"] = json!((now - TimeDelta::minutes(1)).to_rfc3339());
    f.sign(&expired, "owner", NAMESPACE);
    f.refuse_query("expired");
    let mut long = doc.clone();
    long["expires_at"] = json!((now + TimeDelta::hours(2)).to_rfc3339());
    f.sign(&long, "owner", NAMESPACE);
    f.refuse_query("lifetime_too_long");
    for content in ["Status", " status", "status\n", "status PRIVATE_ITEM", BODY] {
        let mut intake = document();
        intake["content"] = json!(content);
        intake["fingerprint"] = json!(format!("sha256:{:x}", Sha256::digest(content.as_bytes())));
        f.sign(&intake, "owner", NAMESPACE);
        f.refuse_query("wrong_operation");
    }
    f.sign(&doc, "owner", NAMESPACE);
    f.refuse(f.command(FILE), "wrong_operation");
    f.query(true, 0);
    f.sign(&document(), "owner", NAMESPACE);
    f.refuse(f.command(FILE), "duplicate");
    let mut intake = document();
    intake["id"] = json!("PRIVATE_INTAKE");
    f.sign(&intake, "owner", NAMESPACE);
    check(f.command(FILE).output().unwrap(), 0);
    f.sign(&status_document("PRIVATE_INTAKE"), "owner", NAMESPACE);
    f.refuse_query("duplicate");
}

#[test]
fn workspace_config_diagnostics_preserve_request_refusals() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("workspace.config.yaml");
    let missing =
        "workspace.config.yaml not found, run from the workspace root or pass --workspace";
    let invalid = "invalid workspace configuration, check workspace.config.yaml";
    let verify = |root: &str, expected: &str| {
        let run = |args: &[&str]| {
            achan(dir.path())
                .args(["--workspace", root])
                .args(args)
                .output()
                .unwrap()
        };
        for action in ["intake", "status"] {
            let out = run(&["request", action, FILE, "--json"]);
            assert!(out.stderr.is_empty());
            assert_eq!(
                check(out, 1),
                concat!(
                    r#"{"error":"invalid workspace configuration, check workspace.config.yaml","ok":false,"reason":"configuration"}"#,
                    "\n"
                )
            );
        }
        for (args, code) in [
            (&["doctor", "--json"][..], 1),
            (&["doctor", "--receipts", "--json"], 1),
            (&["status", "--json"], 0),
            (&["status", "--channels", "--json"], 0),
        ] {
            let text = check(run(args), code);
            let result: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(result, json!({"ok":false, "error":expected}));
        }
        let out = run(&["drop", "import", SECRET, "--channel", "incoming"]);
        let message = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            message.split_whitespace().collect::<Vec<_>>().join(" "),
            format!("achan: command failed: {expected}")
        );
        assert!(check(out, 1).is_empty());
    };
    verify("private-missing-root", missing);
    verify(".", missing);
    assert!(snapshot(dir.path()).is_empty());
    fs::create_dir(&config).unwrap();
    verify(".", invalid);
    fs::remove_dir(&config).unwrap();
    for contents in ["inbox: [", "inbox: {root: inbox, channels: {}}"] {
        fs::write(&config, contents).unwrap();
        verify(".", invalid);
    }
}

#[test]
fn drop_path_io_identifies_the_entry_only_in_local_diagnostics() {
    let f = Fixture::new();
    let root = f.work.path();
    let config = root.join("workspace.config.yaml");
    let valid = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        valid.replace("drop/incoming", "drop/incoming/nested"),
    )
    .unwrap();
    fs::create_dir(root.join("inbox/drop")).unwrap();
    fs::write(root.join("inbox/drop/incoming"), SECRET).unwrap();
    let message = f.refuse(f.command(FILE), "io");
    assert!(message.contains("inbox.channels.incoming.drop_paths[0]"));
    assert!(message.contains("access"));
    let doctor = check(achan(root).args(["doctor", "--json"]).output().unwrap(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(&doctor).unwrap()["error"],
        message
    );
    assert!(f.refuse_query("io").contains("access"));
}

#[test]
fn workspace_load_io_is_distinct_from_invalid_configuration_for_both_commands() {
    let f = Fixture::new();
    // A regular file used as a parent triggers an I/O error even when running as root.
    fs::write(f.work.path().join("inbox/items"), SECRET).unwrap();
    f.refuse(f.command(FILE), "io");
    f.refuse_query("io");
    fs::write(f.work.path().join("workspace.config.yaml"), "inbox: [").unwrap();
    f.refuse(f.command(FILE), "configuration");
    f.refuse_query("configuration");
}

#[test]
fn owner_request_root_checks_only_the_part_below_the_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("작업");
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let config = root.join("workspace.config.yaml");
    let doctor = |inbox: &Path, policy: &str, code| {
        let contents = CONFIG.replace(
            "  root: inbox",
            &format!("{policy}  root: {}", serde_json::to_string(inbox).unwrap()),
        );
        fs::write(&config, contents).unwrap();
        let before = snapshot(&root);
        let text = check(
            achan(&root).args(["doctor", "--json"]).output().unwrap(),
            code,
        );
        assert_eq!(snapshot(&root), before);
        serde_json::from_str::<Value>(&text).unwrap()
    };
    for base in [Path::new(""), root.as_path()] {
        let inbox = base.join("nested/Keys/inbox");
        let result = doctor(&inbox, POLICY, 1);
        assert_eq!(result["ok"], false);
        assert_eq!(
            result["error"],
            "Invalid inbox.root. With owner_requests enabled, use only ASCII characters."
        );
        assert_eq!(doctor(&inbox, "", 0)["ok"], true);
        assert_eq!(
            doctor(&base.join("nested/keys/inbox"), POLICY, 0)["ok"],
            true
        );
    }
}

#[test]
fn owner_request_failures_use_the_same_guidance_for_both_commands() {
    let f = Fixture::new();
    let root = f.work.path();
    let config = root.join("workspace.config.yaml");
    let enabled = fs::read(&config).unwrap();
    // A directory at the lock filename reliably prevents opening it for writing.
    fs::create_dir_all(root.join("inbox/_state/achan.lock")).unwrap();
    for (action, doc) in [
        ("intake", document()),
        ("status", status_document(NATIVE_ID)),
    ] {
        f.sign(&doc, "owner", NAMESPACE);
        for (settings, reason, message) in [
            (
                CONFIG.as_bytes(),
                "configuration",
                "Owner requests are not configured safely. Check the owner, signer list and inbox paths.",
            ),
            (
                enabled.as_slice(),
                "io",
                "Cannot confirm that the owner request was recorded. Check storage and the replay ledger before retrying.",
            ),
        ] {
            fs::write(&config, settings).unwrap();
            let before = snapshot(root);
            let run = || {
                let mut cmd = achan(root);
                cmd.args(["request", action, FILE]);
                cmd
            };
            let text = check(run().arg("--json").output().unwrap(), 1);
            let result: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(result, json!({"ok":false,"reason":reason,"error":message}));
            let human = run().output().unwrap();
            let error = String::from_utf8_lossy(&human.stderr)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            assert!(error.contains(message));
            assert!(check(human, 1).is_empty());
            assert_eq!(snapshot(root), before);
        }
    }
}

#[test]
fn owner_requests_require_ascii_layout_paths_and_keep_channel_diagnostics_private() {
    let f = Fixture::new();
    let root = f.work.path();
    let config = root.join("workspace.config.yaml");
    let valid = fs::read_to_string(&config).unwrap();
    for (original, replacement, field) in [
        ("drop/incoming", "drop/État", "incoming.drop_paths[0]"),
        (
            "_state/index.jsonl",
            "_state/owner-requeſts.jsonl",
            "inbox.paths.receipts",
        ),
        (
            "paths:\n",
            "paths:\n    cursors: _state/owner-requeſts.jsonl\n",
            "inbox.paths.cursors",
        ),
        (
            "trust/allowed_signers",
            "truſt/allowed_signers",
            "inbox.owner_requests.allowed_signers",
        ),
        ("state: _state", "state: _État", "state"),
        ("pending: items/pending", "pending: items/대기", "pending"),
        ("paths:\n", "paths:\n    done: items/완료\n", "done"),
        ("paths:\n", "paths:\n    failed: items/실패\n", "failed"),
        (
            "paths:\n",
            "paths:\n    duplicate: items/중복\n",
            "duplicate",
        ),
        ("paths:\n", "paths:\n    rejected: items/거부\n", "rejected"),
    ] {
        let changed = valid.replacen(original, replacement, 1);
        fs::write(&config, &changed).unwrap();
        let message = f.refuse(f.command(FILE), "configuration");
        assert!(message.contains("ASCII") && message.contains(field));
        assert!(f.refuse_query("configuration").contains("ASCII"));
        fs::write(
            &config,
            valid.replace(POLICY, "").replacen(original, replacement, 1),
        )
        .unwrap();
        check(achan(root).arg("doctor").output().unwrap(), 0);
    }
    fs::write(
        config,
        valid
            .replace("state: _state", "state: _État")
            .replace("drop/incoming", "_état"),
    )
    .unwrap();
    f.refuse(f.command(FILE), "configuration");
    f.refuse_query("configuration");
}

#[test]
fn records_once_across_races_renames_and_resigning() {
    let f = Fixture::new();
    let root = f.work.path();
    f.sign(&document(), "owner", NAMESPACE);
    let original = snapshot(&root.join("inbox/requests"));
    let children: Vec<_> = (0..2)
        .map(|_| {
            f.command(FILE)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let mut outputs: Vec<_> = children
        .into_iter()
        .map(|child| child.wait_with_output().unwrap())
        .collect();
    outputs.sort_by_key(|o| o.status.code());
    let success = check(outputs.remove(0), 0);
    assert_eq!(
        serde_json::from_str::<Value>(&success).unwrap(),
        json!({"ok":true,"outcome":"recorded"})
    );
    let refusal = check(outputs.remove(0), 1);
    assert_eq!(
        serde_json::from_str::<Value>(&refusal).unwrap()["reason"],
        "duplicate"
    );
    assert_eq!(snapshot(&root.join("inbox/requests")), original);
    let log = fs::read_to_string(root.join(LEDGER)).unwrap();
    assert_eq!(log.lines().count(), 1);
    let entry: Value = serde_json::from_str(&log).unwrap();
    assert_eq!(entry["fingerprint"], document()["fingerprint"]);
    assert_eq!(
        entry["id_hash"],
        format!("sha256:{:x}", Sha256::digest(NATIVE_ID.as_bytes()))
    );
    for private in [BODY, NATIVE_ID, "test-owner", FILE] {
        assert!(!log.contains(private));
    }
    assert!(!root.join("inbox/items").exists());
    assert!(!root.join("inbox/_state/index.jsonl").exists());
    f.refuse(f.command(FILE), "duplicate");
    fs::copy(f.file(FILE), f.file("copy.json")).unwrap();
    fs::copy(f.file("sample.json.sig"), f.file("copy.json.sig")).unwrap();
    f.refuse(f.command("copy.json"), "duplicate");
    let now = Utc::now();
    let mut revised = timed_document(now, now + TimeDelta::minutes(5));
    f.sign(&revised, "owner", NAMESPACE);
    f.refuse(f.command(FILE), "duplicate");
    revised["content"] = json!(SECRET);
    revised["fingerprint"] = json!(format!("sha256:{:x}", Sha256::digest(SECRET.as_bytes())));
    f.sign(&revised, "owner", NAMESPACE);
    f.refuse(f.command(FILE), "duplicate");
    revised = document();
    revised["id"] = json!("second");
    f.sign(&revised, "owner", NAMESPACE);
    check(f.command(FILE).output().unwrap(), 0);
    let next = fs::read_to_string(root.join(LEDGER)).unwrap();
    assert!(next.starts_with(&log));
    assert_eq!(next.lines().count(), 2);
    for broken in [
        format!("{next}broken"),
        format!("{log}{log}"),
        String::new(),
    ] {
        fs::write(root.join(LEDGER), broken).unwrap();
        f.refuse(f.command(FILE), "ledger");
    }
}

#[test]
fn requires_named_fields_once_and_explains_refusals_without_echoing_input() {
    let f = Fixture::new();
    let root = f.work.path();
    let help = check(
        achan(root)
            .args(["request", "intake", "--help"])
            .output()
            .unwrap(),
        0,
    );
    assert!(help.contains("request intake <file.json>"));
    let doc = document();
    let array = json!([
        doc["schema"],
        doc["id"],
        doc["identity"],
        doc["created_at"],
        doc["expires_at"],
        false,
        false,
        doc["content"],
        doc["fingerprint"]
    ]);
    let duplicate = doc.to_string().replacen('{', r#"{"forwarded":true,"#, 1);
    for bytes in [array.to_string(), duplicate] {
        f.sign_bytes(&bytes, "owner", NAMESPACE);
        f.refuse(f.command(FILE), "malformed");
    }
    let before = snapshot(root);
    let out = achan(root)
        .args(["request", "intake", FILE])
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains("Invalid request record") && error.contains("Check the schema"));
    assert!(!error.contains(FILE) && !error.contains("test-owner"));
    assert!(check(out, 1).is_empty());
    assert_eq!(before, snapshot(root));
}

#[test]
fn rejects_unattributed_foreign_edited_and_forwarded_input_without_writes() {
    let f = Fixture::new();
    let mut doc = document();
    fs::write(f.file(FILE), doc.to_string()).unwrap();
    f.refuse(f.command(FILE), "unattributed");
    generate(f.keys.path(), "foreign");
    f.sign(&doc, "foreign", NAMESPACE);
    f.refuse(f.command(FILE), "unauthorized");
    f.sign(&doc, "owner", "git");
    f.refuse(f.command(FILE), "edited");
    f.sign(&doc, "owner", NAMESPACE);
    fs::write(f.file(FILE), format!("{doc}\n")).unwrap();
    f.refuse(f.command(FILE), "edited");
    doc["content"] = json!(SECRET);
    f.sign(&doc, "owner", NAMESPACE);
    f.refuse(f.command(FILE), "edited");
    for (field, value, reason) in [
        ("id", json!(" "), "malformed"),
        ("schema", json!("owner-request/v2"), "malformed"),
        ("identity", json!("foreign"), "unauthorized"),
        ("forwarded", json!(true), "forwarded"),
        ("edited", json!(true), "edited"),
        ("created_at", json!("bad-time"), "malformed"),
        ("extra", json!(SECRET), "malformed"),
    ] {
        let mut changed = document();
        changed[field] = value;
        f.sign(&changed, "owner", NAMESPACE);
        f.refuse(f.command(FILE), reason);
    }
}

#[test]
fn enforces_one_hour_lifetime_without_rounding_or_consuming_refused_ids() {
    let f = Fixture::new();
    let now = Utc::now();
    let minute = TimeDelta::minutes(1);
    for (created, expires, reason) in [
        (now - minute * 2, now - minute, "expired"),
        (now, now, "malformed"),
        (now, now - minute, "malformed"),
        (now + minute * 5, now + minute * 10, "future"),
    ] {
        f.sign(&timed_document(created, expires), "owner", NAMESPACE);
        f.refuse(f.command(FILE), reason);
    }
    let limit = now + TimeDelta::seconds(3600);
    for excess in [TimeDelta::seconds(1), TimeDelta::nanoseconds(1)] {
        f.sign(&timed_document(now, limit + excess), "owner", NAMESPACE);
        let message = f.refuse(f.command(FILE), "lifetime_too_long");
        assert!(message.contains("1 hour"));
    }
    f.sign(&timed_document(now, limit), "owner", NAMESPACE);
    check(f.command(FILE).output().unwrap(), 0);
    f.refuse(f.command(FILE), "duplicate");
}

#[test]
fn requires_separate_request_and_trust_locations() {
    let f = Fixture::new();
    f.sign(&document(), "owner", NAMESPACE);
    for name in [
        "../drop/incoming/sample.json",
        "sub/sample.json",
        "/sample.json",
    ] {
        f.refuse(f.command(name), "location");
    }
    let config = f.work.path().join("workspace.config.yaml");
    let valid = fs::read_to_string(&config).unwrap();
    for bad in [
        CONFIG.to_owned(),
        valid.replace("drop/incoming", "requests/nested"),
        valid.replace("items/pending", "requests"),
        valid.replace("_state/index.jsonl", "_state/owner-requests.jsonl"),
        valid.replace("trust/allowed_signers", "inbox/requests/signers"),
        valid.replace("trust/allowed_signers", "../signers"),
    ] {
        fs::write(&config, bad).unwrap();
        f.refuse(f.command(FILE), "configuration");
    }
}

#[test]
fn unsafe_drop_errors_point_to_the_channel_entry_and_rule_without_echoing_paths() {
    let f = Fixture::new();
    let root = f.work.path();
    let config = root.join("workspace.config.yaml");
    let valid = fs::read_to_string(&config).unwrap();
    for (path, rule) in [
        ("/SYNTHETIC_SECRET", "relative"),
        ("../SYNTHETIC_SECRET", "relative"),
        ("requests/nested", "requests"),
        ("_state", "state"),
        ("items/pending/drop", "pending"),
        ("items/done", "terminal"),
        ("items/rejected/drop", "terminal"),
    ] {
        fs::write(
            &config,
            valid.replace("drop/cloud", &format!("drop/cloud, {path}")),
        )
        .unwrap();
        let before = snapshot(root);
        let message = f.refuse(f.command(FILE), "configuration");
        assert!(message.contains("inbox.channels.cloud.drop_paths[1]"));
        assert!(message.contains(rule));
        for (cmd, code) in [("doctor", 1), ("status", 0)] {
            let text = check(achan(root).args([cmd, "--json"]).output().unwrap(), code);
            let result: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(result["ok"], false);
            assert_eq!(result["error"], message);
        }
        assert_eq!(before, snapshot(root));
    }
    // Without the opt-in policy, preserve the existing workspace behavior.
    fs::write(&config, CONFIG.replace("drop/cloud", "/SYNTHETIC_SECRET")).unwrap();
    check(achan(root).arg("doctor").output().unwrap(), 0);
}

#[cfg(unix)]
#[test]
fn refuses_symlinks_non_files_and_unavailable_verifiers() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let f = Fixture::new();
    f.sign(&document(), "owner", NAMESPACE);
    let mut cmd = f.command(FILE);
    cmd.env("PATH", f.keys.path());
    f.refuse(cmd, "verifier_unavailable");
    let stub = f.keys.path().join("ssh-keygen");
    fs::write(&stub, "#!/bin/sh\necho SYNTHETIC_SECRET >&2\nexit 1\n").unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).unwrap();
    let mut cmd = f.command(FILE);
    cmd.env("PATH", f.keys.path());
    f.refuse(cmd, "verifier_unavailable");
    for (file, reason) in [
        (f.file(FILE), "location"),
        (f.file("sample.json.sig"), "unattributed"),
        (f.work.path().join("trust/allowed_signers"), "configuration"),
    ] {
        let saved = f.keys.path().join("saved");
        fs::rename(&file, &saved).unwrap();
        symlink(&saved, &file).unwrap();
        f.refuse(f.command(FILE), reason);
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        f.refuse(f.command(FILE), reason);
        fs::remove_dir(&file).unwrap();
        fs::rename(&saved, &file).unwrap();
    }
    let drop_dir = f.work.path().join("inbox/drop");
    fs::create_dir(&drop_dir).unwrap();
    symlink(f.file(""), drop_dir.join("incoming")).unwrap();
    let message = f.refuse(f.command(FILE), "configuration");
    assert!(message.contains("inbox.channels.incoming.drop_paths[0]"));
    assert!(message.contains("symlink"));
    let out = achan(f.work.path())
        .args(["request", "intake", FILE])
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains("inbox.channels.incoming.drop_paths[0]"));
    assert!(error.contains("symlink"));
    assert!(check(out, 1).is_empty());
}
