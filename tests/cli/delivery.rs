//! End-to-end CLI checks with a disposable signer outside the workspace.
#[cfg(unix)]
#[path = "delivery/external.rs"]
mod external;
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
    let mut f = Fixture::new();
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
    f.policy["revision"] = json!("later");
    f.request["body"] = json!("later");
    f.save();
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

fn named(provider: &str, action: &str, response: &str) -> Fixture {
    let mut f = if action == "mail.send" {
        Fixture::mail()
    } else {
        Fixture::new()
    };
    f.request["provider"] = json!(provider);
    f.request["action"] = json!(action);
    f.policy["schema"] = json!("achan-delivery-policy/v2");
    let mut rule = json!({
        "provider":provider, "account":"fixture", "action":action,
        "targets":f.request["recipients"], "enabled":true, "granted":true,
        "owner":"direct", "handoff":false, "response":response
    });
    if provider == "mso" {
        rule["scopes"] = json!(["Mail.Send"]);
    }
    if action == "bot.notify" {
        rule["owner_target"] = f.request["recipients"][0].clone();
    }
    f.policy["rules"] = json!([rule]);
    f.save();
    f
}

#[test]
fn named_responses_replay_without_turning_a_refusal_or_unknown_into_success() {
    for (provider, action) in [
        ("gws", "tasks.create"),
        ("mso", "mail.send"),
        ("telegram", "message.send"),
        ("kakao", "message.send"),
    ] {
        for (response, expected) in [
            ("success", "simulated"),
            ("rejected", "rejected"),
            ("deferred", "deferred"),
            ("unknown", "held"),
        ] {
            let f = named(provider, action, response);
            f.approved();
            let success = response == "success";
            let code = i32::from(!success);
            let field = if success { "outcome" } else { "reason" };
            assert_eq!(
                f.run("send", code)[field],
                expected,
                "{provider} {response}"
            );
            let state = f.state();
            let before = snapshot(&state);
            assert!(state.join("intent.json").is_file());
            if response == "unknown" {
                assert!(!state.join("receipt.json").exists());
            } else {
                for name in ["result.json", "receipt.json"] {
                    let record: Value = serde_json::from_slice(&before[&state.join(name)]).unwrap();
                    assert_eq!(record["status"], expected);
                }
            }
            let replay = if success { "replayed" } else { expected };
            assert_eq!(f.run("send", code)[field], replay);
            assert_eq!(snapshot(&state), before);
        }
    }
}

#[test]
fn each_google_task_mutation_needs_one_known_available_owner() {
    for action in ["tasks.create", "tasks.update", "tasks.complete"] {
        for (owner, handoff, expected) in [
            ("direct", false, Some("simulated")),
            ("managed", true, Some("delegated")),
            ("managed", false, None),
            ("unknown", false, None),
        ] {
            let mut f = named("gws", action, "success");
            f.policy["rules"][0]["owner"] = json!(owner);
            f.policy["rules"][0]["handoff"] = json!(handoff);
            f.save();
            if let Some(outcome) = expected {
                f.approved();
                assert_eq!(f.run("send", 0)["outcome"], outcome);
                assert!(f.state().join("receipt.json").is_file());
            } else {
                f.refuse("prepare", &["unsupported", "invalid_policy"]);
            }
        }
    }
}

#[test]
fn notification_deferral_is_distinct_and_cannot_expand_the_owner_route() {
    let mut f = named("telegram", "bot.notify", "deferred");
    // The rule and request agree on one target. Only owner_target differs.
    f.policy["rules"][0]["owner_target"] = json!("PRIVATE_OTHER");
    f.save();
    f.refuse("prepare", &["unsupported"]);
    f.policy["rules"][0]["owner_target"] = json!("PRIVATE_ROOM");
    f.save();
    f.approved();
    f.request["recipients"] = json!(["PRIVATE_ROOM", "PRIVATE_OTHER"]);
    f.policy["rules"][0]["targets"] = f.request["recipients"].clone();
    f.save();
    f.refuse("send", &["unsupported", "invalid_policy", "changed"]);
    f.refuse("prepare", &["unsupported", "invalid_policy"]);
    f.request["recipients"] = json!(["PRIVATE_ROOM"]);
    f.policy["rules"][0]["targets"] = f.request["recipients"].clone();
    f.save();
    let reply = f.run("send", 1);
    assert_eq!(reply["reason"], "notification_deferred");
    assert!(reply["error"].as_str().unwrap().contains("receipt"));
    assert!(f.state().join("receipt.json").is_file());
}

#[test]
fn quiet_notification_has_no_provider_receipt() {
    let mut f = named("telegram", "bot.notify", "deferred");
    let now = Utc::now();
    f.policy["quiet_hours"] = json!({
        "start":(now - TimeDelta::hours(2)).format("%H:%M").to_string(),
        "end":(now + TimeDelta::hours(2)).format("%H:%M").to_string(),
    });
    f.save();
    f.approved();
    let reply = f.run("send", 1);
    assert_eq!(reply["reason"], "quiet_notification");
    assert!(!reply["error"].as_str().unwrap().contains("receipt"));
    f.no_dispatch();
}

#[test]
fn v2_required_cc_is_mail_only_and_non_mail_refuses_cc() {
    let mut f = named("gws", "tasks.create", "success");
    f.policy["required_cc"] = json!([CC]);
    f.request["cc"] = json!([CC]);
    f.save();
    f.refuse("prepare", &["unsupported"]);
    f.request["cc"] = json!([]);
    f.save();
    f.approved();
    assert_eq!(f.run("send", 0)["outcome"], "simulated");

    let mut mail = named("mso", "mail.send", "success");
    for cc in [json!([]), json!([CC, "extra@example.invalid"])] {
        mail.request["cc"] = cc;
        mail.save();
        mail.refuse("prepare", &["missing_cc"]);
    }
}

