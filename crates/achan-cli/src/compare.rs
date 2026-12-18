use achan_core::io::compare::{self, Failure};
use serde_json::{Value, json};
use staix_cli_output::Report;
use std::path::Path;

pub fn run(root: &Path, page: &str, reference: &str, report: &mut Report) -> (Value, bool) {
    report.header("achan", "Compare", None);
    match compare::run(root, page, reference) {
        Ok(summary) => {
            report.kv(
                &[
                    ("Matched", summary.messages.to_string()),
                    ("New receipts", summary.added.to_string()),
                    ("Replay", summary.replay.to_string()),
                ],
                2,
                &Default::default(),
            );
            (json!({"ok":true,"comparison":summary}), false)
        }
        Err(e) => {
            let value = json!(&e);
            let _ = report.line(value["error"].as_str().expect("failure tag"));
            match &e {
                Failure::Mismatch { differences } => {
                    for difference in differences {
                        let _ = report.line(&difference.item);
                        let _ = report.line(&difference.field);
                    }
                }
                Failure::Conflict { item } => {
                    let _ = report.line(item);
                }
                _ => {}
            }
            (json!({"ok":false,"failure":value}), true)
        }
    }
}
