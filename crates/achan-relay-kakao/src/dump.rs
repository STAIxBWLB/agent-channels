//! Offline conversion of a synthetic Accessibility transcript. The observation
//! and the expected target are independent of the dump. No helper I/O here.
use crate::{
    Error, Observation, RelayState, Result, Target,
    cycle::time,
    driver::MAX_AGE_MS,
    messages::{self, Row, parse_clock},
    storage::Object,
};
use chrono::{DateTime, Datelike, NaiveDate, NaiveTime};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

pub use crate::messages::{Event, Scan, Stored};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Dump {
    chat: String,
    window_id: u64,
    scan_id: u64,
    fetched_at: String,
    ready: bool,
    first_minute_complete: Option<bool>,
    transcript: Object<Frame>,
    rows: Vec<Object<Line>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
    index: Option<usize>,
    frame: Option<Object<Frame>>,
    items: Vec<Object<Item>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    role: String,
    file_field: Option<String>,
    value: Option<String>,
    title: Option<String>,
    description: Option<String>,
    help: Option<String>,
    frame: Option<Object<Frame>>,
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Frame {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Frame {
    fn valid(self) -> bool {
        self.w > 0. && self.h > 0. && (self.x + self.w).is_finite() && (self.y + self.h).is_finite()
    }
}

impl Item {
    fn text(&self) -> &str {
        [&self.value, &self.title, &self.description]
            .into_iter()
            .flatten()
            .find(|s| !s.trim().is_empty())
            .map_or("", String::as_str)
    }

    /// Empty text and frames without a size are filled in while a row appears.
    fn drawn(&self) -> bool {
        let text = match (&self.file_field, self.role.as_str()) {
            (Some(_), _) => self.value.as_deref().unwrap_or(""),
            (None, "AXTextArea" | "AXStaticText") => self.text(),
            _ => "-",
        };
        !text.trim().is_empty() && self.frame.is_none_or(|Object(f)| f.valid())
    }

    fn below(&self, area: Frame) -> bool {
        self.frame.is_some_and(|Object(b)| {
            (30.0..=40.0).contains(&b.h)
                && (b.y - area.y - area.h).abs() <= 2.
                && b.x <= area.x
                && b.x + b.w >= area.x + area.w
        })
    }
}

struct Bubble<'a> {
    author: Option<&'a str>,
    own: Option<bool>,
    body: &'a str,
    file: bool,
    preview: bool,
    clock: Option<(&'a str, NaiveTime)>,
    day: Option<NaiveDate>,
}

fn label(text: &str) -> &str {
    let text = text.trim();
    if let Some((count, rest)) = text.split_once('\n')
        && count.parse::<u32>().is_ok()
        && parse_clock(rest).is_some()
    {
        return rest.trim();
    }
    text
}

fn date(text: &str) -> Option<NaiveDate> {
    // Chrono accepts a one-digit %Y. Select the layout first so 1/10/26
    // cannot mean October 26 of year 1 and hide messages below the watermark.
    let text = text.trim();
    if text.split(['-', '.', '/']).next()?.len() == 4 {
        return ["%Y-%m-%d", "%Y. %m. %d.", "%Y/%m/%d"]
            .iter()
            .find_map(|fmt| NaiveDate::parse_from_str(text, fmt).ok())
            .filter(|d| d.year() >= 2000);
    }
    let mut parts = text.split('/');
    let month = parts.next()?;
    let day = parts.next()?;
    let year = parts.next()?;
    if parts.next().is_some()
        || month.len() > 2
        || day.len() > 2
        || ![month, day, year]
            .iter()
            .all(|s| s.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let value = year.parse::<i32>().ok()?;
    let year = match year.len() {
        2 => 2000 + value,
        4 if value >= 2000 => value,
        _ => return None,
    };
    NaiveDate::from_ymd_opt(year, month.parse().ok()?, day.parse().ok()?)
}

impl Line {
    fn bubble(&self, transcript: Frame) -> Result<Bubble<'_>> {
        let mut body = None;
        let mut author = None;
        let mut clock = None;
        let mut stamp = None;
        let mut day = None;
        let file = self.items.iter().any(|Object(item)| {
            item.role == "AXButton"
                && [&item.title, &item.description, &item.value]
                    .into_iter()
                    .flatten()
                    .any(|text| {
                        matches!(
                            text.trim(),
                            "Save" | "Save As" | "저장" | "다른 이름으로 저장"
                        )
                    })
        });
        for Object(item) in &self.items {
            // The synthetic fixture supplies field identity, not label order or spelling.
            if let Some(field) = item.file_field.as_deref() {
                if !file || item.role != "AXStaticText" {
                    return Err(Error::StaleDump);
                }
                // An absent value cannot borrow a title or description.
                let value = item
                    .value
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or(Error::StaleDump)?;
                match field {
                    "filename" if body.is_none() => body = Some(item),
                    "sender" if author.is_none() => author = Some(value.trim()),
                    "metadata" => {}
                    _ => return Err(Error::StaleDump),
                }
                continue;
            }
            let text = label(item.text());
            match item.role.as_str() {
                "AXTextArea" if !file && !text.is_empty() && body.is_none() => body = Some(item),
                "AXStaticText" if !text.is_empty() => {
                    if let Some(t) = parse_clock(text) {
                        // In the synthetic text layout the sender precedes the
                        // body and the clock follows it. A name can read "10:10".
                        if (!file && body.is_none()) || clock.replace((text, t)).is_some() {
                            return Err(Error::StaleDump);
                        }
                        stamp = item.frame.map(|f| f.0);
                        day = item
                            .help
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .map(|s| date(s).ok_or(Error::StaleDump))
                            .transpose()?;
                    } else if file
                        || body.is_some()
                        || author.is_some()
                        || text.parse::<u32>().is_ok()
                        || matches!(text, "Edited" | "수정됨")
                    {
                        // A standalone count or edit label could be a display name.
                        // Never let it disappear into a different sender's run.
                        return Err(Error::StaleDump);
                    } else {
                        author = Some(item.text().trim());
                    }
                }
                "AXButton" | "AXImage" | "AXLink" => {}
                _ => return Err(Error::StaleDump),
            }
        }
        let item = body.ok_or(Error::StaleDump)?;
        // One label can name every bubble below it, so its length is bounded
        // like the name of a room.
        if author.is_some_and(|name| {
            name.len() > 256 || matches!(messages::canonical(name).as_str(), "(me)" | "(unknown)")
        }) {
            return Err(Error::StaleDump);
        }
        let own = item.frame.and_then(|Object(area)| {
            if let Some(t) = stamp {
                if t.x + t.w <= area.x {
                    return Some(true);
                }
                if t.x >= area.x + area.w {
                    return Some(false);
                }
            }
            let center = (area.x + area.w / 2. - transcript.x) / transcript.w;
            // A centered notice cannot borrow a sender or a clock from
            // adjacent bubbles. Require a clear side for an unnamed row.
            if center < 0.44 {
                Some(false)
            } else if center >= 0.62 {
                Some(true)
            } else {
                None
            }
        });
        // An incoming file needs a distinct sender. Only the outgoing
        // side can omit that label.
        if (own == Some(true) && author.is_some())
            || (own.is_none() && author.is_none())
            || (file && author.is_none() && own != Some(true))
        {
            return Err(Error::StaleDump);
        }
        // A sender label identifies an incoming bubble even when its width
        // makes the center inconclusive. Explicit contradictions failed above.
        let own = own.or(author.map(|_| false));
        // An ellipsis alone can be literal. With an unlabeled control it
        // is safe to classify only a single, fully drawn expansion button.
        let mut preview = false;
        if !file {
            // AXButton values can describe state. The title and description
            // identify a labeled control independently of that value.
            for Object(button) in self.items.iter().filter(|Object(b)| b.role == "AXButton") {
                let below = item.frame.is_some_and(|Object(area)| button.below(area));
                let labeled = [&button.title, &button.description]
                    .into_iter()
                    .flatten()
                    .any(|s| !s.trim().is_empty());
                if labeled && !below {
                    continue;
                }
                if labeled || !below || preview || !item.text().trim_end().ends_with('…') {
                    return Err(Error::StaleDump);
                }
                preview = true;
            }
        }
        Ok(Bubble {
            author,
            own,
            body: item.text(),
            file,
            preview,
            clock,
            day,
        })
    }
}

impl Dump {
    /// Whether the whole table was on screen.
    fn drawn(&self) -> bool {
        let line = |(i, Object(line)): (usize, &Object<Line>)| {
            line.frame.is_some_and(|Object(f)| f.valid())
                && line.index.is_some_and(|n| i == 0 || self.rows[i - 1].0.index == n.checked_sub(1))
                // Only the viewport-sized aggregate may be childless. An
                // empty last bubble can hide new work even after a known ID.
                && (!line.items.is_empty()
                    || i + 1 == self.rows.len() && line.frame == Some(self.transcript))
                && line.items.iter().all(|Object(item)| item.drawn())
        };
        self.ready
            && self.transcript.0.valid()
            && self.rows.len() >= 2
            && self.rows.iter().enumerate().all(line)
    }

    fn rows(&self, captured: &str) -> Result<Vec<Row>> {
        let at = crate::bus::timestamp(captured)?;
        if !self.drawn() {
            return Err(Error::StaleDump);
        }
        let mut bubbles = Vec::new();
        // Only the aggregate at the end has no items.
        for Object(line) in self.rows.iter().filter(|line| !line.0.items.is_empty()) {
            if line.items.len() > 64 {
                return Err(Error::StaleDump);
            }
            bubbles.push(line.bubble(self.transcript.0)?);
        }
        if bubbles.is_empty() || bubbles.len() > messages::WINDOW {
            return Err(Error::StaleDump);
        }
        // The clock label can be on the last bubble of a run. Do not carry
        // it across a side change or a new sender.
        for i in (1..bubbles.len()).rev() {
            let (above, below) = bubbles.split_at_mut(i);
            let (prev, next) = (&mut above[i - 1], &below[0]);
            if prev.clock.is_none()
                && prev.own.is_some()
                && prev.own == next.own
                && next.author.is_none()
            {
                prev.clock = next.clock;
                prev.day = next.day;
            }
        }
        // Work backwards from the capture so a run straddling midnight
        // stays ordered. A tooltip supplies an exact day.
        let mut until = at.naive_local();
        let mut times = Vec::with_capacity(bubbles.len());
        for b in bubbles.iter().rev() {
            let (_, clock) = b.clock.ok_or(Error::StaleDump)?;
            let mut day = b.day.unwrap_or(until.date());
            if b.day.is_none() {
                // The screen can roll into the next minute while being read,
                // including from 23:59 to 00:00. Check forward distance on
                // the clock before assigning a day to the newest bubble.
                let ahead = (clock - until.time()).num_seconds().rem_euclid(86_400);
                if times.is_empty() && (1..=60).contains(&ahead) {
                    return Err(Error::StaleDump);
                }
                if clock > until.time() {
                    day = day.pred_opt().ok_or(Error::Clock)?;
                }
            }
            if day.and_time(clock) > until {
                return Err(Error::StaleDump);
            }
            until = day.and_time(clock);
            times.push((day, clock));
        }
        let mut rows = Vec::new();
        let mut anchor = None;
        for (b, (day, clock)) in bubbles.into_iter().zip(times.into_iter().rev()) {
            let (raw, _) = b.clock.ok_or(Error::StaleDump)?;
            let sender = b.author.unwrap_or_else(|| match b.own {
                Some(true) => "(me)",
                Some(false) => anchor
                    .filter(|(_, d, t)| *d == day && *t <= clock)
                    .map_or("(unknown)", |(name, _, _)| name),
                None => "(unknown)",
            });
            anchor = (b.own == Some(false)).then_some((sender, day, clock));
            rows.push(Row {
                sender: sender.into(),
                text: b.body.into(),
                sent_at: format!("{day}T{clock}+09:00"),
                sent_at_estimated: b.day.is_none(),
                time_raw: Some(raw.into()),
                preview: b.preview,
                expanded: None,
                file_name: b.file.then(|| b.body.to_owned()),
            });
        }
        Ok(rows)
    }
}

/// Convert a bounded synthetic read against an independently checked selection.
/// Pass a working copy of the cycle history and the committed filing dates
/// indexed by room and message ID. Never include planned writes in filed_days.
pub fn scan(
    target: &Target,
    observation: &Observation,
    slug: &str,
    bytes: &[u8],
    state: &mut RelayState,
    filed_days: &BTreeMap<String, BTreeMap<String, String>>,
    stored: &Stored,
) -> Result<Scan> {
    observation.verify_at(target, target.now_ms)?;
    Ok(convert(target, slug, bytes, state, filed_days, stored)?.1)
}

/// Whether an item has no place on the screen. The place can be what tells
/// whose a row is, so a view that converts without it may be too early.
pub(crate) fn unplaced(bytes: &[u8]) -> bool {
    serde_json::from_slice::<Dump>(bytes).is_ok_and(|dump| {
        let mut items = dump.rows.iter().flat_map(|Object(line)| &line.items);
        items.any(|Object(item)| item.frame.is_none())
    })
}

/// Why no other read can help: this is another room, window or read, or a view
/// from the future. A row that is still being drawn must not hide that, so
/// this looks at nothing else, and what it cannot read is not known to differ.
pub(crate) fn foreign(target: &Target, bytes: &[u8]) -> Option<Error> {
    let dump: Value = serde_json::from_slice(bytes).ok()?;
    let id = |key: &str, id: u64| dump[key].as_u64().is_some_and(|found| found != id);
    if dump["chat"]
        .as_str()
        .is_some_and(|chat| chat != target.title)
        || id("window_id", target.window_id)
        || id("scan_id", target.scan_id)
    {
        return Some(Error::Selection);
    }
    let taken = DateTime::parse_from_rfc3339(dump["fetched_at"].as_str()?).ok()?;
    let now = i64::try_from(target.now_ms).ok()?;
    (taken.timestamp_millis() > now).then_some(Error::Clock)
}

/// Convert a bounded read of a target that the caller already checked. The
/// time is when the helper made the dump.
pub(crate) fn convert(
    target: &Target,
    slug: &str,
    bytes: &[u8],
    state: &mut RelayState,
    filed_days: &BTreeMap<String, BTreeMap<String, String>>,
    stored: &Stored,
) -> Result<(u64, Scan)> {
    if !crate::bus::valid_slug(slug) {
        return Err(Error::Registry);
    }
    if bytes.len() > 1024 * 1024 || !bytes.trim_ascii_start().starts_with(b"{") {
        return Err(Error::Invalid);
    }
    let dump: Dump = serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
    if dump.chat != target.title
        || dump.window_id != target.window_id
        || dump.scan_id != target.scan_id
    {
        return Err(Error::Selection);
    }
    let ms: u64 = DateTime::parse_from_rfc3339(&dump.fetched_at)
        .map_err(|_| Error::Clock)?
        .timestamp_millis()
        .try_into()
        .map_err(|_| Error::Clock)?;
    if target.now_ms.checked_sub(ms).ok_or(Error::Clock)? > MAX_AGE_MS {
        return Err(Error::Expired);
    }
    let captured = time(ms)?;
    let rows = dump.rows(&captured)?;
    // An outstanding retry is prior work, but only a filed message can
    // establish continuity, even if the retry is still on screen.
    let dates = filed_days.get(&dump.chat);
    let prior = dates.is_some_and(|days| !days.is_empty())
        || state.high_water.contains_key(&dump.chat)
        || [&state.rings, &state.retry]
            .iter()
            .any(|history| history.get(&dump.chat).is_some_and(|ids| !ids.is_empty()));
    let mut scan = messages::normalize(&dump.chat, slug, &captured, &rows, state, dates, stored)?;
    // A clipped first minute can renumber a repeat as occurrence one,
    // even with an otherwise exact match for the filed ID and day.
    // A sender can also be outside a complete minute. Preserve the possible
    // duplicate under its unknown sender, but never certify that view.
    scan.gap |= prior
        && (dump.first_minute_complete != Some(true)
            || rows.iter().any(|row| row.sender == "(unknown)")
            || !scan.history_confirmed);
    for event in scan.events.iter_mut().chain(&mut scan.suppressed) {
        let msg = &mut event.envelope["message"];
        if msg["text_truncated"] == true {
            msg["expanded"] = false.into();
        }
    }
    Ok((ms, scan))
}

#[cfg(test)]
#[path = "../tests/dump.rs"]
mod tests;
