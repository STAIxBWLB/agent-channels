//! Local preparation, simulation, verified queues and explicit external submissions.
//! Operator policy, executable bindings and trust files stay outside request drops.
mod bound;
mod external;
pub mod stage;
pub use bound::Launcher;
pub use external::compose;
pub mod queue;
use crate::{
    Error, RequestError, Workspace,
    import::sync_dir,
    io::write::{Adapter, Plan, Response, Rule},
    signature::{read_once, regular, verify},
    workspace::{check_path, single},
};
use chrono::{DateTime, TimeDelta, Timelike, Utc};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

const LIMIT: u64 = 1024 * 1024;
pub(crate) const APPROVAL_NAMESPACE: &str = "achan-delivery-approval";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryError {
    Pending,
    #[serde(rename = "held")]
    WindowElapsed,
    InvalidResult,
    MismatchedResult,
    InvalidInput,
    #[serde(rename = "invalid")]
    InvalidBinding,
    DeliveryMarker,
    ExternalDisabled,
    ExternalBinding,
    ExternalMode,
    Unbound,
    InvalidPolicy,
    Unsupported,
    #[serde(rename = "unsupported")]
    UnsupportedBinding,
    MissingCc,
    UncleanAttachment,
    NotPrepared,
    Changed,
    MissingApproval,
    InvalidApproval,
    Expired,
    QuietHours,
    QuietNotification,
    Deferred,
    NotificationDeferred,
    Rejected,
    Held,
}
use DeliveryError::*;
type Result<T> = std::result::Result<T, DeliveryError>;

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Prepared,
    Submitted,
    Simulated,
    Delegated,
    Replayed,
}

/// Why an inspection could not run. Never a statement about the delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryError {
    InvalidInput,
    InvalidConfiguration,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    Missing,
    Valid,
    Invalid,
    Mismatched,
    /// Local simulation records. Nothing independent vouches for them.
    Unsigned,
}

