//! Synthetic AX inputs. The comparison message and v1 selection are pre-existing
//! replay fixtures, independent of this converter.
use super::*;
use crate::{Driver, FakeDriver};
use serde_json::{Value, json};

const ROOM: &str = "Fixture A";

fn sample() -> Value {
    let frame = json!({"x":0,"y":0,"w":400,"h":640});
    json!({
        "chat": ROOM, "window_id":7, "scan_id":1, "ready":true,
        "first_minute_complete":true,
        "fetched_at":"2026-01-10T02:45:01.000Z", "transcript":frame,
        "rows":[
            {"index":10,"frame":{"x":0,"y":0,"w":400,"h":60},"items":[
                {"role":"AXStaticText","value":"fixture-source"},
                {"role":"AXTextArea","value":"SYNTHETIC_BODY","frame":{"x":5,"y":15,"w":170,"h":30}},
                {"role":"AXStaticText","value":"2\n오전 11:40","help":"2026. 1. 10."}
            ]},
            {"index":11,"frame":frame,"items":[]}
        ]
    })
}

fn read(input: &Value, state: &mut RelayState, matches: usize) -> Result<Scan> {
    read_dated(input, state, matches, None)
}

fn read_dated(
    input: &Value,
    state: &mut RelayState,
    matches: usize,
    dates: Option<&BTreeMap<String, String>>,
) -> Result<Scan> {
    let filed_days = dates
        .map(|days| BTreeMap::from([(ROOM.to_owned(), days.clone())]))
        .unwrap_or_default();
    read_at(input, state, matches, &filed_days, 1_768_013_101_000)
}

fn read_at(
    input: &Value,
    state: &mut RelayState,
    matches: usize,
    filed_days: &BTreeMap<String, BTreeMap<String, String>>,
    now_ms: u64,
) -> Result<Scan> {
    let (target, obs) = observation(matches, now_ms)?;
    scan(
        &target,
        &obs,
        "alpha",
        &serde_json::to_vec(input).unwrap(),
        state,
        filed_days,
        &|_| Ok(Vec::new()),
    )
}

fn observation(matches: usize, now_ms: u64) -> Result<(Target, Observation)> {
    let runtime: Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/relay/runtime.json")).unwrap();
    let mut frame = runtime["ticks"][0]["scans"][0]["observation"].clone();
    frame["matches"] = json!(matches);
    frame["observed_ms"] = json!(now_ms - 100);
    let target = Target {
        title: ROOM.into(),
        id: "fixture-alpha".into(),
        window_id: 7,
        scan_id: 1,
        now_ms,
    };
    let mut driver = FakeDriver::from_json(&serde_json::to_vec(&frame).unwrap())?;
    let obs = driver.observe(&target)?;
    Ok((target, obs))
}

fn first(input: &Value) -> Value {
    let result = read(input, &mut RelayState::default(), 1).unwrap();
    assert!(!result.gap);
    result.events[0].envelope["message"].clone()
}

#[test]
fn dump_preserves_the_replay_message_and_never_captures_a_file() {
    let mut expected: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/io/kakao/bus/messages/alpha/2026-01-10/114000-2a53a97b.json"
    ))
    .unwrap();
    expected["message"]["attachments"] = json!([]);
    assert_eq!(first(&sample()), expected["message"]);

    let mut input = sample();
    input["rows"][0]["items"] = json!([
        {"role":"AXStaticText","file_field":"sender","value":"fixture-source"},
        {"role":"AXStaticText","file_field":"filename","value":"sample.txt"},
        {"role":"AXStaticText","file_field":"metadata","value":"Size: 12 KB"},
        {"role":"AXButton","title":"저장"},
        {"role":"AXStaticText","value":"11:40 AM"}
    ]);
    let message = first(&input);
    assert_eq!(
        message["attachments"],
        json!([{"type":"file","name":"sample.txt","path":null}])
    );
    assert_eq!(message["text"], "sample.txt");
    assert_eq!(message["sender"], "fixture-source");
    assert_eq!(message["sent_at_estimated"], true);
    let mut partial = input.clone();
    partial["rows"][0]["items"]
        .as_array_mut()
        .unwrap()
        .remove(1);
    assert_eq!(
        read(&partial, &mut RelayState::default(), 1).err(),
        Some(Error::StaleDump)
    );
    input["rows"][0]["items"][1]["value"] = json!("../sample.txt");
    assert_eq!(
        read(&input, &mut RelayState::default(), 1).err(),
        Some(Error::Invalid)
    );
}

