//! The rehearsal with the bound manager and a service tool made of one file.
use super::*;
use std::{
    cell::{Cell, RefCell},
    ffi::OsStr,
    fs,
    os::unix::fs::symlink,
};

type Subject = BoundManager<FakeTool>;
const FILE: &str = "it is no part of a binding, which is read once and has no such field";
const RESPAWN: &str = "the tool cannot tell a policy, only that a program outlived its service";
const CANNOT: [(&str, &str); 6] = [
    ("respawn", RESPAWN),
    ("services.json/legacy/respawn", RESPAWN),
    ("services.json/achan/respawn", RESPAWN),
    ("services.json/achan/program", FILE),
    ("services.json/legacy/sha256", FILE),
    (
        "running copy of Achan",
        "achan has no send state besides its switch, which is off here",
    ),
];

#[allow(clippy::duplicate_mod)] // Every case runs once for each manager.
#[path = "rollback.rs"]
mod cases;
use cases::{Rehearsal, get, set, tree};

const NAMES: [&str; 2] = ["synthetic.legacy", "synthetic.achan"];

/// How one call fails, and whether the tool has acted by then.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fault {
    Before,
    After,
    /// An exit code that means neither done nor unknown.
    Code(i32),
}

/// Keeps the services in the same file as FakeManager and takes only the
/// exact arguments for the two bound services.
struct FakeTool {
    uid: u32,
    programs: PathBuf,
    relay: RefCell<FakeManager>,
    calls: Cell<usize>,
    /// The arguments of every call but a look.
    changes: RefCell<Vec<Vec<PathBuf>>>,
    fault: Cell<Option<(usize, Fault)>>,
    /// Programs that ignore the removal of their service.
    stubborn: Cell<bool>,
    /// The system cannot name one program's executable.
    nameless: Cell<Option<&'static str>>,
}

impl FakeTool {
    fn open(root: &Path) -> Result<Self> {
        Ok(Self {
            uid: 501,
            programs: root.join("programs"),
            relay: RefCell::new(FakeManager::open(root)?),
            calls: Cell::new(0),
            changes: RefCell::default(),
            fault: Cell::new(None),
            stubborn: Cell::new(false),
            nameless: Cell::new(None),
        })
    }

    fn act(&self, args: &[&OsStr]) -> Result<i32> {
        let args: Vec<_> = args.iter().map(|arg| arg.to_str().unwrap()).collect();
        let mut relay = self.relay.borrow_mut();
        let mut services = Services::load(&relay.root)?;
        let roles = [Role::Legacy, Role::Achan];
        let names = ["legacy", "achan"];
        let role = (0..2).find(|n| {
            let definition = self.programs.join(format!("{}.definition", names[*n]));
            match args[..] {
                ["bootstrap", "gui/501", file] => Path::new(file) == definition,
                ["print" | "disable" | "enable" | "bootout", target] => {
                    target == format!("gui/501/{}", NAMES[*n])
                }
                _ => false,
            }
        });
        let role = roles[role.unwrap_or_else(|| panic!("unbound action {args:?}"))];
        let service = services.role(role);
        match args[0] {
            "print" => return Ok(if service.loaded { 0 } else { UNKNOWN }),
            "disable" => drop(service.extra.insert("disabled".into(), json!(true))),
            "enable" => drop(service.extra.remove("disabled")),
            "bootout" if !service.loaded => return Ok(3),
            "bootout" => {
                service.loaded = false;
                if !self.stubborn.get() {
                    service.running = false;
                    service.driver_active = false;
                    service.sending = false;
                }
            }
            _ if service.loaded || service.extra.contains_key("disabled") => return Ok(5),
            _ => {
                service.loaded = true;
                service.running = true;
                service.driver_active = true;
                // The old relay reads its own setting when it starts.
                service.sending = role == Role::Legacy && relay.root.sending()?;
                let started = service.extra.get("started").and_then(Value::as_u64);
                let next = json!(started.unwrap_or(1) + 1);
                service.extra.insert("started".into(), next);
            }
        }
        relay.root.store(SERVICES, &services)?;
        if args[0] == "bootstrap" {
            relay.poll()?;
        }
        Ok(0)
    }

