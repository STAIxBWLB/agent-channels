//! One recorded Accessibility observation. The helper identity, signature
//! verdict and grants here are synthetic test inputs, never device evidence.
use crate::{Error, Result};
use serde::Deserialize;

const MAX_RESPONSE: usize = 4096;
pub(crate) const MAX_AGE_MS: u64 = 5000;
// SHA-256 of the literal ASCII bytes "synthetic-swift-ax-helper-v1".
const PIN: &str = "b75415d0f1a9d18eb043a97771a5c219a27d1671a36b714172328428926c9a20";

/// Expected selection and clock supplied independently of the driver response.
pub struct Target {
    pub title: String,
    pub id: String,
    pub window_id: u64,
    pub scan_id: u64,
    pub now_ms: u64,
}

pub trait Driver {
    fn observe(&mut self, target: &Target) -> Result<Observation>;
}

#[derive(Deserialize)]
struct Helper {
    identity: String,
    version: String,
    sha256: String,
    signature_valid: bool,
    // Require named fields. A positional array can otherwise decode as a struct.
    #[serde(flatten)]
    extra: std::collections::BTreeMap<String, serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    schema: String,
    operation: String,
    helper: Helper,
    accessibility: bool,
    automation: bool,
    scan_ok: bool,
    scan_id: u64,
    observed_ms: u64,
    matches: u32,
    title: String,
    id: String,
    window_id: u64,
    foreground: bool,
    focused: bool,
    protected_dialog: bool,
    send_enabled: bool,
    test_send_enabled: bool,
    mutations_enabled: bool,
    result: String,
}

pub struct Observation(Frame);

impl Observation {
    /// Validate the original frame, retaining the driver-level refusal contract.
    pub fn verify(&self, target: &Target) -> Result<()> {
        self.verify_at(target, target.now_ms)
            .map_err(|_| Error::Driver)
    }

    /// A later check never renews the five-second observation lifetime.
    pub fn verify_at(&self, target: &Target, now_ms: u64) -> Result<()> {
        let frame = &self.0;
        let helper = &frame.helper;
        if frame.send_enabled
            || frame.test_send_enabled
            || frame.mutations_enabled
            || frame.operation != "observe"
        {
            return Err(Error::Forbidden);
        }
        if frame.schema != "achan-kakao-swift-observation/v1"
            || frame.result != "observed"
            || helper.identity != "synthetic-swift-ax"
            || helper.version != "1.0.0"
            || helper.sha256 != PIN
            || !helper.signature_valid
        {
            return Err(Error::Helper);
        }
        if !frame.accessibility || !frame.automation {
            return Err(Error::Permission);
        }
        if frame.protected_dialog {
            return Err(Error::Protected);
        }
        if !frame.scan_ok
            || frame.scan_id == 0
            || frame.scan_id != target.scan_id
            || frame.observed_ms == 0
            || frame.matches != 1
            || frame.title != target.title
            || frame.id != target.id
            || frame.window_id == 0
            || frame.window_id != target.window_id
            || !frame.foreground
            || !frame.focused
        {
            return Err(Error::Selection);
        }
        if now_ms < target.now_ms {
            return Err(Error::Clock);
        }
        if now_ms.checked_sub(frame.observed_ms).ok_or(Error::Clock)? > MAX_AGE_MS {
            return Err(Error::Expired);
        }
        Ok(())
    }
}

pub struct FakeDriver(Option<Observation>);

impl FakeDriver {
    pub(crate) fn observe_checked(&mut self, target: &Target) -> Result<Observation> {
        let response = self.0.take().ok_or(Error::Driver)?;
        response.verify_at(target, target.now_ms)?;
        Ok(response)
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_RESPONSE || !bytes.trim_ascii_start().starts_with(b"{") {
            return Err(Error::Invalid);
        }
        let frame: Frame = serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
        if !frame.helper.extra.is_empty() {
            return Err(Error::Invalid);
        }
        for (field, limit) in [(&frame.title, 256), (&frame.id, 128)] {
            if field.len() > limit || field.trim().is_empty() || field.contains(char::is_control) {
                return Err(Error::Invalid);
            }
        }
        Ok(Self(Some(Observation(frame))))
    }
}

