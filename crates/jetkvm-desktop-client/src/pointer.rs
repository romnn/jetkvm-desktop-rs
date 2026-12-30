//! The target's pointer, for a viewer that draws it instead of finding it in the picture.
//!
//! In the picture it lags behind the hand by the whole way there and back.
//! Only OS Services can leave it out, and only on some systems.

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::rpc::{METHOD_NOT_FOUND, RpcError};
use crate::session::{CallError, Session};

/// What the target's pointer looks like.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Look {
    /// The target does not say.
    #[default]
    Unknown,
    /// A program there hides it, as while the user types.
    Hidden,
    /// A program hides and holds it, as a 3D program or game does.
    Caught,
    /// It has this image.
    Shape(Shape),
}

/// The image of a pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shape {
    /// The image as a PNG, whose pixels are as large as those of the target's picture.
    pub png: Vec<u8>,
    /// The column and the row of the pixel that points.
    pub hot_spot: (u32, u32),
}

impl Look {
    pub(crate) fn parse(params: Value) -> Result<Self, serde_json::Error> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Message {
            hidden: bool,
            png: Option<String>,
            x: u32,
            y: u32,
        }
        let caught = params.get("caught") == Some(&Value::Bool(true));
        let Message { hidden, png, x, y } = serde_json::from_value(params)?;
        if caught {
            return Ok(Self::Caught);
        }
        if hidden {
            return Ok(Self::Hidden);
        }
        let Some(png) = png else {
            return Ok(Self::Unknown);
        };
        Ok(Self::Shape(Shape {
            png: BASE64_STANDARD
                .decode(png)
                .map_err(serde::de::Error::custom)?,
            hot_spot: (x, y),
        }))
    }
}

/// Asks the target to leave the pointer to the viewer when `drawn` is true and returns whether it can.
///
/// The target then reports the [`Look`] through [`Session::pointer`].
/// With `drawn` false it draws the pointer into the picture again.
/// The reply says nothing about pictures still on their way.
/// Each [`Message`](crate::message::Message) says who draws the pointer for that picture.
///
/// # Errors
///
/// Returns [`CallError`] when the device rejects the call for another reason than that, or the session
/// ends.
pub async fn draw(session: &Session, drawn: bool) -> Result<bool, CallError> {
    match session
        .call("guestPointerSet", json!({"drawn": drawn}))
        .await
    {
        Ok(_) => Ok(true),
        Err(CallError::Rpc(RpcError {
            code: METHOD_NOT_FOUND,
            ..
        })) => Ok(false),
        Err(err) => Err(err),
    }
}
