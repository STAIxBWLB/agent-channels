//! Explicit macOS fixture role. Keep startup separate from workspace discovery.
use achan_relay_kakao::RelayAction;
use clap::Subcommand;
use serde_json::{Value, json};
use staix_cli_output::{MarkerName, Report};
use std::path::Path;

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
    Panel { port: u16 },
    Preview,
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
            ]
            .map(|(label, key)| {
                let field = &value[key];
                let text = field
                    .as_str()
                    .map_or_else(|| field.to_string(), str::to_owned);
                (label, text)
            });
            report.kv(&rows, 2, &Default::default());
            for blocker in &found.blockers {
                report.bullet(MarkerName::Fail, blocker, false);
            }
            (value, !found.compatible)
        }
        Err(error) => refused(error, report),
    }
}
