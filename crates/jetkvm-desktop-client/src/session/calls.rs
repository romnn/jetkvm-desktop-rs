//! The session's JSON-RPC calls, each one operation that owns its deadline, its request
//! until SCTP takes it, and its reply.

use std::collections::VecDeque;
use std::time::Instant;

use serde_json::Value;
use tokio::sync::{OwnedSemaphorePermit, oneshot};

use super::{CallError, MAX_MESSAGE_BYTES, RPC_TIMEOUT};
use crate::rpc::{self, RequestId, RpcError};

/// Where a call's answer goes.
pub(super) type Reply = oneshot::Sender<Result<Value, CallError>>;

/// Calls waiting to be sent or answered, in the order they were made, which is also the
/// order of their deadlines.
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
    waiting: Option<Waiting>,
}

struct Waiting {
    reply: Reply,
    #[expect(
        dead_code,
        reason = "held, never read: the finished call makes room for another request"
    )]
    permit: OwnedSemaphorePermit,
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
    /// Starts a call of `method` made at `now`, which holds `permit` until it is answered or
    /// expires.
    ///
    /// A request larger than one data channel message is answered with
    /// [`CallError::TooLarge`] at once, so it never holds up the calls behind it.
    pub(super) fn admit(
        &mut self,
        method: &str,
        params: &Value,
        reply: Reply,
        permit: OwnedSemaphorePermit,
        now: Instant,
    ) {
        self.enqueue(method, params, Some(Waiting { reply, permit }), now);
    }

    /// Queues a release during graceful close, when only its delivery matters.
    pub(super) fn release(&mut self, method: &str, params: &Value, now: Instant) {
        self.enqueue(method, params, None, now);
    }

    pub(super) fn has_unsent(&self) -> bool {
        self.pending.iter().any(|call| call.unsent.is_some())
    }

    fn enqueue(&mut self, method: &str, params: &Value, waiting: Option<Waiting>, now: Instant) {
        let id = self.next_id;
        self.next_id += 1;
        let request = rpc::encode_request(RequestId(id), method, params);
        if request.len() > MAX_MESSAGE_BYTES {
            answer(
                waiting,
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
            waiting,
        });
    }

    /// Fails the calls whose deadline has passed at `now`, and drops unsent calls whose
    /// caller stopped waiting, so neither is sent later.
    pub(super) fn expire(&mut self, now: Instant) {
        while let Some(call) = self.pending.pop_front_if(|call| call.deadline <= now) {
            answer(call.waiting, Err(CallError::Timeout));
        }
        self.pending.retain(|call| {
            call.unsent.is_none()
                || call
                    .waiting
                    .as_ref()
                    .is_none_or(|wait| !wait.reply.is_closed())
        });
    }

    /// Returns the earliest deadline of a pending call.
    pub(super) fn next_deadline(&self) -> Option<Instant> {
        self.pending.front().map(|call| call.deadline)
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

    /// Fails every call not yet handed to SCTP, for a session that is closing, so none is
    /// sent on its way out; the calls SCTP took keep waiting for an answer.
    pub(super) fn fail_unsent(&mut self) {
        for call in std::mem::take(&mut self.pending) {
            if call.unsent.is_some() {
                answer(call.waiting, Err(CallError::SessionClosed));
            } else {
                self.pending.push_back(call);
            }
        }
    }

    /// Passes the device's answer to the call with `id`, if it is still pending.
    pub(super) fn answer(&mut self, id: RequestId, outcome: Result<Value, RpcError>) {
        let RequestId(id) = id;
        let Some(index) = self.pending.iter().position(|call| call.id == id) else {
            tracing::debug!(id, "rpc answer for no pending call");
            return;
        };
        if let Some(call) = self.pending.remove(index) {
            answer(call.waiting, outcome.map_err(CallError::Rpc));
        }
    }
}