#[derive(Debug, PartialEq)]
pub struct Settlement {
    /// An attempt was recorded, whatever became of it.
    pub intent: bool,
    pub submission: Option<&'static str>,
    pub evidence: Evidence,
    /// Present only with valid evidence.
    pub outcome: Option<queue::Status>,
    pub fingerprint: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Request {
    #[serde(skip_serializing_if = "Option::is_none")]
    external: Option<external::Options>,
    schema: String,
    operation_id: String,
    provider: String,
    account: String,
    action: String,
    recipients: Vec<String>,
    cc: Vec<String>,
    body: String,
    attachments: Vec<String>,
    expires_at: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    schema: String,
    revision: String,
    principal: String,
    required_cc: Vec<String>,
    utc_offset_minutes: i32,
    quiet_hours: Quiet,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rules: Option<Vec<Rule>>,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
enum Quiet {
    Disabled(()),
    Window { start: String, end: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    schema: String,
    surface: String,
    operation_id: String,
    fingerprint: String,
    issued_at: String,
    expires_at: String,
}

#[derive(Serialize, Deserialize)]
struct Attachment {
    name: String,
    sha256: String,
    report: Value,
}

#[derive(Serialize, Deserialize)]
struct Delivery {
    #[serde(skip_serializing_if = "Option::is_none")]
    external: Option<external::External>,
    schema: String,
    operation_id: String,
    provider: String,
    account: String,
    action: String,
    recipients: Vec<String>,
    cc: Vec<String>,
    body_hash: String,
    attachments: Vec<Attachment>,
    expires_at: String,
    policy_revision: String,
    policy_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    plan: Option<Plan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    queue_id: Option<String>,
}

fn digest(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

fn encode(data: &impl Serialize) -> Result<Vec<u8>> {
    serde_json::to_vec(data).map_err(|_| InvalidInput)
}

fn read(path: &Path, error: DeliveryError) -> Result<Vec<u8>> {
    read_once(path, LIMIT, RequestError::Io).map_err(|_| error)
}

fn decode<T: DeserializeOwned>(bytes: &[u8], error: DeliveryError) -> Result<T> {
    if !bytes.trim_ascii_start().starts_with(b"{") {
        return Err(error);
    }
    serde_json::from_slice(bytes).map_err(|_| error)
}

fn valid(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn distinct(values: &[String]) -> bool {
    let mut seen = HashSet::new();
    values.len() <= 100 && values.iter().all(|s| valid(s) && seen.insert(s))
}

fn instant(s: &str, error: DeliveryError) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.to_utc())
        .map_err(|_| error)
}

fn minute(s: &str) -> Result<i32> {
    let (h, m) = s.split_once(':').ok_or(InvalidPolicy)?;
    if [h, m]
        .iter()
        .any(|v| v.len() != 2 || !v.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(InvalidPolicy);
    }
    let h: i32 = h.parse().map_err(|_| InvalidPolicy)?;
    let m: i32 = m.parse().map_err(|_| InvalidPolicy)?;
    if h > 23 || m > 59 {
        return Err(InvalidPolicy);
    }
    Ok(h * 60 + m)
}

impl Policy {
    fn load(root: &Path) -> Result<Self> {
        Self::local(&root.join("operator"))
    }

    fn local(dir: &Path) -> Result<Self> {
        let bytes = read(&dir.join("delivery.json"), InvalidPolicy)?;
        let policy: Self = decode(&bytes, InvalidPolicy)?;
        if !matches!(
            (policy.schema.as_str(), &policy.rules),
            ("achan-delivery-policy/v1", None) | ("achan-delivery-policy/v2", Some(_))
        ) || !valid(&policy.revision)
            || !valid(&policy.principal)
            || !policy
                .principal
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-@".contains(&c))
            || !distinct(&policy.required_cc)
            || !(-720..=840).contains(&policy.utc_offset_minutes)
        {
            return Err(InvalidPolicy);
        }
        if let Quiet::Window { start, end } = &policy.quiet_hours
            && minute(start)? == minute(end)?
        {
            return Err(InvalidPolicy);
        }
        Ok(policy)
    }

    fn is_quiet(&self, now: DateTime<Utc>) -> Result<bool> {
        let Quiet::Window { start, end } = &self.quiet_hours else {
            return Ok(false);
        };
        let (start, end) = (minute(start)?, minute(end)?);
        let local = (now.num_seconds_from_midnight() as i32 / 60 + self.utc_offset_minutes)
            .rem_euclid(1440);
        Ok(if start < end {
            (start..end).contains(&local)
        } else {
            local >= start || local < end
        })
    }
}

/// The CLI passes its in-process sanitizer. Only the private snapshot is
/// inspected. A submitted report can never substitute for an inspection.
pub type Inspector = fn(&Path, &Path) -> Option<Value>;

fn attachments(dir: &Path, names: Vec<String>, inspect: Inspector) -> Result<Vec<Attachment>> {
    if names.len() > 16 || !distinct(&names) {
        return Err(InvalidInput);
    }
    let mut budget = 64 * LIMIT;
    names
        .into_iter()
        .map(|name| {
            if !single(&name) {
                return Err(InvalidInput);
            }
            let ext = Path::new(&name)
                .extension()
                .and_then(|s| s.to_str())
                .ok_or(UncleanAttachment)?;
            if !matches!(
                ext.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "pdf" | "docx" | "pptx" | "xlsx"
            ) {
                return Err(UncleanAttachment);
            }
            let bytes = read_once(&dir.join("files").join(&name), budget, RequestError::Io)
                .map_err(|_| UncleanAttachment)?;
            budget -= bytes.len() as u64;
            let tmp = tempfile::tempdir_in(dir).map_err(|_| UncleanAttachment)?;
            let file = Path::new(&name);
            fs::write(tmp.path().join(file), &bytes).map_err(|_| UncleanAttachment)?;
            let report = inspect(tmp.path(), file)
                .filter(|r| r["contract"] == "doc-sanitize-report-v1" && r["clean"] == true)
                .ok_or(UncleanAttachment)?;
            Ok(Attachment {
                name,
                sha256: digest(&bytes),
                report,
            })
        })
        .collect()
}

impl Delivery {
    fn load(dir: &Path, name: &str, policy: &Policy, inspect: Inspector) -> Result<Self> {
        let bytes = read(&dir.join("requests").join(name), InvalidInput)?;
        Self::from_request(dir, decode(&bytes, InvalidInput)?, policy, inspect)
    }

    fn from_request(dir: &Path, r: Request, policy: &Policy, inspect: Inspector) -> Result<Self> {
        r.validate()?;
        if r.external.is_some() && policy.rules.is_none() {
            return Err(InvalidPolicy);
        }
        let plan = if let Some(rules) = &policy.rules {
            let bcc = r.external.as_ref().map_or(&[][..], |e| e.bcc.as_slice());
            let mut candidates = rules.iter().filter(|rule| {
                rule.bcc == bcc && rule.matches(&r.provider, &r.account, &r.action, &r.recipients)
            });
            let rule = candidates.next().ok_or(Unsupported)?;
            if candidates.next().is_some() {
                return Err(InvalidPolicy);
            }
            let plan = rule.plan(&r.provider, &r.account, &r.action, &r.recipients)?;
            if plan.verified_queue {
                if policy.principal != "human" {
                    return Err(InvalidPolicy);
                }
                if r.body.contains('\0') {
                    return Err(Unsupported);
                }
            }
            // In v2 required_cc applies only to mail. Every other adapter forbids CC.
            match plan.adapter {
                Adapter::Mail if r.cc != policy.required_cc => return Err(MissingCc),
                Adapter::Mail => {}
                Adapter::Text | Adapter::Notification if r.external.is_some() => {}
                Adapter::Upload if r.cc.is_empty() && r.attachments.len() == 1 => {}
                Adapter::Upload => return Err(Unsupported),
                _ if !r.cc.is_empty() || !r.attachments.is_empty() => return Err(Unsupported),
                _ => {}
            }
            Some(plan)
        } else {
            // Preserve the two original v1 simulations and their fingerprints.
            if !policy.required_cc.iter().all(|cc| r.cc.contains(cc)) {
                return Err(MissingCc);
            }
            match (r.provider.as_str(), r.action.as_str()) {
                ("kakao", "message.send")
                    if r.recipients.len() == 1 && r.cc.is_empty() && r.attachments.is_empty() => {}
                ("fixture", "mail.send") => {}
                _ => return Err(Unsupported),
            }
            None
        };
        let external = if let Some(options) = r.external {
            let root = dir.parent().ok_or(InvalidInput)?;
            let program = external::resolve(root, &r.provider, &r.account, &r.action)?;
            Some(external::External {
                options,
                binding: external::identity(&program, root)?,
            })
        } else {
            None
        };
        Ok(Self {
            external,
            schema: "achan-prepared/v1".into(),
            plan,
            queue_id: None,
            operation_id: r.operation_id,
            provider: r.provider,
            account: r.account,
            action: r.action,
            recipients: r.recipients,
            cc: r.cc,
            body_hash: digest(r.body.as_bytes()),
            attachments: attachments(dir, r.attachments, inspect)?,
            expires_at: r.expires_at,
            policy_revision: policy.revision.clone(),
            policy_hash: digest(&encode(policy)?),
        })
    }
}

impl Approval {
    fn verify(
        root: &Path,
        name: &str,
        policy: &Policy,
        delivery: &Delivery,
        fingerprint: &str,
    ) -> Result<Self> {
        let approvals = root.join("delivery/approvals");
        let path = approvals.join(name);
        if !present(&path)? {
            return Err(MissingApproval);
        }
        let bytes = read(&path, InvalidApproval)?;
        let approval: Self = decode(&bytes, InvalidApproval)?;
        if approval.schema != "achan-approval/v1"
            || approval.surface != "human"
            || approval.operation_id != delivery.operation_id
            || approval.fingerprint != fingerprint
        {
            return Err(InvalidApproval);
        }
        verify(
            APPROVAL_NAMESPACE,
            &policy.principal,
            &root.join("operator/allowed_signers"),
            &approvals.join(format!("{name}.sig")),
            &bytes,
        )
        .map_err(|_| InvalidApproval)?;
        Ok(approval)
    }

    fn authorize(&self, policy: &Policy, delivery: &Delivery, now: DateTime<Utc>) -> Result<()> {
        let issue = instant(&self.issued_at, InvalidApproval)?;
        let end = instant(&self.expires_at, InvalidApproval)?;
        if issue > now || end <= issue || end - issue > TimeDelta::minutes(15) {
            return Err(InvalidApproval);
        }
        if now >= end || now >= instant(&delivery.expires_at, InvalidInput)? {
            return Err(Expired);
        }
        if policy.is_quiet(now)? {
            return Err(QuietHours);
        }
        Ok(())
    }
}

fn present(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(_) => Err(Held),
    }
}

fn ensure_dir(dir: &Path) -> Result<()> {
    check_path(dir).map_err(|_| Held)?;
    if !present(dir)? {
        fs::create_dir(dir).map_err(|_| Held)?;
        sync_dir(dir.parent().ok_or(Held)?).map_err(|_| Held)?;
    }
    if !dir.is_dir() {
        return Err(Held);
    }
    Ok(())
}

fn publish(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().ok_or(Held)?;
    let mut tmp = NamedTempFile::new_in(dir).map_err(|_| Held)?;
    tmp.write_all(bytes).map_err(|_| Held)?;
    tmp.as_file().sync_all().map_err(|_| Held)?;
    tmp.persist_noclobber(path).map_err(|_| Held)?;
    sync_dir(dir).map_err(|_| Held)
}

// A missing or malformed record after intent must never be treated as permission
// to try again. A confirmed simulation can repair an interrupted receipt write.
fn matches_record(path: &Path, expected: &[u8]) -> Result<bool> {
    if !present(path)? {
        return Ok(false);
    }
    if read(path, Held)? != expected {
        return Err(Held);
    }
    Ok(true)
}

trait Transport {
    fn before_intent(&self, _delivery: &Delivery) -> Result<()> {
        Ok(())
    }

    fn attempt(&mut self, delivery: &Delivery) -> Result<Response>;
}

struct Simulation;
impl Transport for Simulation {
    fn attempt(&mut self, delivery: &Delivery) -> Result<Response> {
        Ok(delivery
            .plan
            .as_ref()
            .map_or(Response::Success, |plan| plan.response))
    }
}

type Clock<'a> = &'a dyn Fn() -> DateTime<Utc>;

/// The exact local records of one simulated attempt.
struct Trace<'a> {
    operation_id: &'a str,
    fingerprint: &'a str,
}

impl Trace<'_> {
    fn record(&self, schema: &str, status: &str) -> Result<Vec<u8>> {
        encode(&json!({
            "schema":schema, "operation_id":self.operation_id, "fingerprint":self.fingerprint, "status":status
        }))
    }

