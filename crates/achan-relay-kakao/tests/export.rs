//! The incumbent's files, invented here, turned into a checkpoint.
use super::{super::export, *};
use std::os::unix::fs::PermissionsExt;

const SLOT: u64 = 1_768_013_100_000;
const DAY: u64 = 86_400_000;
const HISTORY_FILE: &str = "copy/state/dedupe.json";
const CYCLE: &str = "copy/bus/status/last-cycle.json";
const NIGHTS: &str = "copy/state/cycle-history.json";
const HEARTBEAT: &str = "copy/bus/status/relay.json";
const ROOMS: &str = "copy/bus/rooms/rooms.json";
const FAILING: &str = "copy/state/rooms-failing.json";
const CONFIG: &str = "copy/config.yaml";
const CLAIM: &str = "copy/state/daily-claimed-kst-date";
const SENT: &str = "copy/bus/outbox/done/sent.json";
const SETTINGS_YAML: &str = "schedule:\n  time: \"11:45\"\nui:\n  token: PRIVATE_TOKEN\n\
    chats:\n  - name: Fixture A\n    enabled: true\n    priority: high\n    note: kept\n";

/// The incumbent records two IDs per message. The older one has no date.
fn id(time: &str, text: &str) -> String {
    sha(format!("Fixture A|{time}|fixture-source|{text}").as_bytes())
}

fn cycle(finished: &str) -> Value {
    json!({"schema":"kakao-cycle/v1","last_ended":{"cycle_id":"c","kind":"scheduled",
        "outcome":"completed","started_at":finished,"finished_at":finished,"rooms_read":1,
        "rooms_failed":0,"new_messages":0,"files_captured":0},"last_with_news":null})
}

struct Source {
    r: Rehearsal,
}

impl Source {
    /// The incumbent has finished a quiet cycle with one message on file.
    fn new() -> Self {
        let r = Rehearsal::new();
        let mut runtime = get(&r.path(SETTINGS));
        runtime["schedule"] = json!({"mode":"daily","at":"11:45"});
        // The next tick is a day later and shows the same text again.
        let tick = &mut runtime["ticks"][1];
        tick["at_ms"] = json!(FIRST + DAY);
        let scan = &mut tick["scans"][0];
        scan["observation"]["observed_ms"] = json!(FIRST + DAY - 100);
        let mut row = scan["rows"][0].clone();
        row["sent_at"] = json!("2026-01-11T11:40:00+09:00");
        scan["rows"].as_array_mut().unwrap().push(row);
        set(&r.path(SETTINGS), &runtime);

        set(
            &r.path(HISTORY_FILE),
            &json!({"rings":{"Fixture A":[id("2026-01-10T11:40", "SYNTHETIC_BODY"),
                    id("11:40", "SYNTHETIC_BODY")],"PRIVATE_OTHER":["x"]},
                "origins":{"Fixture A":"Fixture A"},
                "high_water":{"Fixture A":"2026-01-10T11:40:00+09:00"},
                "retry":{"Fixture A":["PRIVATE_RETRY"]},"future":{"nested":[1]}}),
        );
        set(&r.path(CYCLE), &cycle("2026-01-10T11:45:01+09:00"));
        set(
            &r.path(ROOMS),
            &json!({"updated_at":"","rooms":[{"name":"Fixture A","slug":"alpha",
                "last_message":"PRIVATE_LAST","managed":true,"opaque":[1]}]}),
        );
        fs::write(r.path("copy/config.yaml"), SETTINGS_YAML).unwrap();
        fs::write(r.path("copy/state/daily-claimed-2026-01-10"), "").unwrap();
        let done = |id: &str, result: Value| {
            set(
                &r.path(&format!("copy/bus/outbox/done/{id}.json")),
                &json!({"schema":"kakao-send/v1","id":id,"text":"PRIVATE_TEXT","result":result}),
            );
        };
        done(
            "sent",
            json!({"ok":true,"error":null,"sent_at":"2026-01-10T01:02:03+09:00"}),
        );
        done("stopped", json!({"ok":false,"error":"PRIVATE_ERROR"}));
        fs::set_permissions(r.path("copy"), fs::Permissions::from_mode(0o700)).unwrap();
        Self { r }
    }

    fn export(&self, out: &str) -> Result<super::super::Export> {
        let r = &self.r;
        export(&r.path("copy"), &r.path(SETTINGS), &r.path(out))
    }

    /// Both sides run every 300 seconds instead of once a day.
    fn interval(&self) {
        let text = SETTINGS_YAML.replace("schedule:\n  time: \"11:45\"\n", "");
        fs::write(self.r.path("copy/config.yaml"), text).unwrap();
        let schedule = json!({"mode":"interval","seconds":300});
        self.r.edit(SETTINGS, "/schedule", schedule);
    }

    /// Every blocker is found, nothing is written and nothing is changed.
    fn blocked(&self, expected: &[&str]) {
        let before = tree(&self.r.root);
        let found = self.export("blocked.json").unwrap();
        assert_eq!(found.blockers, expected);
        assert!(!found.written);
        assert_eq!(tree(&self.r.root), before);
    }
}

