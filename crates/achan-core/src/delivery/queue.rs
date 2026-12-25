//! Synthetic, signed exchange. Only the two packet directories are shared.
//! Neither endpoint loads trust settings from the bus.
use super::*;
use crate::signature::{inspect_queue, inspect_trust, queue_trust, verify_queue};
use uuid::Uuid;

pub const QUEUE: &str = "verified-v1";
const RESULT_NAMESPACE: &str = "achan-kakao-result";

pub fn valid_id(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|v| {
        v.get_version_num() == 4 && v.get_variant() == uuid::Variant::RFC4122 && v.to_string() == id
    })
}

pub(super) fn prepared_id(path: &Path, mismatch: DeliveryError) -> Result<String> {
    if !present(path)? {
        return Ok(Uuid::new_v4().to_string());
    }
    let saved: Value = decode(&read(path, Held)?, Held)?;
    saved["delivery"]["queue_id"]
        .as_str()
        .filter(|id| valid_id(id))
        .map(str::to_owned)
        .ok_or(mismatch)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Packet {
    schema: String,
    id: String,
    request: Request,
    approval: String,
    signature: String,
}

pub struct VerifiedRequest {
    pub account: String,
    pub target: String,
    pub text: String,
    pub fingerprint: String,
    deadline: DateTime<Utc>,
}

/// Reconstruct the signed plan using the receiver's independent policy.
/// Do not open any file named by a packet.
pub fn verify_request(
    local: &Path,
    id: &str,
    bytes: &[u8],
    clock: impl FnOnce() -> DateTime<Utc>,
) -> Result<VerifiedRequest> {
    if !valid_id(id) || bytes.len() as u64 > LIMIT {
        return Err(InvalidInput);
    }
    let packet: Packet = decode(bytes, InvalidInput)?;
    let r = packet.request;
    if packet.schema != "achan-kakao-request/v1"
        || packet.id != id
        || r.provider != "kakao"
        || r.action != "message.send"
        || !r.attachments.is_empty()
        || !r.cc.is_empty()
        || r.recipients.len() != 1
        || r.body.contains('\0')
    {
        return Err(Unsupported);
    }
    let policy = Policy::local(local)?;
    let text = r.body.clone();
    let mut plan = Delivery::from_request(local, r, &policy, |_, _| None)?;
    if policy.principal != "human" || !plan.plan.as_ref().is_some_and(|p| p.verified_queue) {
        return Err(InvalidPolicy);
    }
    plan.queue_id = Some(id.into());
    let fingerprint = digest(&encode(&json!(plan))?);
    let proof = packet.approval.as_bytes();
    let signed: Approval = decode(proof, InvalidApproval)?;
    if signed.schema != "achan-approval/v1"
        || signed.surface != "human"
        || signed.operation_id != plan.operation_id
        || signed.fingerprint != fingerprint
    {
        return Err(InvalidApproval);
    }
    verify_queue(
        APPROVAL_NAMESPACE,
        "human",
        &local.join("queue_signers"),
        &local.join("queue_revoked"),
        packet.signature.as_bytes(),
        proof,
    )
    .map_err(|_| InvalidApproval)?;
    signed.authorize(&policy, &plan, clock())?;
    Ok(VerifiedRequest {
        account: plan.account,
        target: plan.recipients[0].clone(),
        text,
        fingerprint,
        deadline: instant(&signed.expires_at, InvalidApproval)?
            .min(instant(&plan.expires_at, InvalidInput)?),
    })
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Confirmed,
    Refused,
    Uncertain,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Completion {
    schema: String,
    id: String,
    fingerprint: String,
    status: Status,
}

pub fn completion(id: &str, fingerprint: &str, status: Status) -> Result<Vec<u8>> {
    encode(&Completion {
        schema: "achan-kakao-result/v1".into(),
        id: id.into(),
        fingerprint: fingerprint.into(),
        status,
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SignedResult {
    result: String,
    signature: String,
}

pub struct VerifiedResult(Completion);

fn verify_result(local: &Path, bytes: &[u8]) -> Result<VerifiedResult> {
    authenticate(local, bytes, verify_queue).map_err(|_| InvalidResult)
}

/// Keep local trust faults apart from faults in the evidence itself.
fn authenticate(
    local: &Path,
    bytes: &[u8],
    verify: impl Fn(&str, &str, &Path, &Path, &[u8], &[u8]) -> std::result::Result<(), RequestError>,
) -> std::result::Result<VerifiedResult, RequestError> {
    let malformed = |_| RequestError::Unattributed;
    let packet: SignedResult = decode(bytes, InvalidResult).map_err(malformed)?;
    let result = packet.result.as_bytes();
    verify(
        RESULT_NAMESPACE,
        "relay",
        &local.join("queue_signers"),
        &local.join("queue_revoked"),
        packet.signature.as_bytes(),
        result,
    )?;
    let value: Completion = decode(result, InvalidResult).map_err(malformed)?;
    if value.schema != "achan-kakao-result/v1" {
        return Err(RequestError::Unattributed);
    }
    Ok(VerifiedResult(value))
}

/// Only an independently signed, already persisted outcome may leave the relay.
pub fn signed_result(local: &Path, result: Vec<u8>, signature: Vec<u8>) -> Result<Vec<u8>> {
    let bytes = encode(&SignedResult {
        result: String::from_utf8(result).map_err(|_| InvalidResult)?,
        signature: String::from_utf8(signature).map_err(|_| InvalidResult)?,
    })?;
    verify_result(local, &bytes)?;
    Ok(bytes)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Intent {
    id: String,
    fingerprint: String,
    packet_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    deadline: Option<String>,
}

impl Intent {
    fn parse(bytes: &[u8], id: &str, fingerprint: &str) -> Result<Self> {
        let intent: Self = decode(bytes, Held)?;
        if intent.id != id || intent.fingerprint != fingerprint {
            return Err(Held);
        }
        Ok(intent)
    }
}

pub fn reconcile(intent: &Intent, result: &VerifiedResult) -> Result<Outcome> {
    if result.0.id != intent.id || result.0.fingerprint != intent.fingerprint {
        return Err(MismatchedResult);
    }
    match result.0.status {
        Status::Confirmed => Ok(Outcome::Simulated),
        Status::Refused => Err(Rejected),
        Status::Uncertain => Err(Held),
    }
}

struct Records {
    request: PathBuf,
    result: PathBuf,
    receipt: PathBuf,
    started: PathBuf,
    published: PathBuf,
}

impl Records {
    fn new(root: &Path, state: &Path, id: &str) -> Self {
        let queue = root.join("delivery/bus").join(QUEUE);
        let file = format!("{id}.json");
        Self {
            request: queue.join("requests").join(&file),
            result: queue.join("results").join(&file),
            receipt: state.join("receipt.json"),
            started: state.join("intent.json"),
            published: state.join("published.json"),
        }
    }

    /// Without an intent, any of these is evidence of an unexplained attempt.
    fn stray(&self) -> Result<bool> {
        for path in [&self.receipt, &self.published, &self.result, &self.request] {
            if present(path)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn intent(&self, id: &str, fingerprint: &str) -> Result<Option<Intent>> {
        if !present(&self.started)? {
            return Ok(None);
        }
        Intent::parse(&read(&self.started, Held)?, id, fingerprint).map(Some)
    }

    /// Local evidence wins over disappearance or substitution on the bus.
    /// The flag is true for the local receipt.
    fn evidence(&self) -> Result<Option<(bool, Vec<u8>)>> {
        if present(&self.receipt)? {
            return Ok(Some((true, read(&self.receipt, Held)?)));
        }
        if present(&self.result)? {
            return Ok(Some((false, read(&self.result, InvalidResult)?)));
        }
        Ok(None)
    }
}

/// Read stored evidence through the same checks as reconciliation. Write
/// nothing, not even the receipt that `send` would keep.
pub(super) fn settled(
    root: &Path,
    state: &Path,
    id: &str,
    fingerprint: &str,
) -> std::result::Result<(Evidence, Option<Status>), QueryError> {
    let refuse = |e| match e {
        RequestError::Configuration => QueryError::InvalidConfiguration,
        _ => QueryError::Unavailable,
    };
    let local = root.join("operator");
    let (signers, revoked) = (local.join("queue_signers"), local.join("queue_revoked"));
    // Without usable trust files, no result could count when it arrives.
    let trust = inspect_trust(&signers, &revoked).map_err(refuse)?;
    let records = Records::new(root, state, id);
    // An attempt stores its intent first. Read the intent last so that a
    // concurrent send cannot look like evidence without one.
    let mut evidence = stored(&records.receipt)?;
    if evidence.is_none() {
        evidence = stored(&records.result)?;
    }
    let stray = evidence.is_some()
        || stored(&records.published)?.is_some()
        || stored(&records.request)?.is_some();
    let Some(started) = stored(&records.started)? else {
        let evidence = if stray {
            Evidence::Invalid
        } else {
            Evidence::Missing
        };
        return Ok((evidence, None));
    };
    let Ok(intent) = Intent::parse(&started, id, fingerprint) else {
        return Ok((Evidence::Invalid, None));
    };
    let Some(bytes) = evidence else {
        return Ok((Evidence::Missing, None));
    };
    let result = authenticate(&local, &bytes, inspect_queue);
    // A verdict made while the trust files changed is no answer.
    if queue_trust(&signers, &revoked).map_err(refuse)? != trust {
        return Err(QueryError::Unavailable);
    }
    let result = match result {
        Ok(result) => result,
        Err(
            e
            @ (RequestError::Configuration | RequestError::VerifierUnavailable | RequestError::Io),
        ) => return Err(refuse(e)),
        Err(_) => return Ok((Evidence::Invalid, None)),
    };
    Ok(match reconcile(&intent, &result) {
        Err(MismatchedResult) => (Evidence::Mismatched, None),
        _ => (Evidence::Valid, Some(result.0.status)),
    })
}

fn text(path: &Path, error: DeliveryError) -> Result<String> {
    String::from_utf8(read(path, error)?).map_err(|_| error)
}

pub(super) fn publish_or_reconcile(
    root: &Path,
    name: &str,
    state: &Path,
    id: &str,
    fingerprint: &str,
    clock: Clock<'_>,
) -> Result<Outcome> {
    let dir = root.join("delivery");
    let local = root.join("operator");
    let bus = dir.join("bus");
    let queue = bus.join(QUEUE);
    let requests = queue.join("requests");
    let records = Records::new(root, state, id);
    let prior = if let Some(intent) = records.intent(id, fingerprint)? {
        if let Some((settled, bytes)) = records.evidence()? {
            let verified = verify_result(&local, &bytes)?;
            let decision = reconcile(&intent, &verified);
            if settled {
                return decision.map(|_| Outcome::Replayed);
            }
            if decision != Err(MismatchedResult) {
                publish(&records.receipt, &bytes)?;
            }
            return decision;
        }
        if let Some(end) = &intent.deadline
            && clock() >= instant(end, Held)?
        {
            return Err(WindowElapsed);
        }
        if matches_record(&records.published, &encode(&intent)?)? {
            return Err(Pending);
        }
        Some(intent)
    } else {
        if records.stray()? {
            return Err(Held);
        }
        None
    };
    // Recovery can finish an interrupted publication only with the identical
    // packet and fresh authorization. Never suggest a new operation here.
    let recovering = prior.is_some();
    let publish_packet = || {
        let approvals = dir.join("approvals");
        let packet = encode(&Packet {
            schema: "achan-kakao-request/v1".into(),
            id: id.into(),
            request: decode(
                &read(&dir.join("requests").join(name), InvalidInput)?,
                InvalidInput,
            )?,
            approval: text(&approvals.join(name), MissingApproval)?,
            signature: text(&approvals.join(format!("{name}.sig")), InvalidApproval)?,
        })?;
        let check = || {
            let verified = verify_request(&local, id, &packet, clock)?;
            if verified.fingerprint != fingerprint {
                return Err(Changed);
            }
            Ok(verified.deadline)
        };
        let intent = if let Some(old) = prior {
            if old.packet_digest != digest(&packet) {
                return Err(Held);
            }
            old
        } else {
            let new = Intent {
                id: id.into(),
                fingerprint: fingerprint.into(),
                packet_digest: digest(&packet),
                deadline: Some(check()?.to_rfc3339()),
            };
            publish(&records.started, &encode(&new)?)?;
            new
        };
        if !matches_record(&records.request, &packet)? {
            for path in [&bus, &queue, &requests] {
                ensure_dir(path)?;
            }
            check().map_err(|_| Held)?;
            publish(&records.request, &packet)?;
        }
        publish(&records.published, &encode(&intent)?)
    };
    publish_packet().map_err(|e| if recovering { Held } else { e })?;
    Err(Pending)
}
