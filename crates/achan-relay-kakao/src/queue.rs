//! Fixture-only dispatch. A session holds both locks throughout the transition.
//! The synced bus can supply packets, never the clock, trust or execution state.
use super::*;
use achan_core::delivery::queue::{self, QUEUE, Status, VerifiedRequest};
use std::io::Read;

#[cfg(test)]
use crate::queue_tests::relay_now;

#[cfg(not(test))]
fn relay_now() -> DateTime<chrono::Utc> {
    std::time::SystemTime::now().into()
}

#[derive(Serialize, Debug, Copy, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum QueueStatus {
    Pending,
    NotAuthorized,
    Refused,
    Held,
    InvalidResultSignature,
    Recorded,
    Published,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    schema: String,
    enabled: bool,
    account: String,
    response: Reply,
    observed_text: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reply {
    Confirmed,
    Refused,
    Timeout,
    Uncertain,
}

impl Fixture {
    fn attempt(&self, mut stdin: impl Read) -> Result<Status> {
        let mut text = String::new();
        stdin.read_to_string(&mut text)?;
        Ok(match self.response {
            Reply::Confirmed if self.observed_text.as_ref() == Some(&text) => Status::Confirmed,
            Reply::Refused => Status::Refused,
            _ => Status::Uncertain,
        })
    }
}

fn authorize(session: &Session, id: &str, bytes: &[u8]) -> Result<(VerifiedRequest, Fixture)> {
    session.verify_binding()?;
    let local = session.local();
    let root = local.parent().ok_or(Error::Isolation)?;
    let mut config = Runtime::load(root)?;
    let state = Progress::load(root, &mut config)?;
    let fixture: Fixture = serde_json::from_slice(
        &session
            .output(&local.join("queue.json"))?
            .ok_or(Error::Forbidden)?,
    )
    .map_err(|_| Error::Invalid)?;
    if fixture.schema != "achan-queue-fixture/v1"
        || !fixture.enabled
        || state.claims.paused
        || state.pending.is_some()
        || state.blocked.is_some()
        || !state.health.ready
        || state.health.pending_files != 0
        || state.health.failed_rooms != 0
        || state.health.heartbeat_at != time(state.last_tick_ms)?
        || state.health.last_cycle_finished.as_ref() != Some(&state.health.heartbeat_at)
    {
        return Err(Error::Forbidden);
    }
    // A synchronized heartbeat can veto a dispatch but cannot authorize one.
    let heartbeat: Value = serde_json::from_slice(
        &session
            .output(&session.bus().join("status/relay.json"))?
            .ok_or(Error::Expired)?,
    )
    .map_err(|_| Error::Invalid)?;
    if heartbeat["heartbeat_at"] != state.health.heartbeat_at
        || heartbeat["state"] != "running"
        || heartbeat["kakao"]["ready"] != true
    {
        return Err(Error::Expired);
    }
    let request =
        queue::verify_request(local, id, bytes, relay_now).map_err(|_| Error::Forbidden)?;
    if request.account != fixture.account {
        return Err(Error::Forbidden);
    }
    let room = config
        .rooms
        .iter()
        .find(|r| r.chat_id == request.target && r.managed && r.send_allowed)
        .ok_or(Error::Forbidden)?;
    let tick = config
        .ticks
        .iter()
        .find(|t| t.at_ms == state.last_tick_ms)
        .ok_or(Error::Expired)?;
    let scan = tick.scan(room)?;
    let target = Target {
        title: room.name.clone(),
        id: room.chat_id.clone(),
        window_id: scan.window_id,
        scan_id: scan.scan_id,
        now_ms: tick.at_ms,
    };
    let observed = Frames(&config, tick).observe(&target)?;
    let now = relay_now();
    let ms = u64::try_from(now.timestamp_millis()).map_err(|_| Error::Clock)?;
    if ms.saturating_sub(tick.at_ms) > 5000 {
        return Err(Error::Expired);
    }
    observed.verify_at(&target, ms)?;
    Ok((request, fixture))
}

/// Run one synthetic test send. The panel uses this exact path. A separate
/// fixture signer signs the local result before a subsequent call exports it.
pub fn dispatch(session: &Session, id: &str) -> Result<QueueStatus> {
    dispatch_checked(session, id, &mut |_| Ok(()))
}

