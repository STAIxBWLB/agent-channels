//! The whole rehearsal on synthetic data. No process, service or device.
//! `fake.rs` and `service.rs` include it once for each manager, which they
//! name `Subject`, open with `manage`, and excuse from a case in `CANNOT`.
use super::*;
use std::{
    fs,
    os::unix::fs::{MetadataExt, symlink},
};

#[path = "export.rs"]
mod export;

const RUNTIME: &[u8] = include_bytes!("../../../tests/fixtures/relay/runtime.json");
const DEDUPE: &[u8] = include_bytes!("../../../tests/fixtures/relay/dedupe.json");
const FILES: &[u8] = include_bytes!("../../../tests/fixtures/relay/file.json");
const ENVELOPE: &[u8] = include_bytes!(
    "../../../tests/fixtures/io/kakao/bus/messages/alpha/2026-01-10/114000-2a53a97b.json"
);
const MESSAGE: &str = "relay/bus/messages/alpha/2026-01-10/114000-2a53a97b.json";
const SETTINGS: &str = "relay/local/runtime.json";
const FIRST: u64 = 1_768_013_101_000;
const TAKEOVER: [&str; 9] = [
    "journal",
    "sending_off",
    "requests_held",
    "import_planned",
    "ledger_imported",
    "import_written",
    "imported",
    "achan_started",
    "active",
];
const COLLECT: [&str; 4] = ["checked", "resumed", "ran", "recorded"];
const ROLLBACK: [&str; 10] = [
    "journal",
    "sending_off",
    "requests_held",
    "export_planned",
    "export_written",
    "exported",
    "verified_off",
    "legacy_started",
    "late_requests_held",
    "rolled_back",
];

// Shorthands for the opened root.
fn hold_checked(root: &Path, taken: &mut impl FnMut() -> Result<()>) -> Result<()> {
    Root::open(root)?.hold(taken)
}

fn hold(root: &Path) -> Result<()> {
    hold_checked(root, &mut || Ok(()))
}

fn requests(root: &Path, path: &str) -> Result<Vec<String>> {
    Root::open(root)?.names(path)
}

fn lock(root: &Path) -> Result<Lock> {
    Root::open(root)?.lock()
}

/// The process dies at one step. Nothing after it runs, not even a cleanup.
fn stop_at(stop: &str) -> impl FnMut(&str) -> Result<()> + '_ {
    move |step| {
        if step == stop {
            Err(Error::Storage)
        } else {
            Ok(())
        }
    }
}

/// What the relay's own loaders read.
fn loaded(relay: &Path) -> (Runtime, Progress) {
    Opened::at(relay).unwrap().load().unwrap()
}

fn evidence(state: &Progress, claims: Option<&Value>, config: &Runtime) -> Evidence {
    Evidence::new(state, claims, config).unwrap()
}

pub(super) struct Rehearsal {
    _dir: tempfile::TempDir,
    pub(super) root: PathBuf,
    pub(super) manager: Subject,
}

/// The setting is damaged while the old relay runs and is known not to send.
const DAMAGED: &str = "damaged setting beside a relay that cannot send";

/// A case that this manager cannot be put into, with its reason in `CANNOT`.
fn cannot(case: &str) -> bool {
    CANNOT.iter().any(|(name, _)| *name == case)
}

pub(super) fn get(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

pub(super) fn set(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, value.to_string()).unwrap();
}

pub(super) fn tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut all = BTreeMap::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all.extend(tree(&path));
            all.insert(path, vec![]);
        } else {
            all.insert(path.clone(), fs::read(path).unwrap());
        }
    }
    all
}

/// The file cannot be read while its mode is part of the test.
fn tree_without(root: &Path, skip: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    use std::os::unix::fs::PermissionsExt;
    let mode = |bits| fs::set_permissions(skip, fs::Permissions::from_mode(bits)).unwrap();
    mode(0o600);
    let all = tree(root);
    mode(0o000);
    all
}