#[test]
fn export_passes_the_takeover_and_survives_the_rollback() {
    let mut s = Source::new();
    let before = tree(&s.r.path("copy"));
    fs::remove_file(s.r.path(CHECKPOINT)).unwrap();
    let found = s.export(CHECKPOINT).unwrap();
    assert!(found.written && found.blockers.is_empty(), "{found:?}");
    assert_eq!(
        json!(found),
        json!({"written":true,"blockers":[],"rooms":1,"rooms_left_out":1,
            "remembered_messages":2,"messages_left_out":0,"retries_left_out":1,
            "failed_rooms":0,"requests_pending":0,"requests_done":2,"sends_unconfirmed":1,
            "unknown_fields":3})
    );
    assert_eq!(tree(&s.r.path("copy")), before);
    let mode = fs::metadata(s.r.path(CHECKPOINT)).unwrap().permissions();
    assert_eq!(mode.mode() & 0o777, 0o600);
    let text = fs::read_to_string(s.r.path(CHECKPOINT)).unwrap();
    assert!(!text.contains("PRIVATE"), "{text}");
    let original = get(&s.r.path(CHECKPOINT));
    assert_eq!(original["claims"]["daily_ms"], SLOT);
    assert_eq!(original["last_tick_ms"], FIRST);
    assert_eq!(original["rooms"][0]["opaque"], json!([1]));

    let r = &mut s.r;
    assert!(r.preview().compatible, "{:?}", r.preview());
    takeover(&r.root, &mut r.manager).unwrap();
    // The message filed before is known by its older ID. A new one and the
    // same text on the next day are both taken in.
    let first = fs::read(r.path(MESSAGE)).unwrap();
    assert_eq!(collect(&r.root, &mut r.manager).unwrap().messages, 2);
    assert_eq!(fs::read(r.path(MESSAGE)).unwrap(), first);
    rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(r.manager.sends(), 0);
    let rolled = get(&r.path(CHECKPOINT));
    assert!(hashes(&rolled).is_superset(&hashes(&original)));
    for key in ["incumbent", "rooms", "sends", "protocol"] {
        assert_eq!(rolled[key], original[key], "{key}");
    }
}

#[test]
fn export_writes_the_same_checkpoint_for_a_live_root() {
    let mut s = Source::new();
    fs::remove_file(s.r.path(CHECKPOINT)).unwrap();
    assert!(s.export("recorded.json").unwrap().written);
    s.r.live();
    // The owner's answer is for the live relay alone.
    s.r.edit(SETTINGS, "/rooms/0/read_allowed", json!(true));
    assert!(s.export(CHECKPOINT).unwrap().written);
    let read = |name: &str| fs::read(s.r.path(name)).unwrap();
    assert!(read("recorded.json") == read(CHECKPOINT));
    let r = &mut s.r;
    assert_eq!(
        takeover(&r.root, &mut r.manager).unwrap().phase,
        Phase::Active
    );
    assert_eq!(
        rollback(&r.root, &mut r.manager).unwrap().phase,
        Phase::RolledBack
    );
    assert_eq!(r.manager.sends(), 0);
}

#[test]
fn export_carries_a_matching_interval() {
    let mut s = Source::new();
    fs::remove_file(s.r.path(CHECKPOINT)).unwrap();
    // The incumbent uses 300 seconds without a setting and 60 at the least.
    for (set, seconds, fits) in [
        ("", 300, true),
        ("", 299, false),
        ("poll_interval_seconds: 5\n", 60, true),
        ("poll_interval_seconds: 5\n", 5, false),
        ("poll_interval_seconds: 900\n", 300, false),
        ("poll_interval_seconds: 900\n", 900, true),
    ] {
        let text = SETTINGS_YAML.replace("schedule:\n  time: \"11:45\"\n", set);
        fs::write(s.r.path("copy/config.yaml"), text).unwrap();
        let schedule = json!({"mode":"interval","seconds":seconds});
        s.r.edit(SETTINGS, "/schedule", schedule);
        if fits {
            let _ = fs::remove_file(s.r.path(CHECKPOINT));
            assert!(s.export(CHECKPOINT).unwrap().written, "{set}{seconds}");
        } else {
            s.blocked(&["schedule_difference"]);
        }
    }
    // Only a scheduled cycle starts an interval. A daily schedule does not
    // need one, and a kind that is not known is damage.
    let ended = |kind: &str| {
        let mut record = cycle("2026-01-10T11:45:01+09:00");
        record["last_ended"]["kind"] = json!(kind);
        set(&s.r.path(CYCLE), &record);
    };
    for (kind, reason) in [
        ("manual", vec!["cycle_manual"]),
        ("other", vec!["cycle_missing", "cycle_unreadable"]),
    ] {
        ended(kind);
        s.blocked(&reason);
    }
    ended("scheduled");
    // A failing room carries its cycle as nanoseconds, not as a date.
    let failing = |cycle: &str| {
        let rooms = json!({"rooms":{"alpha":{"count":2,"cycle":cycle}}});
        set(&s.r.path(FAILING), &rooms);
    };
    for (cycle, reason) in [
        ("2026-01-10", "failures_unreadable"),
        ("-1", "failures_unreadable"),
        ("1768013102000000000", "cycle_unfinished"),
    ] {
        failing(cycle);
        s.blocked(&[reason]);
    }
    failing("1768013100999999999");
    fs::remove_file(s.r.path(CHECKPOINT)).unwrap();
    assert_eq!(s.export(CHECKPOINT).unwrap().failed_rooms, 1);
    // The daily markers in the copy count for nothing here.
    fs::write(s.r.path("copy/state/daily-claimed-2026-01-11"), "").unwrap();
    s.export("again.json").unwrap();
    let saved = get(&s.r.path(CHECKPOINT));
    assert_eq!(get(&s.r.path("again.json")), saved);
    assert_eq!(
        saved["claims"],
        json!({"paused":false,"last_ms":FIRST,"daily_ms":null,"interval_ms":FIRST,"blocks":0})
    );
    assert_eq!(saved["failures"], json!({"alpha":2}));
    let cycles = json!({"alpha":"1768013100999999999"});
    assert_eq!(saved["failure_cycles"], cycles);

    let r = &mut s.r;
    assert!(r.preview().compatible, "{:?}", r.preview());
    takeover(&r.root, &mut r.manager).unwrap();
    assert_eq!(collect(&r.root, &mut r.manager).unwrap().messages, 2);
    rollback(&r.root, &mut r.manager).unwrap();
    assert!(hashes(&get(&r.path(CHECKPOINT))).is_superset(&hashes(&saved)));
}

