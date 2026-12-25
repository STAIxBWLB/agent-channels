//! Two independent synthetic workspaces. Only queue packets cross the boundary.
use crate::{QueueStatus::*, RelayAction, Session, dispatch, run};
use achan_core::delivery::{
    DeliveryError, Evidence, Outcome, prepare, queue::Status, send, settlement,
};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::SystemTime,
};
use tempfile::TempDir;

// Sender approval checks use the real clock. Anchor the relay to the same
// issuance instant, then advance it only when a test explicitly does so.
thread_local! {
    static RELAY_NOW: Cell<Option<DateTime<Utc>>> = const { Cell::new(None) };
}

pub(crate) fn relay_now() -> DateTime<Utc> {
    RELAY_NOW
        .get()
        .expect("initialize the synthetic relay first")
}

const FILE: &str = "sample.json";
const OP: &str = "example-1";
const OTHER_ID: &str = "abcdef12-1234-4123-8123-0123456789ab";
const APPROVAL_NS: &str = "achan-delivery-approval";
const RESULT_NS: &str = "achan-kakao-result";

fn temp() -> TempDir {
    tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap()
}

fn read(file: &Path) -> Value {
    serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
}

fn write(file: &Path, value: &Value) {
    fs::write(file, value.to_string()).unwrap();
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

pub(crate) fn sign(dir: &Path, key: &str, namespace: &str, doc: &Path) {
    assert!(
        keygen(dir)
            .args(["-Y", "sign", "-f", key, "-n", namespace])
            .arg(doc)
            .status()
            .unwrap()
            .success()
    );
}

fn transfer(from: &Path, to: &Path, kind: &str, id: &str) -> PathBuf {
    let relative = format!("bus/verified-v1/{kind}/{id}.json");
    let target = to.join(&relative);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::copy(from.join(relative), &target).unwrap();
    target
}

fn local_result(relay: &Path, id: &str) -> PathBuf {
    relay.join(format!("local/verified-v1/{id}.result.json"))
}

fn attempt(sender: &Path) -> Result<Outcome, DeliveryError> {
    send(sender, FILE, |_, _| None).map(|(outcome, _)| outcome)
}

pub(crate) fn setup() -> (TempDir, TempDir, TempDir, String) {
    setup_with_policy(Value::Null, true, true)
}

fn setup_with_policy(
    quiet: Value,
    managed: bool,
    send_allowed: bool,
) -> (TempDir, TempDir, TempDir, String) {
    let sender = temp();
    let relay = temp();
    let keys = temp();
    let operator = sender.path().join("operator");
    let delivery = sender.path().join("delivery");
    let local = relay.path().join("local");
    for dir in [
        &operator,
        &local,
        &relay.path().join("bus"),
        &delivery.join("requests"),
        &delivery.join("files"),
        &delivery.join("approvals"),
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(
        sender.path().join("workspace.config.yaml"),
        include_bytes!("../../../tests/fixtures/workspace.config.yaml"),
    )
    .unwrap();
    fs::write(
        relay.path().join(".achan-relay"),
        b"achan-relay-fixture/v1\n",
    )
    .unwrap();
    let mut signers = String::new();
    for name in ["human", "relay"] {
        assert!(
            keygen(keys.path())
                .args(["-t", "ed25519", "-N", "", "-C", "fixture", "-f", name])
                .status()
                .unwrap()
                .success()
        );
        let public = fs::read_to_string(keys.path().join(format!("{name}.pub"))).unwrap();
        signers.push_str(&format!("{name} {public}"));
        if name == "human" {
            fs::write(operator.join("allowed_signers"), &signers).unwrap();
        }
    }
    let policy = json!({
        "schema":"achan-delivery-policy/v2","revision":"one","principal":"human",
        "required_cc":[],"utc_offset_minutes":0,"quiet_hours":quiet,
        "rules":[{"provider":"kakao","account":"fixture","action":"message.send",
            "targets":["fixture-alpha"],"enabled":true,"granted":true,
            "owner":"direct","handoff":false,"response":"success","verified_queue":true}]
    });
    for dir in [&operator, &local] {
        write(&dir.join("delivery.json"), &policy);
        fs::write(dir.join("queue_signers"), &signers).unwrap();
        fs::write(dir.join("queue_revoked"), b"").unwrap();
    }
    let now = DateTime::<Utc>::from(SystemTime::now());
    RELAY_NOW.set(Some(now));
    let expires = (now + TimeDelta::minutes(10)).to_rfc3339();
    write(
        &delivery.join("requests/sample.json"),
        &json!({
            "schema":"achan-delivery/v1","operation_id":OP,"provider":"kakao",
            "account":"fixture","action":"message.send","recipients":["fixture-alpha"],
            "cc":[],"body":"SYNTHETIC_BODY","attachments":[],"expires_at":expires
        }),
    );
    let (outcome, fingerprint) = prepare(sender.path(), FILE, |_, _| None).unwrap();
    assert_eq!(outcome, Outcome::Prepared);
    let state = delivery
        .join("state")
        .join(format!("{:x}", Sha256::digest(OP.as_bytes())));
    let prepared = read(&state.join("prepared.json"));
    let id = prepared["delivery"]["queue_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let approval = delivery.join("approvals/sample.json");
    write(
        &approval,
        &json!({
            "schema":"achan-approval/v1","surface":"human","operation_id":OP,
            "fingerprint":fingerprint,"issued_at":now.to_rfc3339(),"expires_at":expires
        }),
    );
    sign(keys.path(), "human", APPROVAL_NS, &approval);
    assert_eq!(attempt(sender.path()), Err(DeliveryError::Pending));
    let mut runtime: Value =
        serde_json::from_slice(include_bytes!("../../../tests/fixtures/relay/runtime.json"))
            .unwrap();
    runtime["rooms"][0]["send_allowed"] = json!(send_allowed);
    runtime["rooms"][0]["managed"] = json!(managed);
    runtime["ticks"].as_array_mut().unwrap().truncate(1);
    let tick = &mut runtime["ticks"][0];
    tick["scans"][0]["rows"] = json!([]);
    tick["at_ms"] = json!(now.timestamp_millis());
    tick["scans"][0]["observation"]["observed_ms"] = tick["at_ms"].clone();
    if !managed {
        // A registry needs a managed room to run the first cycle.
        let mut other = tick["scans"][0].clone();
        other["slug"] = json!("beta");
        other["observation"]["id"] = json!("fixture-beta");
        other["observation"]["title"] = json!("Fixture B");
        tick["scans"].as_array_mut().unwrap().push(other);
        runtime["rooms"].as_array_mut().unwrap().push(json!({
            "name":"Fixture B","chat_id":"fixture-beta","slug":"beta",
            "managed":true,"send_allowed":false,"priority":"high"
        }));
    }
    write(&local.join("runtime.json"), &runtime);
    write(
        &local.join("queue.json"),
        &json!({
            "schema":"achan-queue-fixture/v1","enabled":true,"account":"fixture",
            "response":"confirmed","observed_text":"SYNTHETIC_BODY"
        }),
    );
    run(relay.path(), RelayAction::Once).unwrap();
    transfer(&delivery, relay.path(), "requests", &id);
    (sender, relay, keys, id)
}

fn step(relay: &Path, id: &str) -> crate::QueueStatus {
    dispatch(&Session::acquire(relay).unwrap(), id).unwrap()
}

#[test]
fn queue_delayed_request_and_result_replay_without_legacy_publication() {
    let (sender, relay, keys, id) = setup();
    let bus = relay.path().join("bus");
    let delivery = sender.path().join("delivery");
    let request = bus.join(format!("verified-v1/requests/{id}.json"));
    let packet = fs::read(&request).unwrap();
    fs::remove_file(&request).unwrap();
    assert_eq!(step(relay.path(), &id), Pending);
    assert_eq!(attempt(sender.path()), Err(DeliveryError::Pending));
    transfer(&delivery, relay.path(), "requests", &id);
    assert_eq!(fs::read(&request).unwrap(), packet);
    assert_eq!(step(relay.path(), &id), Recorded);
    let result = local_result(relay.path(), &id);
    let original = fs::read(&result).unwrap();
    assert_eq!(attempt(sender.path()), Err(DeliveryError::Pending));
    sign(keys.path(), "relay", RESULT_NS, &result);
    assert_eq!(step(relay.path(), &id), Published);
    assert_eq!(fs::read(&result).unwrap(), original);
    assert_eq!(attempt(sender.path()), Err(DeliveryError::Pending));
    transfer(relay.path(), &delivery, "results", &id);
    assert_eq!(attempt(sender.path()), Ok(Outcome::Simulated));
    assert_eq!(attempt(sender.path()), Ok(Outcome::Replayed));
    for root in [bus, delivery.join("bus")] {
        assert!(!root.join("outbox").exists());
        assert!(!root.join("requests").exists());
        assert!(!root.join("results").exists());
    }
}

#[test]
fn queue_signed_negative_results_survive_restart_and_late_confirmation() {
    for (response, expected, decision) in [
        ("timeout", Held, DeliveryError::Held),
        ("confirmed", Held, DeliveryError::Held),
        ("refused", Refused, DeliveryError::Rejected),
    ] {
        let (sender, relay, keys, id) = setup();
        let config = relay.path().join("local/queue.json");
        let original = read(&config);
        let mut fixture = original.clone();
        fixture["response"] = json!(response);
        fixture["observed_text"] = json!("different message");
        write(&config, &fixture);
        assert_eq!(step(relay.path(), &id), expected);
        write(&config, &original);
        assert_eq!(step(relay.path(), &id), expected);
        assert_eq!(attempt(sender.path()), Err(DeliveryError::Pending));
        assert!(
            !relay
                .path()
                .join(format!("bus/verified-v1/results/{id}.json"))
                .exists()
        );
        sign(
            keys.path(),
            "relay",
            RESULT_NS,
            &local_result(relay.path(), &id),
        );
        assert_eq!(step(relay.path(), &id), Published);
        let packet = transfer(
            relay.path(),
            &sender.path().join("delivery"),
            "results",
            &id,
        );
        assert_eq!(attempt(sender.path()), Err(decision));
        fs::remove_file(packet).unwrap();
        assert_eq!(attempt(sender.path()), Err(decision));
    }
}

#[test]
fn queue_rechecks_evidence_and_current_local_authority_before_attempt() {
    let (_sender, relay, keys, id) = setup();
    let root = relay.path();
    let packet = root.join(format!("bus/verified-v1/requests/{id}.json"));
    let original = read(&packet);
    for (pointer, changed) in [
        ("/request/body", json!("altered")),
        ("/request/attachments", json!(["private.pdf"])),
        ("/request/recipients", json!(["other"])),
        ("/id", json!(OTHER_ID)),
        ("/signature", json!("invalid")),
    ] {
        let mut edited = original.clone();
        *edited.pointer_mut(pointer).unwrap() = changed;
        write(&packet, &edited);
        assert_eq!(step(root, &id), NotAuthorized, "{pointer}");
    }
    // Re-sign the same fingerprint with an expired approval, then with the
    // wrong authority or namespace. None can authorize an attempt.
    for (name, key, namespace) in [
        ("expired", "human", APPROVAL_NS),
        ("role", "relay", APPROVAL_NS),
        ("namespace", "human", RESULT_NS),
    ] {
        let mut edited = original.clone();
        let mut approval: Value =
            serde_json::from_str(original["approval"].as_str().unwrap()).unwrap();
        if name == "expired" {
            let now = relay_now();
            approval["issued_at"] = json!((now - TimeDelta::minutes(2)).to_rfc3339());
            approval["expires_at"] = json!((now - TimeDelta::minutes(1)).to_rfc3339());
        }
        let doc = keys.path().join(format!("{name}.json"));
        write(&doc, &approval);
        sign(keys.path(), key, namespace, &doc);
        edited["approval"] = json!(approval.to_string());
        edited["signature"] = json!(fs::read_to_string(doc.with_extension("json.sig")).unwrap());
        write(&packet, &edited);
        assert_eq!(step(root, &id), NotAuthorized, "{name}");
    }
    write(&packet, &original);
    let heartbeat = root.join("bus/status/relay.json");
    let fresh = read(&heartbeat);
    let mut stale = fresh.clone();
    stale["heartbeat_at"] = json!("2000-01-01T00:00:00Z");
    write(&heartbeat, &stale);
    assert_eq!(step(root, &id), NotAuthorized);
    write(&heartbeat, &fresh);
    let trust = root.join("local/queue_signers");
    let distinct = fs::read(&trust).unwrap();
    let public = fs::read_to_string(keys.path().join("human.pub")).unwrap();
    fs::write(&trust, format!("human {public}relay {public}")).unwrap();
    assert_eq!(step(root, &id), NotAuthorized);
    fs::write(&trust, distinct).unwrap();
    let revoked = root.join("local/queue_revoked");
    fs::remove_file(&revoked).unwrap();
    assert_eq!(step(root, &id), NotAuthorized);
    fs::copy(keys.path().join("human.pub"), &revoked).unwrap();
    assert_eq!(step(root, &id), NotAuthorized);
    fs::write(revoked, b"").unwrap();
    let config = root.join("local/queue.json");
    let original = read(&config);
    let mut disabled = original.clone();
    disabled["enabled"] = json!(false);
    write(&config, &disabled);
    assert_eq!(step(root, &id), NotAuthorized);
    write(&config, &original);
    let runtime = root.join("local/runtime.json");
    let original = read(&runtime);
    for (pointer, value) in [
        ("/ticks/0/scans/0/observation/foreground", json!(false)),
        ("/ticks/0/scans/0/observation/focused", json!(false)),
        ("/ticks/0/scans/0/observation/protected_dialog", json!(true)),
        ("/ticks/0/scans/0/observation/matches", json!(2)),
        ("/ticks/0/scans/0/observation/observed_ms", json!(1)),
    ] {
        let mut changed = original.clone();
        *changed.pointer_mut(pointer).unwrap() = value;
        write(&runtime, &changed);
        assert_eq!(step(root, &id), NotAuthorized, "{pointer}");
    }
    write(&runtime, &original);
    // The same observation must still be fresh after every negative control.
    assert_eq!(step(root, &id), Recorded);
}

#[test]
fn queue_pins_room_permissions_before_the_first_cycle() {
    for (managed, allowed, expected) in [
        (true, false, NotAuthorized),
        (false, true, NotAuthorized),
        (true, true, Recorded),
    ] {
        let (_sender, relay, _keys, id) = setup_with_policy(Value::Null, managed, allowed);
        assert_eq!(step(relay.path(), &id), expected);
        let marker = relay
            .path()
            .join(format!("local/verified-v1/{id}.in-flight"));
        assert_eq!(marker.exists(), expected == Recorded);
        assert_eq!(
            local_result(relay.path(), &id).exists(),
            expected == Recorded
        );
    }
}

#[test]
fn queue_pause_prevents_an_attempt() {
    let (_sender, relay, _keys, id) = setup();
    let root = relay.path();
    run(root, RelayAction::Pause).unwrap();
    assert_eq!(step(root, &id), NotAuthorized);
    assert!(!local_result(root, &id).exists());
    assert!(
        !root
            .join(format!("local/verified-v1/{id}.in-flight"))
            .exists()
    );
}

#[test]
fn queue_result_requires_relay_signature_and_exact_request_identity() {
    let (sender, relay, keys, id) = setup();
    assert_eq!(step(relay.path(), &id), Recorded);
    let doc = local_result(relay.path(), &id);
    sign(keys.path(), "relay", RESULT_NS, &doc);
    assert_eq!(step(relay.path(), &id), Published);
    let packet = transfer(
        relay.path(),
        &sender.path().join("delivery"),
        "results",
        &id,
    );
    let inspect = || settlement(sender.path(), FILE).unwrap();
    assert_eq!(inspect().outcome, Some(Status::Confirmed));
    let original = read(&packet);
    let mut forged = original.clone();
    forged["signature"] = json!("invalid");
    write(&packet, &forged);
    assert_eq!(attempt(sender.path()), Err(DeliveryError::InvalidResult));
    let wrong_authority = keys.path().join("human-result.json");
    fs::copy(&doc, &wrong_authority).unwrap();
    sign(keys.path(), "human", RESULT_NS, &wrong_authority);
    forged["signature"] =
        json!(fs::read_to_string(wrong_authority.with_extension("json.sig")).unwrap());
    write(&packet, &forged);
    assert_eq!(attempt(sender.path()), Err(DeliveryError::InvalidResult));
    for field in ["id", "fingerprint"] {
        let mut result = read(&doc);
        result[field] = if field == "id" {
            json!(OTHER_ID)
        } else {
            json!(format!("sha256:{}", "0".repeat(64)))
        };
        let changed = keys.path().join(format!("{field}.json"));
        write(&changed, &result);
        sign(keys.path(), "relay", RESULT_NS, &changed);
        let signature = fs::read_to_string(changed.with_extension("json.sig")).unwrap();
        write(
            &packet,
            &json!({"result":result.to_string(),"signature":signature}),
        );
        assert_eq!(
            attempt(sender.path()),
            Err(DeliveryError::MismatchedResult),
            "{field}"
        );
        let found = inspect();
        assert_eq!(
            (found.evidence, found.outcome),
            (Evidence::Mismatched, None)
        );
    }
    write(&packet, &original);
    fs::copy(
        keys.path().join("relay.pub"),
        sender.path().join("operator/queue_revoked"),
    )
    .unwrap();
    assert_eq!(attempt(sender.path()), Err(DeliveryError::InvalidResult));
}

#[test]
fn queue_reconciles_stored_intent_after_edits() {
    for edit in ["revision", "disabled", "body", "lost"] {
        let (sender, relay, keys, id) = setup();
        let dir = sender.path().join("delivery");
        let state = dir
            .join("state")
            .join(format!("{:x}", Sha256::digest(OP.as_bytes())));
        let request = dir.join(format!("bus/verified-v1/requests/{id}.json"));
        fs::remove_file(&request).unwrap();
        let policy = sender.path().join("operator/delivery.json");
        let body = dir.join("requests").join(FILE);
        let mut calls = 0;
        let mut dispatch_once = || {
            crate::cycle::queue::dispatch_checked(
                &Session::acquire(relay.path()).unwrap(),
                &id,
                &mut |point| {
                    calls += usize::from(point == "before_driver");
                    Ok(())
                },
            )
            .unwrap()
        };
        assert_eq!(dispatch_once(), Recorded);
        match edit {
            "lost" => {
                fs::remove_file(state.join("published.json")).unwrap();
                fs::remove_file(dir.join("approvals").join(FILE)).unwrap();
            }
            "body" => {
                let mut r = read(&body);
                r["body"] = json!("edited");
                write(&body, &r);
            }
            _ => {
                let mut p = read(&policy);
                if edit == "revision" {
                    p["revision"] = json!("two");
                } else {
                    p["rules"][0]["enabled"] = json!(false);
                }
                write(&policy, &p);
            }
        }
        if edit != "lost" {
            assert_eq!(
                attempt(sender.path()),
                Err(DeliveryError::Pending),
                "{edit}"
            );
            fs::remove_file(state.join("published.json")).unwrap();
        }
        assert_eq!(attempt(sender.path()), Err(DeliveryError::Held), "{edit}");
        assert!(!request.exists());
        assert!(!state.join("receipt.json").exists());
        sign(
            keys.path(),
            "relay",
            RESULT_NS,
            &local_result(relay.path(), &id),
        );
        assert_eq!(dispatch_once(), Published);
        let result = transfer(relay.path(), &dir, "results", &id);
        assert_eq!(attempt(sender.path()), Ok(Outcome::Simulated));
        let receipt = state.join("receipt.json");
        let bytes = fs::read(&receipt).unwrap();
        assert_eq!(bytes, fs::read(&result).unwrap());
        fs::remove_file(result).unwrap();
        assert_eq!(attempt(sender.path()), Ok(Outcome::Replayed));
        assert_eq!(bytes, fs::read(receipt).unwrap());
        assert!(!request.exists());
        assert_eq!(calls, 1);
    }
}

#[test]
fn queue_recovers_publication_and_receipt_boundaries_without_replacing_packets() {
    let (sender, relay, keys, id) = setup();
    let dir = sender.path().join("delivery");
    let state = dir
        .join("state")
        .join(format!("{:x}", Sha256::digest(OP.as_bytes())));
    let published = state.join("published.json");
    let request = dir.join(format!("bus/verified-v1/requests/{id}.json"));
    let packet = fs::read(&request).unwrap();
    // Durable intent, no packet yet.
    fs::remove_file(&published).unwrap();
    fs::remove_file(&request).unwrap();
    assert_eq!(attempt(sender.path()), Err(DeliveryError::Pending));
    assert_eq!(fs::read(&request).unwrap(), packet);
    // Packet visible, no publication confirmation. Never replace a conflict.
    fs::remove_file(&published).unwrap();
    fs::write(&request, b"foreign").unwrap();
    assert_eq!(attempt(sender.path()), Err(DeliveryError::Held));
    assert_eq!(fs::read(&request).unwrap(), b"foreign");
    fs::write(&request, &packet).unwrap();
    assert_eq!(attempt(sender.path()), Err(DeliveryError::Pending));
    fs::remove_file(&request).unwrap();
    assert_eq!(attempt(sender.path()), Err(DeliveryError::Pending));
    assert!(!request.exists());
    assert_eq!(step(relay.path(), &id), Recorded);
    sign(
        keys.path(),
        "relay",
        RESULT_NS,
        &local_result(relay.path(), &id),
    );
    assert_eq!(step(relay.path(), &id), Published);
    let result = transfer(relay.path(), &dir, "results", &id);
    let receipt = state.join("receipt.json");
    assert!(!receipt.exists());
    assert_eq!(attempt(sender.path()), Ok(Outcome::Simulated));
    let bytes = fs::read(&receipt).unwrap();
    assert_eq!(bytes, fs::read(&result).unwrap());
    fs::remove_file(result).unwrap();
    assert_eq!(attempt(sender.path()), Ok(Outcome::Replayed));
    assert_eq!(bytes, fs::read(&receipt).unwrap());
}

#[test]
fn queue_legacy_evidence_is_read_only_and_cannot_trigger_dispatch() {
    let (_sender, relay, _keys, id) = setup();
    let session = Session::acquire(relay.path()).unwrap();
    let name = format!("{OTHER_ID}.json");
    let bus = relay.path().join("bus");
    for sub in ["pending", "done"] {
        let dir = bus.join("outbox").join(sub);
        fs::create_dir_all(&dir).unwrap();
        write(
            &dir.join(&name),
            &json!({"schema":"kakao-send/v1","id":OTHER_ID}),
        );
    }
    assert_eq!(crate::legacy_evidence(&session, &name), Ok((true, true)));
    assert_eq!(dispatch(&session, OTHER_ID), Ok(Pending));
    assert!(!bus.join("verified-v1/requests").join(&name).exists());
    assert!(
        !bus.join("outbox/pending")
            .join(format!("{id}.json"))
            .exists()
    );
    assert!(crate::legacy_evidence(&session, "../secret.json").is_err());
}

#[test]
fn queue_delayed_arrival_rechecks_quiet_hours_and_expiry() {
    use achan_core::delivery::queue::verify_request;
    let now = DateTime::<Utc>::from(SystemTime::now());
    let minute = |delta| {
        (now + TimeDelta::minutes(delta))
            .format("%H:%M")
            .to_string()
    };
    let (_sender, relay, _keys, id) =
        setup_with_policy(json!({"start":minute(3),"end":minute(6)}), true, true);
    let packet = fs::read(
        relay
            .path()
            .join(format!("bus/verified-v1/requests/{id}.json")),
    )
    .unwrap();
    let at = |delta| {
        verify_request(&relay.path().join("local"), &id, &packet, || {
            now + TimeDelta::minutes(delta)
        })
        .err()
    };
    assert_eq!(at(1), None);
    assert_eq!(at(4), Some(DeliveryError::QuietHours));
    assert_eq!(at(12), Some(DeliveryError::Expired));
    assert!(!local_result(relay.path(), &id).exists());
}

#[test]
fn queue_saved_result_with_bad_signature_never_retries() {
    let (_sender, relay, keys, id) = setup();
    assert_eq!(step(relay.path(), &id), Recorded);
    let result = local_result(relay.path(), &id);
    let original = fs::read(&result).unwrap();
    let signature = result.with_extension("json.sig");
    fs::write(&signature, b"invalid").unwrap();
    let replay = || {
        crate::cycle::queue::dispatch_checked(
            &Session::acquire(relay.path()).unwrap(),
            &id,
            &mut |point| {
                assert_ne!(point, "before_driver");
                Ok(())
            },
        )
        .unwrap()
    };
    assert_eq!(json!(replay()), "invalid_result_signature");
    assert_eq!(fs::read(&result).unwrap(), original);
    assert!(
        !relay
            .path()
            .join(format!("bus/verified-v1/results/{id}.json"))
            .exists()
    );
    fs::remove_file(signature).unwrap();
    sign(keys.path(), "relay", RESULT_NS, &result);
    assert_eq!(replay(), Published);
}

#[test]
fn queue_freshness_includes_five_seconds_but_not_one_more_millisecond() {
    for (age, expected) in [(5000, Recorded), (5001, NotAuthorized)] {
        let (_sender, relay, _keys, id) = setup();
        RELAY_NOW.set(Some(relay_now() + TimeDelta::milliseconds(age)));
        assert_eq!(step(relay.path(), &id), expected);
        assert_eq!(
            local_result(relay.path(), &id).exists(),
            expected == Recorded
        );
    }
}
