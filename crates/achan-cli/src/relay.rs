//! Explicit macOS relay role, on a fixture unless the build has `live`. Keep
//! startup separate from workspace discovery.
use achan_relay_kakao::{
    BoundManager, Error, Health, Host, Phase, Preview, RelayAction, Role as ServiceRole,
    ServiceManager, collect_noted, rollback, takeover,
};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use staix_cli_output::{MarkerName, Report};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Subcommand)]
pub enum Role {
    Kakao {
        #[command(subcommand)]
        action: Option<Action>,
    },
}

#[derive(Subcommand)]
pub enum Action {
    Doctor,
    Status,
    Once,
    Run,
    Pause,
    Resume,
    Panel {
        port: u16,
    },
    Preview,
    Export {
        #[arg(long)]
        copy: PathBuf,
        #[arg(long)]
        rooms: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    Takeover(Services),
    Collect(Services),
    Rollback(Services),
}

/// The two services as the operator verified them. Neither has a default.
#[derive(Args)]
pub struct Services {
    #[arg(long)]
    binding: PathBuf,
    #[arg(long)]
    tool: PathBuf,
    #[arg(long)]
    apply: bool,
}

/// A null value means that everything was printed already.
pub fn run(root: &Path, action: &Action, json: bool, report: &mut Report) -> (Value, bool) {
    let action = match action {
        Action::Doctor => RelayAction::Doctor,
        Action::Status => RelayAction::Status,
        Action::Once => RelayAction::Once,
        Action::Run => RelayAction::Run,
        Action::Pause => RelayAction::Pause,
        Action::Resume => RelayAction::Resume,
        Action::Panel { port } => RelayAction::Panel(*port),
        Action::Preview => return preview(root, report),
        Action::Export { copy, rooms, out } => return export(copy, rooms, out, report),
        Action::Takeover(services) => {
            return change(root, Change::Takeover, services, json, report);
        }
        Action::Collect(services) => return change(root, Change::Collect, services, json, report),
        Action::Rollback(services) => {
            return change(root, Change::Rollback, services, json, report);
        }
    };
    let live = achan_relay_kakao::is_live(root);
    let kind = if live { "live" } else { "fixture" };
    report.header("achan", "Kakao relay", Some(kind));
    // Another package of this build can turn the feature of the library on.
    // Only the feature of this command lets it start the live reader.
    #[cfg(feature = "live")]
    if live {
        return match achan_relay_kakao::run_live(root, action) {
            Ok(Some(health)) => (healthy(health, report), false),
            Ok(None) => (requested(action, report), false),
            Err(error) => advise(error, live_advice(error), report),
        };
    }
    match achan_relay_kakao::run(root, action) {
        Ok(health) => (healthy(health, report), false),
        Err(error) => refused(error, report),
    }
}

/// Another process holds the root, so nothing has changed yet.
#[cfg(feature = "live")]
fn requested(action: RelayAction, report: &mut Report) -> Value {
    let name = if action == RelayAction::Pause {
        "pause"
    } else {
        "resume"
    };
    let note = "Another command holds this directory. A run or once applies the request after its cycle, and a pause ends that cycle after the open room. If it ends before that, the next one does. Check the result with status.";
    report.kv(&[("Requested", name.to_owned())], 2, &Default::default());
    report.note(note, None);
    json!({"ok":true, "requested":name, "note":note})
}

/// A live root has no recording, and it can meet entries of other programs.
#[cfg(feature = "live")]
fn live_advice(error: Error) -> &'static str {
    match error {
        Error::Conflict => {
            "Conflicting evidence. Something else changed or replaced a file of this directory. Stop it, then check local/progress.json and the files in bus/messages before a new start."
        }
        Error::Isolation => {
            "Unsafe local path. Use private directories and regular files without links. In bus/messages, the folder of a room has only day folders, which are named YYYY-MM-DD. Move any other visible entry out of it."
        }
        Error::Registry => {
            "Invalid room selection, or a managed room that is not cleared for reading. Opening a room can mark its messages as read. Once the owner of each managed room agrees, set read_allowed to true for it in local/runtime.json and start the command again. The rest of the room list is fixed after the first start, so put the first list back in a started root; leaving a room out then needs a new root. At least one room must be managed, and names, IDs and slugs must be unique."
        }
        _ => error.advice(),
    }
}

