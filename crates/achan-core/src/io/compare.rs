//! Replay a recorded page without loading a workspace, credentials or provider.
//! The index, native receipts and cursor belong to one atomic checkpoint.
use crate::workspace::check_path;
use chrono::{DateTime, Days, SecondsFormat};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{ErrorKind, Read, Write},
    path::{Component, Path},
};
use tempfile::NamedTempFile;

const MARKER: &str = ".achan-compare";
const STATE: &str = ".achan-compare-state.json";
const VERSION: &str = "achan-compare/v1";
pub(super) const LIMIT: u64 = 8 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedPage {
    schema: String,
    provider: String,
    scope: String,
    now: String,
    window_days: u32,
    rooms: Vec<Room>,
    registry: Vec<Entry>,
    envelopes: Vec<Envelope>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Room {
    name: String,
    slug: Option<String>,
    chat_id: Option<String>,
    priority: Option<String>,
    #[serde(default)]
    managed: bool,
    #[serde(default)]
    ambiguous: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    name: String,
    enabled: Option<bool>,
    priority: Option<String>,
    contexts: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    schema: String,
    message: Message,
    // Only the directory reader can supply a day-scoped identity. JSON
    // pages have no trusted directory and keep the original receipt key.
    #[serde(skip)]
    source_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Message {
    room_slug: String,
    id: String,
    reply_to: Option<String>,
    sender: Option<String>,
    is_me: Option<bool>,
    text: Option<String>,
    sent_at: Option<String>,
    captured_at: Option<String>,
    attachments: Option<Vec<Value>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    pub(super) index: Value,
    pub(super) cursor: Value,
}

#[derive(Debug, Serialize)]
pub struct Comparison {
    pub messages: usize,
    pub added: usize,
    pub replay: bool,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "error", rename_all = "snake_case")]
pub enum Failure {
    Isolation,
    InvalidPage,
    InvalidReference,
    InvalidState,
    Mismatch { differences: Vec<Difference> },
    Conflict { item: String },
    Stale,
    Storage,
}

type Result<T> = std::result::Result<T, Failure>;

impl From<std::io::Error> for Failure {
    fn from(_: std::io::Error) -> Self {
        Self::Storage
    }
}

pub(super) fn digest(data: impl Serialize) -> String {
    // All callers supply JSON values or structs with string keys.
    let bytes = serde_json::to_vec(&data).expect("JSON data");
    format!("{:x}", Sha256::digest(bytes))
}

pub(super) fn identity(scope: &str, room: &str, id: &str) -> String {
    // Structured keys avoid delimiter collisions and retain the entire native ID.
    digest(("kakao", scope, room, id))
}

struct Collector {
    result: Reference,
    receipts: BTreeMap<String, String>,
}

impl Collector {
    fn collect(page: &RecordedPage) -> Result<Self> {
        let now = DateTime::parse_from_rfc3339(&page.now).map_err(|_| Failure::InvalidPage)?;
        if page.schema != "achan-compare-page/v1"
            || page.provider != "kakao"
            || page.scope != "fixture"
            || now.offset().local_minus_utc() != 9 * 3600
            || now.to_rfc3339_opts(SecondsFormat::Secs, false) != page.now
            || page.window_days == 0
            || page
                .envelopes
                .iter()
                .any(|e| e.schema != "kakao-msg/v1" || e.message.id.trim().is_empty())
        {
            return Err(Failure::InvalidPage);
        }
        let start = now
            .checked_sub_days(Days::new(page.window_days.into()))
            .ok_or(Failure::InvalidPage)?;
        let rooms: BTreeMap<_, _> = page
            .rooms
            .iter()
            .filter(|r| r.managed)
            .map(|r| (r.name.trim(), r))
            .collect();
        let mut missing = Vec::new();
        let mut ambiguous = Vec::new();
        let mut selected = BTreeMap::new();
        for entry in page.registry.iter().filter(|r| r.enabled.unwrap_or(true)) {
            let name = entry.name.trim();
            let Some((room, slug)) = rooms.get(name).and_then(|room| {
                room.slug
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|s| (*room, s))
            }) else {
                missing.push(name);
                continue;
            };
            if room.ambiguous {
                ambiguous.push(name);
                continue;
            }
            selected.insert(slug, (room, entry));
        }

        let mut receipts = BTreeMap::new();
        let mut grouped: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
        for envelope in &page.envelopes {
            let m = &envelope.message;
            let Some((room, _)) = selected.get(m.room_slug.as_str()) else {
                continue;
            };
            if let Some(t) = m.sent_at.as_deref()
                && DateTime::parse_from_rfc3339(t).map_err(|_| Failure::InvalidPage)? < start
            {
                continue;
            }
            let row = json!({
                "id":m.id, "reply_to":m.reply_to, "sender":m.sender.as_deref().unwrap_or_default(),
                "is_me":m.is_me.unwrap_or_default(), "text":m.text.as_deref().unwrap_or_default(),
                "sent_at":m.sent_at, "captured_at":m.captured_at,
                "attachments":m.attachments.as_deref().unwrap_or_default()
            });
            let item = envelope
                .source_key
                .clone()
                .unwrap_or_else(|| identity(&page.scope, room.id(&m.room_slug), &m.id));
            let fingerprint = digest(&row);
            if let Some(existing) = receipts.get(&item) {
                if existing != &fingerprint {
                    return Err(Failure::Conflict { item });
                }
                continue;
            }
            receipts.insert(item, fingerprint);
            grouped.entry(&m.room_slug).or_default().push(row);
        }

        // Match the incumbent's slug ordering and textual timestamp/ID tie break.
        let mut surfaces = Vec::new();
        let mut positions = Vec::new();
        for (slug, mut rows) in grouped {
            let (room, entry) = selected[slug];
            let id = room.id(slug);
            let priority = entry
                .priority
                .as_deref()
                .filter(|p| !p.is_empty())
                .or_else(|| room.priority.as_deref().filter(|p| !p.is_empty()))
                .unwrap_or("medium");
            rows.sort_by(|a, b| order(a).cmp(&order(b)));
            let last = order(rows.last().expect("nonempty group")).1;
            positions.push(json!({"id":id,"slug":slug,"seen":rows.len()}));
            surfaces.push(json!({
                "type":"room", "id":id, "name":entry.name.trim(), "slug":slug,
                "priority":priority, "contexts":entry.contexts.as_deref().unwrap_or_default(),
                "dedupe_key":format!("kakao:{id}:{last}"), "message_count":rows.len(), "messages":rows
            }));
        }
        let start = start.to_rfc3339_opts(SecondsFormat::Secs, false);
        let index = json!({
            "schema":"chat-index/v1","channel":"kakao","source_kind":"messages",
            "generated_at":page.now,"window":{"start":start,"end":page.now},
            "surface_count":surfaces.len(),"message_count":receipts.len(),"surfaces":surfaces,
            "missing_surfaces":missing, "ambiguous_surfaces":ambiguous
        });
        let cursor = json!({
            "schema":"sync-cursor/v1","channel":"kakao","provider":"kakao","source_kind":"messages",
            "last_run_at":page.now,"window_start":start,"window_end":page.now,
            "items_new":surfaces.len(),"messages_seen":receipts.len(),"surfaces":positions,
            "missing_surfaces":missing,"errors":[]
        });
        Ok(Self {
            result: Reference { index, cursor },
            receipts,
        })
    }
}

