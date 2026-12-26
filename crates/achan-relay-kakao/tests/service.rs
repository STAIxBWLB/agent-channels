//! The rehearsal with the bound manager and a service tool made of one file.
use super::{
    service::{DEFINITION, LIMIT, WAIT},
    *,
};
use std::{
    cell::{Cell, RefCell},
    ffi::OsStr,
    fs,
    os::unix::fs::symlink,
    time::Duration,
};

type Subject = BoundManager<FakeTool>;
const FILE: &str = "it is no part of a binding, which is read once and has no such field";
const RESPAWN: &str = "the tool cannot tell a policy, only that a program outlived its service";
const CANNOT: [(&str, &str); 7] = [
    ("respawn", RESPAWN),
    ("services.json/legacy/respawn", RESPAWN),
    ("services.json/achan/respawn", RESPAWN),
    ("services.json/achan/program", FILE),
    ("services.json/legacy/sha256", FILE),
    (
        "running copy of Achan",
        "achan has no send state besides its switch, which is off here",
    ),
    (
        "damaged setting beside a relay that cannot send",
        "only a setting that is readable and off shows that it cannot",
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
    /// A service is loaded, but its start conditions keep the program out.
    idle: Cell<bool>,
    /// What every removal answers, although it has done its work.
    removal: Cell<Option<i32>>,
    /// The system cannot name one program's executable.
    nameless: Cell<Option<&'static str>>,
    clock: Cell<Duration>,
    /// How long every call of the tool takes.
    slow: Cell<Duration>,
    /// How long every look at the process table takes.
    scan: Cell<Duration>,
    /// How long after its removal a service's processes end, and when that is.
    late: Cell<Option<Duration>>,
    ends: Cell<Option<Duration>>,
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
            idle: Cell::new(false),
            removal: Cell::new(None),
            nameless: Cell::new(None),
            clock: Cell::default(),
            slow: Cell::default(),
            scan: Cell::default(),
            late: Cell::new(None),
            ends: Cell::new(None),
        })
    }

    fn act(&self, args: &[&OsStr]) -> Result<i32> {
        let args: Vec<_> = args.iter().map(|arg| arg.to_str().unwrap()).collect();
        let mut relay = self.relay.borrow_mut();
        let mut services = Services::load(&relay.root)?;
        self.end(&mut services);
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
            "print" => return Ok(if service.loaded { 0 } else { 113 }),
            "disable" => drop(service.extra.insert("disabled".into(), json!(true))),
            "enable" => drop(service.extra.remove("disabled")),
            "bootout" if !service.loaded => return Ok(3),
            "bootout" => {
                service.loaded = false;
                let late = self.late.get().map(|late| self.clock.get() + late);
                self.ends.set(late);
                if !self.stubborn.get() && late.is_none() {
                    service.running = false;
                    service.driver_active = false;
                    service.sending = false;
                }
            }
            _ if service.loaded || service.extra.contains_key("disabled") => return Ok(5),
            _ => {
                service.loaded = true;
                if self.idle.get() {
                    relay.root.store(SERVICES, &services)?;
                    return Ok(0);
                }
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

    fn end(&self, services: &mut Services) {
        if self.ends.get().is_none_or(|at| self.clock.get() < at) {
            return;
        }
        for role in [Role::Legacy, Role::Achan] {
            let service = services.role(role);
            if !service.loaded {
                service.running = false;
                service.driver_active = false;
                service.sending = false;
            }
        }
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
            None => match self.removal.get() {
                Some(code) if args[0] == "bootout" => self.act(args).and(Ok(code)),
                _ => self.act(args),
            },
        }
    }
}

impl Machine for FakeTool {
    fn uid(&self) -> u32 {
        self.uid
    }

    fn tool(&self, args: &[&OsStr], limit: Duration) -> Result<i32> {
        let slow = self.slow.get();
        self.clock.set(self.clock.get() + slow.min(limit));
        if slow > limit {
            return Err(Error::Service);
        }
        self.failing(args)
    }

