//! Whole live cycles over the fake helper and synthetic dumps. Nothing here is
//! evidence about a device, a permission or a real chat.
use super::*;
use crate::{
    helper::tests::Fake,
    storage::{CHANGED, WATCH},
};
use serde_json::{Value, json};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::{
    cell::Cell,
    collections::BTreeSet,
    env, fs,
    os::unix::process::ExitStatusExt,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    path::PathBuf,
    process::{Command, Stdio},
    rc::Rc,
};

/// 2026-01-10T11:45:01+09:00.
const START: u64 = 1_768_013_101_000;
const MINUTE: u64 = 60_000;
/// Between two turns of the loop.
const HALF: u64 = MINUTE / 2;
const DAY: u64 = 24 * 60 * MINUTE;
/// 11:00 on the day of `START`.
const ENTRY: u64 = START - 45 * MINUTE - 1000;
const ROOMS: [(&str, &str); 3] = [
    ("Fixture A", "alpha"),
    ("Fixture B", "beta"),
    ("Fixture C", "gamma"),
];
const FIRST: [&str; 5] = [
    "check",
    "status",
    "open|--title=Fixture A",
    "read|--window=3",
    "close|--window=3",
];

type Reader<'a> = Collector<
    Box<dyn FnMut() -> Result<u64> + 'a>,
    Box<dyn FnMut(&Pin, Stop) -> Result<Option<helper::Cycle>> + 'a>,
    Box<dyn FnMut(Duration) + 'a>,
>;

fn tagged(error: &str) -> String {
    format!(r#"code=1; line='{{"error":"{error}"}}'"#)
}

fn pinned(pin: &Pin) -> Value {
    json!({"path":pin.path, "sha256":pin.sha256, "version":pin.version,
        "requirement":pin.requirement})
}

/// Run `script` only for the first call that reaches it.
fn once(script: &str) -> String {
    format!("[ -e \"$dir/used\" ] || {{ : > \"$dir/used\"; {script}; }}")
}

struct World {
    _dir: Option<tempfile::TempDir>,
    root: PathBuf,
    fake: Fake,
    now: Rc<Cell<u64>>,
    /// How far the clock moves after each time that it is asked.
    step: u64,
    waits: Cell<u32>,
    /// How many turns of the loop have ended.
    turned: Cell<usize>,
    /// The most bytes of a saved state.
    limit: usize,
    /// After how many opened rooms a cycle is asked to end.
    stop: usize,
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for name in ["bus", "local"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        fs::write(root.join(".achan-relay"), b"achan-relay-live/v1\n").unwrap();
        // Each action runs a script of its room, which `open` notes down.
        let open = r#"room=${2#--title=}; printf '%s' "$room" > "$dir/room"
            [ -f "$dir/open.$room" ] && . "$dir/open.$room""#;
        let read = r#"room=$(cat "$dir/room")
            dump=$(sed "s/70007/$window/;s/70001/$n/" "$dir/dump.$room")
            result="{\"window_id\":$window,\"scan_id\":$n,\"dump\":$dump}"
            [ -f "$dir/read.$room" ] && . "$dir/read.$room""#;
        let close = r#"room=$(cat "$dir/room")
            [ -f "$dir/close.$room" ] && . "$dir/close.$room""#;
        let world = Self {
            _dir: Some(dir),
            root,
            fake: Fake::new()
                .answer("open", open)
                .answer("read", read)
                .answer("close", close),
            now: Rc::new(Cell::new(START)),
            step: 0,
            waits: Cell::new(0),
            turned: Cell::new(0),
            limit: storage::LIMIT as usize,
            stop: usize::MAX,
        };
        world.settings(|_| {});
        world.dumps(START, &[("SYNTHETIC_BODY", "11:40")]);
        world
    }

    fn settings(&self, change: impl Fn(&mut Value)) {
        let room = |(name, slug): &(&str, &str)| {
            json!({"name":name, "chat_id":format!("fixture-{slug}"), "slug":slug,
                "managed":true, "send_allowed":false, "priority":"high", "read_allowed":true})
        };
        let mut settings = json!({
            "schema":"achan-relay-runtime/v2",
            "schedule":{"mode":"interval", "seconds":60},
            "rooms":ROOMS.iter().map(room).collect::<Vec<_>>(),
            "live":{"helper":pinned(&self.fake.pin())},
        });
        change(&mut settings);
        fs::write(self.root.join("local/runtime.json"), settings.to_string()).unwrap();
    }

    /// A daily run at 11:00, on a relay that was first started before it.
    fn daily(&self) {
        self.settings(|s| s["schedule"] = json!({"mode":"daily", "at":"11:00"}));
        let now = self.now.replace(START - 60 * MINUTE);
        assert_eq!(self.cycle().unwrap().cycles, 0);
        assert!(self.fake.calls().is_empty());
        self.now.set(now);
    }

    /// What the helper runs for one action of one room.
    fn script(&self, action: &str, room: usize, script: &str) {
        let name = format!("{action}.{}", ROOMS[room].0);
        fs::write(self.fake.root.join(name), script).unwrap();
    }

    fn unscript(&self) {
        for action in ["open", "read", "close"] {
            (0..3).for_each(|room| self.script(action, room, ":"));
        }
    }

    fn dump(&self, room: usize, at: u64, rows: &[(&str, &str)], change: impl Fn(&mut Value)) {
        let whole = json!({"x":0, "y":0, "w":400, "h":640});
        let mut table: Vec<_> = (0..)
            .zip(rows)
            .map(|(i, (text, clock))| {
                json!({"index":10 + i, "frame":{"x":0, "y":60 * i, "w":400, "h":60}, "items":[
                    {"role":"AXStaticText", "value":"fixture-source",
                        "frame":{"x":5, "y":60 * i, "w":60, "h":12}},
                    {"role":"AXTextArea", "value":text,
                        "frame":{"x":5, "y":60 * i + 15, "w":170, "h":30}},
                    {"role":"AXStaticText", "value":format!("2\n오전 {clock}"),
                        "help":"2026. 1. 10.",
                        "frame":{"x":180, "y":60 * i + 30, "w":40, "h":12}}]})
            })
            .collect();
        table.push(json!({"index":10 + rows.len(), "frame":whole, "items":[]}));
        let fetched = chrono::DateTime::from_timestamp_millis(at.try_into().unwrap()).unwrap();
        let mut dump = json!({
            "chat":ROOMS[room].0, "window_id":70007, "scan_id":70001, "ready":true,
            "first_minute_complete":true,
            "fetched_at":fetched.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "transcript":whole, "rows":table});
        change(&mut dump);
        let name = format!("dump.{}", ROOMS[room].0);
        fs::write(
            self.fake.root.join(name),
            json!(dump.to_string()).to_string(),
        )
        .unwrap();
    }

    fn dumps(&self, at: u64, rows: &[(&str, &str)]) {
        (0..3).for_each(|room| self.dump(room, at, rows, |_| {}));
    }

    /// `each` is called before each time that the clock or the helper is used.
    fn reader<'a>(&'a self, each: &'a dyn Fn()) -> Reader<'a> {
        let clock = || {
            each();
            Ok(self.now.replace(self.now.get() + self.step))
        };
        let start = |pin: &Pin, ended: Stop| {
            each();
            assert_eq!(pin.path, self.fake.pin().path);
            Fake::begin(pin, ended)
        };
        // Only the time between two turns passes for the clock. It is written
        // down here again, so that another one does not go unnoticed.
        let turn = Duration::from_millis(HALF);
        let wait = move |time| match time {
            time if time == turn => {
                self.turned.set(self.turned.get() + 1);
                self.now.set(self.now.get() + HALF);
            }
            REDRAW => self.waits.set(self.waits.get() + 1),
            _ => panic!("{time:?}"),
        };
        let mut collector = Reader::new(Box::new(clock), Box::new(start), Box::new(wait));
        assert_eq!(collector.limit, storage::LIMIT as usize);
        collector.limit = self.limit;
        collector
    }

    fn command(&self, action: RelayAction) -> Result<Health> {
        self.request(action)
            .map(|health| health.expect("no other process holds the root"))
    }

    /// A command that can find the root held by another process.
    fn request(&self, action: RelayAction) -> Result<Option<Health>> {
        let before = self.turned.get();
        let mut once = || {
            assert_eq!(self.turned.get(), before, "{action:?} repeats");
            false
        };
        self.reader(&|| {}).command(&self.root, action, &mut once)
    }

    /// The loop for some turns. `after` is called after each of them, when the
    /// clock has moved on to the next.
    fn turns(&self, turns: usize, after: impl Fn(usize)) -> Result<Health> {
        let before = self.turned.get();
        let mut seen = 0;
        self.run(&mut || {
            // It is also asked between two rooms.
            if self.turned.get() - before > seen {
                after(seen);
                seen += 1;
            }
            seen >= turns
        })
    }

    /// The loop until `stop`, which is asked before each turn and each room.
    fn run(&self, stop: Stop) -> Result<Health> {
        self.reader(&|| {})
            .command(&self.root, RelayAction::Run, stop)
            .map(Option::unwrap)
    }

    /// One cycle of a process that starts for it alone.
    fn watched(&self, manual: bool, each: impl Fn()) -> Result<Health> {
        let (session, (config, mut state)) =
            Session::acquire_after(&self.root, |session| session.opened()?.load())?;
        let mut collector = self.reader(&each);
        let result = collector
            .attended(&config, &session, &mut state, manual, &mut || {
                self.opened().len() >= self.stop
            })
            .and_then(|result| result);
        // What the caller holds is what the next start will load.
        let saved = session.opened()?.load()?.1;
        assert_eq!(json!(state), json!(saved));
        result
    }

    /// One cycle that is asked to end as soon as `stop` holds.
    fn stopping(&self, stop: &dyn Fn() -> bool) -> Result<Health> {
        let (session, (config, mut state)) =
            Session::acquire_after(&self.root, |session| session.opened()?.load())?;
        self.reader(&|| {})
            .attended(&config, &session, &mut state, false, &mut || stop())
            .and_then(|result| result)
    }

    /// A process that dies as soon as its cycle is pinned.
    fn pinned(&self) {
        let before = self.messages().len();
        let progress = self.root.join("local/progress.json");
        WATCH.set(Some(Box::new(move |_| {
            let state = fs::read(&progress).unwrap_or_else(|_| b"null".to_vec());
            if !serde_json::from_slice::<Value>(&state).unwrap()[2]["pending"].is_null() {
                resume_unwind(Box::new(()));
            }
        })));
        let ended = catch_unwind(AssertUnwindSafe(|| self.cycle()));
        WATCH.set(None);
        assert!(ended.is_err() && self.messages().len() == before);
    }

    fn cycle(&self) -> Result<Health> {
        self.watched(false, || {})
    }

    fn state(&self) -> Value {
        let session = Session::acquire_after(&self.root, |session| session.opened()?.load());
        json!(session.unwrap().1.1)
    }

    fn status(&self) -> Value {
        let path = self.root.join("bus/status/relay.json");
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    /// Each message on the bus as its room, text and time of capture.
    fn messages(&self) -> Vec<(String, String, String)> {
        let mut found: Vec<_> = tree(&self.root.join("bus/messages"))
            .into_iter()
            .map(|(_, bytes)| {
                let envelope: Value = serde_json::from_slice(&bytes).unwrap();
                let part = |key: &str| envelope["message"][key].as_str().unwrap().to_owned();
                (part("room_slug"), part("text"), part("captured_at"))
            })
            .collect();
        found.sort();
        found
    }

    fn rooms(&self) -> Vec<String> {
        self.messages().into_iter().map(|(room, ..)| room).collect()
    }

    fn opened(&self) -> Vec<String> {
        let calls = self.fake.calls();
        let title = |call: &String| call.strip_prefix("open|--title=Fixture ").map(Into::into);
        calls.iter().filter_map(title).collect()
    }

    /// How often the helper was started.
    fn checks(&self) -> usize {
        let calls = self.fake.calls();
        calls.iter().filter(|call| *call == "check").count()
    }

    fn forget_calls(&self) {
        let _ = fs::remove_file(self.fake.root.join("calls"));
    }
}

fn tree(root: &std::path::Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut all = Vec::new();
    for entry in fs::read_dir(root).into_iter().flatten() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all.extend(tree(&path));
        } else {
            all.push((path.clone(), fs::read(path).unwrap()));
        }
    }
    all.sort();
    all
}

#[test]
fn live_rooms_are_published_with_the_time_of_their_own_dump() {
    // The cycle takes far longer than one dump may be old. The clock is asked
    // before a room is opened, before it is read and after that.
    let mut world = World::new();
    world.step = 2000;
    for room in 0..3 {
        let at = START + 6000 * (room as u64 + 1);
        world.dump(room, at, &[("SYNTHETIC_BODY", "11:40")], |_| {});
    }
    let health = world.cycle().unwrap();
    assert_eq!(
        (health.cycles, health.messages, health.failed_rooms),
        (1, 3, 0)
    );
    assert!(health.ready && !health.pending && !health.send_enabled);
    let at = |room: &str, time: &str| {
        let time = format!("2026-01-10T11:45:{time}+09:00");
        (room.to_owned(), "SYNTHETIC_BODY".to_owned(), time)
    };
    assert_eq!(
        world.messages(),
        [at("alpha", "07"), at("beta", "13"), at("gamma", "19")]
    );
    assert_eq!(world.fake.calls()[..5], FIRST);
    assert_eq!(world.fake.calls().len(), 2 + 3 * 3);

    // Nothing is due yet, so the app is left alone.
    world.forget_calls();
    assert_eq!(world.cycle().unwrap().cycles, 1);
    assert!(world.fake.calls().is_empty());

    // The same rows and a new one, after a restart.
    world.step = 0;
    world.now.set(START + 2 * MINUTE);
    world.dumps(
        START + 2 * MINUTE,
        &[("SYNTHETIC_BODY", "11:40"), ("SYNTHETIC_NEW", "11:46")],
    );
    let health = world.cycle().unwrap();
    assert_eq!(
        (health.cycles, health.messages, health.truncated),
        (2, 6, 0)
    );
    assert_eq!(world.messages().len(), 6);
}

