//! Explicit macOS fixture role. Keep startup separate from workspace discovery.
use achan_relay_kakao::{BoundManager, Error, Health, Host, Phase, Preview, RelayAction};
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
    report.header("achan", "Kakao relay", Some("fixture"));
    match achan_relay_kakao::run(root, action) {
        Ok(health) => (healthy(health, report), false),
        Err(error) => refused(error, report),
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
/// `apply` it only looks.
fn change(
    root: &Path,
    change: Change,
    services: &Services,
    json: bool,
    report: &mut Report,
) -> (Value, bool) {
    use achan_relay_kakao::{Role, collect, preview, rollback, takeover};
    let (title, start) = match change {
        Change::Takeover => ("Kakao takeover", Some(Role::Achan)),
        Change::Collect => ("Kakao collection", None),
        Change::Rollback => ("Kakao rollback", Some(Role::Legacy)),
    };
    let apply = services.apply;
    let context = if apply { "applied" } else { "plan only" };
    report.header("achan", title, Some(context));
    let root = match located(root) {
        Ok(root) => root,
        Err((error, advice)) => return advise(error, advice, report),
    };
    let opened = Host::open(&services.tool)
        .and_then(|host| BoundManager::open(&root, &services.binding, host));
    let mut manager = match opened {
        Ok(manager) => manager,
        Err(error) => return refused(error, report),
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
    if (apply || !json) && show(&plan, json).is_err() {
        report.bullet(MarkerName::Fail, "output", false);
        let advice = "The plan could not be printed, so nothing was changed. Check the output, then repeat the command.";
        report.note(advice, None);
        let value = json!({"ok":false, "applied":false, "error":"output", "advice":advice});
        return (value, true);
    }
    let done = match change {
        _ if !apply => preview(&root, &manager).map(|found| {
            let ok = found.compatible;
            (previewed(found, ok, report), !ok)
        }),
        Change::Collect => {
            collect(&root, &mut manager).map(|health| (healthy(health, report), false))
        }
        Change::Takeover => takeover(&root, &mut manager).map(|found| {
            let ok = found.phase == Phase::Active;
            (previewed(found, ok, report), !ok)
        }),
        Change::Rollback => rollback(&root, &mut manager).map(|found| {
            let ok = found.phase == Phase::RolledBack;
            (previewed(found, ok, report), !ok)
        }),
    };
    let (mut value, failed) = match done {
        Ok(done) => done,
        Err(error) => {
            let (mut value, failed) = refused(error, report);
            if apply {
                let next = "The change may be unfinished. Run the same command without --apply to see the state.";
                report.note(next, None);
                value["next"] = next.into();
            }
            (value, failed)
        }
    };
    value["applied"] = apply.into();
    if !apply {
        value["plan"] = plan;
    }
    (value, failed)
}

/// Each call is one line with the exact arguments.
fn show(plan: &Value, json: bool) -> io::Result<()> {
    let mut out = io::stdout().lock();
    if json {
        writeln!(out, "{}", json!({"plan":plan}))?;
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
                Error::Conflict => "Output already exists. Choose a new file name.",
                Error::Recording => {
                    "Missing or invalid room configuration. Check the runtime file given with --rooms."
                }
                error => error.advice(),
            };
            advise(error, advice, report)
        }
    }
}
