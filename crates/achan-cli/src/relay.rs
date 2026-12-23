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
        Err(error) => {
            report.bullet(MarkerName::Fail, error.code(), false);
            report.note(error.advice(), None);
            (
                json!({"ok":false, "error":error.code(), "advice":error.advice()}),
                true,
            )
        }
    }
}
