//! Restart the fixture role between calls and consume its bus through the portable reader.
use crate::{Error, RelayAction::*, Session, run};
use achan_core::io::kakao;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

const RUNTIME: &[u8] = include_bytes!("../../../tests/fixtures/relay/runtime.json");
const INPUT: &str = "local/runtime.json";
const MESSAGE: &str = "bus/messages/alpha/2026-01-10/114000-2a53a97b.json";

fn setup() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    fs::create_dir(root.join("bus")).unwrap();
    fs::create_dir(root.join("local")).unwrap();
    fs::write(root.join(".achan-relay"), b"achan-relay-fixture/v1\n").unwrap();
    fs::write(root.join(INPUT), RUNTIME).unwrap();
    (tmp, root)
}

fn read(root: &Path, file: &str) -> Value {
    serde_json::from_slice(&fs::read(root.join(file)).unwrap()).unwrap()
}

fn redacted(value: &Value) {
    let text = value.to_string();
    for marker in [
        "Fixture A",
        "fixture-alpha",
        "fixture-source",
        "SYNTHETIC_BODY",
        "synthetic-swift-ax",
    ] {
        assert!(!text.contains(marker), "private relay output");
    }
}

#[test]
fn restart_replays_each_tick_once_and_the_reader_imports_one_message() {
    let (_tmp, root) = setup();
    let first = run(&root, Once).unwrap();
    assert_eq!((first.cycles, first.messages), (1, 1));
    let original = fs::read(root.join(MESSAGE)).unwrap();
    for _ in 0..2 {
        let health = run(&root, Run).unwrap();
        assert_eq!((health.cycles, health.messages), (2, 1));
        assert!(!health.send_enabled);
        redacted(&json!(health));
        assert_eq!(fs::read(root.join(MESSAGE)).unwrap(), original);
    }
    let status = read(&root, "bus/status/relay.json");
    assert_eq!(status["send_enabled"], false);
    fs::write(root.join(".achan-kakao"), b"achan-kakao/v1\n").unwrap();
    fs::write(
        root.join("workspace.config.yaml"),
        include_bytes!("../../../tests/fixtures/io/kakao/workspace.config.yaml"),
    )
    .unwrap();
    let mut config: Value = serde_json::from_slice(include_bytes!(
        "../../../tests/fixtures/io/kakao/kakao.json"
    ))
    .unwrap();
    config["registry"].as_array_mut().unwrap().truncate(1);
    config["now"] = status["heartbeat_at"].clone();
    fs::write(root.join("kakao.json"), config.to_string()).unwrap();
    let health = kakao::health(&root).unwrap();
    assert_eq!(
        (health.heartbeat, health.selected, health.ready),
        ("fresh", 1, Some(true))
    );
    for added in [1, 0] {
        let result = json!(kakao::collect(&root, false).unwrap());
        assert_eq!(result["messages"], 1);
        assert_eq!(result["added"], added);
        assert_eq!(result["captures"]["linked"], 0);
        redacted(&result);
    }
    let index = read(&root, "inbox/auto/kakao/_index.json");
    let envelope: Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(
        index["surfaces"][0]["messages"][0]["id"],
        envelope["message"]["id"]
    );
}

