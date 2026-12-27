//! One explicitly selected external effect, isolated from simulation.
//! The operator owns the adapter and credentials. A reply only attests
//! submission to a provider. No local receipt proves recipient delivery.
use super::*;
use crate::io::{Provider, State, transport};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Options {
    pub subject: Option<String>,
    pub bcc: Vec<String>,
    pub silent: bool,
    pub disable_link_preview: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct External {
    pub options: Options,
    pub binding: String,
}

// Validate the reference adapter's envelope before the first durable
// attempt. Reject unprintable labels without restricting body text.
fn label(value: &str) -> bool {
    valid(value)
        && value.chars().all(|c| {
            c.is_ascii()
                || c.escape_debug().next() == Some(c)
                || unicode_normalization::char::is_combining_mark(c)
        })
}

pub(super) fn filename(name: &str) -> bool {
    single(name) && label(name) && !name.starts_with('.') && !name.contains('"')
}

fn mailbox(address: &str) -> bool {
    let Some((local, domain)) = address.split_once('@') else {
        return false;
    };
    domain.contains('.')
        && local.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_+-".contains(&b))
        })
        && domain.split('.').all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn positive_id(id: &str) -> bool {
    !id.is_empty() && !id.starts_with('0') && id.bytes().all(|b| b.is_ascii_digit())
}

impl Request {
    pub(super) fn validate(&self) -> Result<()> {
        if !valid(&self.operation_id)
            || !valid(&self.account)
            || self.recipients.is_empty()
            || !distinct(&self.recipients)
            || !distinct(&self.cc)
            || self.cc.iter().any(|cc| self.recipients.contains(cc))
            || self.body.trim().is_empty()
        {
            return Err(InvalidInput);
        }
        instant(&self.expires_at, InvalidInput)?;
        let Some(opts) = &self.external else {
            return if self.schema == "achan-delivery/v1" {
                Ok(())
            } else {
                Err(InvalidInput)
            };
        };
        if self.schema != "achan-delivery/v2"
            || self.body.contains('\0')
            || !label(&self.operation_id)
            || !label(&self.account)
            || !distinct(&opts.bcc)
            || !distinct(&self.attachments)
            || self.attachments.len() > 16
            || self.attachments.iter().any(|v| !filename(v))
        {
            return Err(InvalidInput);
        }
        let provider = Provider::parse(&self.provider)
            .filter(|provider| provider.outbound(&self.action))
            .ok_or(Unsupported)?;
        if !matches!(provider, Provider::Telegram) && (opts.silent || opts.disable_link_preview) {
            return Err(Unsupported);
        }
        if matches!(
            self.action.as_str(),
            "gmail.send" | "gmail.draft" | "mail.send" | "mail.draft"
        ) {
            let mut audience = HashSet::new();
            if !mailbox(&self.account)
                || !opts
                    .subject
                    .as_deref()
                    .is_some_and(|s| label(s) && !s.contains("=?"))
                || self
                    .recipients
                    .iter()
                    .chain(&self.cc)
                    .chain(&opts.bcc)
                    .any(|name| !mailbox(name) || !audience.insert(name.to_ascii_lowercase()))
            {
                return Err(InvalidInput);
            }
        } else if opts.subject.is_some()
            || !opts.bcc.is_empty()
            || !self.cc.is_empty()
            || self.recipients.len() != 1
        {
            return Err(Unsupported);
        } else if provider == Provider::Telegram {
            let chat = &self.recipients[0];
            if !positive_id(&self.account) || !positive_id(chat.strip_prefix('-').unwrap_or(chat)) {
                return Err(InvalidInput);
            }
            let caption = !self.attachments.is_empty();
            if self.attachments.len() > 1
                || (caption && opts.disable_link_preview)
                || self.body.chars().count() > if caption { 1024 } else { 4096 }
            {
                return Err(Unsupported);
            }
        } else {
            let chat = &self.recipients[0];
            if matches!(chat.as_str(), "." | "..")
                || !chat
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_:@.-".contains(&b))
            {
                return Err(InvalidInput);
            }
            if !self.attachments.is_empty() {
                return Err(Unsupported);
            }
        }
        Ok(())
    }
}