#[test]
fn export_needs_a_last_cycle_that_completed() {
    let s = Source::new();
    fs::remove_file(s.r.path(CHECKPOINT)).unwrap();
    let ended = |kind: &str, outcome: Value| {
        let mut record = cycle("2026-01-10T11:45:01+09:00");
        record["last_ended"]["kind"] = json!(kind);
        record["last_ended"]["outcome"] = outcome;
        set(&s.r.path(CYCLE), &record);
    };
    for interval in [false, true] {
        if interval {
            s.interval();
        }
        for (outcome, reason) in [("blocked", "cycle_blocked"), ("paused", "cycle_paused")] {
            ended("scheduled", json!(outcome));
            s.blocked(&[reason]);
            // Only an interval also refuses a cycle that was started by hand.
            ended("manual", json!(outcome));
            let mut reasons = vec![reason];
            reasons.extend(interval.then_some("cycle_manual"));
            reasons.sort_unstable();
            s.blocked(&reasons);
        }
        // Anything but a known word is damage, also an object that names one.
        for outcome in [
            json!("other"),
            json!(null),
            json!({"completed":null}),
            json!({"blocked":null}),
        ] {
            ended("scheduled", outcome);
            s.blocked(&["cycle_missing", "cycle_unreadable"]);
        }
        ended("scheduled", json!("completed"));
        s.r.edit(CYCLE, "/last_ended/kind", json!({"scheduled":null}));
        s.blocked(&["cycle_missing", "cycle_unreadable"]);
        ended("scheduled", json!("completed"));
        assert!(s.export(CHECKPOINT).unwrap().written);
        fs::remove_file(s.r.path(CHECKPOINT)).unwrap();
    }
}

/// The incumbent saves the night first, and only logs a record it cannot write.
#[test]
fn export_refuses_a_cycle_record_older_than_the_history() {
    let s = Source::new();
    fs::remove_file(s.r.path(CHECKPOINT)).unwrap();
    let night = |finished: &str, outcome: Value| {
        json!({"date":&finished[..10],"outcome":outcome,"finished_at":finished,
            "rooms_read":1,"rooms_failed":0,"new_messages":1,"files_captured":0,
            "duration_seconds":1})
    };
    let earlier = night("2026-01-09T11:45:01+09:00", json!("blocked"));
    let passes = || {
        assert_eq!(s.export(CHECKPOINT).unwrap().blockers, [""; 0]);
        fs::remove_file(s.r.path(CHECKPOINT)).unwrap();
    };
    for interval in [false, true] {
        if interval {
            s.interval();
        }
        for outcome in ["completed", "blocked", "paused"] {
            set(&s.r.path(CYCLE), &cycle("2026-01-10T11:45:01+09:00"));
            let later = night("2026-01-10T11:50:01+09:00", json!(outcome));
            set(&s.r.path(NIGHTS), &json!([earlier, later]));
            s.blocked(&["cycle_stale"]);
            // The next cycle completed and its record was saved.
            set(&s.r.path(CYCLE), &cycle("2026-01-10T11:55:01+09:00"));
            passes();
        }
        // The same cycle in both files, and a history that was not saved.
        set(&s.r.path(CYCLE), &cycle("2026-01-10T11:45:01+09:00"));
        let same = night("2026-01-10T11:45:01+09:00", json!("completed"));
        for nights in [json!([]), json!([earlier]), json!([earlier, same])] {
            set(&s.r.path(NIGHTS), &nights);
            passes();
        }
        let mut unknown = same.clone();
        unknown["other"] = json!(1);
        for nights in [
            json!({}),
            json!([[]]),
            json!([unknown]),
            json!([night("yesterday!", json!("completed"))]),
            json!([night("2026-01-10T11:45:01+09:00", json!("other"))]),
        ] {
            set(&s.r.path(NIGHTS), &nights);
            s.blocked(&["cycle_unreadable"]);
        }
        // The incumbent writes every field, each in one form.
        for field in same.as_object().unwrap().keys() {
            let mut night = same.clone();
            night[field] = json!(-1.5);
            set(&s.r.path(NIGHTS), &json!([night]));
            s.blocked(&["cycle_unreadable"]);
            night.as_object_mut().unwrap().remove(field);
            set(&s.r.path(NIGHTS), &json!([night]));
            s.blocked(&["cycle_unreadable"]);
        }
        for field in [
            "rooms_read",
            "rooms_failed",
            "new_messages",
            "files_captured",
        ] {
            let mut night = same.clone();
            night[field] = json!(-1);
            set(&s.r.path(NIGHTS), &json!([night]));
            s.blocked(&["cycle_unreadable"]);
        }
        fs::remove_file(s.r.path(NIGHTS)).unwrap();
        passes();
    }
}

#[test]
fn export_matches_the_last_scheduled_attempt_to_its_start_date_and_end() {
    for interval in [false, true] {
        let s = Source::new();
        if interval {
            s.interval();
        }
        // The cycle crossed midnight. The night's counts include earlier attempts.
        let end = "2026-01-11T00:00:01+09:00";
        let mut record = cycle(end);
        record["last_ended"]["started_at"] = json!("2026-01-10T23:59:59+09:00");
        set(&s.r.path(CYCLE), &record);
        let mut night = json!({"date":"2026-01-10","outcome":"completed","finished_at":end,
            "rooms_read":1,"rooms_failed":0,"new_messages":3,"files_captured":2,
            "duration_seconds":15});
        set(&s.r.path(NIGHTS), &json!([night]));
        assert!(s.export("agreed.json").unwrap().written);
        for outcome in ["blocked", "paused"] {
            night["outcome"] = json!(outcome);
            set(&s.r.path(NIGHTS), &json!([night]));
            s.blocked(&["cycle_unreadable"]);
        }

        s.r.edit(NIGHTS, "/0/date", json!("2026-01-09"));
        assert!(s.export("different-night.json").unwrap().written);
        set(&s.r.path(NIGHTS), &json!([night]));
        s.r.edit(CYCLE, "/last_ended/kind", json!("manual"));
        if interval {
            s.blocked(&["cycle_manual"]);
        } else {
            assert!(s.export("manual.json").unwrap().written);
        }
    }
}

