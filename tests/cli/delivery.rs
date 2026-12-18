//! End-to-end CLI checks with a disposable signer outside the workspace.
use super::*;
use chrono::{TimeDelta, Utc};
use image::{ImageFormat, Rgb, RgbImage};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::Cursor;
use std::process::Stdio;

const NS: &str = "achan-delivery-approval";
const FILE: &str = "sample.json";
const ID: &str = "example-1";
const PNG: &str = "PRIVATE_FILE.png";
const CC: &str = "audit@example.invalid";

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

fn png(color: u8, metadata: bool) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    RgbImage::from_pixel(2, 2, Rgb([color, 0, 0]))
        .write_to(&mut out, ImageFormat::Png)
        .unwrap();
    let mut bytes = out.into_inner();
    if metadata {
        // A valid text chunk immediately after IHDR.
        let payload = format!("Author\0{SECRET}");
        let mut chunk = (payload.len() as u32).to_be_bytes().to_vec();
        chunk.extend(b"tEXt");
        chunk.extend(payload.as_bytes());
        chunk.extend(crc32fast::hash(&chunk[4..]).to_be_bytes());
        bytes.splice(33..33, chunk);
    }
    bytes
}

fn result(out: Output, code: i32) -> Value {
    for stream in [&out.stdout, &out.stderr] {
        let text = String::from_utf8_lossy(stream);
        for marker in ["PRIVATE_", "test-owner", "@example.invalid", "ssh-ed25519"] {
            assert!(!text.contains(marker), "private output");
        }
    }
    let response: Value = serde_json::from_str(&check(out, code)).unwrap();
    assert_eq!(response["ok"], code == 0);
    response
}

struct Fixture {
    work: TempDir,
    keys: TempDir,
    request: Value,
    policy: Value,
}

impl Fixture {
    fn new() -> Self {
        let work = fixture();
        let keys = tempfile::tempdir().unwrap();
        for dir in [
            "delivery/requests",
            "delivery/files",
            "delivery/approvals",
            "operator",
        ] {
            fs::create_dir_all(work.path().join(dir)).unwrap();
        }
        generate(keys.path(), "owner");
        let public = fs::read_to_string(keys.path().join("owner.pub")).unwrap();
        fs::write(
            work.path().join("operator/allowed_signers"),
            format!("test-owner {public}"),
        )
        .unwrap();
        let expires = Utc::now() + TimeDelta::minutes(10);
        let request = json!({
            "schema":"achan-delivery/v1", "operation_id":ID,
            "provider":"kakao", "account":"fixture", "action":"message.send",
            "recipients":["PRIVATE_ROOM"], "cc":[], "body":BODY,
            "attachments":[], "expires_at":expires.to_rfc3339()
        });
        let policy = json!({
            "schema":"achan-delivery-policy/v1", "revision":"one",
            "principal":"test-owner", "required_cc":[],
            "utc_offset_minutes":0, "quiet_hours":null
        });
        let f = Self {
            work,
            keys,
            request,
            policy,
        };
        f.save();
        f
    }

    fn mail() -> Self {
        let mut f = Self::new();
        f.request["provider"] = json!("fixture");
        f.request["action"] = json!("mail.send");
        f.request["recipients"] = json!(["recipient@example.invalid"]);
        f.request["cc"] = json!([CC]);
        f.policy["required_cc"] = json!([CC]);
        f.request["attachments"] = json!([PNG]);
        fs::write(f.path("files").join(PNG), png(1, false)).unwrap();
        f.save();
        f
    }

    fn path(&self, name: &str) -> PathBuf {
        self.work.path().join("delivery").join(name)
    }

    fn state(&self) -> PathBuf {
        self.path("state")
            .join(format!("{:x}", Sha256::digest(ID.as_bytes())))
    }

    fn save(&self) {
        fs::write(self.path("requests").join(FILE), self.request.to_string()).unwrap();
        fs::write(
            self.work.path().join("operator/delivery.json"),
            self.policy.to_string(),
        )
        .unwrap();
    }

    fn command(&self, verb: &str, file: &str) -> Command {
        let mut cmd = achan(self.work.path());
        cmd.env("HOME", self.work.path())
            .env_remove("SSH_AUTH_SOCK")
            .args([verb, file, "--json"]);
        cmd
    }

    fn run(&self, verb: &str, code: i32) -> Value {
        result(self.command(verb, FILE).output().unwrap(), code)
    }

    fn no_dispatch(&self) {
        for name in ["intent.json", "receipt.json"] {
            assert!(!self.state().join(name).exists(), "unexpected {name}");
        }
    }