    fn failing(&self, args: &[&OsStr]) -> Result<i32> {
        let call = self.calls.get();
        self.calls.set(call + 1);
        if args[0] != "print" {
            let change = args.iter().map(PathBuf::from).collect();
            self.changes.borrow_mut().push(change);
        }
        let fault = self.fault.get().filter(|(at, _)| *at == call);
        match fault {
            Some((_, Fault::Before)) => Err(Error::Service),
            Some((_, Fault::After)) => self.act(args).and(Err(Error::Service)),
            Some((_, Fault::Code(code))) => Ok(code),
            None => self.act(args),
        }
    }
}

impl Machine for FakeTool {
    fn uid(&self) -> u32 {
        self.uid
    }

    fn tool(&self, args: &[&OsStr]) -> Result<i32> {
        self.failing(args)
    }

    fn processes(&self) -> Result<Vec<Process>> {
        let mut services = Services::load(&self.relay.borrow().root)?;
        let mut found = vec![Process {
            pid: 1,
            start: 1,
            path: None,
            name: "other".into(),
        }];
        for (n, role) in [Role::Legacy, Role::Achan].into_iter().enumerate() {
            let service = services.role(role);
            let start = service.extra.get("started").and_then(Value::as_u64);
            let running = [service.running, service.driver_active];
            for (m, name) in [["legacy", "legacy.driver"], ["achan", "achan.driver"]][n]
                .into_iter()
                .enumerate()
            {
                if running[m] {
                    found.push(Process {
                        pid: (100 * (n + 1) + m) as i32,
                        start: start.unwrap_or(1),
                        path: (self.nameless.get() != Some(name)).then(|| self.programs.join(name)),
                        name: name.into(),
                    });
                }
            }
        }
        Ok(found)
    }

    fn wait(&self, looks: u32) -> bool {
        looks < 3
    }
}

impl Subject {
    fn sends(&self) -> usize {
        self.machine.relay.borrow().sends()
    }

    fn poll(&self) -> Result<()> {
        self.machine.relay.borrow_mut().poll()
    }
}

/// What the operator verified, before any test changes a file.
fn verified(root: &Path) -> Value {
    let bound = |name: &str, service: &str| {
        let file = |suffix: &str| {
            let path = root.join("programs").join(format!("{name}{suffix}"));
            (path, sha(format!("synthetic {name}{suffix}\n").as_bytes()))
        };
        let [program, definition, driver] = ["", ".definition", ".driver"].map(file);
        json!({"service":service,"definition":definition.0,"definition_sha256":definition.1,
            "program":program.0,"program_sha256":program.1,
            "driver":driver.0,"driver_sha256":driver.1})
    };
    json!({"schema":BINDING,"legacy":bound("legacy", NAMES[0]),"achan":bound("achan", NAMES[1])})
}

fn manage(root: &Path) -> Result<Subject> {
    let tool = FakeTool::open(root)?;
    let binding = root.join("programs/binding.json");
    if !binding.exists() {
        for name in [
            "legacy.definition",
            "legacy.driver",
            "achan.definition",
            "achan.driver",
        ] {
            fs::write(
                root.join("programs").join(name),
                format!("synthetic {name}\n"),
            )
            .unwrap();
        }
        fs::write(&binding, verified(root).to_string()).unwrap();
    }
    BoundManager::open(root, &binding, tool)
}

const FILES: [&str; 6] = [
    "legacy",
    "legacy.definition",
    "legacy.driver",
    "achan",
    "achan.definition",
    "achan.driver",
];