/// A manual cycle is not in the history. Only the heartbeat tells of one whose
/// record was not saved.
#[test]
fn export_refuses_a_cycle_record_older_than_the_heartbeat() {
    let s = Source::new();
    fs::remove_file(s.r.path(CHECKPOINT)).unwrap();
    let status = |started: Value, finished: Value| {
        let status = json!({"state":"running","last_cycle_started":started,
            "last_cycle_finished":finished,"last_cycle_summary":null,
            "last_error":"PRIVATE_ERROR"});
        set(&s.r.path(HEARTBEAT), &status);
    };
    let heartbeat = |finished: Value| status(json!("2026-01-10T11:45:00+09:00"), finished);
    let passes = || {
        assert_eq!(s.export(CHECKPOINT).unwrap().blockers, [""; 0]);
        fs::remove_file(s.r.path(CHECKPOINT)).unwrap();
    };
    for interval in [false, true] {
        if interval {
            s.interval();
        }
        set(&s.r.path(CYCLE), &cycle("2026-01-10T11:45:01+09:00"));
        heartbeat(json!("2026-01-10T11:50:01+09:00"));
        s.blocked(&["cycle_stale"]);
        // A retry started and cleared the end of the one before it.
        status(json!("2026-01-10T11:51:01+09:00"), Value::Null);
        s.blocked(&["cycle_stale"]);
        // Nothing ran since the old relay was started again.
        status(Value::Null, Value::Null);
        passes();
        // The next cycle completed and its record was saved. The heartbeat
        // is up to a minute behind.
        set(&s.r.path(CYCLE), &cycle("2026-01-10T11:55:01+09:00"));
        passes();
        for finished in [json!("2026-01-10T11:55:01+09:00"), Value::Null] {
            heartbeat(finished);
            passes();
        }
        for finished in [json!("yesterday!"), json!(1)] {
            heartbeat(finished.clone());
            s.blocked(&["cycle_unreadable"]);
            status(finished, Value::Null);
            s.blocked(&["cycle_unreadable"]);
        }
        for damaged in [
            json!({}),
            json!([]),
            json!({"last_cycle_started":null}),
            json!({"last_cycle_finished":null}),
        ] {
            set(&s.r.path(HEARTBEAT), &damaged);
            s.blocked(&["cycle_unreadable"]);
        }
        fs::remove_file(s.r.path(HEARTBEAT)).unwrap();
        passes();
    }
}

/// A file that cannot be read is a blocker like the others. It does not hide
/// them, and it is not an error of the command.
#[test]
fn export_names_a_file_without_the_right_to_read_it() {
    let s = Source::new();
    let mut record = cycle("2026-01-10T11:45:01+09:00");
    record["last_ended"]["outcome"] = json!("blocked");
    set(&s.r.path(CYCLE), &record);
    set(&s.r.path(NIGHTS), &json!([]));
    set(
        &s.r.path(HEARTBEAT),
        &json!({"last_cycle_started":null,"last_cycle_finished":null}),
    );
    fs::remove_file(s.r.path(CHECKPOINT)).unwrap();
    fs::write(s.r.path(CLAIM), "2026-01-10\n").unwrap();
    for (file, reason) in [
        (NIGHTS, "cycle_unreadable"),
        (HEARTBEAT, "cycle_unreadable"),
        (ROOMS, "rooms_unreadable"),
        (HISTORY_FILE, "history_unreadable"),
        (SENT, "request_unreadable"),
        (CONFIG, "settings_unreadable"),
        (CLAIM, "claim_unreadable"),
        ("copy/state/daily-claimed-2026-01-10", "claim_unreadable"),
    ] {
        let path = s.r.path(file);
        let bytes = fs::read(&path).unwrap();
        let refused = || {
            let found = s.export("blocked.json").unwrap();
            assert!(found.blockers.contains(&"cycle_blocked"), "{file}");
            assert!(found.blockers.contains(&reason), "{file}: {found:?}");
            assert!(!found.written && !s.r.path("blocked.json").exists());
        };
        let mode = |bits| fs::set_permissions(&path, fs::Permissions::from_mode(bits)).unwrap();
        mode(0o000);
        // The superuser can read it.
        if fs::read(&path).is_err() {
            refused();
        }
        mode(0o600);
        // Over the size limit.
        let long = fs::OpenOptions::new().write(true).open(&path).unwrap();
        long.set_len((8 << 20) + 1).unwrap();
        refused();
        fs::write(&path, bytes).unwrap();
        s.blocked(&["cycle_blocked"]);
    }
}