impl Driver for FakeDriver {
    fn observe(&mut self, target: &Target) -> Result<Observation> {
        // A refusal consumes the scan too. No follow-up action or fallback.
        self.observe_checked(target).map_err(|_| Error::Driver)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const FIXTURE: &[u8] = include_bytes!("../../../tests/fixtures/relay/driver.json");

    fn target() -> Target {
        Target {
            title: "Fixture A".into(),
            id: "fixture-alpha".into(),
            window_id: 7,
            scan_id: 1,
            now_ms: 10_000,
        }
    }

    #[test]
    fn single_observation_expires_and_cannot_move_to_another_scan() {
        let mut driver = FakeDriver::from_json(FIXTURE).unwrap();
        let mut expected = target();
        let obs = driver.observe(&expected).unwrap();
        assert!(driver.observe(&expected).is_err());
        assert_eq!(obs.verify_at(&expected, 9_999), Err(Error::Clock));
        assert_eq!(obs.verify_at(&expected, 14_900), Ok(()));
        assert_eq!(obs.verify_at(&expected, 14_901), Err(Error::Expired));
        expected.now_ms = 14_900;
        obs.verify(&expected).unwrap();
        expected.now_ms += 1;
        assert_eq!(obs.verify(&expected), Err(Error::Driver));
        expected = target();
        expected.scan_id += 1;
        assert!(obs.verify(&expected).is_err());
    }

    #[test]
    fn each_refusal_is_terminal_and_content_free() {
        for (field, bad) in [
            ("/schema", json!("unknown")),
            ("/operation", json!("send")),
            ("/operation", json!("test_send")),
            ("/operation", json!("save")),
            ("/helper/identity", json!("PRIVATE_ID")),
            ("/helper/version", json!("1.0.1")),
            ("/helper/sha256", json!("0".repeat(64))),
            ("/helper/signature_valid", json!(false)),
            ("/accessibility", json!(false)),
            ("/automation", json!(false)),
            ("/scan_ok", json!(false)),
            ("/scan_id", json!(2)),
            ("/observed_ms", json!(4999)),
            ("/observed_ms", json!(10001)),
            ("/matches", json!(0)),
            ("/matches", json!(2)),
            ("/title", json!("Fixture A ")),
            ("/id", json!("PRIVATE_ID")),
            ("/window_id", json!(8)),
            ("/foreground", json!(false)),
            ("/focused", json!(false)),
            ("/protected_dialog", json!(true)),
            ("/send_enabled", json!(true)),
            ("/test_send_enabled", json!(true)),
            ("/mutations_enabled", json!(true)),
            ("/result", json!("PRIVATE_FAILURE")),
        ] {
            let mut frame: Value = serde_json::from_slice(FIXTURE).unwrap();
            *frame.pointer_mut(field).unwrap() = bad;
            let mut driver = FakeDriver::from_json(&serde_json::to_vec(&frame).unwrap()).unwrap();
            assert!(
                matches!(driver.observe(&target()), Err(Error::Driver)),
                "{field}"
            );
            assert!(driver.0.is_none());
        }
    }

    #[test]
    fn bound_the_frame_and_reject_unrecognized_fields() {
        let invalid =
            |data: &[u8]| assert!(matches!(FakeDriver::from_json(data), Err(Error::Invalid)));
        let mut padded = FIXTURE.to_vec();
        padded.resize(MAX_RESPONSE, b' ');
        assert!(FakeDriver::from_json(&padded).is_ok());
        padded.push(b' ');
        invalid(&padded);
        invalid(&FIXTURE[..20]);
        let mut missing: Value = serde_json::from_slice(FIXTURE).unwrap();
        missing.as_object_mut().unwrap().remove("helper");
        invalid(&serde_json::to_vec(&missing).unwrap());
        let mut malformed: Value = serde_json::from_slice(FIXTURE).unwrap();
        malformed["helper"]["extra"] = json!("untrusted");
        invalid(&serde_json::to_vec(&malformed).unwrap());
        for (key, value) in [
            ("helper", json!(["synthetic-swift-ax", "1.0.0", PIN, true])),
            ("title", json!("x".repeat(257))),
            ("id", json!("x".repeat(129))),
            ("id", json!(" ")),
            ("follow_up", json!("send")),
            ("matches", json!(-1)),
        ] {
            let mut frame: Value = serde_json::from_slice(FIXTURE).unwrap();
            frame[key] = value;
            invalid(&serde_json::to_vec(&frame).unwrap());
        }
    }
}