#[test]
fn dump_marks_only_a_preview_with_its_button_and_keeps_the_visible_text() {
    let mut input = sample();
    input["rows"][0]["items"][1]["value"] = json!("visible…");
    assert!(first(&input).get("text_truncated").is_none());
    input["rows"][0]["items"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"AXButton","frame":{"x":5,"y":45,"w":170,"h":36}}));
    let message = first(&input);
    assert_eq!(message["text_truncated"], true);
    assert_eq!(message["expanded"], false);
    assert_eq!(message["text"], "visible…");
    for field in ["title", "description"] {
        let mut labeled = input.clone();
        labeled["rows"][0]["items"][3][field] = json!("View all");
        assert_eq!(
            read(&labeled, &mut RelayState::default(), 1).err(),
            Some(Error::StaleDump)
        );
    }
    for text in ["visible… ", "visible…\n"] {
        let mut with_space = input.clone();
        with_space["rows"][0]["items"][1]["value"] = json!(text);
        with_space["rows"][0]["items"][3]["value"] = json!("0");
        let message = first(&with_space);
        assert_eq!(message["text_truncated"], true);
        assert_eq!(message["expanded"], false);
        assert_eq!(message["text"], text);
    }
    for i in [1, 3] {
        let mut partial = input.clone();
        partial["rows"][0]["items"][i]["frame"] = Value::Null;
        assert_eq!(
            read(&partial, &mut RelayState::default(), 1).err(),
            Some(Error::StaleDump)
        );
    }
    let duplicate = input["rows"][0]["items"][3].clone();
    input["rows"][0]["items"]
        .as_array_mut()
        .unwrap()
        .push(duplicate);
    assert_eq!(
        read(&input, &mut RelayState::default(), 1).err(),
        Some(Error::StaleDump)
    );
}

#[test]
fn dump_rejects_an_expansion_control_without_a_preview() {
    let mut input = sample();
    input["rows"][0]["items"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"AXButton","frame":{"x":5,"y":45,"w":170,"h":36}}));
    assert_eq!(
        read(&input, &mut RelayState::default(), 1).err(),
        Some(Error::StaleDump)
    );
}

#[test]
fn dump_rechecks_the_observation_even_when_the_dump_matches_the_target() {
    let (mut target, obs) = observation(1, 1_768_013_101_000).unwrap();
    let check = |target: &Target| {
        let mut data = sample();
        data["window_id"] = json!(target.window_id);
        data["scan_id"] = json!(target.scan_id);
        scan(
            target,
            &obs,
            "alpha",
            &serde_json::to_vec(&data).unwrap(),
            &mut RelayState::default(),
            &BTreeMap::new(),
            &|_| Ok(Vec::new()),
        )
        .err()
    };
    assert_eq!(check(&target), None);
    target.window_id += 1;
    assert_eq!(check(&target), Some(Error::Selection));
    target.window_id -= 1;
    target.scan_id += 1;
    assert_eq!(check(&target), Some(Error::Selection));
    target.scan_id -= 1;
    // The observation predates the dump by 100 ms. Only it has expired.
    target.now_ms += MAX_AGE_MS;
    assert_eq!(check(&target), Some(Error::Expired));
}

#[test]
fn dump_keeps_a_shared_clock_with_its_sender_and_resets_on_an_own_row() {
    let mut input = sample();
    let items = input["rows"][0]["items"].as_array_mut().unwrap();
    let clock = items.pop().unwrap();
    let area = items[1].clone();
    let next =
        |i, items: Value| json!({"index":i,"frame":{"x":0,"y":60,"w":400,"h":60},"items":items});
    let lines = input["rows"].as_array_mut().unwrap();
    lines.pop();
    lines.push(next(11, json!([area, clock])));
    lines.push(next(
        12,
        json!([{"role":"AXTextArea","value":"right",
        "frame":{"x":300,"y":0,"w":70,"h":30}},{"role":"AXStaticText","value":"11:41"}]),
    ));
    lines.push(next(
        13,
        json!([area, {"role":"AXStaticText","value":"11:42"}]),
    ));
    let scan = read(&input, &mut RelayState::default(), 1).unwrap();
    let messages: Vec<_> = scan.events.iter().map(|e| &e.envelope["message"]).collect();
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[0]["sent_at"], messages[1]["sent_at"]);
    assert_eq!(messages[1]["sender"], "fixture-source");
    assert_ne!(messages[0]["id"], messages[1]["id"]);
    assert_eq!(messages[2]["is_me"], true);
    assert_eq!(messages[3]["sender"], "(unknown)");
}

#[test]
fn dump_does_not_share_a_clock_across_a_side_or_sender_change() {
    for own in [true, false] {
        let mut data = sample();
        let mut next = data["rows"][0].clone();
        next["index"] = json!(11);
        if own {
            next["items"][1]["frame"]["x"] = json!(220);
            next["items"].as_array_mut().unwrap().remove(0);
        } else {
            next["items"][0]["value"] = json!("fixture-other");
        }
        data["rows"][0]["items"].as_array_mut().unwrap().pop();
        data["rows"][1] = next;
        assert_eq!(
            read(&data, &mut RelayState::default(), 1).err(),
            Some(Error::StaleDump)
        );
    }
}

