//! Decisions use only the injected Unix clock. The caller owns the session
//! lock and persists a successful claim before starting a collection.
use crate::{Error, Result};
use chrono::{DateTime, Datelike, NaiveDateTime, NaiveTime, TimeDelta};
use serde::{Deserialize, Serialize};

const MINUTE: u64 = 60_000;
const RETRY_MINUTES: [u64; 6] = [0, 1, 2, 4, 8, 15];

pub(crate) fn kst(ms: u64) -> Result<NaiveDateTime> {
    DateTime::from_timestamp_millis(ms.try_into().map_err(|_| Error::Clock)?)
        .and_then(|utc| utc.naive_utc().checked_add_signed(TimeDelta::hours(9)))
        // A timestamp on the bus has a year of four digits.
        .filter(|kst| kst.year() <= 9999)
        .ok_or(Error::Clock)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Schedule {
    Daily { at: String },
    Interval { seconds: u64 },
}

fn time(at: &str) -> Result<NaiveTime> {
    let parsed = NaiveTime::parse_from_str(at, "%H:%M").map_err(|_| Error::Invalid)?;
    if parsed.format("%H:%M").to_string() != at {
        return Err(Error::Invalid);
    }
    Ok(parsed)
}

fn interval(seconds: u64) -> Result<u64> {
    if seconds == 0 {
        return Err(Error::Invalid);
    }
    seconds.checked_mul(1000).ok_or(Error::Clock)
}

impl Schedule {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Daily { at } => time(at).map(|_| ()),
            Self::Interval { seconds } => kst(interval(*seconds)?).map(|_| ()),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Claims {
    pub paused: bool,
    last_ms: u64,
    daily_ms: Option<u64>,
    interval_ms: Option<u64>,
    blocks: usize,
}

impl Claims {
    fn check(&self, now_ms: u64) -> Result<NaiveDateTime> {
        if self.blocks >= RETRY_MINUTES.len() {
            return Err(Error::Invalid);
        }
        if now_ms < self.last_ms
            || self.daily_ms.is_some_and(|t| t > self.last_ms)
            || self.interval_ms.is_some_and(|t| t > self.last_ms)
        {
            return Err(Error::Clock);
        }
        kst(now_ms)
    }

    /// Heartbeat reports the scheduled slot even during a pause or backoff.
    pub fn scheduled(&self, schedule: &Schedule, now_ms: u64) -> Result<bool> {
        let now = self.check(now_ms)?;
        match schedule {
            Schedule::Daily { at } => {
                let previous = self.daily_ms.map(kst).transpose()?;
                Ok(now.time() >= time(at)? && previous.is_none_or(|t| t.date() != now.date()))
            }
            Schedule::Interval { seconds } => {
                let span = interval(*seconds)?;
                let ready = self.interval_ms.is_none_or(|t| now_ms - t >= span);
                if ready {
                    kst(now_ms.checked_add(span).ok_or(Error::Clock)?)?;
                }
                Ok(ready)
            }
        }
    }

    // check() must succeed before either subtraction or indexing.
    fn available(&self, now_ms: u64) -> bool {
        now_ms - self.last_ms >= RETRY_MINUTES[self.blocks] * MINUTE
    }

    pub fn due(&self, schedule: &Schedule, now_ms: u64, manual: bool) -> Result<bool> {
        if manual {
            self.check(now_ms)?;
            return Ok(true);
        }
        Ok(self.scheduled(schedule, now_ms)? && !self.paused && self.available(now_ms))
    }

    pub fn blocked(&mut self, now_ms: u64) -> Result<()> {
        self.check(now_ms)?;
        if !self.available(now_ms) {
            return Err(Error::Invalid);
        }
        let blocks = (self.blocks + 1).min(RETRY_MINUTES.len() - 1);
        kst(now_ms
            .checked_add(RETRY_MINUTES[blocks] * MINUTE)
            .ok_or(Error::Clock)?)?;
        self.last_ms = now_ms;
        self.blocks = blocks;
        Ok(())
    }

    pub fn claim(&mut self, schedule: &Schedule, now_ms: u64, manual: bool) -> Result<()> {
        if !self.due(schedule, now_ms, manual)? {
            return Err(Error::Invalid);
        }
        // Progress.last_tick_ms tracks both modes. These timestamps and
        // the retry counter belong exclusively to the scheduler.
        if manual {
            return Ok(());
        }
        match schedule {
            Schedule::Daily { .. } => self.daily_ms = Some(now_ms),
            Schedule::Interval { .. } => self.interval_ms = Some(now_ms),
        }
        self.last_ms = now_ms;
        self.blocks = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn restart(c: &Claims) -> Claims {
        serde_json::from_slice(&serde_json::to_vec(c).unwrap()).unwrap()
    }

    #[test]
    fn daily_kst_boundary_and_manual_claim_survive_restart() {
        let s: Schedule = serde_json::from_str(r#"{"mode":"daily","at":"00:15"}"#).unwrap();
        let midnight = 15 * 60 * MINUTE; // 15:00 UTC is the start of the next KST day.
        let slot = midnight + 15 * MINUTE;
        let mut c = Claims::default();
        c.claim(&s, midnight - 1, false).unwrap();
        assert!(!c.due(&s, midnight, false).unwrap());
        c.claim(&s, slot - 1, true).unwrap();
        assert!(c.due(&s, slot, false).unwrap());
        c.claim(&s, slot, true).unwrap();
        let mut c = restart(&c);
        assert!(c.due(&s, slot, false).unwrap());
        c.claim(&s, slot, false).unwrap();
        c.claim(&s, slot + 1, true).unwrap();
        assert!(!c.due(&s, slot + 2, false).unwrap());
        assert!(c.due(&s, slot + 24 * 60 * MINUTE, false).unwrap());
    }

    #[test]
    fn failed_preflight_only_delays_a_due_slot_and_success_resets_backoff() {
        let s = Schedule::Daily { at: "09:00".into() };
        let mut c = Claims::default();
        let mut now = 0;
        for wait in [1, 2, 4, 8, 15, 15] {
            assert!(c.due(&s, now, false).unwrap());
            c.blocked(now).unwrap();
            c = restart(&c);
            assert!(c.scheduled(&s, now).unwrap());
            now += wait * MINUTE;
            if c.last_ms > 0 {
                assert_eq!(c.due(&s, c.last_ms - 1, true), Err(Error::Clock));
            }
            assert!(c.due(&s, now - 1, true).unwrap());
            c.claim(&s, now - 1, true).unwrap();
            assert!(!restart(&c).due(&s, now - 1, false).unwrap());
        }
        c.paused = true;
        assert!(c.scheduled(&s, now).unwrap());
        assert!(restart(&c).due(&s, now, true).unwrap());
        assert_eq!(c.claim(&s, now, false), Err(Error::Invalid));
        c.paused = false;
        c.claim(&s, now, false).unwrap();
        assert!(!c.scheduled(&s, now).unwrap());
        let tomorrow = now + 24 * 60 * MINUTE;
        c.blocked(tomorrow).unwrap();
        assert!(c.due(&s, tomorrow + MINUTE, false).unwrap());
    }

    #[test]
    fn a_year_that_a_timestamp_cannot_hold_is_refused() {
        // 9999-12-31T23:59:59.999+09:00
        let last = 253_402_268_399_999;
        assert!(kst(last).is_ok());
        assert_eq!(kst(last + 1), Err(Error::Clock));
    }

    #[test]
    fn interval_deadline_and_clock_regression() {
        let s = Schedule::Interval { seconds: 30 };
        let mut c = Claims::default();
        c.claim(&s, 1, false).unwrap();
        assert_eq!(c.due(&s, 0, true), Err(Error::Clock));
        c.claim(&s, 2, true).unwrap();
        assert!(!restart(&c).due(&s, 30_000, false).unwrap());
        assert!(c.due(&s, 30_001, false).unwrap());
        assert_eq!(c.blocked(u64::MAX), Err(Error::Clock));
        assert_eq!(c.due(&s, u64::MAX, false), Err(Error::Clock));
    }

    #[test]
    fn schedule_requires_exact_fields_and_representable_times() {
        assert!(
            serde_json::from_str::<Schedule>(r#"{"mode":"daily","at":"09:00","seconds":30}"#)
                .is_err()
        );
        for at in ["24:00", "9:00", "09:60", "09:00:00", " 9:01"] {
            assert_eq!(
                Schedule::Daily { at: at.into() }.validate(),
                Err(Error::Invalid)
            );
        }
        assert_eq!(
            Schedule::Interval { seconds: 0 }.validate(),
            Err(Error::Invalid)
        );
        assert_eq!(
            Schedule::Interval { seconds: u64::MAX }.validate(),
            Err(Error::Clock)
        );
    }
}