#[test]
fn signed_send_rechecks_the_attachment_report_after_publishing_intent() {
    use achan_core::delivery::{DeliveryError, send};

    fn changed_report(root: &Path, name: &Path) -> Option<Value> {
        let mut report = serde_json::to_value(achan_sanitize::inspect(root, name).ok()?).ok()?;
        // The inspector receives a fresh private copy under delivery/ each time.
        let state = root
            .parent()?
            .join("state")
            .join(format!("{:x}", Sha256::digest(ID.as_bytes())));
        if state.join("intent.json").exists() {
            report["changed_after_intent"] = json!(true);
        }
        Some(report)
    }

    let f = named("mso", "mail.send", "success");
    f.approved();
    assert_eq!(
        send(f.work.path(), FILE, changed_report),
        Err(DeliveryError::Held)
    );
    assert!(f.state().join("intent.json").is_file());
    assert!(!f.state().join("result.json").exists());
    assert!(!f.state().join("receipt.json").exists());
    let before = snapshot(&f.state());
    assert_eq!(f.run("send", 1)["reason"], "held");
    assert_eq!(snapshot(&f.state()), before);
}

#[test]
fn signed_named_mail_binds_the_grant_scope_and_exact_delivery() {
    let mut f = named("mso", "mail.send", "success");
    f.approved();
    let request = f.request.clone();
    let policy = f.policy.clone();
    let before = snapshot(&f.state());
    for (field, value) in [
        ("recipients", json!(["other@example.invalid"])),
        ("cc", json!([CC, "extra@example.invalid"])),
        ("body", json!("PRIVATE_CHANGED")),
        ("action", json!("mail.draft")),
        ("account", json!("PRIVATE_OTHER")),
        (
            "expires_at",
            json!((Utc::now() + TimeDelta::minutes(5)).to_rfc3339()),
        ),
    ] {
        f.request[field] = value;
        f.save();
        f.refuse(
            "send",
            &["changed", "unsupported", "invalid_policy", "missing_cc"],
        );
        f.request = request.clone();
    }
    for (field, value) in [
        ("granted", json!(false)),
        ("enabled", json!(false)),
        ("scopes", json!(["Mail.Read"])),
        ("targets", json!(["other@example.invalid"])),
    ] {
        f.policy["rules"][0][field] = value;
        f.save();
        f.refuse("send", &["changed", "unsupported", "invalid_policy"]);
        f.refuse("prepare", &["unsupported", "invalid_policy"]);
        f.policy = policy.clone();
    }
    f.policy["revision"] = json!("two");
    f.save();
    f.refuse("send", &["changed"]);
    f.policy = policy;
    f.save();
    fs::write(f.path("files").join(PNG), png(2, false)).unwrap();
    f.refuse("send", &["changed"]);
    assert_eq!(snapshot(&f.state()), before);
}

#[test]
fn a_signed_draft_never_authorizes_a_send_even_with_both_grants() {
    let mut f = named("gws", "gmail.draft", "success");
    let mut send = f.policy["rules"][0].clone();
    send["action"] = json!("gmail.send");
    f.policy["rules"].as_array_mut().unwrap().push(send);
    f.save();
    f.approved();
    f.request["action"] = json!("gmail.send");
    f.save();
    f.refuse("send", &["changed"]);
    f.request["action"] = json!("gmail.draft");
    f.save();
    assert_eq!(f.run("send", 0)["outcome"], "simulated");
}

#[test]
fn a_rejected_plan_cannot_repair_a_receipt_from_substituted_success() {
    let f = named("gws", "gmail.label", "rejected");
    f.approved();
    assert_eq!(f.run("send", 1)["reason"], "rejected");
    let result = f.state().join("result.json");
    let receipt = f.state().join("receipt.json");
    fs::remove_file(&receipt).unwrap();
    let mut saved: Value = serde_json::from_slice(&fs::read(&result).unwrap()).unwrap();
    saved["status"] = json!("simulated");
    fs::write(result, saved.to_string()).unwrap();
    assert_eq!(f.run("send", 1)["reason"], "held");
    assert!(!receipt.exists());
}

#[test]
fn uploads_require_one_inspected_file_and_one_unambiguous_grant() {
    let mut f = named("gws", "drive.upload", "success");
    f.refuse("prepare", &["unsupported"]);
    f.request["attachments"] = json!([PNG]);
    fs::write(f.path("files").join(PNG), png(1, false)).unwrap();
    let rule = f.policy["rules"][0].clone();
    f.policy["rules"] = json!([rule, rule]);
    f.save();
    f.refuse("prepare", &["invalid_policy"]);
    f.policy["rules"] = json!([rule]);
    f.save();
    f.approved();
    assert_eq!(f.run("send", 0)["outcome"], "simulated");
}

fn queue_signers(f: &Fixture) {
    generate(f.keys.path(), "result");
    let public = |key: &str| fs::read_to_string(f.keys.path().join(format!("{key}.pub"))).unwrap();
    let operator = f.work.path().join("operator");
    fs::write(
        operator.join("allowed_signers"),
        format!("human {}", public("owner")),
    )
    .unwrap();
    fs::write(
        operator.join("queue_signers"),
        format!("human {}relay {}", public("owner"), public("result")),
    )
    .unwrap();
    fs::write(operator.join("queue_revoked"), b"").unwrap();
}

#[test]
fn verified_kakao_publication_is_pending_without_exposing_text_or_paths() {
    let mut f = named("kakao", "message.send", "success");
    f.policy["rules"][0]["verified_queue"] = json!(true);
    f.save();
    f.refuse("prepare", &["invalid_policy"]);
    f.policy["principal"] = json!("human");
    f.request["body"] = json!("bad\0body");
    f.save();
    f.refuse("prepare", &["unsupported"]);
    f.request["body"] = json!(BODY);
    queue_signers(&f);
    let operator = f.work.path().join("operator");
    f.save();
    f.approved();
    let revision = f.policy["revision"].clone();
    f.policy["revision"] = json!("edited");
    f.save();
    f.refuse("prepare", &["changed"]);
    f.policy["revision"] = revision;
    f.save();
    fs::remove_file(operator.join("queue_revoked")).unwrap();
    let invalid = f.run("send", 1);
    assert_eq!(invalid["reason"], "invalid_approval");
    for file in ["queue_signers", "queue_revoked"] {
        assert!(invalid["error"].as_str().unwrap().contains(file));
    }
    f.no_dispatch();
    fs::write(operator.join("queue_revoked"), b"").unwrap();
    let reply = f.run("send", 1);
    assert_eq!(reply["reason"], "pending");
    assert!(!reply.to_string().contains(BODY));
    assert!(!f.state().join("receipt.json").exists());
    let requests = f.path("bus/verified-v1/requests");
    let original = snapshot(&requests);
    assert_eq!(original.len(), 1);
    f.policy["revision"] = json!("edited");
    f.save();
    let before = snapshot(&f.state());
    let held = f.run("prepare", 1);
    assert_eq!(held["reason"], "held");
    assert!(!held["error"].as_str().unwrap().contains("new operation"));
    assert_eq!(snapshot(&f.state()), before);
    assert_eq!(f.run("send", 1)["reason"], "pending");
    assert_eq!(snapshot(&requests), original);
    for name in ["intent.json", "published.json"] {
        let file = f.state().join(name);
        let mut record: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        record["deadline"] = json!("2000-01-01T00:00:00Z");
        fs::write(file, record.to_string()).unwrap();
    }
    let reply = f.run("send", 1);
    assert_eq!(reply["reason"], "held");
    assert!(reply["error"].as_str().unwrap().contains("window elapsed"));
    assert_eq!(snapshot(&requests), original);
}

