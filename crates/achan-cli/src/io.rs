use achan_core::{
    Workspace,
    io::{Provider, State, kakao},
};
use serde_json::{Value, json};
use staix_cli_output::{MarkerName, Report};
use std::path::Path;

pub enum Query<'a> {
    List,
    Kakao(&'a crate::KakaoAction),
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
        Query::Kakao(action) => return offline(root, action, report),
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
    let doctor = matches!(query, Query::Doctor(_));
    let mut ok = detail.state == State::Ready;
    if provider == Provider::Kakao && root.join(".achan-kakao").symlink_metadata().is_ok() {
        let decision = replay(root, registry.replay_state(), doctor, &mut value, report);
        ok = decision.is_ok();
        let state = decision.map_or_else(|e| json!(e), |()| json!(State::Ready));
        report.section("Local replay", state.as_str());
        value["replay"] = json!({"state": state, "runnable": ok});
        if doctor && let Err(e) = decision {
            return refusal(e, report, value);
        }
    }
    if doctor {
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

fn replay(
    root: &Path,
    state: State,
    doctor: bool,
    value: &mut Value,
    report: &mut Report,
) -> Result<(), kakao::Error> {
    if state != State::Ready {
        return Err(kakao::Error::Provider(state));
    }
    let health = kakao::health(root)?;
    if doctor {
        value["relay"] = json!(health);
        report.section("Relay", Some(health.heartbeat));
        for (k, v) in value["relay"].as_object().unwrap() {
            let display = v
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| v.to_string());
            let _ = report.line(&format!("{k}  {display}"));
        }
    }
    if health.rooms != "ok" {
        return Err(kakao::Error::Unavailable);
    }
    Ok(())
}

fn refusal(reason: kakao::Error, report: &mut Report, mut value: Value) -> (Value, bool) {
    use kakao::Error::*;
    let advice = match reason {
        Provider(_) => {
            "Check the Kakao provider, its skill, relay root and message.scan capability."
        }
        InvalidConfig => "Check workspace access and the provider configuration.",
        Isolation => "Unsafe input. Check the copy marker, directories and links.",
        Invalid => {
            "Invalid recording. Check the schema and the 8 MiB limit per input file and message batch."
        }
        Unavailable => "Incomplete selection. Check rooms and verified local files.",
        Mismatch => "Comparison failed. Check the reference index and cursor.",
        Conflict => "Conflicting evidence. Reconcile the saved records before continuing.",
        Stale => "Older recording. Check the collection clock.",
        CheckpointLimit => {
            "The checkpoint exceeds 8 MiB. Shorten the collection window or use a smaller isolated copy."
        }
        Storage => "Cannot access the recording. Check local files and permissions.",
    };
    report.bullet(MarkerName::Fail, advice, false);
    value["ok"] = false.into();
    value["error"] = json!(reason);
    value["reason"] = json!(reason);
    value["advice"] = advice.into();
    (value, true)
}

fn offline(root: &Path, action: &crate::KakaoAction, report: &mut Report) -> (Value, bool) {
    use crate::KakaoAction::*;
    let outcome = match action {
        Collect | Compare => kakao::collect(root, matches!(action, Compare)),
        Exports => kakao::exports(root),
        Stage { selection } => kakao::stage(root, selection),
    };
    match outcome {
        Ok(summary) => {
            let mut value = json!(summary);
            value["ok"] = true.into();
            report.section("Kakao", value["outcome"].as_str());
            if matches!(action, Collect | Compare) {
                let _ = report.line(&format!(
                    "Messages {}  Added {}  Incomplete {}",
                    value["messages"], value["added"], value["incomplete"]
                ));
            }
            for item in value["selections"].as_array().unwrap() {
                let _ = report.line(item.as_str().unwrap());
            }
            (value, false)
        }
        Err(e) => refusal(e, report, json!({})),
    }
}