#[test]
fn service_binding_names_two_services_and_six_exact_files() {
    let r = Rehearsal::new();
    let good = verified(&r.root);
    let path = r.path("other.json");
    let open = |uid| {
        let mut tool = FakeTool::open(&r.root).unwrap();
        tool.uid = uid;
        BoundManager::open(&r.root, &path, tool).err()
    };
    assert_eq!(open(501), Some(Error::ServiceBinding), "missing");
    set(&path, &good);
    assert_eq!(open(501), None);
    assert_eq!(open(0), Some(Error::ServiceBinding), "root");
    for (pointer, value) in [
        ("/schema", json!("achan-service-binding/v2")),
        ("/future", json!(1)),
        ("/legacy/future", json!(1)),
        ("/legacy/service", json!("")),
        ("/legacy/service", json!("-w")),
        ("/legacy/service", json!("../synthetic.legacy")),
        ("/legacy/service", json!("synthetic legacy")),
        ("/legacy/service", json!("synthetic.가")),
        ("/legacy/service", json!(NAMES[1])),
        ("/legacy/program", json!("programs/legacy")),
        ("/legacy/program", good["achan"]["program"].clone()),
        ("/legacy/driver", good["legacy"]["program"].clone()),
        ("/achan/driver_sha256", json!("0")),
        ("/achan/driver_sha256", json!("G".repeat(64))),
        ("/achan/definition_sha256", Value::Null),
    ] {
        set(&path, &good);
        r.edit("other.json", pointer, value);
        assert_eq!(open(501), Some(Error::ServiceBinding), "{pointer}");
    }
}

#[test]
fn service_refuses_every_changed_linked_or_missing_file() {
    for name in FILES {
        let changes: [fn(&Path); 3] = [
            |path| fs::write(path, "changed\n").unwrap(),
            |path| fs::remove_file(path).unwrap(),
            |path| {
                let real = path.with_extension("moved");
                fs::rename(path, &real).unwrap();
                symlink(real, path).unwrap();
            },
        ];
        for (n, change) in changes.into_iter().enumerate() {
            let mut r = Rehearsal::new();
            change(&r.path("programs").join(name));
            r.blocked("untrusted_program");
            let before = tree(&r.root);
            let refused = takeover(&r.root, &mut r.manager).err();
            assert_eq!(refused, Some(Error::Blocked), "{name} {n}");
            assert_eq!(tree(&r.root), before, "{name} {n}");
            assert!(r.manager.machine.changes.borrow().is_empty());
        }
    }
    // One that cannot be read is an error and not a verdict.
    use std::os::unix::fs::PermissionsExt;
    let r = Rehearsal::new();
    let program = r.path("programs/legacy");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o000)).unwrap();
    assert!(r.manager.status(Role::Legacy).is_err());
}

#[test]
fn service_fact_that_cannot_be_read_is_an_error() {
    let r = Rehearsal::new();
    for fault in [
        Fault::Before,
        Fault::After,
        Fault::Code(1),
        Fault::Code(112),
    ] {
        let machine = &r.manager.machine;
        machine.fault.set(Some((machine.calls.get(), fault)));
        let found = r.manager.status(Role::Legacy).err();
        assert_eq!(found, Some(Error::Service), "{fault:?}");
    }
    for name in ["legacy", "legacy.driver"] {
        r.manager.machine.nameless.set(Some(name));
        let found = r.manager.status(Role::Legacy).err();
        assert_eq!(found, Some(Error::Service), "{name}");
    }
}

#[test]
fn service_never_starts_beside_a_program_that_does_not_end() {
    let mut r = Rehearsal::new();
    r.manager.machine.stubborn.set(true);
    assert!(takeover(&r.root, &mut r.manager).is_err());
    let found = r.manager.status(Role::Legacy).unwrap();
    assert!(!found.loaded && found.running && found.always_respawns);
    assert!(!r.manager.status(Role::Achan).unwrap().loaded);
    let started = |change: &Vec<PathBuf>| change[0] == Path::new("bootstrap");
    assert!(!r.manager.machine.changes.borrow().iter().any(started));
}

type Step = fn(&mut Rehearsal) -> Result<()>;
const TAKE: Step = |r| takeover(&r.root, &mut r.manager).map(drop);
const COLLECT: Step = |r| collect(&r.root, &mut r.manager).map(drop);
const ROLL: Step = |r| rollback(&r.root, &mut r.manager).map(drop);