#[test]
fn dump_never_converts_a_stale_or_wrong_read_into_an_empty_success() {
    let mut state = RelayState::default();
    assert_eq!(read(&sample(), &mut state, 2).err(), Some(Error::Driver));
    for (pointer, value, reason) in [
        ("/ready", json!(false), Error::StaleDump),
        ("/rows", json!([]), Error::StaleDump),
        ("/rows/0/items", json!([]), Error::StaleDump),
        ("/rows/0/items/0/role", json!(""), Error::StaleDump),
        ("/rows/0/items/1/value", json!(""), Error::StaleDump),
        ("/rows/1/frame", Value::Null, Error::StaleDump),
        ("/rows/1/index", json!(10), Error::StaleDump),
        (
            "/rows/1/items",
            json!([{"role":"AXImage"}]),
            Error::StaleDump,
        ),
        ("/chat", json!("Fixture B"), Error::Selection),
        ("/window_id", json!(8), Error::Selection),
        ("/scan_id", json!(2), Error::Selection),
        (
            "/fetched_at",
            json!("2026-01-10T11:44:55+09:00"),
            Error::Expired,
        ),
        (
            "/fetched_at",
            json!("2026-01-10T11:45:02+09:00"),
            Error::Clock,
        ),
    ] {
        let mut data = sample();
        *data.pointer_mut(pointer).unwrap() = value;
        assert_eq!(read(&data, &mut state, 1).err(), Some(reason), "{pointer}");
    }
    let mut data = sample();
    data["rows"].as_array_mut().unwrap().pop();
    assert_eq!(read(&data, &mut state, 1).err(), Some(Error::StaleDump));
    data["rows"][0]["frame"] = Value::Null;
    assert_eq!(read(&data, &mut state, 1).err(), Some(Error::StaleDump));
    data["send"] = json!(true);
    assert_eq!(read(&data, &mut state, 1).err(), Some(Error::Invalid));
    assert!(state.rings.is_empty() && state.high_water.is_empty());
}

#[test]
fn dump_never_drops_a_clock_shaped_sender_from_a_run() {
    let mut data = sample();
    let mut next = data["rows"][0].clone();
    next["index"] = json!(11);
    next["items"].as_array_mut().unwrap().remove(0);
    data["rows"][0]["items"].as_array_mut().unwrap().pop();
    data["rows"][0]["items"][0]["value"] = json!("10:10");
    data["rows"][1] = next;
    assert_eq!(
        read(&data, &mut RelayState::default(), 1).err(),
        Some(Error::StaleDump)
    );
}

#[test]
fn dump_limits_cover_bytes_slug_items_and_messages() {
    let (target, obs) = observation(1, 1_768_013_101_000).unwrap();
    let check = |slug: &str, bytes: &[u8]| {
        scan(
            &target,
            &obs,
            slug,
            bytes,
            &mut RelayState::default(),
            &BTreeMap::new(),
            &|_| Ok(Vec::new()),
        )
        .err()
    };
    let mut bytes = serde_json::to_vec(&sample()).unwrap();
    bytes.resize(1024 * 1024, b' ');
    assert_eq!(check("alpha", &bytes), None);
    assert_eq!(check("../alpha", &bytes), Some(Error::Registry));
    bytes.push(b' ');
    assert_eq!(check("alpha", &bytes), Some(Error::Invalid));

    let mut data = sample();
    let image = json!({"role":"AXImage"});
    data["rows"][0]["items"]
        .as_array_mut()
        .unwrap()
        .resize(64, image.clone());
    assert_eq!(first(&data)["text"], "SYNTHETIC_BODY");
    data["rows"][0]["items"].as_array_mut().unwrap().push(image);
    assert_eq!(
        read(&data, &mut RelayState::default(), 1).err(),
        Some(Error::StaleDump)
    );

    let mut data = sample();
    let mut row = data["rows"][0].clone();
    data["rows"] = Value::Array(
        (0..100)
            .map(|i| {
                row["index"] = json!(i);
                row.clone()
            })
            .collect(),
    );
    assert_eq!(
        read(&data, &mut RelayState::default(), 1)
            .unwrap()
            .events
            .len(),
        100
    );
    row["index"] = json!(100);
    data["rows"].as_array_mut().unwrap().push(row);
    assert_eq!(
        read(&data, &mut RelayState::default(), 1).err(),
        Some(Error::StaleDump)
    );
}

#[test]
fn dump_rejects_positional_rows_items_and_frames() {
    let frame = json!([0, 0, 400, 640]);
    let row = sample()["rows"][0].clone();
    for (pointer, replacement) in [
        ("/transcript", frame.clone()),
        ("/rows/1/frame", frame.clone()),
        ("/rows/0/items/1/frame", frame),
        ("/rows/0", json!([10, row["frame"], row["items"]])),
        (
            "/rows/0/items/0",
            json!([
                "AXStaticText",
                null,
                "fixture-source",
                null,
                null,
                null,
                null
            ]),
        ),
    ] {
        let mut data = sample();
        *data.pointer_mut(pointer).unwrap() = replacement;
        assert_eq!(
            read(&data, &mut RelayState::default(), 1).err(),
            Some(Error::Invalid),
            "{pointer}"
        );
    }
}

