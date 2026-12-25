//! Synthetic, signed exchange. Only the two packet directories are shared.
//! Neither endpoint loads trust settings from the bus.
use super::*;
use crate::signature::{inspect_queue, pipes, verify_queue, with_queue_trust};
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

/// What an inspection read about one attempt, except the intent.
pub(super) struct Found {
    evidence: Option<Vec<u8>>,
    /// Without an intent, any record is evidence of an unexplained attempt.
    stray: bool,
}

impl Found {
    /// Like `send`, look at the bus only while no local receipt settles it.
    pub(super) fn read(
        root: &Path,
        state: &Path,
        id: &str,
        receipt: Option<Vec<u8>>,
        published: bool,
    ) -> std::result::Result<Self, QueryError> {
        let records = Records::new(root, state, id);
        let evidence = match receipt {
            None => stored(&records.result)?,
            local => local,
        };
        let stray = evidence.is_some() || published || stored(&records.request)?.is_some();
        Ok(Self { evidence, stray })
    }
}

/// Judge bytes that were already read through the same checks as
/// reconciliation. Only the trust files are opened here.
pub(super) fn settled(
    root: &Path,
    id: &str,
    fingerprint: &str,
    found: &Found,
    started: Option<&[u8]>,
    during: impl FnOnce(),
) -> std::result::Result<(Evidence, Option<Status>), QueryError> {
    let local = root.join("operator");
    let judge = || {
        during();
        let Some(started) = started else {
            let evidence = if found.stray {
                Evidence::Invalid
            } else {
                Evidence::Missing
            };
            return Ok((evidence, None));
        };
        let Ok(intent) = Intent::parse(started, id, fingerprint) else {
            return Ok((Evidence::Invalid, None));
        };
        let Some(bytes) = &found.evidence else {
            return Ok((Evidence::Missing, None));
        };
        match authenticate(&local, bytes, inspect_queue) {
            Ok(result) => Ok(match reconcile(&intent, &result) {
                Err(MismatchedResult) => (Evidence::Mismatched, None),
                _ => (Evidence::Valid, Some(result.0.status)),
            }),
            Err(
                e @ (RequestError::Configuration
                | RequestError::VerifierUnavailable
                | RequestError::Io),
            ) => Err(e),
            Err(_) => Ok((Evidence::Invalid, None)),
        }
    };
    // Without usable trust files, no result could count when it arrives.
    with_queue_trust(
        pipes(),
        &local.join("queue_signers"),
        &local.join("queue_revoked"),
        judge,
    )
    .map_err(|e| match e {
        RequestError::Configuration => QueryError::InvalidConfiguration,
        _ => QueryError::Unavailable,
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

/// Change the workspace while an inspection runs.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};
    use tempfile::TempDir;

    const FILE: &str = "sample.json";

    struct Fixture {
        work: TempDir,
        keys: TempDir,
    }

    impl Fixture {
        fn new(queued: bool) -> Self {
            let temp = || tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap());
            let f = Self {
                work: temp().unwrap(),
                keys: temp().unwrap(),
            };
            for dir in ["operator", "delivery/requests"] {
                fs::create_dir_all(f.path(dir)).unwrap();
            }
            let config = include_bytes!("../../../../tests/fixtures/workspace.config.yaml");
            fs::write(f.path("workspace.config.yaml"), config).unwrap();
            let mut signers = String::new();
            for name in ["human", "relay"] {
                f.keygen(&["-t", "ed25519", "-N", "", "-C", "fixture", "-f", name]);
                let public = fs::read_to_string(f.keys.path().join(format!("{name}.pub")));
                signers.push_str(&format!("{name} {}", public.unwrap()));
            }
            fs::write(f.path("operator/queue_signers"), signers).unwrap();
            fs::write(f.path("operator/queue_revoked"), b"").unwrap();
            let policy = json!({
                "schema":"achan-delivery-policy/v2","revision":"one","principal":"human",
                "required_cc":[],"utc_offset_minutes":0,"quiet_hours":null,
                "rules":[{"provider":"kakao","account":"fixture","action":"message.send",
                    "targets":["fixture-alpha"],"enabled":true,"granted":true,
                    "owner":"direct","handoff":false,"response":"success",
                    "verified_queue":queued}]
            });
            fs::write(f.path("operator/delivery.json"), policy.to_string()).unwrap();
            let request = json!({
                "schema":"achan-delivery/v1","operation_id":"example-1","provider":"kakao",
                "account":"fixture","action":"message.send","recipients":["fixture-alpha"],
                "cc":[],"body":"SYNTHETIC_BODY","attachments":[],
                "expires_at":"2099-01-01T00:00:00Z"
            });
            fs::write(f.path("delivery/requests").join(FILE), request.to_string()).unwrap();
            f
        }

        fn path(&self, relative: &str) -> PathBuf {
            self.work.path().join(relative)
        }

        fn keygen(&self, args: &[&str]) {
            let status = Command::new("ssh-keygen")
                .current_dir(self.keys.path())
                .env("HOME", self.keys.path())
                .env_remove("SSH_AUTH_SOCK")
                .stdin(Stdio::null())
                .arg("-q")
                .args(args)
                .status();
            assert!(status.unwrap().success());
        }

        /// Prepare the plan and return its state directory and queue ID.
        fn prepare(&self) -> (PathBuf, Option<String>, String) {
            let (_, fingerprint) = prepare(self.work.path(), FILE, |_, _| None).unwrap();
            let states = fs::read_dir(self.path("delivery/state")).unwrap();
            let state = states
                .map(|entry| entry.unwrap().path())
                .find(|path| path.is_dir())
                .unwrap();
            let plan: Value =
                serde_json::from_slice(&fs::read(state.join("prepared.json")).unwrap()).unwrap();
            let id = plan["delivery"]["queue_id"].as_str().map(str::to_owned);
            (state, id, fingerprint)
        }

        fn completion(&self, id: &str, fingerprint: &str) -> Vec<u8> {
            let doc = completion(id, fingerprint, Status::Confirmed).unwrap();
            fs::write(self.keys.path().join("doc"), &doc).unwrap();
            self.keygen(&["-Y", "sign", "-f", "relay", "-n", RESULT_NAMESPACE, "doc"]);
            let signature = fs::read(self.keys.path().join("doc.sig")).unwrap();
            signed_result(&self.path("operator"), doc, signature).unwrap()
        }

        /// Inspect, and require that no record was opened twice.
        fn inspect(&self, during: impl FnOnce()) -> std::result::Result<Settlement, QueryError> {
            super::super::tests::OPENED.take();
            let mut runs = 0;
            let found = settlement_checked(self.work.path(), FILE, || {
                runs += 1;
                during();
            });
            assert_eq!(runs, 1, "stopped early: {:?}", found.err());
            let mut opened = super::super::tests::OPENED.take();
            // After the request, the plan comes first and the intent last.
            assert!(opened[1].ends_with("prepared.json"));
            assert!(opened.last().unwrap().ends_with("intent.json"));
            let receipt = |path: &PathBuf| path.ends_with("receipt.json") && path.exists();
            let result = |path: &PathBuf| path.parent().unwrap().ends_with("results");
            assert!(!opened.iter().any(receipt) || !opened.iter().any(result));
            let total = opened.len();
            opened.sort();
            opened.dedup();
            assert_eq!(opened.len(), total, "a record was opened twice");
            found
        }

        /// Delete every record in the middle, then require the same answer as
        /// from the untouched records.
        fn answer(&self, intent: bool, evidence: Evidence, outcome: Option<Status>) {
            let delivery = self.path("delivery");
            let aside = self.keys.path().join("aside");
            for change in [false, true] {
                let found = self.inspect(|| {
                    if change {
                        fs::rename(&delivery, &aside).unwrap();
                    }
                });
                let found = found.unwrap();
                assert_eq!(
                    (found.intent, found.evidence, found.outcome),
                    (intent, evidence, outcome)
                );
            }
            fs::rename(aside, delivery).unwrap();
        }

        /// A trust file that changes or disappears leaves no verdict.
        fn trust_changes(&self) {
            for file in ["operator/queue_signers", "operator/queue_revoked"] {
                let path = self.path(file);
                let saved = fs::read(&path).unwrap();
                let changed = [saved.clone(), b"# changed\n".to_vec()].concat();
                let changes: [&dyn Fn(); 3] = [
                    &|| fs::write(&path, &changed).unwrap(),
                    &|| fs::remove_file(&path).unwrap(),
                    &|| {
                        fs::remove_file(&path).unwrap();
                        fs::create_dir(&path).unwrap();
                    },
                ];
                for change in changes {
                    assert_eq!(self.inspect(change).err(), Some(QueryError::Unavailable));
                    let _ = fs::remove_dir(&path);
                    fs::write(&path, &saved).unwrap();
                }
            }
        }
    }

    #[test]
    fn queue_verdicts_use_one_reading_and_unchanged_trust() {
        use Evidence::{Invalid, Missing, Valid};
        let f = Fixture::new(true);
        f.answer(false, Missing, None);
        let (state, id, fingerprint) = f.prepare();
        let id = id.unwrap();
        f.answer(false, Missing, None);
        f.trust_changes();

        let signed = f.completion(&id, &fingerprint);
        let results = f.path("delivery/bus/verified-v1/results");
        fs::create_dir_all(&results).unwrap();
        let packet = results.join(format!("{id}.json"));
        fs::write(&packet, &signed).unwrap();
        f.answer(false, Invalid, None);
        f.trust_changes();

        let intent = state.join("intent.json");
        fs::write(&intent, b"{}").unwrap();
        f.answer(true, Invalid, None);
        f.trust_changes();

        let started = Intent {
            id,
            fingerprint,
            packet_digest: digest(b"packet"),
            deadline: None,
        };
        fs::write(&intent, encode(&started).unwrap()).unwrap();
        f.answer(true, Valid, Some(Status::Confirmed));
        f.trust_changes();

        fs::write(state.join("receipt.json"), &signed).unwrap();
        f.answer(true, Valid, Some(Status::Confirmed));
        fs::remove_file(state.join("receipt.json")).unwrap();

        fs::remove_file(&packet).unwrap();
        f.answer(true, Missing, None);
        f.trust_changes();

        fs::write(state.join("prepared.json"), b"{}").unwrap();
        f.answer(true, Invalid, None);
    }

    #[test]
    fn simulated_verdicts_use_one_reading() {
        let f = Fixture::new(false);
        let (state, id, fingerprint) = f.prepare();
        assert_eq!(id, None);
        f.answer(false, Evidence::Missing, None);
        let trace = Trace {
            operation_id: "example-1",
            fingerprint: &fingerprint,
        };
        fs::write(state.join("intent.json"), trace.intent().unwrap()).unwrap();
        f.answer(true, Evidence::Missing, None);
        let plan = fs::read(state.join("prepared.json")).unwrap();
        let saved = Prepared::parse(&plan, "example-1").unwrap();
        let status = saved.delivery.final_status().unwrap();
        fs::write(state.join("result.json"), trace.result(status).unwrap()).unwrap();
        f.answer(true, Evidence::Unsigned, None);
        fs::write(state.join("receipt.json"), trace.receipt(status).unwrap()).unwrap();
        f.answer(true, Evidence::Unsigned, None);
    }
}