#[test]
fn live_room_failure_publishes_the_other_rooms() {
    let foreign =
        |key: &'static str, value: Value| move |dump: &mut Value| dump[key] = value.clone();
    let undrawn = |dump: &mut Value| {
        dump["rows"][0]["items"][0]["frame"] = json!({"x":5});
    };
    type Case = (&'static str, Box<dyn Fn(&World)>, u32);
    let rows = [("SYNTHETIC_BODY", "11:40")];
    let cases: Vec<Case> = vec![
        // Two chats with one title, and none.
        (
            "twice",
            Box::new(|w| w.script("open", 1, &tagged("[AMBIGUOUS]"))),
            0,
        ),
        (
            "none",
            Box::new(|w| w.script("open", 1, &tagged("[NOT_FOUND]"))),
            0,
        ),
        // Not drawn yet or too old, which another read may change.
        (
            "drawing",
            Box::new(move |w| w.dump(1, START, &rows, foreign("ready", json!(false)))),
            1,
        ),
        ("empty", Box::new(|w| w.dump(1, START, &[], |_| {})), 1),
        (
            "old",
            Box::new(move |w| w.dump(1, START - 5001, &rows, |_| {})),
            1,
        ),
        (
            "blank",
            Box::new(move |w| w.dump(1, START, &[("", "11:40")], |_| {})),
            1,
        ),
        (
            "hole",
            Box::new(move |w| {
                let rows = [rows[0], ("SECOND", "11:41")];
                w.dump(1, START, &rows, |d| d["rows"][1]["index"] = json!(12));
            }),
            1,
        ),
        (
            "flat",
            Box::new(move |w| {
                w.dump(1, START, &rows, |d| {
                    d["rows"][0]["items"][1]["frame"]["h"] = json!(0)
                })
            }),
            1,
        ),
        // The whole view is there, but the converter refuses it.
        (
            "many",
            Box::new(|w| w.dump(1, START, &[("SYNTHETIC_BODY", "11:40"); 101], |_| {})),
            1,
        ),
        (
            "two files",
            Box::new(move |w| {
                let name = json!({"role":"AXStaticText", "file_field":"filename",
                    "value":"synthetic.pdf", "frame":{"x":5, "y":0, "w":60, "h":12}});
                w.dump(1, START, &rows, |d| {
                    d["rows"][0]["items"] = json!([name, name])
                });
            }),
            1,
        ),
        (
            "long name",
            Box::new(move |w| {
                w.dump(1, START, &rows, |d| {
                    d["rows"][0]["items"][0]["value"] = json!("n".repeat(257))
                });
            }),
            1,
        ),
        (
            "no clock",
            Box::new(move |w| {
                w.dump(1, START, &rows, |d| {
                    d["rows"][0]["items"].as_array_mut().unwrap().truncate(2)
                });
            }),
            1,
        ),
        // Its time cannot be read, or the identity is not there yet.
        (
            "no time",
            Box::new(move |w| w.dump(1, START, &rows, foreign("fetched_at", json!("")))),
            1,
        ),
        (
            "no chat",
            Box::new(move |w| w.dump(1, START, &rows, foreign("chat", Value::Null))),
            1,
        ),
        // From the future.
        (
            "early",
            Box::new(move |w| w.dump(1, START + 1, &rows, |_| {})),
            0,
        ),
        // The dump of another room, window or read.
        (
            "chat",
            Box::new(move |w| w.dump(1, START, &rows, foreign("chat", json!("Fixture A")))),
            0,
        ),
        (
            "window",
            Box::new(move |w| w.dump(1, START, &rows, foreign("window_id", json!(3)))),
            0,
        ),
        (
            "scan",
            Box::new(move |w| w.dump(1, START, &rows, foreign("scan_id", json!(4)))),
            0,
        ),
        // A row that is still being drawn does not hide any of these.
        (
            "early row",
            Box::new(move |w| w.dump(1, START + 1, &rows, undrawn)),
            0,
        ),
        (
            "chat row",
            Box::new(move |w| {
                w.dump(1, START, &rows, |d| {
                    undrawn(d);
                    d["chat"] = json!("Fixture A");
                });
            }),
            0,
        ),
    ];
    for (name, change, waits) in cases {
        let world = World::new();
        change(&world);
        let health = world.cycle().unwrap();
        assert_eq!(
            (health.messages, health.failed_rooms, health.pending),
            (2, 1, false),
            "{name}"
        );
        assert_eq!(world.rooms(), ["alpha", "gamma"], "{name}");
        // One other read, in a window of its own, or none.
        assert_eq!(world.waits.get(), waits, "{name}");
        let opened = 3 + world.waits.get() as usize;
        assert_eq!(world.opened().len(), opened, "{name}");
        let state = world.state();
        assert_eq!(state["failures"], json!({"beta":1}), "{name}");
        assert_eq!(state["blocked"], Value::Null, "{name}");
        assert!(state["dates"].get("Fixture B").is_none(), "{name}");
        assert!(!state["dedupe"].to_string().contains("Fixture B"), "{name}");
        let failing = json!([{"slug":"beta", "count":1}]);
        assert_eq!(world.status()["rooms_failing"], failing, "{name}");

        // It is read again in the next slot, and nothing was skipped.
        world.unscript();
        world.now.set(START + MINUTE);
        world.dumps(START + MINUTE, &rows);
        let health = world.cycle().unwrap();
        assert_eq!((health.messages, health.failed_rooms), (3, 0), "{name}");
        assert_eq!(world.rooms(), ["alpha", "beta", "gamma"], "{name}");
    }
}

#[test]
fn live_room_is_read_once_more_while_it_is_drawn() {
    // The second read of the same room is complete.
    for damage in [
        "s/ready\\\\\":true/ready\\\\\":false/",
        "s/11:45/11:44/;s/02:45/02:44/",
        r#"s/\\"index\\":10/\\"index\\":null/"#,
        // The place of the body alone tells whose it is.
        r#"s/\\"frame\\":{[^{}]*170[^{}]*}/\\"frame\\":null/"#,
        // The converter would accept the view without the place of the clock.
        r#"s/\\"frame\\":{[^{}]*180[^{}]*}/\\"frame\\":null/"#,
        // Only the sender and the clock are there.
        r#"s/{[^{}]*{[^{}]*}[^{}]*AXTextArea[^{}]*},//"#,
        // The clock is not there yet.
        r#"s/,{[^{}]*{[^{}]*}[^{}]*help[^{}]*}//"#,
    ] {
        let world = World::new();
        world.dump(1, START, &[("SYNTHETIC_BODY", "11:40")], |d| {
            d["rows"][0]["items"].as_array_mut().unwrap().remove(0);
        });
        let script = once(&format!(
            r#"dump=$(printf '%s' "$dump" | sed '{damage}')
            result="{{\"window_id\":$window,\"scan_id\":$n,\"dump\":$dump}}""#
        ));
        world.script("read", 1, &script);
        assert_eq!(world.cycle().unwrap().messages, 3);
        assert_eq!(world.waits.get(), 1, "{damage}");
        assert_eq!(world.opened(), ["A", "B", "B", "C"]);
        let closed = |call: &&String| call.starts_with("close|");
        assert_eq!(world.fake.calls().iter().filter(closed).count(), 4);
    }
}

#[test]
fn live_file_is_read_once_more_while_its_row_is_drawn() {
    // Any item of the row can be the last one, and a name can grow. Such a view
    // is refused for what it says, before the place of its items matters.
    for early in 0..6 {
        let world = World::new();
        let row = |d: &mut Value| {
            let items = d["rows"][0]["items"].as_array_mut().unwrap();
            items[0]["file_field"] = json!("sender");
            items[1]["role"] = json!("AXStaticText");
            items[1]["file_field"] = json!("filename");
            items.push(json!({"role":"AXButton", "title":"Save",
                "frame":{"x":5, "y":46, "w":40, "h":12}}));
        };
        let rows = [("synthetic.pdf", "11:40")];
        world.dump(1, START, &rows, |d| {
            row(d);
            let items = d["rows"][0]["items"].as_array_mut().unwrap();
            if early < 4 {
                items.remove(early);
            } else {
                items[1]["value"] = json!("synthetic.");
            }
            if early == 5 {
                items[2]["frame"] = Value::Null;
            }
        });
        let dump = |name: &str| world.fake.root.join(format!("{name}.{}", ROOMS[1].0));
        fs::rename(dump("dump"), dump("early")).unwrap();
        world.dump(1, START, &rows, row);
        let script = once(
            r#"dump=$(sed "s/70007/$window/;s/70001/$n/" "$dir/early.$room")
            result="{\"window_id\":$window,\"scan_id\":$n,\"dump\":$dump}""#,
        );
        world.script("read", 1, &script);
        assert_eq!(world.cycle().unwrap().messages, 3, "{early}");
        assert_eq!(world.opened(), ["A", "B", "B", "C"], "{early}");
        let read = &world.messages()[1];
        assert_eq!((&*read.0, &*read.1), ("beta", "synthetic.pdf"), "{early}");
    }
}

#[test]
fn live_room_with_an_item_that_never_gets_a_place_fails() {
    // The sender and the clock also have a place that tells whose a row is.
    for item in 0..3 {
        let world = World::new();
        world.dump(1, START, &[("SYNTHETIC_BODY", "11:40")], |d| {
            d["rows"][0]["items"][item]["frame"] = Value::Null;
        });
        let health = world.cycle().unwrap();
        assert_eq!((health.messages, health.failed_rooms), (2, 1), "{item}");
        assert_eq!(world.waits.get(), 1, "{item}");
        assert_eq!(world.opened(), ["A", "B", "B", "C"], "{item}");
        assert_eq!(world.rooms(), ["alpha", "gamma"], "{item}");
        assert_eq!(world.state()["failures"], json!({"beta":1}), "{item}");
    }
}

#[test]
fn live_environment_failure_publishes_what_was_read_and_stays_due() {
    let slow = tagged("[WINDOW_NOT_READY]");
    let cases = [
        ("open", slow.clone(), Error::Screen),
        ("read", slow.clone(), Error::Screen),
        ("close", slow, Error::Screen),
        ("open", tagged("[UNKNOWN]"), Error::Helper),
        // Another window answered, or it may still be open.
        (
            "read",
            "result='{\"window_id\":99,\"scan_id\":99,\"dump\":\"{}\"}'".into(),
            Error::Helper,
        ),
        ("close", tagged("[REFUSED]"), Error::Helper),
    ];
    for (action, script, reason) in cases {
        let world = World::new();
        world.daily();
        world.script(action, 1, &script);
        assert_eq!(world.cycle().err(), Some(reason), "{action}");
        assert_eq!(world.opened(), ["A", "B"], "{action}");
        assert_eq!(world.checks(), 1, "{action}");
        assert_eq!(world.rooms(), ["alpha"], "{action}");
        let state = world.state();
        assert_eq!(state["blocked"], json!(reason), "{action}");
        assert_eq!(state["pending"], Value::Null, "{action}");
        // A room that was not opened did not fail.
        assert_eq!(state["failures"], json!({"beta":1}), "{action}");
        assert_eq!(state["claims"]["daily_ms"], Value::Null, "{action}");
        assert_eq!(state["claims"]["blocks"], 1, "{action}");
        let status = world.status();
        assert_eq!(status["kakao"]["ready"], false, "{action}");
        assert_eq!(status["schedule_due"], true, "{action}");
        assert_eq!(status["last_cycle_finished"], "2026-01-10T11:45:01+09:00");

        // The run of the day waits for the backoff and is then made up for.
        world.unscript();
        world.forget_calls();
        world.now.set(START + MINUTE - 1);
        let health = world.cycle().unwrap();
        assert!(!health.ready && world.fake.calls().is_empty());
        world.now.set(START + MINUTE);
        world.dumps(START + MINUTE, &[("SYNTHETIC_BODY", "11:40")]);
        let health = world.cycle().unwrap();
        assert!(health.ready && !health.schedule_due);
        assert_eq!((health.messages, health.failed_rooms), (3, 0), "{action}");
        assert_eq!(world.state()["claims"]["daily_ms"], json!(ENTRY));
    }
}

#[test]
fn live_cycle_checks_everything_again_once_after_lost_foreground() {
    let lost = tagged("[NOT_FRONTMOST]");
    for action in ["open", "read"] {
        let world = World::new();
        world.script(action, 1, &once(&lost));
        assert_eq!(world.cycle().unwrap().messages, 3, "{action}");
        assert_eq!(world.opened(), ["A", "B", "B", "C"], "{action}");
        assert_eq!(world.checks(), 2, "{action}");
        let calls = world.fake.calls();
        assert_eq!(calls.iter().filter(|call| *call == "status").count(), 2);
        assert_eq!(world.waits.get(), 0);
    }
    // The window may still be open, so nothing is opened after it.
    let other = r#"result='{"window_id":99,"scan_id":99}'"#;
    for (read, close, reason) in [
        (":", lost.as_str(), Error::Screen),
        (&lost, &lost, Error::Screen),
        (&lost, &tagged("[UNKNOWN]"), Error::Screen),
        (&lost, other, Error::Screen),
    ] {
        let world = World::new();
        world.script("read", 1, read);
        world.script("close", 1, close);
        assert_eq!(world.cycle().err(), Some(reason), "{read} {close}");
        assert_eq!(world.opened(), ["A", "B"], "{read} {close}");
        assert_eq!(world.checks(), 1, "{read} {close}");
        assert_eq!(world.rooms(), ["alpha"], "{read} {close}");
    }
    // The order of the scans goes on, so an old answer stays refused.
    let world = World::new();
    world.script("open", 1, &once(&lost));
    world.script(
        "read",
        1,
        r#"dump=$(sed "s/70007/$window/;s/70001/1/" "$dir/dump.$room")
        result="{\"window_id\":$window,\"scan_id\":1,\"dump\":$dump}""#,
    );
    assert_eq!(world.cycle().err(), Some(Error::Helper));
    assert_eq!(world.checks(), 2);
    assert_eq!(world.rooms(), ["alpha"]);
    // Once for a cycle, not for each room.
    let world = World::new();
    world.script("read", 0, &once(&lost));
    world.script("open", 1, &lost);
    assert_eq!(world.cycle().err(), Some(Error::Screen));
    assert_eq!(world.opened(), ["A", "A", "B"]);
    assert_eq!(world.rooms(), ["alpha"]);

    // The new checks count as well.
    let world = World::new();
    let locked = r#"result='{"running":true,"locked":true,"protected_dialog":false}'"#;
    let lock = format!(
        "printf '%s' '{}' > \"$dir/status\"; {lost}",
        locked.replace('\'', r"'\''")
    );
    world.script("open", 1, &lock);
    assert_eq!(world.cycle().err(), Some(Error::Screen));
    assert_eq!(world.state()["blocked"], json!(Error::Screen));
    assert_eq!(world.opened(), ["A", "B"]);
    assert_eq!(world.rooms(), ["alpha"]);
}

#[test]
fn live_cycle_that_reads_no_room_pins_nothing() {
    // The first room fails with the environment, and all rooms on their own.
    for rooms in [1, 3] {
        let world = World::new();
        let tag = ["[UNKNOWN]", "[NOT_FOUND]"][usize::from(rooms == 3)];
        (0..rooms).for_each(|room| world.script("open", room, &tagged(tag)));
        let reason = world.cycle().unwrap_err();
        let expected = [Error::Helper, Error::Selection][usize::from(rooms == 3)];
        assert_eq!(reason, expected);
        assert_eq!(world.opened().len(), rooms);
        let state = world.state();
        assert_eq!(state["pending"], Value::Null);
        assert_eq!(state["blocked"], json!(expected));
        assert_eq!(state["failures"].as_object().unwrap().len(), rooms);
        assert_eq!(state["claims"]["interval_ms"], Value::Null);
        assert_eq!(state["claims"]["blocks"], 1);
        let status = world.status();
        assert_eq!(status["last_cycle_finished"], Value::Null);
        assert_eq!(status["heartbeat_at"], "2026-01-10T11:45:01+09:00");
        assert!(world.messages().is_empty());
    }
}

#[test]
fn live_refusal_before_the_first_room_claims_no_slot() {
    let status = |running: bool, locked: bool, dialog: bool| {
        format!(r#"result='{{"running":{running},"locked":{locked},"protected_dialog":{dialog}}}'"#)
    };
    let check = |accessibility: bool| {
        format!(
            r#"result='{{"version":"1.0.0","accessibility":{accessibility},"automation":true}}'"#
        )
    };
    let protocol = r#"line='{"protocol":"other","action":"check","result":{"version":"1.0.0","accessibility":true,"automation":true}}'"#;
    let cases = [
        // What the settings pin, and then what the helper answers.
        ("sha256", "0".repeat(64), Error::Helper),
        ("version", "1.0.1".into(), Error::Helper),
        ("requirement", "another signer".into(), Error::Helper),
        ("check", protocol.into(), Error::Helper),
        ("check", check(false), Error::Permission),
        ("status", tagged("[UNKNOWN]"), Error::Helper),
        ("status", status(false, false, false), Error::Screen),
        ("status", status(true, true, false), Error::Screen),
        ("status", status(true, false, true), Error::Protected),
    ];
    for (part, value, reason) in cases {
        let world = World::new();
        let answer = world.fake.root.join(part);
        let pin = !matches!(part, "check" | "status");
        world.daily();
        world.settings(|s| {
            s["schedule"] = json!({"mode":"daily", "at":"11:00"});
            if pin {
                s["live"]["helper"][part] = json!(value);
            }
        });
        if !pin {
            fs::write(&answer, &value).unwrap();
        }
        assert_eq!(world.cycle().err(), Some(reason), "{part} {value}");
        assert!(world.opened().is_empty() && world.messages().is_empty());
        let state = world.state();
        assert_eq!(state["blocked"], json!(reason), "{part} {value}");
        assert_eq!(state["claims"]["daily_ms"], Value::Null, "{part} {value}");
        assert_eq!(state["claims"]["blocks"], 1, "{part} {value}");
        // No room was opened, so none failed.
        assert!(state.get("failures").is_none(), "{part} {value}");
        let status = world.status();
        assert_eq!(status["kakao"]["ready"], false, "{part} {value}");
        assert_eq!(status["schedule_due"], true, "{part} {value}");

        // The run of the day waits for the backoff, and is then made up for.
        world.settings(|s| s["schedule"] = json!({"mode":"daily", "at":"11:00"}));
        let _ = fs::remove_file(&answer);
        world.forget_calls();
        world.now.set(START + MINUTE - 1);
        assert!(!world.cycle().unwrap().ready && world.fake.calls().is_empty());
        world.now.set(START + MINUTE);
        world.dumps(START + MINUTE, &[("SYNTHETIC_BODY", "11:40")]);
        assert_eq!(world.cycle().unwrap().messages, 3, "{part} {value}");
        assert_eq!(world.state()["claims"]["daily_ms"], json!(ENTRY));
    }
}

#[test]
fn live_room_is_opened_only_after_its_owner_agreed() {
    let answers: [(&str, Change); 2] = [
        ("missing", |s| {
            s["rooms"][1]
                .as_object_mut()
                .unwrap()
                .remove("read_allowed");
        }),
        ("no", |s| s["rooms"][1]["read_allowed"] = json!(false)),
    ];
    let daily = |s: &mut Value| s["schedule"] = json!({"mode":"daily", "at":"11:00"});
    for (name, change) in answers {
        let world = World::new();
        world.daily();
        world.settings(|s| {
            daily(s);
            change(s);
        });
        // Settings without a helper do not hide what else is missing.
        let bare = |s: &mut Value| {
            daily(s);
            change(s);
            s["live"] = json!({});
        };
        let pinned = |s: &mut Value| {
            daily(s);
            change(s);
        };
        for (manual, helper) in [(true, false), (false, false), (true, true), (false, true)] {
            if helper {
                world.settings(pinned);
            } else {
                world.settings(bare);
            }
            let refused = world.watched(manual, || {});
            assert_eq!(refused.err(), Some(Error::Registry), "{name}");
        }
        // Not even the state of the app is asked for.
        assert!(world.fake.calls().is_empty(), "{name}");
        assert!(world.messages().is_empty(), "{name}");
        assert_eq!(world.state()["claims"]["daily_ms"], Value::Null, "{name}");
        // Doctor checks the helper first.
        let doctor = world.command(RelayAction::Doctor);
        assert_eq!(doctor.err(), Some(Error::Registry), "{name}");
        assert!(world.checks() == 1 && world.opened().is_empty(), "{name}");
        // The answer is no part of what ties the state to its settings.
        world.settings(daily);
        assert!(world.command(RelayAction::Doctor).is_ok(), "{name}");
        // A refused run is tried again after a while, like any other.
        world.now.set(START + MINUTE);
        world.dumps(START + MINUTE, &[("SYNTHETIC_BODY", "11:40")]);
        let health = world.cycle().unwrap();
        assert_eq!((health.messages, health.schedule_due), (3, false), "{name}");
    }

    // Leave to send is no leave to read.
    let world = World::new();
    world.settings(|s| {
        s["rooms"][1]["send_allowed"] = json!(true);
        s["rooms"][1]["read_allowed"] = json!(false);
    });
    assert_eq!(world.cycle().err(), Some(Error::Registry));
    assert!(world.fake.calls().is_empty());
}

#[test]
fn live_consent_counts_for_each_room_that_is_opened() {
    let world = World::new();
    // A room that is not managed needs none.
    let two = |s: &mut Value| {
        s["rooms"][2]["managed"] = json!(false);
        s["rooms"][2]["read_allowed"] = json!(false);
    };
    world.settings(two);
    assert_eq!(world.cycle().unwrap().messages, 2);
    // An override that manages it does not agree for its owner.
    let (session, (_, mut state)) =
        Session::acquire_after(&world.root, |session| session.opened()?.load()).unwrap();
    state.overrides = [("gamma".to_owned(), "low".to_owned())].into();
    let progress = world.root.join("local/progress.json");
    fs::write(&progress, state.sealed().unwrap()).unwrap();
    drop(session);
    world.now.set(START + MINUTE);
    world.forget_calls();
    assert_eq!(world.cycle().err(), Some(Error::Registry));
    assert!(world.fake.calls().is_empty());

    // What was read before the owner withdrew is still published.
    let world = World::new();
    world.pinned();
    world.forget_calls();
    world.settings(|s| s["rooms"][0]["read_allowed"] = json!(false));
    assert_eq!(world.cycle().unwrap().messages, 3);
    world.now.set(START + MINUTE);
    assert_eq!(world.cycle().err(), Some(Error::Registry));
    assert!(world.fake.calls().is_empty());

    // Neither the bus nor the saved state shows the answer.
    let shown = |(_, bytes): (_, Vec<u8>)| String::from_utf8_lossy(&bytes).contains("read_allowed");
    assert!(!tree(&world.root.join("bus")).into_iter().any(shown));
    let state = fs::read_to_string(world.root.join("local/progress.json")).unwrap();
    assert!(!state.contains("read_allowed"));

    // Only a plain yes or no is an answer.
    for answer in [json!("yes"), json!(1), Value::Null] {
        world.settings(|s| s["rooms"][0]["read_allowed"] = answer.clone());
        assert_eq!(world.cycle().err(), Some(Error::Recording), "{answer}");
    }
}

#[test]
fn live_rows_without_the_known_ones_report_a_gap() {
    let world = World::new();
    world.cycle().unwrap();
    world.now.set(START + MINUTE);
    // One room still shows what is known, and the others do not.
    let (known, new) = (("SYNTHETIC_BODY", "11:40"), ("SYNTHETIC_NEW", "11:45"));
    world.dumps(START + MINUTE, &[("SYNTHETIC_LATER", "11:44"), new]);
    world.dump(1, START + MINUTE, &[known, new], |_| {});
    let health = world.cycle().unwrap();
    assert_eq!((health.messages, health.truncated), (8, 2));
    assert_eq!(world.status()["truncated_last_cycle"], 2);
}

#[test]
fn live_pause_keeps_the_app_closed_except_for_a_manual_cycle() {
    let world = World::new();
    {
        let (session, (config, mut state)) =
            Session::acquire_after(&world.root, |session| session.opened()?.load()).unwrap();
        state.set_pause(&config, &session, true, false).unwrap();
    }
    assert!(world.cycle().unwrap().paused);
    assert!(world.fake.calls().is_empty());
    let health = world.watched(true, || {}).unwrap();
    assert_eq!((health.messages, health.paused), (3, true));
    assert_eq!(world.state()["claims"]["interval_ms"], Value::Null);
}

#[test]
fn live_cycle_needs_its_helper_and_a_clock_that_moves_on() {
    let world = World::new();
    world.settings(|s| s["live"] = json!({}));
    let before = tree(&world.root.join("bus"));
    assert_eq!(world.cycle().err(), Some(Error::Helper));
    assert!(world.fake.calls().is_empty());
    assert!(tree(&world.root.join("bus")) == before);
    // Only the first start is known.
    let state = world.state();
    assert_eq!(state["claims"]["since_ms"], json!(START));
    assert_eq!(
        (&state["last_tick_ms"], &state["blocked"]),
        (&json!(0), &Value::Null)
    );

    // A time that the offset moves out of range is refused as well.
    let last = chrono::DateTime::<chrono::Utc>::MAX_UTC.timestamp_millis();
    assert_eq!(
        crate::cycle::time(last.try_into().unwrap()).err(),
        Some(Error::Clock)
    );

    // Neither during a cycle nor after a restart.
    let world = World::new();
    let asked = Cell::new(0);
    let back = || {
        asked.set(asked.get() + 1);
        if asked.get() == 4 {
            world.now.set(START - 1);
        }
    };
    assert_eq!(world.watched(false, back).err(), Some(Error::Clock));
    assert!(world.messages().is_empty());
    assert_eq!(world.state()["pending"], Value::Null);
    world.now.set(START);
    world.cycle().unwrap();
    world.now.set(START - 1);
    assert_eq!(world.cycle().err(), Some(Error::Clock));
}

#[test]
fn live_commands_refuse_a_recording_and_a_root_without_a_helper() {
    use RelayAction::*;
    let world = World::new();
    world.settings(|s| s["live"] = json!({}));
    for action in [Doctor, Once] {
        assert_eq!(world.command(action).err(), Some(Error::Helper));
    }
    fs::remove_file(world.root.join("local/progress.json")).unwrap();
    world.settings(|s| {
        let s = s.as_object_mut().unwrap();
        s.remove("live");
        s.insert("ticks".into(), json!([{"at_ms":START, "scans":[]}]));
    });
    let before = tree(&world.root);
    for action in [Doctor, Status, Once, Run, Pause, Resume] {
        assert_eq!(world.command(action).err(), Some(Error::Marker));
    }
    assert!(tree(&world.root) == before);
    // The marker alone says which commands a root gets.
    let marker = world.root.join(".achan-relay");
    assert!(crate::is_live(&world.root));
    fs::write(&marker, "achan-relay-fixture/v1\n").unwrap();
    assert!(!crate::is_live(&world.root));
    // Also when it changed after it was asked for.
    let before = tree(&world.root);
    for action in [Doctor, Status, Once, Run, Pause, Resume] {
        assert_eq!(world.command(action).err(), Some(Error::Marker));
    }
    assert!(tree(&world.root) == before);
    fs::remove_file(marker).unwrap();
    assert!(!crate::is_live(&world.root));
    assert!(world.fake.calls().is_empty());
}

#[test]
fn live_root_is_refused_by_the_commands_of_a_recording() {
    use RelayAction::*;
    let world = World::new();
    let before = tree(&world.root);
    for action in [Doctor, Status, Once, Run, Pause, Resume, Panel(0)] {
        let refused = crate::run(&world.root, action).err();
        assert_eq!(refused, Some(Error::LiveRoot));
    }
    assert!(tree(&world.root) == before);
}

#[test]
fn live_look_writes_nothing_and_refuses_a_root_that_is_not_its_own() {
    use RelayAction::*;
    // A new root stays unbound, with a helper and without one.
    for helper in [true, false] {
        let world = World::new();
        if !helper {
            world.settings(|s| s["live"] = json!({}));
        }
        let before = tree(&world.root);
        assert!(!world.command(Status).unwrap().ready);
        let checked = world.command(Doctor).map(|health| health.ready);
        assert_eq!(checked, if helper { Ok(true) } else { Err(Error::Helper) });
        assert!(tree(&world.root) == before);
    }
    let world = World::new();
    world.cycle().unwrap();
    world.forget_calls();
    let refused = |reason| {
        for action in [Status, Doctor] {
            assert_eq!(world.command(action).err(), Some(reason));
        }
    };
    let running = world.root.join("local/incumbent.running");
    fs::write(&running, "").unwrap();
    refused(Error::Incumbent);
    fs::remove_file(running).unwrap();
    fs::rename(world.root.join("bus"), world.root.join("old")).unwrap();
    fs::create_dir(world.root.join("bus")).unwrap();
    refused(Error::Binding);
    assert!(world.fake.calls().is_empty());
}

#[test]
fn live_commands_do_what_they_say() {
    use RelayAction::*;
    let world = World::new();
    assert_eq!(world.command(Panel(0)).err(), Some(Error::LiveRoot));
    assert!(!world.command(Status).unwrap().ready);
    assert!(world.fake.calls().is_empty());

    // The doctor asks the helper, opens no room and leaves the bus alone.
    let before = bus(&world);
    assert!(world.command(Doctor).unwrap().ready);
    assert_eq!(world.fake.calls(), ["check", "status"]);
    assert!(bus(&world) == before);
    let answer = world.fake.root.join("status");
    fs::write(&answer, tagged("[UNKNOWN]")).unwrap();
    assert_eq!(world.command(Doctor).err(), Some(Error::Helper));
    fs::remove_file(answer).unwrap();
    assert!(!world.command(Status).unwrap().ready);

    // A manual cycle ignores the pause, and the schedule after it.
    assert!(world.command(Pause).unwrap().paused);
    assert_eq!(world.status()["state"], "paused");
    for cycles in 1..3 {
        let health = world.command(Once).unwrap();
        assert_eq!((health.cycles, health.paused), (cycles, true));
    }
    assert_eq!(world.opened().len(), 6);
    let health = world.command(Resume).unwrap();
    assert_eq!((health.state.as_str(), health.paused), ("running", false));
    let health = world.command(Status).unwrap();
    assert!(health.ready && !health.paused);
    assert_eq!((health.cycles, health.messages), (2, 3));
}

#[test]
fn live_pause_says_when_it_was_saved_but_not_shown() {
    use RelayAction::*;
    assert_eq!(Error::PauseUnconfirmed.code(), "pause_unconfirmed");
    let world = World::new();
    world.cycle().unwrap();
    let paused = || world.state()["claims"]["paused"].clone();
    let status = world.root.join("bus/status/relay.json");
    for (action, value) in [(Pause, true), (Resume, false)] {
        fs::remove_file(&status).unwrap();
        symlink("other.json", &status).unwrap();
        assert_eq!(world.command(action).err(), Some(Error::PauseUnconfirmed));
        assert_eq!(paused(), value);
        assert_eq!(world.command(Status).unwrap().paused, value);
        // Nothing changes any more, so the cause is named.
        assert_eq!(world.command(action).err(), Some(Error::Isolation));
        fs::remove_file(&status).unwrap();
        assert_eq!(world.command(action).unwrap().paused, value);
    }
}

#[test]
fn live_pause_names_a_change_that_nobody_can_look_up() {
    use RelayAction::*;
    let world = World::new();
    world.cycle().unwrap();
    let advice = Error::PauseUnconfirmed.advice();
    assert!(advice.contains("`status` before a restart"), "{advice}");
    let (marker, moved) = (world.root.join(".achan-relay"), world.root.join("moved"));
    // The marker goes after each read in turn, so nothing can be read later.
    let command = |action, last: usize| {
        let (from, to, mut reads) = (marker.clone(), moved.clone(), 0);
        WATCH.set(Some(Box::new(move |_| {
            reads += 1;
            if reads == last {
                fs::rename(&from, &to).unwrap();
            }
        })));
        let result = world.command(action);
        WATCH.set(None);
        if moved.exists() {
            fs::rename(&moved, &marker).unwrap();
        }
        result.map(|health| health.paused)
    };
    let mut unconfirmed = 0;
    for last in 1.. {
        assert!(!world.command(Resume).unwrap().paused);
        let result = command(Pause, last);
        if saved(&world)["claims"]["paused"] == true {
            assert!(matches!(result, Ok(true) | Err(Error::PauseUnconfirmed)));
            unconfirmed += usize::from(result.is_err());
        }
        // Nothing changes any more, so the cause is named.
        assert!(world.command(Pause).unwrap().paused);
        let again = command(Pause, last);
        assert_ne!(again.err(), Some(Error::PauseUnconfirmed));
        if result.is_ok() && again.is_ok() {
            break;
        }
    }
    assert!(unconfirmed > 0);
}

#[test]
fn live_status_can_come_while_the_first_run_binds_the_root() {
    use RelayAction::*;
    let world = World::new();
    world.cycle().unwrap();
    let binding = world.root.join("local/binding.json");
    let moved = world.root.join("moved");
    fs::rename(&binding, &moved).unwrap();
    // Without a binding the state belongs to another place.
    assert_eq!(world.command(Status).err(), Some(Error::Binding));
    let mut looks = 0;
    WATCH.set(Some(Box::new(move |name| {
        looks += usize::from(name == ".achan-relay");
        if looks == 2 && moved.exists() {
            fs::rename(&moved, &binding).unwrap();
        }
    })));
    let health = world.command(Status);
    WATCH.set(None);
    assert_eq!(health.unwrap().cycles, 1);
}

/// What the loop shows after each turn.
fn shown(world: &World) -> (Value, Value, Value) {
    let status = world.status();
    let beat = chrono::DateTime::parse_from_rfc3339(status["heartbeat_at"].as_str().unwrap());
    let beat = u64::try_from(beat.unwrap().timestamp_millis()).unwrap();
    assert_eq!(beat, (world.now.get() - HALF) / 1000 * 1000);
    (
        status["state"].clone(),
        status["kakao"]["ready"].clone(),
        status["blocked"].clone(),
    )
}

/// The saved state while the loop holds the lock.
fn saved(world: &World) -> Value {
    let bytes = fs::read(world.root.join("local/progress.json")).unwrap();
    serde_json::from_slice::<Value>(&bytes).unwrap()[2].clone()
}

fn redraw(world: &World) {
    world.dumps(world.now.get(), &[("SYNTHETIC_BODY", "11:40")]);
}

#[test]
fn live_loop_runs_what_is_due_and_keeps_the_heartbeat() {
    use RelayAction::*;
    let world = World::new();
    let opened = Cell::new(3);
    let health = world.turns(6, |turn| {
        assert_eq!(shown(&world), (json!("running"), json!(true), Value::Null));
        // The schedule has one run for each minute.
        assert_eq!(world.opened().len(), opened.get(), "{turn}");
        opened.set(opened.get() + if turn % 2 == 1 { 3 } else { 0 });
        redraw(&world);
        // The loop owns the root for its whole life. A look is free.
        for action in [Doctor, Once, Run] {
            assert_eq!(world.command(action).err(), Some(Error::Busy));
        }
        assert!(world.command(Status).unwrap().ready);
    });
    let health = health.unwrap();
    assert_eq!((health.cycles, health.messages), (3, 3));
    // The next start goes on from there.
    assert_eq!(world.cycle().unwrap().cycles, 4);
}

#[test]
fn live_loop_keeps_the_heartbeat_of_a_pause() {
    let world = World::new();
    pause(&world, true);
    let health = world.turns(4, |_| {
        assert_eq!(shown(&world), (json!("paused"), json!(false), Value::Null));
        assert_eq!(world.status()["schedule_due"], true);
    });
    assert_eq!(health.unwrap().cycles, 0);
    assert!(world.fake.calls().is_empty());
}

#[test]
fn live_loop_waits_longer_after_each_failure_and_recovers() {
    // A helper that fails, and settings that name none.
    for pinned in [true, false] {
        let world = World::new();
        let answer = world.fake.root.join("status");
        fs::write(&answer, tagged("[UNKNOWN]")).unwrap();
        if !pinned {
            world.settings(|s| s["live"] = json!({}));
        }
        let tries = std::cell::RefCell::new(BTreeSet::new());
        let ended = world.turns(152, |turn| {
            let state = saved(&world);
            tries
                .borrow_mut()
                .insert((state["claims"]["last_ms"].as_u64().unwrap() - START) / MINUTE);
            if turn == 121 {
                fs::remove_file(&answer).unwrap();
            }
            redraw(&world);
            let expected = if pinned && turn >= 150 {
                (json!("running"), json!(true), Value::Null)
            } else {
                (json!("running"), json!(false), json!("helper"))
            };
            assert_eq!(shown(&world), expected, "{turn}");
        });
        let health = ended.unwrap();
        assert_eq!(health.cycles, u64::from(pinned));
        let tries: Vec<_> = tries.into_inner().into_iter().collect();
        assert_eq!(tries, [0, 1, 3, 7, 15, 30, 45, 60, 75], "{pinned}");
        assert_eq!(world.checks(), if pinned { 9 } else { 0 });
        // What it saved is what the next start loads.
        assert_eq!(
            world.state()["claims"]["blocks"],
            if pinned { 0 } else { 5 }
        );
    }
}

#[test]
fn live_loop_waits_for_a_consent_and_reads_it_at_its_next_start() {
    let world = World::new();
    world.daily();
    let daily = json!({"mode":"daily", "at":"11:00"});
    world.settings(|s| {
        s["schedule"] = daily.clone();
        s["rooms"][1]["read_allowed"] = json!(false);
    });
    let refused = (json!("running"), json!(false), json!("registry"));
    let tries = std::cell::RefCell::new(Vec::new());
    let ended = world.turns(20, |turn| {
        assert_eq!(shown(&world), refused, "{turn}");
        let state = saved(&world);
        assert_eq!(state["claims"]["daily_ms"], Value::Null, "{turn}");
        tries.borrow_mut().push(state["claims"]["blocks"].clone());
        if turn == 2 {
            world.settings(|s| s["schedule"] = daily.clone());
        }
    });
    assert!(ended.unwrap().schedule_due);
    // It is tried again after 1, 2 and 4 minutes, with two turns in each.
    let count = |n: u64| tries.borrow().iter().filter(|b| **b == json!(n)).count();
    assert_eq!([1, 2, 3, 4].map(count), [2, 4, 8, 6]);
    assert!(world.fake.calls().is_empty());

    // A new start reads the answer. It keeps to the delay, unlike `once`.
    let ended = world.turns(14, |turn| {
        redraw(&world);
        let running = (json!("running"), json!(true), Value::Null);
        let expected = if turn < 10 { &refused } else { &running };
        assert_eq!(shown(&world), *expected, "{turn}");
    });
    assert_eq!(ended.unwrap().messages, 3);
    assert_ne!(world.state()["claims"]["daily_ms"], Value::Null);
}

#[test]
fn live_loop_reports_a_clock_that_went_back_until_it_has_caught_up() {
    let world = World::new();
    let before = Cell::new(Value::Null);
    let running = (json!("running"), json!(true), Value::Null);
    let ended = world.turns(6, |turn| match turn {
        0 => {
            assert_eq!(shown(&world), running);
            before.set(saved(&world));
            world.now.set(START - MINUTE);
        }
        1 | 2 => {
            let clock = (json!("running"), json!(false), json!("clock"));
            assert_eq!(shown(&world), clock);
            let state = before.take();
            assert_eq!(saved(&world), state);
            before.set(state);
        }
        _ => {
            assert_eq!(shown(&world), running, "{turn}");
            redraw(&world);
        }
    });
    assert_eq!(ended.unwrap().cycles, 2);
    assert_eq!(world.opened().len(), 6);
}

#[test]
fn live_loop_goes_on_after_a_clock_that_tells_no_time() {
    let world = World::new();
    let asked = Cell::new(0);
    let fake = |pin: &Pin, ended: Stop| Fake::begin(pin, ended);
    let clock = || {
        asked.set(asked.get() + 1);
        // A turn asks twice, once more for the heartbeat. The later times have
        // no date.
        match asked.get() {
            1..=3 => Err(Error::Clock),
            4..=6 => Ok(u64::MAX),
            _ => Ok(START),
        }
    };
    let turns = Cell::new(0);
    let wait = |_| {
        turns.set(turns.get() + 1);
        assert!(turns.get() == 4 || bus(&world).is_empty());
    };
    let ended =
        Collector::new(clock, fake, wait)
            .command(&world.root, RelayAction::Run, &mut || turns.get() == 4);
    assert_eq!(ended.unwrap().unwrap().cycles, 1);
}

#[test]
fn live_first_heartbeat_without_a_cycle_leaves_a_root_that_starts() {
    // Only the second question of the first turn has an answer, ten seconds
    // before the daily run.
    let world = World::new();
    world.settings(|s| s["schedule"] = json!({"mode":"daily", "at":"11:45"}));
    let asked = Cell::new(0);
    let clock = || {
        asked.set(asked.get() + 1);
        if asked.get() == 1 {
            Err(Error::Clock)
        } else {
            Ok(START - 11_000)
        }
    };
    let turns = Cell::new(0);
    let start = |_: &Pin, _: Stop| panic!("no cycle is due");
    Collector::new(clock, start, |_| turns.set(turns.get() + 1))
        .command(&world.root, RelayAction::Run, &mut || turns.get() == 1)
        .unwrap();
    assert_eq!(world.status()["blocked"], "clock");
    // The run came due before the next usable time.
    assert_eq!(world.cycle().unwrap().messages, 3);
}

#[test]
fn live_first_start_is_not_before_what_the_state_knows() {
    // A state that was taken over has cycles, but no first start.
    let world = World::new();
    world.cycle().unwrap();
    let (session, (_, mut state)) =
        Session::acquire_after(&world.root, |session| session.opened()?.load()).unwrap();
    state.claims = state.claims.legacy(false);
    state.save(&session, &mut || Ok(())).unwrap();
    drop(session);
    let before = world.state();
    world.now.set(START - 1);
    world.turns(1, |_| {}).unwrap();
    assert_eq!(world.state(), before);
    assert_eq!(world.status()["blocked"], "clock");
    world.now.set(START + 1);
    world.turns(1, |_| {}).unwrap();
    assert_eq!(world.state()["claims"]["since_ms"], json!(START + 1));
}

#[test]
fn live_loop_makes_up_once_for_what_it_slept_through() {
    let world = World::new();
    world.daily();
    let ended = world.turns(6, |turn| {
        if turn == 1 {
            world.now.set(ENTRY + 5 * DAY + MINUTE);
        }
        redraw(&world);
    });
    assert_eq!(ended.unwrap().cycles, 2);
    assert_eq!(world.opened().len(), 6);
    assert_eq!(world.state()["claims"]["daily_ms"], json!(ENTRY + 5 * DAY));
}

#[test]
fn live_loop_ends_when_the_root_is_no_longer_its_own() {
    type Case = (Error, fn(&World));
    let progress = |world: &World| world.root.join("local/progress.json");
    let cases: [Case; 8] = [
        (Error::Checkpoint, |world| {
            let size = usize::try_from(storage::LIMIT).unwrap() + 1;
            fs::write(world.root.join("local/progress.json"), vec![b' '; size]).unwrap();
        }),
        (Error::Checkpoint, |world| {
            fs::write(world.root.join("local/progress.json"), "{}").unwrap();
        }),
        (Error::Checkpoint, |world| {
            fs::remove_file(world.root.join("local/progress.json")).unwrap();
        }),
        // Here the status and the state could still be written.
        (Error::Isolation, |world| {
            let room = world.root.join("bus/messages/alpha");
            fs::remove_dir_all(&room).unwrap();
            fs::write(room, "").unwrap();
            world.dumps(world.now.get(), &[("SYNTHETIC_NEXT", "11:41")]);
        }),
        (Error::Marker, |world| {
            fs::write(world.root.join(".achan-relay"), "achan-relay-fixture/v1\n").unwrap();
        }),
        (Error::Incumbent, |world| {
            fs::write(world.root.join("local/incumbent.running"), "").unwrap();
        }),
        (Error::Binding, |world| {
            fs::rename(world.root.join("bus"), world.root.join("old")).unwrap();
            fs::create_dir(world.root.join("bus")).unwrap();
        }),
        (Error::Isolation, |world| {
            let path = world.root.join("bus/status/relay.json");
            fs::remove_file(&path).unwrap();
            fs::create_dir(path).unwrap();
        }),
    ];
    for (reason, change) in cases {
        let world = World::new();
        let turns = Cell::new(0);
        let changed = Cell::new(None);
        let ended = world.turns(9, |turn| {
            turns.set(turn + 1);
            if turn == 1 {
                change(&world);
                changed.set(Some((fs::read(progress(&world)).ok(), bus(&world))));
            }
        });
        assert_eq!((ended.err(), turns.get()), (Some(reason), 2));
        // The next start finds the damage as it was, and no newer status.
        if reason == Error::Checkpoint {
            let left = (fs::read(progress(&world)).ok(), bus(&world));
            assert_eq!(Some(left), changed.take());
        }
    }
}

#[test]
fn live_state_that_changed_during_a_cycle_is_not_replaced() {
    // Once before the rooms are pinned, once before a failure is saved.
    for answer in [":", &tagged("[UNKNOWN]")] {
        for change in ["printf '{}' >", "rm"] {
            for action in [RelayAction::Once, RelayAction::Run] {
                let world = World::new();
                let progress = world.root.join("local/progress.json");
                let script = format!("{change} '{}'\n{answer}", progress.display());
                world.script("open", 0, &script);
                let ended = if action == RelayAction::Run {
                    world.turns(9, |turn| panic!("{turn}"))
                } else {
                    world.command(action)
                };
                assert_eq!(ended.err(), Some(Error::Checkpoint), "{script}");
                let left = fs::read(&progress).ok();
                assert_eq!(left, (change != "rm").then(|| b"{}".to_vec()));
                assert!(world.messages().is_empty());
            }
        }
    }
}

/// A file that is longer when it is read than when it was looked at.
fn growing(file: &Path) {
    fs::write(file, "{}").unwrap();
    let file = file.to_owned();
    storage::SIZED.set(Some(Box::new(move |name| {
        if Some(name) == file.file_name() {
            let bytes = fs::read(&file).unwrap();
            fs::write(&file, [bytes, b" ".to_vec()].concat()).unwrap();
        }
    })));
}

#[test]
fn live_lookup_of_older_messages_ends_on_a_damaged_bus() {
    // An ID that the old relay gave to a text with a pipe is looked up in the
    // files of the room.
    let text = "SYNTHETIC|PIPE";
    let old = format!("Fixture A|11:40|fixture-source|{text}");
    let old = format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(old));
    let name = format!("x-{}.json", &old[..8]);
    type Damage<'a> = &'a dyn Fn(&Path);
    let damages: &[(Error, Damage)] = &[
        (Error::Isolation, &|room| {
            fs::remove_dir_all(room).unwrap();
            fs::write(room, "").unwrap();
        }),
        (Error::Isolation, &|room| {
            let (day, moved) = (room.join("2026-01-10"), room.join("../moved"));
            fs::rename(&day, &moved).unwrap();
            symlink(moved, day).unwrap();
        }),
        (Error::Isolation, &|room| {
            symlink("other.json", room.join("2026-01-10").join(&name)).unwrap()
        }),
        // Only a folder with a date as its name is one for a day.
        (Error::Isolation, &|room| {
            fs::create_dir(room.join("notes")).unwrap()
        }),
        (Error::Isolation, &|room| {
            fs::create_dir(room.join("2026-1-09")).unwrap()
        }),
        (Error::Isolation, &|room| {
            fs::create_dir(room.join("+10000-01-01")).unwrap()
        }),
        (Error::Isolation, &|room| {
            fs::create_dir(room.join("2026- 1-09")).unwrap()
        }),
        (Error::Isolation, &|room| {
            fs::create_dir(room.join("-0001-01-01")).unwrap()
        }),
        (Error::Isolation, &|room| {
            fs::write(room.join("2026-01-09"), "").unwrap()
        }),
        (Error::Conflict, &|room| {
            growing(&room.join("2026-01-10").join(&name))
        }),
        // Other systems refuse such a name.
        #[cfg(target_os = "linux")]
        (Error::Isolation, &|room| {
            let name = <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(b"\xff");
            fs::create_dir(room.join(name)).unwrap();
        }),
    ];
    // Whether the window closes says nothing about the bus.
    let unknown = tagged("[UNKNOWN]");
    let cases = damages.iter().flat_map(|d| [(d, ":"), (d, &*unknown)]);
    for ((reason, damage), close) in cases {
        let world = World::new();
        world.cycle().unwrap();
        let (session, (_, mut state)) =
            Session::acquire_after(&world.root, |session| session.opened()?.load()).unwrap();
        let ring = state.dedupe.rings.get_mut("Fixture A").unwrap();
        ring.insert(0, old.clone());
        state.save(&session, &mut || Ok(())).unwrap();
        drop(session);
        damage(&world.root.join("bus/messages/alpha"));
        world.now.set(START + 2 * MINUTE);
        world.dumps(world.now.get(), &[(text, "11:40")]);
        world.script("close", 0, close);
        let ended = world.turns(9, |turn| panic!("{turn}"));
        storage::SIZED.set(None);
        assert_eq!(ended.err(), Some(*reason), "{close}");
        assert_eq!(world.opened().len(), 4);
    }
}

#[test]
fn live_loop_ends_when_it_cannot_look_at_the_place_of_a_message() {
    type Damage = fn(&World, &Path);
    let damages: [(Error, Damage); 4] = [
        (Error::Conflict, |_, place| growing(place)),
        (Error::Storage, |_, place| {
            let closed = fs::Permissions::from_mode(0o000);
            fs::set_permissions(place.parent().unwrap(), closed).unwrap();
        }),
        (Error::Isolation, |_, place| {
            symlink("other.json", place).unwrap();
        }),
        (Error::Isolation, |world, place| {
            let (day, moved) = (place.parent().unwrap(), world.root.join("moved"));
            fs::rename(day, &moved).unwrap();
            symlink(moved, day).unwrap();
        }),
    ];
    // One row is new. The other is older than the last one that is known, so
    // it is only compared.
    for row in [("SYNTHETIC_NEXT", "11:41"), ("SYNTHETIC_OLD", "11:39")] {
        let twin = World::new();
        twin.dumps(START, &[row]);
        twin.cycle().unwrap();
        let (place, _) = tree(&twin.root.join("bus/messages/alpha")).remove(0);
        let place = place.strip_prefix(&twin.root).unwrap();
        for (case, (reason, damage)) in damages.into_iter().enumerate() {
            let world = World::new();
            world.cycle().unwrap();
            let place = world.root.join(place);
            damage(&world, &place);
            // Root ignores the mode.
            if reason == Error::Storage && fs::read_dir(place.parent().unwrap()).is_ok() {
                continue;
            }
            world.now.set(START + 2 * MINUTE);
            let mut rows = [("SYNTHETIC_BODY", "11:40"), row];
            rows.sort_by_key(|(_, clock)| *clock);
            world.dumps(world.now.get(), &rows);
            let ended = world.turns(9, |turn| panic!("{turn}"));
            storage::SIZED.set(None);
            assert_eq!(ended.err(), Some(reason), "{row:?} {case}");
            assert_eq!(world.status()["blocked"], Value::Null);
            if reason == Error::Storage {
                let open = fs::Permissions::from_mode(0o700);
                fs::set_permissions(place.parent().unwrap(), open).unwrap();
            }
        }
    }
}

#[test]
fn live_row_that_is_only_compared_needs_no_readable_message() {
    // The stored message can be damaged or too large to be read. It is never
    // written. Only a row to publish waits until its place is free.
    let large = vec![b' '; usize::try_from(storage::LIMIT).unwrap() + 1];
    let (old, next) = (("SYNTHETIC_OLD", "11:39"), ("SYNTHETIC_NEXT", "11:41"));
    for (row, foreign) in [old, next]
        .into_iter()
        .flat_map(|row| [b"{".to_vec(), b"{}".to_vec(), large.clone()].map(|bytes| (row, bytes)))
    {
        let twin = World::new();
        twin.dumps(START, &[row]);
        twin.cycle().unwrap();
        let (place, _) = tree(&twin.root.join("bus/messages/alpha")).remove(0);
        let world = World::new();
        world.cycle().unwrap();
        let place = world.root.join(place.strip_prefix(&twin.root).unwrap());
        fs::write(&place, &foreign).unwrap();

        world.now.set(START + 2 * MINUTE);
        let rows = [old, ("SYNTHETIC_BODY", "11:40"), next];
        world.dumps(world.now.get(), &rows);
        world.turns(1, |_| {}).unwrap();
        assert_eq!(fs::read(&place).unwrap(), foreign);
        if row == next {
            assert_eq!(world.status()["blocked"], "unreadable_message");
            fs::remove_file(&place).unwrap();
            world.now.set(START + 4 * MINUTE);
            world.dumps(world.now.get(), &rows);
            world.turns(1, |_| {}).unwrap();
        } else {
            // It must not pass for a filed message either.
            let name = place.file_stem().unwrap().to_str().unwrap();
            let known = |world: &World| {
                let dates = world.state()["dates"].clone();
                let rooms = dates.as_object().unwrap().values();
                let mut ids = rooms.flat_map(|room| room.as_object().unwrap().keys());
                ids.any(|id| name.ends_with(&id[..8]))
            };
            assert!(known(&twin) && !known(&world));
            fs::remove_file(&place).unwrap();
        }
        assert_eq!(world.status()["blocked"], Value::Null);
        let published = world.messages();
        let texts = published.iter().map(|(_, text, _)| text.as_str());
        let expected = ["SYNTHETIC_BODY", "SYNTHETIC_NEXT"].repeat(3);
        assert_eq!(texts.collect::<Vec<_>>(), expected);
    }
}

#[test]
fn live_error_between_two_runs_leaves_the_next_one_on_time() {
    let world = World::new();
    world.cycle().unwrap();
    let before = world.state()["claims"].clone();
    let opened = Session::acquire_after(&world.root, |session| session.opened()?.load()).unwrap();
    let (session, (config, mut state)) = opened;
    let mut reader = world.reader(&|| {});
    for _ in 0..2 {
        reader
            .refuse(&config, &session, &mut state, Error::Busy)
            .unwrap();
        assert_eq!(world.status()["blocked"], "busy");
    }
    drop(session);
    assert_eq!(world.state()["claims"], before);
    // The reason stays until the next cycle, which comes on time.
    let blocked = [json!("busy"), Value::Null];
    let opened = world.opened().len();
    let turns = |turn: usize| {
        assert_eq!(world.status()["blocked"], blocked[usize::from(turn == 2)]);
        assert_eq!(world.status()["kakao"]["ready"], json!(turn == 2));
        redraw(&world);
    };
    world.turns(3, turns).unwrap();
    assert_eq!(world.opened().len(), opened + 3);
}

#[test]
fn live_loop_ends_on_the_errors_of_its_root() {
    use Error::*;
    // The guide for operators has the same list. Marker stands for LiveRoot.
    for error in [
        Storage,
        Conflict,
        Checkpoint,
        Marker,
        LiveRoot,
        Binding,
        BindingCorrupt,
        IdentityUnavailable,
        Isolation,
        NonCanonical,
        MissingDirectory,
        Incumbent,
        Request,
    ] {
        assert!(ends(error), "{error:?}");
    }
    for error in [
        Busy,
        Clock,
        Helper,
        Screen,
        UnreadableMessage,
        BatchFull,
        PauseUnconfirmed,
    ] {
        assert!(!ends(error), "{error:?}");
    }
}

#[test]
fn live_loop_waits_for_the_place_of_a_pinned_message() {
    // Another file took it after the batch was pinned. One is no message, and
    // one is too large to be read.
    let large = vec![b' '; usize::try_from(storage::LIMIT).unwrap() + 1];
    for foreign in [b"{}".to_vec(), large] {
        let (world, twin) = (World::new(), World::new());
        world.pinned();
        twin.cycle().unwrap();
        let taken = world.root.join("bus/messages");
        let expected = tree(&twin.root.join("bus/messages"));
        for (path, _) in &expected {
            let path = taken.join(path.strip_prefix(twin.root.join("bus/messages")).unwrap());
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, &foreign).unwrap();
        }
        let opened = world.opened().len();
        let ended = world.turns(3, |turn| {
            let status = world.status();
            if turn < 2 {
                assert_eq!(status["blocked"], "unreadable_message", "{turn}");
                assert_eq!(status["kakao"]["ready"], false);
            } else {
                assert!(status["blocked"].is_null(), "{turn}");
            }
            if turn == 1 {
                fs::remove_dir_all(&taken).unwrap();
            }
        });
        assert_eq!(ended.unwrap().cycles, 1);
        assert_eq!(world.opened().len(), opened);
        assert_eq!(world.messages(), twin.messages());
    }
}

