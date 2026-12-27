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

pub struct Event {
    pub hash: String,
    /// The old form of `hash` that a failed attempt left in the retry list.
    pub retried: Option<String>,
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

pub(crate) fn canonical(s: &str) -> String {
    s.replace(ID_EXCLUSIONS, "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .nfc()
        .collect()
}

/// The ID of a message without its `sha256:` prefix. A pipe in the sender or
/// the text would make the joined fields ambiguous, so each field then has its
/// length before it.
pub(crate) fn message_hash(room: &str, time: &str, sender: &str, text: &str) -> String {
    if !piped(sender, text) {
        return joined_hash(room, time, sender, text);
    }
    let mut hasher = Sha256::new();
    hasher.update([u8::MAX]);
    for field in [room, time, sender, text] {
        hasher.update((field.len() as u64).to_be_bytes());
        hasher.update(field);
    }
    format!("{:x}", hasher.finalize())
}

fn piped(sender: &str, text: &str) -> bool {
    sender.contains('|') || text.contains('|')
}

/// The only form before 2026-12-27.
fn joined_hash(room: &str, time: &str, sender: &str, text: &str) -> String {
    let key = format!("{room}|{time}|{sender}|{text}");
    format!("{:x}", Sha256::digest(key.as_bytes()))
}

/// What the stored files tell about a message with a pipe under its old ID.
#[derive(Default)]
struct Former {
    /// The old ID may stand for this message. It does not when every stored
    /// file with that ID has another message.
    fits: bool,
    /// A stored file that is this very message.
    stored: Option<Value>,
}

impl Former {
    fn new(
        room: &str,
        row: &Row,
        sender: &str,
        text: &str,
        files: &[Value],
        free: impl Fn(&Value) -> bool,
    ) -> Self {
        // A clipped preview only starts the text that an expansion stored.
        let clip = text.strip_suffix('…').map_or(text, str::trim_end);
        let same = |msg: &&Value| {
            let field = |name: &str| canonical(msg[name].as_str().unwrap_or_default());
            let body = field("text");
            field("sender") == sender
                && (body == text || row.preview && !clip.is_empty() && body.starts_with(clip))
        };
        let own = || files.iter().filter(same).filter(|msg| msg["chat"] == room);
        let day = |at: &str| timestamp(at).ok().map(|at| at.date_naive());
        // An estimate can move between reads. Only an exact later day proves
        // another message.
        let moved = |msg: &&Value| {
            let stored = msg["sent_at"].as_str().and_then(day);
            stored.is_some()
                && free(msg)
                && (row.sent_at_estimated
                    || msg["sent_at_estimated"] == true && day(&row.sent_at) <= stored)
        };
        Self {
            fits: files.is_empty() || files.iter().any(|msg| same(&msg)),
            stored: own()
                .find(|msg| msg["sent_at"] == row.sent_at)
                .or_else(|| {
                    own()
                        .filter(moved)
                        .max_by_key(|msg| msg["sent_at"].as_str().and_then(|at| timestamp(at).ok()))
                })
                .cloned(),
        }
    }
}

/// Reads the `message` of every file in the room stored under one of these IDs.
pub type Stored<'a> = dyn Fn(&[String; 2]) -> Result<Vec<Value>> + 'a;

pub(crate) fn parse_clock(raw: &str) -> Option<NaiveTime> {
    let label = raw.trim().replace("오전", "AM").replace("오후", "PM");
    ["%H:%M", "%p %I:%M", "%I:%M %p"]
        .iter()
        .find_map(|fmt| NaiveTime::parse_from_str(&label, fmt).ok())
}

fn clock(raw: &str) -> String {
    parse_clock(raw).map_or_else(|| raw.trim().to_owned(), |t| t.format("%H:%M").to_string())
}

fn contains(list: Option<&Vec<String>>, hash: &str) -> bool {
    list.is_some_and(|hashes| hashes.iter().any(|h| h == hash))
}

pub struct Scan {
    pub events: Vec<Event>,
    pub suppressed: Vec<Event>,
    pub gap: bool,
    #[cfg(any(test, feature = "live"))]
    pub(crate) matched_history: bool,
}

pub(crate) fn normalize(
    room: &str,
    slug: &str,
    captured_at: &str,
    rows: &[Row],
    state: &mut RelayState,
    dates: Option<&BTreeMap<String, String>>,
    stored: &Stored,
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
    let mut taken: Vec<Value> = Vec::new();
    let mut events = Vec::new();
    let mut suppressed = Vec::new();
    let mut clipped = false;
    let mut overlap = false;
    #[cfg(any(test, feature = "live"))]
    let mut matched_history = false;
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
        let time = format!("{time}{suffix}");
        let hash = message_hash(room, &time, &sender, &preview);
        let held = |lists: &BTreeMap<String, Vec<String>>, id: &str| contains(lists.get(room), id);
        let day = sent.date_naive().to_string();
        let [undated, dated] = [time.clone(), format!("{day}T{time}")]
            .map(|time| joined_hash(room, &time, &sender, &preview));
        let changed = undated != hash;
        let retried = changed && held(&state.retry, &undated);
        let remembered = held(&state.rings, &undated);
        // Files are read only while the old ID can still decide something.
        let former = if changed && !held(&state.rings, &hash) && (retried || remembered) {
            // No two rows of a scan are the same file. The one with its exact
            // time comes first.
            let free = |msg: &Value| {
                !taken.contains(msg)
                    && !rows.iter().any(|other| {
                        msg["sent_at"] == other.sent_at
                            && canonical(&other.sender) == sender
                            && canonical(&other.text) == preview
                    })
            };
            Former::new(
                room,
                row,
                &sender,
                &preview,
                &stored(&[undated.clone(), dated])?,
                free,
            )
        } else {
            Former::default()
        };
        let remembered = former.fits && remembered;
        // The legacy hash has no date. Only an exact later day proves a
        // new occurrence. Estimated dates can shift between observations.
        let filed = dates.and_then(|d| {
            d.get(&hash)
                .or_else(|| d.get(&undated).filter(|_| remembered))
        });
        let later = !row.sent_at_estimated
            && filed.map_or_else(
                || mark.is_some_and(|m| sent.date_naive() > m.date_naive()),
                |prior| &day > prior,
            );
        let seen = (held(&state.rings, &hash) || remembered) && !later;
        let retry = retried || held(&state.retry, &hash);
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
            // The replay ring also remembers suppressed rows. Only a committed
            // day for this ID proves continuity, even for estimated dates.
            // An ambiguous legacy alias can suppress replay but proves no ID.
            #[cfg(any(test, feature = "live"))]
            {
                // When a watermark exists, prove it with the same row.
                // A separate undated tail can look newer than it really is.
                matched_history |= !retry
                    && mark.is_none_or(|water| sent == water)
                    && held(&state.rings, &hash)
                    && dates.and_then(|days| days.get(&hash)) == Some(&day);
            }
            continue;
        }
        // A file that already has this message keeps its ID and its time.
        let mut id = hash.clone();
        let mut sent_at = row.sent_at.clone();
        let mut estimated = row.sent_at_estimated;
        if let Some(msg) = former.stored {
            let field = |name: &str| msg[name].as_str().ok_or(Error::Invalid);
            id = field("id")?.trim_start_matches("sha256:").to_owned();
            sent_at = field("sent_at")?.to_owned();
            estimated = msg["sent_at_estimated"].as_bool().unwrap_or(estimated);
            taken.push(msg);
        }
        let sent = timestamp(&sent_at)?;
        let whole = row.expanded.as_deref().filter(|s| !s.trim().is_empty());
        let mut envelope = json!({
            "schema":"kakao-msg/v1","provider":"kakao","kind":"message",
            "message":{"id":format!("sha256:{id}"),"chat":room,"room_slug":slug,
                "sender":row.sender,"is_me":sender == "(me)","text":whole.unwrap_or(&row.text),
                "sent_at":sent_at,"sent_at_estimated":estimated,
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
            day: sent.date_naive().to_string(),
            name: format!("{}-{}.json", sent.format("%H%M%S"), &id[..8]),
            retried: retried.then_some(undated),
            hash,
            envelope,
            sent_at,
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
        #[cfg(any(test, feature = "live"))]
        matched_history,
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
            failed.retain(|h| h != &event.hash && Some(h) != event.retried.as_ref());
        }
        // The rollback check looks for a finished retry in the history.
        if let Some(hash) = &event.retried {
            remember(&mut state.rings, room, hash.clone());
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
        read_with(rows, state, &[])
    }

    fn read_with(rows: &[Row], state: &RelayState, files: &[Value]) -> (Vec<Event>, bool) {
        let stored = |ids: &[String; 2]| {
            let known = |msg: &&Value| ids.iter().any(|id| msg["id"] == format!("sha256:{id}"));
            Ok(files.iter().filter(known).cloned().collect())
        };
        let state = &mut state.clone();
        let scan = normalize(ROOM, "alpha", NOW, rows, state, None, &stored).unwrap();
        (scan.events, scan.gap)
    }

    fn none(_: &[String; 2]) -> Result<Vec<Value>> {
        Ok(Vec::new())
    }

    // Computed outside Rust for `ROOM`, the clock of `row` and `left|right`:
    // the current ID, that of a second bubble, and the old ID without and with
    // a date. The last ID is the current one of the twin, `fixture-source|left`
    // with `right`, which has the same old IDs.
    const PIPED: &str = "a505aa67c793094d0940a1a2264701c19ddba10046ed47f6e8764b5c6481e133";
    const SECOND: &str = "7c0a2bb0a3dc3275194397cd25db6734da4d5e1625eeeb5e421754344d74a75c";
    const OLD: &str = "83a098b3365cc9bb0c2a5e0b8a2da00ad8d326c3d8fa88c99c4c3134cc37821c";
    const DATED: &str = "87093e82ff8d4d8b188c9588c85f5b66c2892bf182e06d673b58422f5313d3ef";
    const TWIN: &str = "89ef2fa7aa2018c4fddfe285337f973d2f27650778e6e237ccca5236325f2ff9";

    fn piped_rows() -> [Row; 2] {
        let mut mine = row();
        mine.text = "left|right".into();
        let mut twin = row();
        twin.sender = "fixture-source|left".into();
        twin.text = "right".into();
        [mine, twin]
    }

    fn file(id: &str, row: &Row) -> Value {
        json!({"id":format!("sha256:{id}"),"chat":ROOM,"sender":row.sender,"text":row.text,
            "sent_at":row.sent_at})
    }

    #[test]
    fn an_ambiguous_legacy_id_can_suppress_replay_but_never_proves_overlap() {
        let mut state = RelayState::default();
        state.rings.insert(ROOM.into(), vec![OLD.into()]);
        let dates = BTreeMap::from([(OLD.into(), "2026-01-10".into())]);
        for row in piped_rows() {
            let scan =
                normalize(ROOM, "alpha", NOW, &[row], &mut state, Some(&dates), &none).unwrap();
            assert!(scan.events.is_empty());
            assert!(!scan.matched_history);
        }
    }

    #[test]
    fn a_pipe_in_the_sender_or_the_text_never_joins_two_messages() {
        let hash = |sender, text| message_hash("Orchard", "2026-09-11T09:25", sender, text);
        for (sender, text, expected) in [
            (
                "A|B",
                "C",
                "984299ecfd61fdda3834b7972e1dd5f51f1c262767637f9f182cf9042b45e752",
            ),
            (
                "A",
                "B|C",
                "3076f4b709a47904dbae9c05936bba68df68693f3ed181f7c14eb491cecc5e25",
            ),
            (
                "A",
                "B",
                "45c5fc18b1dc09296562f226b9ca745cd1968b135d1f79e00b42c79f4f72df91",
            ),
        ] {
            assert_eq!(hash(sender, text), expected);
        }
        // A pipe in the room name alone keeps the ID.
        assert_eq!(
            message_hash("Fixture|A", "11:40", "fixture-source", "body"),
            "86786dce6a585fed186c1576308e45c886f5b38b3ad9d450f7cc977f14634d2b"
        );
        let [mine, twin] = piped_rows();
        let (events, gap) = read(&[mine.clone(), twin, mine], &RelayState::default());
        let ids: Vec<_> = events.iter().map(|e| e.hash.as_str()).collect();
        assert_eq!((ids, gap), (vec![PIPED, TWIN, SECOND], false));
        assert_eq!(events[0].name, "114000-a505aa67.json");
        assert_eq!(
            events[0].envelope["message"]["id"],
            format!("sha256:{PIPED}")
        );
    }

    #[test]
    fn a_remembered_old_id_hides_only_the_message_it_was_given_to() {
        let [mine, twin] = piped_rows();
        let mut state = RelayState::default();
        state
            .rings
            .insert(ROOM.into(), vec![DATED.into(), OLD.into()]);
        state.high_water.insert(ROOM.into(), row().sent_at);
        let count = |row: &Row, files: &[Value]| {
            let (events, _) = read_with(std::slice::from_ref(row), &state, files);
            assert!(events.iter().all(|e| e.hash != OLD && e.retried.is_none()));
            events.len()
        };
        // Without a file, the remembered ID still counts for both.
        assert_eq!((count(&mine, &[]), count(&twin, &[])), (0, 0));
        for id in [OLD, DATED] {
            let files = [file(id, &mine)];
            assert_eq!((count(&mine, &files), count(&twin, &files)), (0, 1));
            let both = [file(id, &twin), file(id, &mine)];
            assert_eq!((count(&mine, &both), count(&twin, &both)), (0, 0));
        }
        let mut shifted = mine.clone();
        shifted.sent_at_estimated = true;
        shifted.sent_at = NOW.into();
        shifted.time_raw = Some("11:40".into());
        assert_eq!(count(&shifted, &[file(OLD, &mine)]), 0);
        assert_eq!(count(&shifted, &[file(OLD, &twin)]), 1);
        // An exact later day is a new message, whatever the old ID says.
        state
            .high_water
            .insert(ROOM.into(), "2026-01-09T11:40:00+09:00".into());
        let mut before = mine.clone();
        before.sent_at = "2026-01-09T11:40:00+09:00".into();
        let (events, _) = read_with(std::slice::from_ref(&mine), &state, &[file(OLD, &before)]);
        assert_eq!(
            events[0].envelope["message"]["id"],
            format!("sha256:{PIPED}")
        );
    }

    #[test]
    fn a_clipped_preview_fits_the_whole_text_in_its_file() {
        let [mut clipped, _] = piped_rows();
        clipped.text = "left|ri…".into();
        let mut whole = clipped.clone();
        whole.text = "left|right and more".into();
        let id = joined_hash(ROOM, "11:40", &clipped.sender, &clipped.text);
        let mut state = RelayState::default();
        state.rings.insert(ROOM.into(), vec![id.clone()]);
        let files = [file(&id, &whole)];
        for (preview, expected) in [(true, 0), (false, 1)] {
            clipped.preview = preview;
            let (events, _) = read_with(std::slice::from_ref(&clipped), &state, &files);
            assert_eq!(events.len(), expected);
        }
    }

    #[test]
    fn a_retry_under_the_old_id_is_recorded_once_below_the_watermark() {
        let [mine, twin] = piped_rows();
        let mut state = RelayState::default();
        state.retry.insert(ROOM.into(), vec![OLD.into()]);
        state.high_water.insert(ROOM.into(), NOW.into());
        let rows = std::slice::from_ref(&mine);
        for (files, id) in [
            (vec![], PIPED),
            (vec![file(OLD, &twin)], PIPED),
            // It was stored, but the success was never recorded.
            (vec![file(OLD, &mine)], OLD),
        ] {
            let mut state = state.clone();
            let (events, _) = read_with(rows, &state, &files);
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].name, format!("114000-{}.json", &id[..8]));
            assert_eq!(events[0].envelope["message"]["id"], format!("sha256:{id}"));
            record(&mut state, ROOM, &events[0], true).unwrap();
            assert!(state.retry[ROOM].is_empty());
            assert_eq!(state.rings[ROOM], [PIPED, OLD]);
            assert!(read_with(rows, &state, &files).0.is_empty());
        }
    }

    #[test]
    fn a_retry_with_a_moved_estimate_keeps_its_file() {
        let at = |day: &str, estimated: bool| {
            let mut row = piped_rows()[0].clone();
            row.sent_at = format!("2026-01-{day}T11:40:00+09:00");
            row.sent_at_estimated = estimated;
            row
        };
        let stored = |row: &Row| {
            let mut msg = file(OLD, row);
            msg["sent_at_estimated"] = json!(row.sent_at_estimated);
            msg
        };
        let mut state = RelayState::default();
        state.retry.insert(ROOM.into(), vec![OLD.into()]);
        let places = |rows: &[Row], files: &[Value]| -> Vec<_> {
            let (events, _) = read_with(rows, &state, files);
            for event in &events {
                let msg = &event.envelope["message"];
                assert_eq!(msg["sent_at"], event.sent_at);
                assert_eq!(msg["id"].as_str().unwrap()[7..15], event.name[7..15]);
                assert_eq!(event.hash, PIPED);
            }
            let place = |e: &Event| format!("{} {}", &e.day[8..], &e.name[7..15]);
            events.iter().map(place).collect()
        };
        // The day of the row, that of the file, and whether each is estimated.
        for (row, file, expected) in [
            (("10", true), ("09", true), "09 83a098b3"),
            (("10", true), ("09", false), "09 83a098b3"),
            (("09", false), ("10", true), "10 83a098b3"),
            // An exact later day, or two exact days, are two messages.
            (("10", false), ("09", true), "10 a505aa67"),
            (("09", false), ("10", false), "09 a505aa67"),
        ] {
            let files = [stored(&at(file.0, file.1))];
            assert_eq!(places(&[at(row.0, row.1)], &files), [expected]);
        }
        // The nearest file wins, and one file is never two rows.
        let files = [stored(&at("08", true)), stored(&at("07", true))];
        assert_eq!(places(&[at("10", true)], &files), ["08 83a098b3"]);
        let rows = [at("09", true), at("10", true)];
        assert_eq!(places(&rows, &files[..1]), ["08 83a098b3", "10 a505aa67"]);
        let rows = [at("09", true), at("10", false)];
        let files = [stored(&at("10", false))];
        assert_eq!(places(&rows, &files), ["09 a505aa67", "10 83a098b3"]);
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
        let old: fn(&str, &str, &str, &str) -> String = joined_hash;
        for (hash, same) in [
            (old, "same"),
            (old, "same|pipe"),
            (message_hash, "same|pipe"),
        ] {
            check_incumbent_history(hash, same);
        }
    }

    fn check_incumbent_history(hash: fn(&str, &str, &str, &str) -> String, same: &str) {
        let id = |time: &str, text: &str| hash(ROOM, time, "fixture-source", text);
        let new = |time: &str| message_hash(ROOM, time, "fixture-source", same);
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
                id("2026-01-09T11:40#2", same),
                id("11:40#2", same),
                id("2026-01-09T11:40", same),
                id("11:40", same),
                id("2026-01-09T09:00", "early"),
                id("09:00", "early"),
            ],
        );
        state
            .high_water
            .insert(ROOM.into(), "2026-01-09T11:40:00+09:00".into());
        let filed = [
            at("2026-01-09", "09:00", "early"),
            at("2026-01-09", "11:40", same),
            at("2026-01-09", "11:40", same),
        ];
        assert!(read(&filed, &state).0.is_empty());
        let mut next = filed.to_vec();
        next.push(at("2026-01-09", "11:40", same));
        next.push(at("2026-01-10", "11:40", same));
        let (events, gap) = read(&next, &state);
        assert!(!gap);
        let filed: Vec<_> = events.iter().map(|e| (e.day.as_str(), &e.hash)).collect();
        assert_eq!(
            filed,
            [
                ("2026-01-09", &new("11:40#3")),
                ("2026-01-10", &new("11:40")),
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
        } = normalize(
            ROOM,
            "alpha",
            NOW,
            &[old.clone(), oldest],
            &mut state,
            None,
            &none,
        )
        .unwrap();
        assert!(events.is_empty());
        assert_eq!(suppressed.len(), 1);
        assert_eq!(state.rings[ROOM].len(), HISTORY);
        assert_eq!(state.rings[ROOM][0], initial[0].hash);
        let Scan { events: other, .. } =
            normalize("Fixture B", "beta", NOW, &[old], &mut state, None, &none).unwrap();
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
    fn refuse_future_dates() {
        let mut state = RelayState::default();
        let mut bad = row();
        bad.sent_at = "2026-01-10T11:45:03+09:00".into();
        assert!(matches!(
            normalize(ROOM, "alpha", NOW, &[bad], &mut state, None, &none),
            Err(Error::Invalid)
        ));
    }
}
