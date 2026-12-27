use achan_core::delivery::{self, DeliveryError::*, Evidence, Outcome, QueryError, queue::Status};
use serde_json::{Value, json};
use staix_cli_output::{MarkerName, Report};
use std::{
    io::{self, IsTerminal, Read},
    path::{Path, PathBuf},
};

#[derive(clap::Subcommand)]
pub(super) enum Outbox {
    Stage {
        source: PathBuf,
        #[arg(long = "as")]
        name: Option<String>,
    },
    Compose {
        file: String,
    },
}

pub(super) fn outbox(root: &Path, command: &Outbox) -> Value {
    let result = match command {
        Outbox::Stage { source, name } => {
            delivery::stage::stage_copy(root, source, name.as_deref(), inspect)
        }
        Outbox::Compose { file } => {
            let mut bytes = Vec::new();
            if io::stdin().is_terminal()
                || io::stdin()
                    .lock()
                    .take(1024 * 1024 + 1)
                    .read_to_end(&mut bytes)
                    .is_err()
            {
                Err(InvalidInput)
            } else {
                delivery::compose(root, file, &bytes)
            }
        }
    };
    result.unwrap_or_else(|reason|{
        let next=match reason{
            UncleanAttachment=>"Check metadata on a separate copy with achan sanitize inspect.",
            Changed|Held=>"Keep the original and compare the existing request, file and local record.",
            Expired=>"Check the request expiration before preparing a new draft.",
            _=>"Check the workspace, source, outgoing basename and v2 request on private stdin.",
        };
        json!({"ok":false,"reason":reason,"message":"Could not stage the local outbox entry.","next":next})
    })
}

fn inspect(root: &Path, name: &Path) -> Option<Value> {
    serde_json::to_value(achan_sanitize::inspect(root, name).ok()?).ok()
}

/// Success means only that the query completed, whatever the evidence says.
pub fn settlement(root: &Path, file: &str, report: &mut Report) -> (Value, bool) {
    report.header("achan", "Settlement", None);
    let found = match delivery::settlement(root, file) {
        Ok(found) => found,
        Err(query) => {
            let guidance = match query {
                QueryError::InvalidInput => "Check the workspace and local request file.",
                QueryError::InvalidConfiguration => {
                    "Settlement unknown. Check workspace.config.yaml and the operator queue_signers and queue_revoked files."
                }
                QueryError::Unavailable => {
                    "Settlement unknown. Check access to the delivery state and ssh-keygen signature support."
                }
            };
            report.bullet(MarkerName::Fail, guidance, false);
            return (json!({"ok":false,"query":query,"error":guidance}), true);
        }
    };
    let (marker, message) = match (found.evidence, found.outcome) {
        (Evidence::Valid, Some(Status::Confirmed)) => {
            (MarkerName::Ok, "Signed evidence confirms delivery.")
        }
        (Evidence::Valid, Some(Status::Refused)) => {
            (MarkerName::Warn, "Signed evidence records a refusal.")
        }
        (Evidence::Valid, _) => (
            MarkerName::Warn,
            "Signed evidence leaves the outcome uncertain.",
        ),
        (Evidence::Missing, _) if found.intent => (
            MarkerName::Warn,
            "An attempt was recorded without settlement evidence.",
        ),
        (Evidence::Missing, _) => (MarkerName::Warn, "No attempt is recorded."),
        (Evidence::Invalid, _) => (
            MarkerName::Warn,
            "Stored records or their signature cannot be verified.",
        ),
        (Evidence::Mismatched, _) => (
            MarkerName::Warn,
            "Signed evidence identifies another request.",
        ),
        (Evidence::Unsigned, _) => (
            MarkerName::Warn,
            "Only unsigned local simulation records exist.",
        ),
    };
    let message = match found.submission {
        Some("submitted") => "The adapter reported submission. Delivery remains unconfirmed.",
        Some("rejected") => "The adapter reported rejection. Inspect the local record.",
        Some(_) => "Submission uncertain. Keep the operation ID and reconcile without retrying.",
        None => message,
    };
    report.bullet(marker, message, false);
    if let Some(fingerprint) = &found.fingerprint {
        report.kv(&[("Fingerprint", fingerprint)], 2, &Default::default());
    }
    let intent = if found.intent { "stored" } else { "missing" };
    let mut result = json!({
        "ok":true, "query":"complete", "intent":intent, "evidence":found.evidence,
        "outcome":found.outcome, "fingerprint":found.fingerprint
    });
    if let Some(value) = found.submission {
        result["submission"] = json!(value);
    }
    (result, false)
}