#[test]
fn live_pinned_batch_waits_longer_after_each_failed_publication() {
    let (world, twin) = (World::new(), World::new());
    world.pinned();
    twin.cycle().unwrap();
    let bus = twin.root.join("bus/messages");
    let (path, _) = tree(&bus).remove(0);
    let taken = world.root.join("bus/messages");
    let path = taken.join(path.strip_prefix(&bus).unwrap());
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "{}").unwrap();

    let tries = Rc::new(std::cell::RefCell::new(BTreeSet::new()));
    let (name, noted) = (path.file_name().unwrap().to_owned(), tries.clone());
    let clock = world.now.clone();
    let minute = |now: u64| (now - START) as f64 / MINUTE as f64;
    WATCH.set(Some(Box::new(move |read| {
        if read == name {
            noted.borrow_mut().insert(clock.get());
        }
    })));
    let opened = Session::acquire_after(&world.root, |session| session.opened()?.load()).unwrap();
    let (session, (config, mut state)) = opened;
    let claims = state.claims.clone();
    let mut reader = world.reader(&|| {});
    let turn = |reader: &mut Reader, state: &mut Progress| {
        reader
            .turn(&config, &session, state, &mut || false)
            .unwrap();
        world.now.set(world.now.get() + HALF);
        shown(&world)
    };
    let waiting = (json!("running"), json!(false), json!("unreadable_message"));
    for _ in 0..2 * 46 {
        assert_eq!(turn(&mut reader, &mut state), waiting);
    }
    // A new start tries at once.
    let mut reader = world.reader(&|| {});
    assert_eq!(turn(&mut reader, &mut state), waiting);
    fs::remove_file(&path).unwrap();
    assert_eq!(turn(&mut reader, &mut state), waiting);
    assert!(state.pending.is_some() && state.claims == claims);
    let done = (json!("running"), json!(true), Value::Null);
    assert_eq!(turn(&mut reader, &mut state), done);
    WATCH.set(None);
    let tries: Vec<_> = tries.borrow().iter().copied().map(minute).collect();
    assert_eq!(tries[..8], [0.0, 1.0, 3.0, 7.0, 15.0, 30.0, 45.0, 46.0]);
    assert_eq!(world.messages(), twin.messages());
    // The next batch starts with the shortest delay.
    assert_eq!(reader.retry, Claims::default());
}

