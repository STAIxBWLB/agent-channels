//! Restart the fixture role between calls and consume its bus through the portable reader.
use crate::{Error, RelayAction::*, Session, run};
use achan_core::io::kakao;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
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
        assert!(fs::read(root.join(MESSAGE)).unwrap() == original);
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

/// Changes the saved progress and keeps its checksum right.
fn progress(root: &Path, change: impl Fn(&str) -> String) {
    let file = root.join("local/progress.json");
    let saved = fs::read_to_string(&file).unwrap();
    let start = saved.find('{').unwrap();
    let state = change(saved[start..].trim_end().strip_suffix(']').unwrap());
    let digest = Sha256::digest(format!("{state}\n"));
    let saved = format!("[\"achan-relay-progress/v2\",\"{digest:x}\",{state}]\n");
    fs::write(&file, saved).unwrap();
}

/// An earlier version stored the file, but stopped before it recorded that.
/// The next read then estimates another day.
#[test]
fn a_moved_estimate_finds_the_file_of_its_retry() {
    let id = "a505aa67c793094d0940a1a2264701c19ddba10046ed47f6e8764b5c6481e133";
    let old = "83a098b3365cc9bb0c2a5e0b8a2da00ad8d326c3d8fa88c99c4c3134cc37821c";
    let (_tmp, root) = setup();
    let mut data = read(&root, INPUT);
    let second = &mut data["ticks"][1];
    let at = second["at_ms"].as_u64().unwrap() + 86_400_000;
    second["at_ms"] = json!(at);
    second["scans"][0]["observation"]["observed_ms"] = json!(at - 100);
    for tick in 0..2 {
        let row = &mut data["ticks"][tick]["scans"][0]["rows"][0];
        row["text"] = json!("left|right");
        row["sent_at_estimated"] = json!(true);
        row["sent_at"] = json!(format!("2026-01-1{tick}T11:40:00+09:00"));
    }
    recording(&root, &data);
    assert_eq!(run(&root, Once).unwrap().messages, 1);
    let bus = root.join("bus/messages/alpha");
    let day = bus.join("2026-01-10");
    let text = fs::read_to_string(day.join("114000-a505aa67.json")).unwrap();
    let text = text.replace(id, old);
    fs::remove_file(day.join("114000-a505aa67.json")).unwrap();
    fs::write(day.join("114000-83a098b3.json"), &text).unwrap();
    let ring = json!({"Fixture A":[id]}).to_string();
    let filed = [format!("\"rings\":{ring}"), "\"retry\":{}".into()];
    let failed = ["\"rings\":{}".into(), format!("\"retry\":{ring}")];
    progress(&root, |state| {
        assert!(filed.iter().all(|part| state.contains(part)), "{state}");
        let state = state.replace(&filed[0], &failed[0]);
        state.replace(&filed[1], &failed[1]).replace(id, old)
    });

    assert_eq!(run(&root, Run).unwrap().messages, 1);
    assert!(!bus.join("2026-01-11").exists());
    assert_eq!(fs::read_dir(&day).unwrap().count(), 1);
    let stored = day.join("114000-83a098b3.json");
    assert_eq!(fs::read_to_string(stored).unwrap(), text);
    let retry = read(&root, "local/dedupe.json")["retry"].clone();
    assert!(!retry.to_string().contains(old), "{retry}");
}

