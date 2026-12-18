//! Pure transformations of one authorized, recorded source. Caller owns
//! pagination and completeness. Display names never establish owner identity.
use super::{Error, Result, Source};
use chrono::{DateTime, FixedOffset, SecondsFormat};
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(PartialEq, Eq, Clone, Copy)]
enum Kind {
    Telegram,
    Chat,
    Channel,
}

fn kind(s: &Source) -> Result<Kind> {
    match (
        s.provider.as_str(),
        s.channel.as_str(),
        s.operation.as_str(),
    ) {
        ("telegram", "telegram", "message.scan" | "session.read" | "export.import")
            if s.team.is_none() =>
        {
            Ok(Kind::Telegram)
        }
        ("mso", "mso", "teams.chat.read") if s.team.is_none() => Ok(Kind::Chat),
        ("mso", "mso", "teams.channel.read")
            if s.team.as_deref().is_some_and(|id| {
                !id.is_empty() && id != "." && id != ".." && sanitize(id) == id
            }) =>
        {
            Ok(Kind::Channel)
        }
        _ => Err(Error::Invalid),
    }
}

pub(super) fn validate(s: &Source) -> Result<()> {
    // Refuse an invalid surface or an unusable legacy filename before
    // starting the helper, including on empty pages.
    let length = match kind(s)? {
        Kind::Telegram => return Ok(()),
        Kind::Chat => s.resource.len() + ".messages.json".len(),
        Kind::Channel => {
            s.team.as_ref().ok_or(Error::Invalid)?.len()
                + s.resource.len().min(40)
                + "__.msgs.json".len()
        }
    };
    if length > 255 {
        return Err(Error::Unsafe);
    }
    Ok(())
}

fn required(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|v| !v.trim().is_empty())
        .ok_or(Error::Invalid)
}

fn text(v: &Value) -> Result<&str> {
    match v {
        Value::Null => Ok(""),
        Value::String(s) => Ok(s),
        _ => Err(Error::Invalid),
    }
}

fn time(value: &str) -> Result<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(value).map_err(|_| Error::Invalid)
}

fn message_date<'a>(s: &Source, kind: Kind, row: &'a Value) -> Result<Option<&'a str>> {
    let channel = &row["channelIdentity"];
    match kind {
        Kind::Telegram => return Ok(Some(required(&row["date"])?)),
        Kind::Chat if row["chatId"] == s.resource && channel.is_null() => {}
        Kind::Channel
            if row["chatId"].is_null()
                && channel["channelId"] == s.resource
                && required(&channel["teamId"])? == s.team.as_deref().ok_or(Error::Invalid)? => {}
        _ => return Err(Error::Invalid),
    }
    if required(&row["messageType"])? != "message" || !row["eventDetail"].is_null() {
        return Ok(None);
    }
    Ok(Some(required(&row["createdDateTime"])?))
}

// Only an eligible reply can admit its root from an earlier day. Scan the
// whole source first because a page boundary can separate the two rows.
pub(super) fn channel_roots(
    s: &Source,
    rows: &[Value],
    start: &str,
    now: &str,
) -> Result<BTreeSet<String>> {
    let mut roots = BTreeSet::new();
    if s.operation != "teams.channel.read" {
        return Ok(roots);
    }
    let kind = kind(s)?;
    let window = time(start)?..=time(now)?;
    for row in rows {
        if !row["replyToId"].is_null()
            && let Some(date) = message_date(s, kind, row)?
            && window.contains(&time(date)?)
        {
            roots.insert(required(&row["replyToId"])?.to_owned());
        }
    }
    Ok(roots)
}

fn required_root(kind: Kind, row: &Value, reply_key: &str, roots: &BTreeSet<String>) -> bool {
    kind == Kind::Channel
        && row[reply_key].is_null()
        && row["id"].as_str().is_some_and(|id| roots.contains(id))
}