fn healthy(health: Health, report: &mut Report) -> Value {
    let mut value = json!(health);
    value["ok"] = true.into();
    let rows = [
        ("State", "state"),
        ("Paused", "paused"),
        ("Ready", "ready"),
        ("Cycles", "cycles"),
        ("Messages", "messages"),
        ("Content differences", "content_differences"),
        ("Failed rooms", "failed_rooms"),
        ("Truncated", "truncated"),
        ("Send enabled", "send_enabled"),
        ("Heartbeat", "heartbeat_at"),
    ]
    .map(|(label, key)| {
        let text = match &value[key] {
            Value::Null => "unknown".to_owned(),
            Value::String(s) => s.clone(),
            field => field.to_string(),
        };
        (label, text)
    });
    report.kv(&rows, 2, &Default::default());
    value
}

fn refused(error: Error, report: &mut Report) -> (Value, bool) {
    advise(error, error.advice(), report)
}

fn advise(error: Error, advice: &str, report: &mut Report) -> (Value, bool) {
    report.bullet(MarkerName::Fail, error.code(), false);
    report.note(advice, None);
    (
        json!({"ok":false, "error":error.code(), "advice":advice}),
        true,
    )
}

/// The default workspace is where the command runs, without any link.
fn located(root: &Path) -> Result<PathBuf, (Error, &'static str)> {
    let missing = |_| (Error::MissingDirectory, Error::MissingDirectory.advice());
    if root.as_os_str() == "." {
        let here = std::env::current_dir().and_then(|dir| dir.canonicalize());
        return here.map_err(missing);
    }
    if root.is_relative() {
        let advice = "Relative root path. Use an absolute path without links, or run the command from inside the rehearsal root.";
        return Err((Error::NonCanonical, advice));
    }
    Ok(root.to_owned())
}

/// Read-only, on the services that the rehearsal keeps in one file.
fn preview(root: &Path, report: &mut Report) -> (Value, bool) {
    report.header("achan", "Kakao takeover preview", Some("fixture"));
    let root = match located(root) {
        Ok(root) => root,
        Err((error, advice)) => return advise(error, advice, report),
    };
    let result = achan_relay_kakao::FakeManager::open(&root)
        .and_then(|manager| achan_relay_kakao::preview(&root, &manager));
    match result {
        Ok(found) => {
            let ok = found.compatible;
            (previewed(found, ok, report), !ok)
        }
        Err(error @ Error::ServiceBinding) => {
            let advice = "This directory belongs to two bound services, or an older version began its rehearsal without recording the services. This preview takes no binding. For bound services, run the bound takeover, collect or rollback command with the same --binding and --tool, without --apply. For an older rehearsal, start a new synthetic rehearsal in another directory.";
            advise(error, advice, report)
        }
        Err(error) => refused(error, report),
    }
}

fn previewed(found: Preview, ok: bool, report: &mut Report) -> Value {
    let mut value = json!(found);
    value["ok"] = ok.into();
    let rows = [
        ("Phase", "phase"),
        ("Compatible", "compatible"),
        ("Rooms", "rooms"),
        ("Remembered messages", "remembered_messages"),
        ("Retries", "retries"),
        ("Failed rooms", "failed_rooms"),
        ("Files pending", "files_pending"),
        ("Requests pending", "requests_pending"),
        ("Requests done", "requests_done"),
        ("Requests held", "requests_held"),
        ("Uncertain sends", "sends_uncertain"),
        ("Unknown fields", "unknown_fields"),
    ];
    counted(&value, &rows, &found.blockers, report);
    value
}