/// A part that the export does not use is checked too. Damage there says that
/// the rest may be damaged as well.
#[test]
fn export_refuses_a_file_that_is_damaged_anywhere() {
    let s = Source::new();
    fs::remove_file(s.r.path(CHECKPOINT)).unwrap();
    set(
        &s.r.path(HEARTBEAT),
        &json!({"last_cycle_started":null,"last_cycle_finished":null}),
    );
    set(&s.r.path(FAILING), &json!({"rooms":{}}));
    for (file, reason) in [
        (CYCLE, "cycle_unreadable"),
        (HEARTBEAT, "cycle_unreadable"),
        (ROOMS, "rooms_unreadable"),
        (HISTORY_FILE, "history_unreadable"),
        (FAILING, "failures_unreadable"),
        (SENT, "request_unreadable"),
        (CONFIG, "settings_unreadable"),
    ] {
        let path = s.r.path(file);
        let whole = fs::read(&path).unwrap();
        // One more field that nobody asks for.
        let with = |extra: &[u8]| {
            let bytes = if file == CONFIG {
                [&whole, &b"ignored: "[..], extra, b"\n"].concat()
            } else {
                assert_eq!(whole[0], b'{');
                [b"{\"ignored\":", extra, b",", &whole[1..]].concat()
            };
            fs::write(&path, bytes).unwrap();
        };
        with("[0,-1,2.5,1e30,18446744073709551615,null,true,{\"a\":\"가\",\"b\":{}}]".as_bytes());
        let found = s.export(CHECKPOINT).unwrap();
        assert_eq!(found.blockers, [""; 0], "{file}");
        fs::remove_file(s.r.path(CHECKPOINT)).unwrap();
        for damaged in [
            &b"\"\xea\xb0\""[..],
            b"{\"\xff\":1}",
            b"[\"\\ud800\"]",
            b"[{\"a\":1,\"a\":1}]",
        ] {
            with(damaged);
            let found = s.export("blocked.json").unwrap();
            assert!(found.blockers.contains(&reason), "{file}: {found:?}");
            assert!(!found.written);
        }
        fs::write(&path, whole).unwrap();
    }
}

/// Of two values with one key, neither is taken.
#[test]
fn export_refuses_a_room_whose_history_is_there_twice() {
    let s = Source::new();
    let text = fs::read_to_string(s.r.path(HISTORY_FILE)).unwrap();
    let twice = text.replacen("\"rings\":{", "\"rings\":{\"Fixture A\":[],", 1);
    assert_ne!(twice, text);
    fs::write(s.r.path(HISTORY_FILE), twice).unwrap();
    s.blocked(&["history_unreadable"]);
}

/// Keys of the settings are the same when YAML reads the same value from them.
#[test]
fn export_compares_the_keys_of_the_settings_as_yaml() {
    let s = Source::new();
    fs::remove_file(s.r.path(CHECKPOINT)).unwrap();
    let with = |extra: &str| {
        let text = format!("{SETTINGS_YAML}\nignored: {extra}\n");
        fs::write(s.r.path(CONFIG), text).unwrap();
    };
    for twice in [
        "{null: true, ~: false}",
        "{1: a, 0x1: b}",
        "{a: 1, \"a\": 2}",
    ] {
        with(twice);
        s.blocked(&["settings_unreadable"]);
    }
    with("{null: true, \"null\": false, 1: a, \"1\": b}");
    assert_eq!(s.export(CHECKPOINT).unwrap().blockers, [""; 0]);
}

#[test]
fn export_bounds_expanded_yaml_before_building_the_settings_tree() {
    let s = Source::new();
    let with = |value: &str| {
        fs::write(
            s.r.path(CONFIG),
            format!("{SETTINGS_YAML}ignored: {value}\n"),
        )
        .unwrap();
    };
    with(
        "[&body sample, *body, '* &', !note sample, !list [1, 2], !map {a: *body}, null, true, 5, -1, 0.5]",
    );
    assert!(s.export("small.json").unwrap().written);
    // The input is under 70 KiB, but its references expand past 8 MiB.
    with(&format!(
        "[&body {}{}]",
        "x".repeat(65536),
        ", *body".repeat(128)
    ));
    s.blocked(&["settings_unreadable"]);
}

#[test]
fn export_needs_an_exact_copy_of_the_last_cycle_when_it_had_news() {
    let s = Source::new();
    for field in ["new_messages", "files_captured"] {
        let mut record = cycle("2026-01-10T11:45:01+09:00");
        record["last_ended"][field] = json!(1);
        set(&s.r.path(CYCLE), &record);
        s.blocked(&["cycle_unreadable"]);

        record["last_with_news"] = record["last_ended"].clone();
        set(&s.r.path(CYCLE), &record);
        assert!(s.export(field).unwrap().written);
        for (key, different) in [("cycle_id", json!("other")), ("outcome", json!("blocked"))] {
            let mut mismatch = record.clone();
            mismatch["last_with_news"][key] = different;
            set(&s.r.path(CYCLE), &mismatch);
            s.blocked(&["cycle_unreadable"]);
        }
    }
}

/// The record names the last cycle with news beside the last one.
#[test]
fn export_checks_the_last_cycle_with_news() {
    let s = Source::new();
    fs::remove_file(s.r.path(CHECKPOINT)).unwrap();
    let whole = cycle("2026-01-10T11:45:01+09:00");
    let news = |entry: Value| {
        let mut record = whole.clone();
        record["last_with_news"] = entry;
        set(&s.r.path(CYCLE), &record);
    };
    let mut later = cycle("2026-01-10T11:45:02+09:00")["last_ended"].clone();
    later["cycle_id"] = json!("later");
    later["new_messages"] = json!(1);
    news(later);
    s.blocked(&["cycle_stale"]);
    // Two entries of one cycle say the same. An older cycle may differ.
    let mut other = whole["last_ended"].clone();
    other["new_messages"] = json!(1);
    news(other);
    s.blocked(&["cycle_unreadable"]);

    let mut older = cycle("2026-01-09T11:45:01+09:00")["last_ended"].clone();
    older["cycle_id"] = json!("older");
    older["outcome"] = json!("blocked");
    news(older.clone());
    s.blocked(&["cycle_unreadable"]);
    older["files_captured"] = json!(1);
    news(older);
    assert_eq!(s.export(CHECKPOINT).unwrap().blockers, [""; 0]);
    fs::remove_file(s.r.path(CHECKPOINT)).unwrap();
    for field in whole["last_ended"].as_object().unwrap().keys() {
        let mut entry = whole["last_ended"].clone();
        entry[field] = json!(-1.5);
        news(entry.clone());
        s.blocked(&["cycle_missing", "cycle_unreadable"]);
        entry.as_object_mut().unwrap().remove(field);
        news(entry);
        s.blocked(&["cycle_missing", "cycle_unreadable"]);
    }
    let mut late = whole["last_ended"].clone();
    late["started_at"] = json!("yesterday");
    for damaged in [json!([]), json!("c"), late] {
        news(damaged);
        s.blocked(&["cycle_missing", "cycle_unreadable"]);
    }
    let mut record = whole.clone();
    record.as_object_mut().unwrap().remove("last_with_news");
    set(&s.r.path(CYCLE), &record);
    s.blocked(&["cycle_missing", "cycle_unreadable"]);
}