#[test]
fn dump_requires_real_overlap_even_inside_the_replay_window() {
    let mut state = RelayState::default();
    let initial = read(&sample(), &mut state, 1).unwrap();
    messages::record(&mut state, ROOM, &initial.events[0], true).unwrap();
    let mut input = sample();
    let mut lines = Vec::new();
    for n in 0..60 {
        let mut line = input["rows"][0].clone();
        line["index"] = json!(n);
        line["items"][1]["value"] = json!(format!("next-{n}"));
        lines.push(line);
    }
    input["rows"] = json!(lines);
    let next = read(&input, &mut state, 1).unwrap();
    assert!(next.gap);
    assert_eq!(next.events.len(), 60);
    input["rows"][0]["items"][1]["value"] = json!("SYNTHETIC_BODY");
    let id = initial.events[0].hash.clone();
    // The previous day can have the very same sender, body and minute.
    assert!(read(&input, &mut state, 1).unwrap().gap);
    let earlier = BTreeMap::from([(id.clone(), "2026-01-09".into())]);
    let different_day = read_dated(&input, &mut state, 1, Some(&earlier)).unwrap();
    assert!(different_day.gap);
    assert_eq!(different_day.events.len(), 60);
    let dates = BTreeMap::from([(id, "2026-01-10".into())]);
    let overlapping = read_dated(&input, &mut state, 1, Some(&dates)).unwrap();
    assert!(!overlapping.gap);
    assert_eq!(overlapping.events.len(), 59);
    input["rows"][0]["items"][2]["value"] = json!("11:38");
    let old = read(&input, &mut state, 1).unwrap();
    assert!(old.gap);
    assert_eq!(old.suppressed.len(), 1);
}

#[test]
fn dump_dates_a_run_backwards_across_midnight_without_changing_the_clock_label() {
    let mut input = sample();
    let mut second = input["rows"][0].clone();
    second["index"] = json!(11);
    second["items"][2] = json!({"role":"AXStaticText","value":"오전 12:01"});
    input["rows"][1] = second;
    input["rows"][0]["items"][2] = json!({"role":"AXStaticText","value":"11:58 PM"});
    let scan = read(&input, &mut RelayState::default(), 1).unwrap();
    assert_eq!(scan.events[0].sent_at, "2026-01-09T23:58:00+09:00");
    assert_eq!(scan.events[1].sent_at, "2026-01-10T00:01:00+09:00");
    assert!(
        scan.events
            .iter()
            .all(|e| e.envelope["message"]["sent_at_estimated"] == true)
    );
    input["rows"][0]["items"][2]["help"] = json!("2026-01-10");
    assert_eq!(
        read(&input, &mut RelayState::default(), 1).err(),
        Some(Error::StaleDump)
    );
}

#[test]
fn dump_selects_the_tooltip_format_before_comparing_to_the_watermark() {
    for tooltip in [
        "1/10/26",
        "01/10/26",
        "1/10/2026",
        "2026/1/10",
        "2026. 1. 10.",
        "2026-01-10",
    ] {
        let mut input = sample();
        input["rows"][0]["items"][2]["help"] = json!(tooltip);
        let mut state = RelayState::default();
        state
            .high_water
            .insert(ROOM.into(), "2026-01-10T11:39:00+09:00".into());
        let scan = read(&input, &mut state, 1).unwrap();
        assert!(scan.suppressed.is_empty(), "{tooltip}");
        assert_eq!(
            scan.events[0].sent_at, "2026-01-10T11:40:00+09:00",
            "{tooltip}"
        );
        assert_eq!(
            scan.events[0].envelope["message"]["sent_at_estimated"],
            false
        );
    }
    for bad in ["1-10-26", "1/10/6", "0001/10/26", "2026/02/29", "1/10/026"] {
        assert_eq!(date(bad), None, "{bad}");
    }
}

#[test]
fn dump_refuses_ambiguous_author_labels_before_chaining_a_sender() {
    for ambiguous in ["123", "Edited", "수정됨", "(me)", " (unknown) "] {
        let mut input = sample();
        let mut line = input["rows"][0].clone();
        line["index"] = json!(11);
        line["items"][0]["value"] = json!(ambiguous);
        input["rows"][1] = line;
        assert_eq!(
            read(&input, &mut RelayState::default(), 1).err(),
            Some(Error::StaleDump),
            "{ambiguous}"
        );
    }
}

#[test]
fn dump_rejects_a_hole_even_when_the_visible_rows_overlap() {
    let mut state = RelayState::default();
    let initial = read(&sample(), &mut state, 1).unwrap();
    messages::record(&mut state, ROOM, &initial.events[0], true).unwrap();
    let mut input = sample();
    input["rows"][1]["index"] = json!(12);
    assert_eq!(read(&input, &mut state, 1).err(), Some(Error::StaleDump));
}

#[test]
fn dump_does_not_move_a_new_minute_to_yesterday() {
    let mut state = RelayState::default();
    state
        .high_water
        .insert(ROOM.into(), "2026-01-10T11:45:00+09:00".into());
    let mut input = sample();
    input["rows"][0]["items"][2] = json!({"role":"AXStaticText","value":"11:46"});
    assert_eq!(read(&input, &mut state, 1).err(), Some(Error::StaleDump));
    assert!(state.rings.is_empty());
}

#[test]
fn dump_refuses_a_name_on_a_right_side_bubble() {
    let mut input = sample();
    input["rows"][0]["items"][1]["frame"]["x"] = json!(220);
    assert_eq!(
        read(&input, &mut RelayState::default(), 1).err(),
        Some(Error::StaleDump)
    );
}

