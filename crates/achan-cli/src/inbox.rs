//! New commands share one result shape. Diagnostics never interpolate input text.
use super::read_workspace;
use achan_core::{Error, Outcome, Result};
use clap::Subcommand;
use serde_json::{Value, json};
use staix_cli_output::{MarkerName, Report};
use std::path::{Path, PathBuf};

#[derive(Subcommand)]
pub(super) enum Item {
    List {
        #[arg(long)]
        channel: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long, default_value_t = 0)]
        offset: usize,
    },
    Check {
        id: String,
    },
    Plan {
        id: String,
    },
    Apply {
        id: String,
        #[arg(long)]
        fingerprint: String,
    },
    Cleanup {
        #[arg(long)]
        fingerprint: Option<String>,
    },
}

pub(super) fn extra(pair: &str) -> std::result::Result<(String, PathBuf), &'static str> {
    pair.split_once('=')
        .filter(|(r, p)| !r.is_empty() && !p.is_empty())
        .map(|(r, p)| (r.to_owned(), p.into()))
        .ok_or("Use --file ROLE=PATH")
}

fn success(mut data: Value, message: &str, next: &str) -> Value {
    data["ok"] = json!(true);
    data["reason"] = json!("ok");
    data["message"] = json!(message);
    data["next"] = json!(next);
    data
}

fn refusal(error: Error, action: Option<&Item>) -> Value {
    let (reason, message, next) = match error {
        Error::Channel => (
            "unknown_channel",
            "Unknown inbox channel.",
            "Check inbox.channels in the workspace settings.",
        ),
        Error::Config | Error::MissingWorkspaceConfig => (
            "invalid_config",
            "Cannot verify the workspace settings or isolation.",
            "Check the workspace, links and synthetic filing marker before writing.",
        ),
        Error::SourceChanged => (
            "source_changed",
            "The source changed.",
            "Inspect the source and preview again.",
        ),
        Error::Input => (
            "invalid_input",
            "Invalid input.",
            "Check the item ID, file roles, path or list limit.",
        ),
        Error::Conflict if matches!(action, Some(Item::Apply { .. })) => (
            "conflict",
            "The filing conflicts with the saved state. Another writer may have changed the ledger.",
            "Run achan item plan for this item. If it reports unfinished_filing, stop the other writer, \
             keep the journal and copies, and retry with the same approved fingerprint. \
             If it reports planned with the approved fingerprint, look in the state directory for a \
             folder named .f and the first eight hexadecimal digits of the SHA-256 of the item ID. \
             This filing did not make it and keeps it. Ask its owner before you move it, then retry. \
             Otherwise compare the recorded state and get a fresh preview and a new human decision.",
        ),
        Error::Conflict | Error::AmbiguousIdentity => (
            "conflict",
            "The request conflicts with saved evidence.",
            "Compare the original and recorded state before making a new plan.",
        ),
        Error::Io => (
            "storage",
            "Cannot access the required files.",
            "Check file permissions and storage, then inspect progress.",
        ),
        _ => (
            "invalid_records",
            "Cannot verify inbox records.",
            "achan doctor --json",
        ),
    };
    json!({"ok":false,"reason":reason,"message":message,"next":next})
}

pub(super) fn bundle(result: Result<Outcome>) -> Value {
    match result {
        Ok(outcome) => success(
            json!({"outcome":outcome}),
            match outcome {
                Outcome::Imported => "Imported a bundle.",
                Outcome::Recovered => "Restored a bundle receipt.",
                Outcome::Duplicate => "Bundle already recorded.",
            },
            "achan item list --json",
        ),
        // Repeating is safe: it recovers, reports a duplicate or refuses again.
        Err(Error::Conflict) => json!({
            "ok": false,
            "reason": "conflict",
            "message": "The import conflicts with the saved state. Another writer may have changed the ledger.",
            "next": "Stop the other writer and repeat the same import. If the conflict returns, \
                     compare the originals with the recorded state.",
        }),
        Err(e) => refusal(e, None),
    }
}