/// A record without its last ended cycle is damaged, not absent.
#[test]
fn export_refuses_a_record_without_its_last_cycle() {
    let s = Source::new();
    let mut record = cycle("2026-01-10T11:45:01+09:00");
    record["last_ended"] = Value::Null;
    set(&s.r.path(CYCLE), &record);
    s.blocked(&["cycle_missing", "cycle_unreadable"]);
    record.as_object_mut().unwrap().remove("last_ended");
    set(&s.r.path(CYCLE), &record);
    s.blocked(&["cycle_missing", "cycle_unreadable"]);
}

/// A dated claim may be empty. Damaged text in it is not passed over.
#[test]
fn export_refuses_a_damaged_daily_claim() {
    let s = Source::new();
    fs::remove_file(s.r.path(CHECKPOINT)).unwrap();
    let day = s.r.path("copy/state/daily-claimed-2026-01-10");
    fs::write(&day, b"\xea\xb0").unwrap();
    s.blocked(&["claim_unreadable"]);
    fs::write(&day, "2026-01-10\n").unwrap();
    assert_eq!(s.export(CHECKPOINT).unwrap().blockers, [""; 0]);
}

/// The replacement's history counts clipped rooms. The old relay's does not.
#[test]
fn export_takes_the_history_of_both_relays() {
    let s = Source::new();
    fs::remove_file(s.r.path(CHECKPOINT)).unwrap();
    let night = |extra: Option<Value>| {
        let mut night = json!({"date":"2026-01-10","outcome":"completed",
            "finished_at":"2026-01-10T11:45:01+09:00","duration_seconds":1,"rooms_read":1,
            "rooms_failed":0,"new_messages":1,"files_captured":0});
        if let Some(extra) = extra {
            night["peak_rooms_truncated"] = extra;
        }
        night
    };
    for extra in [None, Some(json!(0)), Some(json!(3))] {
        set(&s.r.path(NIGHTS), &json!([night(extra)]));
        assert_eq!(s.export(CHECKPOINT).unwrap().blockers, [""; 0]);
        fs::remove_file(s.r.path(CHECKPOINT)).unwrap();
    }
    for extra in [Value::Null, json!(-1), json!("3")] {
        set(&s.r.path(NIGHTS), &json!([night(Some(extra))]));
        s.blocked(&["cycle_unreadable"]);
    }
    for duration in [0, i64::MAX] {
        let mut night = night(None);
        night["duration_seconds"] = json!(duration);
        set(&s.r.path(NIGHTS), &json!([night]));
        assert!(s.export(CHECKPOINT).unwrap().written);
        fs::remove_file(s.r.path(CHECKPOINT)).unwrap();
    }
    for (field, damaged) in [
        ("date", json!("yesterday")),
        ("duration_seconds", json!(-1)),
        ("duration_seconds", json!(i64::MAX as u64 + 1)),
    ] {
        let mut night = night(None);
        night[field] = damaged;
        set(&s.r.path(NIGHTS), &json!([night]));
        s.blocked(&["cycle_unreadable"]);
    }
}

/// The record of the last cycle has every field too.
#[test]
fn export_needs_a_whole_cycle_record() {
    let s = Source::new();
    let whole = cycle("2026-01-10T11:45:01+09:00");
    for field in whole["last_ended"].as_object().unwrap().keys() {
        let mut record = whole.clone();
        record["last_ended"][field] = json!(-1.5);
        set(&s.r.path(CYCLE), &record);
        let found = s.export("blocked.json").unwrap();
        assert!(found.blockers.contains(&"cycle_unreadable"), "{field}");
        let ended = record["last_ended"].as_object_mut().unwrap();
        ended.remove(field);
        set(&s.r.path(CYCLE), &record);
        let found = s.export("blocked.json").unwrap();
        assert!(found.blockers.contains(&"cycle_unreadable"), "{field}");
    }
}

#[test]
fn export_is_repeatable_and_a_later_one_is_newer() {
    let s = Source::new();
    s.export("a.json").unwrap();
    s.export("b.json").unwrap();
    let bytes = |name: &str| fs::read(s.r.path(name)).unwrap();
    assert_eq!(bytes("a.json"), bytes("b.json"));
    // An existing file stays, whatever it holds.
    assert_eq!(s.export("a.json").err(), Some(Error::Conflict));

    let config = Runtime::parse(Some(bytes(SETTINGS))).unwrap();
    let read = |name: &str| {
        let saved: Checkpoint = serde_json::from_slice(&bytes(name)).unwrap();
        Evidence::of(&saved, &config).unwrap()
    };
    // A manual cycle takes no new daily claim. A scheduled one does.
    for (name, finished, day) in [
        ("manual.json", "2026-01-10T15:00:00+09:00", None),
        (
            "daily.json",
            "2026-01-11T11:45:09+09:00",
            Some("2026-01-11"),
        ),
    ] {
        s.r.edit(CYCLE, "/last_ended/finished_at", json!(finished));
        let mut history = get(&s.r.path(HISTORY_FILE));
        let ring = history["rings"]["Fixture A"].as_array_mut().unwrap();
        ring.insert(0, json!(id("12:00", name)));
        ring.insert(0, json!(id("2026-01-10T12:00", name)));
        set(&s.r.path(HISTORY_FILE), &history);
        if let Some(day) = day {
            fs::write(s.r.path(&format!("copy/state/daily-claimed-{day}")), "").unwrap();
        }
        s.export(name).unwrap();
        let (old, new) = (read("a.json"), read(name));
        assert!(old.reached(&new) && !new.reached(&old), "{name}");
    }
    assert!(read("manual.json").reached(&read("daily.json")));
}