fn settlement(f: &Fixture, code: i32) -> Value {
    inspect(f, FILE, code)
}

/// Inspect twice, require identical answers and no change anywhere in the workspace.
fn inspect(f: &Fixture, file: &str, code: i32) -> Value {
    let before = snapshot(f.work.path());
    let reply = inspect_twice(f, file, code, None);
    assert_eq!(snapshot(f.work.path()), before, "inspection wrote a file");
    reply
}

/// No temporary directory exists, so an attempt to use one fails. `path`
/// replaces PATH.
fn inspect_twice(f: &Fixture, file: &str, code: i32, path: Option<&Path>) -> Value {
    let query = || {
        let mut command = f.command("settlement", file);
        command.env("TMPDIR", f.keys.path().join("absent"));
        if let Some(path) = path {
            command.env("PATH", path);
        }
        result(command.output().unwrap(), code)
    };
    let reply = query();
    assert_eq!(query(), reply);
    let text = reply.to_string();
    for private in [BODY, "fixture", f.work.path().to_str().unwrap()] {
        assert!(!text.contains(private), "private output");
    }
    reply
}

fn settled(f: &Fixture, intent: &str, evidence: &str, outcome: Value) {
    let reply = settlement(f, 0);
    assert_eq!(reply["query"], "complete");
    assert_eq!(
        [&reply["intent"], &reply["evidence"], &reply["outcome"]],
        [&json!(intent), &json!(evidence), &outcome]
    );
    assert_eq!(reply.as_object().unwrap().len(), 6);
}

/// Require a failed query, which says nothing about the delivery.
fn failed(f: &Fixture, query: &str) {
    no_verdict(&settlement(f, 1), query);
}

fn no_verdict(reply: &Value, query: &str) {
    assert_eq!(reply["query"], query);
    for field in ["intent", "evidence", "outcome", "fingerprint"] {
        assert!(reply.get(field).is_none(), "{field}");
    }
}

/// Broken local trust is not a verdict on the evidence, present or not.
fn broken_trust(f: &Fixture) {
    let operator = f.work.path().join("operator");
    for file in ["queue_signers", "queue_revoked"] {
        let path = operator.join(file);
        let saved = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        failed(f, "invalid_configuration");
        fs::write(path, saved).unwrap();
    }
    // OpenSSH cannot parse these lists, whatever they say about the relay key.
    let revoked = operator.join("queue_revoked");
    let saved = fs::read(&revoked).unwrap();
    let relay = fs::read_to_string(f.keys.path().join("result.pub")).unwrap();
    for list in [
        "not a key\n".to_owned(),
        format!("# {relay}not a key\n"),
        format!("{relay}not a key\n"),
        "SSHKRL\n\0truncated".to_owned(),
    ] {
        fs::write(&revoked, list).unwrap();
        failed(f, "invalid_configuration");
    }
    fs::write(revoked, saved).unwrap();
}

/// A valid list may revoke one of achan's own diagnostic keys. Only a list that
/// OpenSSH cannot parse, or one that revokes both, stops the query.
fn revoked_probes(f: &Fixture) {
    let probes = [
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIKfFiD/sSdwaaD3x3dQuPkbvJ9rLyVyv+rA0PL8DIXZh\n",
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIDSbiEpOZBDRutMgOiKeT9izLczR6z+/5jzAEnNnex8X\n",
    ];
    let revoked = f.work.path().join("operator/queue_revoked");
    let saved = fs::read(&revoked).unwrap();
    for (index, probe) in probes.iter().enumerate() {
        fs::write(&revoked, probe).unwrap();
        settled(f, "stored", "valid", json!("confirmed"));
        // The binary form of the same list.
        let name = format!("probe{index}");
        fs::write(f.keys.path().join(&name), probe).unwrap();
        let list = format!("{name}.krl");
        let made = keygen(f.keys.path())
            .args(["-k", "-f", &list, &name])
            .status();
        assert!(made.unwrap().success());
        let list = fs::read(f.keys.path().join(list)).unwrap();
        fs::write(&revoked, &list).unwrap();
        settled(f, "stored", "valid", json!("confirmed"));
        for damaged in [
            list[..list.len() - 1].to_vec(),
            format!("{probe}not a key\n").into_bytes(),
        ] {
            fs::write(&revoked, damaged).unwrap();
            failed(f, "invalid_configuration");
        }
    }
    fs::write(&revoked, probes.concat()).unwrap();
    failed(f, "invalid_configuration");
    fs::write(revoked, saved).unwrap();
}

/// A verifier that dies on the evidence has not refused it. One that cannot
/// check achan's own signature says nothing about the revocation list.
#[cfg(unix)]
fn broken_verifier(f: &Fixture) {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var_os("PATH").unwrap();
    let real = std::env::split_paths(&path)
        .map(|dir| dir.join("ssh-keygen"))
        .find(|file| file.is_file())
        .unwrap();
    let dir = f.keys.path().join("bin");
    fs::create_dir(&dir).unwrap();
    let shim = dir.join("ssh-keygen");
    for (call, failure) in [
        ("verify -n achan-kakao-result", "kill -9 $$"),
        ("-n achan-revocation-probe", "exit 255"),
    ] {
        let script = format!(
            "#!/bin/sh\ncase \"$*\" in *'{call}'*) {failure};; esac\nexec '{}' \"$@\"\n",
            real.display()
        );
        fs::write(&shim, script).unwrap();
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o700)).unwrap();
        let before = snapshot(f.work.path());
        let reply = inspect_twice(f, FILE, 1, Some(&dir));
        assert_eq!(snapshot(f.work.path()), before, "inspection wrote a file");
        no_verdict(&reply, "unavailable");
    }
}

