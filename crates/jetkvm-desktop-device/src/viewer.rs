//! One viewer's session, as the test that plays the device sees it.

use jetkvm_desktop_pairing::Name;
use std::sync::{Arc, OnceLock};

use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::encryption::Encryption;
use crate::hid::{self, HidInput};

/// A session with a viewer.
///
/// What is sent before the viewer's channels are open waits for them.
/// The session goes on when this is dropped, and every call is refused from then on.
#[derive(Debug)]
pub struct Viewer {
    pub(crate) events: mpsc::UnboundedReceiver<Event>,
    pub(crate) commands: mpsc::UnboundedSender<Command>,
    pub(crate) encryption: Arc<OnceLock<Encryption>>,
}

/// The channel for a file, which the answer to `guestFileDrop` has to name.
pub const FILE_CHANNEL: &str = "guestfile_1";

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
    /// It sent a bit of its microphone.
    Voice(VoicePacket),
    /// It typed this in its terminal.
    TerminalInput(Vec<u8>),
    /// It sent this text on the channel of its terminal, such as the terminal's size.
    TerminalText(Vec<u8>),
    /// It sent this on the channel of a file: the number of the transfer, then bytes of the file.
    FileData(Vec<u8>),
}

/// A picture for the viewer, in H.265.
#[derive(Debug, Clone)]
pub struct VideoFrame {
    /// When it is shown, on the 90 kHz clock of video.
    pub time_90khz: u64,
    /// Its access unit, as Annex B.
    pub data: Arc<[u8]>,
    /// Whether the network loses its last packet, however often that is sent.
    pub loses_last_packet: bool,
}

/// A packet of a viewer's microphone.
#[derive(Debug, Clone)]
pub struct VoicePacket {
    /// The place of its first sample in the session's voice, in samples of 16 kHz for G.722 and of
    /// 48 kHz for Opus.
    pub position: u64,
    /// The payload.
    pub data: Arc<[u8]>,
}

/// What the session is told to do.
#[derive(Debug)]
pub(crate) enum Command {
    /// Sends a text on the `rpc` channel.
    Rpc(String),
    /// Sends a message on the `hidrpc` channel.
    Hid(Vec<u8>),
    /// Sends output on the `guest-terminal` channel.
    Terminal(Vec<u8>),
    /// Sends a text on the channel of a file.
    File(String),
    Video(VideoFrame),
    /// Ends the session and the login it began with.
    ExpireLogin,
    /// Ends the session for this reason.
    Fail(String),
    /// Tells the viewer that another one took over, by its name if it has one, and lets it leave.
    TakeOver(Option<Name>),
    /// Says nothing more, and leaves the session open.
    FallSilent,
}

impl Viewer {
    /// Waits for what the viewer does next, or returns `None` once the session ended.
    pub async fn next(&mut self) -> Option<Event> {
        self.events.recv().await
    }

    /// Returns what the session is encrypted with, once the two sides have settled that.
    #[must_use]
    pub fn encryption(&self) -> Option<Encryption> {
        self.encryption.get().copied()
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

    /// Prints this in the terminal that the viewer opens, or has opened last.
    pub fn print(&self, output: &[u8]) {
        self.send(Command::Terminal(output.into()));
    }

    /// Sends a message about a file, such as credit for its bytes, on the [`FILE_CHANNEL`] that the
    /// viewer opens, or has opened last.
    pub fn tell_of_file(&self, message: &Value) {
        self.send(Command::File(message.to_string()));
    }

    /// Sends a picture, which a viewer that takes no H.265 misses.
    pub fn send_video(&self, frame: VideoFrame) {
        self.send(Command::Video(frame));
    }

    /// Ends the session because its login timed out; the viewer needs a new one.
    pub fn expire_login(&self) {
        self.send(Command::ExpireLogin);
    }

    /// Ends the session because the device cannot go on, for a `reason` it tells the viewer.
    pub fn fail(&self, reason: &str) {
        self.send(Command::Fail(reason.into()));
    }

    /// Says nothing more until the [`Device`](crate::Device) is dropped, like one whose network
    /// or power is gone.
    pub fn fall_silent(&self) {
        self.send(Command::FallSilent);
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

    /// Answers that the device knows the method and could not do it.
    pub fn fail(mut self, message: &str) {
        self.answer("error", &json!({"code": -32603, "message": message}));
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