pub(super) fn normalize(
    s: &Source,
    row: &Value,
    start: &str,
    now: &str,
    roots: &BTreeSet<String>,
) -> Result<Option<Value>> {
    let kind = kind(s)?;
    let Some(date) = message_date(s, kind, row)? else {
        return Ok(None);
    };
    let sent = time(date)?;
    let end = time(now)?;
    if sent > end || (sent < time(start)? && !required_root(kind, row, "replyToId", roots)) {
        return Ok(None);
    }
    if kind == Kind::Telegram {
        let sent = sent.with_timezone(end.offset());
        let format = if sent.timestamp_subsec_micros() == 0 {
            SecondsFormat::Secs
        } else {
            SecondsFormat::Micros
        };
        telegram(s, row, &sent.to_rfc3339_opts(format, false), now)
    } else {
        Ok(Some(teams(s, row, date)?))
    }
}

fn telegram(s: &Source, row: &Value, sent: &str, now: &str) -> Result<Option<Value>> {
    // The helper's string chat identifier may be negative. Never split a
    // composite ID and silently substitute the configured chat.
    let chat = s.resource.parse::<i64>().map_err(|_| Error::Invalid)?;
    let id = required(&row["id"])?;
    let suffix = id.strip_prefix(&format!("{chat}:")).ok_or(Error::Invalid)?;
    let native = suffix.parse::<i64>().map_err(|_| Error::Invalid)?;
    if chat == 0
        || chat.to_string() != s.resource
        || native <= 0
        || native.to_string() != suffix
        || (row["chatId"] != s.resource && row["chatId"].as_i64() != Some(chat))
    {
        return Err(Error::Invalid);
    }
    let mut body = row["text"].as_str().ok_or(Error::Invalid)?;
    let mut attachments = Vec::new();
    let media = &row["media"];
    if !media.is_null() {
        let kind = required(&media["type"])?;
        if !media["name"].is_null() {
            let name = required(&media["name"])?;
            if name.starts_with('.')
                || name.contains(['/', '\\', ':'])
                || name.contains(char::is_control)
            {
                return Err(Error::Invalid);
            }
        }
        attachments.push(json!({"type":kind,"name":media["name"],"path":null}));
        if body.is_empty() {
            body = "[미디어]";
        }
    }
    if body.is_empty() {
        return Ok(None);
    }
    let title = text(&row["chatTitle"])?;
    let mut message = json!({
        "id":id,"chat":if title.is_empty() { &s.name } else { title },
        "room_slug":s.slug,"chat_id":chat,"sender":text(&row["sender"])?,
        "is_me":false,"text":body,"sent_at":sent,"captured_at":now,
        "engine":"telethon","attachments":attachments
    });
    if !row["replyToId"].is_null() {
        let parent = row["replyToId"]
            .as_i64()
            .filter(|p| *p > 0 && *p != native)
            .ok_or(Error::Invalid)?;
        message["reply_to"] = json!(format!("{chat}:{parent}"));
    }
    Ok(Some(
        json!({"schema":"telegram-msg/v1","provider":"telegram","kind":"message","message":message}),
    ))
}

fn teams(s: &Source, row: &Value, date: &str) -> Result<Value> {
    let id = required(&row["id"])?;
    if !row["replyToId"].is_null() && required(&row["replyToId"])? == id {
        return Err(Error::Invalid);
    }
    let user = &row["from"]["user"];
    let mut sender = text(&user["displayName"])?.trim();
    if sender.is_empty() {
        sender = s.members.get(text(&user["id"])?).map_or("", String::as_str);
    }
    if sender.is_empty() {
        sender = text(&row["from"]["application"]["displayName"])?;
    }
    if sender.is_empty() {
        sender = "(시스템)";
    }
    let mut seen = BTreeSet::new();
    let mut attachments = Vec::new();
    if !row["attachments"].is_null() {
        for a in row["attachments"].as_array().ok_or(Error::Invalid)? {
            if !a.is_object() {
                return Err(Error::Invalid);
            }
            let url = text(&a["contentUrl"])?;
            let id = text(&a["id"])?;
            let key = [url, id]
                .into_iter()
                .find(|k| !k.is_empty())
                .map_or_else(|| a.to_string(), str::to_owned);
            if seen.insert(key) {
                attachments.push(json!({"name":a["name"],"contentType":a["contentType"],"contentUrl":a["contentUrl"]}));
            }
        }
    }
    let content = text(&row["body"]["content"])?;
    Ok(json!({"schema":"teams-msg/v1","message":{
        "id":id,"reply_to":row["replyToId"],"created_at":date,"sent_at":date,
        "captured_at":null,"sender":sender,"is_me":false,"text":html_to_text(content),
        "attachments":attachments
    }}))
}

