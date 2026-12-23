use achan_core::{ClassifyError, ClassifyReport};
use clap::Subcommand;
use serde_json::{Value, json};
use staix_cli_output::{MarkerName, Report};
use std::path::Path;

#[derive(Subcommand)]
pub enum Classify {
    Report {
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        until: Option<String>,
    },
}

pub fn run(root: &Path, since: &str, until: &str, report: &mut Report) -> (Value, bool) {
    report.header("achan", "Shadow classification", None);
    let result = super::read_workspace(root)
        .map_err(ClassifyError::from)
        .and_then(|ws| ws.classify_report(since, until));
    match result {
        Ok(result) => {
            render(&result, report);
            (json!({"ok":true, "report":result}), false)
        }
        Err(error) => {
            let message = match error {
                ClassifyError::Labels => "invalid shadow labels, check each JSONL row".into(),
                ClassifyError::LabelFile => {
                    "cannot read shadow-labels.jsonl, use a readable regular file without links"
                        .into()
                }
                ClassifyError::LabelSize => {
                    "shadow-labels.jsonl is over 64 MiB, move older rows to another file".into()
                }
                ClassifyError::Period => {
                    "invalid period, use RFC 3339 times with --since before --until".into()
                }
                ClassifyError::OwnerLedger => {
                    "invalid owner request ledger, restore trusted history".into()
                }
                ClassifyError::Workspace(error) => super::reason(error),
            };
            report
                .section("Attention", None)
                .bullet(MarkerName::Fail, &message, false);
            (json!({"ok":false, "error":message}), true)
        }
    }
}

fn render(result: &ClassifyReport, report: &mut Report) {
    let counts = &result.counts;
    report.section("Period", None).kv(
        &[
            ("Since", counts.since.clone()),
            ("Until", counts.until.clone()),
        ],
        2,
        &Default::default(),
    );
    let labels: Vec<_> = counts
        .labels
        .iter()
        .map(|(label, row)| {
            (
                *label,
                format!(
                    "{} agreed, {} shadow, {} reference",
                    row.agreed, row.shadow, row.reference
                ),
            )
        })
        .collect();
    report
        .section("Labels", None)
        .kv(&labels, 2, &Default::default());
    report.section("Items", None).kv(
        &[
            ("Compared", counts.compared.to_string()),
            ("Agreed", counts.agreed.to_string()),
            ("Outside shadow", counts.outside_shadow.to_string()),
            ("Outside reference", counts.outside_reference.to_string()),
            ("Unlabelled", counts.unlabelled.to_string()),
            ("Late", counts.late.to_string()),
            ("Conflicting", counts.conflicting.to_string()),
            ("Unrouted", counts.unrouted.to_string()),
            ("Undated", counts.undated.to_string()),
        ],
        2,
        &Default::default(),
    );
    report.section("Review", None).kv(
        &[
            ("Live", if result.live { "on" } else { "off" }.to_owned()),
            ("ID", result.id.clone()),
        ],
        2,
        &Default::default(),
    );
}