#[test]
fn live_heartbeat_moves_on_within_a_cycle() {
    // Each call to the helper can take longer than a minute.
    let mut world = World::new();
    world.step = MINUTE;
    let status = world.root.join("bus/status/relay.json");
    for action in ["open", "read"] {
        let copy = format!("cp '{}' \"$dir/{action}ed.$room\"", status.display());
        (0..3).for_each(|room| world.script(action, room, &copy));
    }
    for room in 0..3 {
        let at = START + MINUTE * (3 * room as u64 + 3);
        world.dump(room, at, &[("SYNTHETIC_BODY", "11:40")], |_| {});
    }
    world.cycle().unwrap();
    for (room, (name, _)) in ROOMS.iter().enumerate() {
        for (n, action) in ["open", "read"].iter().enumerate() {
            let bytes = fs::read(world.fake.root.join(format!("{action}ed.{name}"))).unwrap();
            let seen: Value = serde_json::from_slice(&bytes).unwrap();
            let time = format!("2026-01-10T11:{}:01+09:00", 46 + 3 * room + n);
            assert_eq!(seen["heartbeat_at"], time, "{name} {action}");
            assert_eq!(seen["state"], "running");
            assert_eq!(seen["last_cycle_finished"], Value::Null);
            // The status that the cycle began with knew of no run.
            assert_eq!(seen["schedule_due"], true);
        }
    }
}

#[test]
fn live_heartbeat_within_a_cycle_keeps_the_reason_of_the_last_one() {
    let world = World::new();
    let answer = world.fake.root.join("status");
    fs::write(&answer, tagged("[UNKNOWN]")).unwrap();
    assert_eq!(world.cycle().err(), Some(Error::Helper));
    fs::remove_file(answer).unwrap();
    let status = world.root.join("bus/status/relay.json");
    let copy = format!("cp '{}' \"$dir/seen\"", status.display());
    world.script("read", 2, &copy);
    world.command(RelayAction::Once).unwrap();
    let seen = fs::read(world.fake.root.join("seen")).unwrap();
    let seen: Value = serde_json::from_slice(&seen).unwrap();
    assert_eq!(
        (&seen["blocked"], &seen["kakao"]["ready"]),
        (&json!("helper"), &json!(false))
    );
    assert_eq!(world.status()["blocked"], Value::Null);
}