#[test]
fn a_mark_suppressed_undated_message_is_not_filed_once_above_the_mark() {
    let (_tmp, root) = setup();
    let mut input = read(&root, INPUT);
    let mut later = input["ticks"][1].clone();
    let row = &mut input["ticks"][1]["scans"][0]["rows"][0];
    row["time_raw"] = json!("");
    row["sent_at_estimated"] = json!(true);
    row["sent_at"] = json!("2026-01-10T11:39:00+09:00");
    let mut shifted = row.clone();
    shifted["sent_at"] = json!("2026-01-10T11:42:00+09:00");
    recording(&root, &input);
    let first = run(&root, Run).unwrap();
    assert_eq!((first.cycles, first.messages), (2, 1));
    let saved = read(&root, "local/dedupe.json");
    assert_eq!(
        saved["high_water"]["Fixture A"],
        "2026-01-10T11:40:00+09:00"
    );

    let at = later["at_ms"].as_i64().unwrap() + 60_000;
    later["at_ms"] = json!(at);
    let scan = &mut later["scans"][0];
    scan["scan_id"] = json!(3);
    scan["observation"]["scan_id"] = json!(3);
    scan["observation"]["observed_ms"] = json!(at - 100);
    scan["rows"][0] = shifted;
    input["ticks"].as_array_mut().unwrap().push(later);
    recording(&root, &input);
    let after = run(&root, Run).unwrap();
    assert_eq!((after.cycles, after.messages), (3, 1));
    assert_eq!(saved["rings"]["Fixture A"].as_array().unwrap().len(), 2);
    assert_eq!(read(&root, "local/dedupe.json"), saved);
    assert_eq!(
        fs::read_dir(root.join(MESSAGE).parent().unwrap())
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn exact_recurrence_on_a_later_day_keeps_the_legacy_id() {
    let (_tmp, root) = setup();
    let mut data = read(&root, INPUT);
    let tick = &mut data["ticks"][1];
    let at = tick["at_ms"].as_u64().unwrap() + 86_400_000;
    tick["at_ms"] = json!(at);
    let scan = &mut tick["scans"][0];
    scan["observation"]["observed_ms"] = json!(at - 100);
    let mut later_row = scan["rows"][0].clone();
    later_row["sent_at"] = json!("2026-01-11T11:40:00+09:00");
    scan["rows"].as_array_mut().unwrap().push(later_row);
    recording(&root, &data);
    assert_eq!(run(&root, Once).unwrap().messages, 1);
    assert_eq!(run(&root, Run).unwrap().messages, 2);
    let later = MESSAGE.replace("01-10", "01-11");
    assert_eq!(
        read(&root, MESSAGE)["message"]["id"],
        read(&root, &later)["message"]["id"]
    );
}

#[test]
fn estimated_next_day_is_not_a_second_filing_after_restart() {
    let (_tmp, root) = setup();
    let mut data = read(&root, INPUT);
    let second = &mut data["ticks"][1];
    let at = second["at_ms"].as_u64().unwrap() + 86_400_000;
    second["at_ms"] = json!(at);
    let scan = &mut second["scans"][0];
    scan["observation"]["observed_ms"] = json!(at - 100);
    scan["rows"][0]["sent_at"] = json!("2026-01-11T11:40:00+09:00");
    scan["rows"][0]["sent_at_estimated"] = json!(true);
    recording(&root, &data);
    run(&root, Once).unwrap();
    let original = read(&root, "local/dedupe.json");
    assert_eq!(run(&root, Run).unwrap().messages, 1);
    assert_eq!(read(&root, "local/dedupe.json"), original);
    assert!(!root.join("bus/messages/alpha/2026-01-11").exists());
}

#[test]
fn a_pending_next_day_id_does_not_resurrect_a_suppressed_older_row() {
    let (_tmp, root) = setup();
    let mut data = read(&root, INPUT);
    data["ticks"][0]["scans"][0]["rows"][0]["text"] = json!("OTHER");
    let second = &mut data["ticks"][1];
    let at = second["at_ms"].as_u64().unwrap() + 86_400_000;
    second["at_ms"] = json!(at);
    let scan = &mut second["scans"][0];
    scan["observation"]["observed_ms"] = json!(at - 100);
    let mut old = scan["rows"][0].clone();
    old["sent_at"] = json!("2026-01-09T11:40:00+09:00");
    let mut later = old.clone();
    later["sent_at"] = json!("2026-01-11T11:40:00+09:00");
    scan["rows"] = json!([old, later]);
    recording(&root, &data);
    run(&root, Once).unwrap();
    let day = root.join("bus/messages/alpha/2026-01-11");
    symlink(root.join("local"), &day).unwrap();
    assert_eq!(run(&root, Run).unwrap_err(), Error::Isolation);
    fs::remove_file(day).unwrap();
    let done = run(&root, Run).unwrap();
    assert_eq!((done.cycles, done.messages, done.pending), (2, 2, false));
    assert!(!root.join("bus/messages/alpha/2026-01-09").exists());
}

#[test]
fn daily_retries_count_once_per_kst_day() {
    let (_tmp, root) = setup();
    let mut data = read(&root, INPUT);
    data["schedule"] = json!({"mode":"daily","at":"11:40"});
    for tick in data["ticks"].as_array_mut().unwrap() {
        tick["scans"][0]["observation"]["protected_dialog"] = json!(true);
    }
    let mut tick = data["ticks"].as_array_mut().unwrap().pop().unwrap();
    for (offset, expected) in [(0, 1), (60_000, 1), (86_400_000, 2)] {
        if offset > 0 {
            let at = data["ticks"][0]["at_ms"].as_u64().unwrap() + offset;
            tick["at_ms"] = json!(at);
            tick["scans"][0]["observation"]["observed_ms"] = json!(at - 100);
            data["ticks"].as_array_mut().unwrap().push(tick.clone());
        }
        recording(&root, &data);
        assert_eq!(run(&root, Run).unwrap_err(), Error::Protected);
        assert_eq!(
            read(&root, "bus/status/relay.json")["rooms_failing"],
            json!([{"slug":"alpha","count":expected}])
        );
    }
}

#[test]
fn evicted_bubble_is_reobserved_without_replacing_the_first_capture() {
    check_recapture(Recapture::Same);
}

#[test]
fn late_expansion_after_eviction_preserves_the_original_preview() {
    check_recapture(Recapture::LateExpansion);
}

#[test]
fn failed_expansion_after_eviction_preserves_the_verified_expansion() {
    check_recapture(Recapture::FailedExpansion);
}

#[test]
fn estimated_flag_change_after_eviction_preserves_the_first_envelope() {
    check_recapture(Recapture::Estimated);
}

enum Recapture {
    Same,
    LateExpansion,
    FailedExpansion,
    Estimated,
}

fn check_recapture(case: Recapture) {
    let (_tmp, root) = setup();
    let mut data = read(&root, INPUT);
    let preview = matches!(case, Recapture::LateExpansion | Recapture::FailedExpansion);
    data["ticks"][0]["scans"][0]["rows"][0]["preview"] = json!(preview);
    let tick = data["ticks"][0].clone();
    let row = tick["scans"][0]["rows"][0].clone();
    data["ticks"] = json!([]);
    for n in 0..5 {
        let mut frame = tick.clone();
        let at = tick["at_ms"].as_u64().unwrap() + 60_000 * n;
        frame["at_ms"] = json!(at);
        let scan = &mut frame["scans"][0];
        scan["observation"]["observed_ms"] = json!(at - 100);
        if n == 0 && matches!(case, Recapture::FailedExpansion) {
            scan["rows"][0]["expanded"] = json!("SYNTHETIC_BODY expanded");
        }
        if n == 1 || n == 2 {
            let count = if n == 1 { 100 } else { 99 };
            scan["rows"] = Value::Array(
                (0..count)
                    .map(|i| {
                        let mut other = row.clone();
                        other["text"] = json!(format!("fixture-{n}-{i}"));
                        other
                    })
                    .collect(),
            );
        } else if n >= 3 {
            let mut old = row.clone();
            old["sent_at"] = json!("2026-01-10T11:39:00+09:00");
            scan["rows"] = json!([old, row]);
            if n == 4 {
                match case {
                    Recapture::LateExpansion => {
                        scan["rows"][1]["expanded"] = json!("SYNTHETIC_BODY expanded")
                    }
                    Recapture::Estimated => scan["rows"][1]["sent_at_estimated"] = json!(true),
                    _ => (),
                }
            }
        }
        data["ticks"].as_array_mut().unwrap().push(frame);
    }
    recording(&root, &data);
    run(&root, Once).unwrap();
    let first = fs::read(root.join(MESSAGE)).unwrap();
    for _ in 1..4 {
        run(&root, Once).unwrap();
    }
    let hash = "2a53a97b614805e724423302f04f8f8b57ddd50a37601456aac6bbc4d0750d97";
    let retained = || {
        read(&root, "local/dedupe.json")["rings"]["Fixture A"]
            .as_array()
            .unwrap()
            .contains(&json!(hash))
    };
    assert!(!retained());
    let mut altered = read(&root, MESSAGE);
    if matches!(case, Recapture::Estimated) {
        altered["message"]["sender"] = json!("foreign-sender");
    } else {
        altered["message"]["text"] = json!("OTHER_CONTENT");
    }
    let mut bytes = serde_json::to_vec(&altered).unwrap();
    bytes.push(b'\n');
    fs::write(root.join(MESSAGE), &bytes).unwrap();
    assert_eq!(run(&root, Run).unwrap_err(), Error::Conflict);
    assert_eq!(fs::read(root.join(MESSAGE)).unwrap(), bytes);
    fs::write(root.join(MESSAGE), &first).unwrap();
    let done = run(&root, Run).unwrap();
    assert_eq!((done.cycles, done.messages), (5, 200));
    assert!(retained() && !done.pending);
    let restarted = run(&root, Run).unwrap();
    assert_eq!(
        (restarted.cycles, restarted.messages, restarted.pending),
        (5, 200, false)
    );
    assert_eq!(fs::read(root.join(MESSAGE)).unwrap(), first);
}

#[test]
fn final_preflight_error_survives_restart_until_a_fresh_success() {
    let (_tmp, root) = setup();
    let mut data = read(&root, INPUT);
    let good = data["ticks"].as_array_mut().unwrap().pop().unwrap();
    data["ticks"][0]["scans"][0]["observation"]["protected_dialog"] = json!(true);
    recording(&root, &data);
    assert_eq!(run(&root, Run).unwrap_err(), Error::Protected);
    assert!(!run(&root, Status).unwrap().ready);
    assert_eq!(run(&root, Run).unwrap_err(), Error::Protected);
    data["ticks"].as_array_mut().unwrap().push(good);
    recording(&root, &data);
    assert!(run(&root, Run).unwrap().ready);
    assert!(run(&root, Run).unwrap().ready);
}

#[test]
fn heartbeat_counts_only_consecutive_failures_per_room() {
    let (_tmp, root) = setup();
    let mut data = read(&root, INPUT);
    let mut beta = data["rooms"][0].clone();
    for key in ["name", "slug", "chat_id"] {
        beta[key] = json!("beta");
    }
    data["rooms"].as_array_mut().unwrap().push(beta);
    for (i, tick) in data["ticks"].as_array_mut().unwrap().iter_mut().enumerate() {
        let mut scan = tick["scans"][0].clone();
        scan["slug"] = json!("beta");
        scan["observation"]["title"] = json!("beta");
        scan["observation"]["id"] = json!("beta");
        scan["observation"]["protected_dialog"] = json!(true);
        tick["scans"][0]["observation"]["protected_dialog"] = json!(i == 0);
        tick["scans"].as_array_mut().unwrap().push(scan);
    }
    recording(&root, &data);
    for expected in [
        json!([{"slug":"alpha","count":1},{"slug":"beta","count":1}]),
        json!([{"slug":"beta","count":2}]),
    ] {
        assert_eq!(run(&root, Once).unwrap_err(), Error::Protected);
        assert_eq!(
            read(&root, "bus/status/relay.json")["rooms_failing"],
            expected
        );
        redacted(&json!(run(&root, Status).unwrap()));
    }
    // Incomplete manual input remains a preflight error, without counting
    // an unobserved room as another failed read.
    let mut partial = data["ticks"][1].clone();
    let at = partial["at_ms"].as_u64().unwrap() + 60_000;
    partial["at_ms"] = json!(at);
    partial["scans"].as_array_mut().unwrap().truncate(1);
    partial["scans"][0]["observation"]["observed_ms"] = json!(at - 100);
    data["ticks"].as_array_mut().unwrap().push(partial);
    recording(&root, &data);
    assert_eq!(run(&root, Once).unwrap_err(), Error::Driver);
    assert_eq!(
        read(&root, "bus/status/relay.json")["rooms_failing"],
        json!([{"slug":"beta","count":2}])
    );
}

#[test]
fn pause_keeps_the_heartbeat_current_until_a_new_tick_after_resume() {
    let (_tmp, root) = setup();
    let mut input = read(&root, INPUT);
    run(&root, Pause).unwrap();
    let paused = run(&root, Run).unwrap();
    assert!(paused.paused);
    assert_eq!((paused.cycles, paused.messages), (0, 0));
    let heartbeat = read(&root, "bus/status/relay.json");
    assert_eq!(heartbeat["state"], "paused");
    assert_eq!(heartbeat["heartbeat_at"], paused.heartbeat_at);
    let last_ms = input["ticks"][1]["at_ms"].as_i64().unwrap();
    assert_eq!(
        chrono::DateTime::parse_from_rfc3339(&paused.heartbeat_at)
            .unwrap()
            .timestamp_millis(),
        last_ms
    );
    assert!(!root.join(MESSAGE).exists());

    run(&root, Resume).unwrap();
    let mut next = input["ticks"][1].clone();
    next["at_ms"] = json!(last_ms + 60_000);
    let scan = &mut next["scans"][0];
    scan["scan_id"] = json!(3);
    scan["observation"]["scan_id"] = json!(3);
    scan["observation"]["observed_ms"] = json!(last_ms + 59_900);
    input["ticks"].as_array_mut().unwrap().push(next);
    fs::write(root.join(INPUT), input.to_string()).unwrap();
    let resumed = run(&root, Run).unwrap();
    assert!(!resumed.paused);
    assert_eq!((resumed.cycles, resumed.messages), (1, 1));
    assert_ne!(resumed.heartbeat_at, paused.heartbeat_at);
    assert!(root.join(MESSAGE).is_file());
}

#[test]
fn held_session_blocks_manual_collection_without_consuming_a_tick() {
    let (_tmp, root) = setup();
    let session = Session::acquire(&root).unwrap();
    assert!(matches!(run(&root, Once), Err(Error::Busy)));
    assert_eq!(fs::read_dir(root.join("bus")).unwrap().count(), 0);
    drop(session);
    assert_eq!(run(&root, Once).unwrap().messages, 1);
}

#[test]
fn expired_observation_and_duplicate_room_name_never_publish_messages() {
    let (_tmp, root) = setup();
    let mut expired = read(&root, INPUT);
    expired["ticks"][0]["scans"][0]["observation"]["observed_ms"] = json!(1);
    fs::write(root.join(INPUT), expired.to_string()).unwrap();
    assert!(matches!(run(&root, Once), Err(Error::Expired)));
    assert!(!root.join(MESSAGE).exists());

    let (_other, root) = setup();
    let mut duplicate = read(&root, INPUT);
    let mut room = duplicate["rooms"][0].clone();
    room["slug"] = json!("beta");
    room["chat_id"] = json!("fixture-beta");
    duplicate["rooms"].as_array_mut().unwrap().push(room);
    fs::write(root.join(INPUT), duplicate.to_string()).unwrap();
    assert!(matches!(run(&root, Once), Err(Error::Registry)));
    assert!(!root.join(MESSAGE).exists());
}

#[test]
fn linked_runtime_recording_is_refused_before_collection() {
    let (_tmp, root) = setup();
    let file = root.join(INPUT);
    fs::rename(&file, root.join("local/other.json")).unwrap();
    symlink("other.json", file).unwrap();
    assert!(matches!(run(&root, Once), Err(Error::Isolation)));
    assert_eq!(fs::read_dir(root.join("bus")).unwrap().count(), 0);
}

fn recording(root: &Path, value: &Value) {
    fs::write(root.join(INPUT), value.to_string()).unwrap();
}

#[test]
fn manual_once_leaves_due_schedule_for_new_messages() {
    for schedule in [
        json!({"mode":"daily","at":"11:40"}),
        json!({"mode":"interval","seconds":600}),
    ] {
        let (_tmp, root) = setup();
        let mut data = read(&root, INPUT);
        data["schedule"] = schedule;
        data["ticks"][1]["scans"][0]["rows"][0]["text"] = json!("SYNTHETIC_NEXT");
        recording(&root, &data);
        let manual = run(&root, Once).unwrap();
        assert_eq!((manual.cycles, manual.messages), (1, 1));
        let scheduled = run(&root, Run).unwrap();
        assert_eq!((scheduled.cycles, scheduled.messages), (2, 2));
        assert!(manual.schedule_due && !scheduled.schedule_due);
    }
}

#[test]
fn manual_once_while_paused_keeps_scheduled_ticks_paused() {
    let (_tmp, root) = setup();
    run(&root, Pause).unwrap();
    let manual = run(&root, Once).unwrap();
    assert_eq!((manual.cycles, manual.messages), (1, 1));
    assert!(manual.paused && manual.schedule_due);
    let paused = run(&root, Run).unwrap();
    assert!(paused.paused && paused.schedule_due);
    assert_eq!(paused.cycles, 1);
    assert_eq!(read(&root, "bus/status/relay.json")["state"], "paused");
}

#[test]
fn manual_failure_and_success_preserve_the_scheduled_retry_across_restarts() {
    let (_tmp, root) = setup();
    let mut data = read(&root, INPUT);
    data["schedule"] = json!({"mode":"daily","at":"11:40"});
    let template = data["ticks"][0].clone();
    let start = template["at_ms"].as_u64().unwrap();
    data["ticks"] = json!([]);
    for (seconds, action, protected) in [
        (0, Run, true),
        (10, Once, true),
        (20, Once, false),
        (59, Run, false),
        (60, Run, false),
    ] {
        let mut tick = template.clone();
        let at = start + seconds * 1000;
        tick["at_ms"] = json!(at);
        let scan = &mut tick["scans"][0];
        scan["observation"]["observed_ms"] = json!(at - 100);
        scan["observation"]["protected_dialog"] = json!(protected);
        scan["rows"][0]["text"] = json!(format!("SYNTHETIC_{seconds}"));
        data["ticks"].as_array_mut().unwrap().push(tick);
        recording(&root, &data);
        let result = run(&root, action);
        if action == Once {
            let progress = read(&root, "local/progress.json");
            assert_eq!(progress[2]["claims"]["last_ms"], start);
            assert_eq!(progress[2]["claims"]["blocks"], 1);
            assert_eq!(progress[2]["last_tick_ms"], at);
        }
        if protected {
            assert_eq!(result.unwrap_err(), Error::Protected);
        } else {
            let health = result.unwrap();
            let count = if seconds == 60 { 2 } else { 1 };
            assert_eq!((health.cycles, health.messages), (count, count));
            assert_eq!(health.schedule_due, seconds < 60);
        }
    }
}

#[test]
fn priority_orders_preflight_and_publication_with_stable_ties() {
    let (_tmp, root) = setup();
    let mut data = read(&root, INPUT);
    data["ticks"].as_array_mut().unwrap().truncate(1);
    data["rooms"][0]["priority"] = json!("low");
    for slug in ["zeta", "beta"] {
        let mut room = data["rooms"][0].clone();
        room["priority"] = json!("high");
        room["name"] = json!(slug);
        room["slug"] = json!(slug);
        room["chat_id"] = json!(slug);
        data["rooms"].as_array_mut().unwrap().push(room);
        let mut scan = data["ticks"][0]["scans"][0].clone();
        scan["slug"] = json!(slug);
        scan["observation"]["title"] = json!(slug);
        scan["observation"]["id"] = json!(slug);
        data["ticks"][0]["scans"].as_array_mut().unwrap().push(scan);
    }
    let mut bad = data.clone();
    let scans = &mut bad["ticks"][0]["scans"];
    scans[0]["observation"]["focused"] = json!(false);
    scans[1]["observation"]["protected_dialog"] = json!(true);
    scans[2]["observation"]["accessibility"] = json!(false);
    recording(&root, &bad);
    assert_eq!(run(&root, Doctor).unwrap_err(), Error::Protected);
    recording(&root, &data);
    run(&root, Resume).unwrap();
    fs::create_dir(root.join("bus/messages")).unwrap();
    let link = root.join("bus/messages/beta");
    symlink(root.join("local"), &link).unwrap();
    assert_eq!(run(&root, Once).unwrap_err(), Error::Isolation);
    assert!(root.join("bus/messages/zeta/2026-01-10").is_dir());
    assert!(!root.join(MESSAGE).exists());
    fs::remove_file(link).unwrap();
    assert_eq!(run(&root, Once).unwrap().messages, 3);
}

#[test]
fn a_block_does_not_consume_the_daily_slot_and_success_does() {
    let (_tmp, root) = setup();
    let mut data = read(&root, INPUT);
    data["schedule"] = json!({"mode":"daily","at":"11:40"});
    data["ticks"][0]["scans"][0]["observation"]["protected_dialog"] = json!(true);
    recording(&root, &data);
    assert_eq!(run(&root, Once).unwrap_err(), Error::Protected);
    let status = run(&root, Status).unwrap();
    assert_eq!(
        (status.cycles, status.messages, status.failed_rooms),
        (0, 0, 1)
    );
    assert!(status.schedule_due);
    assert!(!root.join("bus/rooms").exists());
    let health = run(&root, Run).unwrap();
    assert_eq!(
        (health.cycles, health.messages, health.failed_rooms),
        (1, 1, 0)
    );
    assert!(!health.schedule_due);
    let mut extra = data["ticks"][1].clone();
    let at = extra["at_ms"].as_u64().unwrap() + 60_000;
    extra["at_ms"] = json!(at);
    extra["scans"][0]["observation"]["observed_ms"] = json!(at - 10);
    extra["scans"][0]["rows"][0]["text"] = json!("PRIVATE_LATER");
    data["ticks"].as_array_mut().unwrap().push(extra);
    recording(&root, &data);
    let health = run(&root, Run).unwrap();
    assert_eq!((health.cycles, health.messages), (1, 1));
    assert!(!health.schedule_due);
}

#[test]
fn no_daily_claim_or_pin_if_freshness_is_lost_before_install() {
    for error in [Error::Expired, Error::Clock] {
        let (_tmp, root) = setup();
        let mut data = read(&root, INPUT);
        data["schedule"] = json!({"mode":"daily","at":"11:40"});
        let tick = &mut data["ticks"][0];
        let at = tick["at_ms"].as_u64().unwrap();
        let bad = if error == Error::Expired {
            at + 5_000
        } else {
            at + 1
        };
        tick["checks_ms"] = json!([at + 2, at + 3, bad]);
        recording(&root, &data);
        assert_eq!(run(&root, Once).unwrap_err(), error);
        let status = run(&root, Status).unwrap();
        assert!(status.schedule_due && !status.pending);
        assert_eq!(fs::read_dir(root.join("bus")).unwrap().count(), 0);
        data["ticks"][0]["checks_ms"] = json!([]);
        recording(&root, &data);
        assert_eq!(run(&root, Run).unwrap().cycles, 1);
    }
}

fn interrupt_publication(root: &Path, action: crate::RelayAction) -> Value {
    let mut data = read(root, INPUT);
    let tick = &mut data["ticks"][0];
    let at = tick["at_ms"].as_u64().unwrap();
    // One post-observation sample, two samples at each of intent, registry
    // and message. Expire as the dedupe mirror is about to be staged.
    let mut checks = vec![at; 7];
    checks.push(at + 5_000);
    tick["checks_ms"] = json!(checks);
    recording(root, &data);
    assert_eq!(run(root, action).unwrap_err(), Error::Expired);
    data["ticks"][0]["checks_ms"] = json!([]);
    data
}

#[test]
fn failed_rechecks_of_one_pending_tick_count_once_without_losing_its_intent() {
    let (_tmp, root) = setup();
    let data = interrupt_publication(&root, Once);
    let mut blocked = data.clone();
    blocked["ticks"][0]["scans"][0]["observation"]["protected_dialog"] = json!(true);
    recording(&root, &blocked);
    for _ in 0..2 {
        assert_eq!(run(&root, Once).unwrap_err(), Error::Protected);
        assert!(run(&root, Status).unwrap().pending);
        assert_eq!(
            read(&root, "bus/status/relay.json")["rooms_failing"],
            json!([{"slug":"alpha","count":1}])
        );
    }
    recording(&root, &data);
    let recovered = run(&root, Once).unwrap();
    assert_eq!((recovered.messages, recovered.failed_rooms), (1, 0));
    assert!(!recovered.pending);
}

#[test]
fn interrupted_publication_pins_the_batch_and_retries_without_a_second_message() {
    let (_tmp, root) = setup();
    let data = interrupt_publication(&root, Once);
    let original = fs::read(root.join(MESSAGE)).unwrap();
    let status = run(&root, Status).unwrap();
    assert!(status.pending && status.schedule_due);
    assert_eq!((status.messages, status.cycles), (0, 0));
    let checkpoint = read(&root, "local/progress.json");
    assert_eq!(
        checkpoint[2]["dedupe"]["retry"]["Fixture A"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let mut changed = data.clone();
    changed["ticks"][0]["scans"][0]["rows"][0]["text"] = json!("PRIVATE_CHANGED");
    recording(&root, &changed);
    assert_eq!(run(&root, Run).unwrap_err(), Error::Conflict);
    assert_eq!(read(&root, "local/progress.json"), checkpoint);
    recording(&root, &data);
    run(&root, Pause).unwrap();
    assert!(run(&root, Run).unwrap().pending);
    run(&root, Resume).unwrap();
    let done = run(&root, Run).unwrap();
    assert_eq!((done.messages, done.cycles), (1, 1));
    assert!(!done.pending);
    assert_eq!(fs::read(root.join(MESSAGE)).unwrap(), original);
    assert_eq!(
        fs::read_dir(root.join(MESSAGE).parent().unwrap())
            .unwrap()
            .count(),
        1
    );
    assert_eq!(
        read(&root, "local/dedupe.json")["retry"]["Fixture A"],
        json!([])
    );
}

#[test]
fn paused_once_recovers_only_a_manual_intent() {
    for action in [Once, Run] {
        let (_tmp, root) = setup();
        let data = interrupt_publication(&root, action);
        run(&root, Pause).unwrap();
        recording(&root, &data);
        assert!(run(&root, Run).unwrap().pending);
        if action == Run {
            assert_eq!(run(&root, Once).unwrap_err(), Error::Paused);
            assert!(run(&root, Status).unwrap().pending);
            run(&root, Resume).unwrap();
            assert_eq!(run(&root, Once).unwrap_err(), Error::RetryLater);
            assert!(!run(&root, Run).unwrap().pending);
        } else {
            let recovered = run(&root, Once).unwrap();
            assert!(recovered.paused && !recovered.pending && recovered.schedule_due);
            assert_eq!((recovered.cycles, recovered.messages), (1, 1));
        }
    }
}

#[test]
fn a_failed_destination_is_retryable_and_never_writes_through_a_link() {
    let (_tmp, root) = setup();
    let other = tempfile::tempdir().unwrap();
    run(&root, Resume).unwrap();
    let link = root.join("bus/messages");
    symlink(other.path(), &link).unwrap();
    assert_eq!(run(&root, Once).unwrap_err(), Error::Isolation);
    assert_eq!(fs::read_dir(other.path()).unwrap().count(), 0);
    assert!(run(&root, Status).unwrap().pending);
    fs::remove_file(link).unwrap();
    let health = run(&root, Once).unwrap();
    assert!(!health.pending);
    assert_eq!((health.messages, health.cycles), (1, 1));
    assert_eq!(run(&root, Run).unwrap().messages, 1);
}

#[test]
fn doctor_distinguishes_recorded_causes_without_disclosing_or_writing() {
    let (_tmp, root) = setup();
    let original = read(&root, INPUT);
    for (field, value, expected) in [
        ("/helper/identity", json!("PRIVATE_HELPER"), "helper"),
        ("/accessibility", json!(false), "permission"),
        ("/matches", json!(2), "selection"),
        ("/window_id", json!(8), "selection"),
        ("/focused", json!(false), "selection"),
        ("/test_send_enabled", json!(true), "forbidden"),
        ("/operation", json!("save"), "forbidden"),
        ("/protected_dialog", json!(true), "protected"),
    ] {
        let mut data = original.clone();
        *data["ticks"][0]["scans"][0]["observation"]
            .pointer_mut(field)
            .unwrap() = value;
        recording(&root, &data);
        let error = run(&root, Doctor).unwrap_err();
        assert_eq!(error.code(), expected);
        assert!(!error.advice().is_empty() && !error.advice().contains("PRIVATE_"));
        assert_eq!(fs::read_dir(root.join("local")).unwrap().count(), 1);
        assert_eq!(fs::read_dir(root.join("bus")).unwrap().count(), 0);
    }
}