impl Room {
    fn id<'a>(&'a self, slug: &'a str) -> &'a str {
        self.chat_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .unwrap_or(slug)
    }
}

fn order(row: &Value) -> (&str, &str) {
    (
        row["sent_at"].as_str().unwrap_or_default(),
        row["id"].as_str().expect("normalized string ID"),
    )
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Difference {
    pub item: String,
    pub field: String,
}

// Walk only fields emitted by the collector. Never echo unknown keys from
// the reference or free-form attachment metadata, even on shape errors.
fn differences(
    actual: &Value,
    expected: &Value,
    scope: &str,
    room: &str,
    item: &str,
    field: &str,
    out: &mut Vec<Difference>,
) {
    if actual == expected {
        return;
    }
    let mismatch = |name: &str| Difference {
        item: item.to_owned(),
        field: name.to_owned(),
    };
    if let (Some(rows), Some(reference)) = (actual.as_array(), expected.as_array())
        && matches!(field, "surfaces" | "messages")
    {
        for (i, row) in rows.iter().enumerate() {
            if Some(row) == reference.get(i) {
                continue;
            }
            let id = row["id"].as_str().expect("collector ID");
            let (room, handle) = if field == "surfaces" {
                (id, digest(("kakao", scope, id)))
            } else {
                (room, identity(scope, room, id))
            };
            differences(row, &expected[i], scope, room, &handle, field, out);
        }
        // Rows found only in the reference still need an actionable handle.
        // Compare by position above as ordering is part of the contract.
        let ids: BTreeSet<_> = rows.iter().filter_map(|row| row["id"].as_str()).collect();
        for (i, row) in reference.iter().enumerate() {
            let Some(id) = row["id"].as_str() else {
                if i >= rows.len() {
                    out.push(mismatch(field));
                }
                continue;
            };
            if !ids.contains(id) || i >= rows.len() {
                let handle = if field == "surfaces" {
                    digest(("kakao", scope, id))
                } else {
                    identity(scope, room, id)
                };
                out.push(Difference {
                    item: handle,
                    field: field.to_owned(),
                });
            }
        }
    } else if field != "attachments"
        && let (Some(fields), Some(reference)) = (actual.as_object(), expected.as_object())
    {
        for (name, value) in fields {
            match reference.get(name) {
                Some(other) => differences(value, other, scope, room, item, name, out),
                None => out.push(mismatch(name)),
            }
        }
        if reference.keys().any(|key| !fields.contains_key(key)) {
            out.push(mismatch("unexpected_field"));
        }
    } else {
        out.push(mismatch(field));
    }
}

fn checked(page: &RecordedPage, expected: &Reference) -> Result<Collector> {
    let collected = Collector::collect(page)?;
    let handle = digest(("kakao", &page.scope, &page.now));
    let mut out = Vec::new();
    differences(
        &collected.result.index,
        &expected.index,
        &page.scope,
        "",
        &handle,
        "index",
        &mut out,
    );
    differences(
        &collected.result.cursor,
        &expected.cursor,
        &page.scope,
        "",
        &handle,
        "cursor",
        &mut out,
    );
    if !out.is_empty() {
        return Err(Failure::Mismatch { differences: out });
    }
    Ok(collected)
}

pub(super) fn normalize(
    mut page: RecordedPage,
    keys: impl ExactSizeIterator<Item = String>,
    expected: Option<&Reference>,
) -> Result<Reference> {
    if keys.len() != page.envelopes.len() {
        return Err(Failure::InvalidPage);
    }
    for (envelope, key) in page.envelopes.iter_mut().zip(keys) {
        envelope.source_key = Some(key);
    }
    Ok(match expected {
        Some(reference) => checked(&page, reference)?,
        None => Collector::collect(&page)?,
    }
    .result)
}

/// Compare in memory. Mismatches expose opaque item handles and safe fields.
pub fn compare(page: &RecordedPage, expected: &Reference) -> Result<Comparison> {
    let messages = checked(page, expected)?.receipts.len();
    Ok(Comparison {
        messages,
        added: 0,
        replay: false,
    })
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    schema: String,
    scope: String,
    pages: BTreeSet<String>,
    assets: BTreeMap<String, Vec<u8>>,
    receipts: BTreeMap<String, String>,
    index: Value,
    cursor: Value,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    checksum: String,
    state: Checkpoint,
}

fn open(file: &Path) -> Result<File> {
    check_path(file).map_err(|_| Failure::Isolation)?;
    let meta = file.symlink_metadata()?;
    if !meta.is_file() {
        return Err(Failure::Isolation);
    }
    let opened = File::open(file)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let actual = opened.metadata()?;
        if actual.nlink() != 1 || actual.dev() != meta.dev() || actual.ino() != meta.ino() {
            return Err(Failure::Isolation);
        }
    }
    Ok(opened)
}