    fn intent(&self) -> Result<Vec<u8>> {
        self.record("achan-delivery-intent/v1", "in_flight")
    }

    fn result(&self, status: &str) -> Result<Vec<u8>> {
        self.record("achan-delivery-result/v1", status)
    }

    fn receipt(&self, status: &str) -> Result<Vec<u8>> {
        self.record("achan-delivery-receipt/v1", status)
    }
}

impl Delivery {
    /// In a recording the operator policy pins the expected response.
    fn expected(&self) -> Response {
        self.plan.as_ref().map_or(Response::Success, |p| p.response)
    }

    /// The status that a finished attempt records. An unknown one records none.
    fn final_status(&self) -> Option<&'static str> {
        let adapter = self.plan.as_ref().map(|plan| plan.adapter);
        match self.expected() {
            Response::Success if adapter == Some(Adapter::Handoff) => Some("delegated"),
            Response::Success => Some("simulated"),
            Response::Rejected => Some("rejected"),
            Response::Deferred if adapter == Some(Adapter::Notification) => {
                Some("notification_deferred")
            }
            Response::Deferred => Some("deferred"),
            Response::Unknown => None,
        }
    }
}

fn dispatch(
    state: &Path,
    delivery: &Delivery,
    fingerprint: &str,
    authorize: impl Fn() -> Result<()>,
    transport: &mut dyn Transport,
) -> Result<Outcome> {
    let trace = Trace {
        operation_id: &delivery.operation_id,
        fingerprint,
    };
    let intent = trace.intent()?;
    let intent_path = state.join("intent.json");
    let result_path = state.join("result.json");
    let receipt_path = state.join("receipt.json");
    let started = matches_record(&intent_path, &intent)?;
    let external = delivery.external.is_some();
    let mut reported = None;
    if !started {
        if present(&receipt_path)? || present(&result_path)? {
            return Err(Held);
        }
        authorize()?;
        transport.before_intent(delivery)?;
        publish(&intent_path, &intent)?;
        // The durable write can cross an expiry or quiet-hours boundary.
        authorize().map_err(|_| Held)?;
        let response = transport.attempt(delivery).unwrap_or(Response::Unknown);
        if external {
            reported = Some(match response {
                Response::Success => "submitted",
                Response::Rejected => "rejected",
                _ => "unknown",
            });
        } else if response == Response::Unknown || response != delivery.expected() {
            return Err(Held);
        }
    }
    // A changed result must never repair a receipt as success.
    let status = if external && started {
        let result = read(&result_path, Held)?;
        ["submitted", "rejected"]
            .into_iter()
            .find(|s| trace.result(s).is_ok_and(|bytes| bytes == result))
            .ok_or(Held)?
    } else if external {
        reported.ok_or(Held)?
    } else {
        delivery.final_status().ok_or(Held)?
    };
    let result = trace.result(status)?;
    let receipt = trace.receipt(status)?;
    if started {
        if !matches_record(&result_path, &result)? {
            return Err(Held);
        }
    } else {
        publish(&result_path, &result)?;
    }
    if !matches_record(&receipt_path, &receipt)? {
        // An unsigned provider response alone cannot repair an interrupted receipt.
        if external && started {
            return Err(Held);
        }
        publish(&receipt_path, &receipt)?;
    }
    match status {
        "unknown" => Err(Held),
        "submitted" if !started => Ok(Outcome::Submitted),
        "rejected" => Err(Rejected),
        "deferred" => Err(Deferred),
        "notification_deferred" => Err(NotificationDeferred),
        _ if started => Ok(Outcome::Replayed),
        "delegated" => Ok(Outcome::Delegated),
        _ => Ok(Outcome::Simulated),
    }
}

