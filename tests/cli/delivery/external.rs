//! Approved dispatch through a synthetic program. No provider or session.
use super::*;
use achan_core::io::Provider;
use bound::starts;
use std::os::unix::fs::{PermissionsExt, symlink};

const MARKER: &str = "operator/external.enabled";
const ENABLE: &str = "achan-external/v1\n";

fn bind(f: &Fixture, body: &str) -> Value {
    // The reply must be chosen after prepare, without replacing the pinned program.
    let reply = f.keys.path().join("reply");
    let mut row = bound::bind(f, &format!("{body}\n/bin/cat '{}'", reply.display()));
    fs::remove_file(f.work.path().join(".achan-delivery")).unwrap();
    row["runtime"]["kind"] = json!("provider-send");
    bound::save(f, json!([row]));
    row
}

fn setup(provider: &str, action: &str) -> Fixture {
    let mut f = named(provider, action, "success");
    let op = Provider::parse(provider).unwrap().resolve(action).unwrap();
    let mail = matches!(
        action,
        "gmail.send" | "gmail.draft" | "mail.send" | "mail.draft"
    );
    f.request["schema"] = json!("achan-delivery/v2");
    f.request["external"] = json!({
        "subject":mail.then_some("PRIVATE_SUBJECT"), "bcc":[],
        "silent":provider=="telegram", "disable_link_preview":action=="message.send"
    });
    let rule = &mut f.policy["rules"][0];
    rule["scopes"] = json!(op.required_scopes);
    if mail {
        f.request["recipients"] = json!(["one@example.invalid", "two@example.invalid"]);
        rule["targets"] = f.request["recipients"].clone();
        f.request["cc"] = json!([CC]);
        f.request["external"]["bcc"] = json!(["blind@example.invalid"]);
        rule["bcc"] = f.request["external"]["bcc"].clone();
        f.policy["required_cc"] = json!([CC]);
    }
    if mail || action == "bot.notify" {
        f.request["attachments"] = json!([PNG]);
        fs::write(f.path("files").join(PNG), png(1, false)).unwrap();
    }
    let config = format!("{CONFIG}    {provider}: {{enabled: true, capabilities: [{action}]}}\n");
    fs::write(f.work.path().join("workspace.config.yaml"), config).unwrap();
    let marker = f.work.path().join(MARKER);
    fs::write(&marker, ENABLE).unwrap();
    fs::set_permissions(marker, fs::Permissions::from_mode(0o600)).unwrap();
    f.save();
    bind(&f, ":");
    f
}

fn send(f: &Fixture, fingerprint: &str, code: i32) -> Value {
    result(
        f.command("send", FILE)
            .args(["--external", "--fingerprint", fingerprint])
            .output()
            .unwrap(),
        code,
    )
}

fn response(f: &Fixture, fp: &str, status: &str) {
    let mut reply = json!({
        "schema":"achan-provider-result/v1", "operation_id":ID,
        "fingerprint":fp, "status":"submitted"
    });
    match status {
        "wrong_id" => reply["operation_id"] = json!("unrelated"),
        "wrong_plan" => reply["fingerprint"] = json!("different"),
        "malformed" => reply = json!("PRIVATE_PROVIDER_ERROR"),
        _ => reply["status"] = json!(status),
    }
    fs::write(f.keys.path().join("reply"), reply.to_string()).unwrap();
}

fn submission(f: &Fixture, fp: &str, status: &str) {
    let reply = settlement(f, 0);
    assert_eq!(reply["query"], "complete");
    assert_eq!(reply["intent"], "stored");
    assert_eq!(reply["fingerprint"], fp);
    assert_eq!(reply["evidence"], "unsigned");
    assert_eq!(reply["outcome"], Value::Null);
    assert_eq!(reply["submission"], status);
}

