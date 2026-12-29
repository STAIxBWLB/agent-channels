//! Redacted health is independent of what a local snapshot can replay.
use super::{Error, KakaoBus, Result, optional};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default, Serialize)]
pub struct Health {
    pub heartbeat: &'static str,
    pub heartbeat_age_seconds: Option<i64>,
    pub collection_age_seconds: Option<i64>,
    pub schedule_due: Option<bool>,
    pub paused: Option<bool>,
    pub ready: Option<bool>,
    pub failed_rooms: usize,
    pub truncated: usize,
    pub rooms: &'static str,
    pub missing: usize,
    pub ambiguous: usize,
    pub unregistered: usize,
    pub selected: usize,
}

fn heartbeat(bus: &KakaoBus, health: &mut Health) -> Result<()> {
    let Some(bytes) = optional(&bus.root.join("bus/status/relay.json"))? else {
        return Ok(());
    };
    health.heartbeat = "invalid";
    let Ok(status) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(());
    };
    let age = |key: &str| {
        let at = DateTime::parse_from_rfc3339(status.get(key)?.as_str()?).ok()?;
        (at <= bus.now).then(|| (bus.now - at).num_seconds())
    };
    health.heartbeat_age_seconds = age("heartbeat_at");
    health.collection_age_seconds = age("last_cycle_finished");
    health.heartbeat = match health.heartbeat_age_seconds {
        // Paused before its first read. Only an explicit null says so.
        None if status["state"] == "paused"
            && status.get("heartbeat_at").is_some_and(Value::is_null) =>
        {
            "never"
        }
        None => "invalid",
        // Three independent one-minute heartbeats, even on a daily schedule.
        Some(age) if age > 180 => "stale",
        Some(_) => "fresh",
    };
    health.paused = match status["state"].as_str() {
        Some("paused") => Some(true),
        Some("running") => Some(false),
        _ => None,
    };
    health.ready = status["kakao"]["ready"].as_bool();
    health.schedule_due = status["schedule_due"]
        .as_bool()
        .or_else(|| status["schedule"]["due"].as_bool());
    let rooms = status["rooms"].as_array().into_iter().flatten();
    health.failed_rooms = status["rooms_failing"].as_array().map_or_else(
        || rooms.clone().filter(|r| r["error"].is_string()).count(),
        Vec::len,
    );
    health.truncated = status["truncated_last_cycle"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or_else(|| rooms.filter(|r| r["truncated"] == true).count());
    Ok(())
}

#[derive(Deserialize)]
struct Rooms {
    rooms: Vec<Room>,
}

#[derive(Deserialize)]
struct Room {
    name: String,
    slug: String,
    chat_id: Option<String>,
    priority: Option<String>,
    #[serde(default)]
    managed: bool,
    #[serde(default)]
    ambiguous: bool,
    // Ignore relay-only flags, but require named fields, not positional rows.
    #[serde(flatten)]
    _extra: BTreeMap<String, serde::de::IgnoredAny>,
}

impl Room {
    fn id(&self) -> &str {
        self.chat_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.slug)
    }
}

pub(super) fn inspect(bus: &KakaoBus) -> Result<(Health, Vec<Value>)> {
    let mut health = Health {
        heartbeat: "missing",
        rooms: "missing",
        ..Health::default()
    };
    heartbeat(bus, &mut health)?;
    let mut registered = BTreeSet::new();
    let mut enabled = Vec::new();
    for entry in &bus.registry {
        // Use the page decoder's exact schema before reporting readiness
        // or creating the first writer lock. Relay-only room fields remain separate.
        super::compare::Entry::deserialize(entry).map_err(|_| Error::Invalid)?;
        let name = entry["name"].as_str().ok_or(Error::Invalid)?.trim();
        if name.is_empty() || !registered.insert(name) {
            return Err(Error::Invalid);
        }
        match entry.get("enabled") {
            None | Some(Value::Bool(true)) => enabled.push(name),
            Some(Value::Bool(false)) => {}
            _ => return Err(Error::Invalid),
        }
    }

    let Some(bytes) = optional(&bus.root.join("bus/rooms/rooms.json"))? else {
        return Ok((health, vec![]));
    };
    health.rooms = "invalid";
    let Ok(Rooms { rooms }) = serde_json::from_slice::<Rooms>(&bytes) else {
        return Ok((health, vec![]));
    };
    if bytes.trim_ascii_start().first() != Some(&b'{') {
        return Ok((health, vec![]));
    }

    // Include unmanaged rooms in collision checks. A slug names the same
    // message directory regardless of either room's management settings.
    let mut managed = BTreeMap::new();
    let (mut names, mut slugs, mut ids) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    for room in &rooms {
        let name = room.name.trim();
        if name.is_empty()
            || room.slug.is_empty()
            || !room
                .slug
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            || room.id().trim() != room.id()
        {
            return Ok((health, vec![]));
        }
        *names.entry(name).or_insert(0) += 1;
        *slugs.entry(&room.slug).or_insert(0) += 1;
        *ids.entry(room.id()).or_insert(0) += 1;
        if room.managed {
            managed.insert(name, room);
        }
    }
    health.rooms = "ok";
    health.unregistered = managed
        .keys()
        .filter(|name| !registered.contains(**name))
        .count();
    let mut projected = Vec::new();
    for name in enabled {
        let Some(room) = managed.get(name) else {
            health.missing += 1;
            continue;
        };
        if room.ambiguous || names[name] > 1 || slugs[&room.slug] > 1 || ids[room.id()] > 1 {
            health.ambiguous += 1;
            // The comparison reader requires a non-empty slug even for an
            // excluded room. Never forward a colliding path or identity.
            projected.push(json!({"name":name,"slug":"ambiguous","managed":true,"ambiguous":true}));
        } else {
            health.selected += 1;
            projected.push(json!({"name":name, "slug":room.slug,"chat_id":room.chat_id,
                "priority":room.priority, "managed":true,"ambiguous":false}));
        }
    }
    Ok((health, projected))
}