fn request_name(name: &str) -> Result<()> {
    if !single(name) || !valid(name) || !name.ends_with(".json") {
        return Err(InvalidInput);
    }
    Ok(())
}

struct Operation {
    raw: Vec<u8>,
    id: String,
    state: PathBuf,
}

impl Operation {
    // Only the operation ID selects evidence. Later edits to the request or
    // operator policy cannot establish whether an earlier attempt succeeded.
    fn parse(dir: &Path, raw: Vec<u8>) -> Result<Self> {
        #[derive(Deserialize)]
        struct Selector {
            operation_id: String,
        }
        let Selector { operation_id: id } = decode(&raw, InvalidInput)?;
        if !valid(&id) {
            return Err(InvalidInput);
        }
        let state = dir
            .join("state")
            .join(format!("{:x}", Sha256::digest(id.as_bytes())));
        check_path(&state).map_err(|_| Held)?;
        Ok(Self { raw, id, state })
    }
}

#[derive(Deserialize)]
struct Prepared {
    delivery: Delivery,
    fingerprint: String,
}

impl Prepared {
    fn parse(bytes: &[u8], operation_id: &str) -> Result<Self> {
        let saved: Self = decode(bytes, Held)?;
        let Self {
            delivery,
            fingerprint,
        } = &saved;
        if delivery.operation_id != operation_id
            || delivery.schema != "achan-prepared/v1"
            || digest(&encode(&json!(delivery))?) != *fingerprint
            || encode(&json!({"fingerprint":fingerprint,"delivery":delivery}))? != bytes
            || delivery.plan.as_ref().is_some_and(|p| p.verified_queue)
                != delivery.queue_id.is_some()
            || delivery
                .queue_id
                .as_deref()
                .is_some_and(|id| !queue::valid_id(id))
        {
            return Err(Held);
        }
        Ok(saved)
    }
}

