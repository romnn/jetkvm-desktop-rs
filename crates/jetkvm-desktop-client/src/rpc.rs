//! JSON-RPC 2.0 messages on the `rpc` data channel.
//!
//! The client sends requests with numeric ids.
//! The device answers each with a response carrying the same id, in any order,
//! and sends events: notifications with a `method` and no `id`.

use serde::Deserialize;
use serde_json::{Value, json};

/// The id of a request, unique within one session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RequestId(pub u64);

/// Encodes a request for the `rpc` channel.
///
/// `params` must be a JSON object; the device decodes parameters by name and
/// expects `{}` for a method without parameters.
#[must_use]
pub fn encode_request(id: RequestId, method: &str, params: &Value) -> String {
    json!({"jsonrpc": "2.0", "method": method, "params": params, "id": id.0}).to_string()
}

/// The code of the error for a method that the device does not know.
pub const METHOD_NOT_FOUND: i64 = -32601;

/// The error object of a failed request.
#[derive(Debug, Clone, PartialEq, Deserialize, thiserror::Error)]
#[error("rpc error {code}: {message}")]
pub struct RpcError {
    /// The JSON-RPC error code, such as [`METHOD_NOT_FOUND`].
    pub code: i64,
    /// The error's short description.
    pub message: String,
    /// The handler's error text, for `-32603` internal errors.
    #[serde(default)]
    pub data: Option<Value>,
}

/// A message received on the `rpc` channel.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// The answer to the request with this id.
    Response {
        /// The id of the request.
        id: RequestId,
        /// The result, or the device's error.
        ///
        /// A method that returns nothing yields `Value::Null`.
        outcome: Result<Value, RpcError>,
    },
    /// A notification the device sent on its own.
    Event {
        /// The event name, such as `videoInputState`.
        method: String,
        /// The event payload, `Value::Null` when it has none.
        params: Value,
    },
}

/// A message on the `rpc` channel that is not JSON-RPC the client understands.
#[derive(Debug, thiserror::Error)]
pub enum IncomingError {
    /// The text is not JSON of the expected shape.
    #[error("malformed rpc message")]
    Json(#[from] serde_json::Error),
    /// A response whose id the client never sent, such as the device's parse-error reply.
    #[error("rpc response without a request id of this viewer")]
    Unmatched {
        /// The error the response carried, if any.
        error: Option<RpcError>,
    },
}

#[derive(Deserialize)]
struct RawIncoming {
    method: Option<String>,
    #[serde(default)]
    params: Value,
    #[serde(default)]
    result: Value,
    error: Option<RpcError>,
    id: Option<Value>,
}

impl Incoming {
    /// Decodes a text message from the `rpc` channel.
    ///
    /// # Errors
    ///
    /// Returns [`IncomingError::Json`] for text that is not a JSON-RPC message, and
    /// [`IncomingError::Unmatched`] for a response whose id is not a request id of
    /// this client.
    pub fn decode(text: &str) -> Result<Self, IncomingError> {
        let raw: RawIncoming = serde_json::from_str(text)?;
        if let Some(method) = raw.method {
            return Ok(Self::Event {
                method,
                params: raw.params,
            });
        }
        let Some(request_id) = raw
            .id
            .as_ref()
            .and_then(Value::as_u64)
            .filter(|&id| id != 0)
        else {
            return Err(IncomingError::Unmatched { error: raw.error });
        };
        let outcome = match raw.error {
            Some(err) => Err(err),
            None => Ok(raw.result),
        };
        Ok(Self::Response {
            id: RequestId(request_id),
            outcome,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use serde_json::json;

    /// A request carries the protocol version, the method, an object of params and the id.
    #[test]
    fn requests_encode_as_json_rpc() -> googletest::Result<()> {
        let text = encode_request(RequestId(7), "getVideoState", &json!({}));
        let value: Value = serde_json::from_str(&text)?;
        assert_that!(
            value,
            eq(&json!({"jsonrpc": "2.0", "method": "getVideoState", "params": {}, "id": 7}))
        );
        Ok(())
    }

    /// Results, errors, empty results and events are told apart by their keys.
    #[test]
    fn incoming_messages_decode() -> googletest::Result<()> {
        // A result
        assert_that!(
            Incoming::decode(r#"{"jsonrpc":"2.0","result":{"ready":true},"id":3}"#)?,
            eq(&Incoming::Response {
                id: RequestId(3),
                outcome: Ok(json!({"ready": true})),
            })
        );

        // A method that returns nothing omits `result`
        assert_that!(
            Incoming::decode(r#"{"jsonrpc":"2.0","id":4}"#)?,
            eq(&Incoming::Response {
                id: RequestId(4),
                outcome: Ok(Value::Null),
            })
        );

        // A handler error
        let Incoming::Response {
            outcome: Err(err), ..
        } = Incoming::decode(
            r#"{"jsonrpc":"2.0","error":{"code":-32601,"message":"Method not found"},"id":5}"#,
        )?
        else {
            panic!("expected an error response");
        };
        assert_that!(err.code, eq(-32601));

        // An event
        assert_that!(
            Incoming::decode(r#"{"jsonrpc":"2.0","method":"usbState","params":"configured"}"#)?,
            eq(&Incoming::Event {
                method: "usbState".into(),
                params: json!("configured"),
            })
        );
        Ok(())
    }

    /// The device answers unparsable JSON with id 0, which no request of ours has.
    #[test]
    fn parse_error_replies_are_unmatched() {
        assert_that!(
            Incoming::decode(
                r#"{"jsonrpc":"2.0","error":{"code":-32700,"message":"Parse error"},"id":0}"#
            ),
            err(matches_pattern!(IncomingError::Unmatched { .. }))
        );
    }
}