fn read_bounded(file: &Path, oversized: Failure) -> Result<Vec<u8>> {
    // First establish isolation, including for oversized hard links.
    let input = open(file)?;
    if input.metadata()?.len() > LIMIT {
        return Err(oversized);
    }
    let mut data = Vec::new();
    input.take(LIMIT + 1).read_to_end(&mut data)?;
    if data.len() as u64 > LIMIT {
        return Err(oversized);
    }
    Ok(data)
}

pub(super) fn read(file: &Path) -> Result<Vec<u8>> {
    read_bounded(file, Failure::InvalidPage)
}

fn input(root: &Path, relative: &str) -> Result<Vec<u8>> {
    if relative.is_empty()
        || relative.contains([':', '\\'])
        || relative
            .split('/')
            .any(|s| s.is_empty() || s.starts_with('.'))
        || !Path::new(relative)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(Failure::Isolation);
    }
    read_bounded(&root.join(relative), Failure::Isolation)
}

// Attachment names may select one regular file below assets/. Revalidate
// even on replay. Bytes are retained once per verified digest in the copy.
fn stage(root: &Path, page: &RecordedPage, index: &Value) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut assets = BTreeMap::new();
    let mut remaining = 1024 * 1024;
    for surface in index["surfaces"].as_array().expect("collected surfaces") {
        for row in surface["messages"].as_array().expect("collected messages") {
            for asset in row["attachments"]
                .as_array()
                .expect("normalized attachments")
            {
                let name = asset["name"].as_str().ok_or(Failure::InvalidPage)?;
                if name.contains('/') {
                    return Err(Failure::Isolation);
                }
                let data = input(root, &format!("assets/{name}"))?;
                remaining =
                    usize::checked_sub(remaining, data.len()).ok_or(Failure::InvalidPage)?;
                let hash = format!("{:x}", Sha256::digest(&data));
                if asset["size"] != data.len() || asset["sha256"] != hash {
                    let item = identity(
                        &page.scope,
                        surface["id"].as_str().expect("room ID"),
                        order(row).1,
                    );
                    return Err(Failure::Mismatch {
                        differences: vec![Difference {
                            item,
                            field: "attachments".to_owned(),
                        }],
                    });
                }
                assets.insert(hash, data);
            }
        }
    }
    Ok(assets)
}