#[test]
fn live_cycle_over_midnight_counts_for_the_day_it_began() {
    // 2026-01-10T23:59:58+09:00. Each question moves the clock by 1 s.
    let start = 1_768_057_198_000;
    let mut world = World::new();
    world.step = 0;
    world.daily();
    world.step = 1000;
    world.now.set(start);
    world.dump(0, start + 3000, &[("SYNTHETIC_BODY", "11:40")], |_| {});
    world.script("open", 1, &tagged("[NOT_FOUND]"));
    world.dump(2, start + 7000, &[("SYNTHETIC_BODY", "11:40")], |_| {});
    let health = world.cycle().unwrap();
    assert_eq!((health.messages, health.failed_rooms), (2, 1));
    let state = world.state();
    assert_eq!(state["claims"]["daily_ms"], json!(ENTRY));
    assert_eq!(state["last_tick_ms"], json!(start + 8000));
    assert!(
        state["failure_cycles"]["beta"]
            .to_string()
            .contains("2026-01-10")
    );
}

/// A cycle that ends without an answer as soon as it starts its helper.
fn cut_off(world: &World) {
    let calls = Cell::new(0);
    let each = || {
        calls.set(calls.get() + 1);
        // The clock comes first.
        if calls.get() == 2 {
            resume_unwind(Box::new(()));
        }
    };
    let ended = catch_unwind(AssertUnwindSafe(|| world.watched(false, each)));
    assert!(ended.is_err());
}

fn pause(world: &World, paused: bool) {
    let (session, (config, mut state)) =
        Session::acquire_after(&world.root, |session| session.opened()?.load()).unwrap();
    state.set_pause(&config, &session, paused, false).unwrap();
}

#[test]
fn live_daily_run_that_midnight_overtook_is_made_up_for_once() {
    // 23:59 KST, and ten minutes past midnight.
    let (before, after) = (ENTRY + 779 * MINUTE, ENTRY + 790 * MINUTE);
    type Ending = fn(&World);
    let endings: [(&str, Ending); 4] = [
        ("blocked", |world| {
            world.script("open", 0, &tagged("[UNKNOWN]"));
            assert_eq!(world.cycle().err(), Some(Error::Helper));
            assert_eq!(world.state()["claims"]["blocks"], 1);
            world.unscript();
        }),
        ("cut off", |world| {
            let saved = world.state();
            cut_off(world);
            // Nothing says that a run began.
            assert_eq!(world.state(), saved);
        }),
        ("missed", |_| {}),
        ("paused", |world| {
            pause(world, true);
            assert!(world.cycle().unwrap().paused);
            pause(world, false);
        }),
    ];
    for (name, ending) in endings {
        // The next start comes in the night, after days, or when the run of
        // that day is due as well.
        for (next, entry) in [
            (after, ENTRY),
            (after + 4 * DAY, ENTRY + 4 * DAY),
            (ENTRY + DAY, ENTRY + DAY),
        ] {
            let name = format!("{name} {}", next - ENTRY);
            let world = World::new();
            world.daily();
            world.now.set(before);
            ending(&world);
            assert!(world.messages().is_empty(), "{name}");

            let run = |at, cycles, due| {
                world.now.set(at);
                world.dumps(at, &[("SYNTHETIC_BODY", "11:40")]);
                world.forget_calls();
                let health = world.cycle().unwrap();
                assert_eq!((health.cycles, health.messages), (cycles, 3), "{name}");
                assert!(!health.schedule_due, "{name}");
                assert_eq!(world.opened().len(), if due { 3 } else { 0 }, "{name}");
            };
            run(next, 1, true);
            assert_eq!(world.state()["claims"]["daily_ms"], json!(entry), "{name}");
            // The run of the new day still takes place, at its own time.
            run(entry + DAY - 1, 1, false);
            run(entry + DAY, 2, true);
            assert_eq!(world.state()["claims"]["daily_ms"], json!(entry + DAY));
            run(entry + DAY + MINUTE, 2, false);
        }
    }
}

#[test]
fn live_daily_run_from_before_the_first_start_is_not_owed() {
    let world = World::new();
    world.settings(|s| s["schedule"] = json!({"mode":"daily", "at":"11:00"}));
    for at in [START, ENTRY + DAY - 1] {
        world.now.set(at);
        let health = world.cycle().unwrap();
        assert_eq!((health.cycles, health.schedule_due), (0, false));
    }
    assert_eq!(world.state()["claims"]["since_ms"], json!(START));
    assert!(world.fake.calls().is_empty());
    world.now.set(ENTRY + DAY);
    world.dumps(ENTRY + DAY, &[("SYNTHETIC_BODY", "11:40")]);
    assert_eq!(world.cycle().unwrap().messages, 3);
    assert_eq!(world.state()["claims"]["since_ms"], json!(START));
}

#[test]
fn live_first_start_cut_off_at_any_file_step_owes_what_it_noted() {
    let mut seen = BTreeSet::new();
    for last in 1.. {
        let world = World::new();
        world.settings(|s| s["schedule"] = json!({"mode":"daily", "at":"11:00"}));
        world.now.set(ENTRY);
        world.dumps(ENTRY, &[("SYNTHETIC_BODY", "10:40")]);
        let left = Cell::new(last);
        WATCH.set(Some(Box::new(move |_| {
            left.set(left.get() - 1);
            if left.get() == 0 {
                resume_unwind(Box::new(()));
            }
        })));
        let ended = catch_unwind(AssertUnwindSafe(|| world.cycle()));
        WATCH.set(None);
        if let Ok(result) = ended {
            assert_eq!(result.unwrap().messages, 3);
            break;
        }
        let state = world.state();
        let noted = state["claims"].get("since_ms").is_some();
        let done = state["health"]["cycles"] == 1 || state["pending"] != Value::Null;
        seen.insert((noted, done));
        // The bus says nothing before the start was noted.
        assert!(noted || bus(&world).is_empty(), "step {last}");
        world.now.set(ENTRY + 790 * MINUTE);
        world.dumps(ENTRY + 790 * MINUTE, &[("SYNTHETIC_BODY", "10:40")]);
        let health = world.cycle().unwrap();
        let expected = if noted { (1, 3) } else { (0, 0) };
        assert_eq!((health.cycles, health.messages), expected, "step {last}");
    }
    assert_eq!(
        seen.into_iter().collect::<Vec<_>>(),
        [(false, false), (true, false), (true, true)]
    );
}

#[test]
fn live_room_failure_counts_once_for_each_daily_entry() {
    let world = World::new();
    world.daily();
    // One room fails for itself, and the next one ends the run.
    world.script("open", 1, &tagged("[NOT_FOUND]"));
    world.script("open", 2, &tagged("[UNKNOWN]"));
    let counts = |at, manual, expected: Value| {
        world.now.set(at);
        world.dumps(at, &[("SYNTHETIC_BODY", "11:40")]);
        let ended = world.watched(manual, || {});
        assert_eq!(world.state()["failures"], expected, "{at}");
        ended
    };
    let ended = counts(ENTRY + 779 * MINUTE, false, json!({"beta":1, "gamma":1}));
    assert_eq!(ended.err(), Some(Error::Helper));
    world.script("open", 2, ":");
    // Midnight passed, but the same run is still owed.
    let manual = counts(ENTRY + 785 * MINUTE, true, json!({"beta":1})).unwrap();
    assert!(manual.schedule_due);
    let caught = counts(ENTRY + 790 * MINUTE, false, json!({"beta":1})).unwrap();
    assert!(!caught.schedule_due);
    counts(ENTRY + DAY, false, json!({"beta":2})).unwrap();
}

#[test]
fn live_pin_without_a_first_start_is_refused() {
    for (outer, next) in [(true, true), (true, false), (false, true)] {
        let world = World::new();
        world.pinned();
        let (session, (_, mut state)) =
            Session::acquire_after(&world.root, |session| session.opened()?.load()).unwrap();
        if outer {
            state.claims = state.claims.legacy(false);
        }
        if next {
            let next = &mut state.pending.as_mut().unwrap().next;
            next.claims = next.claims.legacy(false);
        }
        state.save(&session, &mut || Ok(())).unwrap();
        drop(session);
        let result = world.cycle();
        assert_eq!(result.err(), Some(Error::Checkpoint), "{outer} {next}");
    }
}

/// The files of the bus.
fn bus(world: &World) -> Vec<(PathBuf, Vec<u8>)> {
    // A write that was cut off leaves its staging file, which no reader opens.
    let staged = |path: &PathBuf| {
        let name = path.file_name().unwrap().to_str().unwrap();
        name.starts_with(".relay-") && name.ends_with(".tmp")
    };
    let files = tree(&world.root.join("bus")).into_iter();
    let files = files.filter(|(path, _)| !staged(path));
    let name =
        |(path, bytes): (PathBuf, _)| (path.strip_prefix(&world.root).unwrap().to_owned(), bytes);
    files.map(name).collect()
}

const CHILD: [&str; 2] = ["ACHAN_TEST_LIVE_ROOT", "ACHAN_TEST_LIVE_HELPER"];

#[test]
#[ignore = "the process that the next test kills"]
fn live_cycle_to_kill() {
    let [Some(root), Some(helper)] = CHILD.map(env::var_os) else {
        return;
    };
    let world = World {
        _dir: None,
        root: root.into(),
        fake: Fake::at(helper.into()),
        now: Rc::new(Cell::new(START)),
        step: 0,
        waits: Cell::new(0),
        turned: Cell::new(0),
        limit: storage::LIMIT as usize,
        stop: usize::MAX,
    };
    world.cycle().unwrap();
}

#[test]
fn live_process_killed_at_any_helper_call_is_made_up_for() {
    let whole = World::new();
    whole.cycle().unwrap();
    let calls = whole.fake.calls();
    assert_eq!(calls.len(), 2 + 3 * 3);
    for last in 1..=calls.len() {
        let world = World::new();
        // The helper kills the relay that waits for its answer.
        for action in ["check", "status", "open", "read", "close"] {
            let path = world.fake.root.join(action);
            let script = fs::read_to_string(&path).unwrap_or_default();
            let kill = r#"[ ! -f "$dir/last" ] || [ "$n" != "$(cat "$dir/last")" ] ||
                kill -KILL "$PPID""#;
            fs::write(path, format!("{kill}\n{script}\n")).unwrap();
        }
        fs::write(world.fake.root.join("last"), last.to_string()).unwrap();
        let ended = Command::new(env::current_exe().unwrap())
            .args(["--ignored", "live_cycle_to_kill"])
            .envs(CHILD.into_iter().zip([&world.root, &world.fake.root]))
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(ended.signal(), Some(9), "call {last}");
        assert_eq!(world.fake.calls(), calls[..last]);
        // Nothing was pinned, so each room is read again.
        assert_eq!(world.state()["pending"], Value::Null, "call {last}");
        assert!(world.messages().is_empty(), "call {last}");
        fs::remove_file(world.fake.root.join("last")).unwrap();
        world.forget_calls();
        let health = world.cycle().unwrap();
        assert_eq!((health.cycles, health.messages), (1, 3), "call {last}");
        assert_eq!(world.fake.calls(), calls);
        assert!(bus(&world) == bus(&whole), "call {last}");
    }
}

#[test]
fn live_cycle_cut_off_at_any_file_step_is_published_once() {
    let later = START + MINUTE / 2;
    let [whole, late] = [START, later].map(|at| {
        let world = World::new();
        world.now.set(at);
        world.dumps(at, &[("SYNTHETIC_BODY", "11:40")]);
        world.cycle().unwrap();
        world
    });
    let mut seen = BTreeSet::new();
    for last in 1.. {
        let world = World::new();
        let left = Rc::new(Cell::new(last));
        let kill = {
            let left = left.clone();
            move || {
                left.set(left.get() - 1);
                if left.get() == 0 {
                    resume_unwind(Box::new(()));
                }
            }
        };
        let read = kill.clone();
        WATCH.set(Some(Box::new(move |_| read())));
        let ended = catch_unwind(AssertUnwindSafe(|| world.watched(false, kill)));
        WATCH.set(None);
        if let Ok(result) = ended {
            assert_eq!(result.unwrap().messages, 3);
            break;
        }
        let pinned = world.state()["pending"] != Value::Null;
        let sent = world.messages().len();
        seen.insert((pinned, sent));
        world.forget_calls();
        // It is later now, unless only the end was cut off. A cycle without a
        // pin reads the rooms again. A pinned one does not see that they say
        // something else.
        let again = !pinned && sent == 0;
        if pinned || again {
            world.now.set(later);
            let rows = [("SYNTHETIC_BODY", "11:40")];
            world.dumps(later, if again { &rows } else { &[] });
        }
        let health = world.cycle().unwrap();
        assert_eq!((health.cycles, health.messages), (1, 3), "read {last}");
        assert!(!pinned || world.fake.calls().is_empty(), "read {last}");
        let expected = if again { &late } else { &whole };
        // A recovered batch differs in nothing but its heartbeat.
        let mut status = expected.status();
        if pinned {
            status["heartbeat_at"] = late.status()["heartbeat_at"].clone();
        }
        assert_eq!(world.status(), status, "read {last}");
        let rest = |world| {
            let files = bus(world).into_iter();
            let files = files.filter(|(path, _)| !path.ends_with("status/relay.json"));
            files.collect::<Vec<_>>()
        };
        assert!(rest(&world) == rest(expected), "read {last}");
    }
    let expected = [(false, 0), (true, 0), (true, 1), (true, 2), (true, 3)];
    assert!(expected.iter().all(|step| seen.contains(step)), "{seen:?}");
    assert!(
        !seen
            .iter()
            .any(|(pinned, messages)| !pinned && *messages > 0 && *messages < 3)
    );
}

#[test]
fn live_batch_that_would_outgrow_the_saved_state_is_split() {
    let mut world = World::new();
    world.daily();
    let body = "x".repeat(100_000);
    world.dumps(START, &[(&body, "11:40")]);
    // Room for one body, but not for two.
    world.limit = MARGIN + 150_000;
    world.pinned();
    let saved = world.root.join("local/progress.json");
    assert!(fs::metadata(&saved).unwrap().len() <= world.limit as u64);
    assert_eq!(world.opened(), ["A", "B"]);
    assert_eq!(world.cycle().err(), Some(Error::BatchFull));
    assert_eq!(world.rooms(), ["alpha"]);
    let state = world.state();
    assert_eq!(state["failures"], json!({"beta":1}));
    assert_eq!(state["claims"]["daily_ms"], Value::Null);
    assert!(!state["dedupe"].to_string().contains("Fixture B"));

    assert_eq!(state["resume"], "beta");

    // The first room has another large message each time. The run of the day
    // still goes on where it stopped, until each room was read.
    let retry = |hour: u64| {
        let at = START + hour * 60 * MINUTE;
        world.now.set(at);
        world.dumps(at, &[(&body, "11:40")]);
        let (text, clock) = (format!("{hour}{body}"), format!("11:4{hour}"));
        world.dump(0, at, &[(&text, &clock)], |_| {});
        world.forget_calls();
        let ended = world.cycle();
        assert!(fs::metadata(&saved).unwrap().len() <= world.limit as u64);
        (ended, world.opened().concat(), world.rooms().join(" "))
    };
    // Another failure does not change the place.
    world.script("open", 1, &tagged("[UNKNOWN]"));
    let (ended, opened, rooms) = retry(1);
    assert_eq!(ended.err(), Some(Error::Helper));
    assert_eq!((&*opened, &*rooms), ("B", "alpha"));
    assert_eq!(world.state()["resume"], "beta");
    world.unscript();
    let (ended, opened, rooms) = retry(2);
    assert_eq!(ended.err(), Some(Error::BatchFull));
    assert_eq!((&*opened, &*rooms), ("BC", "alpha beta"));
    let (ended, opened, rooms) = retry(3);
    assert_eq!(ended.err(), Some(Error::BatchFull));
    assert_eq!((&*opened, &*rooms), ("CA", "alpha beta gamma"));
    assert_eq!(world.state()["resume"], "alpha");
    let (ended, opened, rooms) = retry(4);
    let health = ended.unwrap();
    assert!(health.ready && !health.schedule_due);
    assert_eq!((&*opened, &*rooms), ("ABC", "alpha alpha beta gamma"));
    assert_eq!(world.state()["resume"], Value::Null);
}

#[test]
fn live_pause_takes_the_time_of_the_first_start() {
    // A takeover brings the time of the old relay's last cycle with it.
    for last in [0, START - 60 * MINUTE] {
        let world = World::new();
        cut_off(&world);
        let (session, (_, mut state)) =
            Session::acquire_after(&world.root, |session| session.opened()?.load()).unwrap();
        state.last_tick_ms = last;
        state.save(&session, &mut || Ok(())).unwrap();
        drop(session);
        for (action, name) in [
            (RelayAction::Pause, "paused"),
            (RelayAction::Resume, "running"),
        ] {
            assert_eq!(world.command(action).unwrap().state, name);
            let status = world.status();
            assert_eq!(status["state"], name);
            assert_eq!(status["heartbeat_at"], "2026-01-10T11:45:01+09:00");
        }
        assert_eq!(world.state()["last_tick_ms"], json!(last));
        assert_eq!(world.cycle().unwrap().cycles, 1);
    }
}

#[test]
fn live_resume_before_any_start_has_a_time() {
    let world = World::new();
    world.command(RelayAction::Pause).unwrap();
    assert_eq!(world.status()["heartbeat_at"], Value::Null);
    // Without a time it stays paused.
    let (before, now) = (tree(&world.root), world.now.replace(u64::MAX));
    let refused = world.command(RelayAction::Resume).err();
    assert_eq!(refused, Some(Error::Clock));
    assert!(tree(&world.root) == before);
    world.now.set(now);
    world.command(RelayAction::Resume).unwrap();
    let status = world.status();
    assert_eq!(status["state"], "running");
    assert_eq!(status["heartbeat_at"], "2026-01-10T11:45:01+09:00");
    assert_eq!(world.cycle().unwrap().cycles, 1);
}

#[test]
fn live_root_without_a_start_owes_no_run() {
    // The run of today is already past.
    let world = World::new();
    world.settings(|s| s["schedule"] = json!({"mode":"daily", "at":"11:00"}));
    for action in [RelayAction::Pause, RelayAction::Resume] {
        assert!(!world.command(action).unwrap().schedule_due);
        assert_eq!(world.status()["schedule_due"], false);
    }
    // Nor is one owed while the clock is behind the time of that resume.
    world.now.set(START - MINUTE);
    let ended = world.turns(1, |_| {
        assert_eq!(world.status()["blocked"], "clock");
        assert_eq!(world.status()["schedule_due"], false);
    });
    assert_eq!(ended.unwrap().cycles, 0);
    assert_eq!(world.state()["claims"].get("since_ms"), None);
}

#[test]
fn live_status_can_come_right_before_the_first_save() {
    let world = World::new();
    world.cycle().unwrap();
    let local = world.root.join("local");
    let runtime = || Runtime::parse(fs::read(local.join("runtime.json")).ok()).unwrap();
    // The state is there from the time `from` that it is asked for.
    let parse = |from: usize, vacant: bool, mirror: bool| {
        let asked = Cell::new(0);
        let file = |name: &str| {
            if name == "progress.json" {
                asked.set(asked.get() + 1);
                if asked.get() < from {
                    return Ok(None);
                }
            }
            let here = name != "dedupe.json" || mirror;
            Ok(fs::read(local.join(name)).ok().filter(|_| here))
        };
        let state = Progress::parse(file, || Ok(vacant), &mut runtime());
        state.map(|state| state.health.cycles)
    };
    for (vacant, mirror) in [(false, false), (true, true)] {
        assert_eq!(parse(1, vacant, mirror), Ok(1));
        assert_eq!(parse(2, vacant, mirror), Ok(1));
        assert_eq!(parse(3, vacant, mirror), Err(Error::Checkpoint));
    }
    assert_eq!(parse(2, true, false), Ok(0));
}

