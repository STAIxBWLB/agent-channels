use super::*;
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::process::Stdio;

const NAMESPACE: &str = "achan-owner-request";
const FILE: &str = "sample.json";
const LEDGER: &str = "inbox/_state/owner-requests.jsonl";
const POLICY: &str =
    "  owner_requests:\n    identity: test-owner\n    allowed_signers: trust/allowed_signers\n";

struct Fixture {
    work: TempDir,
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

fn document() -> Value {
    let created = Utc::now();
    timed_document(created, created + TimeDelta::minutes(10))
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
    fn new() -> Self {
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

    fn sign(&self, doc: &Value, key: &str, namespace: &str) {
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

    fn command(&self, name: &str) -> Command {
        let mut cmd = achan(self.work.path());
        cmd.args(["request", "intake", name, "--json"]);
        cmd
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