/// Read a record for inspection, or None when it is missing. An entry whose
/// bytes cannot be read, such as a link or a directory, says nothing about
/// delivery, so it fails the query and never counts as a damaged record.
fn stored(path: &Path) -> std::result::Result<Option<Vec<u8>>, QueryError> {
    use QueryError::Unavailable;
    #[cfg(test)]
    tests::OPENED.with_borrow_mut(|opened| opened.push(path.to_owned()));
    // Check the parents first. No link may lead the read out of the workspace.
    check_path(path).map_err(|_| Unavailable)?;
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        found => found.map_err(|_| Unavailable)?,
    };
    let mut bytes = Vec::new();
    regular(path, RequestError::Io)
        .map_err(|_| Unavailable)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Unavailable)?;
    // A parent replaced by a link after the first check led somewhere else.
    // ponytail: a link that is gone again by now goes unseen. Closing that needs
    // directory handles, which the other file checks do not use either.
    check_path(path).map_err(|_| Unavailable)?;
    if bytes.len() as u64 > LIMIT {
        // No check accepts an empty record.
        bytes.clear();
    }
    Ok(Some(bytes))
}

/// Compare the records of a local simulation as a repeated `send` would,
/// without storing a missing receipt.
fn simulated(
    saved: &Prepared,
    intent: Option<&[u8]>,
    result: Option<&[u8]>,
    receipt: Option<&[u8]>,
) -> Evidence {
    let trace = Trace {
        operation_id: &saved.delivery.operation_id,
        fingerprint: &saved.fingerprint,
    };
    // None is a missing record and false a different one.
    let exact = |found: Option<&[u8]>, expected: Option<Result<Vec<u8>>>| {
        found.map(|bytes| matches!(expected, Some(Ok(own)) if own == bytes))
    };
    let status = saved.delivery.final_status();
    match (
        exact(intent, Some(trace.intent())),
        exact(result, status.map(|s| trace.result(s))),
        exact(receipt, status.map(|s| trace.receipt(s))),
    ) {
        (None | Some(true), None, None) => Evidence::Missing,
        (Some(true), Some(true), None | Some(true)) => Evidence::Unsigned,
        _ => Evidence::Invalid,
    }
}

/// Report what the stored records prove about one operation. This takes no
/// workspace lock because acquiring it creates files.
pub fn settlement(root: &Path, name: &str) -> std::result::Result<Settlement, QueryError> {
    settlement_checked(root, name, || {})
}

