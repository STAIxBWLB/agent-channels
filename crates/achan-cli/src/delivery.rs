use achan_core::delivery::{self, DeliveryError::*, Outcome};
use serde_json::{Value, json};
use staix_cli_output::{MarkerName, Report};
use std::path::Path;

fn inspect(root: &Path, name: &Path) -> Option<Value> {
    serde_json::to_value(achan_sanitize::inspect(root, name).ok()?).ok()
}

pub fn run(root: &Path, file: &str, send: bool, bound: bool, report: &mut Report) -> (Value, bool) {
    report.header("achan", "Delivery", None);
    // Reconciliation can finish without invoking the selected launcher.
    let mut launched = false;
    let result = if bound {
        delivery::send_bound(root, file, inspect, |program, request| {
            launched = true;
            crate::provider_io::runner::launch(&program.path(), request, true).ok()
        })
    } else if send {
        delivery::send(root, file, inspect)
    } else {
        delivery::prepare(root, file, inspect)
    };
    match result {
        Ok((outcome, fingerprint)) => {
            let message = match outcome {
                Outcome::Prepared => "Prepared for separate human approval.",
                Outcome::Simulated if launched => "The bound fixture ran and reported success.",
                Outcome::Delegated if launched => {
                    "The bound fixture ran and reported a successful handoff."
                }
                Outcome::Simulated if bound => "Verified the signed queue result. No new attempt.",
                Outcome::Simulated => "Simulated once. No external delivery.",
                Outcome::Delegated => "Simulated owner handoff. No external delivery.",
                Outcome::Replayed => "Verified an existing result. No new attempt.",
            };
            report.bullet(MarkerName::Ok, message, false);
            report.kv(&[("Fingerprint", &fingerprint)], 2, &Default::default());
            (
                json!({"ok":true, "outcome":outcome, "fingerprint":fingerprint}),
                false,
            )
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
                Held if !send => {
                    "Operation on hold. Check local evidence and use send with the original operation ID to reconcile an existing intent."
                }
                Held => "Operation on hold. Check local evidence before taking further action.",
            };
            report.bullet(MarkerName::Fail, guidance, false);
            (json!({"ok":false,"reason":reason,"error":guidance}), true)
        }
    }
}