#[test]
fn export_keeps_the_newest_messages_and_only_open_failures() {
    let s = Source::new();
    let ring: Vec<_> = (0..400).map(|n| id("11:40", &n.to_string())).collect();
    s.r.edit(HISTORY_FILE, "/rings/Fixture A", json!(ring));
    set(
        &s.r.path(FAILING),
        &json!({"rooms":{"alpha":{"count":2,"cycle":"2026-01-10","nights":1,"night":""},
            "gone":{"count":3}}}),
    );
    // Copies beside the real markers claim nothing.
    for name in [
        "daily-claimed-2026-01-12.recovery-backup",
        "daily-claimed-2026-1-12",
    ] {
        fs::write(s.r.path(&format!("copy/state/{name}")), "").unwrap();
    }
    fs::write(
        s.r.path("copy/state/daily-claimed-kst-date"),
        "2026-01-09\n",
    )
    .unwrap();
    fs::write(s.r.path("copy/state/paused"), "").unwrap();
    let found = s.export("out.json").unwrap();
    assert_eq!(
        (found.remembered_messages, found.messages_left_out),
        (200, 200)
    );
    let saved = get(&s.r.path("out.json"));
    assert_eq!(saved["dedupe"]["rings"]["Fixture A"], json!(ring[..200]));
    assert_eq!(saved["failures"], json!({"alpha":2}));
    assert_eq!(saved["failure_cycles"], json!({"alpha":"2026-01-10"}));
    assert_eq!(saved["claims"]["daily_ms"], SLOT);
    assert_eq!(saved["claims"]["paused"], true);
}