#[test]
fn dump_only_ignores_a_viewport_aggregate_after_an_already_seen_message() {
    let mut data = sample();
    data["rows"][0]["items"][2]["help"] = Value::Null;
    let mut state = RelayState::default();
    let initial = read(&data, &mut state, 1).unwrap();
    messages::record(&mut state, ROOM, &initial.events[0], true).unwrap();
    let dates = BTreeMap::from([(initial.events[0].hash.clone(), "2026-01-10".to_owned())]);
    let repeated = read_dated(&data, &mut state, 1, Some(&dates)).unwrap();
    assert!(repeated.events.is_empty() && !repeated.gap);
    let before = json!(state);
    for frame in [
        json!({"x":0,"y":60,"w":400,"h":60}),
        json!({"x":0,"y":1,"w":400,"h":640}),
        Value::Null,
    ] {
        if frame.is_null() {
            data["rows"][0]["frame"] = Value::Null;
        }
        data["rows"][1]["frame"] = frame;
        assert_eq!(read(&data, &mut state, 1).err(), Some(Error::StaleDump));
        assert_eq!(json!(state), before);
    }
}

#[test]
fn dump_does_not_take_a_dotted_sender_for_a_missing_file() {
    let mut data = sample();
    data["rows"][0]["items"] = json!([
        {"role":"AXStaticText","file_field":"sender","value":"fixture.source"},
        {"role":"AXStaticText","file_field":"metadata","value":"Size: 12 KB"},
        {"role":"AXButton","title":"Save"},
        {"role":"AXStaticText","value":"11:40"}
    ]);
    assert_eq!(
        read(&data, &mut RelayState::default(), 1).err(),
        Some(Error::StaleDump)
    );
}

#[test]
fn dump_never_takes_file_metadata_for_an_undrawn_filename() {
    for text in [
        "1,024.5KB",
        "2026.8.26",
        "만료 2026.8.26",
        "sample.txt",
        "2.0MB",
        "4.2kb",
        "~2026.8.26",
        "만료 : ~2026.8.26",
        "Expiry: ~8/26/2026",
    ] {
        let mut data = sample();
        data["rows"][0]["items"] = json!([
            {"role":"AXStaticText","file_field":"sender","value":"fixture-source"},
            {"role":"AXStaticText","value":text},
            {"role":"AXButton","title":"저장"},
            {"role":"AXStaticText","value":"11:40"}
        ]);
        assert_eq!(
            read(&data, &mut RelayState::default(), 1).err(),
            Some(Error::StaleDump),
            "{text}"
        );
        data["rows"][0]["items"][1]["file_field"] = json!("metadata");
        assert_eq!(
            read(&data, &mut RelayState::default(), 1).err(),
            Some(Error::StaleDump)
        );
    }
}

#[test]
fn dump_keeps_a_filename_with_korean_or_bare_metadata() {
    for (size, expiry) in [("크기: 4 KB", "만료 : ~2026.8.26"), ("2.0MB", "~2026.8.26")] {
        let mut data = sample();
        data["rows"][0]["items"] = json!([
            {"role":"AXStaticText","file_field":"metadata","value":expiry},
            {"role":"AXStaticText","file_field":"filename","value":"sample.txt"},
            {"role":"AXStaticText","file_field":"sender","value":"fixture-source"},
            {"role":"AXStaticText","file_field":"metadata","value":size},
            {"role":"AXButton","title":"저장"},
            {"role":"AXStaticText","value":"11:40"}
        ]);
        let message = first(&data);
        assert_eq!(message["attachments"][0]["name"], "sample.txt");
        assert_eq!(message["sender"], "fixture-source");
    }
}

#[test]
fn dump_accepts_a_filename_without_a_sender_only_on_the_own_side() {
    let mut data = sample();
    data["rows"][0]["items"] = json!([
        {"role":"AXStaticText","file_field":"filename","value":"sample.txt","frame":{"x":310,"y":0,"w":60,"h":18}},
        {"role":"AXButton","title":"Save"},
        {"role":"AXStaticText","value":"11:40"}
    ]);
    let message = first(&data);
    assert_eq!(message["is_me"], true);
    assert_eq!(message["attachments"][0]["name"], "sample.txt");
    data["rows"][0]["items"][0]["file_field"] = Value::Null;
    assert_eq!(
        read(&data, &mut RelayState::default(), 1).err(),
        Some(Error::StaleDump)
    );
    data["rows"][0]["items"][0]["file_field"] = json!("filename");
    data["rows"][0]["items"][0]["frame"]["x"] = json!(20);
    assert_eq!(
        read(&data, &mut RelayState::default(), 1).err(),
        Some(Error::StaleDump)
    );
}