    fn refuse(&self, verb: &str, reasons: &[&str]) {
        let reply = self.run(verb, 1);
        assert!(
            reasons.contains(&reply["reason"].as_str().unwrap()),
            "{reply:?}"
        );
        self.no_dispatch();
    }

    fn prepare(&self) -> Value {
        let prepared = self.run("prepare", 0);
        assert_eq!(prepared["outcome"], "prepared");
        let hash = prepared["fingerprint"]
            .as_str()
            .unwrap()
            .strip_prefix("sha256:")
            .unwrap();
        assert!(hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(self.state().join("prepared.json").is_file());
        self.no_dispatch();
        json!({
            "schema":"achan-approval/v1", "surface":"human",
            "operation_id":ID, "fingerprint":prepared["fingerprint"],
            "issued_at":Utc::now().to_rfc3339(), "expires_at":self.request["expires_at"]
        })
    }

    fn sign(&self, approval: &Value, key: &str, namespace: &str) {
        let doc = self.path("approvals").join(FILE);
        let sig = self.path("approvals/sample.json.sig");
        if sig.exists() {
            fs::remove_file(sig).unwrap();
        }
        fs::write(&doc, approval.to_string()).unwrap();
        assert!(
            keygen(self.keys.path())
                .args(["-Y", "sign", "-f", key, "-n", namespace])
                .arg(doc)
                .status()
                .unwrap()
                .success()
        );
    }

    fn approved(&self) {
        self.sign(&self.prepare(), "owner", NS);
    }
}

#[test]
fn requires_separate_human_proof_bound_to_the_prepared_operation() {
    let f = Fixture::new();
    f.refuse("send", &["not_prepared"]);
    let approval = f.prepare();
    f.refuse("send", &["missing_approval"]);

    generate(f.keys.path(), "other");
    for (key, namespace) in [("owner", "achan-owner-request"), ("other", NS)] {
        f.sign(&approval, key, namespace);
        f.refuse("send", &["invalid_approval"]);
    }
    for (field, value) in [
        ("surface", json!("chat")),
        ("surface", json!("mcp")),
        ("operation_id", json!("example-2")),
        ("fingerprint", json!(format!("sha256:{}", "0".repeat(64)))),
        (
            "issued_at",
            json!((Utc::now() - TimeDelta::minutes(7)).to_rfc3339()),
        ),
        (
            "issued_at",
            json!((Utc::now() + TimeDelta::minutes(2)).to_rfc3339()),
        ),
    ] {
        let mut wrong = approval.clone();
        wrong[field] = value;
        f.sign(&wrong, "owner", NS);
        f.refuse("send", &["invalid_approval"]);
    }
    f.sign(&approval, "owner", NS);
    fs::write(f.path("approvals").join(FILE), format!("{approval}\n")).unwrap();
    f.refuse("send", &["invalid_approval"]);
    f.sign(&approval, "owner", NS);
    assert_eq!(f.run("send", 0)["outcome"], "simulated");
}

#[test]
fn rejects_expired_requests_and_expired_approvals() {
    let mut f = Fixture::new();
    let now = Utc::now();
    f.request["expires_at"] = json!((now - TimeDelta::minutes(1)).to_rfc3339());
    f.save();
    f.refuse("prepare", &["expired"]);
    f.request["expires_at"] = json!((now + TimeDelta::minutes(10)).to_rfc3339());
    f.save();
    let mut approval = f.prepare();
    approval["issued_at"] = json!((now - TimeDelta::minutes(2)).to_rfc3339());
    approval["expires_at"] = json!((now - TimeDelta::minutes(1)).to_rfc3339());
    f.sign(&approval, "owner", NS);
    f.refuse("send", &["expired", "invalid_approval"]);
}

#[test]
fn malformed_operator_policy_and_duplicate_targets_are_refused() {
    let mut f = Fixture::mail();
    f.policy["quiet_hours"] = json!({"start":"28:00","end":"03:00"});
    f.save();
    f.refuse("prepare", &["invalid_policy"]);
    f.policy["quiet_hours"] = Value::Null;
    f.request["recipients"] = json!(["recipient@example.invalid", "recipient@example.invalid"]);
    f.save();
    f.refuse("prepare", &["invalid_input"]);
}

#[test]
fn quiet_hours_defer_even_a_signed_request() {
    let mut f = Fixture::new();
    let now = Utc::now();
    f.policy["quiet_hours"] = json!({
        "start":(now - TimeDelta::hours(2)).format("%H:%M").to_string(),
        "end":(now + TimeDelta::hours(2)).format("%H:%M").to_string(),
    });
    f.save();
    f.approved();
    f.refuse("send", &["quiet_hours"]);
}

#[test]
fn rejects_missing_cc_and_reinspects_the_exact_file_at_send() {
    let mut f = Fixture::mail();
    f.request["cc"] = json!([]);
    f.save();
    f.refuse("prepare", &["missing_cc"]);
    f.request["cc"] = json!([CC]);
    f.save();
    let file = f.path("files").join(PNG);
    for data in [png(1, true), b"invalid PNG".to_vec()] {
        fs::write(&file, data).unwrap();
        f.refuse("prepare", &["unclean_attachment"]);
    }
    fs::write(&file, png(1, false)).unwrap();
    f.approved();
    fs::write(&file, png(1, true)).unwrap();
    f.refuse("send", &["unclean_attachment", "changed"]);
    fs::write(&file, png(2, false)).unwrap();
    f.refuse("send", &["changed"]);
    fs::write(&file, png(1, false)).unwrap();
    f.request["cc"] = json!([]);
    f.save();
    f.refuse("send", &["missing_cc", "changed"]);
    f.request["cc"] = json!([CC]);
    f.save();
    assert_eq!(f.run("send", 0)["outcome"], "simulated");
}

#[test]
fn signed_payload_cannot_be_retargeted_or_reused_after_policy_changes() {
    let mut f = Fixture::mail();
    f.approved();
    let original = f.request.clone();
    let state = snapshot(&f.state());
    for (field, value) in [
        ("recipients", json!(["other@example.invalid"])),
        ("cc", json!([CC, "extra@example.invalid"])),
        ("account", json!("PRIVATE_OTHER")),
        ("body", json!("PRIVATE_CHANGED")),
        ("attachments", json!([])),
        (
            "expires_at",
            json!((Utc::now() + TimeDelta::minutes(5)).to_rfc3339()),
        ),
        ("action", json!("mail.draft")),
        ("provider", json!("gws")),
    ] {
        f.request = original.clone();
        f.request[field] = value;
        f.save();
        f.refuse(
            "send",
            &[
                "changed",
                "unsupported",
                "invalid_input",
                "invalid_approval",
            ],
        );
        assert_eq!(snapshot(&f.state()), state, "{field}");
    }
    f.request = original;
    f.policy["revision"] = json!("two");
    f.save();
    f.refuse("send", &["changed", "invalid_approval"]);
    f.policy["revision"] = json!("one");
    f.save();
    assert_eq!(f.run("send", 0)["outcome"], "simulated");
}

#[test]
fn kakao_refuses_any_attachment_before_and_after_approval() {
    let mut f = Fixture::new();
    fs::write(f.path("files").join(PNG), png(1, false)).unwrap();
    f.request["attachments"] = json!([PNG]);
    f.save();
    f.refuse("prepare", &["unsupported", "invalid_input"]);
    f.request["attachments"] = json!([]);
    f.save();
    f.approved();
    f.request["attachments"] = json!([PNG]);
    f.save();
    f.refuse("send", &["unsupported", "invalid_input", "changed"]);
}

#[test]
fn two_senders_leave_one_stable_receipt_even_after_approval_removal() {
    let f = Fixture::new();
    f.approved();
    let first = f
        .command("send", FILE)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let second = f.command("send", FILE).output().unwrap();
    let replies = [first.wait_with_output().unwrap(), second].map(|out| result(out, 0));
    let mut outcomes = replies
        .each_ref()
        .map(|reply| reply["outcome"].as_str().unwrap());
    outcomes.sort_unstable();
    assert_eq!(outcomes, ["replayed", "simulated"]);
    let state = f.state();
    let before = snapshot(&state);
    let receipt: Value = serde_json::from_slice(&before[&state.join("receipt.json")]).unwrap();
    assert!(receipt.is_object());
    fs::remove_file(f.path("approvals").join(FILE)).unwrap();
    fs::remove_file(f.path("approvals/sample.json.sig")).unwrap();
    assert_eq!(f.run("send", 0)["outcome"], "replayed");
    assert_eq!(snapshot(&state), before);
}

#[test]
fn refuses_request_and_attachment_traversal_without_writing_an_intent() {
    let mut f = Fixture::mail();
    fs::copy(f.path("requests").join(FILE), f.path(FILE)).unwrap();
    let result = result(f.command("prepare", "../sample.json").output().unwrap(), 1);
    assert_eq!(result["reason"], "invalid_input");
    fs::copy(f.path("files").join(PNG), f.path(PNG)).unwrap();
    f.request["attachments"] = json!([format!("../{PNG}")]);
    f.save();
    f.refuse("prepare", &["invalid_input", "unclean_attachment"]);
    assert!(!f.state().join("prepared.json").exists());
}

#[cfg(unix)]
#[test]
fn valid_bytes_outside_the_workspace_cannot_be_substituted_with_links() {
    use std::os::unix::fs::symlink;
    let f = Fixture::mail();
    let root = tempfile::tempdir().unwrap();
    let replace = |path: &Path| {
        let outside = root.path().join(path.file_name().unwrap());
        fs::rename(path, &outside).unwrap();
        symlink(&outside, path).unwrap();
        outside
    };
    let restore = |outside: &Path, path: &Path| {
        fs::remove_file(path).unwrap();
        fs::rename(outside, path).unwrap();
    };
    let request = f.path("requests").join(FILE);
    let outside = replace(&request);
    f.refuse("prepare", &["invalid_input"]);
    restore(&outside, &request);
    let attachment = f.path("files").join(PNG);
    let outside = replace(&attachment);
    f.refuse("prepare", &["unclean_attachment", "invalid_input"]);
    restore(&outside, &attachment);
    f.approved();
    let approval = f.path("approvals").join(FILE);
    let outside = replace(&approval);
    f.refuse(
        "send",
        &["invalid_approval", "missing_approval", "invalid_input"],
    );
    restore(&outside, &approval);
    let signature = f.path("approvals/sample.json.sig");
    replace(&signature);
    f.refuse("send", &["invalid_approval", "missing_approval"]);
}

#[test]
fn no_approval_or_send_authority_is_published_through_mcp() {
    let tmp = fixture();
    let text = check(
        achan(tmp.path())
            .args(["manifest", "--json"])
            .output()
            .unwrap(),
        0,
    );
    let manifest: Value = serde_json::from_str(&text).unwrap();
    let tools = manifest["mcp"]["tools"].as_array().unwrap();
    assert!(!tools.is_empty());
    for tool in tools {
        assert_eq!(tool["readOnly"], true);
        let name = tool["name"].as_str().unwrap();
        assert!(!name.contains("approv") && !name.contains("send"));
    }
}

#[test]
fn prepared_fingerprint_is_reproducible_and_binds_clean_file_bytes() {
    let f = Fixture::mail();
    let approval = f.prepare();
    let bytes = fs::read(f.state().join("prepared.json")).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains(BODY));
    let prepared: Value = serde_json::from_slice(&bytes).unwrap();
    let plan = &prepared["delivery"];
    let digest = |data: &[u8]| format!("sha256:{:x}", Sha256::digest(data));
    assert_eq!(
        digest(&serde_json::to_vec(plan).unwrap()),
        approval["fingerprint"]
    );
    assert_eq!(prepared["fingerprint"], approval["fingerprint"]);
    assert_eq!(plan["body_hash"], digest(BODY.as_bytes()));
    assert_eq!(
        plan["attachments"][0]["sha256"],
        digest(&fs::read(f.path("files").join(PNG)).unwrap())
    );
    assert_eq!(plan["attachments"][0]["report"]["clean"], true);
    assert_eq!(
        plan["attachments"][0]["report"]["contract"],
        "doc-sanitize-report-v1"
    );
    assert_eq!(plan["recipients"], f.request["recipients"]);
    assert_eq!(plan["cc"], f.request["cc"]);
    f.sign(&approval, "owner", NS);
    fs::write(f.state().join("prepared.json"), b"{}").unwrap();
    f.refuse("send", &["changed", "held"]);
}

#[test]
fn local_trust_and_policy_are_required_even_with_a_valid_detached_signature() {
    let mut f = Fixture::new();
    f.approved();
    fs::remove_file(f.work.path().join("operator/allowed_signers")).unwrap();
    f.refuse("send", &["invalid_approval"]);
    f.policy.as_object_mut().unwrap().remove("quiet_hours");
    f.save();
    f.refuse("send", &["invalid_policy"]);
}

#[test]
fn attempted_delivery_without_confirmed_result_is_never_retried() {
    let f = Fixture::new();
    f.approved();
    assert_eq!(f.run("send", 0)["outcome"], "simulated");
    let state = f.state();
    fs::remove_file(state.join("receipt.json")).unwrap();
    fs::remove_file(state.join("result.json")).unwrap();
    let before = snapshot(&state);
    assert_eq!(f.run("send", 1)["reason"], "held");
    assert_eq!(snapshot(&state), before);
}