#[derive(Clone, Copy, PartialEq)]
enum Change {
    Takeover,
    Collect,
    Rollback,
}

/// Prints every call that can change a service before it makes one. Without
/// `apply` it only looks. JSON is one document that begins with the plan.
fn change(
    root: &Path,
    change: Change,
    services: &Services,
    json: bool,
    report: &mut Report,
) -> (Value, bool) {
    let (title, start) = match change {
        Change::Takeover => ("Kakao takeover", Some(ServiceRole::Achan)),
        Change::Collect => ("Kakao collection", None),
        Change::Rollback => ("Kakao rollback", Some(ServiceRole::Legacy)),
    };
    let apply = services.apply;
    let context = if apply { "with --apply" } else { "plan only" };
    report.header("achan", title, Some(context));
    // Before there is a plan, nothing was touched.
    let early = |error, advice, report: &mut Report| {
        let (mut value, failed) = advise(error, advice, report);
        value["applied"] = false.into();
        (value, failed)
    };
    let root = match located(root) {
        Ok(root) => root,
        Err((error, advice)) => return early(error, advice, report),
    };
    let opened = Host::open(&services.tool)
        .and_then(|host| BoundManager::open(&root, &services.binding, host));
    let mut manager = match opened {
        Ok(manager) => manager,
        Err(error) => return early(error, error.advice(), report),
    };
    let calls = |start| -> Vec<Vec<PathBuf>> {
        let mut calls = manager.plan(start);
        for call in &mut calls {
            call.insert(0, services.tool.clone());
        }
        calls
    };
    // A collection moves no service unless a check fails.
    let normal = start.map_or_else(Vec::new, |role| calls(Some(role)));
    let plan = json!({"apply":apply, "calls":normal, "calls_on_hold":calls(None)});
    if show(&plan, json).is_err() {
        return unprinted(
            "The plan could not be printed, so nothing was changed. Check the output, then repeat the command.",
        );
    }
    let mut began = false;
    let done = match change {
        _ if !apply => planned(&root, change, &manager).map(|found| {
            let ok = found.blockers.is_empty();
            (previewed(found, ok, report), !ok)
        }),
        Change::Collect => collect_noted(&root, &mut manager, &mut began)
            .map(|health| (healthy(health, report), false)),
        Change::Takeover => takeover(&root, &mut manager).map(|found| {
            let ok = found.phase == Phase::Active;
            (previewed(found, ok, report), !ok)
        }),
        Change::Rollback => rollback(&root, &mut manager).map(|found| {
            let ok = found.phase == Phase::RolledBack;
            (previewed(found, ok, report), !ok)
        }),
    };
    // Unknown after an error or a hold, unless no service was touched. A collection
    // changes files too, which the manager does not see, so it notes its beginning.
    let applied = match &done {
        _ if !apply => Some(false),
        Ok((_, false)) => Some(true),
        _ if began || manager.changed() => None,
        _ => Some(false),
    };
    let (mut value, failed) = done.unwrap_or_else(|error| refused(error, report));
    value["applied"] = applied.into();
    if applied.is_none() {
        let next = "The change may be unfinished. Run the same command without --apply to see the phase. If it is `held`, clear the reason and roll back.";
        report.note(next, None);
        value["next"] = next.into();
    }
    if json {
        // The rest of the document that the plan began.
        let rest = value.to_string();
        let mut out = io::stdout().lock();
        let printed = writeln!(out, ",{}", &rest[1..]).and_then(|()| out.flush());
        if printed.is_err() {
            return unprinted(
                "The result could not be printed. Run the same command without --apply to see the state.",
            );
        }
        return (Value::Null, failed);
    }
    (value, failed)
}