/// Files from before IDs of messages with a pipe changed, with either old ID.
#[test]
fn a_stored_file_tells_two_messages_with_one_old_id_apart() {
    let id = "a505aa67c793094d0940a1a2264701c19ddba10046ed47f6e8764b5c6481e133";
    let old = "83a098b3365cc9bb0c2a5e0b8a2da00ad8d326c3d8fa88c99c4c3134cc37821c";
    let dated = "87093e82ff8d4d8b188c9588c85f5b66c2892bf182e06d673b58422f5313d3ef";
    let twin = "114000-89ef2fa7.json";
    for (stored, broken) in [(old, false), (dated, false), (old, true)] {
        let (_tmp, root) = setup();
        let mut data = read(&root, INPUT);
        for tick in 0..2 {
            data["ticks"][tick]["scans"][0]["rows"][0]["text"] = json!("left|right");
        }
        let rows = &mut data["ticks"][1]["scans"][0]["rows"];
        let mut other = rows[0].clone();
        other["sender"] = json!("fixture-source|left");
        other["text"] = json!("right");
        rows.as_array_mut().unwrap().push(other);
        recording(&root, &data);
        assert_eq!(run(&root, Once).unwrap().messages, 1);

        // Turn the outcome into what an earlier version left.
        let day = root.join("bus/messages/alpha/2026-01-10");
        let name = |id: &str| format!("114000-{}.json", &id[..8]);
        let text = fs::read_to_string(day.join(name(id))).unwrap();
        let text = if broken {
            "invalid".into()
        } else {
            text.replace(id, stored)
        };
        fs::remove_file(day.join(name(id))).unwrap();
        fs::write(day.join(name(stored)), &text).unwrap();
        progress(&root, |state| state.replace(id, old));
        // Links beside it are no evidence either.
        let link = std::os::unix::fs::symlink::<&str, PathBuf>;
        link("2026-01-10", day.with_file_name("2026-01-08")).unwrap();
        fs::create_dir(day.with_file_name("2026-01-07")).unwrap();
        link("other", day.with_file_name("2026-01-07").join(name(stored))).unwrap();

        // A file that cannot be read is no evidence, so the old ID holds.
        let expected = if broken { 1 } else { 2 };
        assert_eq!(run(&root, Run).unwrap().messages, expected);
        let mut names: Vec<_> = fs::read_dir(&day)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names[0], name(stored));
        assert_eq!(names.get(1).map(String::as_str), (!broken).then_some(twin));
        assert_eq!(names.len(), expected as usize);
        assert_eq!(fs::read_to_string(day.join(name(stored))).unwrap(), text);
    }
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
    let at = data["ticks"][1]["at_ms"].as_u64().unwrap();
    data["ticks"][1]["checks_ms"] = json!([at, at, at, at + 5000]);
    recording(&root, &data);
    assert_eq!(run(&root, Run).unwrap_err(), Error::Expired);
    assert!(run(&root, Status).unwrap().pending);
    data["ticks"][1]["checks_ms"] = json!([]);
    recording(&root, &data);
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
    // A manual attempt past midnight counts for the new day, also before its slot.
    let night = 745 * 60_000;
    for (offset, action, expected) in [
        (0, Run, 1),
        (60_000, Run, 1),
        (night, Once, 2),
        (86_400_000, Run, 2),
    ] {
        if offset > 0 {
            let at = data["ticks"][0]["at_ms"].as_u64().unwrap() + offset;
            tick["at_ms"] = json!(at);
            tick["scans"][0]["observation"]["observed_ms"] = json!(at - 100);
            data["ticks"].as_array_mut().unwrap().push(tick.clone());
        }
        recording(&root, &data);
        assert_eq!(run(&root, action).unwrap_err(), Error::Protected);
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
fn failed_expansion_after_eviction_preserves_the_first_expansion() {
    check_recapture(Recapture::FailedExpansion);
}

#[test]
fn estimated_flag_change_after_eviction_preserves_the_first_envelope() {
    check_recapture(Recapture::Estimated);
}

#[test]
fn canonical_drift_and_altered_text_keep_the_first_file() {
    check_recapture(Recapture::Drift);
    check_recapture(Recapture::Altered);
}

enum Recapture {
    Missing,
    Linked,
    Foreign,
    Unreadable,
    Drift,
    Altered,
    Same,
    LateExpansion,
    FailedExpansion,
    Estimated,
}

#[test]
fn evicted_recaptures_below_high_water_still_report_differences() {
    for case in [
        Recapture::Same,
        Recapture::LateExpansion,
        Recapture::Estimated,
        Recapture::Altered,
    ] {
        replay_recapture(case, true);
    }
}

#[test]
fn unusable_older_records_do_not_block_collection() {
    for case in [
        Recapture::Unreadable,
        Recapture::Linked,
        Recapture::Foreign,
        Recapture::Missing,
    ] {
        replay_recapture(case, true);
    }
}

/// A live root ends on such a folder. A replay reads it, as it always did.
#[test]
fn a_replay_looks_for_older_messages_in_every_visible_folder() {
    let (_tmp, root) = setup();
    run(&root, Once).unwrap();
    let id = read(&root, MESSAGE)["message"]["id"].clone();
    let id = id.as_str().unwrap().replace("sha256:", "");
    let day = root.join(MESSAGE).parent().unwrap().to_owned();
    let notes = day.with_file_name("notes");
    fs::rename(&day, &notes).unwrap();
    // One that is no UTF-8 was never read. Other systems refuse such a name.
    #[cfg(target_os = "linux")]
    {
        let file = Path::new(MESSAGE).file_name().unwrap();
        // With a replacement character, the second one is too long to open.
        for name in [vec![0xff], [vec![b'a'; 253], vec![0xff]].concat()] {
            let name = <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&name);
            fs::create_dir(day.with_file_name(name)).unwrap();
            fs::copy(notes.join(file), day.with_file_name(name).join(file)).unwrap();
        }
    }
    let session = Session::acquire(&root).unwrap();
    assert_eq!(session.stored_messages("alpha", &[id]).unwrap().len(), 1);
}

fn check_recapture(case: Recapture) {
    replay_recapture(case, false);
}