/// An entry that cannot be read is not a verdict on the record it stands for.
fn unreadable(f: &Fixture, path: &Path) {
    let aside = f.keys.path().join("aside");
    fs::rename(path, &aside).unwrap();
    fs::create_dir(path).unwrap();
    failed(f, "unavailable");
    fs::remove_dir(path).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&aside, path).unwrap();
        failed(f, "unavailable");
        fs::remove_file(path).unwrap();
    }
    fs::rename(&aside, path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |bits| fs::set_permissions(path, fs::Permissions::from_mode(bits)).unwrap();
        let before = snapshot(f.work.path());
        mode(0o000);
        // Root reads the file anyway.
        let reply = fs::read(path)
            .is_err()
            .then(|| inspect_twice(f, FILE, 1, None));
        mode(0o600);
        assert_eq!(snapshot(f.work.path()), before, "inspection wrote a file");
        if let Some(reply) = reply {
            no_verdict(&reply, "unavailable");
        }
    }
}

/// A linked directory is not followed, even to intact records.
#[cfg(unix)]
fn linked(f: &Fixture, dir: &Path) {
    let aside = f.keys.path().join("aside");
    fs::rename(dir, &aside).unwrap();
    std::os::unix::fs::symlink(&aside, dir).unwrap();
    failed(f, "unavailable");
    fs::remove_file(dir).unwrap();
    fs::rename(&aside, dir).unwrap();
}

fn completion(f: &Fixture, value: &Value, key: &str) -> Vec<u8> {
    let doc = f.keys.path().join("completion.json");
    let signature = f.keys.path().join("completion.json.sig");
    let _ = fs::remove_file(&signature);
    fs::write(&doc, value.to_string()).unwrap();
    assert!(
        keygen(f.keys.path())
            .args(["-Y", "sign", "-f", key, "-n", "achan-kakao-result"])
            .arg(&doc)
            .status()
            .unwrap()
            .success()
    );
    let signature = fs::read_to_string(signature).unwrap();
    json!({"result":value.to_string(), "signature":signature})
        .to_string()
        .into_bytes()
}

#[test]
fn settlement_separates_query_evidence_and_outcome_without_writing() {
    let mut f = named("kakao", "message.send", "success");
    f.policy["principal"] = json!("human");
    f.policy["rules"][0]["verified_queue"] = json!(true);
    queue_signers(&f);
    f.save();
    settled(&f, "missing", "missing", Value::Null);
    assert!(!f.path("state").exists());
    f.approved();
    settled(&f, "missing", "missing", Value::Null);
    assert_eq!(f.run("send", 1)["reason"], "pending");
    settled(&f, "stored", "missing", Value::Null);
    broken_trust(&f);
    settled(&f, "stored", "missing", Value::Null);

    let plan: Value =
        serde_json::from_slice(&fs::read(f.state().join("prepared.json")).unwrap()).unwrap();
    let id = plan["delivery"]["queue_id"].as_str().unwrap();
    let results = f.path("bus/verified-v1/results");
    fs::create_dir_all(&results).unwrap();
    let packet = results.join(format!("{id}.json"));
    let base = json!({
        "schema":"achan-kakao-result/v1", "id":id,
        "fingerprint":plan["fingerprint"], "status":"confirmed"
    });
    for (field, value) in [
        ("id", json!("abcdef12-1234-4123-8123-0123456789ab")),
        ("fingerprint", json!(format!("sha256:{}", "0".repeat(64)))),
    ] {
        let mut other = base.clone();
        other[field] = value;
        fs::write(&packet, completion(&f, &other, "result")).unwrap();
        settled(&f, "stored", "mismatched", Value::Null);
    }
    // A readable claim of success proves nothing without the relay's signature.
    for bytes in [
        completion(&f, &base, "owner"),
        json!({"result":base.to_string(), "signature":"invalid"})
            .to_string()
            .into_bytes(),
        b"{".to_vec(),
    ] {
        fs::write(&packet, bytes).unwrap();
        settled(&f, "stored", "invalid", Value::Null);
    }
    for status in ["refused", "uncertain", "confirmed"] {
        let mut value = base.clone();
        value["status"] = json!(status);
        fs::write(&packet, completion(&f, &value, "result")).unwrap();
        settled(&f, "stored", "valid", json!(status));
        assert!(!f.state().join("receipt.json").exists());
    }
    assert_eq!(settlement(&f, 0)["fingerprint"], plan["fingerprint"]);

    broken_trust(&f);
    revoked_probes(&f);
    #[cfg(unix)]
    broken_verifier(&f);
    let operator = f.work.path().join("operator");
    // Only a revoked relay key speaks against the evidence.
    let revoked = operator.join("queue_revoked");
    fs::copy(f.keys.path().join("owner.pub"), &revoked).unwrap();
    settled(&f, "stored", "valid", json!("confirmed"));
    fs::write(&revoked, b"").unwrap();

    // A store that cannot be read is not a verdict on its records.
    let moved = f.path("bus/moved");
    fs::rename(&results, &moved).unwrap();
    #[cfg(unix)]
    {
        fs::write(&results, b"").unwrap();
        failed(&f, "unavailable");
        fs::remove_file(&results).unwrap();
    }
    fs::rename(&moved, &results).unwrap();
    #[cfg(unix)]
    for dir in [results.clone(), f.path("requests"), f.state()] {
        linked(&f, &dir);
    }
    for path in [
        packet.clone(),
        f.path("requests").join(FILE),
        f.state().join("prepared.json"),
        f.state().join("intent.json"),
    ] {
        unreadable(&f, &path);
    }

    // Send alone keeps the receipt, which outlives the bus copy.
    assert_eq!(f.run("send", 0)["outcome"], "simulated");
    fs::remove_file(&packet).unwrap();
    settled(&f, "stored", "valid", json!("confirmed"));
    let receipt = f.state().join("receipt.json");
    let original = fs::read(&receipt).unwrap();
    unreadable(&f, &receipt);
    // The bus cannot override a damaged local receipt.
    fs::write(&packet, &original).unwrap();
    let mut oversized = original.clone();
    oversized.resize(1024 * 1024 + 1, b' ');
    for bytes in [b"{}".to_vec(), vec![], oversized] {
        fs::write(&receipt, bytes).unwrap();
        settled(&f, "stored", "invalid", Value::Null);
    }
    fs::write(&receipt, original).unwrap();
    fs::copy(
        f.keys.path().join("result.pub"),
        operator.join("queue_revoked"),
    )
    .unwrap();
    settled(&f, "stored", "invalid", Value::Null);
    fs::write(operator.join("queue_revoked"), b"").unwrap();
    // Evidence without the intent that explains it is not a confirmation.
    fs::remove_file(f.state().join("intent.json")).unwrap();
    settled(&f, "missing", "invalid", Value::Null);
}

