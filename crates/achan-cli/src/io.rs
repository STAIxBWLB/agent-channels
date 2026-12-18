use achan_core::{
    Workspace,
    io::{Provider, State},
};
use serde_json::{Value, json};
use staix_cli_output::{MarkerName, Report};
use std::path::Path;

pub enum Query<'a> {
    List,
    Describe(&'a str),
    Doctor(&'a str),
}

fn failure(report: &mut Report, code: &str, guidance: &str) -> (Value, bool) {
    report.bullet(MarkerName::Fail, guidance, false);
    (json!({"ok": false, "error": code}), true)
}

pub fn run(root: &Path, query: Query<'_>, report: &mut Report) -> (Value, bool) {
    report.header("achan", "IO", Some("offline"));
    let selected = match query {
        Query::List => None,
        Query::Describe(name) | Query::Doctor(name) => {
            let Some(provider) = Provider::parse(name) else {
                return failure(
                    report,
                    "unknown_provider",
                    "Unknown provider. Run 'achan io list' to see supported names.",
                );
            };
            Some(provider)
        }
    };
    let Ok(registry) = Workspace::io_registry(root) else {
        return failure(
            report,
            "invalid_config",
            "Cannot load provider configuration. Check workspace access and YAML sections.",
        );
    };
    let Some(provider) = selected else {
        let providers = Provider::ALL.map(|p| registry.describe(p));
        let rows = providers
            .each_ref()
            .map(|p| (p.provider.as_str(), p.state.as_str()));
        report
            .section("Providers", None)
            .kv(&rows, 2, &Default::default());
        return (json!({"providers": providers}), false);
    };
    let detail = registry.describe(provider);
    report.section(detail.provider.as_str(), Some(detail.state.as_str()));
    let flag = |value| if value { "yes" } else { "no" };
    let rows: Vec<_> = detail
        .operations
        .iter()
        .map(|op| {
            vec![
                op.operation.name.into(),
                flag(op.declared).into(),
                flag(op.implemented).into(),
                flag(op.authorized).into(),
                flag(op.runnable).into(),
                op.state.as_str().into(),
            ]
        })
        .collect();
    if report
        .table(
            &[
                "Operation",
                "Declared",
                "Implemented",
                "Authorized",
                "Run",
                "State",
            ],
            &rows,
            None,
            &Default::default(),
        )
        .is_err()
    {
        report.note(
            "Cannot format the operation table. Retry with --json.",
            None,
        );
    }
    let mut value = json!(detail);
    if matches!(query, Query::Doctor(_)) {
        let ok = detail.state == State::Ready;
        value["ok"] = ok.into();
        if !ok {
            report.note(
                "Check the listed states and the provider's local configuration.",
                None,
            );
        }
        return (value, !ok);
    }
    (value, false)
}