/// What a change would refuse now, before it looks at anything else.
fn planned(root: &Path, change: Change, manager: &BoundManager<Host>) -> Result<Preview, Error> {
    let mut found = match change {
        Change::Collect => achan_relay_kakao::preview_collection(root, manager),
        _ => achan_relay_kakao::preview(root, manager),
    }?;
    let fits = match change {
        Change::Takeover => matches!(
            found.phase,
            Phase::Legacy | Phase::RolledBack | Phase::TakingOver
        ),
        Change::Collect => found.phase == Phase::Active,
        Change::Rollback => !matches!(found.phase, Phase::Legacy | Phase::RolledBack),
    };
    if !fits {
        found.blockers.push("wrong_phase");
    } else if change == Change::Collect && !manager.status(ServiceRole::Achan)?.running {
        found.blockers.push("not_running");
    }
    found.compatible = found.blockers.is_empty();
    Ok(found)
}

/// Standard output is gone, so this goes to the other one. Nothing more is
/// printed.
fn unprinted(advice: &str) -> (Value, bool) {
    let _ = writeln!(io::stderr(), "{advice}");
    (Value::Null, true)
}

/// Each call is one line with the exact arguments. JSON stays open for the
/// result, so that the whole output is one document.
fn show(plan: &Value, json: bool) -> io::Result<()> {
    let mut out = io::stdout().lock();
    if json {
        write!(out, "{{\"plan\":{plan}")?;
    } else {
        for (title, key) in [
            ("Calls", "calls"),
            ("Calls if a check fails", "calls_on_hold"),
        ] {
            writeln!(out, "{title}")?;
            for call in plan[key].as_array().into_iter().flatten() {
                writeln!(out, "  {call}")?;
            }
        }
    }
    out.flush()
}

fn counted(value: &Value, rows: &[(&str, &str)], blockers: &[&str], report: &mut Report) {
    let rows: Vec<_> = rows
        .iter()
        .map(|(label, key)| {
            let field = &value[key];
            let text = field
                .as_str()
                .map_or_else(|| field.to_string(), str::to_owned);
            (*label, text)
        })
        .collect();
    report.kv(&rows, 2, &Default::default());
    for blocker in blockers {
        report.bullet(MarkerName::Fail, blocker, false);
    }
}

/// Reads a private copy and creates one new file. The workspace is not used.
fn export(copy: &Path, rooms: &Path, out: &Path, report: &mut Report) -> (Value, bool) {
    report.header("achan", "Kakao checkpoint export", Some("offline copy"));
    match achan_relay_kakao::export(copy, rooms, out) {
        Ok(found) => {
            let mut value = json!(found);
            value["ok"] = found.written.into();
            let rows = [
                ("Written", "written"),
                ("Rooms", "rooms"),
                ("Rooms left out", "rooms_left_out"),
                ("Remembered messages", "remembered_messages"),
                ("Messages left out", "messages_left_out"),
                ("Retries left out", "retries_left_out"),
                ("Failed rooms", "failed_rooms"),
                ("Requests pending", "requests_pending"),
                ("Requests done", "requests_done"),
                ("Unconfirmed sends", "sends_unconfirmed"),
                ("Unknown fields", "unknown_fields"),
            ];
            counted(&value, &rows, &found.blockers, report);
            (value, !found.written)
        }
        Err(error) => {
            let advice = match error {
                Error::NonCanonical => "Relative or linked path. Use absolute paths without links.",
                Error::MissingDirectory => {
                    "Missing directory. The copy needs state and bus, and the output needs an existing parent."
                }
                Error::Isolation => {
                    "Unsafe copy or output. Give the copy mode 0700, copy files instead of links, and write outside the copy."
                }
                Error::Conflict => {
                    "Output already exists. For a takeover, stop and find out where the file comes from. Otherwise choose a new file name."
                }
                Error::Recording => {
                    "Missing or invalid room configuration. Check the runtime file given with --rooms."
                }
                error => error.advice(),
            };
            advise(error, advice, report)
        }
    }
}