#[test]
fn export_refuses_unfinished_work_and_every_difference() {
    let edits: [(&str, &str, Value, &str); 18] = [
        (
            HISTORY_FILE,
            "/resume",
            json!({"Fixture A":{}}),
            "resume_pending",
        ),
        (
            HISTORY_FILE,
            "/origins/Fixture A",
            json!("Old"),
            "room_renamed",
        ),
        (
            HISTORY_FILE,
            "/rings/Fixture A",
            json!(["ABC"]),
            "history_unreadable",
        ),
        (
            HISTORY_FILE,
            "/rings/Fixture A",
            json!([id("11:40", "a"), id("11:40", "a")]),
            "history_unreadable",
        ),
        (HISTORY_FILE, "/rings", json!(7), "history_unreadable"),
        (
            HISTORY_FILE,
            "/high_water/Fixture A",
            json!("today"),
            "history_unreadable",
        ),
        (
            HISTORY_FILE,
            "/high_water/Fixture A",
            json!("2026-01-10T11:46:00+09:00"),
            "cycle_unfinished",
        ),
        (
            CYCLE,
            "/last_ended/finished_at",
            json!("yesterday"),
            "cycle_unreadable",
        ),
        (
            CYCLE,
            "/last_ended/finished_at",
            json!("2026-01-10T11:44:59+09:00"),
            "cycle_unfinished",
        ),
        (CYCLE, "/last_ended/surprise", json!(1), "cycle_unreadable"),
        // The right values in the right order, but in no object.
        (
            CYCLE,
            "/last_ended",
            json!([
                "2026-01-10T11:46:00+09:00",
                "c",
                "scheduled",
                "completed",
                "2026-01-10T11:45:00+09:00",
                1,
                0,
                0,
                0
            ]),
            "cycle_unreadable",
        ),
        (
            CYCLE,
            "/schema",
            json!("kakao-cycle/v2"),
            "cycle_unreadable",
        ),
        (ROOMS, "/rooms/0/slug", json!("beta"), "room_difference"),
        (ROOMS, "/rooms/0/chat_id", json!("other"), "room_difference"),
        (
            ROOMS,
            "/rooms/0/read_allowed",
            json!(true),
            "room_difference",
        ),
        (ROOMS, "/rooms/0/ambiguous", json!(true), "room_ambiguous"),
        (ROOMS, "/rooms/0/name", json!("Fixture a"), "room_missing"),
        (
            SETTINGS,
            "/schedule",
            json!({"mode":"daily","at":"11:46"}),
            "schedule_difference",
        ),
    ];
    for (file, pointer, value, expected) in edits {
        let s = Source::new();
        s.r.edit(file, pointer, value);
        let before = tree(&s.r.root);
        let found = s.export("out.json").unwrap();
        assert!(found.blockers.contains(&expected), "{pointer}: {found:?}");
        assert!(!found.written, "{pointer}");
        assert_eq!(tree(&s.r.root), before, "{pointer}");
    }

    let texts = [
        (
            "copy/state/files.json",
            r#"{"pending":{"PRIVATE":[{}]}}"#,
            "file_pending",
        ),
        (
            "copy/state/files.json",
            r#"{"dropped":["PRIVATE"]}"#,
            "file_pending",
        ),
        ("copy/state/files.json", "{", "files_unreadable"),
        (
            "copy/state/send-inflight/x.json",
            "PRIVATE",
            "send_in_flight",
        ),
        (
            FAILING,
            r#"{"rooms":{"alpha":{"count":1,"surprise":1}}}"#,
            "failures_unreadable",
        ),
        (
            FAILING,
            r#"{"rooms":{"alpha":[1,"",0,"","",""]}}"#,
            "failures_unreadable",
        ),
        (
            FAILING,
            r#"{"rooms":{"alpha":{"count":1,"cycle":"x"}}}"#,
            "failures_unreadable",
        ),
        (
            FAILING,
            r#"{"rooms":{"alpha":{"count":1,"cycle":"1768013100000000000"}}}"#,
            "failures_unreadable",
        ),
        (
            FAILING,
            r#"{"rooms":{"alpha":{"count":1,"cycle":"2026-01-11"}}}"#,
            "cycle_unfinished",
        ),
        (
            "copy/state/daily-claimed-2026-01-11",
            "",
            "cycle_unfinished",
        ),
        (
            "copy/state/daily-claimed-kst-date",
            "soon",
            "claim_unreadable",
        ),
        ("copy/bus/outbox/done/x.json", "{", "request_unreadable"),
        // The incumbent archives a request that it cannot read like this.
        (
            "copy/bus/outbox/done/x.json",
            r#"{"id":"x","result":{"ok":false}}"#,
            "request_unreadable",
        ),
        (
            "copy/bus/outbox/done/x.json",
            r#"{"schema":"kakao-send/v2","id":"x","result":{"ok":false}}"#,
            "request_unreadable",
        ),
        (
            "copy/bus/outbox/done/x.json",
            r#"{"schema":"kakao-send/v1","id":"y","result":{"ok":true}}"#,
            "request_unreadable",
        ),
        (
            "copy/bus/outbox/done/x.json",
            r#"{"schema":"kakao-send/v1","id":"x","result":{"ok":true,"other":1}}"#,
            "request_unreadable",
        ),
        // A list is not a record, and a value of another type is no evidence.
        (
            "copy/bus/outbox/done/x.json",
            r#"{"schema":"kakao-send/v1","id":"x","result":[true,null,null]}"#,
            "request_unreadable",
        ),
        (
            "copy/bus/outbox/done/x.json",
            r#"["kakao-send/v1","x",{"ok":true}]"#,
            "request_unreadable",
        ),
        (
            "copy/bus/outbox/done/x.json",
            r#"{"schema":"kakao-send/v1","id":"x","result":{"ok":true,"error":[]}}"#,
            "request_unreadable",
        ),
        (
            "copy/bus/outbox/done/x.json",
            r#"{"schema":"kakao-send/v1","id":"x","result":{"ok":true,"sent_at":"soon"}}"#,
            "request_unreadable",
        ),
        (
            "copy/bus/outbox/done/x.json",
            r#"{"schema":"kakao-send/v1","id":"x","result":{"ok":true,"sent_at":1}}"#,
            "request_unreadable",
        ),
    ];
    for (file, text, expected) in texts {
        let s = Source::new();
        let path = s.r.path(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        s.blocked(&[expected]);
    }

    let settings = [
        ("enabled: true", "enabled: false", "room_difference"),
        ("high", "low", "room_difference"),
        ("note: kept", "send_allowed: true", "room_difference"),
        ("note: kept", "read_allowed: true", "room_difference"),
        ("ui:", "files:\n  enabled: true\nui:", "file_saving_on"),
        ("11:45", "11:44", "schedule_difference"),
        ("schedule:\n  time: \"11:45\"\n", "", "schedule_difference"),
        ("  time: \"11:45\"\n", "", "settings_unreadable"),
        (
            "chats:",
            "chats:\n  - name: New\n    enabled: true",
            "room_unlisted",
        ),
        ("chats:", "chats: {", "settings_unreadable"),
    ];
    for (from, to, expected) in settings {
        let s = Source::new();
        let text = SETTINGS_YAML.replace(from, to);
        assert_ne!(text, SETTINGS_YAML);
        fs::write(s.r.path("copy/config.yaml"), text).unwrap();
        s.blocked(&[expected]);
    }

    let missing = [
        (HISTORY_FILE, "history_unreadable"),
        (CYCLE, "cycle_missing"),
        (ROOMS, "rooms_unreadable"),
        ("copy/config.yaml", "settings_unreadable"),
    ];
    for (file, expected) in missing {
        let s = Source::new();
        fs::remove_file(s.r.path(file)).unwrap();
        s.blocked(&[expected]);
    }
}

#[test]
fn export_refuses_an_open_linked_or_reused_place() {
    let s = Source::new();
    let r = &s.r;
    for (out, error) in [
        ("copy/out.json", Error::Isolation),
        ("copy/state/out.json", Error::Isolation),
        ("missing/out.json", Error::MissingDirectory),
    ] {
        assert_eq!(s.export(out).err(), Some(error), "{out}");
    }
    symlink(r.path("nowhere"), r.path("dangling")).unwrap();
    assert_eq!(s.export("dangling").err(), Some(Error::Conflict));
    symlink(r.path("copy"), r.path("link")).unwrap();
    let linked = export(&r.path("link"), &r.path(SETTINGS), &r.path("out.json"));
    assert_eq!(linked.err(), Some(Error::NonCanonical));

    let mode = |bits| fs::set_permissions(r.path("copy"), fs::Permissions::from_mode(bits));
    mode(0o750).unwrap();
    assert_eq!(s.export("out.json").err(), Some(Error::Isolation));
    mode(0o700).unwrap();

    let marker = r.path("copy/state/paused");
    for target in ["nowhere", HISTORY_FILE] {
        symlink(r.path(target), &marker).unwrap();
        assert_eq!(s.export("out.json").err(), Some(Error::Isolation));
        assert!(!r.path("out.json").exists());
        fs::remove_file(&marker).unwrap();
    }

    // The real file may be anywhere. A copy never points out of itself.
    fs::rename(r.path(HISTORY_FILE), r.path("real.json")).unwrap();
    symlink(r.path("real.json"), r.path(HISTORY_FILE)).unwrap();
    assert_eq!(s.export("out.json").err(), Some(Error::Isolation));
    fs::remove_file(r.path(HISTORY_FILE)).unwrap();
    fs::hard_link(r.path("real.json"), r.path(HISTORY_FILE)).unwrap();
    assert_eq!(s.export("out.json").err(), Some(Error::Isolation));
    assert!(!r.path("out.json").exists());
}