// Match the incumbent plain text projection. No markup is executed and no
// inline image reference or attachment URL is opened.
fn html_to_text(mut html: &str) -> String {
    let mut out = String::new();
    while let Some((before, rest)) = html.split_once('<') {
        let Some((tag, after)) = rest.split_once('>') else {
            break;
        };
        out.push_str(before);
        let tag = tag.to_ascii_lowercase();
        if tag
            .strip_prefix("img")
            .is_some_and(|tail| !tail.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
        {
            out.push_str("[이미지]");
        } else if matches!(tag.as_str(), "/p" | "/div" | "/br" | "/li" | "/tr") {
            out.push('\n');
        }
        html = after;
    }
    out.push_str(html);
    let plain = out
        .replace('\\', "")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">");
    let mut result = String::new();
    for c in plain.trim().chars() {
        if c != '\n' || !result.ends_with("\n\n") {
            result.push(c);
        }
    }
    result
}

fn sanitize(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub(super) fn index(
    s: &Source,
    envelopes: &[Value],
    start: &str,
    now: &str,
    roots: &BTreeSet<String>,
) -> Result<Value> {
    let kind = kind(s)?;
    let telegram = kind == Kind::Telegram;
    let (schema, source_kind, wrapper) = if telegram {
        ("chat-index/v1", "messages", "telegram-msg/v1")
    } else {
        ("teams-index/v1", "teams", "teams-msg/v1")
    };
    let (begin, end) = (time(start)?, time(now)?);
    let mut ids = BTreeSet::new();
    let mut messages = Vec::new();
    for e in envelopes {
        let m = &e["message"];
        if e["schema"] != wrapper {
            return Err(Error::Invalid);
        }
        let sent = time(required(&m["sent_at"])?)?;
        if sent > end || (sent < begin && !required_root(kind, m, "reply_to", roots)) {
            continue;
        }
        if !ids.insert(required(&m["id"])?) {
            return Err(Error::Conflict);
        }
        if telegram {
            messages.push(json!({
                "id":m["id"],"reply_to":m["reply_to"],"sender":m["sender"],"is_me":false,
                "text":m["text"],"sent_at":m["sent_at"],"captured_at":m["captured_at"],
                "attachments":m["attachments"]
            }));
        } else {
            messages.push(m.clone());
        }
    }
    let count = messages.len();
    let mut surfaces = Vec::new();
    if count > 0 {
        surfaces.push(surface(s, kind, messages)?);
    }
    let mut result = json!({
        "schema":schema,"channel":s.channel,"source_kind":source_kind,"generated_at":now,
        "window":{"start":start,"end":now},"surface_count":surfaces.len(),
        "message_count":count,"surfaces":surfaces
    });
    if !telegram {
        let chat = usize::from(kind == Kind::Chat);
        let channel = usize::from(kind == Kind::Channel);
        let active = usize::from(count > 0);
        result["chat_stats"] = json!({
            "total":chat, "in_window":chat * active, "stale_skipped":chat * (1-active), "excluded":0
        });
        result["channel_stats"] = json!({
            "teams_joined":channel, "channels_total":channel, "channels_in_window":channel * active
        });
    }
    Ok(result)
}

fn surface(s: &Source, kind: Kind, mut messages: Vec<Value>) -> Result<Value> {
    let mut result = json!({
        "type": if kind == Kind::Channel { "channel" } else { "chat" },
        "id":s.resource,"name":s.name,"slug":s.slug,
        "priority":s.priority.as_deref().unwrap_or("medium"),"contexts":s.contexts,
        "message_count":messages.len()
    });
    if kind == Kind::Telegram {
        messages.sort_by(|a, b| {
            a["sent_at"]
                .as_str()
                .cmp(&b["sent_at"].as_str())
                .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
        });
        let last = required(&messages.last().ok_or(Error::Invalid)?["id"])?;
        result["dedupe_key"] = json!(format!("telegram:{}:{last}", s.resource));
    } else {
        let last = messages
            .iter()
            .filter_map(|m| m["id"].as_str())
            .max()
            .ok_or(Error::Invalid)?;
        result["dedupe_key"] = json!(format!("{}:{last}", s.resource));
        let stem = sanitize(&s.resource);
        if kind == Kind::Chat {
            result["topic"] = json!(s.name);
            result["chat_type"] = Value::Null;
            result["participants"] = json!(
                s.members
                    .values()
                    .filter(|v| !v.is_empty())
                    .collect::<Vec<_>>()
            );
            result["files"] = json!([
                format!("chats/{stem}.messages.json"),
                format!("chats/{stem}.members.json")
            ]);
        } else {
            // A channel reply needs a matching root from the same surface.
            // Validate after the last page so the root may arrive later.
            messages.sort_by_key(|m| !m["reply_to"].is_null());
            let roots = messages
                .iter()
                .filter(|m| m["reply_to"].is_null())
                .filter_map(|m| m["id"].as_str())
                .collect::<BTreeSet<_>>();
            for m in &messages {
                if !m["reply_to"].is_null() && !roots.contains(required(&m["reply_to"])?) {
                    return Err(Error::Incomplete);
                }
            }
            let team = s.team.as_deref().ok_or(Error::Invalid)?;
            let (team_name, channel) = s.name.split_once(" / ").unwrap_or((team, &s.name));
            result["team"] = json!(team_name);
            result["team_id"] = json!(team);
            result["channel"] = json!(channel);
            result["files"] = json!([format!("channels/{team}__{:.40}.msgs.json", stem)]);
        }
    }
    result["messages"] = Value::Array(messages);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &str = "2026-01-03T12:00:00+09:00";
    const NOW: &str = "2026-01-10T12:00:00+09:00";
    const TELEGRAM: &str = include_str!("../../../../../tests/fixtures/io/read/chat/telegram.json");
    const CHAT: &str = include_str!("../../../../../tests/fixtures/io/read/chat/teams_chat.json");
    const CHANNEL: &str =
        include_str!("../../../../../tests/fixtures/io/read/chat/teams_channel.json");

    fn fixture(data: &str) -> (Source, Value) {
        let fixture: Value = serde_json::from_str(data).unwrap();
        let source = serde_json::from_value(fixture["source"].clone()).unwrap();
        (source, fixture)
    }

    #[test]
    fn chat_matches_independent_recordings_and_active_windows() {
        for data in [TELEGRAM, CHAT, CHANNEL] {
            let (s, f) = fixture(data);
            let rows = f["rows"].as_array().unwrap();
            let roots = channel_roots(&s, rows, START, NOW).unwrap();
            let envelopes: Vec<_> = rows
                .iter()
                .map(|r| normalize(&s, r, START, NOW, &roots).unwrap().unwrap())
                .collect();
            assert_eq!(envelopes, *f["envelopes"].as_array().unwrap());
            assert_eq!(
                index(&s, &envelopes, START, NOW, &roots).unwrap(),
                f["index"]
            );
            let date = if s.provider == "telegram" {
                "date"
            } else {
                "createdDateTime"
            };
            let mut row = f["rows"][0].clone();
            for when in ["2026-01-03T02:59:59Z", "2026-01-10T03:00:01Z"] {
                row[date] = json!(when);
                assert!(
                    normalize(&s, &row, START, NOW, &BTreeSet::new())
                        .unwrap()
                        .is_none()
                );
            }
            row[date] = json!("unknown");
            assert!(normalize(&s, &row, START, NOW, &roots).is_err());
        }
    }

    #[test]
    fn telegram_operations_share_the_same_signed_identity_and_never_trust_claims() {
        let (mut s, f) = fixture(TELEGRAM);
        let roots = BTreeSet::new();
        let mut row = f["rows"][0].clone();
        row["is_me"] = json!(true);
        row["owner"] = json!(true);
        for op in ["message.scan", "session.read", "export.import"] {
            s.operation = op.to_owned();
            assert_eq!(
                normalize(&s, &row, START, NOW, &roots).unwrap().unwrap(),
                f["envelopes"][0]
            );
        }
        for id in ["4242:13", "-04242:13", "-4242:13:0", "-4242:0", "-4242:-13"] {
            row["id"] = json!(id);
            assert!(normalize(&s, &row, START, NOW, &roots).is_err());
        }
        let mut row = f["rows"][1].clone();
        row["media"]["name"] = json!("../escape");
        assert!(normalize(&s, &row, START, NOW, &roots).is_err());
    }

    #[test]
    fn teams_rejects_cross_surface_rows_and_incomplete_threads() {
        let (chat, c) = fixture(CHAT);
        let (channel, t) = fixture(CHANNEL);
        let roots = BTreeSet::new();
        assert!(normalize(&chat, &t["rows"][0], START, NOW, &roots).is_err());
        assert!(normalize(&channel, &c["rows"][0], START, NOW, &roots).is_err());
        let mut event = c["rows"][0].clone();
        event["messageType"] = json!("systemEventMessage");
        assert!(
            normalize(&chat, &event, START, NOW, &roots)
                .unwrap()
                .is_none()
        );
        let mut messages = t["envelopes"].as_array().unwrap().clone();
        assert!(matches!(
            index(&channel, &messages[1..], START, NOW, &roots),
            Err(Error::Incomplete)
        ));
        messages.reverse();
        assert_eq!(
            index(&channel, &messages, START, NOW, &roots).unwrap(),
            t["index"]
        );
        messages.push(messages[0].clone());
        assert!(matches!(
            index(&channel, &messages, START, NOW, &roots),
            Err(Error::Conflict)
        ));
    }

    #[test]
    fn only_active_channel_replies_can_retain_an_older_root() {
        let (s, f) = fixture(CHANNEL);
        let mut root = f["rows"][0].clone();
        root["createdDateTime"] = json!("2026-01-03T02:59:59Z");
        let reply = f["rows"][1].clone();
        let mut unrelated = root.clone();
        unrelated["id"] = json!("unrelated");
        let project = |rows: &[Value]| -> Result<Value> {
            let roots = channel_roots(&s, rows, START, NOW)?;
            let envelopes = rows
                .iter()
                .filter_map(|r| normalize(&s, r, START, NOW, &roots).transpose())
                .collect::<Result<Vec<_>>>()?;
            index(&s, &envelopes, START, NOW, &roots)
        };
        let result = project(&[reply.clone(), unrelated, root.clone()]).unwrap();
        assert_eq!(result["message_count"], 2);
        let first = &result["surfaces"][0]["messages"][0];
        assert_eq!(first["id"], reply["replyToId"]);
        assert_eq!(first["sent_at"], root["createdDateTime"]);

        for (field, value) in [
            ("messageType", json!("systemEventMessage")),
            ("eventDetail", json!({})),
            ("createdDateTime", json!("2026-01-10T03:00:01Z")),
        ] {
            let mut excluded = reply.clone();
            excluded[field] = value.clone();
            assert_eq!(
                project(&[excluded, root.clone()]).unwrap()["message_count"],
                0
            );
            let mut excluded = root.clone();
            excluded[field] = value;
            assert_eq!(project(&[reply.clone(), excluded]), Err(Error::Incomplete));
        }
        let mut old_reply = reply.clone();
        old_reply["createdDateTime"] = root["createdDateTime"].clone();
        assert_eq!(
            project(&[old_reply, root.clone()]).unwrap()["message_count"],
            0
        );
        let mut nested = root.clone();
        nested["replyToId"] = json!("another");
        assert_eq!(project(&[reply.clone(), nested]), Err(Error::Incomplete));
        root["channelIdentity"]["channelId"] = json!("other");
        assert_eq!(project(&[reply, root]), Err(Error::Invalid));
    }
}