#[test]
fn live_recovered_batch_has_the_heartbeat_of_now() {
    let world = World::new();
    world.pinned();
    // The clock is not behind the batch.
    world.now.set(START - 1);
    assert_eq!(world.cycle().err(), Some(Error::Clock));
    assert!(world.rooms().is_empty());
    world.now.set(START + 10 * MINUTE);
    world.forget_calls();
    let ended = world.turns(1, |_| {
        assert_eq!(shown(&world), (json!("running"), json!(true), Value::Null));
    });
    assert_eq!(ended.unwrap().messages, 3);
    assert!(world.fake.calls().is_empty());
    // The run that it belongs to stays the one of the batch.
    assert_eq!(world.state()["claims"]["interval_ms"], json!(START));
}

#[test]
fn live_pause_while_a_blocked_batch_waits_does_not_refuse_it() {
    let world = World::new();
    world.script("open", 1, &tagged("[UNKNOWN]"));
    world.pinned();
    let (session, (config, mut state)) =
        Session::acquire_after(&world.root, |session| session.opened()?.load()).unwrap();
    state.set_pause(&config, &session, true, false).unwrap();
    drop(session);
    assert!(world.cycle().unwrap().paused);
    assert!(world.rooms().is_empty());
    let (session, (config, mut state)) =
        Session::acquire_after(&world.root, |session| session.opened()?.load()).unwrap();
    state.set_pause(&config, &session, false, false).unwrap();
    drop(session);
    assert_eq!(world.cycle().err(), Some(Error::Helper));
    assert_eq!(world.rooms(), ["alpha"]);
}

#[test]
fn live_paused_heartbeats_do_not_refuse_a_finished_batch() {
    let world = World::new();
    world.pinned();
    let pause = |paused| {
        let (session, (config, mut state)) =
            Session::acquire_after(&world.root, |session| session.opened()?.load()).unwrap();
        state.set_pause(&config, &session, paused, false).unwrap();
    };
    pause(true);
    for minute in 1..3 {
        world.now.set(START + minute * MINUTE);
        assert!(world.cycle().unwrap().paused);
        assert_eq!(
            world.state()["last_tick_ms"],
            json!(START + minute * MINUTE)
        );
    }
    assert!(world.rooms().is_empty());
    pause(false);
    world.forget_calls();
    assert_eq!(world.cycle().unwrap().messages, 3);
    assert!(world.fake.calls().is_empty());
    assert_eq!(world.rooms(), ["alpha", "beta", "gamma"]);
    let state = world.state();
    assert_eq!(state["claims"]["interval_ms"], json!(START));
    assert_eq!(state["last_tick_ms"], json!(START + 2 * MINUTE));
}

#[test]
fn live_pinned_block_stays_blocked_after_a_restart() {
    let world = World::new();
    world.script("open", 1, &tagged("[UNKNOWN]"));
    world.pinned();
    let pinned = world.state();
    let rooms = json!({"alpha":{"read":START}, "beta":"failed", "gamma":"not_opened"});
    assert_eq!(pinned["pending"]["rooms"], rooms);
    world.forget_calls();
    assert_eq!(world.cycle().err(), Some(Error::Helper));
    assert!(world.fake.calls().is_empty());
    assert_eq!(world.rooms(), ["alpha"]);
    let state = world.state();
    assert_eq!(state["blocked"], json!(Error::Helper));
    assert_eq!(state["claims"]["blocks"], 1);
}

#[test]
fn live_state_with_two_outcomes_for_one_room_is_refused() {
    let world = World::new();
    world.script("open", 1, &tagged("[UNKNOWN]"));
    world.pinned();
    let path = world.root.join("local/progress.json");
    let saved = fs::read_to_string(&path).unwrap();
    let load = || Session::acquire_after(&world.root, |s| s.opened()?.load().map(|_| ()));
    let outcome = r#""alpha":{"read":"#;
    assert_eq!(saved.matches(outcome).count(), 1);
    // The checksum covers the outcome that counts, so it still fits.
    let twice = saved.replace(outcome, &format!(r#""alpha":"failed",{outcome}"#));
    fs::write(&path, twice).unwrap();
    assert_eq!(load().err(), Some(Error::Checkpoint));
    fs::write(&path, saved).unwrap();
    assert!(load().is_ok());
}

type Change = fn(&mut Value);

#[test]
fn live_intent_that_contradicts_itself_is_refused() {
    let cases: [(&str, Change); 29] = [
        ("no start", |p| {
            p.as_object_mut().unwrap().remove("start_ms");
        }),
        ("started after its end", |p| {
            p["start_ms"] = json!(START + 1)
        }),
        ("no messages", |p| p["messages"] = json!([])),
        ("claimed", |p| {
            p["next"]["claims"]["daily_ms"] = json!(START)
        }),
        ("no backoff", |p| p["next"]["claims"]["blocks"] = json!(0)),
        ("ready", |p| p["next"]["health"]["ready"] = json!(true)),
        ("a room to go on with", |p| {
            p["next"]["resume"] = json!("gamma")
        }),
        ("a cursor of an unread room", |p| {
            p["next"]["dedupe"]["high_water"]["Fixture B"] = json!("2026-01-10T11:40:00+09:00")
        }),
        ("a ring of an unread room", |p| {
            p["next"]["dedupe"]["rings"]["Fixture C"] = json!(["0".repeat(64)])
        }),
        ("a retry of an unread room", |p| {
            p["next"]["dedupe"]["retry"]["Fixture C"] = json!(["0".repeat(64)])
        }),
        ("a day of an unread room", |p| {
            p["next"]["dates"]["Fixture B"] = json!({"0".repeat(64):"2026-01-10"})
        }),
        ("more than one cycle", |p| {
            p["next"]["health"]["cycles"] = json!(u64::MAX)
        }),
        ("another count", |p| {
            p["next"]["health"]["failed_rooms"] = json!(2)
        }),
        ("no outcomes", |p| p["rooms"] = json!({})),
        ("one missing", |p| {
            p["rooms"].as_object_mut().unwrap().remove("gamma");
        }),
        ("one unknown", |p| p["rooms"]["delta"] = json!("failed")),
        ("read later", |p| {
            p["rooms"]["alpha"] = json!({"read":START + 1})
        }),
        ("read earlier", |p| {
            p["rooms"]["alpha"] = json!({"read":START - 1})
        }),
        ("failed with rows", |p| {
            p["rooms"]["alpha"] = json!("failed")
        }),
        ("failure without its count", |p| {
            p["next"].as_object_mut().unwrap().remove("failures");
        }),
        ("no gap", |p| {
            p["gaps"].as_object_mut().unwrap().remove("alpha");
        }),
        ("a gap of a failed room", |p| {
            p["gaps"]["beta"] = json!(false)
        }),
        ("not blocked", |p| {
            p["next"].as_object_mut().unwrap().remove("blocked");
        }),
        ("blocked alone", |p| {
            p["rooms"]["beta"] = json!("not_opened")
        }),
        ("blocked by a room", |p| {
            p["next"]["blocked"] = json!("Selection")
        }),
        ("a message that is only remembered", |p| {
            p["messages"] = json!([]);
            p["next"]["health"]["messages"] = json!(0);
        }),
        ("no watermark", |p| {
            p["next"]["dedupe"]["high_water"] = json!({})
        }),
        ("files", |p| p["files"] = json!({"alpha":[]})),
        ("another time", |p| {
            p["messages"][0]["envelope"]["message"]["captured_at"] =
                json!("2026-01-10T11:45:00+09:00");
        }),
    ];
    let world = World::new();
    world.script("open", 1, &tagged("[UNKNOWN]"));
    world.pinned();
    let (config, state) = Session::acquire_after(&world.root, |s| s.opened()?.load())
        .unwrap()
        .1;
    let good = json!(state.pending);
    let check = |pending: &Value| {
        serde_json::from_value::<Intent>(pending.clone())
            .map_err(|_| Error::Checkpoint)?
            .validate(&config, &state)
    };
    assert_eq!(check(&good), Ok(()));
    for (name, change) in cases {
        let mut pending = good.clone();
        change(&mut pending);
        assert_eq!(check(&pending), Err(Error::Checkpoint), "{name}");
    }

    // Each room was read, so the slot is claimed. A count of failures needs
    // their rooms here too.
    let world = World::new();
    world.now.set(START - 60 * MINUTE);
    world.dumps(START - 60 * MINUTE, &[("SYNTHETIC_BODY", "10:40")]);
    world.cycle().unwrap();
    // A manual cycle claims no slot, but no later claim lies before it.
    world.now.set(START - 10 * MINUTE);
    world.dumps(START - 10 * MINUTE, &[("SYNTHETIC_BODY", "11:20")]);
    world.watched(true, || {}).unwrap();
    world.now.set(START);
    world.dumps(START, &[("SYNTHETIC_BODY", "11:40")]);
    refused(
        &world,
        &[
            ("failed", |p| p["next"]["health"]["failed_rooms"] = json!(1)),
            ("no claim", |p| {
                p["next"]["claims"]["interval_ms"] = Value::Null
            }),
            ("claimed later", |p| {
                p["next"]["claims"]["interval_ms"] = json!(START + 1);
                p["next"]["claims"]["last_ms"] = json!(START + 1);
            }),
            ("claimed before the last cycle", |p| {
                p["next"]["claims"]["interval_ms"] = json!(START - 10 * MINUTE - 1);
                p["next"]["claims"]["last_ms"] = json!(START - 10 * MINUTE - 1);
            }),
            ("started before the end of the manual cycle", |p| {
                let at = json!(START - 10 * MINUTE - 1000);
                p["start_ms"] = at.clone();
                p["next"]["claims"]["interval_ms"] = at.clone();
                p["next"]["claims"]["last_ms"] = at;
            }),
            ("another start", |p| p["start_ms"] = json!(START - 1)),
            ("started and claimed after its end", |p| {
                let at = json!(START + 1);
                p["start_ms"] = at.clone();
                p["next"]["claims"]["interval_ms"] = at.clone();
                p["next"]["claims"]["last_ms"] = at;
            }),
            ("backoff", |p| p["next"]["claims"]["blocks"] = json!(1)),
            ("a room to go on with", |p| {
                p["next"]["resume"] = json!("beta")
            }),
        ],
    );

    // The first room was read too early for a cycle that began at the end.
    let mut world = World::new();
    world.step = 1500;
    (0..3).for_each(|room| {
        let at = START + 4500 * (room as u64 + 1);
        world.dump(room, at, &[("SYNTHETIC_BODY", "11:40")], |_| {});
    });
    refused(
        &world,
        &[
            ("a later start and claim", |p| {
                let at = json!(START + 15_000);
                assert_eq!(p["at_ms"], at);
                p["start_ms"] = at.clone();
                p["next"]["claims"]["interval_ms"] = at.clone();
                p["next"]["claims"]["last_ms"] = at;
            }),
            // The second view was too old once the first one had been taken.
            ("views out of order", |p| {
                let at = START + 14_001;
                p["rooms"]["alpha"] = json!({"read":at});
                p["messages"][0]["envelope"]["message"]["captured_at"] =
                    json!(crate::cycle::time(at).unwrap());
            }),
        ],
    );

    // The next try of a blocked run waits for its time.
    let world = World::new();
    world.daily();
    world.script("open", 1, &tagged("[UNKNOWN]"));
    assert_eq!(world.cycle().err(), Some(Error::Helper));
    world.now.set(START + MINUTE);
    world.dumps(
        START + MINUTE,
        &[("SYNTHETIC_BODY", "11:40"), ("SECOND", "11:41")],
    );
    refused(
        &world,
        &[("started before its time", |p| {
            p["start_ms"] = json!(START + MINUTE - 1)
        })],
    );

    // A room that was not opened keeps the failures that it had.
    let world = World::new();
    world.script("open", 2, &tagged("[NOT_FOUND]"));
    world.cycle().unwrap();
    world.now.set(START + MINUTE);
    world.dumps(START + MINUTE, &[("SYNTHETIC_BODY", "11:40")]);
    world.script("open", 1, &tagged("[UNKNOWN]"));
    refused(
        &world,
        &[
            ("another count", |p| {
                p["next"]["failures"]["gamma"] = json!(2)
            }),
            ("another cycle", |p| {
                let cycles = &mut p["next"]["failure_cycles"];
                cycles["gamma"] = cycles["beta"].clone();
            }),
        ],
    );

    // The next cycle starts at the room that did not fit, and at no other.
    let mut world = World::new();
    world.dumps(START, &[(&"x".repeat(100_000), "11:40")]);
    world.limit = MARGIN + 150_000;
    refused(
        &world,
        &[
            ("none", |p| p["next"]["resume"] = Value::Null),
            ("a room that was read", |p| {
                p["next"]["resume"] = json!("alpha")
            }),
        ],
    );

    // A room that failed before is not the one that did not fit.
    let mut world = World::new();
    world.dumps(START, &[(&"x".repeat(100_000), "11:40")]);
    world.script("open", 0, &tagged("[NOT_FOUND]"));
    world.limit = MARGIN + 150_000;
    refused(
        &world,
        &[
            ("an earlier failure", |p| {
                p["next"]["resume"] = json!("alpha")
            }),
            ("opened after the end", |p| {
                p["rooms"]["gamma"] = json!("not_opened");
                p["rooms"]["alpha"] = json!("not_opened");
            }),
        ],
    );
}

#[test]
fn live_rooms_of_a_blocked_batch_stop_at_the_one_that_failed() {
    let pinned = |missing| {
        let world = World::new();
        world.script("open", missing, &tagged("[NOT_FOUND]"));
        world.script("open", 2, &tagged("[UNKNOWN]"));
        world.pinned();
        Session::acquire_after(&world.root, |s| s.opened()?.load())
            .unwrap()
            .1
    };
    let unopened = |pending: &mut Value, slug: &str| {
        pending["rooms"][slug] = json!("not_opened");
        for field in ["failures", "failure_cycles"] {
            if let Some(counts) = pending["next"][field].as_object_mut() {
                counts.remove(slug);
            }
        }
        let failed = &mut pending["next"]["health"]["failed_rooms"];
        *failed = json!(failed.as_u64().unwrap() - 1);
    };
    let check = |pending: &Value, config: &Runtime, state: &Progress| {
        let intent: Intent = serde_json::from_value(pending.clone()).unwrap();
        intent.validate(config, state)
    };
    // The failure of the second room can also have ended the cycle.
    let (config, mut state) = pinned(1);
    let mut pending = json!(state.pending);
    unopened(&mut pending, "gamma");
    assert_eq!(check(&pending, &config, &state), Ok(()));
    // From the second room on, the first one comes after the end.
    state.resume = Some("beta".into());
    pending["next"]["resume"] = json!("beta");
    assert_eq!(check(&pending, &config, &state), Err(Error::Checkpoint));
    // A room that was read did not end it, even after one that failed.
    let (config, state) = pinned(0);
    let mut pending = json!(state.pending);
    unopened(&mut pending, "gamma");
    assert_eq!(check(&pending, &config, &state), Err(Error::Checkpoint));
}

#[test]
fn live_room_that_was_not_read_keeps_its_days() {
    let world = World::new();
    world.cycle().unwrap();
    // A checkpoint can bring the day of a message that left the ring.
    let old = "0".repeat(64);
    Session::acquire_after(&world.root, |session| {
        let (config, mut state) = session.opened()?.load()?;
        for (name, _) in &ROOMS {
            let days = state.dates.entry((*name).into()).or_default();
            days.insert(old.clone(), "2026-01-02".into());
        }
        state.save(session, &mut || Ok(()))?;
        Ok(config)
    })
    .unwrap();
    let days = |name: &str| world.state()["dates"][name].clone();
    let before = days("Fixture B");
    assert_eq!(before.as_object().unwrap().len(), 2);
    world.now.set(START + MINUTE);
    world.dumps(START + MINUTE, &[("SYNTHETIC_BODY", "11:40")]);
    world.script("open", 1, &tagged("[NOT_FOUND]"));
    assert_eq!(world.cycle().unwrap().failed_rooms, 1);
    assert_eq!(days("Fixture B"), before);
    // The days of a room that was read go with the ring.
    assert!(days("Fixture A").get(&old).is_none());
    assert!(days("Fixture C").get(&old).is_none());
}

/// Pin the next cycle, and check that each change of its intent is refused.
fn refused(world: &World, cases: &[(&str, Change)]) {
    world.pinned();
    let (config, state) = Session::acquire_after(&world.root, |s| s.opened()?.load())
        .unwrap()
        .1;
    let good = json!(state.pending);
    let check = |pending: &Value| {
        let intent: Intent = serde_json::from_value(pending.clone()).unwrap();
        intent.validate(&config, &state)
    };
    assert_eq!(check(&good), Ok(()));
    for (name, change) in cases {
        let mut pending = good.clone();
        change(&mut pending);
        assert_eq!(check(&pending), Err(Error::Checkpoint), "{name}");
    }
}

/// How often a window was closed.
fn closed(world: &World) -> usize {
    let calls = world.fake.calls();
    calls
        .iter()
        .filter(|call| call.starts_with("close|"))
        .count()
}

/// What waits in the root for the process that holds it.
fn requests(world: &World) -> Vec<&'static str> {
    let names = [REQUEST, TAKEN].into_iter();
    let waits = |name: &&str| {
        world
            .root
            .join("local")
            .join(name)
            .symlink_metadata()
            .is_ok()
    };
    names.filter(waits).collect()
}

fn leave(world: &World, name: &str, text: &str) {
    fs::write(world.root.join("local").join(name), text).unwrap();
}

/// Run a cycle and ask for a pause right after `file` was written, once `ready`
/// holds for the calls of the helper. A file that would not change is not
/// written, so the clock has to move between two heartbeats.
fn paused_at(world: &World, file: &'static str, ready: fn(&[String]) -> bool) -> Result<Health> {
    let request = world.root.join("local").join(REQUEST);
    let fake = Fake::at(world.fake.root.clone());
    CHANGED.set(Some(Box::new(move |name| {
        if name == file && ready(&fake.calls()) {
            fs::write(&request, PAUSE).unwrap();
        }
    })));
    let health = world.cycle();
    CHANGED.set(None);
    assert_eq!(requests(world), [REQUEST]);
    health
}

const PAUSE: &str = r#"{"paused":true}"#;
const RESUME: &str = r#"{"paused":false}"#;

#[test]
fn live_stop_publishes_the_rooms_before_it_and_stays_due() {
    for stop in 0..=3 {
        let mut world = World::new();
        world.daily();
        let before = world.state();
        world.stop = stop;
        let health = world.cycle().unwrap();
        // The room that was open is read to its end and closed.
        assert_eq!(world.opened(), ["A", "B", "C"][..stop]);
        // Without a room to read no helper is started.
        let checks = usize::from(stop > 0);
        assert_eq!((world.checks(), closed(&world)), (checks, stop));
        assert_eq!(world.rooms(), ["alpha", "beta", "gamma"][..stop]);
        // All rooms were read before the last one, so nothing was cut.
        let whole = stop == 3;
        assert_eq!(
            (health.ready, health.schedule_due),
            (whole, !whole),
            "{stop}"
        );
        assert_eq!(health.cycles, u64::from(stop > 0));
        let state = world.state();
        let claimed = if whole { json!(ENTRY) } else { Value::Null };
        assert_eq!(state["claims"]["daily_ms"], claimed);
        if !whole {
            assert_eq!(state["claims"], before["claims"]);
        }
        for key in ["pending", "blocked", "resume"] {
            assert_eq!(state[key], Value::Null, "{key}");
        }
        assert_eq!(state["failures"], before["failures"]);
        let status = world.status();
        assert_eq!(status["heartbeat_at"], "2026-01-10T11:45:01+09:00");
        assert_eq!(status["state"], "running");

        // The next start makes up for it at once. No room is published twice.
        world.stop = usize::MAX;
        world.forget_calls();
        let health = world.cycle().unwrap();
        assert!(health.ready && !health.schedule_due);
        assert_eq!((health.messages, health.failed_rooms), (3, 0));
        assert_eq!(world.opened().len(), if whole { 0 } else { 3 });
        assert_eq!(world.rooms(), ["alpha", "beta", "gamma"]);
        assert_eq!(world.state()["claims"]["daily_ms"], json!(ENTRY));
    }
}

#[test]
fn live_stop_counts_only_what_failed_before_it() {
    // No room was read, so the failure is not known to be one of the room.
    let mut world = World::new();
    world.script("open", 0, &tagged("[NOT_FOUND]"));
    world.stop = 1;
    let health = world.cycle().unwrap();
    assert_eq!((health.cycles, health.failed_rooms), (0, 0));
    assert_eq!(world.state()["failures"], Value::Null);
    // Another room was, so it counts as in any cycle.
    world.forget_calls();
    world.stop = 2;
    let health = world.cycle().unwrap();
    assert_eq!((health.cycles, health.failed_rooms), (1, 1));
    assert!(!health.ready && health.schedule_due);
    assert_eq!(world.state()["failures"], json!({"alpha":1}));
    assert_eq!(world.rooms(), ["beta"]);

    // What ended the cycle before the stop keeps its own result.
    let mut world = World::new();
    world.script("open", 1, &tagged("[UNKNOWN]"));
    world.stop = 2;
    assert_eq!(world.cycle().err(), Some(Error::Helper));
    assert_eq!(world.state()["claims"]["blocks"], 1);
    // A cycle that is stopped later clears no block and counts no other.
    world.unscript();
    world.forget_calls();
    world.stop = 1;
    world.now.set(START + MINUTE);
    redraw(&world);
    let before = world.state();
    let health = world.cycle().unwrap();
    assert_eq!((health.cycles, health.ready), (2, false));
    let state = world.state();
    for key in ["blocked", "claims", "failures", "resume"] {
        assert_eq!(state[key], before[key], "{key}");
    }
    assert_eq!(world.status()["blocked"], "helper");
}

#[test]
fn live_stop_excuses_what_fails_after_it() {
    // The stop comes while the room opens, or while it is read. What began
    // after it can fail, and says nothing about a run that goes on.
    let late = "touch \"$dir/asked\"";
    for (action, failure) in [
        ("read", tagged("[UNKNOWN]")),
        ("read", tagged("[NOT_FOUND]")),
        ("close", tagged("[UNKNOWN]")),
        ("dump", "ready".into()),
        ("dump", "chat".into()),
    ] {
        for (earlier, asked) in [(0, true), (0, false), (1, true), (1, false)] {
            let world = World::new();
            world.daily();
            let before = world.state();
            if action == "close" {
                world.script("read", earlier, late);
            }
            if action == "dump" {
                world.dump(earlier, START, &[("SYNTHETIC_BODY", "11:40")], |dump| {
                    let ready = failure == "ready";
                    dump[&failure] = if ready { json!(false) } else { json!("Other") };
                });
            } else {
                world.script(action, earlier, &failure);
            }
            let stop = || {
                let now = if action == "close" {
                    world.fake.root.join("asked").exists()
                } else {
                    world.opened().len() > earlier
                };
                if now && !asked {
                    leave(&world, REQUEST, PAUSE);
                }
                now && asked
            };
            let case = format!("{action} {failure} {earlier} {asked}");
            let health = world.stopping(&stop).unwrap();
            assert_eq!(world.opened().len(), earlier + 1, "{case}");
            assert_eq!(health.cycles, earlier as u64, "{case}");
            assert!(health.schedule_due && health.failed_rooms == 0, "{case}");
            assert_eq!(world.rooms(), ["alpha"][..earlier], "{case}");
            let state = world.state();
            for key in ["claims", "failures", "blocked", "pending", "resume"] {
                assert_eq!(state[key], before[key], "{case} {key}");
            }
        }
    }
}

#[test]
fn live_stop_starts_no_helper_and_no_other_read() {
    // The machine was used, or the room was not drawn yet. Both ask for more.
    for lost in [true, false] {
        let world = World::new();
        if lost {
            world.script("read", 0, &tagged("[NOT_FRONTMOST]"));
        } else {
            world.dump(0, START, &[], |_| {});
        }
        let stops = |asked: bool| {
            world.forget_calls();
            let stop = || {
                let first = closed(&world) == 1;
                if first && !asked {
                    leave(&world, REQUEST, PAUSE);
                }
                first && asked
            };
            let health = world.stopping(&stop).unwrap();
            assert_eq!(health.cycles, 0, "{lost} {asked}");
            let calls = (world.checks(), world.opened().len());
            assert_eq!(calls, (1, 1), "{lost} {asked}");
            assert!(world.messages().is_empty());
            assert_eq!(world.state()["failures"], Value::Null);
        };
        // A pause that waits does the same as a stop.
        stops(true);
        stops(false);
    }
}

#[test]
fn live_stopped_batch_is_recovered_like_any_other() {
    let mut world = World::new();
    world.stop = 2;
    let twin = World::new();
    twin.cycle().unwrap();
    world.pinned();
    assert_eq!(world.state()["pending"]["cut"], true);
    // Another file has the place of the first message.
    let (path, _) = tree(&twin.root.join("bus/messages")).remove(0);
    let path = world.root.join(path.strip_prefix(&twin.root).unwrap());
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "{}").unwrap();
    assert_eq!(world.cycle().err(), Some(Error::UnreadableMessage));
    fs::remove_file(&path).unwrap();

    world.stop = usize::MAX;
    world.forget_calls();
    let health = world.cycle().unwrap();
    assert!(world.fake.calls().is_empty() && health.schedule_due);
    assert_eq!(world.rooms(), ["alpha", "beta"]);
    let health = world.cycle().unwrap();
    assert!(health.ready && !health.schedule_due);
    assert_eq!((health.cycles, world.opened().len()), (2, 3));
    assert!(world.messages() == twin.messages());
}