#[test]
fn dump_requires_one_explicit_filename_value_on_a_file_row() {
    let mut input = sample();
    input["rows"][0]["items"] = json!([
        {"role":"AXStaticText","file_field":"sender","value":"fixture.source"},
        {"role":"AXStaticText","file_field":"filename","value":"README"},
        {"role":"AXButton","title":"Save"},
        {"role":"AXStaticText","value":"11:40"}
    ]);
    assert_eq!(
        first(&input)["attachments"],
        json!([{"type":"file","name":"README","path":null}])
    );
    for button in [
        json!({"role":"AXButton","value":"0","title":"Save"}),
        json!({"role":"AXButton","value":"1","description":"저장"}),
        json!({"role":"AXButton","value":"Save As"}),
    ] {
        let mut labeled = input.clone();
        labeled["rows"][0]["items"][2] = button;
        assert_eq!(first(&labeled)["attachments"][0]["name"], "README");
    }
    for (index, field, value) in [
        (0, "file_field", json!("filename")),
        (1, "file_field", json!("sender")),
        (1, "role", json!("AXTextArea")),
        (1, "value", json!("   ")),
        (2, "file_field", json!("filename")),
        (2, "title", json!("other")),
    ] {
        let mut bad = input.clone();
        if field == "value" {
            bad["rows"][0]["items"][1]["title"] = json!("fallback.txt");
        }
        bad["rows"][0]["items"][index][field] = value;
        assert_eq!(
            read(&bad, &mut RelayState::default(), 1).err(),
            Some(Error::StaleDump),
            "{index} {field}"
        );
    }
    let mut text = sample();
    text["rows"][0]["items"][0]["file_field"] = json!("filename");
    assert_eq!(
        read(&text, &mut RelayState::default(), 1).err(),
        Some(Error::StaleDump)
    );
}

#[test]
fn dump_refuses_unsupported_date_separators_and_notices() {
    for items in [
        json!([{"role":"AXButton"}]),
        json!([{"role":"AXTextArea","value":"2026-01-10"}]),
        json!([{"role":"AXStaticText","value":"synthetic notice"}]),
    ] {
        let mut data = sample();
        data["rows"][0]["items"] = items;
        assert_eq!(
            read(&data, &mut RelayState::default(), 1).err(),
            Some(Error::StaleDump)
        );
    }
}

#[test]
fn dump_refuses_the_next_minute_across_midnight_before_suppressing_any_rows() {
    for second in ["00", "59"] {
        let mut state = RelayState::default();
        state
            .high_water
            .insert(ROOM.into(), "2026-01-10T23:58:00+09:00".into());
        let before = json!(state);
        let mut input = sample();
        let at = format!("2026-01-10T23:59:{second}+09:00");
        let now_ms = crate::bus::timestamp(&at).unwrap().timestamp_millis() as u64;
        input["fetched_at"] = json!(at);
        input["rows"][0]["items"][2] = json!({"role":"AXStaticText","value":"오전 12:00"});
        assert_eq!(
            read_at(&input, &mut state, 1, &BTreeMap::new(), now_ms).err(),
            Some(Error::StaleDump)
        );
        assert_eq!(json!(state), before);
    }
}

#[test]
fn dump_cannot_lend_a_clock_and_sender_to_a_notice_between_bubbles() {
    let mut data = sample();
    let first = data["rows"][0].clone();
    let mut last = first.clone();
    last["index"] = json!(12);
    last["items"].as_array_mut().unwrap().remove(0);
    for label in ["2026-01-10", "synthetic notice"] {
        let mut middle = first.clone();
        middle["index"] = json!(11);
        middle["items"] =
            json!([{"role":"AXTextArea","value":label,"frame":{"x":150,"y":65,"w":100,"h":15}}]);
        data["rows"] = json!([first, middle, last]);
        assert_eq!(
            read(&data, &mut RelayState::default(), 1).err(),
            Some(Error::StaleDump)
        );
    }
}

#[test]
fn dump_needs_side_evidence_for_an_unnamed_body() {
    let mut data = sample();
    let items = data["rows"][0]["items"].as_array_mut().unwrap();
    items.remove(0);
    items[0]["frame"] = Value::Null;
    assert_eq!(
        read(&data, &mut RelayState::default(), 1).err(),
        Some(Error::StaleDump)
    );
}

#[test]
fn dump_does_not_mistake_a_retry_for_a_filed_message() {
    let mut state = RelayState::default();
    let mut data = sample();
    let first = read(&data, &mut state, 1).unwrap();
    messages::record(&mut state, ROOM, &first.events[0], false).unwrap();
    assert!(state.high_water.is_empty() && state.rings.is_empty());
    for text in ["SYNTHETIC_BODY", "other"] {
        data["rows"][0]["items"][1]["value"] = json!(text);
        let scan = read(&data, &mut state, 1).unwrap();
        assert!(scan.gap);
        assert_eq!(scan.events.len(), 1);
    }
}

#[test]
fn dump_an_estimated_tail_cannot_move_yesterdays_filed_view_past_the_watermark() {
    let mut data = sample();
    let mut tail = data["rows"][0].clone();
    data["rows"][0]["items"][1]["value"] = json!("earlier");
    data["rows"][0]["items"][2]["help"] = json!("2026-01-09");
    tail["index"] = json!(11);
    tail["items"][0]["value"] = json!("fixture-other");
    tail["items"][2] = json!({"role":"AXStaticText","value":"11:42","help":"2026-01-09"});
    data["rows"][1] = tail;
    let mut state = RelayState::default();
    let mut dates = BTreeMap::new();
    for input in [&data, &sample()] {
        let scan = read_dated(input, &mut state, 1, Some(&dates)).unwrap();
        for event in scan.events {
            messages::record(&mut state, ROOM, &event, true).unwrap();
            dates.insert(event.hash, event.day);
        }
    }
    assert_eq!(state.high_water[ROOM], "2026-01-10T11:40:00+09:00");
    data["rows"][1]["items"][2]["help"] = Value::Null;
    let stale = read_dated(&data, &mut state, 1, Some(&dates)).unwrap();
    assert!(stale.gap && stale.events.is_empty());
}

