//! The session's JSON-RPC calls, each one operation that owns its deadline, its request
//! until SCTP takes it, and its reply.

use std::collections::VecDeque;
use std::time::Instant;

use serde_json::Value;
use tokio::sync::oneshot;

use super::{CallError, MAX_MESSAGE_BYTES, RPC_TIMEOUT};
use crate::rpc::{self, RequestId, RpcError};

/// Where a call's answer goes.
pub(super) type Reply = oneshot::Sender<Result<Value, CallError>>;

/// Calls waiting to be sent or answered, in the order they were made.
pub(super) struct Calls {
    pending: VecDeque<PendingCall>,
    next_id: u64,
}

struct PendingCall {
    id: u64,
    /// When the call fails with [`CallError::Timeout`] if it has no answer yet.
    deadline: Instant,
    /// The encoded request until SCTP takes it.
    unsent: Option<String>,
    reply: Reply,
}

impl Default for Calls {
    fn default() -> Self {
        Self {
            pending: VecDeque::new(),
            // The device answers unparsable requests with id 0.
            next_id: 1,
        }
    }
}

impl Calls {
    /// Starts a call of `method` made at `now`.
    ///
    /// A request larger than one data channel message is answered with
    /// [`CallError::TooLarge`] at once, so it never holds up the calls behind it.
    pub(super) fn admit(&mut self, method: &str, params: &Value, reply: Reply, now: Instant) {
        let id = self.next_id;
        self.next_id += 1;
        let request = rpc::encode_request(RequestId(id), method, params);
        if request.len() > MAX_MESSAGE_BYTES {
            answer(
                reply,
                Err(CallError::TooLarge {
                    bytes: request.len(),
                }),
            );
            return;
        }
        self.pending.push_back(PendingCall {
            id,
            deadline: now + RPC_TIMEOUT,
            unsent: Some(request),
            reply,
        });
    }

    /// Fails the calls whose deadline has passed at `now`, and drops unsent calls whose
    /// caller stopped waiting, so neither is sent later.
    pub(super) fn expire(&mut self, now: Instant) {
        let pending = std::mem::take(&mut self.pending);
        for call in pending {
            if call.deadline <= now {
                answer(call.reply, Err(CallError::Timeout));
            } else if call.unsent.is_none() || !call.reply.is_closed() {
                self.pending.push_back(call);
            }
        }
    }

    /// Returns the earliest deadline of a pending call.
    pub(super) fn next_deadline(&self) -> Option<Instant> {
        self.pending.iter().map(|call| call.deadline).min()
    }

    /// Hands unsent requests to `write` in order until it refuses one, and returns whether
    /// any was taken.
    ///
    /// # Errors
    ///
    /// Returns the error of `write`.
    pub(super) fn flush<E>(
        &mut self,
        mut write: impl FnMut(&[u8]) -> Result<bool, E>,
    ) -> Result<bool, E> {
        let mut any_taken = false;
        for call in &mut self.pending {
            let Some(request) = &call.unsent else {
                continue;
            };
            if !write(request.as_bytes())? {
                break;
            }
            call.unsent = None;
            any_taken = true;
        }
        Ok(any_taken)
    }

    /// Passes the device's answer to the call with `id`, if it is still pending.
    pub(super) fn answer(&mut self, id: RequestId, outcome: Result<Value, RpcError>) {
        let RequestId(id) = id;
        let Some(index) = self.pending.iter().position(|call| call.id == id) else {
            tracing::debug!(id, "rpc answer for no pending call");
            return;
        };
        if let Some(call) = self.pending.remove(index) {
            answer(call.reply, outcome.map_err(CallError::Rpc));
        }
    }
}

fn answer(reply: Reply, outcome: Result<Value, CallError>) {
    // A caller that stopped waiting has no use for the answer.
    if reply.send(outcome).is_err() {
        tracing::debug!("rpc answer after its caller left");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use serde_json::json;

    /// A call that expires before SCTP takes it is answered with a timeout and never
    /// written, so a late clipboard write cannot take effect after its caller gave up.
    #[test]
    fn expired_calls_are_never_written() {
        let mut calls = Calls::default();
        let start = Instant::now();
        let (reply, mut answer) = oneshot::channel();
        calls.admit(
            "guestClipboardSet",
            &json!({"text": "secret"}),
            reply,
            start,
        );

        calls.expire(start + RPC_TIMEOUT);
        let mut written = 0;
        let result: Result<bool, std::convert::Infallible> = calls.flush(|_| {
            written += 1;
            Ok(true)
        });
        assert_that!(result, ok(eq(false)));
        assert_that!(written, eq(0));
        assert_that!(
            answer.try_recv(),
            ok(err(matches_pattern!(CallError::Timeout)))
        );
    }

    /// A call stays pending until its deadline, and the device's answer reaches the caller.
    #[test]
    fn answers_reach_pending_calls() {
        let mut calls = Calls::default();
        let start = Instant::now();
        let (reply, mut answer) = oneshot::channel();
        calls.admit("getVideoState", &json!({}), reply, start);
        calls.expire(start + RPC_TIMEOUT / 2);
        assert_that!(calls.next_deadline(), some(eq(start + RPC_TIMEOUT)));

        calls.answer(RequestId(1), Ok(json!({"ready": true})));
        assert_that!(answer.try_recv(), ok(ok(eq(&json!({"ready": true})))));
        assert_that!(calls.next_deadline(), none());
    }

    /// A request too large for one message is refused at once instead of blocking the
    /// requests behind it.
    #[test]
    fn oversized_requests_are_refused_at_admission() {
        let mut calls = Calls::default();
        let (reply, mut answer) = oneshot::channel();
        let text = "x".repeat(MAX_MESSAGE_BYTES);
        calls.admit(
            "guestClipboardSet",
            &json!({ "text": text }),
            reply,
            Instant::now(),
        );
        assert_that!(
            answer.try_recv(),
            ok(err(matches_pattern!(CallError::TooLarge { .. })))
        );
        assert_that!(calls.next_deadline(), none());
    }
}