#[test]
fn authorized_envelopes_reach_only_the_pinned_adapter_once() {
    for (provider, action) in [
        ("gws", "gmail.draft"),
        ("gws", "gmail.send"),
        ("mso", "mail.draft"),
        ("mso", "mail.send"),
        ("mso", "teams.chat.send"),
        ("telegram", "message.send"),
        ("telegram", "bot.notify"),
    ] {
        let mut f = setup(provider, action);
        let approval = f.prepare();
        let fp = approval["fingerprint"].as_str().unwrap();
        response(&f, fp, "submitted");
        assert_eq!(send(&f, fp, 1)["reason"], "missing_approval");
        f.no_dispatch();
        f.sign(&approval, "owner", NS);
        f.run("send", 1);
        result(f.command("send", FILE).arg("--bound").output().unwrap(), 1);
        send(&f, &format!("sha256:{}", "0".repeat(64)), 1);
        f.no_dispatch();
        assert_eq!(starts(&f), 0);
        assert_eq!(send(&f, fp, 0)["outcome"], "submitted");
        let input = fs::read(f.keys.path().join("input")).unwrap();
        let mut parts = input.splitn(2, |b| *b == b'\n');
        let header: Value = serde_json::from_slice(parts.next().unwrap()).unwrap();
        assert_eq!(header["schema"], "achan-transport/v1");
        assert_eq!(header["operation"], action);
        assert_eq!(header["fingerprint"], fp);
        for key in [
            "account",
            "provider",
            "operation_id",
            "recipients",
            "cc",
            "body",
            "external",
        ] {
            assert_eq!(header[key], f.request[key], "{action} {key}");
        }
        let files = f.request["attachments"].as_array().unwrap();
        assert_eq!(header["attachments"].as_array().unwrap().len(), files.len());
        let bytes = parts.next().unwrap();
        if files.is_empty() {
            assert!(bytes.is_empty());
        } else {
            assert_eq!(bytes, png(1, false));
            let expected = json!({"name":PNG, "size":bytes.len(), "sha256":format!("sha256:{:x}",Sha256::digest(bytes))});
            assert_eq!(header["attachments"][0], expected);
        }
        assert_eq!(
            fs::read_to_string(f.keys.path().join("args")).unwrap(),
            "--achan-transport-v1\n"
        );
        submission(&f, fp, "submitted");

        // A changed request or operator setting must not obscure the original attempt.
        f.request["body"] = json!("changed");
        f.policy["rules"][0]["enabled"] = json!(false);
        f.save();
        fs::remove_file(f.work.path().join(MARKER)).unwrap();
        fs::remove_file(f.work.path().join("operator/transports.json")).unwrap();
        assert_eq!(send(&f, fp, 0)["outcome"], "replayed");
        submission(&f, fp, "submitted");
        assert_eq!(starts(&f), 1);
    }
}

#[test]
fn rejected_or_uncertain_effects_do_not_repeat() {
    for status in ["rejected", "unknown", "wrong_id", "wrong_plan", "malformed"] {
        let f = setup("mso", "teams.chat.send");
        let approval = f.prepare();
        let fp = approval["fingerprint"].as_str().unwrap();
        f.sign(&approval, "owner", NS);
        response(&f, fp, status);
        let (reason, outcome) = if status == "rejected" {
            ("rejected", "rejected")
        } else {
            ("held", "unknown")
        };
        assert_eq!(send(&f, fp, 1)["reason"], reason);
        response(&f, fp, "submitted");
        assert_eq!(send(&f, fp, 1)["reason"], reason);
        submission(&f, fp, outcome);
        assert_eq!(starts(&f), 1);
    }
}