#[test]
fn settlement_never_confirms_unsigned_simulations_or_damaged_plans() {
    for (response, evidence) in [
        ("success", "unsigned"),
        ("rejected", "unsigned"),
        ("unknown", "missing"),
    ] {
        let f = named("telegram", "message.send", response);
        f.approved();
        settled(&f, "missing", "missing", Value::Null);
        f.run("send", i32::from(response != "success"));
        settled(&f, "stored", evidence, Value::Null);
        for file in ["receipt.json", "result.json", "intent.json"] {
            let path = f.state().join(file);
            let saved = fs::read(&path).ok();
            let mut damaged = vec![b"{}".to_vec()];
            if let Some(bytes) = &saved {
                // Well-formed records of another attempt or status.
                let mut other: Value = serde_json::from_slice(bytes).unwrap();
                other["status"] = json!("deferred");
                damaged.push(other.to_string().into_bytes());
            }
            for bytes in damaged {
                fs::write(&path, bytes).unwrap();
                settled(&f, "stored", "invalid", Value::Null);
            }
            unreadable(&f, &path);
            match saved {
                Some(bytes) => fs::write(&path, bytes).unwrap(),
                None => fs::remove_file(&path).unwrap(),
            }
        }
        settled(&f, "stored", evidence, Value::Null);
        if evidence == "unsigned" {
            // An interrupted attempt keeps its result. Only `send` repairs it.
            fs::remove_file(f.state().join("receipt.json")).unwrap();
            settled(&f, "stored", "unsigned", Value::Null);
        }
        let plan = f.state().join("prepared.json");
        let mut edited: Value = serde_json::from_slice(&fs::read(&plan).unwrap()).unwrap();
        edited["delivery"]["body"] = json!("edited");
        fs::write(&plan, edited.to_string()).unwrap();
        settled(&f, "stored", "invalid", Value::Null);
    }
}

#[test]
fn settlement_reports_bad_input_and_configuration_apart() {
    let f = named("telegram", "message.send", "success");
    let config = f.work.path().join("workspace.config.yaml");
    let saved = fs::read(&config).unwrap();
    fs::write(&config, "inbox: [").unwrap();
    assert_eq!(settlement(&f, 1)["query"], "invalid_configuration");
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        // A valid configuration behind a link is refused as elsewhere.
        let target = f.keys.path().join("config.yaml");
        fs::write(&target, &saved).unwrap();
        fs::remove_file(&config).unwrap();
        symlink(target, &config).unwrap();
        failed(&f, "invalid_configuration");
        fs::remove_file(&config).unwrap();
        // A regular file blocks a drop path even when running as root.
        let blocked = f.work.path().join("inbox/drop");
        let nested = String::from_utf8(saved.clone()).unwrap();
        let policy = "  root: inbox\n  owner_requests:\n    identity: test-owner\n    allowed_signers: trust/allowed_signers";
        let nested = nested
            .replace("  root: inbox", policy)
            .replace("drop/", "drop/blocked/");
        fs::write(&config, nested).unwrap();
        fs::create_dir_all(&blocked).unwrap();
        fs::write(blocked.join("blocked"), b"").unwrap();
        failed(&f, "unavailable");
        fs::remove_dir_all(blocked).unwrap();
    }
    fs::write(&config, saved).unwrap();
    // The refused names lead to a valid request.
    for copy in ["sample.json", "requests/sample.txt"] {
        fs::copy(f.path("requests").join(FILE), f.path(copy)).unwrap();
    }
    // Within the limit of achan, but longer than a file name can be.
    let overlong = format!("{}.json", "a".repeat(295));
    for file in ["missing.json", "../sample.json", "sample.txt", &overlong] {
        assert_eq!(inspect(&f, file, 1)["query"], "invalid_input", "{file}");
    }
    fs::write(f.path("requests").join(FILE), "{").unwrap();
    assert_eq!(settlement(&f, 1)["query"], "invalid_input");
}

#[test]
fn queue_prepare_edits_never_suggest_a_duplicate_after_intent() {
    for queued in [false, true] {
        let mut f = named("kakao", "message.send", "success");
        f.policy["principal"] = json!("human");
        f.policy["rules"][0]["verified_queue"] = json!(queued);
        queue_signers(&f);
        f.save();
        f.approved();
        let policy = f.policy.clone();
        let request = f.request.clone();
        for started in [false, true] {
            if started {
                if queued {
                    assert_eq!(f.run("send", 1)["reason"], "pending");
                } else {
                    assert_eq!(f.run("send", 0)["outcome"], "simulated");
                }
            }
            assert_eq!(f.state().join("intent.json").exists(), started);
            let before = snapshot(&f.state());
            for edit in ["mode", "revision", "body"] {
                match edit {
                    "mode" => f.policy["rules"][0]["verified_queue"] = json!(!queued),
                    "revision" => f.policy["revision"] = json!("revised"),
                    _ => f.request["body"] = json!("edited body"),
                }
                f.save();
                let reply = f.run("prepare", 1);
                assert_eq!(
                    reply["reason"],
                    if started { "held" } else { "changed" },
                    "{queued} {edit}"
                );
                assert_eq!(
                    reply["error"].as_str().unwrap().contains("new operation"),
                    !started
                );
                assert_eq!(snapshot(&f.state()), before);
                f.policy = policy.clone();
                f.request = request.clone();
                f.save();
            }
        }
    }
}

#[cfg(unix)]
mod bound {
    use super::*;
    use achan_core::io::{Effect, Provider, Route};
    const MARKER: &str = ".achan-delivery";
    const CONTENT: &[u8] = b"achan-delivery/v1\n";
    const CONFIG: &str = "operator/transports.json";
    const PROGRAM: &str = "operator/transports/fixture";

