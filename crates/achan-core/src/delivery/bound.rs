//! Fixture and external writes reuse the read runner. Only the verified snapshot and
//! private stdin bytes cross the CLI boundary.
use super::*;
use crate::io::transport::{self, Program, Refusal};

pub type Launcher = fn(&Program, Vec<u8>) -> Option<Vec<u8>>;

pub(super) type Launch<'a> = &'a mut dyn FnMut(&Program, Vec<u8>) -> Option<Vec<u8>>;

pub(super) struct Bound<'a> {
    root: &'a Path,
    identity: String,
    input: Vec<u8>,
    fingerprint: &'a str,
    launch: Launch<'a>,
}

fn resolve(root: &Path, delivery: &Delivery) -> Result<Program> {
    const MARKER: &[u8] = b"achan-delivery/v1\n";
    let bytes = read_once(
        &root.join(".achan-delivery"),
        MARKER.len() as u64,
        RequestError::Io,
    )
    .map_err(|_| DeliveryMarker)?;
    if bytes != MARKER {
        return Err(DeliveryMarker);
    }
    transport::resolve(
        root,
        &delivery.provider,
        &delivery.account,
        &delivery.action,
    )
    .map_err(|e| match e {
        Refusal::Invalid => InvalidBinding,
        _ => Unbound,
    })
}

impl<'a> Bound<'a> {
    pub(super) fn new(
        root: &'a Path,
        delivery: &Delivery,
        raw: &[u8],
        fingerprint: &'a str,
        launch: Launch<'a>,
    ) -> Result<Self> {
        let plan = delivery.plan.as_ref().ok_or(UnsupportedBinding)?;
        if delivery.provider == "kakao" {
            return Err(UnsupportedBinding);
        }
        let identity = if let Some(e) = &delivery.external {
            e.binding.clone()
        } else {
            resolve(root, delivery)?.identity().to_owned()
        };
        // The request was parsed and inspected under the workspace lock.
        // Keep a private copy of the exact approved file contents, never a
        // filename for the subprocess to reopen.
        let request: Request = decode(raw, InvalidInput)?;
        let mut files = Vec::new();
        let mut budget = 64 * LIMIT;
        for attachment in &delivery.attachments {
            let bytes = read_once(
                &root.join("delivery/files").join(&attachment.name),
                budget,
                RequestError::Io,
            )
            .map_err(|_| UncleanAttachment)?;
            if digest(&bytes) != attachment.sha256 {
                return Err(Changed);
            }
            budget -= bytes.len() as u64;
            files.push(bytes);
        }
        let mut header = json!({
            "schema": transport::PROTOCOL, "provider":delivery.provider,
            "account":delivery.account, "operation":delivery.action,
            "operation_id":delivery.operation_id, "fingerprint":fingerprint,
            "adapter":plan.adapter, "recipients":delivery.recipients,
            "cc":delivery.cc, "body":request.body,
            "attachments":delivery.attachments.iter().zip(&files)
                .map(|(a,b)|json!({"name":a.name,"size":b.len(),"sha256":a.sha256})).collect::<Vec<_>>()
        });
        if let Some(e) = &delivery.external {
            header["external"] = json!(e.options);
        }
        let mut input = encode(&header)?;
        if input.len() as u64 > LIMIT {
            return Err(InvalidInput);
        }
        input.push(b'\n');
        for file in files {
            input.extend_from_slice(&file);
        }
        Ok(Self {
            root,
            identity,
            input,
            fingerprint,
            launch,
        })
    }

    fn current(&self, delivery: &Delivery) -> Result<Program> {
        if delivery.external.is_some() {
            let program = external::resolve(
                self.root,
                &delivery.provider,
                &delivery.account,
                &delivery.action,
            )?;
            if external::identity(&program, self.root)? != self.identity {
                return Err(Changed);
            }
            return Ok(program);
        }
        let program = resolve(self.root, delivery)?;
        if program.identity() != self.identity {
            return Err(Unbound);
        }
        Ok(program)
    }
}

impl Transport for Bound<'_> {
    fn before_intent(&self, delivery: &Delivery) -> Result<()> {
        self.current(delivery).map(drop)
    }

    fn attempt(&mut self, delivery: &Delivery) -> Result<Response> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Reply {
            schema: String,
            fingerprint: String,
            status: Response,
        }
        let program = self.current(delivery)?;
        let bytes = (self.launch)(&program, std::mem::take(&mut self.input)).ok_or(Held)?;
        if delivery.external.is_some() {
            self.current(delivery)?;
            return external::reply(&bytes, &delivery.operation_id, self.fingerprint);
        }
        let reply: Reply = decode(&bytes, Held)?;
        if reply.schema != "achan-write-result/v1" || reply.fingerprint != self.fingerprint {
            return Err(Held);
        }
        Ok(reply.status)
    }
}
