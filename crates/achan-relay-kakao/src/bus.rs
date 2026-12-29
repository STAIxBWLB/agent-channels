//! A single synthetic observation exercises the on-disk handoff. This
//! publisher only seeds an empty fixture or completes the same recording.
use crate::{Driver, Error, Result, Session, Target, storage::empty};
use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Deserialize, Serialize)]
struct Room {
    name: String,
    chat_id: String,
    slug: String,
    managed: bool,
    send_allowed: bool,
    priority: String,
    #[serde(flatten, skip_serializing)]
    extra: BTreeMap<String, serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct Attachment {
    name: String,
    size_bytes: u64,
    sha256: String,
    #[serde(flatten)]
    extra: BTreeMap<String, serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    schema: String,
    room: Room,
    sender: String,
    text: String,
    sent_at: String,
    captured_at: String,
    heartbeat_at: String,
    file: Attachment,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RelayState {
    pub rings: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub high_water: BTreeMap<String, String>,
    #[serde(default)]
    pub retry: BTreeMap<String, Vec<String>>,
}

pub(crate) fn timestamp(s: &str) -> Result<DateTime<FixedOffset>> {
    let at = DateTime::parse_from_rfc3339(s).map_err(|_| Error::Invalid)?;
    if at.offset().local_minus_utc() != 9 * 3600 || at.to_rfc3339() != s {
        return Err(Error::Invalid);
    }
    Ok(at)
}

pub(crate) fn valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 64
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl Snapshot {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > 16 * 1024 || !bytes.trim_ascii_start().starts_with(b"{") {
            return Err(Error::Invalid);
        }
        let data: Self = serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
        let room = &data.room;
        let file = &data.file;
        if data.schema != "achan-relay-snapshot/v1"
            || !room.extra.is_empty()
            || !file.extra.is_empty()
            || !room.managed
            || room.name.is_empty()
            || room.chat_id.is_empty()
            || room.name.trim() != room.name
            || room.chat_id.trim() != room.chat_id
            || !valid_slug(&room.slug)
            || file.name.is_empty()
            || file.name.starts_with('.')
            || file.name.ends_with('.')
            || file.name.trim() != file.name
            || file.name.contains(['/', '\\', ':'])
            || file.name.contains(char::is_control)
            || file.name.eq_ignore_ascii_case("verified.json")
            || file.sha256.len() != 64
            || !file
                .sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || timestamp(&data.sent_at)? > timestamp(&data.captured_at)?
            || timestamp(&data.captured_at)? > timestamp(&data.heartbeat_at)?
        {
            return Err(Error::Invalid);
        }
        Ok(data)
    }
}

impl Session {
    fn missing(&self, path: &Path, bytes: &[u8]) -> Result<bool> {
        match self.output(path)? {
            None => Ok(true),
            Some(stored) if stored == bytes => Ok(false),
            Some(_) => Err(Error::Conflict),
        }
    }

    /// Publish a fixture once. A replay accepts only the same bytes.
    pub fn publish(
        &mut self,
        target: &Target,
        driver: &mut impl Driver,
        data: &Snapshot,
        clock: &mut impl crate::Clock,
    ) -> Result<()> {
        self.verify_binding()?;
        self.recorded()?;
        self.opened()?.replays()?;
        let room = &data.room;
        if room.name != target.title || room.chat_id != target.id {
            return Err(Error::Driver);
        }
        let observation = driver.observe(target)?;
        let mut previous = target.now_ms;
        let mut recheck = || {
            let now = clock.now_ms()?;
            if now < previous {
                return Err(Error::Clock);
            }
            observation.verify_at(target, now)?;
            previous = now;
            // The driver and the clock run in between, so the settings can be
            // others by now.
            self.opened()?.replays()
        };
        recheck()?;
        self.verify_binding()?;

        let sent = timestamp(&data.sent_at)?;
        let time = sent.format("%H:%M").to_string();
        let hash = crate::messages::message_hash(&room.name, &time, &data.sender, &data.text);
        let id = format!("sha256:{hash}");
        let name = format!("{}-{}.json", sent.format("%H%M%S"), &hash[..8]);
        let envelope = json!({
            "schema":"kakao-msg/v1", "provider":"kakao", "kind":"message",
            "message":{"id":id,"chat":room.name,"room_slug":room.slug,"sender":data.sender,
                "is_me":data.sender == "(me)","text":data.text,"sent_at":data.sent_at,
                "sent_at_estimated":false,"captured_at":data.captured_at,"engine":"maru-kakao-driver",
                "attachments":[{"type":"file","name":data.file.name,"path":null}]}
        });
        let capture = json!({
            "schema":"kakao-file/v1","room_slug":room.slug,"chat":room.name,
            "message_id":id,"sender":data.sender,"time_raw":time,"name":data.file.name,
            "size_bytes":data.file.size_bytes,"sha256":data.file.sha256,
            "saved_path":null,"captured_at":data.captured_at,"adopted":false
        });
        let rooms = json!({"updated_at":data.captured_at,"rooms":[room]});
        let health = json!({
            "state":"running","heartbeat_at":data.heartbeat_at,"last_cycle_finished":data.captured_at,
            "schedule_due":false,"kakao":{"ready":true},"send_enabled":false,
            "rooms_failing":[],"truncated_last_cycle":0,
            "rooms":[{"chat":room.name,"slug":room.slug,"read":1,"new":1,"files":1,"truncated":false}]
        });
        let state = RelayState {
            rings: BTreeMap::from([(room.name.clone(), vec![hash])]),
            high_water: BTreeMap::from([(room.name.clone(), data.sent_at.clone())]),
            retry: BTreeMap::new(),
        };
        let message = self
            .bus()
            .join("messages")
            .join(&room.slug)
            .join(sent.format("%Y-%m-%d").to_string())
            .join(name);
        let files = [
            (self.bus().join("rooms/rooms.json"), rooms),
            (message, envelope),
            (self.bus().join("media/captured.jsonl"), capture),
            (self.local().join("dedupe.json"), json!(state)),
            (self.bus().join("status/relay.json"), health),
        ];
        // Commit a local intent before the first bus write. Even if a crash
        // leaves only the room and envelope, a different recording cannot
        // appear as a second message while completing the partial snapshot.
        let mut intent = Sha256::new();
        let mut pending = Vec::<(PathBuf, Vec<u8>)>::new();
        for (path, value) in files {
            let bytes = format!("{value}\n").into_bytes();
            intent.update(&bytes);
            if self.missing(&path, &bytes)? {
                pending.push((path, bytes));
            }
        }
        let pin = self.local().join("snapshot.sha256");
        let digest = format!("{:x}\n", intent.finalize()).into_bytes();
        if self.missing(&pin, &digest)? {
            if !empty(&self.opened()?.bus)? {
                return Err(Error::Conflict);
            }
            pending.insert(0, (pin, digest));
        }
        for (path, bytes) in pending {
            self.put(&path, &bytes, true, &mut recheck)?;
        }
        Ok(())
    }
}
