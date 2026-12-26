//! Explicit macOS fixture role. Keep startup separate from workspace discovery.
use achan_relay_kakao::RelayAction;
use clap::Subcommand;
use serde_json::{Value, json};
use staix_cli_output::{MarkerName, Report};
use std::path::{Path, PathBuf};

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
}

pub fn run(root: &Path, action: &Action, report: &mut Report) -> (Value, bool) {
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
    };
    report.header("achan", "Kakao relay", Some("fixture"));
    match achan_relay_kakao::run(root, action) {
        Ok(health) => {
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
            (value, false)
        }
        Err(error) => refused(error, report),
    }
}

fn refused(error: achan_relay_kakao::Error, report: &mut Report) -> (Value, bool) {
    advise(error, error.advice(), report)
}

fn advise(error: achan_relay_kakao::Error, advice: &str, report: &mut Report) -> (Value, bool) {
    report.bullet(MarkerName::Fail, error.code(), false);
    report.note(advice, None);
    (
        json!({"ok":false, "error":error.code(), "advice":advice}),
        true,
    )
}

/// Read-only. Takeover and rollback have no command.
fn preview(root: &Path, report: &mut Report) -> (Value, bool) {
    use achan_relay_kakao::Error;
    report.header("achan", "Kakao takeover preview", Some("fixture"));
    // The default workspace is where the command runs, without any link.
    let here = root.as_os_str() == ".";
    if root.is_relative() && !here {
        let advice = "Relative root path. Use an absolute path without links, or run preview from inside the rehearsal root.";
        return advise(Error::NonCanonical, advice, report);
    }
    let root = if here {
        std::env::current_dir().and_then(|dir| dir.canonicalize())
    } else {
        Ok(root.to_owned())
    };
    let result = root.map_err(|_| Error::MissingDirectory).and_then(|root| {
        let manager = achan_relay_kakao::FakeManager::open(&root)?;
        achan_relay_kakao::preview(&root, &manager)
    });
    match result {
        Ok(found) => {
            let mut value = json!(found);
            value["ok"] = found.compatible.into();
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
            (value, !found.compatible)
        }
        Err(error) => refused(error, report),
    }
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
    use achan_relay_kakao::Error;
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