#[test]
fn live_stopped_intent_that_contradicts_itself_is_refused() {
    let mut world = World::new();
    world.stop = 2;
    world.script("open", 0, &tagged("[NOT_FOUND]"));
    refused(
        &world,
        &[
            ("not stopped", |p| p["cut"] = json!(false)),
            ("claimed", |p| {
                p["next"]["claims"]["interval_ms"] = json!(START);
                p["next"]["claims"]["last_ms"] = json!(START);
            }),
            ("blocked later", |p| {
                p["next"]["claims"]["blocks"] = json!(1)
            }),
            ("ready and blocked", |p| {
                p["next"]["health"]["ready"] = json!(true);
                p["next"]["blocked"] = json!("Helper");
            }),
            ("another first room", |p| {
                p["next"]["resume"] = json!("gamma")
            }),
            ("a block that no cycle found", |p| {
                p["next"]["blocked"] = json!("Request")
            }),
            ("a room opened after the stop", |p| {
                p["rooms"]["alpha"] = json!("not_opened");
                p["next"].as_object_mut().unwrap().remove("failures");
                p["next"]["health"]["failed_rooms"] = json!(0);
            }),
            ("a failure of a room that was left", |p| {
                p["next"]["failures"]["gamma"] = json!(1);
                p["next"]["health"]["failed_rooms"] = json!(2);
            }),
            ("a failure that is not counted", |p| {
                p["next"].as_object_mut().unwrap().remove("failures");
            }),
        ],
    );
    // It keeps an earlier block, or one that this batch can end with.
    let (config, mut state) = Session::acquire_after(&world.root, |s| s.opened()?.load())
        .unwrap()
        .1;
    let mut pending = json!(state.pending);
    let check = |pending: &Value, state: &Progress| {
        let intent: Intent = serde_json::from_value(pending.clone()).unwrap();
        intent.validate(&config, state)
    };
    for (outer, next, expected) in [
        (None, Error::Helper, Err(Error::Checkpoint)),
        (Some(Error::Helper), Error::Helper, Ok(())),
        (Some(Error::Helper), Error::Request, Err(Error::Checkpoint)),
        (Some(Error::Helper), Error::Storage, Err(Error::Checkpoint)),
        // Only a failed publication can change what the outer state says.
        (Some(Error::Helper), Error::Screen, Err(Error::Checkpoint)),
        (
            Some(Error::BatchFull),
            Error::Helper,
            Err(Error::Checkpoint),
        ),
        (Some(Error::Helper), Error::PortBusy, Err(Error::Checkpoint)),
        (Some(Error::UnreadableMessage), Error::Helper, Ok(())),
        (Some(Error::UnreadableMessage), Error::BatchFull, Ok(())),
        (Some(Error::UnreadableMessage), Error::StaleDump, Ok(())),
        // No live cycle can end with it.
        (
            Some(Error::UnreadableMessage),
            Error::PortBusy,
            Err(Error::Checkpoint),
        ),
        (
            Some(Error::UnreadableMessage),
            Error::Storage,
            Err(Error::Checkpoint),
        ),
        (Some(Error::Storage), Error::Storage, Err(Error::Checkpoint)),
        // Two rows of one view can do so, and that is a failure of the room.
        (Some(Error::Conflict), Error::Conflict, Ok(())),
        (Some(Error::UnreadableMessage), Error::Conflict, Ok(())),
    ] {
        state.blocked = outer;
        pending["next"]["blocked"] = json!(next);
        assert_eq!(check(&pending, &state), expected, "{outer:?} {next:?}");
    }
    let world = World::new();
    refused(
        &world,
        &[("no room was left", |p| {
            p["cut"] = json!(true);
            p["next"]["claims"]["interval_ms"] = Value::Null;
            p["next"]["claims"]["last_ms"] = json!(0);
            p["next"]["health"]["ready"] = json!(false);
        })],
    );

    // It counts for a run that was due when it began.
    let mut world = World::new();
    world.daily();
    world.script("open", 1, &tagged("[UNKNOWN]"));
    assert_eq!(world.cycle().err(), Some(Error::Helper));
    world.unscript();
    world.forget_calls();
    world.stop = 1;
    world.now.set(START + MINUTE);
    redraw(&world);
    refused(
        &world,
        &[("started before its time", |p| {
            p["start_ms"] = json!(START + MINUTE - 1)
        })],
    );
}

#[test]
fn live_pause_ends_the_cycle_of_a_loop_and_resume_makes_up_for_it() {
    use RelayAction::*;
    let world = World::new();
    let ask = |action| assert!(world.request(action).unwrap().is_none());
    let (asked, seen) = (Cell::new(false), Cell::new(0));
    let health = world.run(&mut || {
        if world.opened().len() == 1 && !asked.replace(true) {
            ask(Pause);
            assert_eq!(requests(&world), [REQUEST]);
        }
        let turn = world.turned.get();
        if turn > seen.get() {
            seen.set(turn);
            let paused = (json!("paused"), json!(false), Value::Null);
            match turn {
                // It is applied in the turn that it ended.
                1 => {
                    assert_eq!(shown(&world), paused);
                    assert_eq!(world.rooms(), ["alpha"]);
                    assert_eq!(saved(&world)["claims"]["interval_ms"], Value::Null);
                    assert!(requests(&world).is_empty());
                }
                2 => {
                    assert_eq!(shown(&world), paused);
                    assert_eq!(world.opened(), ["A"]);
                    // The newest one counts, and is applied before a cycle.
                    ask(Resume);
                    ask(Pause);
                }
                3 => {
                    assert_eq!(shown(&world), paused);
                    ask(Pause);
                    ask(Resume);
                    redraw(&world);
                }
                4 => {
                    assert_eq!(shown(&world), (json!("running"), json!(true), Value::Null));
                    assert_eq!(world.opened(), ["A", "A", "B", "C"]);
                    assert!(requests(&world).is_empty());
                }
                _ => unreachable!(),
            }
        }
        turn == 4
    });
    assert_eq!(health.unwrap().messages, 3);
    assert_eq!(world.rooms(), ["alpha", "beta", "gamma"]);
}

#[test]
fn live_resume_that_waits_does_not_end_a_cycle() {
    let world = World::new();
    let ended = world.run(&mut || {
        if world.opened().len() == 1 {
            assert!(world.request(RelayAction::Resume).unwrap().is_none());
        }
        world.turned.get() == 1
    });
    assert!(ended.unwrap().ready && requests(&world).is_empty());
    assert_eq!(world.opened().len(), 3);
}

#[test]
fn live_once_follows_the_requests_around_it() {
    use RelayAction::*;
    // One that was left before it is applied, and the rooms are still read.
    let world = World::new();
    leave(&world, REQUEST, PAUSE);
    let health = world.command(Once).unwrap();
    assert_eq!((health.messages, health.state), (3, "paused".into()));
    assert!(requests(&world).is_empty() && world.state()["claims"]["paused"] == true);

    // One that comes while it reads ends it.
    let world = World::new();
    let ended = world.reader(&|| {}).command(&world.root, Once, &mut || {
        if world.opened().len() == 1 {
            assert!(world.request(Pause).unwrap().is_none());
        }
        false
    });
    let health = ended.unwrap().unwrap();
    assert_eq!((health.messages, health.state), (1, "paused".into()));
    assert_eq!(world.opened(), ["A"]);
    assert!(requests(&world).is_empty());
}

#[test]
fn live_request_survives_a_process_that_dies_while_it_applies_one() {
    // An older one was moved aside, and a newer one came after it.
    for (taken, newer, paused) in [
        (Some(PAUSE), None, true),
        (Some(PAUSE), Some(RESUME), false),
        (Some(RESUME), Some(PAUSE), true),
    ] {
        let world = World::new();
        for (name, text) in [(TAKEN, taken), (REQUEST, newer)] {
            text.into_iter().for_each(|text| leave(&world, name, text));
        }
        world.turns(1, |_| {}).unwrap();
        assert_eq!(world.state()["claims"]["paused"], paused);
        assert_eq!(world.messages().is_empty(), paused);
        assert!(requests(&world).is_empty());
    }

    let mut seen = BTreeSet::new();
    for last in 1.. {
        let world = World::new();
        leave(&world, REQUEST, PAUSE);
        let mut left = last;
        WATCH.set(Some(Box::new(move |_| {
            left -= 1;
            if left == 0 {
                resume_unwind(Box::new(()));
            }
        })));
        let ended = catch_unwind(AssertUnwindSafe(|| world.turns(1, |_| {})));
        WATCH.set(None);
        if let Ok(result) = ended {
            result.unwrap();
            break;
        }
        // Either it still waits, or it is already in force.
        let applied = world.state()["claims"]["paused"] == true;
        assert!(applied || !requests(&world).is_empty(), "read {last}");
        seen.insert(requests(&world));
        world.turns(1, |_| {}).unwrap();
        assert_eq!(world.state()["claims"]["paused"], true, "read {last}");
        assert!(requests(&world).is_empty() && world.fake.calls().is_empty());
    }
    assert!(
        seen.contains(&vec![REQUEST]) && seen.contains(&vec![TAKEN]),
        "{seen:?}"
    );
}

#[test]
fn live_request_that_is_no_file_of_the_relay_ends_the_cycle_at_once() {
    // The root is damaged then, so nothing more is published or written.
    for opened in [0, 1] {
        let world = World::new();
        let place = world.root.join("local").join(REQUEST);
        let status = || fs::read(world.root.join("bus/status/relay.json")).ok();
        let (asked, before) = (Cell::new(0), Cell::new(None));
        let ended = world.run(&mut || {
            asked.set(asked.get() + 1);
            // The first question is the one before the turn.
            if asked.get() > 1 && world.opened().len() == opened && !place.is_symlink() {
                symlink(world.root.join("local/runtime.json"), &place).unwrap();
                before.set(status());
            }
            false
        });
        assert_eq!(ended.err(), Some(Error::Isolation), "{opened}");
        assert!(world.rooms().is_empty(), "{opened}");
        assert_eq!(status(), before.take(), "{opened}");
        assert_eq!((world.opened().len(), closed(&world)), (opened, opened));
    }
}

#[test]
fn live_request_never_moves_the_heartbeat_back() {
    let world = World::new();
    world.cycle().unwrap();
    world.now.set(START + HALF);
    let before = Cell::new(Value::Null);
    let ended = world
        .reader(&|| {})
        .command(&world.root, RelayAction::Once, &mut || {
            if world.opened().len() == 4 {
                leave(&world, REQUEST, PAUSE);
                before.set(world.status()["heartbeat_at"].clone());
                world.now.set(START);
            }
            false
        });
    assert_eq!(ended.err(), Some(Error::Clock));
    let status = world.status();
    assert_eq!(status["state"], "paused");
    assert_eq!(status["heartbeat_at"], before.take());
}

#[test]
fn live_request_is_applied_in_the_turn_that_the_clock_ends() {
    for (request, state) in [(PAUSE, "paused"), (RESUME, "running")] {
        let world = World::new();
        let ended = world.run(&mut || {
            if world.opened().len() == 1 && world.turned.get() == 0 {
                leave(&world, REQUEST, request);
                world.now.set(START - 1);
            }
            world.turned.get() == 1
        });
        assert_eq!(ended.unwrap().state, state);
        assert!(requests(&world).is_empty(), "{state}");
        let status = world.status();
        assert_eq!(
            (&status["state"], &status["blocked"]),
            (&json!(state), &json!("clock"))
        );
        assert!(world.rooms().is_empty());
    }
}