fn replay_recapture(case: Recapture, advance: bool) {
    let (_tmp, root) = setup();
    let mut data = read(&root, INPUT);
    let unavailable = matches!(
        case,
        Recapture::Unreadable | Recapture::Linked | Recapture::Foreign | Recapture::Missing
    );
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
                        if advance && n == 2 && i == count - 1 {
                            other["sent_at"] = json!("2026-01-10T11:41:00+09:00");
                        }
                        other
                    })
                    .collect(),
            );
        } else if n >= 3 {
            let mut old = row.clone();
            old["sent_at"] = json!("2026-01-10T11:39:00+09:00");
            scan["rows"] = json!([old, row]);
            if n == 4 {
                if unavailable {
                    scan["rows"].as_array_mut().unwrap().push(json!({
                        "sender": "fixture-source", "text": "new arrival",
                        "sent_at": "2026-01-10T11:42:00+09:00"
                    }));
                }
                match case {
                    Recapture::Drift => scan["rows"][1]["text"] = json!("  SYNTHETIC_BODY  "),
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
    let path = root.join(MESSAGE);
    match case {
        Recapture::Altered | Recapture::Foreign => {
            let mut altered = read(&root, MESSAGE);
            altered["message"]["text"] = json!("PRIVATE_OTHER_CONTENT");
            if matches!(case, Recapture::Foreign) {
                altered["message"]["id"] = json!("foreign");
            }
            fs::write(&path, serde_json::to_vec_pretty(&altered).unwrap()).unwrap();
        }
        Recapture::Unreadable => fs::write(&path, b"invalid").unwrap(),
        Recapture::Linked => {
            let saved = root.join("saved");
            fs::rename(&path, &saved).unwrap();
            symlink(saved, &path).unwrap();
        }
        Recapture::Missing => fs::remove_file(&path).unwrap(),
        _ => assert!(fs::read(&path).unwrap() == first),
    }
    let original = fs::read(&path).ok();
    if advance && matches!(case, Recapture::LateExpansion) {
        let tick = &mut data["ticks"][4];
        let at = tick["at_ms"].as_u64().unwrap();
        tick["checks_ms"] = json!([at, at, at, at + 5000]);
        recording(&root, &data);
        assert_eq!(run(&root, Run).unwrap_err(), Error::Expired);
        assert!(run(&root, Status).unwrap().pending);
        data["ticks"][4]["checks_ms"] = json!([]);
        data["ticks"][4]["scans"][0]["rows"] = json!([]);
        recording(&root, &data);
    }
    let done = run(&root, Run).unwrap();
    let messages = if unavailable { 201 } else { 200 };
    assert!(retained() && !done.pending);
    let expected = u64::from(!unavailable && !matches!(case, Recapture::Same));
    for health in [done, run(&root, Run).unwrap(), run(&root, Status).unwrap()] {
        assert_eq!(
            (health.cycles, health.messages, health.pending),
            (5, messages, false)
        );
        if unavailable {
            let new = read(&root, "bus/messages/alpha/2026-01-10/114200-88cbbf11.json");
            assert_eq!(new["message"]["text"], "new arrival");
            assert!(
                read(&root, "local/progress.json")[2]["dates"]["Fixture A"]
                    .get(hash)
                    .is_none()
            );
        }
        assert_eq!(json!(health)["content_differences"], expected);
        redacted(&json!(health));
    }
    assert!(fs::read(&path).ok() == original);
    assert_eq!(path.is_symlink(), matches!(case, Recapture::Linked));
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
    assert!(!run(&root, Status).unwrap().pending);
    assert!(!root.join("bus/messages/zeta").exists());
    assert!(!root.join(MESSAGE).exists());
    fs::remove_file(link).unwrap();
    // Three observations, the batch, the registry and one message.
    let at = data["ticks"][0]["at_ms"].as_u64().unwrap();
    let mut checks = vec![at; 9];
    checks.push(at + 5000);
    data["ticks"][0]["checks_ms"] = json!(checks);
    recording(&root, &data);
    assert_eq!(run(&root, Once).unwrap_err(), Error::Expired);
    assert!(root.join("bus/messages/zeta/2026-01-10").is_dir());
    assert!(!root.join(MESSAGE).exists());
    data["ticks"][0]["checks_ms"] = json!([]);
    recording(&root, &data);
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

pub(crate) fn interrupt_publication(root: &Path, action: crate::RelayAction) -> Value {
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
    run(&root, Pause).unwrap();
    assert!(run(&root, Run).unwrap().pending);
    run(&root, Resume).unwrap();
    let done = run(&root, Run).unwrap();
    assert_eq!((done.messages, done.cycles), (1, 1));
    assert!(!done.pending);
    assert!(fs::read(root.join(MESSAGE)).unwrap() == original);
    assert_eq!(
        fs::read_dir(root.join(MESSAGE).parent().unwrap())
            .unwrap()
            .count(),
        1
    );
    let mirror = read(&root, "local/dedupe.json");
    assert_eq!(mirror["retry"], json!({}));
    assert_eq!(mirror, checkpoint[2]["pending"]["next"]["dedupe"]);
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

/// Only a live cycle records what became of each room.
#[test]
fn a_replayed_intent_with_live_outcomes_is_refused() {
    let (_tmp, root) = setup();
    let data = interrupt_publication(&root, Once);
    recording(&root, &data);
    let at = &data["ticks"][0]["at_ms"];
    // The field has its own place in the pin. Anywhere else the checksum
    // refuses the state first.
    let next = "\"next\":{";
    let saved = fs::read(root.join("local/progress.json")).unwrap();
    progress(&root, |state| {
        assert_eq!(state.matches(next).count(), 1);
        state.replace(
            next,
            &format!("\"rooms\":{{\"alpha\":{{\"read\":{at}}}}},{next}"),
        )
    });
    assert_eq!(run(&root, Once).unwrap_err(), Error::Checkpoint);
    assert!(!root.join("local/dedupe.json").exists());
    fs::write(root.join("local/progress.json"), saved).unwrap();
    assert_eq!(run(&root, Once).unwrap().cycles, 1);
}

#[test]
fn pending_gap_and_messages_survive_a_shortened_scan() {
    let (_tmp, root) = setup();
    let mut data = read(&root, INPUT);
    data["ticks"].as_array_mut().unwrap().truncate(1);
    let tick = &mut data["ticks"][0];
    let at = tick["at_ms"].as_u64().unwrap();
    let row = tick["scans"][0]["rows"][0].clone();
    tick["scans"][0]["rows"] = json!(vec![row; 101]);
    tick["checks_ms"] = json!([at, at, at, at + 5000]);
    recording(&root, &data);
    assert_eq!(run(&root, Run).unwrap_err(), Error::Expired);
    assert!(run(&root, Status).unwrap().pending);
    let saved = read(&root, "local/progress.json");
    assert_eq!(saved[2]["pending"]["gaps"]["alpha"], true);
    assert_eq!(
        saved[2]["pending"]["messages"].as_array().unwrap().len(),
        100
    );
    data["ticks"][0]["checks_ms"] = json!([]);
    data["ticks"][0]["scans"][0]["rows"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    recording(&root, &data);
    let done = run(&root, Run).unwrap();
    assert_eq!((done.truncated, done.messages, done.cycles), (1, 100, 1));
    assert_eq!(
        read(&root, "bus/status/relay.json")["truncated_last_cycle"],
        1
    );
    assert_eq!(run(&root, Status).unwrap().truncated, 1);
}

#[test]
fn replay_after_each_publication_boundary_never_replans() {
    // Expire before registry, message, mirror, heartbeat and final checkpoint.
    for samples in [3, 5, 7, 9, 11] {
        let (_tmp, root) = setup();
        let mut data = read(&root, INPUT);
        data["ticks"].as_array_mut().unwrap().truncate(1);
        let at = data["ticks"][0]["at_ms"].as_u64().unwrap();
        let mut checks = vec![at; samples];
        checks.push(at + 5000);
        data["ticks"][0]["checks_ms"] = json!(checks);
        recording(&root, &data);
        assert_eq!(run(&root, Once).unwrap_err(), Error::Expired);
        assert!(run(&root, Status).unwrap().pending);
        data["ticks"][0]["checks_ms"] = json!([]);
        data["ticks"][0]["scans"][0]["rows"] = json!([]);
        recording(&root, &data);
        for _ in 0..2 {
            let h = run(&root, Run).unwrap();
            assert_eq!((h.cycles, h.messages, h.pending), (1, 1, false));
            assert!(root.join(MESSAGE).exists());
            assert_eq!(
                fs::read_dir(root.join(MESSAGE).parent().unwrap())
                    .unwrap()
                    .count(),
                1
            );
        }
    }
}

#[test]
fn interrupted_between_messages_keeps_the_original_second_row() {
    let (_tmp, root) = setup();
    let mut data = read(&root, INPUT);
    data["ticks"].as_array_mut().unwrap().truncate(1);
    let tick = &mut data["ticks"][0];
    let at = tick["at_ms"].as_u64().unwrap();
    let row = tick["scans"][0]["rows"][0].clone();
    tick["scans"][0]["rows"] = json!([row, row]);
    let mut checks = vec![at; 7];
    checks.push(at + 5000);
    tick["checks_ms"] = json!(checks);
    recording(&root, &data);
    assert_eq!(run(&root, Once).unwrap_err(), Error::Expired);
    let first = fs::read(root.join(MESSAGE)).unwrap();
    let second = root.join("bus/messages/alpha/2026-01-10/114000-7e9b4bcb.json");
    assert!(!second.exists());
    data["ticks"][0]["checks_ms"] = json!([]);
    data["ticks"][0]["scans"][0]["rows"][1]["text"] = json!("PRIVATE_CHANGED");
    recording(&root, &data);
    assert_eq!(run(&root, Once).unwrap().messages, 2);
    assert!(fs::read(root.join(MESSAGE)).unwrap() == first);
    assert!(
        serde_json::from_slice::<Value>(&fs::read(&second).unwrap()).unwrap()["message"]["text"]
            == row["text"]
    );
    assert_eq!(run(&root, Run).unwrap().messages, 2);
}

#[test]
fn obstruction_before_and_after_intent_never_overwrites_foreign_bytes() {
    for pending in [false, true] {
        let (_tmp, root) = setup();
        let mut data = read(&root, INPUT);
        data["ticks"].as_array_mut().unwrap().truncate(1);
        recording(&root, &data);
        run(&root, Resume).unwrap();
        if pending {
            let at = data["ticks"][0]["at_ms"].as_u64().unwrap();
            data["ticks"][0]["checks_ms"] = json!([at, at, at, at + 5000]);
            recording(&root, &data);
            assert_eq!(run(&root, Once).unwrap_err(), Error::Expired);
            data["ticks"][0]["checks_ms"] = json!([]);
            recording(&root, &data);
        }
        let dest = root.join(MESSAGE);
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        let reference: Value = serde_json::from_slice(include_bytes!(
            "../../../tests/fixtures/io/kakao/bus/messages/alpha/2026-01-10/114000-2a53a97b.json"
        ))
        .unwrap();
        let mut cases = vec![("invalid".to_owned(), Error::UnreadableMessage)];
        for (pointer, value) in [
            ("/schema", json!("other")),
            ("/provider", json!("other")),
            ("/kind", json!("other")),
            ("/message/text", json!(3)),
            ("/message/sender", json!([])),
            ("/message/reply_to", json!({})),
            ("/message/sent_at_estimated", json!("false")),
            ("/message/is_me", json!(1)),
            ("/message/text_truncated", json!(null)),
            ("/message/captured_at", json!("invalid")),
            ("/message/attachments", json!({})),
        ] {
            let mut malformed = reference.clone();
            let (parent, key) = pointer.rsplit_once('/').unwrap();
            malformed.pointer_mut(parent).unwrap()[key] = value;
            cases.push((malformed.to_string(), Error::UnreadableMessage));
        }
        let mut missing = reference.clone();
        missing.as_object_mut().unwrap().remove("schema");
        cases.push((missing.to_string(), Error::UnreadableMessage));
        for (field, replacement) in [
            ("id", format!("sha256:2a53a97b{}", "f".repeat(56))),
            ("sent_at", "2026-01-10T11:40:01+09:00".into()),
            ("chat", "different".into()),
            ("room_slug", "different".into()),
        ] {
            let mut foreign = reference.clone();
            foreign["message"][field] = json!(replacement);
            cases.push((foreign.to_string(), Error::MessageIdentity));
        }
        for (bytes, expected) in cases {
            fs::write(&dest, &bytes).unwrap();
            let err = run(&root, Once).unwrap_err();
            assert_eq!(err, expected);
            assert!(!err.advice().is_empty());
            assert_eq!(run(&root, Status).unwrap().pending, pending);
            assert!(fs::read_to_string(&dest).unwrap() == bytes);
            fs::remove_file(&dest).unwrap();
        }
        fs::write(&dest, "").unwrap();
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o000)).unwrap();
        assert_eq!(run(&root, Once).unwrap_err(), Error::UnreadableMessage);
        fs::remove_file(&dest).unwrap();
        symlink(root.join(INPUT), &dest).unwrap();
        assert_eq!(run(&root, Once).unwrap_err(), Error::Isolation);
        assert_eq!(run(&root, Status).unwrap().pending, pending);
        fs::remove_file(&dest).unwrap();
        let h = run(&root, Once).unwrap();
        assert_eq!((h.messages, h.pending), (1, false));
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
    assert!(!run(&root, Status).unwrap().pending);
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

#[test]
fn pending_recapture_requires_the_original_file_before_recovery() {
    let (_tmp, root) = setup();
    run(&root, Resume).unwrap();
    let path = root.join(MESSAGE);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let original = include_bytes!(
        "../../../tests/fixtures/io/kakao/bus/messages/alpha/2026-01-10/114000-2a53a97b.json"
    );
    fs::write(&path, original).unwrap();
    let mut data = read(&root, INPUT);
    let tick = &mut data["ticks"][0];
    let at = tick["at_ms"].as_u64().unwrap();
    tick["checks_ms"] = json!([at, at, at, at + 5000]);
    recording(&root, &data);
    assert_eq!(run(&root, Once).unwrap_err(), Error::Expired);
    fs::remove_file(&path).unwrap();
    data["ticks"][0]["checks_ms"] = json!([]);
    data["ticks"][0]["scans"][0]["rows"] = json!([]);
    recording(&root, &data);
    for _ in 0..2 {
        let error = run(&root, Once).unwrap_err();
        assert_eq!(error, Error::MissingCapture);
        assert!(error.advice().contains("Restore"));
        assert!(!path.exists());
        assert!(run(&root, Status).unwrap().pending);
    }
    fs::write(&path, original).unwrap();
    let done = run(&root, Once).unwrap();
    assert_eq!((done.cycles, done.messages, done.pending), (1, 0, false));
    assert_eq!(json!(done)["content_differences"], 1);
    assert_eq!(fs::read(path).unwrap(), original);
}

#[test]
fn complete_hundred_row_scan_with_prior_watermark_is_not_truncated() {
    let (_tmp, root) = setup();
    let mut data = read(&root, INPUT);
    let mut next = data["ticks"][0].clone();
    let at = next["at_ms"].as_u64().unwrap() + 60000;
    next["at_ms"] = json!(at);
    let scan = &mut next["scans"][0];
    scan["observation"]["observed_ms"] = json!(at - 100);
    let mut row = scan["rows"][0].clone();
    row["sent_at"] = json!("2026-01-10T11:41:00+09:00");
    scan["rows"] = json!(vec![row; 100]);
    data["ticks"] = json!([data["ticks"][0], next]);
    recording(&root, &data);
    run(&root, Once).unwrap();
    let done = run(&root, Run).unwrap();
    assert_eq!((done.messages, done.truncated), (101, 0));
    assert_eq!(
        read(&root, "bus/status/relay.json")["truncated_last_cycle"],
        0
    );
    assert_eq!(run(&root, Status).unwrap().truncated, 0);
}

#[test]
fn relay_file_confirmation_after_restart_links_only_verified_bytes() {
    let (_tmp, root) = setup();
    let mut input = read(&root, INPUT);
    let file: Value =
        serde_json::from_slice(include_bytes!("../../../tests/fixtures/relay/file.json")).unwrap();
    input["file_limits"] = json!({"max_files":1, "max_bytes":3});
    for i in 0..2 {
        let scan = &mut input["ticks"][i]["scans"][0];
        scan["rows"][0]["file_name"] = json!("sample.txt");
        scan["files"] = json!([file[i]]);
    }
    fs::write(root.join(INPUT), input.to_string()).unwrap();
    let manifest = root.join("bus/media/captured.jsonl");
    assert_eq!(run(&root, Once).unwrap().pending_files, 1);
    assert!(!manifest.exists());
    assert_eq!(run(&root, Status).unwrap().pending_files, 1);
    let ledger = root.join("local/file-claims.json");
    let original = fs::read(&ledger).unwrap();
    fs::remove_file(&ledger).unwrap();
    assert!(matches!(run(&root, Run), Err(Error::Checkpoint)));
    fs::write(&ledger, b"{}").unwrap();
    assert!(matches!(run(&root, Run), Err(Error::Checkpoint)));
    assert!(!manifest.exists());
    fs::write(&ledger, original).unwrap();
    assert_eq!(run(&root, Run).unwrap().pending_files, 0);
    assert_eq!(fs::read_to_string(manifest).unwrap().lines().count(), 1);
    let result = collect_files(&root);
    assert_eq!(result["captures"]["linked"], 1);
    redacted(&result);
}

#[test]
fn relay_later_estimate_refiles_only_after_two_hundred_other_hashes() {
    let (_tmp, root) = setup();
    let mut input = read(&root, INPUT);
    let mut row = input["ticks"][0]["scans"][0]["rows"][0].clone();
    row["sent_at_estimated"] = json!(true);
    row["time_raw"] = json!("11:40");
    let mut later = row.clone();
    later["sent_at"] = json!("2026-01-10T11:41:00+09:00");
    let mut ticks = Vec::new();
    for (i, count) in [0, 100, 99, 0, 1, 0].into_iter().enumerate() {
        let mut tick = input["ticks"][0].clone();
        let at = tick["at_ms"].as_u64().unwrap() + 60_000 * i as u64;
        tick["at_ms"] = json!(at);
        let scan = &mut tick["scans"][0];
        scan["observation"]["observed_ms"] = json!(at - 100);
        scan["rows"] = if i == 0 {
            json!([row])
        } else if count == 0 {
            json!([later])
        } else {
            Value::Array(
                (0..count)
                    .map(|n| {
                        let mut other = row.clone();
                        other["text"] = json!(format!("other-{i}-{n}"));
                        other
                    })
                    .collect(),
            )
        };
        ticks.push(tick);
    }
    for i in [0, 5] {
        let scan = &mut ticks[i]["scans"][0];
        scan["rows"][0]["file_name"] = json!("sample.txt");
        scan["files"] = json!([confirmed_file(&scan["rows"][0]["sent_at"])]);
    }
    input["ticks"] = json!(ticks);
    recording(&root, &input);
    let destination = MESSAGE.replace("114000", "114100");
    for expected in [1, 101, 200, 200, 201] {
        assert_eq!(run(&root, Once).unwrap().messages, expected);
        assert!(!root.join(&destination).exists());
    }
    assert_eq!(run(&root, Once).unwrap().messages, 202);
    check_recurring_files(&root, &destination);
}

fn collect_files(root: &Path) -> Value {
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
    config["now"] = read(root, "bus/status/relay.json")["heartbeat_at"].clone();
    fs::write(root.join("kakao.json"), config.to_string()).unwrap();
    fs::create_dir(root.join("intake")).unwrap();
    fs::write(root.join("intake/sample.txt"), b"abc").unwrap();
    json!(kakao::collect(root, false).unwrap())
}

fn confirmed_file(sent: &Value) -> Value {
    let files: Value =
        serde_json::from_slice(include_bytes!("../../../tests/fixtures/relay/file.json")).unwrap();
    let mut file = files[1].clone();
    file["operation"] = json!("save");
    file["sent_at"] = sent.clone();
    file
}

fn check_recurring_files(root: &Path, later: &str) {
    let id = read(root, MESSAGE)["message"]["id"].clone();
    assert_eq!(read(root, later)["message"]["id"], id);
    let path = root.join("bus/media/captured.jsonl");
    let manifest = fs::read_to_string(&path).unwrap();
    assert_eq!(manifest.lines().count(), 2);
    for line in manifest.lines() {
        let record: Value = serde_json::from_str(line).unwrap();
        assert_eq!(record["message_id"], id);
        assert_eq!(record["schema"], "kakao-file/v1");
        assert!(record.get("sent_at").is_none());
    }
    let restarted = run(root, Run).unwrap();
    assert_eq!(restarted.pending_files, 0);
    assert_eq!(fs::read_to_string(path).unwrap(), manifest);
}

#[test]
fn relay_files_on_two_days_stay_ambiguous_for_the_reader() {
    let (_tmp, root) = setup();
    let mut data = read(&root, INPUT);
    for i in 0..2 {
        let tick = &mut data["ticks"][i];
        let at = tick["at_ms"].as_u64().unwrap() + i as u64 * 86_400_000;
        tick["at_ms"] = json!(at);
        let scan = &mut tick["scans"][0];
        scan["observation"]["observed_ms"] = json!(at - 100);
        let row = &mut scan["rows"][0];
        row["file_name"] = json!("sample.txt");
        if i == 1 {
            row["sent_at"] = json!("2026-01-11T11:40:00+09:00");
        }
        let file = confirmed_file(&row["sent_at"]);
        scan["files"] = json!([file]);
    }
    recording(&root, &data);
    assert_eq!(run(&root, Once).unwrap().messages, 1);
    assert_eq!(run(&root, Once).unwrap().messages, 2);
    check_recurring_files(&root, &MESSAGE.replace("01-10", "01-11"));
    let result = collect_files(&root);
    assert_eq!(result["captures"]["ambiguous"], 2);
    assert_eq!(result["captures"]["linked"], 0);
}

#[test]
fn relay_timeout_keeps_other_rooms_capture_in_the_same_tick() {
    let (_tmp, root) = setup();
    let mut input = read(&root, INPUT);
    input["ticks"].as_array_mut().unwrap().truncate(1);
    input["rooms"].as_array_mut().unwrap().push(json!({
        "slug":"beta","chat_id":"beta-id","name":"Beta","priority":"low",
        "managed":true,"send_allowed":false
    }));
    let files: Value =
        serde_json::from_slice(include_bytes!("../../../tests/fixtures/relay/file.json")).unwrap();
    let scans = input["ticks"][0]["scans"].as_array_mut().unwrap();
    scans[0]["rows"][0]["file_name"] = json!("sample.txt");
    scans[0]["files"] = json!([files[0]]);
    let mut beta = scans[0].clone();
    beta["slug"] = json!("beta");
    beta["observation"]["title"] = json!("Beta");
    beta["observation"]["id"] = json!("beta-id");
    let mut saved = confirmed_file(&files[0]["sent_at"]);
    saved["message_id"] =
        json!("sha256:23c9bfd3ec6bfb71c04e7e10a874f62d101558feafc1f24bcf7a6973904cfb03");
    beta["files"] = json!([saved]);
    scans.push(beta);
    recording(&root, &input);
    assert_eq!(run(&root, Once).unwrap().pending_files, 1);
    assert_eq!(run(&root, Status).unwrap().pending_files, 1);
    assert_eq!(read(&root, "bus/media/captured.jsonl")["room_slug"], "beta");
}

const LIVE_MARKER: &[u8] = b"achan-relay-live/v1\n";

/// The fixture settings with another version and other forms. `None` removes
/// the recording.
fn form(schema: u8, ticks: Option<Value>, live: Option<Value>) -> Vec<u8> {
    let mut config: Value = serde_json::from_slice(RUNTIME).unwrap();
    config["schema"] = json!(format!("achan-relay-runtime/v{schema}"));
    let config = config.as_object_mut().unwrap();
    let recorded = config.remove("ticks").unwrap();
    if let Some(ticks) = ticks {
        let ticks = if ticks == json!("same") {
            recorded
        } else {
            ticks
        };
        config.insert("ticks".into(), ticks);
    }
    if let Some(live) = live {
        config.insert("live".into(), live);
    }
    serde_json::to_vec(config).unwrap()
}

fn files(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut all = Vec::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all.extend(files(&path));
        } else {
            all.push((path.clone(), fs::read(path).unwrap()));
        }
    }
    all.sort();
    all
}

/// Every byte that a replay left on the bus and in its saved state. The
/// expected hashes come from the code before a live root could change the same
/// path. A new value means that a replay no longer writes the same bytes.
fn replayed(root: &Path) -> String {
    let mut hash = Sha256::new();
    for (path, bytes) in files(&root.join("bus")) {
        let path = path.strip_prefix(root).unwrap().display().to_string();
        hash.update(format!("{path} {}\n", bytes.len()));
        hash.update(bytes);
    }
    hash.update(fs::read(root.join("local/progress.json")).unwrap());
    format!("{:x}", hash.finalize())
}

#[test]
fn a_recording_replays_the_same_under_both_versions() {
    // The answer for a room decides about live reading only.
    let answered = |answer: bool| {
        let mut config: Value = serde_json::from_slice(RUNTIME).unwrap();
        for room in config["rooms"].as_array_mut().unwrap() {
            room["read_allowed"] = json!(answer);
        }
        serde_json::to_vec(&config).unwrap()
    };
    let (yes, no) = (answered(true), answered(false));
    for settings in [RUNTIME, &form(2, Some(json!("same")), None), &yes, &no] {
        let (_tmp, root) = setup();
        fs::write(root.join(INPUT), settings).unwrap();
        run(&root, Run).unwrap();
        assert!(root.join(MESSAGE).exists());
        assert_eq!(
            replayed(&root),
            "841c44352059df493acf847433f70a104de2e2504ea57b54fb3299d8745f6e3f"
        );
    }
}

#[test]
fn a_daily_recording_blocked_before_midnight_keeps_its_results() {
    let (_tmp, root) = setup();
    let mut data = read(&root, INPUT);
    data["schedule"] = json!({"mode":"daily","at":"11:40"});
    let template = data["ticks"][0].clone();
    data["ticks"] = json!([]);
    let mut seen = Vec::new();
    // 23:59 KST, then ten minutes past midnight and 11:45 on the next day.
    for (at, protected) in [
        (1_768_057_140_000_u64, true),
        (1_768_057_800_000, false),
        (1_768_099_500_000, false),
    ] {
        let mut tick = template.clone();
        tick["at_ms"] = json!(at);
        let observation = &mut tick["scans"][0]["observation"];
        observation["observed_ms"] = json!(at - 100);
        observation["protected_dialog"] = json!(protected);
        data["ticks"].as_array_mut().unwrap().push(tick);
        recording(&root, &data);
        let result = run(&root, Run).map(|health| (health.cycles, health.schedule_due));
        seen.push((result, replayed(&root)));
    }
    let hash = |text: &str| text.to_owned();
    assert_eq!(
        seen,
        [
            (
                Err(Error::Protected),
                hash("5a7f815510540bca649f3e6cef5007b63b1ab6a74e9b124ed641f308cd1bf5e3")
            ),
            (
                Err(Error::Protected),
                hash("bacc63e1806b2a61ee61e4d72ee28270cda746330c4fd6942a88f3de689a2aa6")
            ),
            (
                Ok((1, false)),
                hash("4b886bcb608dfe407dfeb3e2af2923264f40e1f971d0bd0b4932fa38c1575191")
            ),
        ]
    );
}

#[test]
fn a_recording_has_no_first_start() {
    let (_tmp, root) = setup();
    run(&root, Run).unwrap();
    progress(&root, |state| {
        let changed = state.replace(r#""blocks":0"#, r#""blocks":0,"since_ms":1"#);
        assert_ne!(changed, state);
        changed
    });
    let before = files(&root);
    for action in [Run, Once, Status, Pause] {
        assert_eq!(run(&root, action).unwrap_err(), Error::Checkpoint);
    }
    assert!(files(&root) == before);
}

#[test]
fn settings_name_exactly_one_form() {
    let (_tmp, root) = setup();
    let pin = json!({"path":"/opt/fixture/helper", "sha256":"a".repeat(64),
        "version":"1.0.0", "requirement":"identifier fixture"});
    let helper = |key: &str, value: Value| {
        let mut pin = pin.clone();
        pin[key] = value;
        form(2, None, Some(json!({"helper":pin})))
    };
    let same = || Some(json!("same"));
    let live = || Some(json!({}));
    for (case, settings) in [
        form(1, None, live()),
        form(1, same(), live()),
        form(1, None, None),
        form(2, same(), live()),
        form(2, None, None),
        form(2, Some(Value::Null), live()),
        form(2, same(), Some(Value::Null)),
        form(2, Some(json!([])), None),
        form(2, None, Some(json!([]))),
        form(2, None, Some(json!({"room":"alpha"}))),
        form(2, None, Some(json!({"helper":null}))),
        form(2, None, Some(json!({"helper":"/opt/fixture/helper"}))),
        form(
            2,
            None,
            Some(json!({"helper":{"path":"/opt/fixture/helper"}})),
        ),
        helper("path", json!("helper")),
        helper("sha256", json!("A".repeat(64))),
        helper("sha256", json!("a".repeat(63))),
        helper("version", json!("")),
        helper("requirement", json!("")),
        helper("team", json!("fixture")),
        form(3, same(), None),
        form(3, None, live()),
    ]
    .iter()
    .enumerate()
    {
        fs::write(root.join(INPUT), settings).unwrap();
        let before = files(&root);
        for action in [Doctor, Status] {
            assert_eq!(
                run(&root, action).err(),
                Some(Error::Recording),
                "case {case}"
            );
        }
        assert!(files(&root) == before);
    }
}

#[test]
fn no_command_replays_into_a_live_root_or_reads_live_in_a_fixture() {
    let live = form(2, None, Some(json!({})));
    // A live root refuses every command before it creates its binding.
    for settings in [RUNTIME, &live] {
        let (_tmp, root) = setup();
        fs::write(root.join(".achan-relay"), LIVE_MARKER).unwrap();
        fs::write(root.join(INPUT), settings).unwrap();
        let before = files(&root);
        for action in [Doctor, Status, Once, Run, Pause, Resume, Panel(0)] {
            let error = run(&root, action).unwrap_err();
            assert_eq!(error, Error::LiveRoot);
            assert_eq!(error.code(), "marker");
            assert!(error.advice().contains("live relay root"));
        }
        assert!(files(&root) == before);
        // The old relay's mark still keeps every session out.
        fs::write(root.join("local/incumbent.running"), b"").unwrap();
        assert_eq!(Session::acquire(&root).err(), Some(Error::Incumbent));
    }
    // So does a fixture root with the live form.
    let (_tmp, root) = setup();
    fs::write(root.join(INPUT), &live).unwrap();
    let before = files(&root);
    for action in [Doctor, Status, Once, Run, Pause, Resume, Panel(8765)] {
        assert_eq!(run(&root, action).err(), Some(Error::Marker));
    }
    assert!(files(&root) == before);
}