pub(super) fn scan(result: Result<Value>) -> Value {
    let mut report = match result {
        Ok(mut report) if report["unavailable"].as_u64().unwrap_or_default() > 0 => {
            report["ok"] = json!(false);
            report["reason"] = json!("scan_incomplete");
            report["message"] = json!("Some drop counts are unavailable.");
            report["next"] = json!(
                "Check for overlapping drop paths, folder names with unsupported characters such as a colon, unreadable files and invalid item manifests."
            );
            report
        }
        Ok(report)
            if ["missing_manifests", "empty_manifests", "unverified_files"]
                .iter()
                .any(|key| report["evidence"][*key].as_u64().unwrap_or_default() > 0) =>
        {
            success(
                report,
                "Counted residual files with gaps in historical evidence.",
                "Review unverified history and check duplicates before importing any residual.",
            )
        }
        Ok(report) => success(
            report,
            "Counted residual files.",
            "Review unlinked files before import.",
        ),
        Err(e) => refusal(e, None),
    };
    if report["channels"].as_array().is_some_and(|rows| {
        rows.iter()
            .any(|row| row["blocked"].as_u64().is_some_and(|n| n > 0))
    }) {
        // Keep the guidance for unavailable counts and gaps in historical evidence.
        let message = report["message"].as_str().unwrap_or_default();
        report["message"] = json!(format!(
            "{message} Some files must be renamed before import."
        ));
        let next = report["next"].as_str().unwrap_or_default();
        report["next"] = json!(format!(
            "Repeat this scan with --list and rename files marked blocked. {next}"
        ));
    }
    report
}

pub(super) fn run(root: &Path, action: &Item) -> Value {
    read_workspace(root)
        .and_then(|ws| match action {
            Item::List {
                channel,
                limit,
                offset,
            } => ws.item_list(channel.as_deref(), *limit, *offset).map(|v| {
                let next = if v["truncated"] == true {
                    "Continue with --offset set to next_offset."
                } else {
                    "Check a selected ID with achan item check."
                };
                success(v, "Listed pending items.", next)
            }),
            Item::Check { id } => ws.item_check(id),
            Item::Plan { id } => ws.item_plan(id),
            Item::Apply { id, fingerprint } => ws.item_apply(id, fingerprint),
            Item::Cleanup { fingerprint } => ws.cleanup(fingerprint.as_deref()).map(|v| {
                if v["ok"] == false {
                    v
                } else if fingerprint.is_some() {
                    success(
                        v,
                        "Moved confirmed copies to synthetic trash.",
                        "Review the retained files.",
                    )
                } else {
                    success(
                        v,
                        "Preview only. No files moved.",
                        "Ask the person before confirming this cleanup fingerprint.",
                    )
                }
            }),
        })
        .unwrap_or_else(|error| refusal(error, Some(action)))
}

pub(super) fn render(title: &str, value: Value, report: &mut Report) -> (Value, bool) {
    let failed = value["ok"] != true;
    report.header("achan", title, None);
    report.bullet(
        if failed {
            MarkerName::Fail
        } else {
            MarkerName::Ok
        },
        value["message"]
            .as_str()
            .unwrap_or("Check the result with --json."),
        false,
    );
    for (key, data) in value.as_object().expect("command report").iter() {
        if !matches!(key.as_str(), "message" | "ok" | "reason" | "next") {
            // Escape controls even for human-readable filenames.
            if let Some(rows) = data.as_array() {
                report.section(key, None);
                for row in rows {
                    let _ = report.line(&row.to_string());
                }
            } else {
                let _ = report.line(&format!("{key}  {data}"));
            }
        }
    }
    if let Some(next) = value["next"].as_str().filter(|s| !s.is_empty()) {
        report.note(next, None);
    }
    (value, failed)
}