pub fn run(
    root: &Path,
    file: &str,
    send: bool,
    bound: bool,
    external: Option<&str>,
    report: &mut Report,
) -> (Value, bool) {
    report.header("achan", "Delivery", None);
    // Reconciliation can finish without invoking the selected launcher.
    let mut launched = false;
    let launch = |program: &achan_core::io::transport::Program, request| {
        launched = true;
        crate::provider_io::runner::launch(program, request, true).ok()
    };
    let result = if let Some(fp) = external {
        delivery::send_external(root, file, inspect, fp, launch)
    } else if bound {
        delivery::send_bound(root, file, inspect, launch)
    } else if send {
        delivery::send(root, file, inspect)
    } else {
        delivery::prepare(root, file, inspect)
    };
    match result {
        Ok((outcome, fingerprint)) => {
            let message = match outcome {
                Outcome::Submitted => {
                    "The adapter reported submission. Recipient delivery is unconfirmed."
                }
                Outcome::Prepared => "Prepared for separate human approval.",
                Outcome::Simulated if launched => "The bound fixture ran and reported success.",
                Outcome::Delegated if launched => {
                    "The bound fixture ran and reported a successful handoff."
                }
                Outcome::Simulated if bound => "Verified the signed queue result. No new attempt.",
                Outcome::Simulated => "Simulated once. No external delivery.",
                Outcome::Delegated => "Simulated owner handoff. No external delivery.",
                Outcome::Replayed => {
                    "Replayed a stored result. No new attempt or delivery confirmation."
                }
            };
            report.bullet(MarkerName::Ok, message, false);
            report.kv(&[("Fingerprint", &fingerprint)], 2, &Default::default());
            let mut data = json!({"ok":true, "outcome":outcome, "fingerprint":fingerprint});
            if external.is_some() {
                data["message"] = json!(message);
                data["reason"] = json!(outcome);
                data["next"] = json!("Use achan settlement with this request. Do not retry.");
            }
            (data, false)
        }
        Err(reason) => {
            let guidance = match reason {
                Pending => {
                    "Awaiting signed completion. Check the verified queue before taking further action."
                }
                WindowElapsed => {
                    "Approval window elapsed. Check relay evidence for an earlier attempt before taking further action."
                }
                InvalidResult => {
                    "Cannot authenticate the relay result. Check the result signature and local trust files."
                }
                MismatchedResult => {
                    "Relay result identifies another request. Reconcile the UUID and fingerprint."
                }
                ExternalDisabled => {
                    "External sending is disabled. Ask the operator to verify the explicit opt-in."
                }
                ExternalBinding => {
                    "Check the exact provider-send binding, program digest and runtime with the operator."
                }
                ExternalMode => {
                    "Check request version, --external and the exact signed --fingerprint. No fallback."
                }
                DeliveryMarker => {
                    "Missing or invalid delivery marker. Check .achan-delivery in the isolated workspace root."
                }
                InvalidBinding => {
                    "Invalid operator/transports.json. Check the schema, operation names and duplicate enabled rows."
                }
                Unbound => {
                    "Check operator/transports.json for one enabled fixture matching the provider, account and write operation. Verify the program, permissions, runtime and SHA-256."
                }
                InvalidInput => "Check the workspace and local request file.",
                InvalidPolicy => "Check the operator delivery policy.",
                UnsupportedBinding => {
                    "--bound requires a named v2 plan and does not support Kakao. Use plain send for v1 plans and Kakao."
                }
                Unsupported => {
                    "Check the action, target, grant, scopes, owner route, CC and attachment limits."
                }
                MissingCc => {
                    "CC does not match the delivery policy. Check required recipients and their order."
                }
                UncleanAttachment => "Cannot verify a clean report for every attachment.",
                NotPrepared => "Prepare this operation before requesting approval.",
                Changed => "The prepared request or policy changed. Prepare a new operation.",
                MissingApproval => "A separate signed human approval is required.",
                InvalidApproval => {
                    "Cannot verify human approval. Check the signature and local signer files. For the verified queue, check queue_signers and queue_revoked."
                }
                Expired => "The request or approval expired.",
                QuietHours => "Deferred during quiet hours. Approval expiry still applies.",
                QuietNotification => {
                    "Owner notification paused for quiet hours. Retry after quiet hours with a valid approval."
                }
                Rejected => "The recorded result is a refusal. Review the plan.",
                Deferred => "Delivery was deferred. Check the receipt.",
                NotificationDeferred => "The owner notification was deferred. Check the receipt.",
                Held if external.is_some() => {
                    "Submission uncertain. Keep the operation ID. Use achan settlement and do not retry."
                }
                Held if !send => {
                    "Operation on hold. Check local evidence and use send with the original operation ID to reconcile an existing intent."
                }
                Held => "Operation on hold. Check local evidence before taking further action.",
            };
            report.bullet(MarkerName::Fail, guidance, false);
            let mut data = json!({"ok":false,"reason":reason,"error":guidance});
            if external.is_some() {
                data["message"] = json!(guidance);
                data["next"] = json!("Check achan settlement before taking any further action.");
            }
            (data, true)
        }
    }
}