/// `during` runs once, after the last record was read and any trust files were
/// loaded, but before the judgment.
fn settlement_checked(
    root: &Path,
    name: &str,
    during: impl FnOnce(),
) -> std::result::Result<Settlement, QueryError> {
    use QueryError::{InvalidConfiguration, Unavailable};
    let input = |e| match e {
        InvalidInput => QueryError::InvalidInput,
        _ => Unavailable,
    };
    request_name(name).map_err(input)?;
    let root = root.canonicalize().map_err(|_| QueryError::InvalidInput)?;
    Workspace::load_unlinked(&root).map_err(|e| match e {
        Error::Io | Error::DropPathIo { .. } => Unavailable,
        _ => InvalidConfiguration,
    })?;
    let dir = root.join("delivery");
    let request = dir.join("requests").join(name);
    let raw = match stored(&request) {
        // No request can have a name that the file system does not accept.
        Err(_)
            if request
                .symlink_metadata()
                .is_err_and(|e| e.kind() == ErrorKind::InvalidFilename) =>
        {
            None
        }
        found => found?,
    }
    .ok_or(QueryError::InvalidInput)?;
    let Operation { id, state, .. } = Operation::parse(&dir, raw).map_err(input)?;
    // Open each record at most once and judge only these bytes. The plan comes
    // first because it names the bus records. An attempt stores its intent
    // before anything else, so the intent comes last: a concurrent send then
    // never looks like evidence without one.
    // ponytail: a missing plan is not read again. If `prepare` and an approved
    // `send` both finish before the last read, this one answer is `invalid`.
    let local = |file: &str| stored(&state.join(file));
    let saved = local("prepared.json")?.map(|plan| Prepared::parse(&plan, &id));
    let receipt = local("receipt.json")?;
    let result = local("result.json")?;
    let published = local("published.json")?.is_some();
    let recorded = receipt.is_some() || result.is_some() || published;
    let saved = match saved {
        Some(Ok(saved)) => saved,
        plan => {
            let intent = local("intent.json")?.is_some();
            during();
            let evidence = if plan.is_none() && !recorded && !intent {
                Evidence::Missing
            } else {
                Evidence::Invalid
            };
            return Ok(Settlement {
                intent,
                evidence,
                outcome: None,
                submission: None,
                fingerprint: None,
            });
        }
    };
    let mut submission = None;
    let (intent, evidence, outcome) = if saved.delivery.external.is_some() {
        let intent = local("intent.json")?;
        during();
        let trace = Trace {
            operation_id: &id,
            fingerprint: &saved.fingerprint,
        };
        let (evidence, status) = external::evidence(
            &trace,
            intent.as_deref(),
            result.as_deref(),
            receipt.as_deref(),
        );
        submission = status;
        (intent, evidence, None)
    } else if let Some(id) = saved.delivery.queue_id.as_deref() {
        let found = queue::Found::read(&root, &state, id, receipt, published)?;
        let intent = local("intent.json")?;
        let (evidence, outcome) = queue::settled(
            &root,
            id,
            &saved.fingerprint,
            &found,
            intent.as_deref(),
            during,
        )?;
        (intent, evidence, outcome)
    } else {
        let intent = local("intent.json")?;
        during();
        let evidence = simulated(
            &saved,
            intent.as_deref(),
            result.as_deref(),
            receipt.as_deref(),
        );
        (intent, evidence, None)
    };
    Ok(Settlement {
        intent: intent.is_some(),
        submission,
        evidence,
        outcome,
        fingerprint: Some(saved.fingerprint),
    })
}