/// Keep sensitive request data on stdin. A local draft is not a prepared
/// delivery. Reusing an ID with other content cannot replace a stored plan.
pub fn compose(root: &Path, name: &str, raw: &[u8]) -> Result<Value> {
    request_name(name)?;
    if raw.len() as u64 > LIMIT || name.starts_with('.') {
        return Err(InvalidInput);
    }
    let request: Request = decode(raw, InvalidInput)?;
    request.validate()?;
    if request.external.is_none() {
        return Err(Unsupported);
    }
    if instant(&request.expires_at, InvalidInput)? <= Utc::now() {
        return Err(Expired);
    }
    let workspace = Workspace::load_unlinked(root).map_err(|_| InvalidInput)?;
    let dir = workspace.base.join("delivery");
    if crate::workspace::overlaps(&workspace.root, &dir) {
        return Err(InvalidInput);
    }
    let _lock = workspace.lock().map_err(|_| Held)?;
    ensure_dir(&dir)?;
    let requests = dir.join("requests");
    ensure_dir(&requests)?;
    let file = requests.join(name);
    if present(&file)? {
        stage::private(&file)?;
        if read(&file, Held)? != raw {
            return Err(Changed);
        }
    } else {
        if present(&Operation::parse(&dir, raw.to_owned())?.state)? {
            return Err(Held);
        }
        publish(&file, raw)?;
    }
    Ok(
        json!({"ok":true,"reason":"composed","message":"Saved a private local request. Nothing was submitted.",
        "next":"Review the exact request privately, then run achan prepare.",
        "recipients":request.recipients.len(),"cc":request.cc.len(),
        "bcc":request.external.as_ref().map(|v|v.bcc.len()),"attachments":request.attachments.len()}),
    )
}

pub(super) fn resolve(
    root: &Path,
    provider: &str,
    account: &str,
    action: &str,
) -> Result<transport::Program> {
    if read(&root.join("operator/external.enabled"), ExternalDisabled)? != b"achan-external/v1\n" {
        return Err(ExternalDisabled);
    }
    stage::private(&root.join("operator/external.enabled")).map_err(|_| ExternalDisabled)?;
    let key = Provider::parse(provider)
        .filter(|p| p.outbound(action))
        .ok_or(Unsupported)?;
    let registry = Workspace::io_registry(root).map_err(|_| InvalidPolicy)?;
    if !registry.resolve(key, action).is_some_and(|row| {
        row.live_route == "tool" && row.state == State::ReadinessUnknown && row.declared
    }) {
        return Err(Unsupported);
    }
    transport::outbound(root, provider, account, action).map_err(|e| match e {
        transport::Refusal::Invalid => InvalidBinding,
        _ => ExternalBinding,
    })
}

// Include the credential home and the checked workspace settings in the
// commitment, without writing them into the plan or exposing them in output.
pub(super) fn identity(program: &transport::Program, root: &Path) -> Result<String> {
    let settings = read_once(
        &root.join("workspace.config.yaml"),
        8 * LIMIT,
        RequestError::Io,
    )
    .map_err(|_| InvalidPolicy)?;
    let split = root.join("_meta/config/io.yaml");
    let io = if present(&split)? {
        Some(digest(
            &read_once(&split, 2 * LIMIT, RequestError::Io).map_err(|_| InvalidPolicy)?,
        ))
    } else {
        None
    };
    Ok(digest(&encode(&(
        root,
        program.identity(),
        program.env(),
        digest(&settings),
        io,
    ))?))
}

pub(super) fn reply(bytes: &[u8], operation_id: &str, fingerprint: &str) -> Result<Response> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply {
        schema: String,
        operation_id: String,
        fingerprint: String,
        status: String,
    }
    let r: Reply = decode(bytes, Held)?;
    if r.schema != "achan-provider-result/v1"
        || r.operation_id != operation_id
        || r.fingerprint != fingerprint
    {
        return Err(Held);
    }
    match r.status.as_str() {
        "submitted" => Ok(Response::Success),
        "rejected" => Ok(Response::Rejected),
        _ => Err(Held),
    }
}

pub(super) fn evidence(
    trace: &Trace<'_>,
    intent: Option<&[u8]>,
    result: Option<&[u8]>,
    receipt: Option<&[u8]>,
) -> (Evidence, Option<&'static str>) {
    if intent.is_none() && result.is_none() && receipt.is_none() {
        return (Evidence::Missing, None);
    }
    if intent.is_some() && intent == trace.intent().ok().as_deref() {
        if result.is_none() && receipt.is_none() {
            return (Evidence::Missing, Some("unknown"));
        }
        for status in ["submitted", "rejected", "unknown"] {
            if result.is_some()
                && result == trace.result(status).ok().as_deref()
                && receipt.is_some()
                && receipt == trace.receipt(status).ok().as_deref()
            {
                return (Evidence::Unsigned, Some(status));
            }
        }
    }
    (Evidence::Invalid, Some("unknown"))
}