    fn send(f: &Fixture, code: i32) -> Value {
        result(
            f.command("send", FILE).arg("--bound").output().unwrap(),
            code,
        )
    }

    pub(super) fn starts(f: &Fixture) -> usize {
        fs::read_to_string(f.keys.path().join("starts")).map_or(0, |v| v.lines().count())
    }

    fn reply(f: &Fixture, status: &str) -> String {
        let plan: Value =
            serde_json::from_slice(&fs::read(f.state().join("prepared.json")).unwrap()).unwrap();
        let response = json!({"schema":"achan-write-result/v1","fingerprint":plan["fingerprint"],"status":status});
        format!("echo '{response}'")
    }

    pub(super) fn bind(f: &Fixture, body: &str) -> Value {
        bind_program(f, body, true)
    }

    fn bind_program(f: &Fixture, body: &str, consume: bool) -> Value {
        fs::write(f.work.path().join(MARKER), CONTENT).unwrap();
        let log = f.keys.path().display();
        let intent = f.state().join("intent.json");
        let input = if consume {
            format!("/bin/cat > '{log}/input'")
        } else {
            String::new()
        };
        let script = format!(
            "#!/bin/sh\necho launch >> '{log}/starts'\ntest -f '{}' || exit 1\n{input}\nprintf '%s\\n' \"$@\" > '{log}/args'\n/usr/bin/env > '{log}/env'\n{body}\n",
            intent.display()
        );
        let program = f.work.path().join(PROGRAM);
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::write(&program, &script).unwrap();
        let helper = (f.request["provider"] == "telegram").then_some("telegram-helper/v1");
        let row = json!({
            "provider":f.request["provider"],"account":f.request["account"],
            "operation":f.request["action"],"enabled":true,"program":"fixture",
            "sha256":format!("{:x}",Sha256::digest(script.as_bytes())),
            "runtime":{"kind":"fixture","os":std::env::consts::OS,"arch":std::env::consts::ARCH,
                "protocol":"achan-transport/v1","helper":helper}
        });
        save(f, json!([row]));
        row
    }

    pub(super) fn save(f: &Fixture, rows: Value) {
        fs::write(
            f.work.path().join(CONFIG),
            json!({"schema":"achan-transports/v1","transports":rows}).to_string(),
        )
        .unwrap();
    }

    #[test]
    fn every_named_write_send_and_notification_uses_only_its_approved_fixture() {
        for provider in [Provider::Gws, Provider::Mso, Provider::Telegram] {
            for op in provider
                .operations()
                .iter()
                .filter(|op| matches!(op.effect, Effect::Write | Effect::Send | Effect::Notify))
            {
                let mut f = named(provider.as_str(), op.name, "success");
                let rule = &mut f.policy["rules"][0];
                rule["scopes"] = json!(op.required_scopes);
                if op.name == "teams.channel.post" {
                    rule["scopes"] = json!(["ChannelMessage.Send"]);
                }
                let delegated = op.route == Route::Delegated;
                if delegated {
                    rule["owner"] = json!("managed");
                    rule["handoff"] = json!(true);
                }
                if op.name.ends_with(".upload") {
                    f.request["attachments"] = json!([PNG]);
                    fs::write(f.path("files").join(PNG), png(3, false)).unwrap();
                }
                f.save();
                let approval = f.prepare();
                let row = bind(&f, &reply(&f, "success"));
                assert_eq!(send(&f, 1)["reason"], "missing_approval", "{}", op.name);
                f.no_dispatch();
                f.sign(&approval, "owner", NS);
                let mut off = row.clone();
                off["enabled"] = json!(false);
                save(&f, json!([off]));
                assert_eq!(send(&f, 1)["reason"], "unbound");
                f.no_dispatch();
                assert_eq!(starts(&f), 0);
                save(&f, json!([row]));
                assert_eq!(
                    send(&f, 0)["outcome"],
                    if delegated { "delegated" } else { "simulated" }
                );
                let input = fs::read(f.keys.path().join("input")).unwrap();
                let mut parts = input.splitn(2, |b| *b == b'\n');
                let header: Value = serde_json::from_slice(parts.next().unwrap()).unwrap();
                assert_eq!(header["schema"], "achan-transport/v1");
                assert_eq!(header["operation"], op.name);
                assert_eq!(header["fingerprint"], approval["fingerprint"]);
                for key in [
                    "account",
                    "provider",
                    "body",
                    "recipients",
                    "cc",
                    "operation_id",
                ] {
                    assert_eq!(header[key], f.request[key]);
                }
                if !f.request["attachments"].as_array().unwrap().is_empty() {
                    let file = fs::read(f.path("files").join(PNG)).unwrap();
                    assert_eq!(parts.next().unwrap(), file);
                    assert_eq!(header["attachments"][0]["size"], file.len());
                }
                assert_eq!(
                    fs::read_to_string(f.keys.path().join("args")).unwrap(),
                    "--achan-transport-v1\n"
                );
                assert!(
                    !fs::read_to_string(f.keys.path().join("env"))
                        .unwrap()
                        .contains("HOME=")
                );
                let before = snapshot(&f.state());
                fs::remove_file(f.work.path().join(CONFIG)).unwrap();
                assert_eq!(send(&f, 0)["outcome"], "replayed");
                assert_eq!(f.run("send", 0)["outcome"], "replayed");
                assert_eq!(before, snapshot(&f.state()));
                assert_eq!(starts(&f), 1);
            }
        }
    }