/// Every call to the tool is lost once, before and after it acted. The same
/// command, or a rollback from a hold, then completes.
fn lose_every_call(before: &[Step], step: Step) {
    for fault in [Fault::Before, Fault::After, Fault::Code(5)] {
        for call in 0.. {
            let mut r = Rehearsal::new();
            for step in before {
                step(&mut r).unwrap();
            }
            let machine = &r.manager.machine;
            let at = machine.calls.get() + call;
            machine.fault.set(Some((at, fault)));
            let result = step(&mut r);
            let machine = &r.manager.machine;
            if machine.calls.get() <= at {
                assert!(call > 0, "no call was lost");
                break;
            }
            machine.fault.set(None);
            let case = format!("{fault:?} {call} {result:?}");
            r.one_writer();
            r.request("late");
            if !before.is_empty() {
                r.manager.poll().unwrap();
                assert_eq!(r.manager.sends(), 0, "{case}");
            }
            let phase = r.preview().phase;
            if result.is_err() && phase != Phase::Held {
                step(&mut r).unwrap_or_else(|error| panic!("{case} {phase:?} {error:?}"));
                r.one_writer();
            }
            if r.preview().phase != Phase::RolledBack {
                ROLL(&mut r).unwrap_or_else(|error| panic!("{case} {phase:?} {error:?}"));
            }
            r.manager.poll().unwrap();
            assert_eq!(r.preview().phase, Phase::RolledBack, "{case}");
            assert!(r.manager.status(Role::Legacy).unwrap().running, "{case}");
            r.one_writer();
            r.sending_off();
            assert_eq!(r.manager.sends(), 0, "{case}");
        }
    }
}

#[test]
fn service_takeover_survives_the_loss_of_any_call() {
    lose_every_call(&[], TAKE);
}

#[test]
fn service_collection_survives_the_loss_of_any_call() {
    lose_every_call(&[TAKE], COLLECT);
}

#[test]
fn service_rollback_survives_the_loss_of_any_call() {
    lose_every_call(&[TAKE, COLLECT], ROLL);
}

#[test]
fn service_counts_an_old_relay_that_came_back_by_itself_as_sending() {
    let mut r = Rehearsal::new();
    TAKE(&mut r).unwrap();
    ROLL(&mut r).unwrap();
    assert!(!r.manager.status(Role::Legacy).unwrap().sending);
    let started = get(&r.path(SERVICES))["legacy"]["started"].as_u64();
    r.edit(SERVICES, "/legacy/started", json!(started.unwrap() + 1));
    assert!(r.manager.status(Role::Legacy).unwrap().sending);
    r.blocked("sending_on");
    // The rollback starts it once more, with sending off.
    ROLL(&mut r).unwrap();
    assert!(!r.manager.status(Role::Legacy).unwrap().sending);
}

#[test]
fn service_plan_is_every_change_that_follows() {
    let mut r = Rehearsal::new();
    let mut follows = |step: Step, start, skipped: &[usize]| {
        r.manager.machine.changes.borrow_mut().clear();
        let mut plan = r.manager.plan(start);
        let _ = step(&mut r);
        // A service that is not loaded is not removed.
        for skipped in skipped {
            plan.remove(*skipped);
        }
        assert_eq!(*r.manager.machine.changes.borrow(), plan);
    };
    follows(TAKE, Some(Role::Achan), &[1]);
    follows(ROLL, Some(Role::Legacy), &[3]);

    let mut r = Rehearsal::new();
    TAKE(&mut r).unwrap();
    r.manager.machine.changes.borrow_mut().clear();
    COLLECT(&mut r).unwrap();
    assert!(r.manager.machine.changes.borrow().is_empty());
    r.edit(SERVICES, "/legacy/loaded", json!(true));
    assert!(COLLECT(&mut r).is_err());
    assert_eq!(*r.manager.machine.changes.borrow(), r.manager.plan(None));
}

/// The tool's name is in no source file, so that no code here can reach it.
#[test]
fn service_tool_is_named_nowhere_in_the_source() {
    fn scan(dir: &Path, name: &str, seen: &mut usize) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                scan(&path, name, seen);
            } else if path.extension().is_some_and(|kind| kind == "rs") {
                *seen += 1;
                let text = fs::read_to_string(&path).unwrap();
                // This one lists the names that a package may not call.
                let allowed = path.ends_with("tests/cli/rollback.rs");
                assert!(allowed || !text.contains(name), "{}", path.display());
            }
        }
    }
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut seen = 0;
    for dir in ["crates", "tests"] {
        scan(&workspace.join(dir), &["launch", "ctl"].concat(), &mut seen);
    }
    assert!(seen > 20);
}