fn run(
    root: &Path,
    name: &str,
    inspect: Inspector,
    clock: Clock<'_>,
    send: bool,
    launch: Option<bound::Launch<'_>>,
    external_fp: Option<&str>,
) -> Result<(Outcome, String)> {
    request_name(name)?;
    let root = root.canonicalize().map_err(|_| InvalidInput)?;
    let _lock = Workspace::load(&root)
        .map_err(|_| InvalidInput)?
        .lock()
        .map_err(|_| Held)?;
    let dir = root.join("delivery");
    let Operation {
        raw,
        id: operation_id,
        state,
    } = Operation::parse(&dir, read(&dir.join("requests").join(name), InvalidInput)?)?;
    let plan = state.join("prepared.json");
    let started = present(&state.join("intent.json"))?;
    if send && started {
        let Prepared {
            delivery,
            fingerprint,
        } = Prepared::parse(&read(&plan, Held)?, &operation_id)?;
        if external_fp.is_some_and(|fp| delivery.external.is_none() || fp != fingerprint) {
            return Err(Held);
        }
        let outcome = if let Some(id) = delivery.queue_id.as_deref() {
            queue::publish_or_reconcile(&root, name, &state, id, &fingerprint, clock)?
        } else {
            // Even if the intent disappears, this path cannot authorize a send.
            dispatch(
                &state,
                &delivery,
                &fingerprint,
                || Err(Held),
                &mut Simulation,
            )?
        };
        return Ok((outcome, fingerprint));
    }
    let policy = Policy::load(&root)?;
    let mut delivery = Delivery::from_request(&dir, decode(&raw, InvalidInput)?, &policy, inspect)?;
    // A mode change can invalidate the stored UUID before comparing plans.
    // Neither mismatch is evidence that a previous attempt did not run.
    let mismatch = if started { Held } else { Changed };
    if delivery.plan.as_ref().is_some_and(|p| p.verified_queue) {
        delivery.queue_id = Some(queue::prepared_id(&plan, mismatch)?);
    }
    let fingerprint = digest(&encode(&json!(delivery))?);
    let prepared = encode(&json!({"fingerprint":fingerprint, "delivery":delivery}))?;
    if prepared.len() as u64 > LIMIT {
        return Err(InvalidInput);
    }
    if present(&plan)? {
        if read(&plan, Held)? != prepared {
            return Err(mismatch);
        }
    } else {
        for file in ["intent.json", "result.json", "receipt.json"] {
            if present(&state.join(file))? {
                return Err(Held);
            }
        }
        if send {
            return Err(NotPrepared);
        }
    }
    if send
        && (delivery.external.is_some() != external_fp.is_some()
            || external_fp.is_some_and(|fp| fp != fingerprint || launch.is_none()))
    {
        return Err(ExternalMode);
    }
    let mut bound = launch
        .map(|launch| bound::Bound::new(&root, &delivery, &raw, &fingerprint, launch))
        .transpose()?;
    let outcome = if send && let Some(id) = delivery.queue_id.as_deref() {
        queue::publish_or_reconcile(&root, name, &state, id, &fingerprint, clock)?
    } else if send {
        let mut simulation = Simulation;
        dispatch(
            &state,
            &delivery,
            &fingerprint,
            || {
                // Re-read operator policy as well as the proof after publishing intent.
                let current = Policy::load(&root)?;
                if digest(&encode(&current)?) != delivery.policy_hash
                    || digest(&encode(&json!(Delivery::load(
                        &dir, name, &current, inspect
                    )?))?)
                        != fingerprint
                {
                    return Err(Changed);
                }
                let signed = Approval::verify(&root, name, &policy, &delivery, &fingerprint)?;
                match signed.authorize(&policy, &delivery, clock()) {
                    Err(QuietHours)
                        if delivery
                            .plan
                            .as_ref()
                            .is_some_and(|p| p.adapter == Adapter::Notification) =>
                    {
                        Err(QuietNotification)
                    }
                    other => other,
                }
            },
            match &mut bound {
                Some(transport) => transport,
                None => &mut simulation,
            },
        )?
    } else {
        if clock() >= instant(&delivery.expires_at, InvalidInput)? {
            return Err(Expired);
        }
        if !present(&plan)? {
            ensure_dir(&dir.join("state"))?;
            ensure_dir(&state)?;
            publish(&plan, &prepared)?;
        }
        Outcome::Prepared
    };
    Ok((outcome, fingerprint))
}

/// Freeze and fingerprint an offline request without issuing an approval.
pub fn prepare(root: &Path, name: &str, inspect: Inspector) -> Result<(Outcome, String)> {
    run(root, name, inspect, &Utc::now, false, None, None)
}

/// Execute an approved named plan through an explicitly selected fixture.
pub fn send_bound(
    root: &Path,
    name: &str,
    inspect: Inspector,
    mut launch: impl FnMut(&crate::io::transport::Program, Vec<u8>) -> Option<Vec<u8>>,
) -> Result<(Outcome, String)> {
    run(
        root,
        name,
        inspect,
        &Utc::now,
        true,
        Some(&mut launch),
        None,
    )
}

/// Simulate an approved request without selecting a provider executable.
pub fn send(root: &Path, name: &str, inspect: Inspector) -> Result<(Outcome, String)> {
    run(root, name, inspect, &Utc::now, true, None, None)
}

