#[path = "io/runner.rs"]
pub(crate) mod runner;

use achan_core::{
    Workspace,
    io::{Provider, State, kakao, read},
};
use serde_json::{Value, json};
use staix_cli_output::{MarkerName, Report};
use std::path::Path;

pub enum Query<'a> {
    List,
    Read(&'a str, &'a str, &'a str, bool),
    Collect(&'a str, bool),
    Stage(&'a str),
    Compare(&'a str, bool),
    Kakao(&'a crate::KakaoAction),
    Describe(&'a str, Option<&'a str>),
    Doctor(&'a str),
}

fn failure(report: &mut Report, code: &str, guidance: &str) -> (Value, bool) {
    report.bullet(MarkerName::Fail, guidance, false);
    (
        json!({"ok": false, "error": code,"reason":code,"message":guidance,"next":"achan io list --json"}),
        true,
    )
}

pub fn run(root: &Path, query: Query<'_>, report: &mut Report) -> (Value, bool) {
    let bound = matches!(
        query,
        Query::Read(.., true) | Query::Collect(_, true) | Query::Compare(_, true)
    );
    let label = if bound { "bound program" } else { "offline" };
    report.header("achan", "IO", Some(label));
    let transport = runner::Transport::select(root, bound);
    let selected = match query {
        Query::Read(provider, operation, source, _) => {
            return recorded(
                read::read(root, provider, operation, source, &transport),
                bound,
                report,
            );
        }
        Query::Collect(channel, _) => {
            return recorded(read::collect(root, channel, &transport), bound, report);
        }
        Query::Stage(handle) => return recorded(read::stage(root, handle), false, report),
        Query::Compare(key, _) => {
            return recorded(read::compare_source(root, key, &transport), bound, report);
        }
        Query::Kakao(action) => return offline(root, action, report),
        Query::List => None,
        Query::Describe(name, _) | Query::Doctor(name) => {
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
    if let Query::Describe(_, Some(name)) = query {
        let Some(row) = registry.resolve(provider, name) else {
            return failure(
                report,
                "unknown_operation",
                "Unknown operation for this provider. Check achan io describe without the filter.",
            );
        };
        report.section(provider.as_str(), Some(row.state.as_str()));
        report.kv(
            &[("Operation", row.operation.name), ("Live", row.live_route)],
            2,
            &Default::default(),
        );
        report.note(row.next, None);
        return (
            json!({"ok":true,"reason":row.state,"message":"Operation found. Discovery grants no access.",
            "next":row.next,"provider":provider,"state":row.state,"operations":[row],"truncated":false}),
            false,
        );
    }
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
                op.live_route.into(),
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
                "Live",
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
    value["next"] = detail.state.next().into();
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
        let state = if ok { State::Ready } else { detail.state };
        value["reason"] = json!(state);
        value["next"] = json!(state.next());
        value["message"] = json!(if ok {
            "Local replay is available."
        } else {
            "Live readiness is unverified."
        });
        report.note(state.next(), None);
        return (value, !ok);
    }
    (value, false)
}

const RUNTIME: &str = "Unsupported transport runtime. Check its kind, platform, protocol, helper version and program format. A provider command also needs HOME set to an absolute path.";

fn recorded(result: read::Result<read::Report>, bound: bool, report: &mut Report) -> (Value, bool) {
    use read::Error::*;
    let (value, failed, reason) = match result {
        Ok(summary) => (json!(summary), !summary.ok, summary.error),
        Err(error) => (
            json!({"ok":false, "error":error, "launches":0, "sources":[], "pairs":[]}),
            true,
            Some(error),
        ),
    };
    report.section("Recording", value["outcome"].as_str());
    let _ = report.line(&format!("  Helper calls  {}", value["launches"]));
    for (i, source) in value["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let _ = report.line(&format!(
            "  Source {}  Records {}  Added {}  {}",
            i + 1,
            source["count"],
            source["added"],
            source["error"].as_str().unwrap_or("ok"),
        ));
        // The intake above is committed, so this never changes the outcome.
        if let Some(cause) = source["cleanup"].as_str() {
            let advice = match cause {
                "unsafe" => {
                    "Check this source's checkpoint and history folder for links and unknown files."
                }
                "storage" => "Check this copy's free space and permissions.",
                "stale" => {
                    "Another program changed this source's checkpoint. Stop it before collecting again."
                }
                "mismatch" => {
                    "Current history is intact. Do not restore a backup. Move aside history files whose SHA-256 differs from their name. If all match, move aside any file that this tool did not write."
                }
                _ => {
                    "Keep the saved checkpoint. Restore only the damaged history pages from a backup."
                }
            };
            report.note(
                &format!(
                    "Records are saved. Old receipt history was not cleaned up ({cause}). {advice} The next changed collection retries."
                ),
                None,
            );
        }
        for handle in source["handles"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let _ = report.line(handle);
        }
    }
    if failed {
        let advice = match reason {
            Some(Unsafe) => "Check the isolated copy marker, paths and links.",
            Some(MissingGrant | MissingScope | Unverified) => {
                "Check recorded grants for the account and operation."
            }
            Some(ResourceDenied) => "Check access to the selected resource.",
            Some(SessionExpired) => "Check the recorded session status.",
            Some(Disabled | NotDeclared | MissingConfig | Excluded | Delegated | Unsupported) => {
                "Check the provider capabilities and managed sources."
            }
            Some(Timeout | OutputLimit | Runner) if bound => {
                "Check the bound program. Each page allows 5 seconds (30 seconds for a provider command), 1 MiB of output, exit code 0 and nothing on stderr."
            }
            Some(InvalidBinding) => {
                "Invalid operator/transports.json. Check the schema, operation names and duplicate enabled rows."
            }
            Some(BindingChanged) => {
                "The binding changed during the read, so nothing from this source was saved. Check operator/transports.json, then retry."
            }
            Some(Timeout | OutputLimit | Runner) => {
                "Check the recorded page size and helper limits."
            }
            Some(Unbound) => {
                "No enabled transport for this account and operation. Check operator/transports.json in the copy."
            }
            Some(UnsupportedRuntime) => RUNTIME,
            Some(ProgramDigest) => {
                "The bound program changed. Verify it and its SHA-256 before retrying."
            }
            Some(DownloadDigest) => {
                "Verify the provider download and its SHA-256, then retry with a corrected recording."
            }
            Some(Digest) => {
                "Check integrity. Restore the verified checkpoint, history and artifacts together."
            }
            Some(Conflict | Mismatch | Stale) => {
                "Reconcile the recording, reference and prior evidence."
            }
            Some(Storage) => "Check the copy's local storage and permissions.",
            _ => "Check the source, page sequence and artifact handle.",
        };
        report.bullet(
            MarkerName::Fail,
            value["error"].as_str().unwrap_or("failed"),
            false,
        );
        report.note(advice, None);
        // The advice above is for the first failed source only. A missing HOME
        // stops every provider command, so a later source must not hide it.
        if reason != Some(UnsupportedRuntime)
            && value["sources"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|source| source["error"] == json!(UnsupportedRuntime))
        {
            report.note(RUNTIME, None);
        }
    }
    (value, failed)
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
        ExportScanIncomplete => concat!(
            "Some exports were held. Run 'achan io kakao exports' and select a listed handle. ",
            "For either the 8 MiB file or 32 MiB scan limit, use a smaller isolated copy ",
            "with eligible files only. Keep the originals intact."
        ),
        CollectionRequired => {
            "Missing collection evidence. Run 'achan io kakao collect' and check the handle before staging."
        }
        SourceChanged => {
            "The source changed. Wait for stable bytes and verify the selection again."
        }
        AmbiguousIdentity => "Ambiguous identity. Check the earlier intake with matching bytes.",
        InvalidInput => "Invalid staging input. Check the selected message or export.",
        InvalidChannel => "Invalid intake channel. Check the configured inbox channels.",
        InvalidManifest => "Invalid manifest. Check its schema and item ID.",
        InvalidReceipt => "Invalid receipt history. Check each receipt record.",
        InvalidCursor => "Invalid cursor history. Check each sync cursor record.",
        MissingReceipt => "Missing receipt. Check the original intake history before staging.",
        MissingManifest => "Missing manifest. Locate the original item before staging.",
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
    value["message"] = "Local replay is unavailable.".into();
    value["next"] = advice.into();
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
            let mut held = false;
            for (label, count) in [
                ("Oversized captures", &value["captures"]["oversized"]),
                ("Captures over budget", &value["captures"]["over_budget"]),
                ("Exports held", &value["exports_held"]),
            ] {
                if count.as_u64().is_some_and(|n| n > 0) {
                    let _ = report.line(&format!("{label} {count}"));
                    held = true;
                }
            }
            if held {
                report.note(
                    concat!(
                        "Keep the originals intact. For the 8 MiB file or 32 MiB scan limit, ",
                        "rescan a smaller isolated copy containing only eligible files."
                    ),
                    None,
                );
            }
            for item in value["selections"].as_array().unwrap() {
                let _ = report.line(item.as_str().unwrap());
            }
            (value, false)
        }
        Err(e) => refusal(e, report, json!({})),
    }
}