#[test]
fn dump_a_complete_minute_can_still_be_missing_its_sender() {
    let mut view = sample();
    let mut unnamed = view["rows"][0].clone();
    unnamed["index"] = json!(11);
    unnamed["items"][2]["value"] = json!("11:41");
    let mut other = unnamed.clone();
    other["index"] = json!(12);
    other["items"][0]["value"] = json!("fixture-other");
    unnamed["items"].as_array_mut().unwrap().remove(0);
    view["rows"][1] = unnamed;
    view["rows"].as_array_mut().unwrap().push(other);
    let mut state = RelayState::default();
    let full = read(&view, &mut state, 1).unwrap();
    assert_eq!(
        full.events[1].envelope["message"]["sender"],
        "fixture-source"
    );
    let mut dates = BTreeMap::new();
    for event in &full.events {
        messages::record(&mut state, ROOM, event, true).unwrap();
        dates.insert(event.hash.clone(), event.day.clone());
    }
    let repeated = read_dated(&view, &mut state, 1, Some(&dates)).unwrap();
    assert!(repeated.events.is_empty() && !repeated.gap);
    view["rows"].as_array_mut().unwrap().remove(0);
    let clipped = read_dated(&view, &mut state, 1, Some(&dates)).unwrap();
    assert_eq!(clipped.events.len(), 1);
    assert_eq!(clipped.events[0].envelope["message"]["sender"], "(unknown)");
    assert!(clipped.gap);
}

#[test]
fn dump_clipping_the_first_of_two_identical_bubbles_cannot_confirm_overlap() {
    let mut state = RelayState::default();
    let initial = read(&sample(), &mut state, 1).unwrap();
    let anchor = &initial.events[0];
    messages::record(&mut state, ROOM, anchor, true).unwrap();
    let dates = BTreeMap::from([(anchor.hash.clone(), anchor.day.clone())]);

    let mut view = sample();
    let mut second = view["rows"][0].clone();
    second["index"] = json!(11);
    let mut later = second.clone();
    later["index"] = json!(12);
    later["items"][2]["value"] = json!("11:41");
    view["rows"][1] = second;
    view["rows"].as_array_mut().unwrap().push(later);
    let full = read_dated(&view, &mut state, 1, Some(&dates)).unwrap();
    assert!(!full.gap);
    assert_eq!(full.events.len(), 2);
    assert_ne!(full.events[0].hash, anchor.hash);

    // Occurrence numbering now restarts at one. The remaining bubble
    // gets the filed ID, but the clipped read cannot establish continuity.
    view["rows"].as_array_mut().unwrap().remove(0);
    view.as_object_mut()
        .unwrap()
        .remove("first_minute_complete");
    let clipped = read_dated(&view, &mut state, 1, Some(&dates)).unwrap();
    assert!(clipped.gap);
    assert_eq!(clipped.events.len(), 1);
    assert_eq!(clipped.events[0].hash, full.events[1].hash);
    view["first_minute_complete"] = json!(false);
    assert!(read_dated(&view, &mut state, 1, Some(&dates)).unwrap().gap);
}

#[test]
fn dump_a_verified_watermark_cannot_hide_a_repeat_from_another_day() {
    // The original message and today's watermark were both committed.
    // Repeating the sender, text and minute reproduces the original ID.
    for (clock, position) in [("11:39", 0), ("11:41", 1)] {
        let mut original = sample();
        original["rows"][0]["items"][2] =
            json!({"role":"AXStaticText","value":clock,"help":"2026-01-09"});
        let mut state = RelayState::default();
        let mut dates = BTreeMap::new();
        for input in [&original, &sample()] {
            let scan = read_dated(input, &mut state, 1, Some(&dates)).unwrap();
            assert_eq!(scan.events.len(), 1);
            let event = &scan.events[0];
            messages::record(&mut state, ROOM, event, true).unwrap();
            dates.insert(event.hash.clone(), event.day.clone());
        }
        let mut view = sample();
        view["rows"][1 - position] = sample()["rows"][0].clone();
        view["rows"][position] = original["rows"][0].clone();
        view["rows"][0]["index"] = json!(10);
        view["rows"][1]["index"] = json!(11);
        view["rows"][position]["items"][2]["help"] = Value::Null;
        let before = json!(state);
        let uncertain = read_dated(&view, &mut state, 1, Some(&dates)).unwrap();
        assert!(uncertain.gap, "{clock}");
        assert!(uncertain.events.is_empty() && uncertain.suppressed.is_empty());
        assert_eq!(json!(state), before);

        // An exact date proves a later occurrence. Keep replay's event.
        view["rows"][position]["items"][2]["help"] = json!("2026-01-10");
        let exact = read_dated(&view, &mut state, 1, Some(&dates)).unwrap();
        assert!(!exact.gap);
        assert_eq!(exact.events.len(), 1);
        assert_eq!(exact.events[0].day, "2026-01-10");
        assert_eq!(dates[&exact.events[0].hash], "2026-01-09");
    }
}