fn checkpoint(file: &Path, scope: &str) -> Result<Option<Checkpoint>> {
    match file.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
        Ok(_) => {}
    }
    let snapshot: Snapshot = serde_json::from_slice(&read_bounded(file, Failure::Isolation)?)
        .map_err(|_| Failure::InvalidState)?;
    let state = snapshot.state;
    if state.schema != VERSION
        || state.scope != scope
        || snapshot.checksum != digest(&state)
        || state.cursor["schema"] != "sync-cursor/v1"
        || state.cursor["provider"] != "kakao"
        || state.cursor["last_run_at"] != state.index["generated_at"]
    {
        return Err(Failure::InvalidState);
    }
    Ok(Some(state))
}

/// The existing marker is also the lock. Even a mismatch on the first page
/// neither creates a lock file nor touches any inbox, configuration or state.
pub fn run(root: &Path, page: &str, reference: &str) -> Result<Comparison> {
    transaction(root, page, reference, || Ok(()))
}

fn transaction(
    root: &Path,
    page: &str,
    reference: &str,
    before_commit: impl FnOnce() -> Result<()>,
) -> Result<Comparison> {
    if !root.symlink_metadata()?.is_dir() {
        return Err(Failure::Isolation);
    }
    let root = root.canonicalize()?;
    let marker = root.join(MARKER);
    let lock = open(&marker).map_err(|_| Failure::Isolation)?;
    lock.lock()?;
    let mut marker_bytes = Vec::new();
    (&lock).take(32).read_to_end(&mut marker_bytes)?;
    if marker_bytes != b"achan-compare/v1\n" {
        return Err(Failure::Isolation);
    }
    // All evidence is read under the same exclusive lock as publication.
    let page = input(&root, page)?;
    let reference = input(&root, reference)?;
    if !page.trim_ascii_start().starts_with(b"{") {
        return Err(Failure::InvalidPage);
    }
    if !reference.trim_ascii_start().starts_with(b"{") {
        return Err(Failure::InvalidReference);
    }
    let page: RecordedPage = serde_json::from_slice(&page).map_err(|_| Failure::InvalidPage)?;
    let reference: Reference =
        serde_json::from_slice(&reference).map_err(|_| Failure::InvalidReference)?;
    let collected = checked(&page, &reference)?;
    let staged = stage(&root, &page, &collected.result.index)?;
    let file = root.join(STATE);
    let fingerprint = digest(&collected.result);
    let messages = collected.receipts.len();
    let (mut pages, mut receipts, mut assets) = match checkpoint(&file, &page.scope)? {
        None => (BTreeSet::new(), BTreeMap::new(), BTreeMap::new()),
        Some(state) => {
            if state.pages.contains(&fingerprint) {
                return Ok(Comparison {
                    messages,
                    added: 0,
                    replay: true,
                });
            }
            // Frozen timestamps are canonical second-precision KST strings.
            let previous = state.cursor["last_run_at"]
                .as_str()
                .ok_or(Failure::InvalidState)?;
            if page.now.as_str() <= previous {
                return Err(Failure::Stale);
            }
            (state.pages, state.receipts, state.assets)
        }
    };
    assets.extend(staged);
    pages.insert(fingerprint);
    let previous = receipts.len();
    for (item, hash) in collected.receipts {
        if let Some(existing) = receipts.get(&item)
            && existing != &hash
        {
            return Err(Failure::Conflict { item });
        }
        receipts.insert(item, hash);
    }
    let added = receipts.len() - previous;
    let state = Checkpoint {
        schema: VERSION.to_owned(),
        scope: page.scope,
        pages,
        assets,
        receipts,
        index: collected.result.index,
        cursor: collected.result.cursor,
    };
    let snapshot = Snapshot {
        checksum: digest(&state),
        state,
    };
    publish(&file, &snapshot, before_commit)?;
    Ok(Comparison {
        messages,
        added,
        replay: false,
    })
}

