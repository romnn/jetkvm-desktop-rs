//! One viewer's session, as the test that plays the device sees it.

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::hid::{self, HidInput};

/// A session with a viewer.
///
/// What is sent before the viewer's channels are open waits for them.
/// The session goes on when this is dropped, and every call is refused from then on.
#[derive(Debug)]
pub struct Viewer {
    pub(crate) events: mpsc::UnboundedReceiver<Event>,
    pub(crate) commands: mpsc::UnboundedSender<Command>,
}

/// Something a viewer did.
#[derive(Debug)]
pub enum Event {
    /// It opened the HID protocol, so its input follows.
    Ready,
    /// It sent input.
    Input(HidInput),
    /// It called a method.
    Call(Call),
    /// It asked for a keyframe.
    KeyframeRequest,
}

/// A picture for the viewer.
#[derive(Debug, Clone)]
pub struct VideoFrame {
    /// The codec of the picture.
    pub codec: VideoCodec,
    /// When it is shown, on the 90 kHz clock of video.
    pub time_90khz: u64,
    /// Its access unit, as Annex B.
    pub data: Arc<[u8]>,
}

/// A codec for the video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    /// H.264.
    H264,
    /// H.265.
    H265,
}

/// How a device ends a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// Another viewer took over: the device says so, and the viewer leaves.
    TakenOver,
    /// The login expired, and the viewer needs a new one.
    LoginExpired,
    /// The connection breaks off without a word.
    Dropped,
}

/// What the session does for the test.
#[derive(Debug)]
pub(crate) enum Command {
    /// Sends a text on the `rpc` channel.
    Rpc(String),
    /// Sends a message on the `hidrpc` channel.
    Hid(Vec<u8>),
    Video(VideoFrame),
    End(End),
}

impl Viewer {
    /// Waits for what the viewer does next, or returns `None` once the session ended.
    pub async fn next(&mut self) -> Option<Event> {
        self.events.recv().await
    }

    /// Sends a notification, such as `videoInputState`.
    pub fn notify(&self, method: &str, params: &Value) {
        let notification = json!({"jsonrpc": "2.0", "method": method, "params": params});
        self.send(Command::Rpc(notification.to_string()));
    }

    /// Says which keys the device holds down on the target.
    pub fn keys_down(&self, modifiers: u8, keys: &[u8]) {
        self.send(Command::Hid(hid::keys_down(modifiers, keys)));
    }

    /// Sends a picture.
    pub fn send_video(&self, frame: VideoFrame) {
        self.send(Command::Video(frame));
    }

    /// Ends the session.
    pub fn end(&self, end: End) {
        self.send(Command::End(end));
    }

    fn send(&self, command: Command) {
        send(&self.commands, command);
    }
}

fn send(commands: &mpsc::UnboundedSender<Command>, command: Command) {
    if commands.send(command).is_err() {
        tracing::debug!("the session has already ended");
    }
}

/// A call that waits for its answer.
///
/// Dropping it refuses the call, the way a device answers a method it does not know.
#[derive(Debug)]
pub struct Call {
    method: String,
    params: Value,
    /// The id the answer carries, until it is given.
    id: Option<Value>,
    commands: mpsc::UnboundedSender<Command>,
}

impl Call {
    /// Reads a call, or returns `None` for a message that is none.
    pub(crate) fn decode(
        message: &[u8],
        commands: &mpsc::UnboundedSender<Command>,
    ) -> Option<Self> {
        let mut message: Value = serde_json::from_slice(message).ok()?;
        Some(Self {
            method: message.get("method")?.as_str()?.into(),
            params: message.get_mut("params").map(Value::take)?,
            id: Some(message.get_mut("id")?.take()),
            commands: commands.clone(),
        })
    }

    /// Returns the method that is called.
    #[must_use]
    pub fn method(&self) -> &str {
        &self.method
    }

    /// Returns its parameters by name.
    #[must_use]
    pub fn params(&self) -> &Value {
        &self.params
    }

    /// Answers with a result, which is `null` for a method that returns nothing.
    pub fn succeed(mut self, result: &Value) {
        self.answer("result", result);
    }

    /// Answers with an error.
    pub fn fail(mut self, code: i64, message: &str) {
        self.answer("error", &json!({"code": code, "message": message}));
    }

    fn answer(&mut self, outcome: &str, value: &Value) {
        if let Some(id) = self.id.take() {
            let answer = json!({"jsonrpc": "2.0", "id": id, outcome: value});
            send(&self.commands, Command::Rpc(answer.to_string()));
        }
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        let error = json!({"code": -32601, "message": "Method not found"});
        self.answer("error", &error);
    }
}