pub(crate) fn dispatch_checked(
    session: &Session,
    id: &str,
    step: &mut impl FnMut(&str) -> Result<()>,
) -> Result<QueueStatus> {
    use QueueStatus::*;
    if !queue::valid_id(id) {
        return Ok(NotAuthorized);
    }
    session.verify_binding()?;
    let local = session.local().join(QUEUE);
    let bus = session.bus().join(QUEUE);
    let marker = local.join(format!("{id}.in-flight"));
    let result = local.join(format!("{id}.result.json"));
    let signature = local.join(format!("{id}.result.json.sig"));
    let destination = bus.join("results").join(format!("{id}.json"));
    if let Some(saved) = session.output(&marker)? {
        let Some(outcome) = session.output(&result)? else {
            return Ok(Held);
        };
        let fingerprint = std::str::from_utf8(&saved).map_err(|_| Error::Checkpoint)?;
        let status = [Status::Confirmed, Status::Refused, Status::Uncertain]
            .into_iter()
            .find(|s| queue::completion(id, fingerprint, *s).is_ok_and(|v| v == outcome))
            .ok_or(Error::Checkpoint)?;
        let Some(sig) = session.output(&signature)? else {
            return Ok(match status {
                Status::Confirmed => Recorded,
                Status::Refused => Refused,
                Status::Uncertain => Held,
            });
        };
        let Ok(packet) = queue::signed_result(session.local(), outcome, sig) else {
            return Ok(InvalidResultSignature);
        };
        step("before_result_publication")?;
        session.put(&destination, &packet, true, &mut || Ok(()))?;
        step("after_result_publication")?;
        return Ok(Published);
    }
    for path in [&result, &signature, &destination] {
        if session.output(path)?.is_some() {
            return Ok(Held);
        }
    }
    let source = bus.join("requests").join(format!("{id}.json"));
    let Some(bytes) = session.output(&source)? else {
        return Ok(Pending);
    };
    let Ok((request, _)) = authorize(session, id, &bytes) else {
        return Ok(NotAuthorized);
    };
    step("before_marker")?;
    session.install(&marker, request.fingerprint.as_bytes(), true, || {
        session.verify_binding()
    })?;
    step("after_marker")?;
    if session.output(&source)?.as_ref() != Some(&bytes) {
        return Ok(Held);
    }
    let Ok((current, driver)) = authorize(session, id, &bytes) else {
        return Ok(Held);
    };
    if current.fingerprint != request.fingerprint {
        return Ok(Held);
    }
    step("before_driver")?;
    let status = driver.attempt(current.text.as_bytes())?;
    step("after_driver")?;
    let outcome =
        queue::completion(id, &current.fingerprint, status).map_err(|_| Error::Invalid)?;
    session.put(&result, &outcome, true, &mut || Ok(()))?;
    step("after_result")?;
    Ok(match status {
        Status::Confirmed => Recorded,
        Status::Refused => Refused,
        Status::Uncertain => Held,
    })
}

/// Old requests and done files are evidence only. Neither can authorize a
/// verified dispatch or satisfy an authenticated completion.
pub fn legacy_evidence(session: &Session, name: &str) -> Result<(bool, bool)> {
    if !name.ends_with(".json")
        || name.len() > 128
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    {
        return Err(Error::Invalid);
    }
    session.verify_binding()?;
    let outbox = session.bus().join("outbox");
    let pending = session.output(&outbox.join("pending").join(name))?;
    if let Some(bytes) = &pending {
        let record: Value = serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
        if record["schema"] != "kakao-send/v1" {
            return Err(Error::Invalid);
        }
    }
    Ok((
        pending.is_some(),
        session.output(&outbox.join("done").join(name))?.is_some(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue_tests::{setup, sign};
    use QueueStatus::*;

    #[test]
    fn relay_queue_crash_points_never_repeat_the_driver() {
        for stop in [
            "before_marker",
            "after_marker",
            "before_driver",
            "after_driver",
            "after_result",
            "before_result_publication",
            "after_result_publication",
        ] {
            let (_sender, relay, keys, id) = setup();
            let local = relay.path().join("local/verified-v1");
            let mut calls = 0;
            let mut execute = |interrupt: bool| {
                let session = Session::acquire(relay.path()).unwrap();
                dispatch_checked(&session, &id, &mut |point| {
                    if point == "after_driver" {
                        assert!(local.join(format!("{id}.in-flight")).is_file());
                        calls += 1;
                    }
                    if interrupt && point == stop {
                        Err(Error::Storage)
                    } else {
                        Ok(())
                    }
                })
            };
            let publication = stop.ends_with("_publication");
            if publication {
                assert_eq!(execute(false), Ok(Recorded));
                sign(
                    keys.path(),
                    "relay",
                    "achan-kakao-result",
                    &local.join(format!("{id}.result.json")),
                );
            }
            assert_eq!(execute(true), Err(Error::Storage), "{stop}");
            let expected = match stop {
                "before_marker" | "after_result" => Recorded,
                _ if publication => Published,
                _ => Held,
            };
            assert_eq!(execute(false), Ok(expected), "{stop}");
            assert_eq!(execute(false), Ok(expected), "{stop}");
            assert_eq!(
                calls,
                usize::from(!matches!(stop, "after_marker" | "before_driver")),
                "{stop}"
            );
        }
    }

    #[test]
    fn relay_queue_revocation_after_marker_holds_without_a_call() {
        let (_sender, relay, keys, id) = setup();
        let session = Session::acquire(relay.path()).unwrap();
        let revoked = session.local().join("queue_revoked");
        let outcome = dispatch_checked(&session, &id, &mut |step| {
            if step == "after_marker" {
                fs::copy(keys.path().join("human.pub"), &revoked)?;
            }
            assert_ne!(step, "before_driver");
            Ok(())
        });
        assert_eq!(outcome, Ok(Held));
        fs::write(revoked, b"").unwrap();
        drop(session);
        assert_eq!(
            dispatch(&Session::acquire(relay.path()).unwrap(), &id),
            Ok(Held)
        );
    }
}
