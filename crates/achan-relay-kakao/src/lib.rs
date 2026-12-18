//! Offline Kakao relay contract. No CLI entry point or device access.
//! The fixture feature exposes only the synthetic protocol on Unix.
#![cfg(all(unix, any(test, feature = "fixture")))]

mod bus;
mod driver;
mod session;

pub use bus::{RelayState, Snapshot};
pub use driver::{Driver, FakeDriver, Observation, Target};
pub use session::Session;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Driver,
    Isolation,
    Incumbent,
    Busy,
    Binding,
    Storage,
    Conflict,
}
pub type Result<T> = std::result::Result<T, Error>;

impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Storage
    }
}

#[cfg(test)]
#[path = "../tests/compat.rs"]
mod compat;