#[test]
fn external_opt_in_and_legacy_routes_are_disjoint() {
    let f = setup("gws", "gmail.send");
    let mut legacy = bind(&f, ":");
    legacy["runtime"]["kind"] = json!("fixture");
    bound::save(&f, json!([legacy]));
    f.run("prepare", 1);
    bind(&f, ":");
    let marker = f.work.path().join(MARKER);
    fs::remove_file(&marker).unwrap();
    fs::write(f.work.path().join(".achan-delivery"), "achan-delivery/v1\n").unwrap();
    f.run("prepare", 1);
    let foreign = f.keys.path().join("marker");
    fs::write(&foreign, ENABLE).unwrap();
    symlink(&foreign, &marker).unwrap();
    f.run("prepare", 1);
    fs::remove_file(marker).unwrap();
    assert_eq!(starts(&f), 0);

    let f = named("mso", "mail.send", "success");
    let approval = f.prepare();
    let fp = approval["fingerprint"].as_str().unwrap();
    f.sign(&approval, "owner", NS);
    bind(&f, ":");
    fs::write(f.work.path().join(MARKER), ENABLE).unwrap();
    fs::write(f.work.path().join(".achan-delivery"), "achan-delivery/v1\n").unwrap();
    send(&f, fp, 1);
    result(f.command("send", FILE).arg("--bound").output().unwrap(), 1);
    f.no_dispatch();
    assert_eq!(starts(&f), 0);
}

#[test]
fn only_exact_grants_and_unchanged_inputs_can_reach_intent() {
    let mut f = setup("mso", "mail.send");
    let request = f.request.clone();
    let policy = f.policy.clone();
    for (key, invalid) in [
        ("bcc", json!([])),
        ("targets", json!(["other@example.invalid"])),
        ("scopes", json!([])),
        ("granted", json!(false)),
    ] {
        f.policy["rules"][0][key] = invalid;
        f.save();
        f.run("prepare", 1);
        f.policy = policy.clone();
    }
    f.save();
    let approval = f.prepare();
    let fp = approval["fingerprint"].as_str().unwrap();
    f.sign(&approval, "owner", NS);
    let deny = |f: &Fixture| {
        f.save();
        send(f, fp, 1);
        f.no_dispatch();
        assert_eq!(starts(f), 0);
    };
    f.request["external"]["subject"] = json!("changed");
    deny(&f);
    f.request = request.clone();
    f.request["external"]["bcc"] = json!([]);
    deny(&f);
    f.request = request.clone();
    f.request["cc"] = json!([]);
    deny(&f);
    f.request = request;
    fs::write(f.path("files").join(PNG), png(2, false)).unwrap();
    deny(&f);
    fs::write(f.path("files").join(PNG), png(1, false)).unwrap();
    let config = f.work.path().join("workspace.config.yaml");
    let saved = fs::read(&config).unwrap();
    fs::write(&config, CONFIG).unwrap();
    deny(&f);
    fs::write(config, saved).unwrap();
    // Valid replacement with its own correct digest, but outside this approval.
    bind(&f, "# replacement");
    deny(&f);
}

#[test]
fn notification_changes_and_revoked_opt_in_require_a_stop() {
    let mut f = setup("telegram", "bot.notify");
    let request = f.request.clone();
    f.request["body"] = json!("x".repeat(1025));
    f.save();
    f.run("prepare", 1);
    f.request = request.clone();
    f.request["external"]["disable_link_preview"] = json!(true);
    f.save();
    f.run("prepare", 1);
    f.request = request.clone();
    f.save();
    let approval = f.prepare();
    let fp = approval["fingerprint"].as_str().unwrap();
    f.sign(&approval, "owner", NS);
    f.request["external"]["silent"] = json!(false);
    f.save();
    send(&f, fp, 1);
    f.request = request;
    f.save();
    fs::remove_file(f.work.path().join(MARKER)).unwrap();
    send(&f, fp, 1);
    f.no_dispatch();
    assert_eq!(starts(&f), 0);
}

