//! CPU usage over a direct connection to OS Services.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::discovery::Kind;
use crate::rpc::{METHOD_NOT_FOUND, RpcError};
use crate::session::{CallError, Session};

const PERIOD: Duration = Duration::from_secs(1);

/// How busy the computer said it was over the last second.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Load {
    share: f64,
    /// The sample comes after the request, even when the answer takes seconds to arrive.
    requested: Instant,
}

impl Load {
    /// Returns the share of all cores in use, from 0 to 1, for three seconds from the request.
    #[must_use]
    pub fn at(&self, now: Instant) -> Option<f64> {
        (now.saturating_duration_since(self.requested) <= 3 * PERIOD).then_some(self.share)
    }
}

/// Asks for one reading at a time and publishes fresh answers to [`Session::load`].
/// Returns at once for a JetKVM or once an older service refuses the call.
///
/// # Errors
///
/// Returns [`CallError`] if the session ends or the computer cannot answer.
pub async fn follow(session: &Session) -> Result<(), CallError> {
    if session.kind() != Kind::Computer {
        return Ok(());
    }
    loop {
        let requested = Instant::now();
        let share = match session.call("guestNumbers", json!({})).await {
            Ok(answer) => answer.get("load").and_then(Value::as_f64),
            Err(CallError::Rpc(RpcError {
                code: METHOD_NOT_FOUND,
                ..
            })) => return Ok(()),
            Err(CallError::Busy | CallError::Timeout) => None,
            Err(err) => return Err(err),
        };
        if let Some(share) = share {
            let load = Load { share, requested };
            if load.at(Instant::now()).is_some() {
                session.record_load(load);
            }
        }
        tokio::time::sleep_until((requested + PERIOD).into()).await;
    }
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;

    use super::*;

    /// Reading a report at the end of its three seconds does not extend its life.
    #[gtest]
    fn an_old_load_does_not_hold() {
        let requested = Instant::now();
        let load = Load {
            share: 0.95,
            requested,
        };
        let last = requested + Duration::from_secs(3);
        expect_that!(load.at(requested), some(eq(0.95)));
        expect_that!(load.at(last), some(eq(0.95)));
        expect_that!(load.at(last + Duration::from_nanos(1)), none());
    }
}
