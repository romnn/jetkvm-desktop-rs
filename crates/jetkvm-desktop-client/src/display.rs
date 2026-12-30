//! Which display of a computer a viewer connected straight to it sees.
//!
//! Through a JetKVM, that is a setting of the JetKVM.

use serde::Deserialize;
use serde_json::json;

use crate::rpc::{METHOD_NOT_FOUND, RpcError};
use crate::session::{CallError, Session};
use crate::video::Resolution;

/// A display that OS Services can show.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct GuestDisplay {
    /// How the computer knows it again the next time that it is connected.
    pub id: String,
    /// What a user calls it, which no other display has at the time.
    pub name: String,
    /// Its width in pixels.
    pub width: u32,
    /// Its height in pixels.
    pub height: u32,
    /// Whether the pictures show it.
    pub shown: bool,
    /// Whether it is the one that this viewer asked for.
    ///
    /// The computer can recognize a monitor under a new ID after a change of connector.
    pub wanted: bool,
    /// Whether the computer cannot capture it, and shows another one instead.
    pub failed: bool,
}

/// Returns the size of the display that the pictures show, where OS Services says so.
#[must_use]
pub fn shown_size(displays: &[GuestDisplay]) -> Option<Resolution> {
    let shown = displays.iter().find(|display| display.shown)?;
    Some(Resolution {
        width: shown.width,
        height: shown.height,
    })
}

/// Asks for display `id`, or the default display without one.
///
/// OS Services puts `choice` on each picture from the resulting capture, even on a fallback.
/// It also lists the displays in [the video state](crate::state::VideoState::guest_displays).
/// Returns `false` when this version of OS Services has no display chooser.
///
/// # Errors
///
/// Fails if the call times out, the computer refuses it or the session ends.
pub async fn show(session: &Session, id: Option<&str>, choice: u32) -> Result<bool, CallError> {
    let parameters = json!({"id": id, "choice": choice});
    match session.call("guestDisplaySet", parameters).await {
        Ok(_) => Ok(true),
        Err(CallError::Rpc(RpcError {
            code: METHOD_NOT_FOUND,
            ..
        })) => Ok(false),
        Err(err) => Err(err),
    }
}
