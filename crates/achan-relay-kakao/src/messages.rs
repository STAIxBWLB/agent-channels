//! Decode a synthetic read in display order. Only the publisher can confirm a write.
use crate::{Error, RelayState, Result, bus::timestamp};
use chrono::NaiveTime;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use unicode_normalization::UnicodeNormalization;

pub(crate) const WINDOW: usize = 100;
pub(crate) const HISTORY: usize = 200;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Row {
    pub sender: String,
    pub text: String,
    pub sent_at: String,
    #[serde(default)]
    pub sent_at_estimated: bool,
    #[serde(default)]
    pub preview: bool,
    pub expanded: Option<String>,
    pub time_raw: Option<String>,
    pub file_name: Option<String>,
}

pub(crate) struct Event {
    pub hash: String,
    pub day: String,
    pub name: String,
    pub envelope: Value,
    pub sent_at: String,
}

// Legacy IDs ignore zero-width space, non-joiner, joiner and BOM, in that order.
#[expect(
    clippy::invisible_characters,
    reason = "these four literal format characters are the legacy ID exclusion set"
)]
const ID_EXCLUSIONS: [char; 4] = ['​', '‌', '‍', '﻿'];

fn canonical(s: &str) -> String {
    s.replace(ID_EXCLUSIONS, "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .nfc()
        .collect()
}

fn clock(raw: &str) -> String {
    let label = raw.trim().replace("오전", "AM").replace("오후", "PM");
    ["%H:%M", "%p %I:%M", "%I:%M %p"]
        .iter()
        .find_map(|fmt| NaiveTime::parse_from_str(&label, fmt).ok())
        .map_or_else(|| raw.trim().to_owned(), |t| t.format("%H:%M").to_string())
}

fn contains(list: Option<&Vec<String>>, hash: &str) -> bool {
    list.is_some_and(|hashes| hashes.iter().any(|h| h == hash))
}

pub(crate) struct Scan {
    pub events: Vec<Event>,
    pub suppressed: Vec<Event>,
    pub gap: bool,
}

pub(crate) fn normalize(
    room: &str,
    slug: &str,
    captured_at: &str,
    rows: &[Row],
    state: &mut RelayState,
    dates: Option<&BTreeMap<String, String>>,
) -> Result<Scan> {
    let captured = timestamp(captured_at)?;
    let mark = state
        .high_water
        .get(room)
        .map(|s| timestamp(s))
        .transpose()?;
    let start = rows.len().saturating_sub(WINDOW);
    let mut occurrences = BTreeMap::new();
    let mut ids = BTreeSet::new();
    let mut events = Vec::new();
    let mut suppressed = Vec::new();
    let mut clipped = false;
    let mut overlap = false;
    for (i, row) in rows.iter().enumerate() {
        let sent = timestamp(&row.sent_at)?;
        if sent > captured || (!row.preview && row.expanded.is_some()) {
            return Err(Error::Invalid);
        }
        // Occurrences belong to the write window. A discarded prefix must
        // never renumber its first bubble.
        if i == start {
            occurrences.clear();
        }
        let time = row
            .time_raw
            .as_deref()
            .map_or_else(|| sent.format("%H:%M").to_string(), clock);
        let sender = canonical(&row.sender);
        let preview = canonical(&row.text);
        if sender.is_empty() || preview.is_empty() {
            return Err(Error::Invalid);
        }
        let n = occurrences
            .entry((
                sent.date_naive(),
                time.clone(),
                sender.clone(),
                preview.clone(),
            ))
            .or_insert(0);
        *n += 1;
        let suffix = if *n == 1 {
            String::new()
        } else {
            format!("#{n}")
        };
        let key = format!("{room}|{time}{suffix}|{sender}|{preview}");
        let hash = format!("{:x}", Sha256::digest(key.as_bytes()));
        // The legacy hash has no date. Only an exact later day proves a
        // new occurrence. Estimated dates can shift between observations.
        let day = sent.date_naive().to_string();
        let filed = dates.and_then(|d| d.get(&hash));
        let later = !row.sent_at_estimated
            && filed.map_or_else(
                || mark.is_some_and(|m| sent.date_naive() > m.date_naive()),
                |prior| &day > prior,
            );
        let seen = contains(state.rings.get(room), &hash) && !later;
        let retry = contains(state.retry.get(room), &hash);
        let old = mark.is_some_and(|water| sent < water) && !retry && !(later && filed.is_some());
        if i < start {
            clipped |= !seen && !old;
            continue;
        }
        // The ID has no date. A dated hit on its own cannot prove overlap.
        overlap |= old || (seen && row.sent_at_estimated);
        if !ids.insert((day.clone(), hash.clone())) {
            return Err(Error::Conflict);
        }
        if seen {
            continue;
        }
        let whole = row.expanded.as_deref().filter(|s| !s.trim().is_empty());
        let mut envelope = json!({
            "schema":"kakao-msg/v1","provider":"kakao","kind":"message",
            "message":{"id":format!("sha256:{hash}"),"chat":room,"room_slug":slug,
                "sender":row.sender,"is_me":sender == "(me)","text":whole.unwrap_or(&row.text),
                "sent_at":row.sent_at,"sent_at_estimated":row.sent_at_estimated,
                "captured_at":captured_at,"engine":"maru-kakao-driver","attachments":[]}
        });
        if let Some(name) = &row.file_name {
            if name.is_empty()
                || name.len() > 255
                || name.starts_with('.')
                || name.ends_with('.')
                || name.trim() != name
                || name.contains(['/', '\\', ':'])
                || name.chars().any(char::is_control)
            {
                return Err(Error::Invalid);
            }
            envelope["message"]["attachments"] = json!([{"type":"file","name":name,"path":null}]);
        }
        if row.preview && whole.is_none() {
            envelope["message"]["text_truncated"] = json!(true);
        }
        let batch = if old { &mut suppressed } else { &mut events };
        batch.push(Event {
            day,
            name: format!("{}-{}.json", sent.format("%H%M%S"), &hash[..8]),
            hash,
            envelope,
            sent_at: row.sent_at.clone(),
        });
    }
    // Delay eviction until all rows have seen the same pre-scan ring.
    for event in &suppressed {
        remember(&mut state.rings, room, event.hash.clone());
    }
    let gap = clipped || (rows.len() > WINDOW && mark.is_some() && !overlap);
    Ok(Scan {
        events,
        suppressed,
        gap,
    })
}

pub(crate) fn record(
    state: &mut RelayState,
    room: &str,
    event: &Event,
    success: bool,
) -> Result<()> {
    if event.envelope["message"]["chat"] != room {
        return Err(Error::Conflict);
    }
    let history = if success {
        let sent = timestamp(&event.sent_at)?;
        let mark = state
            .high_water
            .get(room)
            .map(|s| timestamp(s))
            .transpose()?;
        if mark.is_none_or(|water| water < sent) {
            state
                .high_water
                .insert(room.to_owned(), event.sent_at.clone());
        }
        if let Some(failed) = state.retry.get_mut(room) {
            failed.retain(|h| h != &event.hash);
        }
        &mut state.rings
    } else {
        // A later day's intent can share an ID with an earlier success.
        &mut state.retry
    };
    remember(history, room, event.hash.clone());
    Ok(())
}

fn remember(history: &mut BTreeMap<String, Vec<String>>, room: &str, hash: String) {
    let list = history.entry(room.to_owned()).or_default();
    if !list.contains(&hash) {
        list.insert(0, hash);
        list.truncate(HISTORY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: &str = "Fixture A";
    const NOW: &str = "2026-01-10T11:45:02+09:00";

    fn row() -> Row {
        serde_json::from_value(json!({
            "sender":"fixture-source","text":"SYNTHETIC_BODY","sent_at":"2026-01-10T11:40:00+09:00"
        }))
        .unwrap()
    }

    fn read(rows: &[Row], state: &RelayState) -> (Vec<Event>, bool) {
        let scan = normalize(ROOM, "alpha", NOW, rows, &mut state.clone(), None).unwrap();
        (scan.events, scan.gap)
    }

    #[test]
    fn excluded_format_characters_survive_in_the_message_only() {
        let state = RelayState::default();
        let mut marked = row();
        let expected = read(std::slice::from_ref(&marked), &state).0;
        marked.text.extend(ID_EXCLUSIONS);
        let events = read(std::slice::from_ref(&marked), &state).0;
        assert_eq!(events[0].hash, expected[0].hash);
        assert_eq!(events[0].envelope["message"]["text"], marked.text);
    }

    #[test]
    fn display_meridiem_variants_keep_the_legacy_destination() {
        let (reference, _) = read(&[row()], &RelayState::default());
        for label in ["11:40 AM", "11:40 am", "aM  11:40", "오전 11:40"] {
            let mut bubble = row();
            bubble.time_raw = Some(label.into());
            let (events, _) = read(&[bubble], &RelayState::default());
            assert_eq!(events[0].hash, reference[0].hash);
            assert_eq!(events[0].name, "114000-2a53a97b.json");
        }
        assert_eq!(clock("1:26 pm"), "13:26");
        assert_eq!(clock("pm 12:00"), "12:00");
        assert_eq!(clock("12:00 am"), "00:00");
    }

    /// The incumbent records two IDs per message, the older one without a date
    /// and the current one with it. The older one alone must carry a cutover.
    #[test]
    fn incumbent_history_with_dated_ids_neither_repeats_nor_hides_a_message() {
        let id = |time: &str, text: &str| {
            let key = format!("{ROOM}|{time}|fixture-source|{text}");
            format!("{:x}", Sha256::digest(key.as_bytes()))
        };
        let at = |day: &str, time: &str, text: &str| {
            let mut bubble = row();
            bubble.sent_at = format!("{day}T{time}:00+09:00");
            bubble.text = text.into();
            bubble
        };
        // Newest first: dated, then undated, as the incumbent leaves them.
        let mut state = RelayState::default();
        state.rings.insert(
            ROOM.into(),
            vec![
                id("2026-01-09T11:40#2", "same"),
                id("11:40#2", "same"),
                id("2026-01-09T11:40", "same"),
                id("11:40", "same"),
                id("2026-01-09T09:00", "early"),
                id("09:00", "early"),
            ],
        );
        state
            .high_water
            .insert(ROOM.into(), "2026-01-09T11:40:00+09:00".into());
        let filed = [
            at("2026-01-09", "09:00", "early"),
            at("2026-01-09", "11:40", "same"),
            at("2026-01-09", "11:40", "same"),
        ];
        assert!(read(&filed, &state).0.is_empty());
        let mut next = filed.to_vec();
        next.push(at("2026-01-09", "11:40", "same"));
        next.push(at("2026-01-10", "11:40", "same"));
        let (events, gap) = read(&next, &state);
        assert!(!gap);
        let filed: Vec<_> = events.iter().map(|e| (e.day.as_str(), &e.hash)).collect();
        assert_eq!(
            filed,
            [
                ("2026-01-09", &id("11:40#3", "same")),
                ("2026-01-10", &id("11:40", "same")),
            ]
        );
    }

    #[test]
    fn repeated_bubbles_match_independent_ids_in_display_order() {
        let mut state = RelayState::default();
        let mut second = row();
        second.time_raw = Some("오전 11:40".into());
        let rows = [row(), second];
        let (events, gap) = read(&rows, &state);
        assert_eq!(events.len(), 2);
        assert!(!gap);
        assert_eq!(events[0].day, "2026-01-10");
        assert_eq!(events[0].name, "114000-2a53a97b.json");
        record(&mut state, ROOM, &events[0], true).unwrap();
        let first: Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/relay/dedupe.json"))
                .unwrap();
        assert_eq!(json!(state), first);
        let expected: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/io/kakao/bus/messages/alpha/2026-01-10/114000-7e9b4bcb.json"
        ))
        .unwrap();
        assert_eq!(events[1].envelope, expected);
        let (next, _) = read(&rows, &state);
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].hash, events[1].hash);
    }

    #[test]
    fn preview_and_display_clock_pin_identity_across_expansion_and_estimates() {
        let mut short = row();
        short.preview = true;
        short.sent_at_estimated = true;
        short.sender = " (me) ".into();
        short.text = "합성  본문".into();
        short.time_raw = Some("11:40 AM".into());
        let mut full = short.clone();
        full.text = "합성 본문".nfd().collect();
        full.time_raw = Some("11:40".into());
        full.expanded = Some("합성 본문 전체".into());
        full.sent_at = "2026-01-09T11:40:00+09:00".into();
        let mut state = RelayState::default();
        let (a, _) = read(&[short], &state);
        let msg = &a[0].envelope["message"];
        assert_eq!(msg["text_truncated"], true);
        assert_eq!(msg["text"], "합성  본문");
        assert_eq!(msg["is_me"], true);
        let (b, _) = read(std::slice::from_ref(&full), &state);
        assert_eq!(a[0].hash, b[0].hash);
        let msg = &b[0].envelope["message"];
        assert_eq!(msg["text"], "합성 본문 전체");
        assert_eq!(msg["sent_at_estimated"], true);
        assert_eq!(msg["sent_at"], full.sent_at);
        assert!(msg.get("text_truncated").is_none());
        record(&mut state, ROOM, &a[0], true).unwrap();
        assert!(read(&[full], &state).0.is_empty());
    }

    #[test]
    fn a_missing_clock_label_survives_changes_to_estimated_capture_time() {
        let mut first = row();
        first.time_raw = Some(String::new());
        first.sent_at_estimated = true;
        let mut later = first.clone();
        later.sent_at = NOW.into();
        let mut state = RelayState::default();
        let (events, _) = read(&[first], &state);
        record(&mut state, ROOM, &events[0], true).unwrap();
        assert!(read(&[later], &state).0.is_empty());
    }

    #[test]
    fn only_failed_rows_can_cross_the_watermark() {
        let mut state = RelayState::default();
        let mut old = row();
        old.sent_at = "2026-01-10T11:39:00+09:00".into();
        let (batch, _) = read(&[old.clone(), row()], &state);
        record(&mut state, ROOM, &batch[0], false).unwrap();
        assert!(state.high_water.is_empty() && state.rings.is_empty());
        record(&mut state, ROOM, &batch[1], true).unwrap();
        let rows = [old.clone(), old, row(), row()];
        let (retry, _) = read(&rows, &state);
        assert_eq!(retry.len(), 2);
        assert_eq!(retry[0].hash, batch[0].hash);
        assert_eq!(retry[1].sent_at, row().sent_at);
        for event in &retry {
            record(&mut state, ROOM, event, true).unwrap();
        }
        assert_eq!(state.high_water[ROOM], row().sent_at);
        assert!(state.retry[ROOM].is_empty());
        assert!(read(&rows, &state).0.is_empty());
    }

    #[test]
    fn eviction_preserves_watermark_and_room_isolation() {
        let mut state = RelayState::default();
        let mut old = row();
        old.sent_at = "2026-01-10T11:39:00+09:00".into();
        let (initial, _) = read(std::slice::from_ref(&old), &state);
        record(&mut state, ROOM, &initial[0], true).unwrap();
        for batch in 0..2 {
            let rows: Vec<_> = (0..100)
                .map(|n| Row {
                    text: format!("fixture-{batch}-{n}"),
                    ..row()
                })
                .collect();
            for event in read(&rows, &state).0 {
                record(&mut state, ROOM, &event, true).unwrap();
            }
        }
        assert_eq!(state.rings[ROOM].len(), 200);
        assert!(!state.rings[ROOM].contains(&initial[0].hash));
        // Remembering the suppressed ID evicts the oldest hash only after
        // the rest of this scan has checked it.
        let oldest = Row {
            text: "fixture-0-0".into(),
            ..row()
        };
        let Scan {
            events, suppressed, ..
        } = normalize(ROOM, "alpha", NOW, &[old.clone(), oldest], &mut state, None).unwrap();
        assert!(events.is_empty());
        assert_eq!(suppressed.len(), 1);
        assert_eq!(state.rings[ROOM].len(), HISTORY);
        assert_eq!(state.rings[ROOM][0], initial[0].hash);
        let Scan { events: other, .. } =
            normalize("Fixture B", "beta", NOW, &[old], &mut state, None).unwrap();
        assert_eq!(other.len(), 1);
        assert_ne!(other[0].hash, initial[0].hash);
    }

    #[test]
    fn clipped_windows_expose_gaps_and_restart_occurrence_counts() {
        let mut state = RelayState::default();
        let mut rows = vec![row(); 101];
        let (events, gap) = read(&rows, &state);
        assert!(gap);
        assert_eq!(events.len(), 100);
        assert_eq!(events[0].name, "114000-2a53a97b.json");
        record(&mut state, ROOM, &events[0], true).unwrap();
        assert!(!read(&rows[1..], &state).1);
        assert!(read(&rows, &state).1);
        rows[1].sent_at_estimated = true;
        assert!(!read(&rows, &state).1);
        rows[0].text = "unseen".into();
        assert!(read(&rows, &state).1);
    }

    #[test]
    fn refuse_future_dates_and_ambiguous_id_inputs() {
        let mut state = RelayState::default();
        let mut bad = row();
        bad.sent_at = "2026-01-10T11:45:03+09:00".into();
        assert!(matches!(
            normalize(ROOM, "alpha", NOW, &[bad], &mut state, None),
            Err(Error::Invalid)
        ));
        let mut a = row();
        let mut b = row();
        a.sender.push_str("|detail");
        b.text = format!("detail|{}", b.text);
        assert!(matches!(
            normalize(ROOM, "alpha", NOW, &[a, b], &mut state, None),
            Err(Error::Conflict)
        ));
    }
}