fn answer(waiting: Option<Waiting>, outcome: Result<Value, CallError>) {
    // A caller that stopped waiting has no use for the answer.
    if let Some(waiting) = waiting
        && waiting.reply.send(outcome).is_err()
    {
        tracing::debug!("rpc answer after its caller left");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use serde_json::json;
    use std::sync::Arc;
    use tokio::sync::Semaphore;

    /// The one permit of `requests`.
    fn permit_of(requests: &Arc<Semaphore>) -> OwnedSemaphorePermit {
        Arc::clone(requests)
            .try_acquire_owned()
            .expect("the semaphore has a permit")
    }

    fn permit() -> OwnedSemaphorePermit {
        permit_of(&Arc::new(Semaphore::new(1)))
    }

    /// A call makes room for another only once the device answered it or its deadline passed,
    /// even when its caller stopped waiting after SCTP took it.
    #[test]
    fn calls_hold_their_permit_until_they_finish() {
        let requests = Arc::new(Semaphore::new(1));
        let mut calls = Calls::default();
        let start = Instant::now();
        let taken = |_: &[u8]| Ok::<_, std::convert::Infallible>(true);

        // A caller that leaves after SCTP took its request
        {
            let (reply, _answer) = oneshot::channel();
            calls.admit("dropped", &json!({}), reply, permit_of(&requests), start);
            assert_that!(calls.flush(taken), ok(eq(true)));
        }
        calls.expire(start);
        assert_that!(requests.available_permits(), eq(0));
        calls.expire(start + RPC_TIMEOUT);
        assert_that!(requests.available_permits(), eq(1));

        // An answered call
        let (reply, _answer) = oneshot::channel();
        calls.admit("answered", &json!({}), reply, permit_of(&requests), start);
        assert_that!(calls.flush(taken), ok(eq(true)));
        assert_that!(requests.available_permits(), eq(0));
        calls.answer(RequestId(2), Ok(Value::Null));
        assert_that!(requests.available_permits(), eq(1));

        // A caller that leaves before SCTP took its request
        {
            let (reply, _answer) = oneshot::channel();
            calls.admit("unsent", &json!({}), reply, permit_of(&requests), start);
        }
        calls.expire(start);
        assert_that!(requests.available_permits(), eq(1));
    }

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
            permit(),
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
        calls.admit("getVideoState", &json!({}), reply, permit(), start);
        calls.expire(start + RPC_TIMEOUT / 2);
        assert_that!(calls.next_deadline(), some(eq(start + RPC_TIMEOUT)));

        calls.answer(RequestId(1), Ok(json!({"ready": true})));
        assert_that!(answer.try_recv(), ok(ok(eq(&json!({"ready": true})))));
        assert_that!(calls.next_deadline(), none());
    }

    /// A closing session fails the calls SCTP has not taken, which a later flush, such as
    /// the one releasing held keys, then never writes; a call SCTP took keeps waiting.
    #[test]
    fn closing_fails_unsent_calls_before_any_flush() {
        let mut calls = Calls::default();
        let start = Instant::now();
        let (sent_reply, mut sent_answer) = oneshot::channel();
        let (queued_reply, mut queued_answer) = oneshot::channel();
        calls.admit("getVideoState", &json!({}), sent_reply, permit(), start);
        calls.admit(
            "setATXPowerAction",
            &json!({"action": "reset"}),
            queued_reply,
            permit(),
            start,
        );

        // SCTP takes the first request and refuses the second for now
        let mut taken = 0;
        let result: Result<bool, std::convert::Infallible> = calls.flush(|_| {
            taken += 1;
            Ok(taken == 1)
        });
        assert_that!(result, ok(eq(true)));

        calls.fail_unsent();
        let mut written = Vec::new();
        let result: Result<bool, std::convert::Infallible> = calls.flush(|request| {
            written.push(String::from_utf8_lossy(request).into_owned());
            Ok(true)
        });
        assert_that!(result, ok(eq(false)));
        assert_that!(written, is_empty());
        assert_that!(
            queued_answer.try_recv(),
            ok(err(matches_pattern!(CallError::SessionClosed)))
        );
        assert_that!(
            sent_answer.try_recv(),
            err(eq(&oneshot::error::TryRecvError::Empty))
        );
    }

    /// A request too large for one message is refused at once instead of blocking the
    /// requests behind it.
    #[test]
    fn oversized_requests_are_refused_at_admission() {
        let mut calls = Calls::default();
        // The second one is too large only with its escapes.
        for text in [
            "x".repeat(MAX_MESSAGE_BYTES),
            "\n".repeat(MAX_MESSAGE_BYTES / 2),
        ] {
            let (reply, mut answer) = oneshot::channel();
            calls.admit(
                "guestClipboardSet",
                &json!({ "text": text }),
                reply,
                permit(),
                Instant::now(),
            );
            assert_that!(
                answer.try_recv(),
                ok(err(matches_pattern!(CallError::TooLarge { .. })))
            );
        }
        assert_that!(calls.next_deadline(), none());
    }
}