#[test]
fn dump_checks_each_skip_even_when_the_watermark_is_in_view() {
    let mut state = RelayState::default();
    let first = read(&sample(), &mut state, 1).unwrap();
    let anchor = &first.events[0];
    messages::record(&mut state, ROOM, anchor, true).unwrap();
    let mut dates = BTreeMap::from([(anchor.hash.clone(), anchor.day.clone())]);
    let mut view = sample();
    view["rows"][1] = view["rows"][0].clone();
    view["rows"][1]["index"] = json!(11);
    view["rows"][0]["items"][2]["value"] = json!("11:39");
    let old = read_dated(&view, &mut state, 1, Some(&dates)).unwrap();
    assert!(old.gap && old.events.is_empty());
    let id = old.suppressed[0].hash.clone();
    // The second read finds the skipped ID in the ring but still lacks a write.
    assert!(read_dated(&view, &mut state, 1, Some(&dates)).unwrap().gap);
    dates.insert(id.clone(), anchor.day.clone());
    assert!(!read_dated(&view, &mut state, 1, Some(&dates)).unwrap().gap);
    state.retry.insert(ROOM.into(), vec![id]);
    assert!(read_dated(&view, &mut state, 1, Some(&dates)).unwrap().gap);
}

#[test]
fn dump_repeated_suppression_never_proves_that_a_message_was_filed() {
    for estimated in [true, false] {
        let mut state = RelayState::default();
        state
            .high_water
            .insert(ROOM.into(), "2026-01-10T11:44:00+09:00".into());
        let mut data = sample();
        if estimated {
            data["rows"][0]["items"][2]["help"] = Value::Null;
        }
        let old = read(&data, &mut state, 1).unwrap();
        assert!(old.gap && old.events.is_empty());
        let id = old.suppressed[0].hash.clone();
        assert!(state.rings[ROOM].contains(&id));
        let yesterday = BTreeMap::from([(id.clone(), "2026-01-09".to_owned())]);
        let unrelated = BTreeMap::from([("unrelated".to_owned(), "2026-01-10".to_owned())]);
        // An exact later day is a new occurrence under the replay rules.
        // It still cannot establish continuity with the previous day.
        for (dates, expected) in [
            (BTreeMap::new(), 0),
            (yesterday, usize::from(!estimated)),
            (unrelated, 0),
        ] {
            let repeated = read_dated(&data, &mut state, 1, Some(&dates)).unwrap();
            assert!(repeated.gap && repeated.suppressed.is_empty());
            assert_eq!(repeated.events.len(), expected);
        }
        let proof = BTreeMap::from([(id.clone(), "2026-01-10".to_owned())]);
        let elsewhere = BTreeMap::from([("Fixture B".to_owned(), proof.clone())]);
        assert!(
            read_at(&data, &mut state, 1, &elsewhere, 1_768_013_101_000)
                .unwrap()
                .gap
        );
        // The visible row can prove overlap yet still be behind the last write.
        assert!(read_dated(&data, &mut state, 1, Some(&proof)).unwrap().gap);
        let mut newer = data["rows"][0].clone();
        newer["index"] = json!(11);
        newer["items"][2]["value"] = json!("11:45");
        data["rows"][1] = newer;
        assert!(read(&data, &mut state, 1).unwrap().gap);
        // A newer row alone cannot bridge the missing 11:44 watermark.
        assert!(read_dated(&data, &mut state, 1, Some(&proof)).unwrap().gap);
        let mut at_last_write = state.clone();
        at_last_write
            .high_water
            .insert(ROOM.into(), "2026-01-10T11:40:00+09:00".into());
        assert!(
            !read_dated(&data, &mut at_last_write, 1, Some(&proof))
                .unwrap()
                .gap
        );
        at_last_write.retry.insert(ROOM.into(), vec![id]);
        assert!(
            read_dated(&data, &mut at_last_write, 1, Some(&proof))
                .unwrap()
                .gap
        );
    }
}

#[test]
fn dump_a_wide_named_bubble_anchors_the_following_incoming_message() {
    let mut data = sample();
    let mut next = data["rows"][0].clone();
    next["index"] = json!(11);
    next["items"].as_array_mut().unwrap().remove(0);
    data["rows"][0]["items"][1]["frame"]["w"] = json!(370);
    data["rows"][1] = next;
    let scan = read(&data, &mut RelayState::default(), 1).unwrap();
    assert_eq!(
        scan.events[1].envelope["message"]["sender"],
        "fixture-source"
    );
}

#[test]
fn dump_blank_tooltip_has_no_date() {
    let mut data = sample();
    for help in [json!(""), json!("    "), Value::Null] {
        data["rows"][0]["items"][2]["help"] = help;
        assert_eq!(first(&data)["sent_at_estimated"], true);
    }
}