    #[test]
    fn bound_reconciles_signed_kakao_completion_without_running_a_fixture() {
        use achan_core::delivery::queue::{self, Status};

        let mut f = named("kakao", "message.send", "success");
        f.policy["principal"] = json!("human");
        f.policy["rules"][0]["verified_queue"] = json!(true);
        queue_signers(&f);
        f.save();
        f.approved();
        assert_eq!(f.run("send", 1)["reason"], "pending");

        let intent: Value =
            serde_json::from_slice(&fs::read(f.state().join("intent.json")).unwrap()).unwrap();
        let id = intent["id"].as_str().unwrap();
        let bytes = queue::completion(
            id,
            intent["fingerprint"].as_str().unwrap(),
            Status::Confirmed,
        )
        .unwrap();
        let result = f.keys.path().join("completion");
        fs::write(&result, &bytes).unwrap();
        assert!(
            keygen(f.keys.path())
                .args(["-Y", "sign", "-f", "result", "-n", "achan-kakao-result"])
                .arg(&result)
                .status()
                .unwrap()
                .success()
        );
        // The default temporary directory of macOS lies behind a link.
        let packet = queue::signed_result(
            &f.work.path().canonicalize().unwrap().join("operator"),
            bytes,
            fs::read(result.with_extension("sig")).unwrap(),
        )
        .unwrap();
        let results = f.path("bus/verified-v1/results");
        fs::create_dir_all(&results).unwrap();
        fs::write(results.join(format!("{id}.json")), &packet).unwrap();

        let text = check(
            achan(f.work.path())
                .args(["send", FILE, "--bound"])
                .output()
                .unwrap(),
            0,
        );
        assert!(!text.contains("fixture ran"), "{text}");
        assert!(text.contains("queue"), "{text}");
        assert_eq!(fs::read(f.state().join("receipt.json")).unwrap(), packet);
        settled(&f, "stored", "valid", json!("confirmed"));
        assert_eq!(send(&f, 0)["outcome"], "replayed");
        assert_eq!(starts(&f), 0);
    }

    #[test]
    fn bound_explains_v1_and_kakao_before_intent() {
        for f in [Fixture::mail(), named("kakao", "message.send", "success")] {
            f.approved();
            bind(&f, "exit 1");
            let reply = send(&f, 1);
            assert_eq!(reply["reason"], "unsupported");
            let message = reply["error"].as_str().unwrap();
            for phrase in ["--bound", "named v2", "Kakao", "plain send"] {
                assert!(message.contains(phrase), "{message}");
            }
            f.no_dispatch();
            assert_eq!(starts(&f), 0);
        }
    }

    #[test]
    fn default_simulation_and_kakao_never_launch_programs() {
        for (provider, action) in [("gws", "gmail.label"), ("kakao", "message.send")] {
            let f = named(provider, action, "success");
            f.approved();
            bind(&f, "exit 1");
            if provider == "kakao" {
                assert_eq!(send(&f, 1)["reason"], "unsupported");
                f.no_dispatch();
            }
            assert_eq!(f.run("send", 0)["outcome"], "simulated");
            assert_eq!(send(&f, 0)["outcome"], "replayed");
            assert_eq!(starts(&f), 0);
        }
    }

    #[test]
    fn unusable_write_bindings_fail_before_intent() {
        let f = named("gws", "gmail.label", "success");
        f.approved();
        fs::write(f.work.path().join(MARKER), CONTENT).unwrap();
        assert_eq!(send(&f, 1)["reason"], "unbound");
        let row = bind(&f, "exit 1");
        let file = f.work.path().join(CONFIG);
        let mut forbidden = row.clone();
        forbidden["provider"] = json!("kakao");
        // A live write row stops delivery even when it is disabled.
        let mut live = row.clone();
        live["account"] = json!("other");
        live["enabled"] = json!(false);
        live["runtime"]["kind"] = json!("provider-command");
        for data in [
            "{".to_string(),
            json!({"schema":"achan-transports/v1","transports":[row,row]}).to_string(),
            json!({"schema":"achan-transports/v1","transports":[row,forbidden]}).to_string(),
            json!({"schema":"achan-transports/v1","transports":[row,live]}).to_string(),
        ] {
            fs::write(&file, data).unwrap();
            let out = send(&f, 1);
            assert_eq!(out["reason"], "invalid");
            assert!(out["error"].as_str().unwrap().contains(CONFIG));
            f.no_dispatch();
        }
        for (key, v) in [
            ("/account", json!("PRIVATE_OTHER")),
            ("/operation", json!("gmail.read")),
            ("/operation", json!("gmail.send")),
            ("/runtime/kind", json!("live")),
            ("/runtime/os", json!("other")),
            ("/sha256", json!("0".repeat(64))),
            ("/program", json!("../fixture")),
        ] {
            let mut bad = row.clone();
            *bad.pointer_mut(key).unwrap() = v;
            save(&f, json!([bad]));
            assert_eq!(send(&f, 1)["reason"], "unbound");
            f.no_dispatch();
        }
        let plain = b"#!/bin/sh -x\necho PRIVATE_BODY\n";
        fs::write(f.work.path().join(PROGRAM), plain).unwrap();
        let mut changed = row.clone();
        changed["sha256"] = json!(format!("{:x}", Sha256::digest(plain)));
        save(&f, json!([changed]));
        assert_eq!(send(&f, 1)["reason"], "unbound");
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        assert_eq!(send(&f, 1)["reason"], "unbound");
        f.no_dispatch();
        assert_eq!(starts(&f), 0);
    }

    #[test]
    fn withdrawal_during_authorization_stops_before_or_after_intent() {
        use achan_core::delivery::{DeliveryError, send_bound};
        fn withdraw(root: &Path, name: &Path) -> Option<Value> {
            let report = serde_json::to_value(achan_sanitize::inspect(root, name).ok()?).ok()?;
            let dir = root.parent()?;
            let started = dir
                .join("state")
                .join(format!("{:x}", Sha256::digest(ID.as_bytes())))
                .join("intent.json")
                .exists();
            // The first inspection constructs the plan. The next two check
            // authorization on either side of publishing the intent.
            if dir.join("inspected").exists() && started == dir.join("after").exists() {
                let removed = if dir.join("marker").exists() {
                    MARKER
                } else {
                    CONFIG
                };
                fs::remove_file(dir.parent()?.join(removed)).unwrap();
            }
            fs::write(dir.join("inspected"), b"yes").unwrap();
            Some(report)
        }
        for (after, marker) in [(false, false), (true, false), (true, true)] {
            let f = named("mso", "mail.send", "success");
            if marker {
                fs::write(f.path("marker"), b"yes").unwrap();
            }
            f.approved();
            bind(&f, "exit 1");
            if after {
                fs::write(f.path("after"), b"yes").unwrap();
            }
            let result = send_bound(f.work.path(), FILE, withdraw, |_, _| {
                panic!("unexpected launch")
            });
            assert_eq!(
                result,
                Err(if after {
                    DeliveryError::Held
                } else {
                    DeliveryError::Unbound
                })
            );
            assert_eq!(f.state().join("intent.json").exists(), after);
            assert!(!f.state().join("result.json").exists());
            if after {
                bind(&f, &reply(&f, "success"));
                assert_eq!(send(&f, 1)["reason"], "held");
            }
            assert_eq!(starts(&f), 0);
        }
    }