#[test]
fn live_request_that_cannot_be_read_ends_the_loop_until_a_new_one() {
    use RelayAction::*;
    for name in [REQUEST, TAKEN] {
        let large = " ".repeat(storage::LIMIT as usize + 1);
        for (n, text) in [
            "",
            "{}",
            r#"{"paused":1}"#,
            r#"{"paused":true,"by":"x"}"#,
            "[true]",
            "[false]",
            &large,
        ]
        .iter()
        .enumerate()
        {
            let world = World::new();
            leave(&world, name, text);
            assert_eq!(world.command(Run).err(), Some(Error::Request), "{n}");
            assert_eq!(world.command(Once).err(), Some(Error::Request), "{n}");
            assert!(world.fake.calls().is_empty() && !requests(&world).is_empty());
            assert_eq!(world.command(Pause).unwrap().state, "paused");
            assert!(requests(&world).is_empty());
        }
        let world = World::new();
        let place = world.root.join("local").join(name);
        symlink(world.root.join("local/runtime.json"), &place).unwrap();
        assert_eq!(world.command(Run).err(), Some(Error::Isolation));
        assert_eq!(world.command(Resume).unwrap().state, "running");
        assert!(requests(&world).is_empty());
        assert!(world.root.join("local/runtime.json").exists());
    }

    // What was read before it came is still published.
    let world = World::new();
    let ended = world.run(&mut || {
        if world.opened().len() == 1 {
            leave(&world, REQUEST, "{");
        }
        assert_eq!(world.turned.get(), 0);
        false
    });
    assert_eq!(ended.err(), Some(Error::Request));
    assert_eq!(
        (world.rooms(), world.opened()),
        (vec!["alpha".into()], vec!["A".into()])
    );
}

#[test]
fn live_pause_and_resume_drop_older_requests() {
    use RelayAction::*;
    for (action, older, state) in [(Pause, RESUME, "paused"), (Resume, PAUSE, "running")] {
        let world = World::new();
        leave(&world, REQUEST, older);
        leave(&world, TAKEN, older);
        assert_eq!(world.command(action).unwrap().state, state);
        assert!(requests(&world).is_empty());
        world.turns(1, |_| {}).unwrap();
        assert_eq!(world.status()["state"], state);
    }
}

/// A crash between two changes leaves the older setting or the new one, and
/// never goes back from the new one.
#[test]
fn live_pause_and_resume_survive_a_crash_with_an_older_request() {
    use RelayAction::*;
    for (action, wanted) in [(Pause, true), (Resume, false)] {
        for (older, setting) in [(PAUSE, true), (RESUME, false)] {
            for name in [REQUEST, TAKEN] {
                let case = format!("{action:?} {older} {name}");
                let world = World::new();
                leave(&world, name, older);
                let copies = tempfile::tempdir().unwrap();
                let all = copies.path().canonicalize().unwrap();
                let taken = Rc::new(Cell::new(0));
                let (root, count, to) = (world.root.clone(), taken.clone(), all.clone());
                CHANGED.set(Some(Box::new(move |_| {
                    let mut copy = Command::new("cp");
                    let to = to.join(count.get().to_string());
                    let copied = copy.arg("-Rp").arg(&root).arg(to).status();
                    assert!(copied.unwrap().success());
                    count.set(count.get() + 1);
                })));
                let health = world.command(action);
                CHANGED.set(None);
                assert_eq!(health.unwrap().paused, wanted, "{case}");
                assert!(requests(&world).is_empty(), "{case}");
                let after: Vec<_> = (0..taken.get())
                    .map(|copy| {
                        // The root is bound to its directories, so they stay.
                        for dir in ["local", "bus"].map(|name| world.root.join(name)) {
                            let old = dir.with_extension("old");
                            fs::create_dir(&old).unwrap();
                            for entry in fs::read_dir(&dir).unwrap() {
                                let entry = entry.unwrap();
                                fs::rename(entry.path(), old.join(entry.file_name())).unwrap();
                            }
                            fs::remove_dir_all(old).unwrap();
                        }
                        let mut back = Command::new("cp");
                        let from = all.join(copy.to_string()).join(".");
                        let copied = back.arg("-Rp").arg(from).arg(&world.root).status();
                        assert!(copied.unwrap().success());
                        world.command(Once).unwrap().paused
                    })
                    .collect();
                assert_eq!(after.last(), Some(&wanted), "{case}");
                let new = after.iter().position(|paused| *paused == wanted).unwrap();
                let (old, new) = after.split_at(new);
                assert!(
                    old.iter().all(|paused| *paused == setting),
                    "{case} {after:?}"
                );
                assert!(
                    new.iter().all(|paused| *paused == wanted),
                    "{case} {after:?}"
                );
            }
        }
    }
}

/// The choice waits already, so nobody may say that nothing changed.
#[test]
fn live_pause_and_resume_that_still_wait_are_not_called_failed() {
    use RelayAction::*;
    for (action, older) in [(Pause, RESUME), (Resume, PAUSE)] {
        let world = World::new();
        leave(&world, REQUEST, older);
        let [new, taken] = [REQUEST, TAKEN].map(|name| world.root.join("local").join(name));
        // The older one is gone when it is to be dropped, which then fails.
        CHANGED.set(Some(Box::new(move |_| {
            if new.exists() && taken.exists() {
                fs::remove_file(&taken).unwrap();
            }
        })));
        let result = world.command(action);
        CHANGED.set(None);
        assert_eq!(result.err(), Some(Error::PauseUnconfirmed), "{action:?}");
        assert_eq!(requests(&world), [REQUEST]);
        assert_eq!(world.command(Once).unwrap().paused, action == Pause);
    }
}

#[test]
fn live_requests_are_dropped_with_the_newest_last() {
    let world = World::new();
    let dir = File::open(world.root.join("local")).unwrap();
    leave(&world, TAKEN, PAUSE);
    leave(&world, REQUEST, RESUME);
    let order = Rc::new(std::cell::RefCell::new(Vec::new()));
    let seen = order.clone();
    CHANGED.set(Some(Box::new(move |name| {
        seen.borrow_mut().push(name.to_owned());
    })));
    crate::cycle::forget(&dir).unwrap();
    CHANGED.set(None);
    assert_eq!(*order.borrow(), [TAKEN, REQUEST]);
}

#[test]
fn live_stop_before_the_first_turn_answers_like_status() {
    let world = World::new();
    let health = world.run(&mut || true).unwrap();
    let status = world.command(RelayAction::Status).unwrap();
    assert_eq!(health.state, "running");
    assert_eq!(
        serde_json::to_value(health).unwrap(),
        serde_json::to_value(status).unwrap()
    );
}

#[test]
fn live_pause_and_resume_work_one_at_a_time() {
    use RelayAction::*;
    for (first, second, state) in [(Pause, Resume, "paused"), (Resume, Pause, "running")] {
        let world = World::new();
        world.cycle().unwrap();
        let files = || {
            let names = fs::read_dir(world.root.join("local")).unwrap();
            let mut names: Vec<_> = names.map(|e| e.unwrap().file_name()).collect();
            names.sort();
            names
        };
        let before = files();
        // The other one comes when the first holds the root already.
        let root = world.root.clone();
        let refused = Rc::new(Cell::new(0));
        let count = refused.clone();
        WATCH.set(Some(Box::new(move |name| {
            if name == "progress.json" {
                let mut other = Collector::new(
                    || -> Result<u64> { panic!("clock") },
                    |_: &Pin, _: Stop| -> Result<Option<helper::Cycle>> { panic!("helper") },
                    |_| {},
                );
                let answer = other.command(&root, second, &mut || false);
                assert_eq!(answer.err(), Some(Error::Busy));
                count.set(count.get() + 1);
            }
        })));
        let health = world.command(first);
        WATCH.set(None);
        assert_eq!(health.unwrap().state, state);
        assert!(refused.get() > 0);
        assert_eq!(files(), before);
        // The same holds while a request is left for a loop.
        let owner = Session::acquire_after(&world.root, |_| Ok(())).unwrap();
        let other = Lock::acquire(Opened::at(&world.root).unwrap().root).unwrap();
        assert_eq!(world.request(second).err(), Some(Error::Busy));
        assert_eq!(files(), before);
        drop(other);
        assert!(world.request(second).unwrap().is_none());
        assert_eq!(requests(&world), [REQUEST]);
        drop(owner);
    }
}

#[test]
fn live_request_that_may_not_last_is_not_confirmed() {
    let world = World::new();
    let dir = File::open(world.root.join("local")).unwrap();
    let fails = |_: &File| Err(io::Error::other("synthetic"));
    assert_eq!(ask(&dir, true, fails), Err(Error::PauseUnconfirmed));
    // The holder can apply it all the same.
    assert_eq!(request(&dir, REQUEST), Ok(Some(true)));
}

#[test]
fn live_request_during_a_heartbeat_keeps_the_next_room_closed() {
    let mut world = World::new();
    world.step = 1000;
    let health = paused_at(&world, "relay.json", |calls| {
        calls.last().is_some_and(|call| call.starts_with("close|"))
    });
    assert!(health.unwrap().schedule_due);
    assert_eq!(
        (world.opened(), world.rooms()),
        (vec!["A".into()], vec!["alpha".into()])
    );
}

#[test]
fn live_request_during_the_first_save_starts_no_helper() {
    let world = World::new();
    let health = paused_at(&world, "progress.json", |_| true);
    let health = health.unwrap();
    assert!(health.schedule_due && !health.ready);
    assert!(world.fake.calls().is_empty() && world.rooms().is_empty());
    assert_eq!(world.state()["pending"], Value::Null);
    fs::remove_file(world.root.join("local").join(REQUEST)).unwrap();
    assert!(world.cycle().unwrap().ready);
    assert_eq!(world.rooms(), ["alpha", "beta", "gamma"]);
}

/// A signal or a request during a call of the helper lets no other one begin,
/// and what that call answers is no reason to block.
#[test]
fn live_stop_during_a_helper_start_ends_it() {
    let failed = tagged("[UNKNOWN]");
    for restart in [false, true] {
        for asked in [true, false] {
            for (last, answer) in [
                ("check", None),
                ("check", Some(&failed)),
                ("status", Some(&failed)),
            ] {
                let case = format!("{restart} {asked} {last} {answer:?}");
                let world = World::new();
                if restart {
                    world.script("open", 0, &tagged("[NOT_FRONTMOST]"));
                }
                let begun = |calls: &[String]| calls.iter().filter(|call| *call == last).count();
                let nth = 1 + usize::from(restart);
                if let Some(answer) = answer {
                    // Only the start that is asked to end fails.
                    let script = format!(
                        "if [ \"$(grep -cx {last} \"$dir/calls\")\" -ge {nth} ]; then\n{answer}\nfi"
                    );
                    fs::write(world.fake.root.join(last), script).unwrap();
                }
                let stop = || {
                    let now = begun(&world.fake.calls()) == nth;
                    if now && !asked {
                        leave(&world, REQUEST, PAUSE);
                    }
                    now && asked
                };
                let health = world.stopping(&stop).unwrap();
                assert!(health.schedule_due && health.cycles == 0, "{case}");
                let calls = world.fake.calls();
                assert_eq!(calls.last().map(String::as_str), Some(last), "{case}");
                assert_eq!(begun(&calls), nth, "{case}");
                let state = world.state();
                assert_eq!(state["blocked"], Value::Null, "{case}");
                assert_eq!(state["claims"]["blocks"], 0, "{case}");
                assert_eq!(state["failures"], Value::Null, "{case}");
            }
        }
    }
}

#[test]
fn live_once_applies_a_request_when_it_cannot_publish() {
    let twin = World::new();
    twin.cycle().unwrap();
    let (first, _) = tree(&twin.root.join("bus/messages")).remove(0);
    let first = first.strip_prefix(&twin.root).unwrap();
    // Something else has the place of the first message.
    let once = |link: bool| {
        let world = World::new();
        let path = world.root.join(first);
        let mut asked = false;
        let ended = world
            .reader(&|| {})
            .command(&world.root, RelayAction::Once, &mut || {
                if closed(&world) == 1 && !asked {
                    asked = true;
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    if link {
                        symlink("other.json", &path).unwrap();
                    } else {
                        fs::write(&path, "{}").unwrap();
                    }
                    leave(&world, REQUEST, PAUSE);
                }
                false
            });
        let state = world.state();
        assert_eq!(state["pending"]["cut"], true);
        (ended.err(), state["claims"]["paused"] == true, world, path)
    };
    let (error, paused, world, path) = once(false);
    assert_eq!((error, paused), (Some(Error::UnreadableMessage), true));
    assert!(requests(&world).is_empty());
    // Nothing that was read is lost.
    fs::remove_file(&path).unwrap();
    world.command(RelayAction::Once).unwrap();
    assert_eq!(world.rooms(), ["alpha"]);

    // Nothing more is saved in a damaged root, so the request still waits.
    let (error, paused, world, _) = once(true);
    assert_eq!((error, paused), (Some(Error::Isolation), false));
    assert_eq!(requests(&world).len(), 1);
}

#[test]
fn live_request_is_applied_in_the_turn_that_cannot_publish() {
    let world = World::new();
    let twin = World::new();
    twin.cycle().unwrap();
    // Another file has the place of the first message.
    let (path, _) = tree(&twin.root.join("bus/messages")).remove(0);
    let path = world.root.join(path.strip_prefix(&twin.root).unwrap());
    let mut asked = false;
    let ended = world.run(&mut || {
        if closed(&world) == 1 && !asked {
            asked = true;
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "{}").unwrap();
            leave(&world, REQUEST, PAUSE);
        }
        world.turned.get() == 1
    });
    ended.unwrap();
    assert!(requests(&world).is_empty());
    assert_eq!(world.status()["state"], "paused");
    assert_eq!(world.status()["blocked"], "unreadable_message");
    let state = world.state();
    assert_eq!(state["claims"]["paused"], true);
    assert_eq!(state["pending"]["cut"], true);
    // Nothing that was read is lost.
    fs::remove_file(&path).unwrap();
    world.command(RelayAction::Resume).unwrap();
    world.cycle().unwrap();
    assert_eq!(world.rooms(), ["alpha"]);
}

/// Only this feature brings the signals.
#[cfg(feature = "live")]
mod process {
    use super::*;

    /// The loop on the root that the parent names, over its fake helper.
    fn run(root: &Path) -> Result<Option<Health>> {
        let start = |pin: &Pin, ended: Stop| {
            let fake = Fake::at(env::var_os(CHILD[1]).unwrap().into());
            assert_eq!(pin.path, fake.pin().path);
            Fake::begin(pin, ended)
        };
        until_signal(root, RelayAction::Run, || Ok(START), start)
    }

    /// A run that another holder of the root refuses.
    fn refused(root: &Path) {
        let _held = Session::held(root).unwrap();
        assert_eq!(run(root).err(), Some(Error::Busy));
    }

    #[test]
    #[ignore = "the process that the next tests send signals to"]
    fn live_loop_to_signal() {
        let Some(root) = env::var_os(CHILD[0]).map(PathBuf::from) else {
            return;
        };
        // What an earlier run of the process left changes nothing.
        refused(&root);
        assert!(run(&root).unwrap().is_some());
        // The signal asked the process, so a later run ends at once.
        assert!(run(&root).unwrap().is_some());
    }

    #[test]
    #[ignore = "the process that signals itself while no run is active"]
    fn live_no_loop_to_signal() {
        let Some(root) = env::var_os(CHILD[0]).map(PathBuf::from) else {
            return;
        };
        if root.join("local").join(REQUEST).exists() {
            assert_eq!(run(&root).err(), Some(Error::Request));
        } else {
            refused(&root);
        }
        signalled();
    }

    #[test]
    #[ignore = "the process that signals itself before a run listens"]
    fn live_handlers_alone_to_signal() {
        if env::var_os(CHILD[0]).is_some() {
            assert!(SIGNALS.is_ok());
            signalled();
        }
    }

    fn signalled() {
        let me = std::process::id().to_string();
        let sent = Command::new("/bin/kill").arg(me).status();
        assert!(sent.unwrap().success());
        std::thread::sleep(Duration::from_secs(1));
    }

    fn looping(world: &World) -> std::process::Child {
        child(world, "live_loop_to_signal")
    }

    fn child(world: &World, test: &str) -> std::process::Child {
        Command::new(env::current_exe().unwrap())
            .args(["--ignored", test])
            .envs(CHILD.into_iter().zip([&world.root, &world.fake.root]))
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    }

    /// Far less than the time between two turns.
    fn end(mut child: std::process::Child) -> std::process::ExitStatus {
        let end = Instant::now() + TURN / 2;
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return status;
            }
            if Instant::now() > end {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("it goes on");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn live_process_ends_after_the_open_room_when_it_is_signalled() {
        for signal in ["TERM", "INT", "QUIT"] {
            let world = World::new();
            world.script("read", 1, &format!("kill -{signal} \"$PPID\"; sleep 0.2"));
            assert!(end(looping(&world)).success(), "{signal}");
            assert_eq!(
                (world.opened(), closed(&world)),
                (vec!["A".into(), "B".into()], 2)
            );
            assert_eq!(world.rooms(), ["alpha", "beta"], "{signal}");
            assert_eq!(world.status()["schedule_due"], true);
            world.unscript();
            let health = world.cycle().unwrap();
            assert_eq!((health.cycles, health.messages), (2, 3), "{signal}");
        }

        // One that comes while the loop sleeps does not wait for the next turn.
        let world = World::new();
        let child = looping(&world);
        let status = world.root.join("bus/status/relay.json");
        let done = || {
            let status = fs::read(&status).unwrap_or_default();
            let status: Value = serde_json::from_slice(&status).unwrap_or_default();
            status["kakao"]["ready"] == true
        };
        let limit = Instant::now() + TURN / 2;
        while !done() && Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(20));
        }
        let sent = Command::new("/bin/kill")
            .arg(child.id().to_string())
            .status();
        assert!(sent.unwrap().success() && end(child).success());
        assert_eq!(world.rooms(), ["alpha", "beta", "gamma"]);
    }

    /// Neither a run that was refused nor one that failed keeps the first
    /// signal from ending the process.
    #[test]
    fn live_process_without_a_run_ends_at_the_first_signal() {
        for request in [None, Some("{")] {
            let world = World::new();
            if let Some(request) = request {
                leave(&world, REQUEST, request);
            }
            let status = end(child(&world, "live_no_loop_to_signal"));
            assert_eq!(status.signal(), Some(15), "{request:?} {status}");
        }
        let status = end(child(&World::new(), "live_handlers_alone_to_signal"));
        assert_eq!(status.signal(), Some(15), "{status}");
    }

    #[test]
    fn live_process_ends_at_once_on_a_second_signal() {
        let world = World::new();
        // A window that was left open is taken over by the next call for its room.
        world.script(
            "open",
            1,
            r#"[ -f "$dir/left" ] || printf %s "$n" > "$dir/left"
            result="{\"window_id\":$(cat "$dir/left")}""#,
        );
        world.script(
            "close",
            1,
            r#"[ "$window" = "$(cat "$dir/left")" ] && rm "$dir/left""#,
        );
        world.script(
            "read",
            1,
            &once(r#"kill -INT "$PPID"; sleep 0.2; kill -TERM "$PPID"; sleep 0.2"#),
        );
        assert_eq!(end(looping(&world)).signal(), Some(15));
        assert!(world.fake.root.join("left").exists() && closed(&world) == 1);
        assert_eq!(world.state()["pending"], Value::Null);
        assert!(world.messages().is_empty());

        world.forget_calls();
        let health = world.cycle().unwrap();
        assert_eq!((health.cycles, health.messages), (1, 3));
        assert!(!world.fake.root.join("left").exists() && closed(&world) == 3);
    }
}