impl Rehearsal {
    /// The old relay owns the bus with sending on. It has filed one message.
    pub(super) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for path in ["legacy/held", "programs", "relay/local", "relay/bus"] {
            fs::create_dir_all(root.join(path)).unwrap();
        }
        fs::write(root.join(".achan-rehearsal"), MARKER).unwrap();
        fs::write(root.join("relay/.achan-relay"), b"achan-relay-fixture/v1\n").unwrap();
        fs::write(root.join("relay/local/incumbent.running"), b"{}").unwrap();
        let mut runtime: Value = serde_json::from_slice(RUNTIME).unwrap();
        // A second row in the second tick is new work after the switch.
        let scan = &mut runtime["ticks"][1]["scans"][0];
        let mut row = scan["rows"][0].clone();
        row["text"] = json!("SYNTHETIC_NEW");
        row["sent_at"] = json!("2026-01-10T11:45:30+09:00");
        scan["rows"].as_array_mut().unwrap().push(row);
        set(&root.join("relay/local/runtime.json"), &runtime);
        let message = root.join(MESSAGE);
        fs::create_dir_all(message.parent().unwrap()).unwrap();
        fs::write(message, ENVELOPE).unwrap();
        let service = |name: &str, running: bool| {
            let bytes = format!("synthetic {name}\n");
            fs::write(root.join("programs").join(name), &bytes).unwrap();
            json!({"program":name,"sha256":sha(bytes.as_bytes()),"respawn":"while_loaded",
                "loaded":running,"running":running,"driver_active":running,
                "sending":running,"label":"PRIVATE_LABEL"})
        };
        set(
            &root.join("services.json"),
            &json!({"schema":"achan-fake-services/v1","legacy":service("legacy", true),
                "achan":service("achan", false),"future":1}),
        );
        set(
            &root.join(CONFIG),
            &json!({"send_enabled":true,"operator_note":"PRIVATE_NOTE"}),
        );
        let mut room = runtime["rooms"][0].clone();
        room["opaque"] = json!({"kept":[1, 2]});
        let dedupe: Value = serde_json::from_slice(DEDUPE).unwrap();
        set(
            &root.join(CHECKPOINT),
            &json!({
                "schema":"achan-relay-checkpoint/v1","protocol":"kakao-relay/v1","rooms":[room],
                "claims":{"paused":false,"last_ms":FIRST,"daily_ms":null,
                    "interval_ms":FIRST,"blocks":0},
                "last_tick_ms":FIRST,"last_cycle_finished":"2026-01-10T11:45:01+09:00",
                "counts":{"cycles":1,"messages":1,"content_differences":0},
                "dedupe":dedupe,"dates":{},"failures":{},"failure_cycles":{},
                "file_claims":null,"sends":{"old":"done","maybe":"in_flight"},
                "future":{"nested":["PRIVATE_FUTURE"]}
            }),
        );
        let manager = manage(&root).unwrap();
        Self {
            _dir: dir,
            root,
            manager,
        }
    }

    pub(super) fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// The relay directory names a live root, and its settings the live form.
    pub(super) fn live(&self) {
        fs::write(self.path("relay/.achan-relay"), b"achan-relay-live/v1\n").unwrap();
        self.live_settings();
    }

    fn live_settings(&self) {
        let mut settings = get(&self.path(SETTINGS));
        settings["schema"] = json!("achan-relay-runtime/v2");
        settings.as_object_mut().unwrap().remove("ticks").unwrap();
        settings["live"] = json!({});
        set(&self.path(SETTINGS), &settings);
    }

    pub(super) fn edit(&self, name: &str, pointer: &str, value: Value) {
        let path = self.path(name);
        let mut doc = get(&path);
        let (parent, key) = pointer.rsplit_once('/').unwrap();
        doc.pointer_mut(parent).unwrap()[key] = value;
        set(&path, &doc);
    }

    /// A late, synchronized v1 request.
    pub(super) fn request(&self, id: &str) {
        set(
            &self.path(PENDING).join(format!("{id}.json")),
            &json!({"schema":"kakao-send/v1","id":id,"text":"PRIVATE_TEXT"}),
        );
    }

    pub(super) fn preview(&self) -> Preview {
        preview(&self.root, &self.manager).unwrap()
    }

    pub(super) fn blocked(&self, reason: &str) {
        let found = self.preview();
        assert!(found.blockers.contains(&reason), "{reason}: {found:?}");
        assert!(!found.compatible);
    }

    pub(super) fn one_writer(&self) {
        let running =
            [Role::Legacy, Role::Achan].map(|role| self.manager.status(role).unwrap().running);
        assert_ne!(running, [true, true]);
        if running[0] {
            // The old relay's presence alone keeps the new one out.
            let relay = self.path("relay");
            assert_eq!(run(&relay, RelayAction::Run).err(), Some(Error::Incumbent));
        }
    }

    pub(super) fn sending_off(&self) {
        assert!(!Root::open(&self.root).unwrap().sending().unwrap());
        assert!(!self.manager.status(Role::Legacy).unwrap().sending);
    }

    fn held(&self) -> Vec<String> {
        let mut names: Vec<_> = requests(&self.root, HELD)
            .unwrap()
            .iter()
            .map(|n| {
                get(&self.path(HELD).join(n))["name"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        names.sort();
        names
    }
}

fn hashes(checkpoint: &Value) -> BTreeSet<String> {
    checkpoint["dedupe"]["rings"]["Fixture A"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn rollback_preview_is_read_only_and_reports_only_counts() {
    let r = Rehearsal::new();
    r.request("PRIVATE_REQUEST");
    let before = tree(&r.root);
    let found = r.preview();
    assert_eq!(tree(&r.root), before);
    assert!(found.compatible && found.blockers.is_empty(), "{found:?}");
    assert_eq!(
        (found.rooms, found.remembered_messages, found.unknown_fields),
        (1, 1, 1)
    );
    assert_eq!((found.requests_pending, found.sends_uncertain), (1, 1));
    let text = json!(found).to_string();
    for private in ["PRIVATE_", "Fixture", "fixture", "SYNTHETIC", "alpha", "/"] {
        assert!(!text.contains(private), "{private}");
    }
}

#[test]
fn rollback_preview_and_takeover_refuse_every_unsafe_start() {
    let cases: [(&str, &str, Value, &str); 15] = [
        (
            "services.json",
            "/achan/loaded",
            json!(true),
            "dual_ownership",
        ),
        (
            "services.json",
            "/legacy/respawn",
            json!("always"),
            "respawn",
        ),
        (
            "services.json",
            "/achan/respawn",
            json!("always"),
            "respawn",
        ),
        (
            "services.json",
            "/achan/program",
            json!("../achan"),
            "untrusted_program",
        ),
        (
            "services.json",
            "/legacy/sha256",
            json!("0"),
            "untrusted_program",
        ),
        (
            "services.json",
            "/schema",
            json!("other"),
            "service_definitions",
        ),
        (CONFIG, "/send_enabled", json!("yes"), "send_setting"),
        (
            CHECKPOINT,
            "/protocol",
            json!("kakao-relay/v9"),
            "incompatible_protocol",
        ),
        (CHECKPOINT, "/claims/future", json!(1), "checkpoint"),
        (CHECKPOINT, "/claims/since_ms", json!(1), "checkpoint"),
        (CHECKPOINT, "/dedupe/future", json!(1), "checkpoint"),
        (CHECKPOINT, "/last_tick_ms", json!(1), "checkpoint"),
        (
            CHECKPOINT,
            "/rooms/0/chat_id",
            json!("other"),
            "room_mapping",
        ),
        (
            CHECKPOINT,
            "/file_claims",
            json!({"pending":{},"completed":{},"manifest_sha":"0","publishing":null}),
            "file_evidence",
        ),
        (
            "relay/local/runtime.json",
            "/schema",
            json!("other"),
            "relay_config",
        ),
    ];
    for (file, pointer, value, reason) in cases {
        if cannot(&format!("{file}{pointer}")) {
            continue;
        }
        let mut r = Rehearsal::new();
        r.edit(file, pointer, value);
        r.blocked(reason);
        let before = tree(&r.root);
        assert_eq!(
            takeover(&r.root, &mut r.manager).err(),
            Some(Error::Blocked)
        );
        assert_eq!(tree(&r.root), before, "{reason}");
    }
    let mut r = Rehearsal::new();
    fs::remove_file(r.path(CHECKPOINT)).unwrap();
    r.blocked("checkpoint");
    assert_eq!(
        takeover(&r.root, &mut r.manager).err(),
        Some(Error::Blocked)
    );

    let r = Rehearsal::new();
    let program = r.path("programs/achan");
    fs::rename(&program, r.path("copy")).unwrap();
    symlink(r.path("copy"), &program).unwrap();
    r.blocked("untrusted_program");

    let r = Rehearsal::new();
    set(&r.path("relay/local/progress.json"), &json!({}));
    r.blocked("relay_state_present");
}

#[test]
fn rollback_manager_refuses_a_second_owner_and_an_unpaused_start() {
    let mut r = Rehearsal::new();
    assert_eq!(r.manager.start(Role::Achan), Err(Error::Incumbent));
    // Stopping without unloading lets the service come back. A manager may
    // say so itself.
    let _ = r.manager.stop(Role::Legacy);
    assert!(r.manager.status(Role::Legacy).unwrap().running);
    halt(&mut r.manager, Role::Legacy).unwrap();
    // No imported state, so there is nothing to start from.
    assert!(r.manager.start(Role::Achan).is_err());

    let mut r = Rehearsal::new();
    takeover(&r.root, &mut r.manager).unwrap();
    assert_eq!(r.manager.start(Role::Legacy), Err(Error::Incumbent));
    halt(&mut r.manager, Role::Achan).unwrap();
    run(&r.path("relay"), RelayAction::Resume).unwrap();
    assert_eq!(r.manager.start(Role::Achan), Err(Error::Blocked));
}

#[test]
fn rollback_fake_sender_does_send_when_the_setting_allows_it() {
    // Positive control. Zero elsewhere means refused, not unobserved.
    let mut r = Rehearsal::new();
    r.request("control");
    r.manager.poll().unwrap();
    assert_eq!(r.manager.sends(), 1);
    halt(&mut r.manager, Role::Legacy).unwrap();
    r.request("restart");
    r.manager.start(Role::Legacy).unwrap();
    assert_eq!(r.manager.sends(), 2);
}

#[test]
fn rollback_full_sequence_keeps_new_work_and_never_sends() {
    let mut r = Rehearsal::new();
    let original = get(&r.path(CHECKPOINT));
    let first = fs::read(r.path(MESSAGE)).unwrap();
    r.request("before-takeover");
    let found = takeover(&r.root, &mut r.manager).unwrap();
    assert_eq!(found.phase, Phase::Active);
    r.one_writer();
    r.sending_off();
    let status = run(&r.path("relay"), RelayAction::Status).unwrap();
    assert!(status.paused && !status.send_enabled);
    assert_eq!((status.cycles, status.messages), (1, 1));

    // Only an explicit call collects. The filed message is not filed again.
    let health = collect(&r.root, &mut r.manager).unwrap();
    assert_eq!((health.cycles, health.messages), (2, 2));
    assert_eq!(fs::read(r.path(MESSAGE)).unwrap(), first);
    r.edit(CONFIG, "/send_enabled", json!(true));

    // One late request is waiting before the restart, one arrives right at it.
    r.request("late-before");
    let root = r.root.clone();
    let mut late = |step: &str| {
        if step == "verified_off" {
            set(
                &root.join(PENDING).join("late-restart.json"),
                &json!({"schema":"kakao-send/v1","id":"late-restart"}),
            );
        }
        Ok(())
    };
    let found = rollback_checked(&r.root, &mut r.manager, &mut late).unwrap();
    assert_eq!(found.phase, Phase::RolledBack);
    r.request("late-after");
    r.manager.poll().unwrap();
    assert_eq!(r.manager.sends(), 0);
    r.one_writer();
    r.sending_off();
    assert!(r.manager.status(Role::Legacy).unwrap().running);
    assert_eq!(
        r.held(),
        [
            "before-takeover.json",
            "late-before.json",
            "late-restart.json"
        ]
    );
    assert_eq!(r.preview().requests_pending, 1);

    // The old state has everything the new owner learned, and nothing less.
    let rolled = get(&r.path(CHECKPOINT));
    assert!(hashes(&rolled).is_superset(&hashes(&original)));
    assert_eq!(hashes(&rolled).len(), 2);
    assert_eq!(
        rolled["counts"],
        json!({"cycles":2,"messages":2,"content_differences":0})
    );
    assert_eq!(
        rolled["dedupe"]["high_water"]["Fixture A"],
        "2026-01-10T11:45:30+09:00"
    );
    for key in ["future", "rooms", "sends", "protocol"] {
        assert_eq!(rolled[key], original[key], "{key}");
    }
    assert_eq!(rolled["claims"]["paused"], false);
    assert_eq!(get(&r.path(CONFIG))["operator_note"], "PRIVATE_NOTE");
    assert_eq!(
        get(&r.path("services.json"))["legacy"]["label"],
        "PRIVATE_LABEL"
    );

    // A second takeover from the returned state files nothing twice.
    let bus = tree(&r.path("relay/bus/messages"));
    takeover(&r.root, &mut r.manager).unwrap();
    let health = collect(&r.root, &mut r.manager).unwrap();
    assert_eq!((health.cycles, health.messages), (2, 2));
    assert_eq!(tree(&r.path("relay/bus/messages")), bus);
    assert_eq!(r.manager.sends(), 0);
}

#[test]
fn rollback_after_an_interruption_at_any_step_completes_once() {
    for stop in TAKEOVER {
        for resume in [true, false] {
            let mut r = Rehearsal::new();
            r.request("late");
            let result = takeover_checked(&r.root, &mut r.manager, &mut stop_at(stop));
            assert_eq!(result.err(), Some(Error::Storage), "{stop}");
            r.one_writer();
            if resume && stop != "active" {
                takeover(&r.root, &mut r.manager).unwrap();
                let health = collect(&r.root, &mut r.manager).unwrap();
                assert_eq!((health.cycles, health.messages), (2, 2), "{stop}");
            }
            let found = rollback(&r.root, &mut r.manager).unwrap();
            assert_eq!(found.phase, Phase::RolledBack, "{stop}");
            r.manager.poll().unwrap();
            // Until sending is off the old relay is still the lawful sender.
            assert_eq!(r.manager.sends(), 0, "{stop}");
            r.one_writer();
            r.sending_off();
            assert_eq!(r.held(), ["late.json"], "{stop}");
            assert_eq!(get(&r.path(CHECKPOINT))["claims"]["paused"], false);
        }
    }
    for stop in ROLLBACK {
        let mut r = Rehearsal::new();
        takeover(&r.root, &mut r.manager).unwrap();
        collect(&r.root, &mut r.manager).unwrap();
        r.edit(CONFIG, "/send_enabled", json!(true));
        r.request("late");
        let result = rollback_checked(&r.root, &mut r.manager, &mut stop_at(stop));
        assert_eq!(result.err(), Some(Error::Storage), "{stop}");
        r.one_writer();
        r.manager.poll().unwrap();
        if stop != "rolled_back" {
            rollback(&r.root, &mut r.manager).unwrap();
        }
        r.manager.poll().unwrap();
        assert_eq!(r.manager.sends(), 0, "{stop}");
        r.sending_off();
        let rolled = get(&r.path(CHECKPOINT));
        assert_eq!(hashes(&rolled).len(), 2, "{stop}");
        assert_eq!(rolled["claims"]["paused"], false, "{stop}");
        assert_eq!(r.held(), ["late.json"], "{stop}");
    }
}

#[test]
fn rollback_holds_state_without_an_exact_old_form() {
    let hold = |r: &mut Rehearsal, reason: &str| {
        r.edit(CONFIG, "/send_enabled", json!(true));
        r.request("late");
        let checkpoint = fs::read(r.path(CHECKPOINT)).unwrap();
        for _ in 0..2 {
            let found = rollback(&r.root, &mut r.manager).unwrap();
            assert_eq!(found.phase, Phase::Held, "{reason}");
            assert!(found.blockers.contains(&reason), "{found:?}");
            assert!(!found.compatible);
            for role in [Role::Legacy, Role::Achan] {
                assert!(r.manager.status(role).unwrap().quiet(), "{reason}");
            }
            r.sending_off();
            // The older snapshot was not written over anything.
            assert_eq!(fs::read(r.path(CHECKPOINT)).unwrap(), checkpoint);
        }
        r.manager.poll().unwrap();
        assert_eq!(r.manager.sends(), 0);
        assert_eq!(
            takeover(&r.root, &mut r.manager).err(),
            Some(Error::Conflict)
        );
        assert_eq!(collect(&r.root, &mut r.manager).err(), Some(Error::Blocked));
    };

    // Unfinished publication: the clock expires after the batch is pinned.
    let mut r = Rehearsal::new();
    takeover(&r.root, &mut r.manager).unwrap();
    let runtime = r.path("relay/local/runtime.json");
    let good = get(&runtime);
    let at = good["ticks"][1]["at_ms"].as_u64().unwrap();
    r.edit(
        "relay/local/runtime.json",
        "/ticks/1/checks_ms",
        json!([at, at, at, at + 5000]),
    );
    assert_eq!(collect(&r.root, &mut r.manager).err(), Some(Error::Expired));
    // It keeps the relay from moving, but the next collection completes it.
    assert_eq!(r.preview().blockers, ["unfinished_publication"]);
    let plan = |r: &Rehearsal| preview_collection(&r.root, &r.manager).unwrap();
    assert!(plan(&r).compatible, "{:?}", plan(&r).blockers);
    let before = tree(&r.root);
    set(&runtime, &good);
    collect(&r.root, &mut r.manager).unwrap();
    assert!(plan(&r).compatible && r.preview().compatible);
    r.rewind(&before);
    hold(&mut r, "unfinished_publication");

    // Damaged forward state.
    let mut r = Rehearsal::new();
    takeover(&r.root, &mut r.manager).unwrap();
    fs::write(r.path("relay/local/progress.json"), b"{}").unwrap();
    hold(&mut r, "forward_state");

    // The old checkpoint changed under another hand.
    let mut r = Rehearsal::new();
    takeover(&r.root, &mut r.manager).unwrap();
    collect(&r.root, &mut r.manager).unwrap();
    r.edit(CHECKPOINT, "/future", json!("newer"));
    hold(&mut r, "older_checkpoint");

    // Rooms changed in the panel have no old form.
    let mut r = Rehearsal::new();
    takeover(&r.root, &mut r.manager).unwrap();
    let progress = r.path("relay/local/progress.json");
    let mut doc = get(&progress);
    doc[2]["overrides"] = json!({"alpha":"low"});
    doc[2]["revision"] = json!(1);
    let relay = r.path("relay");
    let (mut config, _) = loaded(&relay);
    let mut state: Progress = serde_json::from_value(doc[2].clone()).unwrap();
    config.rooms[0].priority = "low".into();
    state.config = config_key(&r.path("relay"));
    fs::write(&progress, state.sealed().unwrap()).unwrap();
    hold(&mut r, "room_changes");
}

// Overrides are applied after the key is taken from the unchanged recording.
fn config_key(relay: &Path) -> String {
    loaded(relay).0.key().unwrap()
}

/// A failed rollback that must leave everything stopped and unchanged.
fn lost(r: &mut Rehearsal, reason: &str) {
    r.edit(CONFIG, "/send_enabled", json!(true));
    r.request("late");
    let checkpoint = fs::read(r.path(CHECKPOINT)).unwrap();
    for _ in 0..2 {
        let found = rollback(&r.root, &mut r.manager).unwrap();
        assert_eq!(found.phase, Phase::Held, "{reason}");
        assert!(!found.compatible);
        assert!(found.blockers.contains(&"forward_state"), "{found:?}");
        // A later, separate preview still names the reason.
        r.blocked("forward_state");
        for role in [Role::Legacy, Role::Achan] {
            assert!(r.manager.status(role).unwrap().quiet(), "{reason}");
        }
        r.sending_off();
        assert_eq!(fs::read(r.path(CHECKPOINT)).unwrap(), checkpoint);
    }
    r.manager.poll().unwrap();
    assert_eq!(r.manager.sends(), 0);
}

#[test]
fn rollback_holds_when_the_newer_state_is_missing_or_replaced() {
    let progress = "relay/local/progress.json";
    for collected in [true, false] {
        let mut r = Rehearsal::new();
        takeover(&r.root, &mut r.manager).unwrap();
        if collected {
            collect(&r.root, &mut r.manager).unwrap();
        }
        fs::remove_file(r.path(progress)).unwrap();
        lost(&mut r, "missing");
    }

    // The state an earlier round retired is put back.
    let mut r = Rehearsal::new();
    takeover(&r.root, &mut r.manager).unwrap();
    rollback(&r.root, &mut r.manager).unwrap();
    let old = fs::read(r.path(progress)).unwrap();
    takeover(&r.root, &mut r.manager).unwrap();
    collect(&r.root, &mut r.manager).unwrap();
    let newest = fs::read(r.path(progress)).unwrap();
    fs::write(r.path(progress), old).unwrap();
    lost(&mut r, "earlier round");
    // Restoring the newest state is enough to leave the hold.
    fs::write(r.path(progress), newest).unwrap();
    let found = rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(found.phase, Phase::RolledBack);
    assert_eq!(hashes(&get(&r.path(CHECKPOINT))).len(), 2);

    // The state this round imported is put back.
    let mut r = Rehearsal::new();
    takeover(&r.root, &mut r.manager).unwrap();
    let old = fs::read(r.path(progress)).unwrap();
    collect(&r.root, &mut r.manager).unwrap();
    fs::write(r.path(progress), old).unwrap();
    lost(&mut r, "same round");
}

#[test]
fn rollback_second_round_trip_survives_an_interruption_at_every_step() {
    let second = || {
        let mut r = Rehearsal::new();
        takeover(&r.root, &mut r.manager).unwrap();
        rollback(&r.root, &mut r.manager).unwrap();
        // The old relay went on, so the second round needs a new import.
        r.edit(CHECKPOINT, "/counts/cycles", json!(5));
        r.request("late");
        r
    };
    // Ten pairs cover every takeover and every rollback step.
    for (first, last) in TAKEOVER.into_iter().cycle().zip(ROLLBACK) {
        let mut r = second();
        assert!(takeover_checked(&r.root, &mut r.manager, &mut stop_at(first)).is_err());
        r.one_writer();
        if first != "active" {
            takeover(&r.root, &mut r.manager).unwrap();
        }
        collect(&r.root, &mut r.manager).unwrap();
        assert!(rollback_checked(&r.root, &mut r.manager, &mut stop_at(last)).is_err());
        r.one_writer();
        if last != "rolled_back" {
            rollback(&r.root, &mut r.manager).unwrap();
        }
        assert_eq!(r.preview().phase, Phase::RolledBack, "{first} {last}");
        let rolled = get(&r.path(CHECKPOINT));
        assert_eq!(hashes(&rolled).len(), 2, "{first} {last}");
        assert_eq!(rolled["counts"]["cycles"], 6, "{first} {last}");
        r.manager.poll().unwrap();
        assert_eq!(r.manager.sends(), 0);
        assert_eq!(r.held(), ["late.json"]);
        r.sending_off();
    }
    // Turning back at once must also work, before and after the import.
    for first in TAKEOVER {
        let mut r = second();
        let before = get(&r.path(CHECKPOINT));
        assert!(takeover_checked(&r.root, &mut r.manager, &mut stop_at(first)).is_err());
        let found = rollback(&r.root, &mut r.manager).unwrap();
        assert_eq!(found.phase, Phase::RolledBack, "{first}");
        assert_eq!(get(&r.path(CHECKPOINT)), before, "{first}");
        // The next round is not blocked by what this one left behind.
        assert!(r.preview().compatible, "{first}: {:?}", r.preview());
        assert_eq!(r.manager.sends(), 0);
    }
}

#[test]
fn rollback_never_follows_a_link_into_or_out_of_the_queue() {
    for linked in ["relay/bus/outbox", PENDING] {
        let mut r = Rehearsal::new();
        let outside = tempfile::tempdir().unwrap();
        let pending = outside.path().join("pending");
        set(&pending.join("other.json"), &json!({"private":1}));
        let link = r.path(linked);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        let target = if linked == PENDING {
            &pending
        } else {
            outside.path()
        };
        symlink(target, &link).unwrap();
        let before = tree(outside.path());
        assert_eq!(r.manager.poll().err(), Some(Error::Isolation), "{linked}");
        assert_eq!(hold(&r.root).err(), Some(Error::Isolation), "{linked}");
        assert!(takeover(&r.root, &mut r.manager).is_err());
        assert_eq!(tree(outside.path()), before, "{linked}");
        assert_eq!(r.manager.sends(), 0);
    }
}

#[test]
fn rollback_hold_keeps_a_request_that_is_replaced_while_it_is_taken() {
    let r = Rehearsal::new();
    let pending = r.path(PENDING);
    fs::create_dir_all(&pending).unwrap();
    fs::write(pending.join("same.json"), b"first").unwrap();
    hold_checked(&r.root, &mut || {
        fs::write(pending.join("same.json"), b"second").unwrap();
        Err(Error::Storage)
    })
    .unwrap_err();
    // Interrupted after taking the first one. Nothing is lost or runnable.
    let found = r.preview();
    assert_eq!((found.requests_pending, found.requests_held), (1, 1));
    hold(&r.root).unwrap();
    let mut held: Vec<_> = requests(&r.root, HELD)
        .unwrap()
        .iter()
        .map(|n| get(&r.path(HELD).join(n))["content"].clone())
        .collect();
    held.sort_by_key(Value::to_string);
    assert_eq!(held, ["first", "second"]);
    assert!(requests(&r.root, PENDING).unwrap().is_empty());
    assert!(requests(&r.root, CLAIMED).unwrap().is_empty());
}

#[test]
fn rollback_waits_for_a_writer_that_still_holds_the_relay() {
    let mut r = Rehearsal::new();
    takeover(&r.root, &mut r.manager).unwrap();
    collect(&r.root, &mut r.manager).unwrap();
    let checkpoint = fs::read(r.path(CHECKPOINT)).unwrap();
    let writer = Session::acquire(&r.path("relay")).unwrap();
    for _ in 0..2 {
        assert_eq!(rollback(&r.root, &mut r.manager).err(), Some(Error::Busy));
        for role in [Role::Legacy, Role::Achan] {
            assert!(r.manager.status(role).unwrap().quiet());
        }
        r.sending_off();
        assert_eq!(fs::read(r.path(CHECKPOINT)).unwrap(), checkpoint);
        r.blocked("unfinished_rollback");
    }
    drop(writer);
    // From the pause on, no other writer can get in.
    let relay = r.path("relay");
    let mut owned = Vec::new();
    let mut watch = |step: &str| {
        for path in ["local", "bus"] {
            let dir = File::open(relay.join(path)).unwrap();
            if Lock::acquire(dir).err() == Some(Error::Busy) {
                owned.push(step.to_owned());
            }
        }
        Ok(())
    };
    let found = rollback_checked(&r.root, &mut r.manager, &mut watch).unwrap();
    assert_eq!(found.phase, Phase::RolledBack);
    for step in &ROLLBACK[1..] {
        assert_eq!(owned.iter().filter(|s| s == step).count(), 2, "{step}");
    }
    assert_eq!(hashes(&get(&r.path(CHECKPOINT))).len(), 2);
}

#[test]
fn rollback_never_restarts_without_a_current_checkpoint() {
    type Change = fn(&Rehearsal, &[u8]);
    let damage: [(&str, Change); 3] = [
        ("checkpoint", |r, _| {
            fs::remove_file(r.path(CHECKPOINT)).unwrap()
        }),
        ("incompatible_protocol", |r, _| {
            r.edit(CHECKPOINT, "/protocol", json!("kakao-relay/v9"))
        }),
        ("older_checkpoint", |r, old| {
            fs::write(r.path(CHECKPOINT), old).unwrap()
        }),
    ];
    for exported in [true, false] {
        for (reason, change) in damage {
            let mut r = Rehearsal::new();
            let old = fs::read(r.path(CHECKPOINT)).unwrap();
            if exported {
                takeover(&r.root, &mut r.manager).unwrap();
                collect(&r.root, &mut r.manager).unwrap();
                let mut stop = stop_at("exported");
                assert!(rollback_checked(&r.root, &mut r.manager, &mut stop).is_err());
            } else if reason == "older_checkpoint" {
                continue;
            } else {
                let mut stop = stop_at("sending_off");
                assert!(takeover_checked(&r.root, &mut r.manager, &mut stop).is_err());
            }
            let good = fs::read(r.path(CHECKPOINT)).unwrap();
            change(&r, &old);
            let found = rollback(&r.root, &mut r.manager).unwrap();
            assert_eq!(found.phase, Phase::Held, "{reason}");
            r.blocked(reason);
            for role in [Role::Legacy, Role::Achan] {
                assert!(r.manager.status(role).unwrap().quiet(), "{reason}");
            }
            fs::write(r.path(CHECKPOINT), good).unwrap();
            let found = rollback(&r.root, &mut r.manager).unwrap();
            assert_eq!(found.phase, Phase::RolledBack, "{reason}");
        }
    }
}

#[test]
fn rollback_before_the_import_creates_no_binding() {
    let mut r = Rehearsal::new();
    let mut stop = |step: &str| {
        if step == "requests_held" {
            Err(Error::Storage)
        } else {
            Ok(())
        }
    };
    assert!(takeover_checked(&r.root, &mut r.manager, &mut stop).is_err());
    let found = rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(found.phase, Phase::RolledBack);
    assert!(!r.path("relay/local/binding.json").exists());
}

#[test]
fn rollback_keeps_the_room_that_the_next_live_cycle_begins_with() {
    let mut r = Rehearsal::new();
    r.live();
    let mut rooms = get(&r.path(SETTINGS))["rooms"].clone();
    let mut beta = rooms[0].clone();
    beta["name"] = json!("Fixture B");
    beta["chat_id"] = json!("fixture-beta");
    beta["slug"] = json!("beta");
    rooms.as_array_mut().unwrap().push(beta);
    r.edit(SETTINGS, "/rooms", rooms.clone());
    r.edit(CHECKPOINT, "/rooms", rooms);
    takeover(&r.root, &mut r.manager).unwrap();
    // The first batch was full. The one after the next takeover was not.
    let cases = [
        (Some("beta"), 9, ["beta", "alpha"]),
        (None, 20, ["alpha", "beta"]),
    ];
    for (resume, cycles, order) in cases {
        r.reseal(|state| {
            state.health.cycles += 1;
            state.resume = resume.map(String::from);
        });
        rollback(&r.root, &mut r.manager).unwrap();
        // The old relay works, so the next takeover imports its checkpoint.
        r.edit(CHECKPOINT, "/counts/cycles", json!(cycles));
        for step in ["import_planned", "import_written"] {
            let stopped = takeover_checked(&r.root, &mut r.manager, &mut stop_at(step));
            assert_eq!(stopped.err(), Some(Error::Storage), "{step}");
        }
        takeover(&r.root, &mut r.manager).unwrap();
        let (config, state) = loaded(&r.path("relay"));
        assert_eq!(state.resume.as_deref(), resume);
        let rooms = config.rooms_from(state.resume.as_deref());
        assert_eq!(rooms.iter().map(|r| &*r.slug).collect::<Vec<_>>(), order);
    }
}

#[test]
fn rollback_accepts_a_live_root_and_never_replays_into_it() {
    // An old relay without a finished cycle leaves no time to report.
    for first in [FIRST, 0] {
        let mut r = Rehearsal::new();
        if first == 0 {
            r.edit(CHECKPOINT, "/last_tick_ms", json!(0));
            r.edit(CHECKPOINT, "/last_cycle_finished", Value::Null);
            r.edit(CHECKPOINT, "/claims/last_ms", json!(0));
            r.edit(CHECKPOINT, "/claims/interval_ms", Value::Null);
        }
        r.live();
        let original = get(&r.path(CHECKPOINT));
        assert!(r.preview().compatible, "{:?}", r.preview());
        assert_eq!(
            takeover(&r.root, &mut r.manager).unwrap().phase,
            Phase::Active
        );
        r.one_writer();
        r.sending_off();
        // The bus reports the pause before anyone can start a cycle.
        let status = get(&r.path("relay/bus/status/relay.json"));
        assert_eq!(status["state"], "paused");
        assert_eq!(status["heartbeat_at"].is_null(), first == 0);

        // There is nothing to collect from. The refusal stops no service,
        // changes no relay state and writes no journal.
        let found = preview_collection(&r.root, &r.manager).unwrap();
        assert_eq!(found.blockers, ["relay_config"]);
        let before = tree(&r.root);
        let journal = r.path(JOURNAL);
        let written = fs::metadata(&journal).unwrap().ino();
        assert_eq!(
            collect(&r.root, &mut r.manager).err(),
            Some(Error::Recording)
        );
        assert!(tree(&r.root) == before);
        assert_eq!(fs::metadata(&journal).unwrap().ino(), written);
        assert!(r.manager.status(Role::Achan).unwrap().running);

        // A late receipt is evidence even on this refusal. Only the
        // takeover journal may change, and the relay never sends again.
        set(
            &r.path(DONE).join("maybe.json"),
            &json!({"schema":"kakao-send/v1","id":"maybe"}),
        );
        let before = tree(&r.path("relay"));
        let mut expected = get(&journal);
        assert_eq!(expected["sends"]["maybe"], false);
        expected["sends"]["maybe"] = json!(true);
        assert_eq!(
            collect(&r.root, &mut r.manager).err(),
            Some(Error::Recording)
        );
        assert_eq!(get(&journal), expected);
        assert!(tree(&r.path("relay")) == before);
        assert!(r.manager.status(Role::Achan).unwrap().running);

        // The operator resumed it. The gate pauses it again without a time.
        let relay = r.path("relay");
        assert_eq!(Session::acquire(&relay).err(), Some(Error::LiveRoot));
        let (session, ()) = Session::acquire_after(&relay, |_| Ok(())).unwrap();
        let (config, mut state) = loaded(&relay);
        state.set_pause(&config, &session, false, false).unwrap();
        drop(session);
        // A first start is achan's own. The old relay would not read it.
        r.reseal(|state| assert!(state.claims.started(state.last_tick_ms)));
        let found = rollback(&r.root, &mut r.manager).unwrap();
        assert_eq!(found.phase, Phase::RolledBack);
        let status = get(&r.path("relay/bus/status/relay.json"));
        assert_eq!(
            (&status["state"], &status["send_enabled"]),
            (&json!("paused"), &json!(false))
        );
        assert!(loaded(&relay).1.health.paused);
        let rolled = get(&r.path(CHECKPOINT));
        assert_eq!(rolled["claims"], original["claims"]);
        for key in ["counts", "dedupe", "last_tick_ms", "rooms"] {
            assert_eq!(rolled[key], original[key], "{key}");
        }
        assert_eq!(r.manager.sends(), 0);

        // The old relay reports itself again, without another cycle. Achan's
        // own state did not change, but the bus says again that it is paused.
        let shown = r.path("relay/bus/status/relay.json");
        let old = json!({"state":"running", "heartbeat_at":"2026-01-10T11:50:00+09:00"});
        set(&shown, &old);
        assert_eq!(
            takeover(&r.root, &mut r.manager).unwrap().phase,
            Phase::Active
        );
        let status = get(&shown);
        assert_eq!(status["state"], "paused");
        assert_eq!(status["send_enabled"], false);
        assert_ne!(status["heartbeat_at"], old["heartbeat_at"]);
        assert_eq!(status["heartbeat_at"].is_null(), first == 0);
    }
}

#[test]
fn rollback_leaves_the_requests_of_a_recorded_relay_alone() {
    // No recorded run reads one, so none can say anything about it.
    let mut r = Rehearsal::new();
    let files = [REQUEST, TAKEN].map(|name| r.path("relay/local").join(name));
    for file in &files {
        fs::write(file, r#"{"paused":true}"#).unwrap();
    }
    let kept = || files.iter().all(|file| file.exists());
    takeover(&r.root, &mut r.manager).unwrap();
    assert!(kept());
    let found = rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(found.phase, Phase::RolledBack);
    assert!(kept());
    assert_eq!(get(&r.path(CHECKPOINT))["claims"]["paused"], false);
    takeover(&r.root, &mut r.manager).unwrap();
    assert!(kept());
}

#[test]
fn rollback_applies_no_request_for_another_owner() {
    const PAUSE: &str = r#"{"paused":true}"#;
    const RESUME: &str = r#"{"paused":false}"#;
    // The older of two requests does not count.
    for (requests, pauses) in [
        (vec![(REQUEST, RESUME)], false),
        (vec![(TAKEN, RESUME)], false),
        (vec![(REQUEST, RESUME), (TAKEN, PAUSE)], false),
        (vec![(REQUEST, PAUSE)], true),
        (vec![(TAKEN, PAUSE)], true),
        (vec![(REQUEST, PAUSE), (TAKEN, RESUME)], true),
        (vec![(REQUEST, "{")], true),
    ] {
        for resumed in [false, true] {
            let mut r = Rehearsal::new();
            r.live();
            let local = r.path("relay/local");
            let leave = || {
                for (name, text) in &requests {
                    fs::write(local.join(name), text).unwrap();
                }
            };
            let none = || {
                [REQUEST, TAKEN]
                    .iter()
                    .all(|name| !local.join(name).exists())
            };
            let relay = r.path("relay");
            // From before the first takeover.
            leave();
            takeover(&r.root, &mut r.manager).unwrap();
            assert!(none() && loaded(&relay).1.claims.paused, "{requests:?}");
            if resumed {
                let (session, ()) = Session::acquire_after(&relay, |_| Ok(())).unwrap();
                let (config, mut state) = loaded(&relay);
                state.set_pause(&config, &session, false, false).unwrap();
            }
            leave();
            let found = rollback(&r.root, &mut r.manager).unwrap();
            assert_eq!(found.phase, Phase::RolledBack, "{requests:?}");
            assert!(none(), "{requests:?}");
            let old = get(&r.path(CHECKPOINT));
            assert_eq!(old["claims"]["paused"], pauses, "{requests:?} {resumed}");
            leave();
            takeover(&r.root, &mut r.manager).unwrap();
            assert!(none() && loaded(&relay).1.claims.paused, "{requests:?}");
        }
    }
}

/// A `pause` or `resume` that comes while a gate has the root.
fn refused(relay: &Path, action: RelayAction) {
    let mut other = super::live::Collector::new(
        || -> Result<u64> { panic!("clock") },
        |_: &Pin, _: &mut dyn FnMut() -> bool| panic!("helper"),
        |_| {},
    );
    let answer = other.command(relay, action, &mut || false);
    assert_eq!(answer.err(), Some(Error::Busy), "{action:?}");
    for name in [REQUEST, TAKEN] {
        assert!(!relay.join("local").join(name).exists(), "{action:?}");
    }
}

/// Neither owner may find a request that came while the other one was stopped.
#[test]
fn no_request_is_left_while_a_gate_changes_the_owner() {
    let mut r = Rehearsal::new();
    r.live();
    let relay = r.path("relay");
    let taken = |path: &Path| Lock::acquire(File::open(path).unwrap()).is_err();
    let mut free = Vec::new();
    let mut watch = |step: &str| {
        let owned = taken(&relay.join("local"));
        // Whoever cannot get the root could only leave a request.
        assert_eq!(taken(&relay), owned, "{step}");
        if !owned {
            free.push(step.to_owned());
        } else {
            refused(&relay, RelayAction::Pause);
            refused(&relay, RelayAction::Resume);
        }
        for name in [REQUEST, TAKEN] {
            assert!(!relay.join("local").join(name).exists(), "{step}");
        }
        Ok(())
    };
    takeover_checked(&r.root, &mut r.manager, &mut watch).unwrap();
    rollback_checked(&r.root, &mut r.manager, &mut watch).unwrap();
    // The old relay may still write at first, and Achan runs in the end.
    assert_eq!(
        free,
        ["previewed", "journal", "achan_started", "active", "journal"]
    );
    assert!(!taken(&relay));
}

/// The start of Achan can still fail and give the root back to the old relay.
#[test]
fn no_request_is_left_while_a_gate_starts_achan() {
    let r = Rehearsal::new();
    r.live();
    let mut manager = Failing {
        inner: manage(&r.root).unwrap(),
        at: "asked",
        role: Role::Achan,
        started: false,
    };
    takeover(&r.root, &mut manager).unwrap();
    assert!(manager.started);
    // Then the root is free again.
    drop(Lock::acquire(File::open(r.path("relay")).unwrap()).unwrap());
}

#[test]
fn a_live_root_paused_before_its_first_read_reports_never() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for name in ["bus", "local"] {
        fs::create_dir(root.join(name)).unwrap();
    }
    fs::write(root.join(".achan-relay"), b"achan-relay-live/v1\n").unwrap();
    let mut settings: Value = serde_json::from_slice(RUNTIME).unwrap();
    settings["schema"] = json!("achan-relay-runtime/v2");
    settings.as_object_mut().unwrap().remove("ticks").unwrap();
    settings["live"] = json!({});
    set(&root.join("local/runtime.json"), &settings);
    fs::write(root.join(".achan-kakao"), b"achan-kakao/v1\n").unwrap();
    fs::write(
        root.join("workspace.config.yaml"),
        include_bytes!("../../../tests/fixtures/io/kakao/workspace.config.yaml"),
    )
    .unwrap();
    fs::write(
        root.join("kakao.json"),
        include_bytes!("../../../tests/fixtures/io/kakao/kakao.json"),
    )
    .unwrap();

    let (session, ()) = Session::acquire_after(&root, |_| Ok(())).unwrap();
    let (config, mut state) = loaded(&root);
    state.set_pause(&config, &session, true, false).unwrap();
    drop(session);
    // The checkpoint keeps its own form, and loads again.
    assert_eq!(loaded(&root).1.health.heartbeat_at, "");

    let path = root.join("bus/status/relay.json");
    let written = get(&path);
    let heartbeat = |status: &Value| {
        set(&path, status);
        let health = achan_core::io::kakao::health(&root).unwrap();
        assert_eq!(health.heartbeat_age_seconds, None);
        health.heartbeat
    };
    assert_eq!(written["state"], "paused");
    assert_eq!(written.get("heartbeat_at"), Some(&Value::Null));
    assert_eq!(heartbeat(&written), "never");

    // Nothing else without a time passes for a relay that is known to wait.
    let with = |key: &str, value: Value| {
        let mut status = written.clone();
        status[key] = value;
        status
    };
    assert_eq!(heartbeat(&with("state", json!("running"))), "invalid");
    assert_eq!(heartbeat(&with("heartbeat_at", json!(""))), "invalid");
    let mut missing = written.clone();
    missing.as_object_mut().unwrap().remove("heartbeat_at");
    assert_eq!(heartbeat(&missing), "invalid");
}

#[test]
fn a_session_refuses_a_marker_that_changed_after_the_check() {
    let r = Rehearsal::new();
    fs::remove_file(r.path("relay/local/incumbent.running")).unwrap();
    let root = Root::open(&r.root).unwrap();
    let path = root.relay_path();
    for (marker, live) in [
        (&b"achan-relay-live/v1\n"[..], false),
        (b"achan-relay-fixture/v1\n", true),
    ] {
        fs::write(r.path("relay/.achan-relay"), marker).unwrap();
        let locks = root.relay_locks().unwrap();
        let before = tree(&r.root);
        let adopted = Session::adopt(&path, &root.relay.root, locks, true, live);
        let refused = adopted.err().map(|(error, _)| error);
        assert_eq!(refused, Some(Error::Marker));
        assert!(tree(&r.root) == before);
    }
}

#[test]
fn rollback_refuses_a_marker_of_the_other_kind() {
    for live_marker in [true, false] {
        let mismatch = |r: &Rehearsal| {
            if live_marker {
                fs::write(r.path("relay/.achan-relay"), b"achan-relay-live/v1\n").unwrap();
            } else {
                r.live_settings();
            }
        };
        let mut r = Rehearsal::new();
        mismatch(&r);
        r.blocked("relay_marker");
        let before = tree(&r.root);
        assert_eq!(
            takeover(&r.root, &mut r.manager).err(),
            Some(Error::Blocked)
        );
        assert!(tree(&r.root) == before);

        // Under a running owner it is a hold, as for any wrong marker.
        let mut r = Rehearsal::new();
        takeover(&r.root, &mut r.manager).unwrap();
        mismatch(&r);
        assert!(collect(&r.root, &mut r.manager).is_err());
        let found = r.preview();
        assert_eq!(found.phase, Phase::Held);
        assert!(found.blockers.contains(&"relay_marker"), "{found:?}");
        assert!(!r.manager.status(Role::Achan).unwrap().running);

        // A rollback stops both services. The pause is not written into a
        // root whose kind is in doubt. Only the send queue changes: it is
        // switched off and a late request is taken out.
        let mut r = Rehearsal::new();
        takeover(&r.root, &mut r.manager).unwrap();
        collect(&r.root, &mut r.manager).unwrap();
        mismatch(&r);
        set(&r.path(SWITCH), &json!({"enabled":true}));
        r.request("late");
        let mut before = tree(&r.path("relay"));
        before.insert(r.path(SWITCH), b"{\"enabled\":false}\n".to_vec());
        before.remove(&r.path(PENDING).join("late.json")).unwrap();
        let found = rollback(&r.root, &mut r.manager).unwrap();
        assert_eq!(found.phase, Phase::Held);
        assert!(found.blockers.contains(&"relay_marker"), "{found:?}");
        assert!(tree(&r.path("relay")) == before);
        assert_eq!(r.held(), ["late.json"]);
        for role in [Role::Legacy, Role::Achan] {
            assert!(!r.manager.status(role).unwrap().running);
        }
        r.sending_off();
    }
}

#[test]
fn rollback_preview_checks_import_prerequisites_before_anything_stops() {
    let mut r = Rehearsal::new();
    fs::remove_file(r.path("relay/.achan-relay")).unwrap();
    r.blocked("relay_marker");
    let before = tree(&r.root);
    assert_eq!(
        takeover(&r.root, &mut r.manager).err(),
        Some(Error::Blocked)
    );
    assert_eq!(tree(&r.root), before);
}

#[test]
fn rollback_lock_is_released_while_a_copied_descriptor_is_open() {
    let r = Rehearsal::new();
    let held = lock(&r.root).unwrap();
    assert_eq!(lock(&r.root).err(), Some(Error::Busy));
    let copy = held.0.try_clone().unwrap();
    drop(held);
    assert!(lock(&r.root).is_ok());
    drop(copy);
}

#[test]
fn rollback_repeated_after_the_restart_keeps_what_the_old_relay_did_since() {
    let mut r = Rehearsal::new();
    takeover(&r.root, &mut r.manager).unwrap();
    collect(&r.root, &mut r.manager).unwrap();
    let mut stop = |step: &str| {
        if step == "legacy_started" {
            Err(Error::Storage)
        } else {
            Ok(())
        }
    };
    assert!(rollback_checked(&r.root, &mut r.manager, &mut stop).is_err());
    r.edit(CHECKPOINT, "/counts/cycles", json!(9));
    let found = rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(found.phase, Phase::RolledBack);
    assert_eq!(get(&r.path(CHECKPOINT))["counts"]["cycles"], 9);
    r.sending_off();
}

#[test]
fn rollback_stops_an_old_relay_that_starts_with_sending_on() {
    let mut r = Rehearsal::new();
    takeover(&r.root, &mut r.manager).unwrap();
    r.request("late");
    let config = r.path(CONFIG);
    let mut flip = |step: &str| {
        if step == "verified_off" {
            set(&config, &json!({"send_enabled":true}));
        }
        Ok(())
    };
    let result = rollback_checked(&r.root, &mut r.manager, &mut flip);
    assert_eq!(result.err(), Some(Error::Forbidden));
    assert_eq!(r.preview().phase, Phase::Held);
    assert!(r.manager.status(Role::Legacy).unwrap().quiet());
    r.sending_off();
    // The waiting request was already out of reach.
    assert_eq!(r.manager.sends(), 0);
    let found = rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(found.phase, Phase::RolledBack);
    r.sending_off();
}

#[test]
fn rollback_restores_the_newest_deliberate_pause() {
    for (collected, paused, expected) in [
        (false, false, false),
        (false, true, true),
        (true, false, true),
    ] {
        let mut r = Rehearsal::new();
        r.edit(CHECKPOINT, "/claims/paused", json!(paused));
        takeover(&r.root, &mut r.manager).unwrap();
        if collected {
            collect(&r.root, &mut r.manager).unwrap();
            run(&r.path("relay"), RelayAction::Pause).unwrap();
        }
        rollback(&r.root, &mut r.manager).unwrap();
        assert_eq!(get(&r.path(CHECKPOINT))["claims"]["paused"], expected);
    }
}

#[test]
fn rollback_holds_requests_byte_for_byte() {
    let mut r = Rehearsal::new();
    let pending = r.path(PENDING);
    fs::create_dir_all(&pending).unwrap();
    fs::write(pending.join("raw.json"), [0xff, b'x']).unwrap();
    takeover(&r.root, &mut r.manager).unwrap();
    // The same name with other bytes is kept as separate evidence.
    r.request("raw");
    rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(r.held(), ["raw.json", "raw.json"]);
    let raw = requests(&r.root, HELD)
        .unwrap()
        .iter()
        .map(|n| get(&r.path(HELD).join(n)))
        .any(|held| held["content"] == json!([255, 120]));
    assert!(raw);
}

#[test]
fn rollback_from_a_hold_continues_after_reconciliation() {
    let mut r = Rehearsal::new();
    takeover(&r.root, &mut r.manager).unwrap();
    collect(&r.root, &mut r.manager).unwrap();
    let saved = fs::read(r.path(CHECKPOINT)).unwrap();
    r.edit(CHECKPOINT, "/future", json!("newer"));
    assert_eq!(
        rollback(&r.root, &mut r.manager).unwrap().phase,
        Phase::Held
    );
    r.blocked("older_checkpoint");
    fs::write(r.path(CHECKPOINT), saved).unwrap();
    let found = rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(found.phase, Phase::RolledBack);
    assert!(r.preview().blockers.is_empty());
    assert_eq!(hashes(&get(&r.path(CHECKPOINT))).len(), 2);
    r.sending_off();
}

#[test]
fn rollback_carries_file_claims_and_never_repeats_a_save() {
    let mut r = Rehearsal::new();
    let files: Value = serde_json::from_slice(FILES).unwrap();
    let runtime = r.path("relay/local/runtime.json");
    let mut doc = get(&runtime);
    let message = r.path(MESSAGE);
    let mut envelope = get(&message);
    envelope["message"]["attachments"] = json!([{"type":"file","name":"sample.txt","path":null}]);
    set(&message, &envelope);
    let mut third = doc["ticks"][1].clone();
    // The Save times out under the new owner. Its outcome is uncertain.
    doc["ticks"][1]["scans"][0]["files"] = json!([files[0]]);
    set(&runtime, &doc);
    takeover(&r.root, &mut r.manager).unwrap();
    assert_eq!(collect(&r.root, &mut r.manager).unwrap().pending_files, 1);
    // An older ledger would forget the uncertain Save.
    let ledger = r.path("relay/local/file-claims.json");
    let newest = fs::read(&ledger).unwrap();
    let mut old = get(&ledger);
    old[1]["pending"] = json!({});
    let value: Value = old[1].clone();
    fs::write(&ledger, old.to_string()).unwrap();
    assert!(files::export(&fs::read(&ledger).unwrap()).is_err());
    let session = Session::acquire(&r.path("relay")).unwrap();
    files::import(&session, &value, &mut || Ok(())).unwrap();
    drop(session);
    // A run without new ticks must not record the older ledger as newest.
    assert_eq!(
        collect(&r.root, &mut r.manager).err(),
        Some(Error::Checkpoint)
    );
    r.blocked("forward_state");
    assert_eq!(collect(&r.root, &mut r.manager).err(), Some(Error::Blocked));
    lost(&mut r, "older ledger");
    fs::write(&ledger, newest).unwrap();
    rollback(&r.root, &mut r.manager).unwrap();
    let claims = get(&r.path(CHECKPOINT))["file_claims"].clone();
    assert_eq!(claims["pending"].as_object().unwrap().len(), 1);
    assert_eq!(r.preview().files_pending, 1);
    let manifest = r.path("relay/bus/media/captured.jsonl");
    assert!(!manifest.exists());

    // Back under achan, a repeated Save is skipped and one confirmation lands.
    let at = third["at_ms"].as_u64().unwrap() + 60_000;
    third["at_ms"] = json!(at);
    third["scans"][0]["scan_id"] = json!(3);
    third["scans"][0]["observation"]["scan_id"] = json!(3);
    third["scans"][0]["observation"]["observed_ms"] = json!(at - 100);
    third["scans"][0]["files"] = json!([files[1]]);
    doc["ticks"].as_array_mut().unwrap().push(third);
    set(&runtime, &doc);
    takeover(&r.root, &mut r.manager).unwrap();
    // A confirmation whose published line is gone again is not recorded, and
    // neither is one whose manifest can no longer be evidence at all.
    let before = tree(&r.root);
    for damage in ["missing", "oversized", "link"] {
        let result = collect_checked(&r.root, &mut r.manager, &mut |step| {
            if step == "ran" {
                fs::remove_file(&manifest).unwrap();
                match damage {
                    "oversized" => {
                        let file = fs::File::create(&manifest).unwrap();
                        file.set_len(8 * 1024 * 1024 + 1).unwrap();
                    }
                    "link" => symlink("elsewhere", &manifest).unwrap(),
                    _ => {}
                }
            }
            Ok(())
        });
        assert_eq!(result.err(), Some(Error::Checkpoint), "{damage}");
        assert_eq!(r.preview().phase, Phase::Held, "{damage}");
        r.blocked("file_evidence");
        for role in [Role::Legacy, Role::Achan] {
            assert!(r.manager.status(role).unwrap().quiet(), "{damage}");
        }
        let _ = fs::remove_file(&manifest);
        r.rewind(&before);
    }
    // A read that can be repeated is no evidence.
    let mode = |bits| {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&manifest, fs::Permissions::from_mode(bits)).unwrap();
    };
    let result = collect_checked(&r.root, &mut r.manager, &mut |step| {
        if step == "ran" {
            mode(0o000);
        }
        Ok(())
    });
    mode(0o600);
    assert_eq!(result.err(), Some(Error::Storage));
    assert_eq!(r.preview().phase, Phase::Active);
    r.rewind(&before);
    assert_eq!(collect(&r.root, &mut r.manager).unwrap().pending_files, 0);
    let once = fs::read(&manifest).unwrap();
    assert_eq!(once.iter().filter(|b| **b == b'\n').count(), 1);

    // A completion counts even while the manifest is missing, both before the
    // stop and after it.
    let before = tree(&r.root);
    let done = r.path(DONE).join("maybe.json");
    let completed = json!({"schema":"kakao-send/v1","id":"maybe"});
    for early in [true, false] {
        fs::remove_file(&manifest).unwrap();
        if early {
            set(&done, &completed);
        }
        let result = rollback_checked(&r.root, &mut r.manager, &mut |step| {
            if step == "sending_off" && early {
                fs::write(&manifest, &once).unwrap();
                fs::remove_file(&done).unwrap();
            } else if step == "sending_off" {
                set(&done, &completed);
            }
            Ok(())
        });
        assert_eq!(result.unwrap().phase, Phase::Held, "{early}");
        if !early {
            r.blocked("file_evidence");
            fs::write(&manifest, &once).unwrap();
            fs::remove_file(&done).unwrap();
        }
        r.blocked("send_evidence");
        let again = rollback(&r.root, &mut r.manager).unwrap();
        assert_eq!(again.phase, Phase::Held, "{early}");
        r.rewind(&before);
    }
    rollback(&r.root, &mut r.manager).unwrap();
    takeover(&r.root, &mut r.manager).unwrap();
    collect(&r.root, &mut r.manager).unwrap();
    assert_eq!(fs::read(&manifest).unwrap(), once);
    assert_eq!(r.manager.sends(), 0);
}

#[test]
fn rollback_counts_an_uncertain_verified_attempt_and_leaves_it_alone() {
    let mut r = Rehearsal::new();
    takeover(&r.root, &mut r.manager).unwrap();
    let id = "abcdef12-1234-4123-8123-0123456789ab";
    let marker = r
        .path("relay/local/verified-v1")
        .join(format!("{id}.in-flight"));
    fs::create_dir_all(marker.parent().unwrap()).unwrap();
    let fingerprint = format!("sha256:{}", "0".repeat(64));
    fs::write(&marker, &fingerprint).unwrap();
    let found = rollback(&r.root, &mut r.manager).unwrap();
    // One old marker and one verified marker, neither with a result.
    assert_eq!(found.sends_uncertain, 2);
    assert_eq!(fs::read(&marker).unwrap(), fingerprint.as_bytes());
    // Until a result matches, neither the marker nor its content may change.
    fs::write(&marker, format!("sha256:{}", "1".repeat(64))).unwrap();
    r.blocked("send_evidence");
    fs::remove_file(&marker).unwrap();
    r.blocked("send_evidence");
    fs::write(&marker, &fingerprint).unwrap();
    let result = marker.with_file_name(format!("{id}.result.json"));
    for (status, count) in [
        (Sent::Uncertain, 2),
        (Sent::Confirmed, 1),
        (Sent::Refused, 1),
    ] {
        fs::write(&result, completion(id, &fingerprint, status).unwrap()).unwrap();
        let found = r.preview();
        assert_eq!(found.sends_uncertain, count);
        assert!(found.compatible, "{found:?}");
    }
    fs::write(&result, b"{}").unwrap();
    r.blocked("send_evidence");
    fs::write(
        &result,
        completion(id, &fingerprint, Sent::Refused).unwrap(),
    )
    .unwrap();
    fs::remove_file(&marker).unwrap();
    r.blocked("send_evidence");
    // Once the matching result was recorded, both may go, but not go back.
    fs::write(&marker, &fingerprint).unwrap();
    takeover(&r.root, &mut r.manager).unwrap();
    fs::remove_file(&result).unwrap();
    r.blocked("send_evidence");
    fs::remove_file(&marker).unwrap();
    rollback(&r.root, &mut r.manager).unwrap();
    assert!(r.preview().compatible, "{:?}", r.preview());
    assert_eq!(r.manager.sends(), 0);
}

#[test]
fn rollback_steps_are_serialized_and_stay_in_the_marked_root() {
    let mut r = Rehearsal::new();
    let held = File::open(&r.root).unwrap();
    held.try_lock().unwrap();
    assert_eq!(takeover(&r.root, &mut r.manager).err(), Some(Error::Busy));
    held.unlock().unwrap();
    assert_eq!(
        rollback(&r.root, &mut r.manager).err(),
        Some(Error::Conflict)
    );
    assert_eq!(collect(&r.root, &mut r.manager).err(), Some(Error::Blocked));
    let outside = tempfile::tempdir().unwrap();
    fs::remove_dir(r.path(HELD)).unwrap();
    symlink(outside.path(), r.path(HELD)).unwrap();
    assert_eq!(
        takeover(&r.root, &mut r.manager).err(),
        Some(Error::Isolation)
    );
    fs::remove_file(r.path(".achan-rehearsal")).unwrap();
    assert_eq!(manage(&r.root).err(), Some(Error::Marker));
}

// The ownership gate, by class. Each case interrupts one step, changes the
// evidence or adds a request while nothing runs, and repeats the command.

#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    /// Older than the last transfer, then older than what was last accepted.
    OlderCheckpoint,
    RecentCheckpoint,
    OlderRelay,
    Advanced,
    Missing,
    Late,
}
use Change::*;

const PROGRESS_FILES: [&str; 2] = [PROGRESS, LEDGER];

/// Copies that an earlier point in the same story left behind.
#[derive(Default)]
struct Earlier {
    checkpoint: Vec<u8>,
    recent: Vec<u8>,
    relay: [Option<Vec<u8>>; 2],
}

impl Rehearsal {
    fn record(&self) -> Option<Evidence> {
        let journal: Option<Journal> = Root::open(&self.root).unwrap().load(JOURNAL).unwrap();
        journal.and_then(|j| j.record)
    }

    fn relay_copy(&self) -> [Option<Vec<u8>>; 2] {
        PROGRESS_FILES.map(|path| fs::read(self.path(path)).ok())
    }

    /// Put the files back in place. The directories keep their identity.
    fn rewind(&mut self, saved: &BTreeMap<PathBuf, Vec<u8>>) {
        for (path, _) in tree(&self.root).into_iter().rev() {
            if saved.contains_key(&path) {
                continue;
            } else if path.is_dir() {
                fs::remove_dir(path).unwrap();
            } else {
                fs::remove_file(path).unwrap();
            }
        }
        for (path, bytes) in saved.iter().filter(|(path, _)| !path.is_dir()) {
            fs::write(path, bytes).unwrap();
        }
        assert_eq!(&tree(&self.root), saved);
        self.manager = manage(&self.root).unwrap();
    }

    /// One more recorded minute with one more message.
    fn add_tick(&self, n: u64) {
        let path = self.path("relay/local/runtime.json");
        let mut doc = get(&path);
        let mut tick = doc["ticks"].as_array().unwrap().last().unwrap().clone();
        let at = tick["at_ms"].as_u64().unwrap() + 60_000;
        tick["at_ms"] = json!(at);
        let scan = &mut tick["scans"][0];
        scan["scan_id"] = json!(10 + n);
        scan["observation"]["scan_id"] = json!(10 + n);
        scan["observation"]["observed_ms"] = json!(at - 100);
        let mut row = scan["rows"][0].clone();
        row["text"] = json!(format!("SYNTHETIC_MORE_{n}"));
        row["sent_at"] = json!(format!("2026-01-10T11:45:{}+09:00", 40 + n));
        scan["rows"].as_array_mut().unwrap().push(row);
        doc["ticks"].as_array_mut().unwrap().push(tick);
        set(&path, &doc);
    }

    /// Change achan's state as achan would, with a valid digest.
    fn reseal(&self, change: impl FnOnce(&mut Progress)) {
        let path = self.path(PROGRESS);
        let mut state: Progress = serde_json::from_value(get(&path)[2].clone()).unwrap();
        change(&mut state);
        fs::write(&path, state.sealed().unwrap()).unwrap();
    }

    /// An ordinary Resume and Run, outside the rehearsal.
    fn advance(&self) -> bool {
        self.add_tick(9);
        let relay = self.path("relay");
        run(&relay, RelayAction::Resume).is_ok() && run(&relay, RelayAction::Run).is_ok()
    }

    /// The old relay collects once more while it owns the bus.
    fn legacy_works(&self) {
        let mut doc = get(&self.path(CHECKPOINT));
        let ring = doc["dedupe"]["rings"]["Fixture A"].as_array_mut().unwrap();
        ring.insert(0, json!("f".repeat(64)));
        doc["counts"]["cycles"] = json!(doc["counts"]["cycles"].as_u64().unwrap() + 1);
        doc["counts"]["messages"] = json!(doc["counts"]["messages"].as_u64().unwrap() + 1);
        doc["dedupe"]["high_water"]["Fixture A"] = json!("2026-01-10T11:45:35+09:00");
        set(&self.path(CHECKPOINT), &doc);
    }

    fn known(&self) -> BTreeSet<String> {
        let mut all = BTreeSet::new();
        if let Ok(bytes) = fs::read(self.path(CHECKPOINT)) {
            all.extend(hashes(&serde_json::from_slice(&bytes).unwrap()));
        }
        if let Ok(bytes) = fs::read(self.path(PROGRESS)) {
            all.extend(hashes(&serde_json::from_slice::<Value>(&bytes).unwrap()[2]));
        }
        all
    }

    /// Returns whether the change was possible at this point.
    fn change(&self, change: Change, earlier: &Earlier) -> bool {
        match change {
            OlderCheckpoint => fs::write(self.path(CHECKPOINT), &earlier.checkpoint).is_ok(),
            RecentCheckpoint => fs::write(self.path(CHECKPOINT), &earlier.recent).is_ok(),
            OlderRelay => {
                if earlier.relay[0].is_none() || !self.path(PROGRESS).exists() {
                    return false;
                }
                for (path, bytes) in PROGRESS_FILES.iter().zip(&earlier.relay) {
                    match bytes {
                        Some(bytes) => fs::write(self.path(path), bytes).unwrap(),
                        None => drop(fs::remove_file(self.path(path))),
                    }
                }
                true
            }
            Advanced => self.advance(),
            Missing => fs::remove_file(self.path(PROGRESS)).is_ok(),
            Late => {
                self.request("late");
                true
            }
        }
    }

    /// The invariant, whatever happened before.
    fn sound(&mut self, before: Option<Evidence>, context: &str) {
        self.one_writer();
        self.manager.poll().unwrap();
        assert_eq!(self.manager.sends(), 0, "{context}");
        let after = self.record();
        if let Some(before) = before {
            let after = after.as_ref().unwrap();
            assert!(before.reached(after), "the record fell: {context}");
        }
        let running =
            [Role::Legacy, Role::Achan].map(|role| self.manager.status(role).unwrap().running);
        let config = Runtime::parse(fs::read(self.path(SETTINGS)).ok()).unwrap();
        let used = if running[0] {
            let (saved, _) = Checkpoint::load(&Root::open(&self.root).unwrap()).unwrap();
            Evidence::of(&saved, &config).unwrap()
        } else if running[1] {
            let (config, state) = loaded(&self.path("relay"));
            let claims = self.path(LEDGER);
            let claims = state
                .file_ledger
                .then(|| files::export(&fs::read(claims).unwrap()).unwrap());
            evidence(&state, claims.as_ref(), &config)
        } else {
            let found = self.preview();
            assert_eq!(found.phase, Phase::Held, "{context}: {found:?}");
            assert!(!found.compatible);
            return;
        };
        assert!(
            after.is_none_or(|record| record.reached(&used)),
            "an owner runs behind the record: {context}"
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Command {
    First,
    Collect,
    Rollback,
    Second,
}

impl Command {
    fn steps(self) -> &'static [&'static str] {
        match self {
            Self::First | Self::Second => &TAKEOVER,
            Self::Collect => &COLLECT,
            Self::Rollback => &ROLLBACK,
        }
    }

    fn run(self, r: &mut Rehearsal, step: &mut impl FnMut(&str) -> Result<()>) -> Result<()> {
        match self {
            Self::First | Self::Second => {
                takeover_checked(&r.root, &mut r.manager, step).map(|_| ())
            }
            Self::Collect => collect_checked(&r.root, &mut r.manager, step).map(|_| ()),
            Self::Rollback => rollback_checked(&r.root, &mut r.manager, step).map(|_| ()),
        }
    }

    /// Everything before this command, and the older copies it leaves.
    fn story(self) -> (Rehearsal, Earlier) {
        let mut r = Rehearsal::new();
        let mut earlier = Earlier {
            checkpoint: fs::read(r.path(CHECKPOINT)).unwrap(),
            ..Earlier::default()
        };
        // Every story starts from work the old relay has already done, so
        // that an older checkpoint exists.
        r.legacy_works();
        earlier.recent = fs::read(r.path(CHECKPOINT)).unwrap();
        if self == Self::First {
            return (r, earlier);
        }
        takeover(&r.root, &mut r.manager).unwrap();
        earlier.relay = r.relay_copy();
        if self == Self::Collect {
            return (r, earlier);
        }
        r.add_tick(1);
        collect(&r.root, &mut r.manager).unwrap();
        if self == Self::Rollback {
            return (r, earlier);
        }
        rollback(&r.root, &mut r.manager).unwrap();
        // Between the last export and what the preview sees.
        earlier.recent = fs::read(r.path(CHECKPOINT)).unwrap();
        let mut doc = get(&r.path(CHECKPOINT));
        doc["counts"]["cycles"] = json!(9);
        set(&r.path(CHECKPOINT), &doc);
        (r, earlier)
    }
}

fn every_step(command: Command, changes: &[Change]) {
    let (mut r, earlier) = command.story();
    let start = tree(&r.root);
    for step in command.steps() {
        for change in changes {
            let context = format!("{command:?} {step} {change:?}");
            r.rewind(&start);
            let stopped = command.run(&mut r, &mut stop_at(step));
            assert_eq!(stopped.err(), Some(Error::Storage), "{context}");
            // Until sending is off, the old relay is still the lawful sender.
            let lawful = command == Command::First && *step == "journal";
            let known = r.known();
            let record = r.record();
            let possible = r.change(*change, &earlier);
            if !lawful {
                r.manager.poll().unwrap();
                assert_eq!(r.manager.sends(), 0, "{context}");
            }
            let newest = if *change == Advanced {
                r.known()
            } else {
                known
            };
            match *step {
                // The command had finished. The next change of owner decides.
                "active" => drop(rollback(&r.root, &mut r.manager)),
                "rolled_back" => {
                    let next = takeover(&r.root, &mut r.manager);
                    if *change == OlderCheckpoint {
                        assert_eq!(next.err(), Some(Error::Blocked), "{context}");
                        r.blocked("older_checkpoint");
                        continue;
                    }
                }
                _ => drop(command.run(&mut r, &mut |_| Ok(()))),
            }
            r.sound(record, &context);
            r.sending_off();
            let phase = r.preview().phase;
            if *change == Late || !possible {
                assert_ne!(phase, Phase::Held, "{context}: {:?}", r.preview());
            }
            if phase != Phase::Held {
                assert!(r.known().is_superset(&newest), "lost work: {context}");
            }
            if *change == Late && r.held().is_empty() {
                // It arrived after the last pass and must simply stay put.
                assert_eq!(r.preview().requests_pending, 1, "{context}");
            }
        }
    }
}

const ALL: [Change; 6] = [
    OlderCheckpoint,
    RecentCheckpoint,
    OlderRelay,
    Advanced,
    Missing,
    Late,
];

#[test]
fn gate_takeover_survives_any_change_at_any_step() {
    every_step(Command::First, &[OlderCheckpoint, Advanced, Missing, Late]);
}

#[test]
fn gate_collect_survives_any_change_at_any_step() {
    every_step(Command::Collect, &ALL);
}

#[test]
fn gate_rollback_survives_any_change_at_any_step() {
    let changes = [OlderCheckpoint, OlderRelay, Advanced, Missing, Late];
    every_step(Command::Rollback, &changes);
}

#[test]
fn gate_second_takeover_survives_any_change_at_any_step() {
    every_step(Command::Second, &ALL);
}

/// What one lost copy must lead to, stated exactly.
#[test]
fn gate_names_the_evidence_that_went_back() {
    let held = |r: &mut Rehearsal, reason: &str| {
        assert_eq!(r.preview().phase, Phase::Held, "{reason}");
        r.blocked(reason);
        for role in [Role::Legacy, Role::Achan] {
            assert!(r.manager.status(role).unwrap().quiet());
        }
    };
    // Older than the last export. The preview already refuses it.
    let (mut r, earlier) = Command::Second.story();
    r.change(OlderCheckpoint, &earlier);
    r.blocked("older_checkpoint");
    let before = tree(&r.root);
    assert_eq!(
        takeover(&r.root, &mut r.manager).err(),
        Some(Error::Blocked)
    );
    assert_eq!(tree(&r.root), before);

    // Still the last export, but older than what the preview accepted.
    let (mut r, earlier) = Command::Second.story();
    let recent = r.path(CHECKPOINT);
    let mut swap = |step: &str| {
        if step == "journal" {
            fs::write(&recent, &earlier.recent).unwrap();
        }
        Ok(())
    };
    takeover_checked(&r.root, &mut r.manager, &mut swap).unwrap();
    held(&mut r, "older_checkpoint");

    // Both copies look like the last transfer, but the record is newer.
    let (mut r, earlier) = Command::Rollback.story();
    r.change(OlderRelay, &earlier);
    rollback(&r.root, &mut r.manager).unwrap();
    held(&mut r, "forward_state");

    // Equal counters with other content cannot be ordered.
    let (mut r, _) = Command::Second.story();
    let mut doc = get(&r.path(CHECKPOINT));
    takeover(&r.root, &mut r.manager).unwrap();
    rollback(&r.root, &mut r.manager).unwrap();
    doc["counts"]["messages"] = json!(1);
    set(&r.path(CHECKPOINT), &doc);
    r.blocked("older_checkpoint");

    // The same holds for failures and schedule claims.
    let (mut r, _) = Command::Second.story();
    takeover(&r.root, &mut r.manager).unwrap();
    rollback(&r.root, &mut r.manager).unwrap();
    r.edit(CHECKPOINT, "/failures", json!({"alpha":1}));
    r.blocked("older_checkpoint");

    // More cycles do not make up for an older tick.
    let record = r.record().unwrap();
    let older = Evidence {
        tick: record.tick - 1,
        cycles: record.cycles + 1,
        ..record.clone()
    };
    assert!(record.reached(&record) && !record.reached(&older));

    // What rollback accepted must not go back while the services stop.
    let (mut r, _) = Command::Rollback.story();
    let copy = r.relay_copy();
    // Nothing on the bus shows this cycle, so only the record can.
    r.reseal(|state| state.health.cycles += 1);
    let files = PROGRESS_FILES.map(|path| r.path(path));
    let mut swap = |step: &str| {
        if step == "journal" {
            fs::write(&files[0], copy[0].as_ref().unwrap()).unwrap();
        }
        Ok(())
    };
    rollback_checked(&r.root, &mut r.manager, &mut swap).unwrap();
    held(&mut r, "forward_state");

    // Changed rooms need a newer revision, also right after an import.
    let (mut r, _) = Command::Collect.story();
    r.reseal(|state| state.overrides = serde_json::from_value(json!({"alpha":"low"})).unwrap());
    assert_eq!(
        collect(&r.root, &mut r.manager).err(),
        Some(Error::Checkpoint)
    );
    held(&mut r, "forward_state");

    // A newer counter with an older message mark is behind as well.
    let (r, _) = Command::Second.story();
    r.edit(
        CHECKPOINT,
        "/dedupe/high_water/Fixture A",
        json!("2026-01-10T11:40:00+09:00"),
    );
    r.edit(CHECKPOINT, "/counts/cycles", json!(20));
    r.blocked("older_checkpoint");

    // A collection on older evidence stops the owner as well.
    let (mut r, earlier) = Command::Rollback.story();
    r.change(OlderRelay, &earlier);
    let bus = tree(&r.path("relay/bus/messages"));
    assert_eq!(
        collect(&r.root, &mut r.manager).err(),
        Some(Error::Checkpoint)
    );
    held(&mut r, "forward_state");
    assert_eq!(tree(&r.path("relay/bus/messages")), bus);

    // The run published a cycle that its state no longer has.
    let (mut r, earlier) = Command::Collect.story();
    assert!(collect_checked(&r.root, &mut r.manager, &mut stop_at("ran")).is_err());
    r.change(OlderRelay, &earlier);
    rollback(&r.root, &mut r.manager).unwrap();
    held(&mut r, "forward_state");

    // Both copies went on after the last transfer.
    let (mut r, _) = Command::Rollback.story();
    r.edit(CHECKPOINT, "/counts/cycles", json!(9));
    // It knows all of achan's messages, so only the double change stops it.
    let state = get(&r.path(PROGRESS))[2].clone();
    r.edit(CHECKPOINT, "/dedupe", state["dedupe"].clone());
    r.edit(CHECKPOINT, "/last_tick_ms", state["last_tick_ms"].clone());
    r.edit(
        CHECKPOINT,
        "/dedupe/high_water/Fixture A",
        json!("2026-01-10T11:50:00+09:00"),
    );
    rollback(&r.root, &mut r.manager).unwrap();
    held(&mut r, "checkpoint_changed");
}

#[test]
fn gate_exports_again_when_the_relay_went_on_after_the_export() {
    for step in ["exported", "verified_off"] {
        let (mut r, _) = Command::Rollback.story();
        assert!(rollback_checked(&r.root, &mut r.manager, &mut stop_at(step)).is_err());
        assert!(r.advance());
        let newest = r.known();
        let found = rollback(&r.root, &mut r.manager).unwrap();
        assert_eq!(found.phase, Phase::RolledBack, "{step}");
        assert!(hashes(&get(&r.path(CHECKPOINT))).is_superset(&newest));
    }
}

#[test]
fn gate_does_not_take_a_pause_or_a_heartbeat_for_new_evidence() {
    // The old relay went on. Achan only paused, resumed and beat.
    let (mut r, _) = Command::Second.story();
    let relay = r.path("relay");
    halt(&mut r.manager, Role::Legacy).unwrap();
    run(&relay, RelayAction::Resume).unwrap();
    run(&relay, RelayAction::Pause).unwrap();
    r.add_tick(3);
    run(&relay, RelayAction::Run).unwrap();
    assert!(r.preview().compatible, "{:?}", r.preview());
    takeover(&r.root, &mut r.manager).unwrap();
    assert_eq!(run(&relay, RelayAction::Status).unwrap().cycles, 9);
}

/// Fails at one point, once, as a manager would.
struct Failing {
    inner: Subject,
    at: &'static str,
    role: Role,
    started: bool,
}

impl Failing {
    fn hit(&self, at: &str, role: Role) -> bool {
        self.at == at && self.role == role
    }
}

impl ServiceManager for Failing {
    fn dir(&self) -> &File {
        self.inner.dir()
    }

    fn identity(&self) -> String {
        self.inner.identity()
    }

    fn status(&self, role: Role) -> Result<Status> {
        if self.started && self.hit("status", role) {
            return Err(Error::Driver);
        }
        self.inner.status(role)
    }

    fn unload(&mut self, role: Role) -> Result<()> {
        self.inner.unload(role)
    }

    fn stop(&mut self, role: Role) -> Result<()> {
        if self.hit("stop", role) {
            return Err(Error::Driver);
        }
        if self.started && self.at == "saved" {
            let journal = get(&self.inner.root.path.join(JOURNAL));
            assert_eq!(journal["phase"], json!("held"));
            assert_eq!(journal["reason"], json!("send_evidence"));
        }
        let result = self.inner.stop(role);
        // The cleanup fails too, after the start has failed.
        if self.started && self.at == "cleanup" {
            return Err(Error::Untrusted);
        }
        result
    }

    fn start(&mut self, role: Role) -> Result<()> {
        if self.hit("before", role) {
            self.started = true;
            return Err(Error::Driver);
        }
        self.inner.start(role)?;
        self.started = true;
        let root = self.inner.root.path.clone();
        if self.role != role {
            return Ok(());
        }
        match self.at {
            "after" | "cleanup" => return Err(Error::Driver),
            "setting" => fs::write(root.join(CONFIG), b"{").unwrap(),
            // The evidence is gone right after a start that succeeded.
            "evidence" if role == Role::Achan => fs::remove_file(root.join(PROGRESS)).unwrap(),
            "evidence" => fs::remove_file(root.join(CHECKPOINT)).unwrap(),
            "done" | "saved" => set(&root.join(DONE).join("maybe.json"), &json!({"id":"other"})),
            // The completion that was there before the start is gone again.
            "undone" => fs::remove_file(root.join(DONE).join("maybe.json")).unwrap(),
            "moved" => fs::rename(&root, root.with_extension("away")).unwrap(),
            "asked" => {
                for action in [RelayAction::Pause, RelayAction::Resume] {
                    refused(&root.join("relay"), action);
                }
            }
            "older" => drop(fs::copy(root.join("older.json"), root.join(CHECKPOINT)).unwrap()),
            _ => {}
        }
        Ok(())
    }
}

#[test]
fn gate_stops_both_and_holds_after_any_failed_start() {
    for role in [Role::Achan, Role::Legacy] {
        for (at, error) in [
            ("before", Error::Driver),
            ("after", Error::Driver),
            ("cleanup", Error::Driver),
            ("status", Error::Driver),
            ("setting", Error::Checkpoint),
            ("evidence", Error::Checkpoint),
            ("done", Error::Checkpoint),
            ("older", Error::Checkpoint),
        ] {
            if (role, at) == (Role::Achan, "older") {
                continue;
            }
            let (mut r, _) = if role == Role::Achan {
                Command::First.story()
            } else {
                Command::Rollback.story()
            };
            r.request("late");
            // Before the export, the old checkpoint is behind the record.
            fs::copy(r.path(CHECKPOINT), r.path("older.json")).unwrap();
            let mut manager = Failing {
                inner: manage(&r.root).unwrap(),
                at,
                role,
                started: false,
            };
            let failed = if role == Role::Achan {
                takeover(&r.root, &mut manager)
            } else {
                rollback(&r.root, &mut manager)
            };
            let error = if (role, at) == (Role::Legacy, "setting") && cannot(DAMAGED) {
                Error::Forbidden
            } else {
                error
            };
            assert_eq!(failed.err(), Some(error), "{role:?} {at}");
            for role in [Role::Legacy, Role::Achan] {
                assert!(!r.manager.status(role).unwrap().running, "{role:?} {at}");
            }
            r.request("later");
            r.manager.poll().unwrap();
            assert_eq!(r.manager.sends() + manager.inner.sends(), 0);
            let found = r.preview();
            assert_eq!(found.phase, Phase::Held, "{role:?} {at}");
            assert!(!found.compatible);
        }
    }
}

#[test]
fn gate_forces_sending_off_even_when_a_stop_fails() {
    let mut r = Rehearsal::new();
    let mut manager = Failing {
        inner: manage(&r.root).unwrap(),
        at: "stop",
        role: Role::Legacy,
        started: false,
    };
    let mut steps = Vec::new();
    let result = takeover_checked(&r.root, &mut manager, &mut |step| {
        steps.push(step.to_owned());
        Ok(())
    });
    assert_eq!(result.err(), Some(Error::Driver));
    assert!(!Root::open(&r.root).unwrap().sending().unwrap());
    // The running copy may still send, so the step was never reached.
    assert_eq!(steps, ["previewed", "journal"]);
    // With a working manager the same command finishes.
    r.request("late");
    takeover(&r.root, &mut r.manager).unwrap();
    assert_eq!(r.manager.sends(), 0);
}

#[test]
fn gate_repeats_a_takeover_that_met_a_busy_writer() {
    let (mut r, _) = Command::Second.story();
    let bus = Lock::acquire(File::open(r.path("relay/bus")).unwrap()).unwrap();
    assert_eq!(takeover(&r.root, &mut r.manager).err(), Some(Error::Busy));
    assert_eq!(r.preview().phase, Phase::TakingOver);
    for role in [Role::Legacy, Role::Achan] {
        assert!(r.manager.status(role).unwrap().quiet());
    }
    r.sending_off();
    drop(bus);
    let found = takeover(&r.root, &mut r.manager).unwrap();
    assert_eq!(found.phase, Phase::Active);

    // A collection that meets one changes nothing.
    let bus = Lock::acquire(File::open(r.path("relay/bus")).unwrap()).unwrap();
    let before = tree(&r.root);
    assert_eq!(collect(&r.root, &mut r.manager).err(), Some(Error::Busy));
    assert_eq!(tree(&r.root), before);
    // A running copy that can send does not get away with it.
    for sender in ["running copy", "queue"] {
        if cannot(&format!("{sender} of Achan")) {
            continue;
        }
        r.rewind(&before);
        obstruct(&r.root, sender, Role::Achan);
        let result = collect(&r.root, &mut r.manager);
        assert_eq!(result.err(), Some(Error::Forbidden), "{sender}");
        r.blocked("sending_on");
        assert!(r.manager.status(Role::Achan).unwrap().quiet());
    }
    drop(bus);
}

#[test]
fn gate_refuses_a_manager_for_another_root() {
    let r = Rehearsal::new();
    let mut other = Rehearsal::new();
    let before = (tree(&r.root), tree(&other.root));
    let refused = Some(Error::Isolation);
    assert_eq!(preview(&r.root, &other.manager).err(), refused);
    assert_eq!(takeover(&r.root, &mut other.manager).err(), refused);
    assert_eq!(collect(&r.root, &mut other.manager).err(), refused);
    assert_eq!(rollback(&r.root, &mut other.manager).err(), refused);
    assert_eq!((tree(&r.root), tree(&other.root)), before);
}

#[test]
fn gate_never_writes_through_a_link() {
    for linked in [JOURNAL, CONFIG, SERVICES, CHECKPOINT] {
        let mut r = Rehearsal::new();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("target");
        let path = r.path(linked);
        if path.exists() {
            fs::rename(&path, &target).unwrap();
        } else {
            fs::write(&target, b"outside").unwrap();
        }
        symlink(&target, &path).unwrap();
        let before = fs::read(&target).unwrap();
        assert!(takeover(&r.root, &mut r.manager).is_err(), "{linked}");
        assert_eq!(fs::read(&target).unwrap(), before, "{linked}");
    }
    // A link that appears under a staging name is never opened or followed.
    let r = Rehearsal::new();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("target");
    fs::write(&target, b"outside").unwrap();
    let old_name = r.path("legacy/config.rehearsal-tmp");
    symlink(&target, &old_name).unwrap();
    Root::open(&r.root).unwrap().force_off().unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"outside");
    // Below the root no path is opened by name.
    let source = include_str!("../src/rollback.rs");
    let code = source.split("#[cfg(test)]").next().unwrap();
    for call in ["fs::", "File::create", "symlink_metadata", ".join("] {
        let lines: Vec<_> = code
            .lines()
            .filter(|l| l.contains(call) && !l.trim_start().starts_with("//"))
            .filter(|l| !l.contains("std::{fs::File"))
            .filter(|l| !l.contains(r#"self.path.join("relay")"#))
            .filter(|l| !l.contains(r#"session.local().join("dedupe.json")"#))
            .collect();
        assert!(lines.is_empty(), "{call}: {lines:?}");
    }
}

#[test]
fn gate_done_file_must_match_its_request() {
    let r = Rehearsal::new();
    assert_eq!(r.preview().sends_uncertain, 1);
    let done = r.path(DONE).join("maybe.json");
    for wrong in [
        json!({}),
        json!({"schema":"kakao-send/v1","id":"other"}),
        json!({"schema":"other","id":"maybe"}),
    ] {
        set(&done, &wrong);
        r.blocked("send_evidence");
        assert_eq!(r.preview().sends_uncertain, 1);
    }
    fs::write(&done, b"").unwrap();
    r.blocked("send_evidence");
    set(&done, &json!({"schema":"kakao-send/v1","id":"maybe"}));
    assert_eq!(r.preview().sends_uncertain, 0);
    assert!(r.preview().compatible);
}

#[test]
fn gate_keeps_the_room_revision_through_an_import() {
    let (mut r, _) = Command::Collect.story();
    // Rooms were changed and changed back.
    r.reseal(|state| state.revision = Some(3));
    collect(&r.root, &mut r.manager).unwrap();
    rollback(&r.root, &mut r.manager).unwrap();
    r.edit(CHECKPOINT, "/counts/cycles", json!(9));
    let found = takeover(&r.root, &mut r.manager).unwrap();
    assert_eq!(found.phase, Phase::Active);
    let state = &get(&r.path(PROGRESS))[2];
    assert_eq!(
        (&state["revision"], &state["health"]["cycles"]),
        (&json!(3), &json!(9))
    );
}

#[test]
fn gate_refuses_an_import_beside_an_unknown_ledger() {
    let (r, _) = Command::Second.story();
    assert!(!r.path(LEDGER).exists());
    fs::write(r.path(LEDGER), b"[]").unwrap();
    r.blocked("file_evidence");
}

#[test]
fn gate_records_a_collection_before_and_after_it_runs() {
    // Before: work from an ordinary run is accepted, then the process dies.
    let (mut r, _) = Command::Collect.story();
    assert!(r.advance());
    assert!(collect_checked(&r.root, &mut r.manager, &mut stop_at("checked")).is_err());
    let cycles = get(&r.path(PROGRESS))[2]["health"]["cycles"].clone();
    assert_eq!(json!(r.record().unwrap().cycles), cycles);
}

#[test]
fn gate_turns_sending_off_again_before_the_old_relay_starts() {
    let (mut r, _) = Command::Rollback.story();
    let setting = r.path(CONFIG);
    let found = rollback_checked(&r.root, &mut r.manager, &mut |step| {
        if step == "exported" {
            set(&setting, &json!({"send_enabled":true}));
        }
        Ok(())
    });
    assert_eq!(found.unwrap().phase, Phase::RolledBack);
    r.sending_off();
}

#[test]
fn gate_does_not_hold_for_contention_or_storage() {
    for error in [Error::Busy, Error::Storage] {
        assert!(matches!(because("checkpoint")(error), Stop::Fail(e) if e == error));
    }
    let held = because("checkpoint")(Error::Checkpoint);
    assert!(matches!(held, Stop::Hold("checkpoint")));
}

/// More cycles never excuse a copy that forgot something still open.
#[test]
fn gate_refuses_a_newer_cycle_that_lost_known_work() {
    let key = "a".repeat(64);
    let claims = |list: &str| {
        let mut value = json!({"pending":{},"completed":{},"manifest_sha":null,"publishing":null});
        value[list][&key] = match list {
            "pending" => json!({"slug":"alpha","proof":"p","stopped_at":FIRST}),
            _ => json!("p"),
        };
        value
    };
    let none = json!({"pending":{},"completed":{},"manifest_sha":null,"publishing":null});
    let mut other = claims("pending");
    other["pending"][&key]["proof"] = json!("q");
    let retry = json!({"Fixture A":["b".repeat(64)]});
    let ring = |r: &Rehearsal, hash: &str| {
        let mut rings = get(&r.path(CHECKPOINT))["dedupe"]["rings"].clone();
        let ring = rings["Fixture A"].as_array_mut().unwrap();
        ring.insert(0, json!(hash));
        rings
    };
    type Edit<'a> = (&'a str, Value);
    let cases: [(&str, Edit, Option<Value>, bool); 11] = [
        (
            "save lost",
            ("/file_claims", claims("pending")),
            Some(none.clone()),
            false,
        ),
        (
            "ledger lost",
            ("/file_claims", claims("pending")),
            Some(Value::Null),
            false,
        ),
        (
            "other proof",
            ("/file_claims", claims("pending")),
            Some(other),
            false,
        ),
        (
            "confirmed",
            ("/file_claims", claims("pending")),
            Some(claims("completed")),
            true,
        ),
        (
            "reopened",
            ("/file_claims", claims("completed")),
            Some(claims("pending")),
            false,
        ),
        (
            "retry lost",
            ("/dedupe/retry", retry.clone()),
            Some(json!({})),
            false,
        ),
        (
            "ring lost",
            ("/dedupe/rings", Value::Null),
            Some(json!({})),
            false,
        ),
        (
            "send lost",
            ("/sends", json!({"maybe":"in_flight"})),
            Some(json!({})),
            false,
        ),
        (
            "send done",
            ("/sends", json!({"maybe":"in_flight"})),
            Some(json!({"maybe":"done"})),
            true,
        ),
        (
            "send reopened",
            ("/sends", json!({"maybe":"done"})),
            Some(json!({"maybe":"in_flight"})),
            false,
        ),
        (
            "done send lost",
            ("/sends", json!({"maybe":"done"})),
            Some(json!({})),
            false,
        ),
    ];
    for (name, (pointer, first), then, kept) in cases {
        let mut r = Rehearsal::new();
        if !first.is_null() {
            r.edit(CHECKPOINT, pointer, first);
        }
        takeover(&r.root, &mut r.manager).unwrap();
        if pointer == "/sends" {
            // Achan's own state must not make the record forget them.
            collect(&r.root, &mut r.manager).unwrap();
        }
        rollback(&r.root, &mut r.manager).unwrap();
        let ledger = fs::read(r.path(LEDGER)).ok();
        r.edit(CHECKPOINT, "/counts/cycles", json!(9));
        r.edit(CHECKPOINT, pointer, then.unwrap());
        let found = r.preview();
        assert_eq!(found.compatible, kept, "{name}: {found:?}");
        if !kept {
            r.blocked(if pointer == "/sends" {
                "send_evidence"
            } else {
                "older_checkpoint"
            });
            let refused = takeover(&r.root, &mut r.manager).err();
            assert_eq!(refused, Some(Error::Blocked), "{name}");
            assert_eq!(fs::read(r.path(LEDGER)).ok(), ledger, "{name}");
        }
    }
    // A retry that was filed moves to the ring. A full ring may drop it.
    for full in [false, true] {
        let mut r = Rehearsal::new();
        r.edit(CHECKPOINT, "/dedupe/retry", retry.clone());
        takeover(&r.root, &mut r.manager).unwrap();
        rollback(&r.root, &mut r.manager).unwrap();
        let rings = if full {
            let all: Vec<_> = (0..HISTORY).map(|n| format!("{n:064x}")).collect();
            json!({"Fixture A":all})
        } else {
            ring(&r, &"b".repeat(64))
        };
        r.edit(CHECKPOINT, "/dedupe/rings", rings);
        r.edit(CHECKPOINT, "/dedupe/retry", json!({}));
        r.edit(CHECKPOINT, "/counts/cycles", json!(9));
        assert!(r.preview().compatible, "{full}: {:?}", r.preview());
    }
}

#[test]
fn gate_refuses_a_directory_exchanged_under_the_manager() {
    let mut r = Rehearsal::new();
    let other = Rehearsal::new();
    let away = r.root.with_extension("away");
    fs::rename(&r.root, &away).unwrap();
    fs::rename(&other.root, &r.root).unwrap();
    let before = (tree(&away), tree(&r.root));
    let refused = Some(Error::Isolation);
    assert_eq!(preview(&r.root, &r.manager).err(), refused);
    assert_eq!(takeover(&r.root, &mut r.manager).err(), refused);
    assert_eq!(collect(&r.root, &mut r.manager).err(), refused);
    assert_eq!(rollback(&r.root, &mut r.manager).err(), refused);
    assert_eq!((tree(&away), tree(&r.root)), before);
    fs::rename(&r.root, &other.root).unwrap();
    fs::rename(&away, &r.root).unwrap();

    // Exchanged later, just before the start. Nothing starts in either.
    let replaced = r.root.clone();
    let result = takeover_checked(&r.root, &mut r.manager, &mut |step| {
        if step == "imported" {
            fs::rename(&replaced, &away).unwrap();
            fs::rename(&other.root, &replaced).unwrap();
        }
        Ok(())
    });
    assert_eq!(result.err(), refused);
    for role in [Role::Legacy, Role::Achan] {
        assert!(r.manager.status(role).unwrap().quiet());
    }
    fs::rename(&r.root, &other.root).unwrap();
    fs::rename(&away, &r.root).unwrap();
    takeover(&r.root, &mut r.manager).unwrap();
}

#[test]
fn gate_refuses_a_journal_without_its_record() {
    for removed in [true, false] {
        let (mut r, earlier) = Command::Second.story();
        let mut doc = get(&r.path(JOURNAL));
        if removed {
            doc.as_object_mut().unwrap().remove("record");
        } else {
            doc["record"] = Value::Null;
        }
        set(&r.path(JOURNAL), &doc);
        r.change(OlderCheckpoint, &earlier);
        let before = tree(&r.root);
        let refused = Some(Error::Checkpoint);
        assert_eq!(preview(&r.root, &r.manager).err(), refused);
        assert_eq!(takeover(&r.root, &mut r.manager).err(), refused);
        assert_eq!(tree(&r.root), before);
    }
    // Active without a completed transfer stops the owner.
    let (mut r, _) = Command::Collect.story();
    r.edit(JOURNAL, "/synced", Value::Null);
    let result = collect(&r.root, &mut r.manager);
    assert_eq!(result.err(), Some(Error::Checkpoint));
    r.blocked("relay_state_present");
    assert!(r.manager.status(Role::Achan).unwrap().quiet());
}

#[test]
fn gate_stops_an_owner_whose_directory_moved_while_it_started() {
    let (r, _) = Command::First.story();
    let mut manager = Failing {
        inner: manage(&r.root).unwrap(),
        at: "moved",
        role: Role::Achan,
        started: false,
    };
    let result = takeover(&r.root, &mut manager);
    assert_eq!(result.err(), Some(Error::MissingDirectory));
    fs::rename(r.root.with_extension("away"), &r.root).unwrap();
    for role in [Role::Legacy, Role::Achan] {
        assert!(r.manager.status(role).unwrap().quiet());
    }
    r.blocked("start_failed");
    r.sending_off();
}

/// A finished retry leaves no plan that would still vouch for an older copy.
#[test]
fn gate_settles_the_journal_without_a_new_transfer() {
    let settled = |r: &Rehearsal| {
        let journal: Journal = Root::open(&r.root).unwrap().load(JOURNAL).unwrap().unwrap();
        assert!(journal.planned.is_none());
        let synced = journal.synced.unwrap();
        assert_eq!(synced.old, sha(&fs::read(r.path(CHECKPOINT)).unwrap()));
        let (config, state) = loaded(&r.path("relay"));
        assert!(synced.relay.same(&evidence(&state, None, &config)));
    };
    // The export was written, but its result was not recorded.
    let (mut r, _) = Command::Rollback.story();
    let older = fs::read(r.path(CHECKPOINT)).unwrap();
    assert!(rollback_checked(&r.root, &mut r.manager, &mut stop_at("export_written")).is_err());
    rollback(&r.root, &mut r.manager).unwrap();
    settled(&r);
    fs::write(r.path(CHECKPOINT), older).unwrap();
    r.blocked("older_checkpoint");

    // The import was written, and achan's own state moved on before a retry.
    let (mut r, _) = Command::First.story();
    assert!(takeover_checked(&r.root, &mut r.manager, &mut stop_at("import_written")).is_err());
    assert!(r.advance());
    takeover(&r.root, &mut r.manager).unwrap();
    settled(&r);

    // The old relay worked on after the restart, and the rollback is repeated.
    let (mut r, _) = Command::Rollback.story();
    assert!(rollback_checked(&r.root, &mut r.manager, &mut stop_at("legacy_started")).is_err());
    r.edit(CHECKPOINT, "/counts/cycles", json!(9));
    rollback(&r.root, &mut r.manager).unwrap();
    settled(&r);
}

// Every blocker against every entry point. It appears right before the start,
// right after it, or between an interruption and the retry.

#[derive(Clone, Copy, Debug, PartialEq)]
enum When {
    Before,
    After,
    Retry,
}

const BLOCKERS: [(&str, &str); 16] = [
    ("respawn", "respawn"),
    ("legacy program", "untrusted_program"),
    ("achan program", "untrusted_program"),
    ("both loaded", "dual_ownership"),
    ("completion", "send_evidence"),
    ("attempt", "send_evidence"),
    ("unreadable attempt", "send_evidence"),
    ("send lost", "send_evidence"),
    ("send reopened", "send_evidence"),
    ("queue", "sending_on"),
    ("config", "relay_config"),
    ("marker", "relay_marker"),
    ("binding", "relay_binding"),
    ("setting", "sending_on"),
    ("running copy", "sending_on"),
    ("setting and copy", "sending_on"),
];

const ATTEMPT: &str = "relay/local/verified-v1/abcdef12-1234-4123-8123-0123456789ab.in-flight";

/// The owner is the relay that runs or is about to.
fn obstruct(root: &Path, blocker: &str, owner: Role) {
    let name = |role| {
        if role == Role::Achan {
            "achan"
        } else {
            "legacy"
        }
    };
    let edit = |file: &str, change: &dyn Fn(&mut Value)| {
        let path = root.join(file);
        let mut doc = get(&path);
        change(&mut doc);
        set(&path, &doc);
    };
    let other = name(owner.other());
    let setting = |doc: &mut Value| doc["send_enabled"] = json!(true);
    let copy = |doc: &mut Value| {
        for state in ["loaded", "running", "sending"] {
            doc[name(owner)][state] = json!(true);
        }
        // It is another process than the one that a command started.
        let started = doc[name(owner)]["started"].as_u64().unwrap_or(1);
        doc[name(owner)]["started"] = json!(started + 1);
    };
    match blocker {
        // The stopped relay would now come back by itself.
        "respawn" => edit(SERVICES, &|doc| doc[other]["respawn"] = json!("always")),
        "legacy program" => fs::write(root.join("programs/legacy"), b"other").unwrap(),
        "achan program" => fs::write(root.join("programs/achan"), b"other").unwrap(),
        "both loaded" => edit(SERVICES, &|doc| {
            for role in ["legacy", "achan"] {
                doc[role]["loaded"] = json!(true);
            }
        }),
        "completion" => set(&root.join(DONE).join("maybe.json"), &json!({"id":"other"})),
        "unreadable attempt" => fs::write(root.join(ATTEMPT), [0xff]).unwrap(),
        "attempt" => fs::remove_file(root.join(ATTEMPT)).unwrap(),
        "send lost" => edit(CHECKPOINT, &|doc| doc["sends"] = json!({"old":"done"})),
        "send reopened" => edit(CHECKPOINT, &|doc| doc["sends"]["old"] = json!("in_flight")),
        "queue" => set(&root.join(SWITCH), &json!({"enabled":true})),
        "config" => fs::write(root.join("relay/local/runtime.json"), b"{}").unwrap(),
        "marker" => fs::remove_file(root.join("relay/.achan-relay")).unwrap(),
        "binding" => fs::write(root.join("relay/local/binding.json"), b"{}").unwrap(),
        "setting" => edit(CONFIG, &setting),
        "running copy" => edit(SERVICES, &copy),
        "setting and copy" => {
            edit(CONFIG, &setting);
            edit(SERVICES, &copy);
        }
        _ => unreachable!(),
    }
}

fn every_blocker(command: Command, moments: &[(When, &str)]) {
    let owner = if command == Command::Rollback {
        Role::Legacy
    } else {
        Role::Achan
    };
    let mut r = Rehearsal::new();
    // An open attempt that every command must keep in its record.
    fs::create_dir_all(r.path(ATTEMPT).parent().unwrap()).unwrap();
    fs::write(r.path(ATTEMPT), format!("sha256:{}", "0".repeat(64))).unwrap();
    if command != Command::First {
        takeover(&r.root, &mut r.manager).unwrap();
    }
    if command == Command::Rollback {
        collect(&r.root, &mut r.manager).unwrap();
    }
    let start = tree(&r.root);
    for (when, step) in moments {
        for (blocker, reason) in BLOCKERS {
            if cannot(blocker) || cannot(&format!("{blocker} of {owner:?}")) {
                continue;
            }
            let context = format!("{command:?} {when:?} {blocker}");
            r.rewind(&start);
            r.request("late");
            let root = r.root.clone();
            let result = if *when == When::Retry {
                assert!(command.run(&mut r, &mut stop_at(step)).is_err());
                obstruct(&root, blocker, owner);
                command.run(&mut r, &mut |_| Ok(()))
            } else if step.is_empty() {
                obstruct(&root, blocker, owner);
                command.run(&mut r, &mut |_| Ok(()))
            } else {
                command.run(&mut r, &mut |now| {
                    if now == *step {
                        obstruct(&root, blocker, owner);
                    }
                    Ok(())
                })
            };
            r.manager.poll().unwrap();
            assert_eq!(r.manager.sends(), 0, "{context}");
            r.sending_off();
            r.one_writer();
            let found = r.preview();
            // What cannot start is not touched again until it is repaired.
            if *when == When::Retry && command == Command::First && reason == "untrusted_program" {
                assert!(matches!(result, Err(Error::Blocked)), "{context}");
                assert_eq!(found.phase, Phase::TakingOver, "{context}");
                assert!(found.blockers.contains(&reason), "{context}: {found:?}");
                for role in [Role::Legacy, Role::Achan] {
                    assert!(r.manager.status(role).unwrap().quiet(), "{context}");
                }
                continue;
            }
            // A retry stops both and turns sending off, which clears these.
            let cleared = ["dual_ownership", "sending_on"].contains(&reason);
            if *when == When::Retry && command != Command::Collect && cleared {
                result.unwrap();
                assert_ne!(found.phase, Phase::Held, "{context}: {found:?}");
                continue;
            }
            assert_eq!(found.phase, Phase::Held, "{context}: {result:?}");
            if command == Command::Rollback && *when == When::Retry {
                // Nothing was exported.
                let now = get(&r.path(CHECKPOINT));
                assert_eq!(now["counts"]["cycles"], json!(1), "{context}");
            }
            assert!(found.blockers.contains(&reason), "{context}: {found:?}");
            for role in [Role::Legacy, Role::Achan] {
                assert!(r.manager.status(role).unwrap().quiet(), "{context}");
            }
            if *when == When::After {
                assert!(result.is_err(), "{context}");
            }
        }
    }
}

#[test]
fn gate_takeover_meets_every_blocker() {
    every_blocker(
        Command::First,
        &[
            (When::Before, "imported"),
            (When::After, "achan_started"),
            (When::Retry, "requests_held"),
        ],
    );
}

#[test]
fn gate_collect_meets_every_blocker() {
    every_blocker(
        Command::Collect,
        &[
            (When::Before, ""),
            (When::After, "ran"),
            (When::Retry, "resumed"),
        ],
    );
}

#[test]
fn gate_rollback_meets_every_blocker() {
    every_blocker(
        Command::Rollback,
        &[
            (When::Before, "verified_off"),
            (When::After, "legacy_started"),
            (When::After, "late_requests_held"),
            (When::Retry, "requests_held"),
        ],
    );
}

#[test]
fn gate_never_starts_an_owner_on_older_evidence() {
    for (command, file, at, reason) in [
        (
            Command::Rollback,
            CHECKPOINT,
            "verified_off",
            "older_checkpoint",
        ),
        (Command::Second, PROGRESS, "imported", "forward_state"),
    ] {
        let (r, _) = command.story();
        let older = fs::read(r.path(file)).unwrap();
        let target = r.path(file);
        let mut manager = Failing {
            inner: manage(&r.root).unwrap(),
            at: "never",
            role: Role::Achan,
            started: false,
        };
        let mut step = |now: &str| {
            if now == at {
                assert_ne!(fs::read(&target).unwrap(), older, "{at}");
                fs::write(&target, &older).unwrap();
            }
            Ok(())
        };
        let result = if command == Command::Rollback {
            rollback_checked(&r.root, &mut manager, &mut step)
        } else {
            takeover_checked(&r.root, &mut manager, &mut step)
        };
        assert_eq!(result.err(), Some(Error::Checkpoint), "{at}");
        assert!(!manager.started, "{at}");
        assert_eq!(r.preview().phase, Phase::Held, "{at}");
        r.blocked(reason);
    }
}

#[test]
fn gate_keeps_the_operators_pause_with_and_without_a_hold() {
    for (paused, hold) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut r = Rehearsal::new();
        takeover(&r.root, &mut r.manager).unwrap();
        collect(&r.root, &mut r.manager).unwrap();
        if paused {
            run(&r.path("relay"), RelayAction::Pause).unwrap();
        }
        if hold {
            let program = fs::read(r.path("programs/achan")).unwrap();
            fs::write(r.path("programs/achan"), b"other").unwrap();
            assert!(collect(&r.root, &mut r.manager).is_err());
            // This hold comes after the rollback has paused achan itself.
            assert_eq!(
                rollback(&r.root, &mut r.manager).unwrap().phase,
                Phase::Held
            );
            fs::write(r.path("programs/achan"), program).unwrap();
        }
        let found = rollback(&r.root, &mut r.manager).unwrap();
        assert_eq!(found.phase, Phase::RolledBack);
        let saved = get(&r.path(CHECKPOINT));
        assert_eq!(saved["claims"]["paused"], json!(paused), "{hold}");
    }
}

#[test]
fn gate_reports_a_collection_it_could_not_record() {
    use std::os::unix::fs::PermissionsExt;
    // Either the state from before the run is back, although the run published,
    // or the new state lost messages.
    for lost in [false, true] {
        let (mut r, _) = Command::Collect.story();
        let older = fs::read(r.path(PROGRESS)).unwrap();
        let again = Rehearsal {
            _dir: tempfile::tempdir().unwrap(),
            root: r.root.clone(),
            manager: manage(&r.root).unwrap(),
        };
        let result = collect_checked(&r.root, &mut r.manager, &mut |step| {
            if step == "ran" && lost {
                again.reseal(|state| state.dedupe.rings.clear());
            } else if step == "ran" {
                fs::write(again.path(PROGRESS), &older).unwrap();
            }
            Ok(())
        });
        assert_eq!(result.err(), Some(Error::Checkpoint), "{lost}");
        assert_eq!(r.preview().phase, Phase::Held, "{lost}");
        r.blocked("forward_state");
        assert!(r.manager.status(Role::Achan).unwrap().quiet());
    }

    // A failed read is no evidence. It is returned, and nothing is held.
    let (mut r, _) = Command::Collect.story();
    let path = r.path(PROGRESS);
    let mode = |bits| fs::set_permissions(&path, fs::Permissions::from_mode(bits)).unwrap();
    let result = collect_checked(&r.root, &mut r.manager, &mut |step| {
        if step == "ran" {
            mode(0o000);
        }
        Ok(())
    });
    mode(0o600);
    assert_eq!(result.err(), Some(Error::Storage));
    assert_eq!(r.preview().phase, Phase::Active);
}

#[test]
fn gate_remembers_a_completion_that_matched() {
    let mut r = Rehearsal::new();
    let done = r.path(DONE).join("maybe.json");
    set(&done, &json!({"schema":"kakao-send/v1","id":"maybe"}));
    takeover(&r.root, &mut r.manager).unwrap();
    assert_eq!(r.preview().sends_uncertain, 0);
    fs::remove_file(&done).unwrap();
    r.blocked("send_evidence");
    let found = rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(found.phase, Phase::Held);
    // The checkpoint may hold the proof instead.
    r.edit(CHECKPOINT, "/sends/maybe", json!("done"));
    let found = rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(found.phase, Phase::RolledBack);
}

#[test]
fn gate_reads_the_operators_pause_under_the_locks() {
    let paused = |r: &Rehearsal| get(&r.path(CHECKPOINT))["claims"]["paused"].clone();
    for last in [RelayAction::Pause, RelayAction::Resume] {
        let (mut r, _) = Command::Rollback.story();
        if last == RelayAction::Resume {
            run(&r.path("relay"), RelayAction::Pause).unwrap();
        }
        // A writer that finishes only after the rollback met its locks.
        let session = Session::acquire(&r.path("relay")).unwrap();
        assert_eq!(rollback(&r.root, &mut r.manager).err(), Some(Error::Busy));
        let (config, mut state) = loaded(&r.path("relay"));
        apply(&config, &mut state, Some(&session), last).unwrap();
        drop(session);
        // The gate's own pause must not count as the operator's on a retry.
        for step in ["sending_off", "export_written"] {
            assert!(rollback_checked(&r.root, &mut r.manager, &mut stop_at(step)).is_err());
        }
        rollback(&r.root, &mut r.manager).unwrap();
        assert_eq!(paused(&r), json!(last == RelayAction::Pause), "{last:?}");
    }
    // A resume after an interrupted rollback is a new choice.
    let (mut r, _) = Command::Rollback.story();
    run(&r.path("relay"), RelayAction::Pause).unwrap();
    assert!(rollback_checked(&r.root, &mut r.manager, &mut stop_at("sending_off")).is_err());
    run(&r.path("relay"), RelayAction::Resume).unwrap();
    rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(paused(&r), json!(false));
    // The next round reads it again.
    takeover(&r.root, &mut r.manager).unwrap();
    r.add_tick(2);
    collect(&r.root, &mut r.manager).unwrap();
    run(&r.path("relay"), RelayAction::Pause).unwrap();
    rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(paused(&r), json!(true));
}

#[test]
fn gate_turns_the_verified_queue_off_too() {
    // A request that is authorized in every other way.
    for off in [false, true] {
        let (_sender, relay, _keys, id) = crate::queue_tests::setup();
        let r = Rehearsal::new();
        fs::remove_dir_all(r.path("relay")).unwrap();
        fs::rename(relay.path(), r.path("relay")).unwrap();
        let before = get(&r.path(SWITCH));
        if off {
            Root::open(&r.root).unwrap().force_off().unwrap();
        }
        let mut now = get(&r.path(SWITCH));
        // The relay is bound to the place where it first ran.
        fs::rename(r.path("relay"), relay.path()).unwrap();
        let session = Session::acquire(relay.path()).unwrap();
        let status = crate::dispatch(&session, &id).unwrap();
        let expected = if off {
            crate::QueueStatus::NotAuthorized
        } else {
            crate::QueueStatus::Recorded
        };
        assert_eq!(status, expected);
        // Only the switch changes.
        assert_eq!(now["enabled"], json!(!off));
        now["enabled"] = json!(true);
        assert_eq!(now, before);
    }
    let mut r = Rehearsal::new();
    for damaged in [json!({}), json!({"enabled":"yes"})] {
        set(&r.path(SWITCH), &damaged);
        r.blocked("send_setting");
    }
    set(&r.path(SWITCH), &json!({"enabled":true}));
    takeover(&r.root, &mut r.manager).unwrap();
    r.sending_off();
}

#[test]
fn gate_repeats_a_takeover_after_a_failed_read() {
    use std::os::unix::fs::PermissionsExt;
    for file in [
        "relay/local/binding.json",
        "relay/.achan-relay",
        CONFIG,
        SERVICES,
        "programs/achan",
        "relay/bus/outbox/done/maybe.json",
        PROGRESS,
    ] {
        let (mut r, _) = Command::Second.story();
        set(
            &r.path(DONE).join("maybe.json"),
            &json!({"schema":"kakao-send/v1","id":"maybe"}),
        );
        let path = r.path(file);
        let mode = |bits| fs::set_permissions(&path, fs::Permissions::from_mode(bits)).unwrap();
        let result = takeover_checked(&r.root, &mut r.manager, &mut |step| {
            if step == "requests_held" {
                mode(0o000);
            }
            Ok(())
        });
        mode(0o600);
        assert_eq!(result.err(), Some(Error::Storage), "{file}");
        assert_eq!(r.preview().phase, Phase::TakingOver, "{file}");
        let found = takeover(&r.root, &mut r.manager).unwrap();
        assert_eq!(found.phase, Phase::Active, "{file}");
    }
}

#[test]
fn gate_loses_nothing_to_a_failed_read_before_or_during_a_stop() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &Path, bits| {
        fs::set_permissions(path, fs::Permissions::from_mode(bits)).unwrap();
    };
    // Either the operator's pause cannot be read when the locks are taken, or
    // the gate cannot set its own.
    for file in [PROGRESS, "relay/local/binding.json"] {
        let (mut r, _) = Command::Rollback.story();
        let paused = file == PROGRESS;
        if paused {
            run(&r.path("relay"), RelayAction::Pause).unwrap();
        }
        let path = r.path(file);
        let result = rollback_checked(&r.root, &mut r.manager, &mut |step| {
            match step {
                "journal" => mode(&path, 0o000),
                // Readable again before the copies are compared.
                "sending_off" => mode(&path, 0o600),
                _ => {}
            }
            Ok(())
        });
        mode(&path, 0o600);
        assert_eq!(result.err(), Some(Error::Storage), "{file}");
        assert_eq!(r.preview().phase, Phase::RollingBack, "{file}");
        rollback(&r.root, &mut r.manager).unwrap();
        let saved = get(&r.path(CHECKPOINT));
        assert_eq!(saved["claims"]["paused"], json!(paused), "{file}");
    }

    // Evidence that cannot be recorded stops nothing.
    let (mut r, _) = Command::Second.story();
    assert!(takeover_checked(&r.root, &mut r.manager, &mut stop_at("journal")).is_err());
    assert!(r.manager.status(Role::Legacy).unwrap().running);
    let before = tree(&r.root);
    mode(&r.path(CHECKPOINT), 0o000);
    assert_eq!(
        takeover(&r.root, &mut r.manager).err(),
        Some(Error::Storage)
    );
    mode(&r.path(CHECKPOINT), 0o600);
    assert_eq!(tree(&r.root), before);

    // A running copy whose switch cannot be read is not held for it.
    let (mut r, _) = Command::Collect.story();
    set(&r.path(SWITCH), &json!({"enabled":false}));
    mode(&r.path(SWITCH), 0o000);
    assert_eq!(collect(&r.root, &mut r.manager).err(), Some(Error::Storage));
    mode(&r.path(SWITCH), 0o600);
    assert_eq!(r.preview().phase, Phase::Active);
}

#[test]
fn gate_records_a_completion_that_arrives_during_a_start() {
    for (command, step) in [
        (Command::First, "achan_started"),
        (Command::Rollback, "legacy_started"),
        (Command::Rollback, "late_requests_held"),
    ] {
        let (mut r, _) = command.story();
        let done = r.path(DONE).join("maybe.json");
        command
            .run(&mut r, &mut |now| {
                if now == step {
                    set(&done, &json!({"schema":"kakao-send/v1","id":"maybe"}));
                }
                Ok(())
            })
            .unwrap();
        assert!(r.preview().compatible, "{step}");
        fs::remove_file(&done).unwrap();
        r.blocked("send_evidence");
    }
}

#[test]
fn gate_records_a_new_send_that_the_last_report_accepted() {
    let (mut r, _) = Command::First.story();
    let (path, done) = (r.path(CHECKPOINT), r.path(DONE).join("late.json"));
    let found = takeover_checked(&r.root, &mut r.manager, &mut |step| {
        if step == "achan_started" {
            let mut doc = get(&path);
            doc["sends"]["late"] = json!("in_flight");
            set(&path, &doc);
            set(&done, &json!({"schema":"kakao-send/v1","id":"late"}));
        }
        Ok(())
    });
    assert!(found.unwrap().compatible);
    fs::remove_file(&done).unwrap();
    r.blocked("send_evidence");
}

#[test]
fn gate_does_not_record_a_damaged_marker() {
    let right = format!("sha256:{}", "0".repeat(64));
    let upper = format!("sha256:{}", "A".repeat(64));
    let other = "relay/local/verified-v1/note.in-flight";
    for (file, bytes) in [
        (ATTEMPT, ""),
        (ATTEMPT, &right[..20]),
        (ATTEMPT, &upper),
        (other, &right),
    ] {
        let (mut r, _) = Command::Rollback.story();
        let path = r.path(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        let held = rollback(&r.root, &mut r.manager).unwrap();
        assert_eq!(held.phase, Phase::Held, "{file} {bytes:?}");
        r.blocked("send_evidence");
        // The right marker can still take its place.
        fs::remove_file(&path).unwrap();
        fs::write(r.path(ATTEMPT), &right).unwrap();
        let found = rollback(&r.root, &mut r.manager).unwrap();
        assert_eq!(found.phase, Phase::RolledBack, "{file} {bytes:?}");
        assert_eq!(found.sends_uncertain, 2, "{file} {bytes:?}");
    }
}

#[test]
fn preview_counts_attempts_beside_an_unreadable_checkpoint() {
    let (r, _) = Command::Rollback.story();
    fs::create_dir_all(r.path(ATTEMPT).parent().unwrap()).unwrap();
    fs::write(r.path(ATTEMPT), format!("sha256:{}", "0".repeat(64))).unwrap();
    fs::write(r.path(CHECKPOINT), b"{").unwrap();
    assert_eq!(r.preview().sends_uncertain, 1);
    r.blocked("checkpoint");
}

#[test]
fn gate_stops_nothing_before_a_rollback_is_recorded() {
    use std::os::unix::fs::PermissionsExt;
    let (mut r, _) = Command::Rollback.story();
    let marker = r.path(ATTEMPT);
    fs::create_dir_all(marker.parent().unwrap()).unwrap();
    fs::write(&marker, format!("sha256:{}", "0".repeat(64))).unwrap();
    let mode = |bits| fs::set_permissions(&marker, fs::Permissions::from_mode(bits)).unwrap();
    mode(0o000);
    let before = tree_without(&r.root, &marker);
    assert_eq!(
        rollback(&r.root, &mut r.manager).err(),
        Some(Error::Storage)
    );
    assert_eq!(tree_without(&r.root, &marker), before);
    assert!(r.manager.status(Role::Achan).unwrap().running);
}

#[test]
fn gate_stops_both_before_a_rollback_returns_a_lasting_error() {
    let (mut r, _) = Command::Rollback.story();
    let path = r.path(PROGRESS);
    fs::rename(&path, r.path("copy")).unwrap();
    symlink(r.path("copy"), &path).unwrap();
    for _ in 0..2 {
        let refused = rollback(&r.root, &mut r.manager).err();
        assert_eq!(refused, Some(Error::Isolation));
        for role in [Role::Legacy, Role::Achan] {
            let now = r.manager.status(role).unwrap();
            assert!(!now.running && !now.sending, "{role:?}");
        }
    }
    fs::remove_file(&path).unwrap();
    fs::rename(r.path("copy"), &path).unwrap();
    let done = rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(done.phase, Phase::RolledBack);
}

#[test]
fn gate_holds_for_send_evidence_that_was_damaged_before_the_stop() {
    let result = ATTEMPT.replace(".in-flight", ".result.json");
    let other = json!({"schema":"kakao-send/v1","id":"other"}).to_string();
    for (file, bytes) in [
        (ATTEMPT.to_owned(), &[0xff][..]),
        (result, b"{}"),
        (format!("{DONE}/maybe.json"), other.as_bytes()),
        // This one is already done in the checkpoint and the journal.
        (format!("{DONE}/old.json"), other.as_bytes()),
    ] {
        let (mut r, _) = Command::Rollback.story();
        let path = r.path(&file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        let found = rollback_checked(&r.root, &mut r.manager, &mut |step| {
            if step == "sending_off" {
                fs::remove_file(&path).unwrap();
            }
            Ok(())
        });
        assert_eq!(found.unwrap().phase, Phase::Held, "{file}");
        r.blocked("send_evidence");
    }
}

#[test]
fn gate_needs_no_file_for_a_send_that_is_done() {
    let (mut r, _) = Command::Rollback.story();
    assert_eq!(get(&r.path(CHECKPOINT))["sends"]["old"], json!("done"));
    assert!(!r.path(DONE).join("old.json").exists());
    let done = rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(done.phase, Phase::RolledBack);
}

#[test]
fn gate_claims_no_send_from_a_checkpoint_that_lost_one() {
    let (mut r, _) = Command::Collect.story();
    let right = fs::read(r.path(CHECKPOINT)).unwrap();
    r.edit(
        CHECKPOINT,
        "/sends",
        json!({"old":"done","ghost":"in_flight"}),
    );
    let held = rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(held.phase, Phase::Held);
    r.blocked("send_evidence");
    fs::write(r.path(CHECKPOINT), right).unwrap();
    let done = rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(done.phase, Phase::RolledBack);
}

#[test]
fn gate_raises_nothing_from_a_checkpoint_beside_damaged_sends() {
    let (mut r, _) = Command::Collect.story();
    let right = fs::read(r.path(CHECKPOINT)).unwrap();
    let done = r.path(DONE).join("maybe.json");
    r.edit(CHECKPOINT, "/counts/cycles", json!(9));
    set(&done, &json!({"schema":"kakao-send/v1","id":"other"}));
    let held = rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(held.phase, Phase::Held);
    fs::write(r.path(CHECKPOINT), right).unwrap();
    fs::remove_file(&done).unwrap();
    let found = rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(found.phase, Phase::RolledBack, "{found:?}");
}

#[test]
fn gate_still_raises_the_relay_beside_damaged_sends() {
    let (mut r, _) = Command::Collect.story();
    // Work that no command has recorded yet.
    let older = fs::read(r.path(PROGRESS)).unwrap();
    assert!(r.advance());
    let (path, done) = (r.path(PROGRESS), r.path(DONE).join("maybe.json"));
    set(&done, &json!({"schema":"kakao-send/v1","id":"other"}));
    let held = rollback_checked(&r.root, &mut r.manager, &mut |step| {
        if step == "requests_held" {
            fs::write(&path, &older).unwrap();
            fs::remove_file(&done).unwrap();
        }
        Ok(())
    });
    assert_eq!(held.unwrap().phase, Phase::Held);
    let again = rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(again.phase, Phase::Held);
    // Both copies now look like the last transfer, but the record is newer.
    r.blocked("older_checkpoint");
}

#[test]
fn gate_holds_a_first_takeover_whose_checkpoint_changed_after_its_preview() {
    let (mut r, _) = Command::First.story();
    let path = r.path(CHECKPOINT);
    let right = fs::read(&path).unwrap();
    let held = takeover_checked(&r.root, &mut r.manager, &mut |step| {
        if step == "previewed" {
            let mut doc = get(&path);
            doc["sends"] = json!({"old":"done","ghost":"in_flight"});
            doc["counts"]["cycles"] = json!(9);
            set(&path, &doc);
        }
        Ok(())
    });
    assert_eq!(held.unwrap().phase, Phase::Held);
    r.blocked("send_evidence");
    fs::write(&path, right).unwrap();
    let found = rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(found.phase, Phase::RolledBack, "{found:?}");
}

#[test]
fn gate_remembers_a_completion_that_the_takeover_preview_accepted() {
    for command in [Command::First, Command::Second] {
        let (mut r, _) = command.story();
        let done = r.path(DONE).join("maybe.json");
        set(&done, &json!({"schema":"kakao-send/v1","id":"maybe"}));
        let result = takeover_checked(&r.root, &mut r.manager, &mut |step| {
            if step == "previewed" {
                fs::remove_file(&done).unwrap();
            }
            Ok(())
        });
        assert_eq!(result.unwrap().phase, Phase::Held, "{command:?}");
        r.blocked("send_evidence");
        for role in [Role::Legacy, Role::Achan] {
            let now = r.manager.status(role).unwrap();
            assert!(!now.running && !now.sending, "{command:?} {role:?}");
        }
    }
}

#[test]
fn gate_remembers_a_completion_seen_before_another_hold() {
    for (command, step, file, reason) in [
        // After the stop, when the copies are compared.
        (
            Command::First,
            "requests_held",
            CHECKPOINT,
            "older_checkpoint",
        ),
        (
            Command::Rollback,
            "requests_held",
            PROGRESS,
            "forward_state",
        ),
        // Right before a start.
        (Command::First, "imported", PROGRESS, "forward_state"),
        (
            Command::Rollback,
            "verified_off",
            CHECKPOINT,
            "older_checkpoint",
        ),
        // After a run.
        (Command::Collect, "ran", PROGRESS, "forward_state"),
    ] {
        let context = format!("{command:?} {step}");
        let (mut r, earlier) = command.story();
        let (path, done) = (r.path(file), r.path(DONE).join("maybe.json"));
        let mut right = Vec::new();
        let _ = command.run(&mut r, &mut |now| {
            if now == step {
                right = fs::read(&path).unwrap();
                if file == CHECKPOINT {
                    fs::write(&path, &earlier.checkpoint).unwrap();
                } else {
                    fs::remove_file(&path).unwrap();
                }
                set(&done, &json!({"schema":"kakao-send/v1","id":"maybe"}));
            }
            Ok(())
        });
        assert_eq!(r.preview().phase, Phase::Held, "{context}");
        r.blocked(reason);
        fs::write(&path, right).unwrap();
        fs::remove_file(&done).unwrap();
        let again = rollback(&r.root, &mut r.manager).unwrap();
        assert_eq!(again.phase, Phase::Held, "{context}");
        r.blocked("send_evidence");
    }
}

#[test]
fn gate_records_nothing_that_only_a_refused_checkpoint_says() {
    for collected in [false, true] {
        let (mut r, earlier) = if collected {
            Command::Collect.story()
        } else {
            Command::Rollback.story()
        };
        let right = fs::read(r.path(CHECKPOINT)).unwrap();
        // An older copy with a send nobody knows and a status without a file.
        let mut other: Value = serde_json::from_slice(&earlier.checkpoint).unwrap();
        other["sends"]["ghost"] = json!("in_flight");
        other["sends"]["maybe"] = json!("done");
        set(&r.path(CHECKPOINT), &other);
        if collected {
            // A collection does not judge the old relay's checkpoint.
            collect(&r.root, &mut r.manager).unwrap();
        } else {
            let held = rollback(&r.root, &mut r.manager).unwrap();
            assert_eq!(held.phase, Phase::Held);
            r.blocked("older_checkpoint");
        }
        fs::write(r.path(CHECKPOINT), &right).unwrap();
        let done = rollback(&r.root, &mut r.manager).unwrap();
        assert_eq!(done.phase, Phase::RolledBack, "{collected}");
    }
}

#[test]
fn gate_remembers_a_completion_that_is_gone_after_the_start() {
    for (command, role, step) in [
        (Command::First, Role::Achan, "imported"),
        (Command::Rollback, Role::Legacy, "verified_off"),
    ] {
        let (r, _) = command.story();
        let done = r.path(DONE).join("maybe.json");
        let mut manager = Failing {
            inner: manage(&r.root).unwrap(),
            at: "undone",
            role,
            started: false,
        };
        let mut arrive = |now: &str| {
            if now == step {
                set(&done, &json!({"schema":"kakao-send/v1","id":"maybe"}));
            }
            Ok(())
        };
        let result = if role == Role::Achan {
            takeover_checked(&r.root, &mut manager, &mut arrive)
        } else {
            rollback_checked(&r.root, &mut manager, &mut arrive)
        };
        assert_eq!(result.err(), Some(Error::Checkpoint), "{step}");
        assert!(manager.started && !done.exists(), "{step}");
        assert_eq!(r.preview().phase, Phase::Held, "{step}");
        r.blocked("send_evidence");
    }
}

/// Calls `then` once, right after the first read of this file.
fn after_read(name: &'static str, then: impl FnOnce() + 'static) {
    let mut then = Some(then);
    crate::storage::WATCH.set(Some(Box::new(move |read| {
        if read == name
            && let Some(then) = then.take()
        {
            then();
        }
    })));
}

#[test]
fn gate_uses_one_read_of_a_completion() {
    let (mut r, _) = Command::First.story();
    let done = r.path(DONE).join("maybe.json");
    let result = takeover_checked(&r.root, &mut r.manager, &mut |step| {
        if step == "imported" {
            set(&done, &json!({"schema":"kakao-send/v1","id":"maybe"}));
            let done = done.clone();
            after_read("maybe.json", move || fs::remove_file(done).unwrap());
        }
        Ok(())
    });
    crate::storage::WATCH.set(None);
    assert!(!done.exists());
    assert_eq!(result.err(), Some(Error::Checkpoint));
    assert_eq!(r.preview().phase, Phase::Held);
    r.blocked("send_evidence");
}

/// Only the first reading of a repeated takeover sees the damage. A refusal
/// after that reading does not lose it either.
#[test]
fn gate_repeats_with_the_damage_of_its_first_reading() {
    for refused in [false, true] {
        let (mut r, _) = Command::First.story();
        let stopped = takeover_checked(&r.root, &mut r.manager, &mut stop_at("journal"));
        assert_eq!(stopped.err(), Some(Error::Storage));
        let done = r.path(DONE).join("maybe.json");
        set(&done, &json!({"schema":"kakao-send/v1","id":"other"}));
        let program = r.path("programs/achan");
        let good = fs::read(&program).unwrap();
        if refused {
            fs::write(&program, "changed").unwrap();
        }
        let gone = done.clone();
        after_read("maybe.json", move || fs::remove_file(gone).unwrap());
        let mut result = takeover(&r.root, &mut r.manager);
        crate::storage::WATCH.set(None);
        assert!(!done.exists());
        if refused {
            assert_eq!(result.err(), Some(Error::Blocked));
            assert!(r.manager.status(Role::Legacy).unwrap().running);
            fs::write(&program, good).unwrap();
            result = takeover(&r.root, &mut r.manager);
        }
        assert_eq!(result.unwrap().phase, Phase::Held, "{refused}");
        r.blocked("send_evidence");
        for role in [Role::Legacy, Role::Achan] {
            assert!(r.manager.status(role).unwrap().quiet(), "{refused}");
        }
        let found = rollback(&r.root, &mut r.manager).unwrap();
        assert_eq!(found.phase, Phase::RolledBack, "{refused}");
    }
}

#[test]
fn gate_compares_the_checkpoint_that_its_sends_came_from() {
    let (mut r, earlier) = Command::Rollback.story();
    let path = r.path(CHECKPOINT);
    let right = fs::read(&path).unwrap();
    let mut other: Value = serde_json::from_slice(&earlier.checkpoint).unwrap();
    other["sends"]["ghost"] = json!("in_flight");
    set(&path, &other);
    after_read("checkpoint.json", move || fs::write(path, right).unwrap());
    let result = rollback(&r.root, &mut r.manager);
    crate::storage::WATCH.set(None);
    assert_eq!(result.unwrap().phase, Phase::RolledBack);
}

#[test]
fn gate_keeps_a_hold_through_an_interruption() {
    let wrong = json!({"schema":"kakao-send/v1","id":"other"});
    for step in ["journal", "sending_off", "requests_held"] {
        // An interrupted rollback.
        let (mut r, _) = Command::Rollback.story();
        let done = r.path(DONE).join("maybe.json");
        set(&done, &wrong);
        for _ in 0..2 {
            let stopped = rollback_checked(&r.root, &mut r.manager, &mut stop_at(step));
            assert_eq!(stopped.err(), Some(Error::Storage), "{step}");
            r.blocked("send_evidence");
            let _ = fs::remove_file(&done);
        }
        let held = rollback(&r.root, &mut r.manager).unwrap();
        assert_eq!(held.phase, Phase::Held, "{step}");
        assert!(held.blockers.contains(&"send_evidence"), "{step}");
        // A rollback from Held is a new decision.
        let found = rollback(&r.root, &mut r.manager).unwrap();
        assert_eq!(found.phase, Phase::RolledBack, "{step}");

        // An interrupted takeover, repeated or rolled back.
        for again in [true, false] {
            let (mut r, _) = Command::Second.story();
            let done = r.path(DONE).join("maybe.json");
            let stopped = takeover_checked(&r.root, &mut r.manager, &mut |now| {
                if now == "previewed" {
                    set(&done, &wrong);
                }
                stop_at(step)(now)
            });
            assert_eq!(stopped.err(), Some(Error::Storage), "{step} {again}");
            fs::remove_file(&done).unwrap();
            r.blocked("send_evidence");
            let held = if again {
                takeover(&r.root, &mut r.manager)
            } else {
                rollback(&r.root, &mut r.manager)
            };
            assert_eq!(held.unwrap().phase, Phase::Held, "{step} {again}");
            for role in [Role::Legacy, Role::Achan] {
                let now = r.manager.status(role).unwrap();
                assert!(!now.running && !now.sending, "{step} {again} {role:?}");
            }
            let found = rollback(&r.root, &mut r.manager).unwrap();
            assert_eq!(found.phase, Phase::RolledBack, "{step} {again}");
        }
    }
}

#[test]
fn gate_saves_a_hold_before_it_stops_a_started_owner() {
    for (command, role) in [
        (Command::First, Role::Achan),
        (Command::Rollback, Role::Legacy),
    ] {
        let (r, _) = command.story();
        // Its stop checks the journal.
        let mut manager = Failing {
            inner: manage(&r.root).unwrap(),
            at: "saved",
            role,
            started: false,
        };
        let result = if role == Role::Achan {
            takeover(&r.root, &mut manager)
        } else {
            rollback(&r.root, &mut manager)
        };
        assert_eq!(result.err(), Some(Error::Checkpoint), "{role:?}");
        assert!(manager.started && manager.status(role).unwrap().quiet());
    }
}

#[test]
fn gate_keeps_a_completion_beside_damaged_evidence() {
    let link = |path: &Path| symlink("elsewhere", path).unwrap();
    let garbage = |path: &Path| fs::write(path, [0xff]).unwrap();
    let odd = format!("{DONE}/odd.json");
    let result = ATTEMPT.replace(".in-flight", ".result.json");
    for (file, damage) in [
        (ATTEMPT, &garbage as &dyn Fn(&Path)),
        (ATTEMPT, &link),
        (&result, &garbage),
        (&odd, &link),
        (CHECKPOINT, &garbage),
        (CHECKPOINT, &link),
    ] {
        let (mut r, _) = Command::Rollback.story();
        let (path, done) = (r.path(file), r.path(DONE).join("maybe.json"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let before = fs::read(&path).ok();
        if before.is_some() {
            fs::remove_file(&path).unwrap();
        }
        damage(&path);
        set(&done, &json!({"schema":"kakao-send/v1","id":"maybe"}));
        let held = rollback_checked(&r.root, &mut r.manager, &mut |step| {
            if step == "sending_off" {
                fs::remove_file(&path).unwrap();
                fs::remove_file(&done).unwrap();
                if let Some(bytes) = &before {
                    fs::write(&path, bytes).unwrap();
                }
            }
            Ok(())
        });
        assert_eq!(held.unwrap().phase, Phase::Held, "{file}");
        let again = rollback(&r.root, &mut r.manager).unwrap();
        assert_eq!(again.phase, Phase::Held, "{file}");
        r.blocked("send_evidence");
    }
}

#[test]
fn gate_saves_proof_before_it_returns_an_error() {
    use std::os::unix::fs::PermissionsExt;
    let (mut r, _) = Command::Rollback.story();
    let (path, done) = (r.path(PROGRESS), r.path(DONE).join("maybe.json"));
    let mode = |bits| fs::set_permissions(&path, fs::Permissions::from_mode(bits)).unwrap();
    set(&done, &json!({"schema":"kakao-send/v1","id":"maybe"}));
    mode(0o000);
    let refused = rollback(&r.root, &mut r.manager).err();
    assert_eq!(refused, Some(Error::Storage));
    assert!(r.manager.status(Role::Achan).unwrap().running);
    mode(0o600);
    fs::remove_file(&done).unwrap();
    let held = rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(held.phase, Phase::Held);
    r.blocked("send_evidence");
}

// Uses the reading itself, which older sources do not have.
#[test]
fn gate_decides_and_records_from_one_reading() {
    let done = format!("{DONE}/maybe.json");
    let result = ATTEMPT.replace(".in-flight", ".result.json");
    let story = || {
        let (r, _) = Command::Rollback.story();
        let marker = format!("sha256:{}", "0".repeat(64));
        let id = Path::new(ATTEMPT).file_stem().unwrap().to_str().unwrap();
        fs::create_dir_all(r.path(ATTEMPT).parent().unwrap()).unwrap();
        fs::write(r.path(ATTEMPT), &marker).unwrap();
        let bytes = completion(id, &marker, Sent::Confirmed).unwrap();
        fs::write(r.path(&result), bytes).unwrap();
        set(
            &r.path(&done),
            &json!({"schema":"kakao-send/v1","id":"maybe"}),
        );
        r
    };

    // One preview reads each file exactly once and writes nothing.
    let r = story();
    fs::create_dir_all(r.path("relay/bus/media")).unwrap();
    fs::write(r.path(MANIFEST), b"").unwrap();
    let before = tree(&r.root);
    let count = std::rc::Rc::new(std::cell::RefCell::new(BTreeMap::new()));
    let reads = count.clone();
    crate::storage::WATCH.set(Some(Box::new(move |name| {
        let name = name.to_str().unwrap().to_owned();
        *reads.borrow_mut().entry(name).or_insert(0) += 1;
    })));
    r.preview();
    crate::storage::WATCH.set(None);
    let files = [CHECKPOINT, &done, ATTEMPT, &result];
    for file in files {
        let name = Path::new(file).file_name().unwrap().to_str().unwrap();
        assert_eq!(count.borrow().get(name), Some(&1), "{file}");
    }
    // The binding and the markers are identities, not evidence.
    for file in [SETTINGS, PROGRESS, MANIFEST, PUBLISHED] {
        let name = Path::new(file).file_name().unwrap().to_str().unwrap();
        assert_eq!(count.borrow().get(name), Some(&1), "{file}");
    }
    let repeated: Vec<_> = count.take().into_iter().filter(|(_, n)| *n > 1).collect();
    // Service definitions and the send switches are not evidence either.
    assert!(
        repeated.iter().all(|(name, _)| {
            ["services.json", "queue.json", "config.json"].contains(&name.as_str())
        }),
        "{repeated:?}"
    );
    assert_eq!(tree(&r.root), before);

    // Whatever happens to a file later, in either direction, the decision
    // and the record come from the reading.
    for file in files {
        for damaged_first in [false, true] {
            let r = story();
            let path = r.path(file);
            let right = fs::read(&path).unwrap();
            let (first, then) = if damaged_first {
                (&b"{}"[..], &right[..])
            } else {
                (&right[..], &b"{}"[..])
            };
            fs::write(&path, first).unwrap();
            let mut gate = Gate::open(&r.root, &r.manager, true).unwrap();
            let seen = gate.take().unwrap();
            let found = gate.look(&r.manager, &seen).unwrap();
            fs::write(&path, then).unwrap();
            assert_eq!(gate.look(&r.manager, &seen).unwrap(), found, "{file}");
            let blocked = found
                .blockers
                .iter()
                .any(|b| ["send_evidence", "checkpoint"].contains(b));
            assert_eq!(blocked, damaged_first, "{file} {damaged_first}: {found:?}");
            let compared = gate.compare(Role::Legacy, &seen).is_ok();
            assert_eq!(compared, !(damaged_first && file == CHECKPOINT), "{file}");
            gate.claim(&seen);
            let done_seen = !(damaged_first && file == done);
            assert_eq!(gate.journal.sends["maybe"], done_seen, "{file}");
            let resolved = gate.journal.attempts.values().any(|a| a.resolved);
            let fits = !(damaged_first && [ATTEMPT, &result].contains(&file));
            assert_eq!(resolved, fits, "{file}");
        }
    }
}

#[test]
fn gate_tells_an_unreadable_relay_marker_from_a_missing_one() {
    use std::os::unix::fs::PermissionsExt;
    let mut r = Rehearsal::new();
    takeover(&r.root, &mut r.manager).unwrap();
    let relay = r.path("relay");
    let marker = r.path("relay/.achan-relay");
    let every = |expected: Error| {
        assert_eq!(Session::look(&relay, false).err(), Some(expected));
        assert_eq!(Session::acquire(&relay).err(), Some(expected));
        let found = preview(&r.root, &r.manager);
        if expected == Error::Marker {
            assert!(found.unwrap().blockers.contains(&"relay_marker"));
        } else {
            assert_eq!(found.err(), Some(expected));
        }
    };
    let bytes = fs::read(&marker).unwrap();
    fs::set_permissions(&marker, fs::Permissions::from_mode(0o000)).unwrap();
    every(Error::Storage);
    fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&marker, b"other").unwrap();
    every(Error::Marker);
    fs::remove_file(&marker).unwrap();
    every(Error::Marker);
    fs::write(&marker, bytes).unwrap();
    assert!(Session::acquire(&relay).is_ok());
}

/// A new relay whose files changed after a reading is judged by the reading.
#[test]
fn gate_judges_the_relay_by_one_reading() {
    for (file, reason) in [
        (SETTINGS, "relay_config"),
        (PROGRESS, "forward_state"),
        (MANIFEST, "file_evidence"),
        (PUBLISHED, "forward_state"),
    ] {
        for damaged_first in [false, true] {
            let (r, _) = Command::Rollback.story();
            let path = r.path(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let right = fs::read(&path).unwrap_or_default();
            // For the published status, a later cycle than the state knows.
            let wrong = br#"{"last_cycle_finished":"2030-01-01T00:00:00+09:00"}"#;
            let both = [&right[..], &wrong[..]];
            fs::write(&path, both[usize::from(damaged_first)]).unwrap();
            let mut gate = Gate::open(&r.root, &r.manager, true).unwrap();
            let seen = gate.take().unwrap();
            fs::write(&path, both[usize::from(!damaged_first)]).unwrap();
            let found = gate.look(&r.manager, &seen).unwrap();
            assert_eq!(
                found.blockers.contains(&reason),
                damaged_first,
                "{file}: {found:?}"
            );
            assert_eq!(gate.relay_ready(&seen).is_err(), damaged_first, "{file}");
        }
    }
}

/// Achan pinned a batch with one Save, and its first run failed.
fn pinned() -> Rehearsal {
    let files: Value = serde_json::from_slice(FILES).unwrap();
    pinned_with(&files[0])
}

/// Before that run. Its clock runs out after the batch is saved.
fn unpinned_with(file: &Value) -> Rehearsal {
    let (r, _) = Command::Collect.story();
    let mut envelope = get(&r.path(MESSAGE));
    envelope["message"]["attachments"] = json!([{"type":"file","name":"sample.txt","path":null}]);
    set(&r.path(MESSAGE), &envelope);
    let mut doc = get(&r.path(SETTINGS));
    let tick = &mut doc["ticks"][1];
    let at = tick["at_ms"].as_u64().unwrap();
    tick["scans"][0]["files"] = json!([file]);
    let mut row = tick["scans"][0]["rows"][0].clone();
    row["text"] = json!("SYNTHETIC_PINNED");
    row["sent_at"] = json!("2026-01-10T11:45:50+09:00");
    tick["scans"][0]["rows"].as_array_mut().unwrap().push(row);
    // The clock runs out after the batch is saved, before it is published.
    tick["checks_ms"] = json!([at, at, at, at, at, at + 5000]);
    set(&r.path(SETTINGS), &doc);
    r
}

fn pinned_with(file: &Value) -> Rehearsal {
    let mut r = unpinned_with(file);
    assert_eq!(collect(&r.root, &mut r.manager).err(), Some(Error::Expired));
    let (_, state) = loaded(&r.path("relay"));
    assert!(state.pending.is_some() && state.file_ledger);
    assert_eq!(r.preview().phase, Phase::Active);
    r
}

/// The clock of one tick runs out after `n` checks.
fn expire_after(r: &Rehearsal, tick: usize, n: usize) {
    let at = get(&r.path(SETTINGS))["ticks"][tick]["at_ms"]
        .as_u64()
        .unwrap();
    let checks = [vec![at; n], vec![at + 5000]].concat();
    r.edit(SETTINGS, &format!("/ticks/{tick}/checks_ms"), json!(checks));
}

/// An earlier batch left an open Save, and the pinned one confirms it.
fn pinned_confirm() -> Rehearsal {
    let files: Value = serde_json::from_slice(FILES).unwrap();
    let mut r = pinned_with(&files[0]);
    r.edit(SETTINGS, "/ticks/1/checks_ms", json!([]));
    assert_eq!(collect(&r.root, &mut r.manager).unwrap().pending_files, 1);
    r.add_tick(11);
    r.edit(SETTINGS, "/ticks/2/scans/0/files", json!([files[1]]));
    let start = tree(&r.root);
    for n in 1.. {
        r.rewind(&start);
        expire_after(&r, 2, n);
        assert_eq!(collect(&r.root, &mut r.manager).err(), Some(Error::Expired));
        if loaded(&r.path("relay")).1.pending.is_some() {
            break;
        }
    }
    r
}

fn ledger(r: &Rehearsal) -> Value {
    files::export(&fs::read(r.path(LEDGER)).unwrap()).unwrap()
}

/// The pinned batch has claimed its Save, and the record knows that.
fn pinned_open() -> Rehearsal {
    let mut r = pinned();
    let start = tree(&r.root);
    for n in 1.. {
        r.rewind(&start);
        expire_after(&r, 1, n);
        assert_eq!(collect(&r.root, &mut r.manager).err(), Some(Error::Expired));
        if ledger(&r)["pending"].as_object().unwrap().len() == 1 {
            break;
        }
    }
    assert!(loaded(&r.path("relay")).1.pending.is_some());
    r
}

#[test]
fn gate_holds_for_another_pinned_batch_at_the_same_counters() {
    type Change = fn(&mut Progress);
    let changes: [(&str, Change); 3] = [
        ("messages", |s| s.health.messages += 1),
        ("batch", |s| {
            let intent = s.pending.as_mut().unwrap();
            assert!(intent.messages.pop().is_some());
        }),
        ("batch files", |s| s.pending.as_mut().unwrap().files.clear()),
    ];
    for (name, change) in changes {
        for during in [true, false] {
            let mut r = pinned();
            let before = r.record().unwrap();
            let other = Rehearsal {
                _dir: tempfile::tempdir().unwrap(),
                root: r.root.clone(),
                manager: manage(&r.root).unwrap(),
            };
            let saved = fs::read(r.path(PROGRESS)).unwrap();
            if !during {
                other.reseal(change);
            }
            let result = collect_checked(&r.root, &mut r.manager, &mut |step| {
                if step == "ran" && during {
                    fs::write(other.path(PROGRESS), &saved).unwrap();
                    other.reseal(change);
                }
                Ok(())
            });
            assert!(result.is_err(), "{name} {during}");
            assert_eq!(r.preview().phase, Phase::Held, "{name} {during}");
            r.blocked("forward_state");
            for role in [Role::Legacy, Role::Achan] {
                assert!(r.manager.status(role).unwrap().quiet(), "{name} {during}");
            }
            // Nothing of it was recorded, so the right batch is enough.
            let after = r.record().unwrap();
            assert!(after.reached(&before) && before.reached(&after), "{name}");
        }
    }
}

/// The gate hands the pinned batch over as `capture` gets it. What a batch can
/// write is tested in `files.rs`, against `capture` itself.
#[test]
fn gate_lets_only_the_pinned_saves_move_on() {
    let r = pinned_open();
    let (config, state) = loaded(&r.path("relay"));
    let open = ledger(&r);
    let empty = json!({"pending":{},"completed":{},"manifest_sha":null,"publishing":null});
    let (key, save) = open["pending"].as_object().unwrap().iter().next().unwrap();
    let change = |pointer: &str, new: Value| {
        let mut value = open.clone();
        *value.pointer_mut(pointer).unwrap() = new;
        value
    };
    let mut unlisted = open.clone();
    unlisted["pending"][&"b".repeat(64)] = save.clone();
    let mut confirmed = empty.clone();
    confirmed["completed"][key] = save["proof"].clone();
    confirmed["manifest_sha"] = json!("c".repeat(64));
    let seal = |value: &Value| evidence(&state, Some(value), &config);
    for (name, from, to, kept) in [
        ("same", &open, &open, true),
        ("claimed", &empty, &open, true),
        ("lost", &open, &empty, false),
        ("unlisted", &empty, &unlisted, false),
        // The Save timed out, so this batch cannot confirm it.
        ("confirmed", &open, &confirmed, false),
        (
            "other proof",
            &empty,
            &change(&format!("/pending/{key}/proof"), json!("q")),
            false,
        ),
        (
            "announced",
            &open,
            &change("/publishing", json!([key, "c".repeat(64)])),
            false,
        ),
    ] {
        assert_eq!(seal(from).reached(&seal(to)), kept, "{name}");
    }
}

#[test]
fn gate_holds_for_a_changed_ledger_or_manifest_of_a_pinned_batch() {
    let other = json!("c".repeat(64));
    // "completed" confirms the open Save without closing it, with a manifest
    // that fits. The last case changes only the published manifest.
    for (field, value) in [
        ("manifest_sha", other.clone()),
        ("publishing", json!(["d".repeat(64), other])),
        ("slug", json!("beta")),
        ("stopped_at", json!(FIRST)),
        ("completed", Value::Null),
        ("manifest", Value::Null),
    ] {
        for during in [true, false] {
            let mut r = pinned_open();
            let before = json!(r.record().unwrap());
            let saved = PROGRESS_FILES.map(|path| fs::read(r.path(path)).unwrap());
            let (mut claims, value) = (ledger(&r), value.clone());
            let paths = PROGRESS_FILES.map(|path| r.path(path));
            let manifest = r.path(MANIFEST);
            let damage = move || {
                if matches!(field, "manifest" | "completed") {
                    fs::create_dir_all(manifest.parent().unwrap()).unwrap();
                    fs::write(&manifest, b"{}\n").unwrap();
                }
                if field == "completed" {
                    let open = claims["pending"].as_object().unwrap().iter().next();
                    let (key, save) = open.map(|(k, v)| (k.clone(), v.clone())).unwrap();
                    claims["completed"][key] = save["proof"].clone();
                    claims["manifest_sha"] = json!(sha(b"{}\n"));
                } else if field == "manifest" {
                    // The ledger stays as it was.
                } else if matches!(field, "slug" | "stopped_at") {
                    let open = claims["pending"].as_object_mut().unwrap();
                    open.values_mut().next().unwrap()[field] = value;
                } else {
                    claims[field] = value;
                }
                // The same batch and counters as in the record.
                fs::write(&paths[0], &saved[0]).unwrap();
                fs::write(&paths[1], files::sealed_unchecked(&claims)).unwrap();
            };
            let mut damage = Some(damage);
            if !during {
                damage.take().unwrap()();
            }
            let result = collect_checked(&r.root, &mut r.manager, &mut |step| {
                if step == "ran" && during {
                    damage.take().unwrap()();
                }
                Ok(())
            });
            assert!(result.is_err(), "{field} {during}");
            assert_eq!(r.preview().phase, Phase::Held, "{field} {during}");
            // A ledger no relay writes is damaged, whatever the record says.
            r.blocked(if matches!(field, "manifest" | "completed") {
                "file_evidence"
            } else {
                "forward_state"
            });
            for role in [Role::Legacy, Role::Achan] {
                assert!(r.manager.status(role).unwrap().quiet(), "{field} {during}");
            }
            assert_eq!(json!(r.record().unwrap()), before, "{field} {during}");
        }
    }
}

/// The record has no batch yet, so the pinned one is newer.
#[test]
fn gate_holds_for_a_changed_manifest_under_a_newer_pinned_batch() {
    let files: Value = serde_json::from_slice(FILES).unwrap();
    let mut r = unpinned_with(&files[0]);
    let manifest = r.path(MANIFEST);
    let result = collect_checked(&r.root, &mut r.manager, &mut |step| {
        if step == "ran" {
            fs::create_dir_all(manifest.parent().unwrap()).unwrap();
            fs::write(&manifest, b"{}\n").unwrap();
        }
        Ok(())
    });
    assert_eq!(result.err(), Some(Error::Expired));
    assert!(loaded(&r.path("relay")).1.pending.is_some());
    assert_eq!(r.preview().phase, Phase::Held);
    r.blocked("file_evidence");
    assert!(r.record().unwrap().batch.is_none());
    for role in [Role::Legacy, Role::Achan] {
        assert!(r.manager.status(role).unwrap().quiet());
    }
}

/// A recovery that fails again at any clock check leaves only what the gate
/// accepts, and the next one finishes the batch.
#[test]
fn gate_never_holds_for_a_recovery_that_failed_again() {
    let files: Value = serde_json::from_slice(FILES).unwrap();
    let mut confirmed = files[1].clone();
    confirmed["operation"] = json!("save");
    // Open Saves, an announced row, a published row and confirmed Saves.
    let row = [
        (1, false, false, 0),
        (1, true, false, 0),
        (1, true, true, 0),
        (0, false, true, 1),
    ];
    for (name, mut r, tick, expected) in [
        ("unconfirmed", pinned_with(&files[0]), 1, &row[..1]),
        ("confirmed", pinned_with(&confirmed), 1, &row[..]),
        ("older Save confirmed", pinned_confirm(), 2, &row[..]),
    ] {
        let start = tree(&r.root);
        let mut states = BTreeSet::new();
        for n in 1.. {
            r.rewind(&start);
            expire_after(&r, tick, n);
            if collect(&r.root, &mut r.manager).is_ok() {
                break;
            }
            assert_eq!(r.preview().phase, Phase::Active, "{name} {n}");
            if loaded(&r.path("relay")).1.pending.is_some() {
                let claims = ledger(&r);
                let count = |list: &str| claims[list].as_object().unwrap().len();
                states.insert((
                    count("pending"),
                    !claims["publishing"].is_null(),
                    r.path(MANIFEST).exists(),
                    count("completed"),
                ));
            }
            r.edit(SETTINGS, &format!("/ticks/{tick}/checks_ms"), json!([]));
            collect(&r.root, &mut r.manager).unwrap();
            assert!(loaded(&r.path("relay")).1.pending.is_none(), "{name} {n}");
        }
        // The clock ran out after each write of the ledger and the manifest.
        for state in expected {
            assert!(states.contains(state), "{name}: {state:?} of {states:?}");
        }
    }
}

/// Every state that a crash can leave while a row is published.
#[test]
fn gate_accepts_every_state_of_an_unfinished_row() {
    let (first, both) = (&b"{\"a\":1}\n"[..], &b"{\"a\":1}\n{\"b\":2}\n"[..]);
    let claims = |manifest: Option<&[u8]>, announced: Option<&[u8]>| {
        json!({"pending":{},"completed":{},"manifest_sha":manifest.map(sha),
            "publishing":announced.map(|bytes| ("k", sha(bytes)))})
    };
    for (name, claims, manifest, fits) in [
        ("nothing", claims(None, None), &b""[..], true),
        ("announced", claims(None, Some(first)), b"", true),
        ("first row", claims(None, Some(first)), first, true),
        ("committed", claims(Some(first), None), first, true),
        (
            "next announced",
            claims(Some(first), Some(both)),
            first,
            true,
        ),
        ("next row", claims(Some(first), Some(both)), both, true),
        ("row lost", claims(Some(both), None), first, false),
        ("row not announced", claims(Some(first), None), both, false),
        (
            "wrong rows before",
            claims(Some(both), Some(both)),
            first,
            false,
        ),
        (
            "earlier rows unknown",
            claims(None, Some(both)),
            both,
            false,
        ),
    ] {
        let found = files::inspect_pinned(Some(&claims), manifest).is_ok();
        assert_eq!(found, fits, "{name}");
    }
}

#[test]
fn gate_lets_an_entry_leave_only_by_the_rule_of_its_list() {
    let config = Runtime::parse(Some(RUNTIME.to_vec())).unwrap();
    let hash = |n: usize| format!("{n:064x}");
    let of = |range: std::ops::Range<usize>| range.map(hash).collect::<Vec<_>>();
    let new = |n: usize| of(1000..1000 + n);
    let state = |cycles, rings: &[String], retry: &[String]| {
        let mut state = Progress::default();
        state.health.cycles = cycles;
        state
            .dedupe
            .rings
            .insert("Fixture A".into(), rings.to_vec());
        state
            .dedupe
            .retry
            .insert("Fixture A".into(), retry.to_vec());
        state
    };
    type Lists = (Vec<String>, Vec<String>);
    let cases: Vec<(&str, Lists, Lists, bool)> = vec![
        (
            "retry after a turnover that brought an entry back",
            (of(0..200), of(300..303)),
            ([new(100), of(50..51), of(2000..2099)].concat(), vec![]),
            true,
        ),
        // The finding: a full retry list says nothing about the other list.
        ("full retry", (of(0..3), vec![]), (vec![], new(200)), false),
        ("empty", (vec![], vec![]), (vec![], vec![]), true),
        (
            "added",
            (of(0..3), vec![]),
            ([new(2), of(0..3)].concat(), vec![]),
            true,
        ),
        (
            "dropped",
            (of(0..3), vec![]),
            ([new(2), of(0..2)].concat(), vec![]),
            false,
        ),
        (
            "reordered",
            (of(0..3), vec![]),
            (vec![hash(1), hash(0), hash(2)], vec![]),
            false,
        ),
        (
            "added behind",
            (of(0..3), vec![]),
            ([of(0..3), new(1)].concat(), vec![]),
            false,
        ),
        (
            "199 entries",
            (of(0..200), vec![]),
            ([new(9), of(0..190)].concat(), vec![]),
            false,
        ),
        (
            "cut",
            (of(0..200), vec![]),
            ([new(9), of(0..191)].concat(), vec![]),
            true,
        ),
        (
            "full and unchanged",
            (of(0..200), of(300..500)),
            (of(0..200), of(300..500)),
            true,
        ),
        (
            "turned over",
            (of(0..200), vec![]),
            (new(200), vec![]),
            true,
        ),
        (
            "an evicted entry is back",
            (of(0..200), vec![]),
            ([vec![hash(199)], new(9), of(0..190)].concat(), vec![]),
            true,
        ),
        (
            "retry is remembered",
            (vec![], of(0..3)),
            (vec![hash(1)], vec![hash(0), hash(2)]),
            true,
        ),
        (
            "retry is lost",
            (vec![], of(0..3)),
            (new(1), vec![hash(0), hash(2)]),
            false,
        ),
        (
            "retry lost beside a partial turnover",
            (of(0..200), of(300..303)),
            ([new(9), of(0..191)].concat(), of(300..302)),
            false,
        ),
        (
            "retry cut",
            (vec![], of(0..200)),
            (vec![], [new(9), of(0..191)].concat()),
            true,
        ),
        (
            "retry cut, then shorter by successes",
            (vec![], of(0..200)),
            (new(9), of(0..191)),
            true,
        ),
        // A message in both found lists took only one place.
        (
            "retry lost beside new entries in both lists",
            (vec![], of(300..301)),
            (new(100), new(100)),
            false,
        ),
        (
            "retry cut by entries of which some succeeded",
            (vec![], of(300..301)),
            (new(150), of(1100..1200)),
            true,
        ),
        (
            "retry after a turnover",
            (of(0..200), of(300..303)),
            (new(200), vec![]),
            true,
        ),
        (
            "in both lists",
            (of(0..3), of(0..3)),
            (of(0..3), vec![hash(0)]),
            true,
        ),
        (
            "in both lists, succeeded and cut",
            (of(0..200), vec![hash(199), hash(300)]),
            ([new(9), of(0..191)].concat(), vec![hash(300)]),
            true,
        ),
    ];
    for (name, before, after, kept) in cases {
        let before = evidence(&state(1, &before.0, &before.1), None, &config);
        let after = evidence(&state(2, &after.0, &after.1), None, &config);
        assert_eq!(before.reached(&after), kept, "{name}");
    }

    // A pinned batch cuts the end of the retry list. Finishing restores it.
    let mut open = state(1, &of(0..3), &[new(9), of(300..491)].concat());
    let batch = loaded(&pinned().path("relay")).1.pending;
    open.pending = batch;
    let open = evidence(&open, None, &config);
    let list = |retry: &[String]| {
        let ring = [new(9), of(0..3)].concat();
        evidence(&state(2, &ring, retry), None, &config)
    };
    assert!(open.reached(&list(&of(300..500))));
    let mut lost = of(300..500);
    lost.remove(5);
    // Below the most entries the list can have held.
    assert!(!open.reached(&list(&lost[..100])));
}

/// A retry recorded before IDs of messages with a pipe changed finishes under
/// the new ID. The history then has the old one too.
#[test]
fn gate_accepts_a_retry_that_finished_under_its_new_id() {
    use crate::messages::{Row, normalize, record};
    let config = Runtime::parse(Some(RUNTIME.to_vec())).unwrap();
    let old = "83a098b3365cc9bb0c2a5e0b8a2da00ad8d326c3d8fa88c99c4c3134cc37821c";
    let room = "Fixture A";
    let row: Row = serde_json::from_value(json!({"sender":"fixture-source",
        "text":"left|right","sent_at":"2026-01-10T11:40:00+09:00"}))
    .unwrap();
    let mut state = Progress::default();
    state.dedupe.retry.insert(room.into(), vec![old.into()]);
    let before = evidence(&state, None, &config);
    let (now, dedupe) = ("2026-01-10T11:45:00+09:00", &mut state.dedupe);
    let scan = normalize(room, "alpha", now, &[row], dedupe, None, &|_| Ok(vec![])).unwrap();
    record(dedupe, room, &scan.events[0], true).unwrap();
    state.health.cycles += 1;
    assert!(state.dedupe.retry[room].is_empty());
    assert!(before.reached(&evidence(&state, None, &config)));
    state.dedupe.rings.get_mut(room).unwrap().pop();
    assert!(!before.reached(&evidence(&state, None, &config)));
}

/// Two recorded retries can change places. Both left a full list, by a
/// success or by a cut, and then failed again in the other order. A list that
/// was full before can even end with the same entries and nothing else changed.
#[test]
fn gate_accepts_retries_that_failed_again_in_another_order() {
    use crate::messages::{Row, WINDOW, normalize, record};
    let config = Runtime::parse(Some(RUNTIME.to_vec())).unwrap();
    // Each step is one cycle, with no more messages than a cycle takes.
    let step = |state: &mut Progress, day: u32, texts: &[String], success: bool| {
        assert!(texts.len() <= WINDOW);
        let row = |text: &String| -> Row {
            serde_json::from_value(json!({"sender":"fixture-source","text":text,
                "sent_at":format!("2026-01-{day}T11:40:00+09:00")}))
            .unwrap()
        };
        let rows: Vec<_> = texts.iter().map(row).collect();
        let now = format!("2026-01-{day}T11:45:00+09:00");
        let dedupe = &mut state.dedupe;
        let scan = normalize("Fixture A", "alpha", &now, &rows, dedupe, None, &|_| {
            Ok(vec![])
        })
        .unwrap();
        assert_eq!(scan.events.len(), texts.len());
        for event in &scan.events {
            record(dedupe, "Fixture A", event, success).unwrap();
        }
        state.health.cycles += 1;
    };
    let texts =
        |name: &str, n: usize| -> Vec<String> { (0..n).map(|i| format!("{name} {i}")).collect() };
    for (recorded, turned_over) in [(2, true), (2, false), (HISTORY, false)] {
        let mut state = Progress::default();
        let old = texts("old", recorded);
        for part in old.chunks(WINDOW) {
            step(&mut state, 10, part, false);
        }
        let retries = |state: &Progress| state.dedupe.retry["Fixture A"].clone();
        let (before, first) = (retries(&state), evidence(&state, None, &config));
        assert_eq!(before.len(), recorded);
        let (last, rest) = old.split_last().unwrap();
        let (previous, rest) = rest.split_last().unwrap();
        if turned_over {
            step(&mut state, 10, std::slice::from_ref(previous), true);
        }
        for part in texts("more", HISTORY).chunks(WINDOW) {
            step(&mut state, 10, part, turned_over);
        }
        // The recorded messages come again, and fail again.
        let mut again = rest.to_vec();
        if !turned_over {
            again.push(last.clone());
        }
        again.push(previous.clone());
        for part in again.chunks(WINDOW) {
            step(&mut state, 11, part, false);
        }
        let after = retries(&state);
        assert_eq!(after[..2], [before[1].clone(), before[0].clone()]);
        if recorded == HISTORY {
            assert_eq!(after[2..], before[2..]);
            assert!(state.dedupe.rings.is_empty());
        }
        let found = evidence(&state, None, &config);
        assert!(first.reached(&found), "{recorded} {turned_over}");
    }
}

#[test]
fn gate_refuses_a_list_no_relay_writes() {
    let hash = |n: usize| format!("{n:064x}");
    let long: Vec<_> = (0..HISTORY + 1).map(hash).collect();
    let twice = vec![hash(1), hash(2), hash(1)];
    for list in [long, twice] {
        for kind in ["rings", "retry"] {
            let (r, _) = Command::Second.story();
            r.edit(
                CHECKPOINT,
                &format!("/dedupe/{kind}/Fixture A"),
                json!(list),
            );
            r.edit(CHECKPOINT, "/counts/cycles", json!(20));
            r.blocked("checkpoint");

            let (mut r, _) = Command::Rollback.story();
            r.reseal(|state| {
                let lists = match kind {
                    "rings" => &mut state.dedupe.rings,
                    _ => &mut state.dedupe.retry,
                };
                lists.insert("Fixture A".into(), list.clone());
                state.health.cycles += 1;
            });
            // The ordinary start does not judge it.
            assert!(run(&r.path("relay"), RelayAction::Status).is_ok());
            let held = rollback(&r.root, &mut r.manager).unwrap();
            assert_eq!(held.phase, Phase::Held, "{kind}");
            r.blocked("forward_state");
        }
    }
}

/// What the operator does with the new relay while the command is down.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Choice {
    Nothing,
    Pause,
    Resume,
    ResumePause,
    ResumeRunPause,
}

impl Choice {
    /// Returns the last choice, if the relay could take it.
    fn make(self, r: &Rehearsal) -> Option<bool> {
        let relay = r.path("relay");
        let act = |action| run(&relay, action).is_ok();
        let done = match self {
            Self::Nothing => false,
            Self::Pause => act(RelayAction::Pause),
            Self::Resume => act(RelayAction::Resume),
            Self::ResumePause => act(RelayAction::Resume) && act(RelayAction::Pause),
            Self::ResumeRunPause => r.advance() && act(RelayAction::Pause),
        };
        done.then_some(self != Self::Resume)
    }
}

/// The old relay gets the last pause or resume the operator chose.
fn every_choice(command: Command) {
    use Choice::*;
    for started in [false, true] {
        let mut r = command.story().0;
        // The old relay's own setting is the newest choice until an import.
        if matches!(command, Command::First | Command::Second) {
            r.edit(CHECKPOINT, "/claims/paused", json!(started));
        } else if started && command == Command::Rollback {
            run(&r.path("relay"), RelayAction::Pause).unwrap();
        } else if started {
            r = Rehearsal::new();
            r.edit(CHECKPOINT, "/claims/paused", json!(true));
            takeover(&r.root, &mut r.manager).unwrap();
        }
        let start = tree(&r.root);
        for step in command.steps() {
            // The other choices do not depend on where the story started.
            let choices = [Nothing, Resume, Pause, ResumePause, ResumeRunPause];
            for choice in choices.into_iter().take(if started { 2 } else { 5 }) {
                let context = format!("{command:?} {started} {step} {choice:?}");
                r.rewind(&start);
                let stopped = command.run(&mut r, &mut stop_at(step));
                assert_eq!(stopped.err(), Some(Error::Storage), "{context}");
                let made = choice.make(&r);
                // Before the import, the old relay went on last.
                let early = matches!(command, Command::First | Command::Second)
                    && TAKEOVER[..5].contains(step);
                // A collection resumes the relay on request.
                let resumed = command == Command::Collect && *step != "checked";
                let last = match made {
                    Some(paused) if !early => paused,
                    _ => started && !resumed,
                };
                match command {
                    // Repeated, it would resume again.
                    Command::Collect => {}
                    _ if matches!(*step, "active" | "rolled_back") => {}
                    _ => drop(command.run(&mut r, &mut |_| Ok(()))),
                }
                if r.preview().phase == Phase::RolledBack && *step == "rolled_back" {
                    takeover(&r.root, &mut r.manager).unwrap();
                }
                if r.preview().phase == Phase::Active {
                    rollback(&r.root, &mut r.manager).unwrap();
                }
                let phase = r.preview().phase;
                if early && choice == ResumeRunPause && made.is_some() && phase == Phase::Held {
                    // Both relays worked. No pause decides that.
                    continue;
                }
                assert_eq!(phase, Phase::RolledBack, "{context}: {:?}", r.preview());
                let saved = get(&r.path(CHECKPOINT))["claims"]["paused"].clone();
                assert_eq!(saved, json!(last), "{context}");
                r.one_writer();
                r.sending_off();
            }
        }
    }
}

#[test]
fn gate_takeover_keeps_the_last_choice_at_any_step() {
    every_choice(Command::First);
}

#[test]
fn gate_collect_keeps_the_last_choice_at_any_step() {
    every_choice(Command::Collect);
}

#[test]
fn gate_rollback_keeps_the_last_choice_at_any_step() {
    every_choice(Command::Rollback);
}

#[test]
fn gate_second_takeover_keeps_the_last_choice_at_any_step() {
    every_choice(Command::Second);
}

/// A choice counts once. A later one by the old relay is newer.
#[test]
fn gate_uses_an_old_choice_only_once() {
    let mut r = Rehearsal::new();
    takeover(&r.root, &mut r.manager).unwrap();
    run(&r.path("relay"), RelayAction::Pause).unwrap();
    rollback(&r.root, &mut r.manager).unwrap();
    let paused = |r: &Rehearsal| get(&r.path(CHECKPOINT))["claims"]["paused"].clone();
    assert_eq!(paused(&r), json!(true));
    // The operator resumes the old relay, which then goes down for good.
    r.edit(CHECKPOINT, "/claims/paused", json!(false));
    for _ in 0..2 {
        takeover(&r.root, &mut r.manager).unwrap();
        rollback(&r.root, &mut r.manager).unwrap();
        assert_eq!(paused(&r), json!(false));
    }

    // Paused by hand after the export, but the old relay went on after that.
    let (mut r, _) = Command::Rollback.story();
    assert!(rollback_checked(&r.root, &mut r.manager, &mut stop_at("verified_off")).is_err());
    run(&r.path("relay"), RelayAction::Pause).unwrap();
    r.edit(CHECKPOINT, "/counts/cycles", json!(9));
    rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(paused(&r), json!(false));
    takeover(&r.root, &mut r.manager).unwrap();
    rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(paused(&r), json!(false));
}

#[test]
fn gate_marks_only_its_own_pause_and_never_as_evidence() {
    let marker = |r: &Rehearsal| get(&r.path(PROGRESS))[2].get("paused_by_gate").cloned();
    let mut r = pinned();
    let known = |r: &Rehearsal| {
        let (config, state) = loaded(&r.path("relay"));
        evidence(&state, None, &config)
    };
    let before = known(&r);
    assert_eq!(marker(&r), None);
    rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(marker(&r), Some(json!(true)));
    assert!(before.same(&known(&r)));
    for action in [RelayAction::Pause, RelayAction::Resume] {
        let (mut r, _) = Command::Collect.story();
        assert_eq!(marker(&r), Some(json!(true)));
        let relay = r.path("relay");
        // A manual run under the gate's pause. Its batch never has the marker.
        run(&relay, RelayAction::Once).unwrap();
        assert_eq!(marker(&r), Some(json!(true)));
        run(&relay, action).unwrap();
        assert_eq!(marker(&r), None);
        rollback(&r.root, &mut r.manager).unwrap();
    }
}

/// The operator may choose again while a batch is pinned. Finishing it takes
/// the pause and whose it is from the state of that moment.
#[test]
fn gate_finishes_a_batch_under_the_pause_of_that_moment() {
    for (choice, paused, by_gate) in [
        (None, true, true),
        (Some(RelayAction::Pause), true, false),
        (Some(RelayAction::Resume), false, false),
    ] {
        let context = format!("{paused} {by_gate}");
        let (mut r, _) = Command::Collect.story();
        let relay = r.path("relay");
        let at = get(&r.path(SETTINGS))["ticks"][1]["at_ms"].clone();
        let late = json!(at.as_u64().unwrap() + 5000);
        r.edit(SETTINGS, "/ticks/1/checks_ms", json!([at, at, at, late]));
        assert_eq!(run(&relay, RelayAction::Once).err(), Some(Error::Expired));
        // Pinned under the gate's pause, which is not part of the batch.
        let (_, state) = loaded(&relay);
        assert!(state.claims.paused && state.paused_by_gate, "{context}");
        let next = state.pending.unwrap().next;
        assert!(next.claims.paused && !next.paused_by_gate, "{context}");
        if let Some(action) = choice {
            run(&relay, action).unwrap();
        }
        r.edit(SETTINGS, "/ticks/1/checks_ms", json!([]));
        run(&relay, RelayAction::Once).unwrap();
        let (_, state) = loaded(&relay);
        assert!(state.pending.is_none(), "{context}");
        assert_eq!(
            (state.claims.paused, state.paused_by_gate),
            (paused, by_gate)
        );
        // Only the operator's own pause reaches the old relay.
        rollback(&r.root, &mut r.manager).unwrap();
        let saved = get(&r.path(CHECKPOINT))["claims"]["paused"].clone();
        assert_eq!(saved, json!(paused && !by_gate), "{context}");
    }
}

#[test]
fn gate_holds_and_still_returns_the_error_from_before_the_stop() {
    let (mut r, _) = Command::Rollback.story();
    let (path, copy) = (r.path(PROGRESS), r.path("copy"));
    let done = r.path(DONE).join("maybe.json");
    set(&done, &json!({"schema":"kakao-send/v1","id":"other"}));
    fs::rename(&path, &copy).unwrap();
    symlink(&copy, &path).unwrap();
    let result = rollback_checked(&r.root, &mut r.manager, &mut |step| {
        if step == "journal" {
            fs::remove_file(&path).unwrap();
            fs::rename(&copy, &path).unwrap();
            fs::remove_file(&done).unwrap();
        }
        Ok(())
    });
    assert_eq!(result.err(), Some(Error::Isolation));
    assert_eq!(r.preview().phase, Phase::Held);
    r.blocked("send_evidence");
    for role in [Role::Legacy, Role::Achan] {
        assert!(r.manager.status(role).unwrap().quiet());
    }
    let found = rollback(&r.root, &mut r.manager).unwrap();
    assert_eq!(found.phase, Phase::RolledBack);
}

/// Puts a link to a valid and newer copy in place of `local`.
fn exchange(local: &Path, away: &Path, decoy: &Path) {
    fs::create_dir(decoy).unwrap();
    for entry in fs::read_dir(local).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            fs::copy(&path, decoy.join(path.file_name().unwrap())).unwrap();
        }
    }
    let path = decoy.join("progress.json");
    if path.exists() {
        let mut state: Progress = serde_json::from_value(get(&path)[2].clone()).unwrap();
        state.health.cycles += 50;
        fs::write(&path, state.sealed().unwrap()).unwrap();
    }
    fs::rename(local, away).unwrap();
    symlink(decoy, local).unwrap();
}

/// The exchange happens between two reads of one check.
#[test]
fn gate_reads_state_only_through_the_opened_directory() {
    let (r, _) = Command::Rollback.story();
    let (_, state) = loaded(&r.path("relay"));
    // The state does not use this ledger. It only gives the test its moment.
    fs::write(r.path(LEDGER), b"{}").unwrap();
    let outside = tempfile::tempdir().unwrap();
    let base = outside.path().canonicalize().unwrap();
    let local = r.path("relay/local");
    let mut gate = Gate::open(&r.root, &r.manager, true).unwrap();
    after_read("file-claims.json", move || {
        exchange(&local, &base.join("away"), &base.join("local"));
    });
    let seen = gate.take().unwrap();
    let Ok((_, found)) = gate.compare(Role::Legacy, &seen) else {
        panic!("refused");
    };
    assert!(r.path("relay/local").is_symlink());
    assert_eq!(found.cycles, state.health.cycles);
}

/// `relay/local` leads to a valid and newer copy outside the root, either from
/// one step on or when the command is repeated. Nothing is read from there.
fn every_exchange(command: Command) {
    let (mut r, _) = command.story();
    let start = tree(&r.root);
    for step in command.steps() {
        for repeated in [false, true] {
            let context = format!("{command:?} {step} {repeated}");
            r.rewind(&start);
            let outside = tempfile::tempdir().unwrap();
            let decoy = outside.path().canonicalize().unwrap().join("local");
            let (local, away) = (r.path(LOCAL), outside.path().join("away"));
            let exchange = || {
                exchange(&local, &away, &decoy);
                tree(&decoy)
            };
            let mut saved = None;
            let result = command.run(&mut r, &mut |now| {
                if now == *step {
                    if repeated {
                        return Err(Error::Storage);
                    }
                    saved = Some(exchange());
                }
                Ok(())
            });
            if repeated {
                saved = Some(exchange());
                let before = tree(&r.root.join("legacy"));
                let refused = command.run(&mut r, &mut |_| Ok(())).err();
                assert_eq!(refused, Some(Error::Isolation), "{context}");
                assert_eq!(tree(&r.root.join("legacy")), before, "{context}");
            } else {
                // Only after the last look at the relay can it still succeed.
                let last = ["active", "recorded", "rolled_back"].contains(step);
                assert_eq!(result.is_ok(), last, "{context}: {:?}", result.err());
            }
            assert_eq!(tree(&decoy), saved.unwrap(), "{context}");
            fs::remove_file(&local).unwrap();
            fs::rename(&away, &local).unwrap();
            r.one_writer();
            r.manager.poll().unwrap();
            assert_eq!(r.manager.sends(), 0, "{context}");
            assert!(r.record().unwrap().cycles < 50, "{context}");
            // With the right directory back, the rehearsal can go on.
            if r.preview().phase != Phase::RolledBack {
                let found = rollback(&r.root, &mut r.manager).unwrap();
                assert_eq!(found.phase, Phase::RolledBack, "{context}: {found:?}");
            }
        }
    }
}

#[test]
fn gate_never_reads_an_exchanged_directory() {
    for command in [Command::Second, Command::Collect, Command::Rollback] {
        every_exchange(command);
    }
}

#[test]
fn gate_holds_for_a_lasting_error_after_a_run() {
    let (mut r, _) = Command::Collect.story();
    let (path, copy) = (r.path(PROGRESS), r.path("copy"));
    let result = collect_checked(&r.root, &mut r.manager, &mut |step| {
        if step == "ran" {
            fs::rename(&path, &copy).unwrap();
            symlink(&copy, &path).unwrap();
        }
        Ok(())
    });
    assert_eq!(result.err(), Some(Error::Isolation));
    for role in [Role::Legacy, Role::Achan] {
        assert!(r.manager.status(role).unwrap().quiet());
    }
    fs::remove_file(&path).unwrap();
    fs::rename(&copy, &path).unwrap();
    assert_eq!(r.preview().phase, Phase::Held);
}

/// The path leads to other real directories than the opened ones.
#[test]
fn gate_compares_the_opened_directories_with_the_path() {
    let swap = |r: &Rehearsal| {
        let local = r.path(LOCAL);
        fs::rename(&local, r.path("relay/away")).unwrap();
        fs::create_dir(&local).unwrap();
        for file in ["runtime.json", "progress.json", "binding.json"] {
            let _ = fs::copy(r.path("relay/away").join(file), local.join(file));
        }
    };
    let back = |r: &Rehearsal| {
        fs::remove_dir_all(r.path(LOCAL)).unwrap();
        fs::rename(r.path("relay/away"), r.path(LOCAL)).unwrap();
    };
    let refused = Some(Error::Binding);

    // Before the first import there is no binding that could tell.
    let r = Rehearsal::new();
    let root = Root::open(&r.root).unwrap();
    swap(&r);
    let path = root.relay_path();
    assert_eq!(Session::inspect_import(&path, &root.relay).err(), refused);
    fs::remove_file(r.path("relay/away/incumbent.running")).unwrap();
    let locks = root.relay_locks().unwrap();
    let adopted = Session::adopt(&path, &root.relay.root, locks, true, false);
    assert_eq!(adopted.err().map(|(error, _)| error), refused);

    // A manager that was opened on the other directory starts nothing.
    let (mut r, _) = Command::Collect.story();
    halt(&mut r.manager, Role::Achan).unwrap();
    swap(&r);
    let mut manager = manage(&r.root).unwrap();
    back(&r);
    assert_eq!(manager.start(Role::Achan).err(), refused);
    assert!(r.manager.status(Role::Achan).unwrap().quiet());
    r.manager.start(Role::Achan).unwrap();
}