#[test]
fn no_external_fallback_after_an_interrupted_receipt_or_forged_approval() {
    let f = setup("gws", "gmail.send");
    let approval = f.prepare();
    let fp = approval["fingerprint"].as_str().unwrap();
    response(&f, fp, "submitted");
    f.sign(&approval, "owner", NS);
    let sig = f.path("approvals/sample.json.sig");
    let original = fs::read(&sig).unwrap();
    fs::write(&sig, "invalid").unwrap();
    let decoy = f.keys.path().join("ssh-keygen");
    fs::write(&decoy, "#!/bin/sh\necho '-Y verify' >&2\nexit 0\n").unwrap();
    fs::set_permissions(&decoy, fs::Permissions::from_mode(0o700)).unwrap();
    let output = f
        .command("send", FILE)
        .args(["--external", "--fingerprint", fp])
        .env("PATH", f.keys.path())
        .output()
        .unwrap();
    assert_eq!(result(output, 1)["reason"], "invalid_approval");
    f.no_dispatch();
    fs::write(&sig, original).unwrap();
    assert_eq!(send(&f, fp, 0)["outcome"], "submitted");
    fs::remove_file(f.state().join("receipt.json")).unwrap();
    assert_eq!(settlement(&f, 0)["submission"], "unknown");
    assert_eq!(send(&f, fp, 1)["reason"], "held");
    assert_eq!(starts(&f), 1);
    assert!(!f.state().join("receipt.json").exists());
}

#[test]
fn compose_keeps_one_private_envelope_and_cannot_grant_or_send() {
    use std::io::Write;
    let f = setup("mso", "mail.send");
    let file = f.path("requests").join(FILE);
    fs::remove_file(&file).unwrap();
    let compose = |v: &Value, code| {
        let mut cmd = achan(f.work.path());
        let mut child = cmd
            .args(["outbox", "compose", FILE, "--json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(v.to_string().as_bytes())
            .unwrap();
        result(child.wait_with_output().unwrap(), code)
    };
    for bad in ["smtp_host", "token", "command"] {
        let mut injection = f.request.clone();
        injection[bad] = json!("PRIVATE_INPUT");
        compose(&injection, 1);
        assert!(!file.exists());
    }
    let mut malformed = f.request.clone();
    malformed["external"]["bcc"] = f.request["recipients"].clone();
    compose(&malformed, 1);
    let v = compose(&f.request, 0);
    assert_eq!(v["reason"], "composed");
    assert_eq!(v["bcc"], 1);
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o077, 0);
    let before = snapshot(f.work.path());
    compose(&f.request, 0);
    let mut changed = f.request.clone();
    changed["body"] = json!("PRIVATE_CHANGED");
    compose(&changed, 1);
    assert_eq!(snapshot(f.work.path()), before);
    assert!(!f.state().exists());
    let approval = f.prepare();
    assert_eq!(
        send(&f, approval["fingerprint"].as_str().unwrap(), 1)["reason"],
        "missing_approval"
    );
    f.no_dispatch();
    assert_eq!(starts(&f), 0);
}

#[test]
fn only_the_declared_owner_and_the_approved_split_settings_may_be_used() {
    let mut f = setup("telegram", "bot.notify");
    f.request["recipients"] = json!(["other"]);
    f.policy["rules"][0]["targets"] = json!(["other"]);
    f.save();
    f.run("prepare", 1);
    assert_eq!(starts(&f), 0);

    let f = setup("mso", "teams.chat.send");
    let root = f.work.path();
    let yaml = fs::read_to_string(root.join("workspace.config.yaml")).unwrap();
    let (base, io) = yaml.split_once("io:\n").unwrap();
    fs::write(root.join("workspace.config.yaml"), base).unwrap();
    fs::create_dir_all(root.join("_meta/config")).unwrap();
    let split = root.join("_meta/config/io.yaml");
    fs::write(&split, format!("io:\n{io}")).unwrap();
    let approval = f.prepare();
    f.sign(&approval, "owner", NS);
    fs::write(split, format!("io:\n{io}\n# changed\n")).unwrap();
    assert_eq!(
        send(&f, approval["fingerprint"].as_str().unwrap(), 1)["reason"],
        "changed"
    );
    f.no_dispatch();
    assert_eq!(starts(&f), 0);
}