// A bounded atomic replacement shared by the isolated collectors. The
// caller holds the writer lock and publishes progress after the data.
pub(super) fn publish(
    file: &Path,
    value: &impl Serialize,
    before_commit: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let bytes = serde_json::to_vec(value).map_err(|_| Failure::Storage)?;
    publish_bytes(file, &bytes, before_commit)
}

pub(super) fn publish_bytes(
    file: &Path,
    bytes: &[u8],
    before_commit: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let root = file.parent().ok_or(Failure::Isolation)?;
    check_path(file).map_err(|_| Failure::Isolation)?;
    if bytes.len() as u64 > LIMIT {
        return Err(Failure::Storage);
    }

    let mut tmp = NamedTempFile::new_in(root)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    before_commit()?;
    tmp.persist(file).map_err(|_| Failure::Storage)?;
    crate::import::sync_dir(root).map_err(|_| Failure::Storage)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn compare_interruption_keeps_last_committed_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(MARKER), "achan-compare/v1\n").unwrap();
        fs::create_dir(root.join("assets")).unwrap();
        fs::write(
            root.join("assets/sample.txt"),
            include_bytes!("../../../../tests/fixtures/io/compare/assets/sample.txt"),
        )
        .unwrap();
        for (name, data) in [
            (
                "a",
                include_str!("../../../../tests/fixtures/io/compare/first.page.json"),
            ),
            (
                "b",
                include_str!("../../../../tests/fixtures/io/compare/first.reference.json"),
            ),
            (
                "c",
                include_str!("../../../../tests/fixtures/io/compare/overlap.page.json"),
            ),
            (
                "d",
                include_str!("../../../../tests/fixtures/io/compare/overlap.reference.json"),
            ),
        ] {
            fs::write(root.join(name), data).unwrap();
        }
        let path = root.join(STATE);
        let fail = || Err(Failure::Storage);
        assert_eq!(
            transaction(root, "a", "b", fail).unwrap_err(),
            Failure::Storage
        );
        assert!(!path.exists());
        assert_eq!(run(root, "a", "b").unwrap().added, 3);
        let original = fs::read(&path).unwrap();
        assert_eq!(
            transaction(root, "c", "d", || {
                assert_eq!(fs::read(&path).unwrap(), original);
                Err(Failure::Storage)
            })
            .unwrap_err(),
            Failure::Storage
        );
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(run(root, "c", "d").unwrap().added, 1);
        assert!(run(root, "a", "b").unwrap().replay);
    }

    #[test]
    fn kakao_recording_cannot_supply_a_directory_receipt_key() {
        let envelope = json!({
            "schema":"kakao-msg/v1",
            "message":{"id":"opaque","room_slug":"alpha"},
            "source_key":"injected"
        });
        assert!(serde_json::from_value::<Envelope>(envelope).is_err());
    }

    #[test]
    fn compare_identity_retains_scope_room_and_full_opaque_id() {
        assert_ne!(identity("a", "b", "c"), identity("d", "b", "c"));
        assert_ne!(identity("a", "b", "c"), identity("a", "d", "c"));
        assert_ne!(identity("a", "b:c", "d"), identity("a", "b", "c:d"));
        assert_ne!(
            identity("a", "b", "12345678a"),
            identity("a", "b", "12345678b")
        );
    }
}