    fn processes(&self) -> Result<Vec<Process>> {
        self.clock.set(self.clock.get() + self.scan.get());
        let mut services = Services::load(&self.relay.borrow().root)?;
        self.end(&mut services);
        let mut found = vec![Process {
            pid: 1,
            start: 1,
            path: None,
            name: b"other".into(),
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

    fn now(&self) -> Duration {
        self.clock.get()
    }

    fn pause(&self) {
        // Long, so that a wait ends after a few looks.
        self.clock.set(self.clock.get() + Duration::from_secs(9));
    }
}

impl Subject {
    fn sends(&self) -> usize {
        self.machine.relay.borrow().sends()
    }

    fn poll(&mut self) -> Result<()> {
        self.machine.relay.borrow_mut().poll()
    }
}

fn definition(service: &str, program: &Path) -> String {
    let program = program.display();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Synthetic//DTD PLIST 1.0//EN" "http://example.invalid/plist.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>{service}</string>
<key>ProgramArguments</key><array><string>{program}</string><string>run</string></array>
<key>KeepAlive</key><true/>
</dict></plist>
"#
    )
}

/// What the operator verified, before any test changes a file.
fn verified(root: &Path) -> Value {
    let bound = |name: &str, service: &str| {
        let file = |suffix: &str| {
            let path = root.join("programs").join(format!("{name}{suffix}"));
            let text = match suffix {
                ".definition" => definition(service, &root.join("programs").join(name)),
                _ => format!("synthetic {name}{suffix}\n"),
            };
            (path, sha(text.as_bytes()))
        };
        let [program, definition, driver] = ["", ".definition", ".driver"].map(file);
        json!({"service":service,"definition":definition.0,"definition_sha256":definition.1,
            "program":program.0,"program_sha256":program.1,
            "driver":driver.0,"driver_sha256":driver.1})
    };
    json!({"schema":"achan-service-binding/v1","legacy":bound("legacy", NAMES[0]),"achan":bound("achan", NAMES[1])})
}

fn manage(root: &Path) -> Result<Subject> {
    let tool = FakeTool::open(root)?;
    let binding = root.join("programs/binding.json");
    if !binding.exists() {
        let programs = root.join("programs");
        for (name, service) in ["legacy", "achan"].into_iter().zip(NAMES) {
            let text = definition(service, &programs.join(name));
            fs::write(programs.join(format!("{name}.definition")), text).unwrap();
            let driver = format!("{name}.driver");
            fs::write(programs.join(&driver), format!("synthetic {driver}\n")).unwrap();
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

/// The verified digest alone is no proof of what a definition starts.
#[test]
fn service_definition_starts_exactly_the_bound_program() {
    let r = Rehearsal::new();
    let path = r.path("programs/achan.definition");
    let good = fs::read_to_string(&path).unwrap();
    let program = r.path("programs/achan").display().to_string();
    let first = format!("<string>{program}</string>");
    let with = |more: &str| good.replace("<key>KeepAlive", &format!("{more}<key>KeepAlive"));
    let trusted = |text: &[u8]| {
        fs::write(&path, text).unwrap();
        r.edit(
            "programs/binding.json",
            "/achan/definition_sha256",
            json!(sha(text)),
        );
        let manager = manage(&r.root).unwrap();
        manager.status(Role::Achan).unwrap().trusted
    };
    assert!(trusted(good.as_bytes()));
    assert!(trusted(
        with(&format!("<key>Program</key>{first}")).as_bytes()
    ));
    // The arguments behind the program, which may also stand beside its own key.
    for (more, fits) in [
        ("<string>run</string><string/><!-- note -->", true),
        ("<integer>1</integer>", false),
        ("<string>run</string><array/>", false),
    ] {
        let text = good.replace(&first, &format!("{first}{more}"));
        assert_ne!(text, good);
        assert_eq!(trusted(text.as_bytes()), fits, "{more}");
        let text = text.replace(
            "<key>KeepAlive",
            &format!("<key>Program</key>{first}<key>KeepAlive"),
        );
        assert_eq!(trusted(text.as_bytes()), fits, "{more}");
    }
    let odd = |value: &str| with(&format!("<key>Odd</key>{value}"));
    for value in [
        "<string/>",
        "<string>a &amp; b</string>",
        "<dict/>",
        "<array/>",
        "<false/>",
        "<integer>-1</integer>",
        "<integer>18446744073709551615</integer>",
        "<integer> +15</integer>",
        "<integer>\n\t15</integer>",
        "<real>1.5e3</real>",
        "<real> -.5</real>",
        "<date>2026-01-02T03:04:05Z</date>",
        "<data>\nAA EC\n</data>",
        "<data>AA==</data>",
        "<data>AAE=</data>",
        "<data>AAECAA= =</data>",
        "<true />",
        "<true></true>",
        "<dict><key>A</key><true/><key>B</key><true/></dict>",
        "<dict><key>CF$UID</key><string>1</string></dict>",
        "<dict><key>CF$UID</key><integer>1</integer><key>B</key><true/></dict>",
        "<!-- note --><true/>",
        "<!-- - --><true/>",
        "<dict>\n<key>A</key><array><!-- note --><dict><key/><true/></dict></array>\n</dict>",
    ] {
        assert!(trusted(odd(value).as_bytes()), "{value}");
    }
    // The system refuses most of these or reads something else than is written:
    // no byte, fewer bytes, an infinite number, the next minute, or the end of a
    // start inside an attribute.
    for value in [
        "<boolean>true</boolean>",
        "<True/>",
        "<x:true xmlns:x=\"synthetic\"/>",
        "<true>1</true>",
        "<string>a<b/></string>",
        "<integer/>",
        "<integer>x</integer>",
        "<integer>1.5</integer>",
        "<integer>15 </integer>",
        "<integer>+-1</integer>",
        "<integer>&#52;2</integer>",
        "<integer><![CDATA[42]]></integer>",
        "<real>x</real>",
        "<real>+NaN</real>",
        "<real>1.5 </real>",
        "<real>1e400</real>",
        "<real>-1e400</real>",
        "<date>2026-01-02</date>",
        "<date> 2026-01-02T03:04:05</date>",
        "<date>2026- 1-02T03:04:05Z</date>",
        "<date>2026-1-002T03:04:05Z</date>",
        "<date>2026-13-02T03:04:05Z</date>",
        "<date><![CDATA[2026-01-02T03:04:05Z]]></date>",
        "<data/>",
        "<data> </data>",
        "<date>2026-01-02T03:04:60Z</date>",
        "<data>A===</data>",
        "<data>AA</data>",
        "<data>AAA</data>",
        "<data>AA=</data>",
        "<data>AAEC=</data>",
        "<data>AA======</data>",
        "<data>AA=A</data>",
        "<data>é</data>",
        "<data><![CDATA[AAEC]]></data>",
        "<key>A</key>",
        "<true/>text",
        "<true/><!---->",
        "<true/><!--->",
        "<true/><!-->",
        "<string><![CDATA[a]]></string>",
        "<string>&#x41;</string>",
        "<string>\u{feff}a</string>",
        "<string>a</:string>",
        "<string>&#000000000000065;</string>",
        "<string a=\">\">a</string>",
        "<string xmlns:x=\">\">a</string>",
        "<array><![CDATA[]]><true/></array>",
        "<array><![CDATA[ ]]><true/></array>",
        "<array>&#32;<true/></array>",
        "<dict><![CDATA[ ]]></dict>",
        "<dict><key>CF$UID</key><integer>1</integer></dict>",
        "<dict><!-- note --><key>CF$UID</key> <real>1.5</real></dict>",
    ] {
        for bad in [
            value.to_owned(),
            format!("<array><true/>{value}</array>"),
            format!("<dict><key>A</key><dict><key>B</key>{value}</dict></dict>"),
        ] {
            assert!(!trusted(odd(&bad).as_bytes()), "{bad}");
        }
    }
    for bad in [
        "<dict><key>A</key></dict>",
        "<dict><true/><true/></dict>",
        "<dict><key>A</key><true/><key>B</key></dict>",
        "<dict><key>A</key><true/><key>A</key><false/></dict>",
        "<dict><key/><true/><key></key><false/></dict>",
        "<dict><key/><true/><key><![CDATA[]]></key><false/></dict>",
    ] {
        assert!(!trusted(odd(bad).as_bytes()), "{bad}");
    }
    for (deep, fits) in [(400, true), (511, false), (50_000, false)] {
        let deep = format!("{}{}", "<array>".repeat(deep), "</array>".repeat(deep));
        assert_eq!(trusted(odd(&deep).as_bytes()), fits);
    }
    // `Program` is right here, and the arguments beside it are not.
    let beside = |arguments: &str| {
        let whole = format!("<array>{first}<string>run</string></array>");
        assert!(good.contains(&whole));
        with(&format!("<key>Program</key>{first}")).replace(&whole, arguments)
    };
    assert!(trusted(
        beside("<array><string>run</string></array>").as_bytes()
    ));
    for bad in [
        good.replace(NAMES[1], NAMES[0]),
        good.replace(NAMES[1], ""),
        good.replace(&first, "<string>/synthetic/other</string>"),
        good.replace(&first, "<string>achan</string>"),
        good.replace(&first, &format!("<integer>1</integer>{first}")),
        good.replace(&program, &format!("{program}<b/>")),
        good.replace(&program, &format!("{program}/")),
        good.replace(&program, &format!("{program}/.")),
        good.replace(&program, &program.replace("/programs/", "//programs/")),
        good.replace("ProgramArguments", "Arguments"),
        good.replace("ProgramArguments", "Program"),
        beside("<array></array>"),
        beside(&first),
        with("<key>Program</key><string>/synthetic/other</string>"),
        with(&format!("<key>BundleProgram</key>{first}")),
        with("<key>Label</key><string>synthetic.achan</string>"),
        with("<true/>"),
        with("<key>Odd</key>"),
        good.replace("dict>", "array>"),
        good.replace("</plist>", "<dict/></plist>"),
        good.replace("plist.dtd\">", "plist.dtd\" [<!ENTITY a \"b\">]>"),
        good.replace("plist.dtd\">", "plist.dtd\" []>"),
        good.replace("plist.dtd\">", "plist>.dtd\">"),
        good.replace("</plist>", "text</plist>"),
        good.replace("</plist>", "<![CDATA[ ]]></plist>"),
        good.replace("1.0\"><dict>", "1.0\" a=\">\"><dict>"),
        good.replace("\n<key>", "\r\n<key>"),
        good.replace("<plist", "<?odd?><plist"),
        good.replace("<plist", "<!----><plist"),
        good.replace("<!DOCTYPE", "<!----><!DOCTYPE"),
        good.replace("</plist>", "</plist><!---->"),
        good.replace("<plist", "<x:plist xmlns:x=\"synthetic\"")
            .replace("</plist", "</x:plist"),
        good.replace("</plist>", ""),
        String::new(),
    ] {
        assert_ne!(bad, good);
        assert!(!trusted(bad.as_bytes()), "{bad}");
    }
    assert!(!trusted(b"bplist00\xff"));

    // The system follows a declared encoding, whichever key names the program.
    let head = |new: &str| good.replace(r#"<?xml version="1.0" encoding="UTF-8"?>"#, new);
    let named = |text: String| {
        text.replace("ProgramArguments", "Odd")
            .replace("<key>Odd", &format!("<key>Program</key>{first}<key>Odd"))
    };
    for (new, fits) in [
        ("", true),
        ("\u{feff}", true),
        (r#"<?xml version="1.0"?>"#, true),
        (r#"<?xml version="1.0" encoding="utf-8"?>"#, true),
        (r#"<?xml version="1.0" encoding="ISO-8859-1"?>"#, false),
        (r#"<?xml version="1.0" encoding="UTF-16"?>"#, false),
        (
            r#"<?xml version="1.0" encoding="ISO-8859-1" encoding="UTF-8"?>"#,
            false,
        ),
        (r#"<?xml version='1.0' encoding='ISO-8859-1'?>"#, false),
        (
            "\u{feff}<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?>",
            false,
        ),
        ("\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>", true),
    ] {
        assert_eq!(trusted(head(new).as_bytes()), fits, "{new}");
        assert_eq!(trusted(named(head(new)).as_bytes()), fits, "{new}");
    }
}

/// The new relay's definition is wrong in one place. That shows before the old
/// relay stops, although its digest is the verified one. It also shows when a
/// takeover goes on that was interrupted before or after it stopped them.
#[test]
fn service_definition_with_one_wrong_value_stops_nothing() {
    for (right, wrong) in [
        ("<true/>", "<boolean>true</boolean>"),
        ("<true/>", "<date>2026- 1-02T03:04:05Z</date>"),
        ("<true/>", "<real>+NaN</real>"),
        ("<true/>", "<data>é</data>"),
        (
            "<true/>",
            "<dict><key>CF$UID</key><integer>1</integer></dict>",
        ),
        ("<plist", "<!----><plist"),
        ("</string><string>run", "/</string><string>run"),
        ("<string>run</string>", "<integer>1</integer>"),
    ] {
        for interrupted in ["", "journal", "sending_off"] {
            let mut r = Rehearsal::new();
            if !interrupted.is_empty() {
                let mut stop = |step: &str| match step {
                    step if step == interrupted => Err(Error::Storage),
                    _ => Ok(()),
                };
                assert!(takeover_checked(&r.root, &mut r.manager, &mut stop).is_err());
                assert_eq!(r.preview().phase, Phase::TakingOver);
            }
            let path = r.path("programs/achan.definition");
            let good = fs::read_to_string(&path).unwrap();
            let bad = good.replace(right, wrong);
            assert_ne!(bad, good);
            let verify = |r: &mut Rehearsal, text: &str| {
                fs::write(&path, text).unwrap();
                let digest = json!(sha(text.as_bytes()));
                r.edit("programs/binding.json", "/achan/definition_sha256", digest);
                r.manager = manage(&r.root).unwrap();
            };
            verify(&mut r, &bad);
            r.blocked("untrusted_program");
            let before = tree(&r.root);
            assert_eq!(TAKE(&mut r), Err(Error::Blocked), "{wrong} {interrupted}");
            assert_eq!(tree(&r.root), before);
            assert!(r.manager.machine.changes.borrow().is_empty());
            let running = r.manager.status(Role::Legacy).unwrap().running;
            assert_eq!(running, interrupted != "sending_off");
            verify(&mut r, &good);
            TAKE(&mut r).unwrap();
        }
    }
}

/// A completion arrives after the interruption, beside a definition that was
/// broken since. The refused repetition records it and moves no service.
#[test]
fn service_refused_repetition_still_records_a_completion() {
    let mut r = Rehearsal::new();
    let mut stop = |step: &str| match step {
        "journal" => Err(Error::Storage),
        _ => Ok(()),
    };
    assert!(takeover_checked(&r.root, &mut r.manager, &mut stop).is_err());
    let path = r.path("programs/achan.definition");
    let good = fs::read(&path).unwrap();
    fs::write(&path, "broken").unwrap();
    let done = r.path(DONE).join("maybe.json");
    set(&done, &json!({"schema":"kakao-send/v1","id":"maybe"}));
    assert_eq!(TAKE(&mut r), Err(Error::Blocked));
    assert!(r.manager.machine.changes.borrow().is_empty());
    assert!(r.manager.status(Role::Legacy).unwrap().running);
    fs::remove_file(&done).unwrap();
    fs::write(&path, good).unwrap();
    r.blocked("send_evidence");
}

/// The system cuts a name at a fixed length, also inside a character.
#[test]
fn service_unnamed_process_with_a_cut_name_can_be_the_bound_one() {
    let process = |name: &[u8]| Process {
        pid: 1,
        start: 1,
        path: None,
        name: name.into(),
    };
    let file = Path::new("/synthetic/가나");
    let whole = file.file_name().unwrap().as_encoded_bytes();
    for cut in 0..=whole.len() {
        let found = Subject::copies(&[process(&whole[..cut])], file).err();
        assert_eq!(found, Some(Error::Service), "{cut}");
    }
    assert!(
        Subject::copies(&[process(b"other")], file)
            .unwrap()
            .is_empty()
    );
}

/// Slow looks use up the time of the wait that they belong to.
#[test]
fn service_wait_ends_on_time_with_slow_looks() {
    for slow in [0, 4, 9, 60].map(Duration::from_secs) {
        let r = Rehearsal::new();
        let machine = &r.manager.machine;
        machine.slow.set(slow);
        let start = machine.now();
        let found = r
            .manager
            .wait(|limit| Ok((!r.manager.loaded(Role::Legacy, limit)?).then_some(())));
        // A call that is cut off says nothing.
        let cut = found == Err(Error::Service) && !slow.is_zero();
        assert!(cut || found == Ok(None) && slow < LIMIT, "{slow:?}");
        // Only the last pause can go past the end.
        assert!(
            machine.now() - start <= WAIT + Duration::from_secs(9),
            "{slow:?}"
        );
    }
}

#[test]
fn service_failed_look_around_a_collection_moves_no_service() {
    for call in 0.. {
        let mut r = Rehearsal::new();
        TAKE(&mut r).unwrap();
        let machine = &r.manager.machine;
        machine.changes.borrow_mut().clear();
        let at = machine.calls.get() + call;
        machine.fault.set(Some((at, Fault::Before)));
        let result = COLLECT(&mut r);
        if r.manager.machine.calls.get() <= at {
            assert!(call > 0 && result.is_ok());
            break;
        }
        assert_eq!(result, Err(Error::Service), "{call}");
        r.manager.machine.fault.set(None);
        assert!(r.manager.machine.changes.borrow().is_empty(), "{call}");
        assert_eq!(r.preview().phase, Phase::Active, "{call}");
        COLLECT(&mut r).unwrap();
    }
}

/// A removal and the end of its processes share one wait. What ends later
/// stops the change, even if the next look would find it gone.
#[test]
fn service_that_ends_after_the_wait_stops_the_change() {
    let second = Duration::from_secs(1);
    // The looks are at 0, 9, 18 and 27 seconds, and the last pause ends at 36.
    // A look at the processes can also take until after the end. The time that
    // the removal itself takes counts too: it returns at 9 and the processes
    // end at 14 or 34.
    for (ends, scan, slow, passes) in [
        (27, 0, 0, true),
        (31, 0, 0, false),
        (31, 31, 0, false),
        (5, 0, 9, true),
        (25, 0, 9, false),
    ] {
        for (before, step) in [(None, TAKE), (Some(TAKE), ROLL)] {
            let mut r = Rehearsal::new();
            if let Some(before) = before {
                before(&mut r).unwrap();
            }
            let machine = &r.manager.machine;
            machine.changes.borrow_mut().clear();
            machine.scan.set(second * scan);
            machine.slow.set(second * slow);
            machine.late.set(Some(second * ends));
            let result = step(&mut r);
            let machine = &r.manager.machine;
            let started = |change: &Vec<PathBuf>| change[0] == Path::new("bootstrap");
            let started = machine.changes.borrow().iter().any(started);
            let case = format!("{ends} {scan} {slow}");
            assert_eq!((result.is_ok(), started), (passes, passes), "{case}");
            if passes {
                continue;
            }
            // The last slow look is cut off at the end of the wait.
            let error = [Error::Incumbent, Error::Service][usize::from(slow > 0)];
            assert_eq!(result, Err(error), "{case}");
            assert_eq!(Root::open(&r.root).unwrap().sending(), Ok(false));
            // It has ended by now, so the same command completes.
            machine.scan.set(Duration::ZERO);
            machine.slow.set(Duration::ZERO);
            step(&mut r).unwrap();
        }
    }
    // Removing the other service in between does not extend the first wait.
    let mut r = Rehearsal::new();
    r.manager.machine.slow.set(second * 9);
    r.manager.machine.late.set(Some(second * 25));
    r.manager.unload(Role::Legacy).unwrap();
    r.manager.unload(Role::Achan).unwrap();
    assert!(r.manager.stop(Role::Legacy).is_err());
}

/// Every round goes on only with the services that the first one began with.
/// A rollback has started the old relay again, so another pair would leave
/// it running unseen.
#[test]
fn service_pair_cannot_change_after_a_takeover() {
    let mut r = Rehearsal::new();
    TAKE(&mut r).unwrap();
    let other = r.path("other.json");
    let mut binding = verified(&r.root);
    // The same bytes elsewhere are another program.
    let driver = r.path("programs/second.driver");
    fs::copy(r.path("programs/legacy.driver"), &driver).unwrap();
    binding["legacy"]["driver"] = json!(driver);
    set(&other, &binding);
    let root = r.root.clone();
    let open = || BoundManager::open(&root, &other, FakeTool::open(&root).unwrap()).unwrap();
    let refused = || {
        let before = tree(&root);
        let mut manager = open();
        let found = [
            preview(&root, &manager).err(),
            takeover(&root, &mut manager).err(),
            collect(&root, &mut manager).err(),
            rollback(&root, &mut manager).err(),
        ];
        assert_eq!(found, [Some(Error::ServiceBinding); 4]);
        assert!(!manager.changed() && manager.machine.changes.borrow().is_empty());
        // The manager of the rehearsal names no bound pair.
        let mut other = FakeManager::open(&root).unwrap();
        let found = [
            preview(&root, &other).err(),
            takeover(&root, &mut other).err(),
            collect(&root, &mut other).err(),
            rollback(&root, &mut other).err(),
        ];
        assert_eq!(found, [Some(Error::ServiceBinding); 4]);
        assert_eq!(tree(&root), before);
    };
    refused();
    // A file that was verified again does not end the round.
    fs::write(r.path("programs/legacy.driver"), "newer\n").unwrap();
    let binding = "programs/binding.json";
    r.edit(binding, "/legacy/driver_sha256", json!(sha(b"newer\n")));
    r.manager = manage(&r.root).unwrap();
    ROLL(&mut r).unwrap();
    assert!(r.manager.status(Role::Legacy).unwrap().running);
    refused();
    TAKE(&mut r).unwrap();
    assert!(r.manager.status(Role::Legacy).unwrap().quiet());
    // A journal that names no pair fits none, and neither does a manager.
    r.edit(JOURNAL, "/services", Value::Null);
    let before = tree(&r.root);
    assert_eq!(ROLL(&mut r), Err(Error::ServiceBinding));
    assert_eq!(tree(&r.root), before);
    for root in [&r.root, &Rehearsal::new().root] {
        let mut nameless = Named(FakeManager::open(root).unwrap(), Cell::default());
        let before = tree(root);
        assert_eq!(
            takeover(root, &mut nameless).err(),
            Some(Error::ServiceBinding)
        );
        assert_eq!(tree(root), before);
    }
}

/// The names that were checked are the ones that the takeover records.
#[test]
fn service_pair_is_read_once_for_each_command() {
    let r = Rehearsal::new();
    let name = Cell::new("synthetic pair".into());
    let mut manager = Named(FakeManager::open(&r.root).unwrap(), name);
    takeover(&r.root, &mut manager).unwrap();
    assert_eq!(get(&r.path(JOURNAL))["services"], "synthetic pair");
}

/// A wrapper with a name of its own, which it gives only once.
struct Named(FakeManager, Cell<String>);

impl ServiceManager for Named {
    fn dir(&self) -> &fs::File {
        self.0.dir()
    }
    fn identity(&self) -> String {
        self.1.take()
    }
    fn status(&self, role: Role) -> Result<Status> {
        self.0.status(role)
    }
    fn unload(&mut self, role: Role) -> Result<()> {
        self.0.unload(role)
    }
    fn stop(&mut self, role: Role) -> Result<()> {
        self.0.stop(role)
    }
    fn start(&mut self, role: Role) -> Result<()> {
        self.0.start(role)
    }
}

/// The tool removes the service and still reports a failure. Only the looks
/// after it count.
#[test]
fn service_removal_counts_by_its_effect_and_not_by_its_code() {
    let mut r = Rehearsal::new();
    r.manager.machine.removal.set(Some(5));
    for (step, phase) in [(TAKE, Phase::Active), (ROLL, Phase::RolledBack)] {
        r.manager.machine.changes.borrow_mut().clear();
        step(&mut r).unwrap();
        assert_eq!(r.preview().phase, phase);
        let changes = r.manager.machine.changes.borrow();
        assert!(changes.iter().any(|c| c[0] == Path::new("bootout")));
    }
}

/// The service is there, but its program never runs. That is not an existing
/// relay, and it ends in a hold like any other failed start.
#[test]
fn service_that_never_runs_its_program_is_a_start_timeout() {
    for (before, step) in [(None, TAKE), (Some(TAKE), ROLL)] {
        let mut r = Rehearsal::new();
        if let Some(before) = before {
            before(&mut r).unwrap();
        }
        r.manager.machine.idle.set(true);
        assert_eq!(step(&mut r), Err(Error::StartTimeout));
        assert_eq!(Error::StartTimeout.code(), "start_timeout");
        assert_eq!(r.preview().phase, Phase::Held);
        r.blocked("start_failed");
        for role in [Role::Legacy, Role::Achan] {
            assert!(r.manager.status(role).unwrap().quiet());
        }
        r.manager.machine.idle.set(false);
        ROLL(&mut r).unwrap();
        r.sending_off();
    }
}

/// The note tells a caller that a collection has changed nothing.
#[test]
fn service_collection_refused_at_the_beginning_changes_no_file() {
    let refused = |r: &mut Rehearsal, error| {
        r.manager.machine.changes.borrow_mut().clear();
        let before = tree(&r.root);
        let mut began = false;
        let result = collect_noted(&r.root, &mut r.manager, &mut began);
        assert_eq!((result.err(), began), (Some(error), false));
        assert_eq!(tree(&r.root), before);
        assert!(r.manager.machine.changes.borrow().is_empty());
    };
    let mut r = Rehearsal::new();
    refused(&mut r, Error::Blocked);
    TAKE(&mut r).unwrap();
    let services = get(&r.path(SERVICES));
    r.edit(SERVICES, "/achan/running", json!(false));
    refused(&mut r, Error::Blocked);
    set(&r.path(SERVICES), &services);
    for held in ["", "relay/local", "relay/bus"] {
        let lock = Lock::acquire(File::open(r.path(held)).unwrap()).unwrap();
        refused(&mut r, Error::Busy);
        drop(lock);
    }
    // The first look at each service fails.
    for call in 0..2 {
        let at = r.manager.machine.calls.get() + call;
        r.manager.machine.fault.set(Some((at, Fault::Before)));
        refused(&mut r, Error::Service);
        r.manager.machine.fault.set(None);
    }
    // From the first reading on nothing is certain.
    let progress = fs::read(r.path(PROGRESS)).unwrap();
    let mut began = false;
    fs::write(r.path(PROGRESS), "damaged").unwrap();
    assert!(collect_noted(&r.root, &mut r.manager, &mut began).is_err());
    assert!(began);
    fs::write(r.path(PROGRESS), progress).unwrap();
    r.edit(JOURNAL, "/services", json!("other"));
    refused(&mut r, Error::ServiceBinding);
}

/// A definition is read up to a limit. What follows it is part of the file.
#[test]
fn service_definition_past_the_limit_is_refused() {
    let r = Rehearsal::new();
    let path = r.path("programs/legacy.definition");
    let mut text = fs::read(&path).unwrap();
    text.resize(DEFINITION as usize, b'\n');
    fs::write(&path, &text).unwrap();
    let binding = "programs/binding.json";
    r.edit(binding, "/legacy/definition_sha256", json!(sha(&text)));
    let trusted = || {
        let manager = manage(&r.root).unwrap();
        manager.status(Role::Legacy).unwrap().trusted
    };
    assert!(trusted());
    text.push(b'\n');
    fs::write(&path, &text).unwrap();
    assert!(!trusted());
    r.edit(binding, "/legacy/definition_sha256", json!(sha(&text)));
    assert!(!trusted());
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
            let found = r.preview();
            let phase = found.phase;
            // A lost look is never taken for a verdict.
            assert!(
                result.is_err() || found.compatible || phase == Phase::Held,
                "{case}"
            );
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