/// Only this entry point can select an external provider for an approved v2 request.
pub fn send_external(
    root: &Path,
    name: &str,
    inspect: Inspector,
    fingerprint: &str,
    mut launch: impl FnMut(&crate::io::transport::Program, Vec<u8>) -> Option<Vec<u8>>,
) -> Result<(Outcome, String)> {
    run(
        root,
        name,
        inspect,
        &Utc::now,
        true,
        Some(&mut launch),
        Some(fingerprint),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    thread_local! {
        /// Every path that an inspection on this thread tried to read.
        pub(super) static OPENED: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
    }

    struct Counter<'a> {
        dir: &'a Path,
        calls: usize,
        fail: bool,
    }

    impl Transport for Counter<'_> {
        fn attempt(&mut self, _: &Delivery) -> Result<Response> {
            let intent = read(&self.dir.join("intent.json"), Held)?;
            assert_eq!(decode::<Value>(&intent, Held)?["status"], "in_flight");
            assert!(!self.dir.join("result.json").exists());
            assert!(!self.dir.join("receipt.json").exists());
            self.calls += 1;
            if self.fail {
                Err(Held)
            } else {
                Ok(Response::Success)
            }
        }
    }

    fn sample() -> Delivery {
        Delivery {
            external: None,
            schema: "achan-prepared/v1".into(),
            operation_id: "one".into(),
            provider: "kakao".into(),
            account: "fixture".into(),
            action: "message.send".into(),
            recipients: vec!["room".into()],
            cc: vec![],
            body_hash: digest(b"example"),
            attachments: vec![],
            expires_at: "2026-12-18T00:15:00Z".into(),
            policy_revision: "one".into(),
            policy_hash: digest(b"policy"),
            plan: None,
            queue_id: None,
        }
    }

    #[test]
    fn replay_and_receipt_repair_never_repeat_an_attempt() {
        let tmp = crate::linkless_tempdir();
        let dir = tmp.path();
        let mut fake = Counter {
            dir,
            calls: 0,
            fail: false,
        };
        let d = sample();
        let first = dispatch(dir, &d, "original", || Ok(()), &mut fake);
        assert_eq!(first, Ok(Outcome::Simulated));
        let file = dir.join("receipt.json");
        let receipt = fs::read(&file).unwrap();
        let retry =
            |hash, fake: &mut Counter| dispatch(dir, &d, hash, || panic!("new attempt"), fake);
        assert_eq!(retry("original", &mut fake), Ok(Outcome::Replayed));
        assert_eq!(fs::read_dir(dir).unwrap().count(), 3);
        fs::remove_file(&file).unwrap();
        assert_eq!(retry("original", &mut fake), Ok(Outcome::Replayed));
        assert_eq!(fs::read(&file).unwrap(), receipt);
        assert_eq!(retry("other", &mut fake), Err(Held));
        fs::write(&file, b"{}").unwrap();
        assert_eq!(retry("original", &mut fake), Err(Held));
        fs::write(&file, receipt).unwrap();
        fs::remove_file(dir.join("intent.json")).unwrap();
        assert_eq!(retry("original", &mut fake), Err(Held));
        assert_eq!(fake.calls, 1);
    }

    #[test]
    fn interruption_before_or_after_an_attempt_holds_on_restart() {
        for reached_transport in [false, true] {
            let tmp = crate::linkless_tempdir();
            let dir = tmp.path();
            let mut fake = Counter {
                dir,
                calls: 0,
                fail: true,
            };
            let d = sample();
            let authorize = || {
                if !reached_transport && dir.join("intent.json").exists() {
                    Err(Expired)
                } else {
                    Ok(())
                }
            };
            assert_eq!(dispatch(dir, &d, "fp", authorize, &mut fake), Err(Held));
            assert!(dir.join("intent.json").exists());
            assert!(!dir.join("receipt.json").exists());
            fake.fail = false;
            assert_eq!(dispatch(dir, &d, "fp", || Ok(()), &mut fake), Err(Held));
            assert_eq!(fake.calls, usize::from(reached_transport));
        }
    }

    #[test]
    fn clock_crosses_expiry_during_commit_and_quiet_window_wraps_midnight() {
        let tmp = crate::linkless_tempdir();
        let dir = tmp.path();
        let mut policy = Policy {
            schema: "achan-delivery-policy/v1".into(),
            revision: "one".into(),
            principal: "human".into(),
            required_cc: vec![],
            rules: None,
            utc_offset_minutes: 540,
            quiet_hours: Quiet::Window {
                start: "22:00".into(),
                end: "06:00".into(),
            },
        };
        for (utc, quiet) in [
            ("2026-12-17T12:59:59Z", false),
            ("2026-12-17T13:00:00Z", true),
            ("2026-12-17T20:59:59Z", true),
            ("2026-12-17T21:00:00Z", false),
        ] {
            assert_eq!(
                policy.is_quiet(instant(utc, InvalidInput).unwrap()),
                Ok(quiet)
            );
        }
        policy.quiet_hours = Quiet::Disabled(());
        let d = sample();
        let approval = Approval {
            schema: "achan-approval/v1".into(),
            surface: "human".into(),
            operation_id: "one".into(),
            fingerprint: "fp".into(),
            issued_at: "2026-12-18T00:00:00Z".into(),
            expires_at: d.expires_at.clone(),
        };
        let last = instant(&d.expires_at, InvalidInput).unwrap();
        let clock = Cell::new(last - TimeDelta::seconds(1));
        let authorize = || approval.authorize(&policy, &d, clock.replace(last));
        let mut fake = Counter {
            dir,
            calls: 0,
            fail: false,
        };
        assert_eq!(dispatch(dir, &d, "fp", authorize, &mut fake), Err(Held));
        assert_eq!(fake.calls, 0);
    }
}