    #[test]
    fn unknown_write_outcomes_stay_held_even_if_the_binding_changes() {
        for body in [
            "exit 1",
            "kill -KILL $$",
            "/bin/sleep 60",
            "echo PRIVATE_PROVIDER_ERROR >&2",
            "echo PRIVATE_PAYLOAD",
            "/bin/dd if=/dev/zero bs=1048577 count=1 2>/dev/null",
            r#"echo '{"schema":"achan-write-result/v1","fingerprint":"wrong","status":"success"}'"#,
        ] {
            let f = named("gws", "gmail.label", "success");
            f.approved();
            bind(&f, body);
            assert_eq!(send(&f, 1)["reason"], "held");
            assert!(f.state().join("intent.json").exists());
            assert!(!f.state().join("receipt.json").exists());
            assert!(!f.state().join("result.json").exists());
            bind(&f, &reply(&f, "success"));
            assert_eq!(send(&f, 1)["reason"], "held");
            assert_eq!(f.run("send", 1)["reason"], "held");
            assert_eq!(starts(&f), 1);
        }
    }

    #[test]
    fn stored_write_evidence_is_repaired_without_a_second_attempt() {
        for status in ["success", "rejected", "deferred"] {
            let f = named("gws", "gmail.label", status);
            f.approved();
            bind(&f, &reply(&f, status));
            settled(&f, "missing", "missing", Value::Null);
            assert_eq!(starts(&f), 0);
            let code = i32::from(status != "success");
            let field = if code == 0 { "outcome" } else { "reason" };
            assert_eq!(
                send(&f, code)[field],
                if code == 0 { "simulated" } else { status }
            );
            let receipt = f.state().join("receipt.json");
            let bytes = fs::read(&receipt).unwrap();
            settled(&f, "stored", "unsigned", Value::Null);
            fs::remove_file(&receipt).unwrap();
            settled(&f, "stored", "unsigned", Value::Null);
            assert_eq!(starts(&f), 1);
            assert_eq!(
                send(&f, code)[field],
                if code == 0 { "replayed" } else { status }
            );
            assert_eq!(fs::read(&receipt).unwrap(), bytes);
            fs::remove_file(f.state().join("result.json")).unwrap();
            assert_eq!(send(&f, 1)["reason"], "held");
            assert_eq!(starts(&f), 1);
        }
    }

    #[test]
    fn bound_requires_an_independent_exact_regular_marker() {
        let f = named("gws", "gmail.label", "success");
        f.approved();
        bind(&f, &reply(&f, "success"));
        let marker = f.work.path().join(MARKER);
        fs::remove_file(&marker).unwrap();
        fs::write(f.work.path().join(".achan-read"), b"achan-read/v1\n").unwrap();
        let denied = || {
            let response = send(&f, 1);
            assert!(response["error"].as_str().unwrap().contains(MARKER));
            f.no_dispatch();
            assert_eq!(starts(&f), 0);
        };
        denied();
        for bytes in [
            "achan-read/v1\n",
            "achan-delivery/v1",
            "achan-delivery/v1\nextra",
        ] {
            fs::write(&marker, bytes).unwrap();
            denied();
        }
        let outside = f.keys.path().join("marker");
        fs::write(&outside, CONTENT).unwrap();
        fs::remove_file(&marker).unwrap();
        std::os::unix::fs::symlink(&outside, &marker).unwrap();
        denied();
        fs::remove_file(&marker).unwrap();
        fs::hard_link(&outside, &marker).unwrap();
        denied();
        fs::remove_file(&marker).unwrap();
        assert_eq!(f.run("send", 0)["outcome"], "simulated");
        assert_eq!(starts(&f), 0);
    }

    #[test]
    fn interrupted_input_overrides_a_matching_success_reply() {
        let mut seed = 17u32;
        let image = RgbImage::from_fn(384, 384, |_, _| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let [r, g, b, _] = seed.to_be_bytes();
            image::Rgb([r, g, b])
        });
        let mut png = Cursor::new(Vec::new());
        image.write_to(&mut png, ImageFormat::Png).unwrap();
        let bytes = png.into_inner();
        assert!(bytes.len() > 400_000);
        for consume in [true, false] {
            let mut f = named("gws", "drive.upload", "success");
            f.request["attachments"] = json!([PNG]);
            fs::write(f.path("files").join(PNG), &bytes).unwrap();
            f.save();
            f.approved();
            bind_program(&f, &reply(&f, "success"), consume);
            if consume {
                assert_eq!(send(&f, 0)["outcome"], "simulated");
                assert!(
                    fs::read(f.keys.path().join("input"))
                        .unwrap()
                        .ends_with(&bytes)
                );
            } else {
                assert_eq!(send(&f, 1)["reason"], "held");
                assert_eq!(f.run("send", 1)["reason"], "held");
                assert!(!f.state().join("result.json").exists());
                assert!(!f.state().join("receipt.json").exists());
            }
            assert_eq!(starts(&f), 1);
        }
    }

    #[test]
    fn bound_reports_only_the_fixture_result_and_replay_is_neutral() {
        for (action, expected) in [("gmail.label", "success"), ("tasks.write", "handoff")] {
            let mut f = named("gws", action, "success");
            if action == "tasks.write" {
                f.policy["rules"][0]["owner"] = json!("managed");
                f.policy["rules"][0]["handoff"] = json!(true);
                f.save();
            }
            f.approved();
            bind(&f, &reply(&f, "success"));
            for (index, bound) in [true, false, true].into_iter().enumerate() {
                let mut command = achan(f.work.path());
                command.args(["send", FILE]);
                if bound {
                    command.arg("--bound");
                }
                let text = check(command.output().unwrap(), 0).to_lowercase();
                assert!(
                    !text.contains("simulat") && !text.contains("no external"),
                    "{text}"
                );
                if index == 0 {
                    assert!(
                        text.contains("bound fixture") && text.contains(expected),
                        "{text}"
                    );
                    fs::remove_file(f.work.path().join(MARKER)).unwrap();
                    fs::remove_file(f.work.path().join(CONFIG)).unwrap();
                } else {
                    assert!(text.contains("no new attempt"), "{text}");
                }
                assert_eq!(starts(&f), 1);
            }
        }
    }
}
