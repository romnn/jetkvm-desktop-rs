//! OS Services features of the target computer, reached through the device: its
//! clipboard, a terminal, and files dropped onto it.
//!
//! They need IP-KVM OS Services running on the target; the `videoInputState` event says
//! which of them it offers.

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt as _;

use crate::session::{
    CallError, ChannelClosed, ChannelEnd, ChannelMessage, ChannelReceiver, ChannelSender,
    CloseReason, DataChannel, Delivery, InboxShare, MAX_MESSAGE_BYTES, RPC_TIMEOUT, Session,
};

/// The data channel label the device serves the guest terminal on.
const TERMINAL_LABEL: &str = "guest-terminal";

/// The largest terminal input message.
const TERMINAL_CHUNK_BYTES: usize = 16 * 1024;

/// How much output is taken before its credit goes back, an eighth of what OS Services sends
/// ahead of it.
const TERMINAL_CREDIT_BYTES: usize = 16 * 1024;

/// The largest file message: the device forwards each one as one USB chunk.
pub(crate) const FILE_CHUNK_BYTES: usize = 32 * 1024;

/// How long a file transfer may go without sending a chunk or hearing from the target.
const FILE_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// What the target's clipboard answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClipboardStatus {
    /// The request succeeded.
    Ok,
    /// The target cannot do this.
    Unsupported,
    /// The clipboard holds no text.
    Empty,
    /// The target refused, for example for a password manager's entry.
    Denied,
    /// The target tried and failed, or answered with something that only newer clients know.
    #[serde(other)]
    Failed,
}

/// The target's clipboard contents.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ClipboardContent {
    /// Whether the read succeeded; `text` is empty unless it is [`ClipboardStatus::Ok`].
    pub status: ClipboardStatus,
    /// The text.
    #[serde(default)]
    pub text: String,
    /// Whether the text is only the beginning of the one there, which is too long to be sent.
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    nothing: bool,
    /// A direct clipboard's change count, absent through a JetKVM.
    pub count: Option<u64>,
    /// Whether an unmarked picture is available at this count.
    #[serde(default)]
    pub picture: bool,
    /// Whether the text has formatting too, which goes over with it on a channel of its own.
    #[serde(default)]
    pub formatted: bool,
}

impl ClipboardContent {
    /// Returns whether the clipboard holds nothing at all, as after the target restarted.
    ///
    /// Only OS Services itself says so: a JetKVM answers [`ClipboardStatus::Empty`] for that and
    /// for a picture or files alike, as the protocol between the two does.
    #[must_use]
    pub fn holds_nothing(&self) -> bool {
        self.nothing && self.status == ClipboardStatus::Empty && self.text.is_empty()
    }
}

/// Reads the target's clipboard.
///
/// # Errors
///
/// Returns [`CallError`] when the device has no OS Services connection or the session ends.
pub async fn clipboard_get(session: &Session) -> Result<ClipboardContent, CallError> {
    let result = session.call("guestClipboardGet", json!({})).await?;
    serde_json::from_value(result).map_err(CallError::Answer)
}

/// Replaces the target's clipboard with `text`, without typing anything.
///
/// # Errors
///
/// Returns [`CallError::TooLarge`] when the text does not fit one message, and another
/// [`CallError`] when the device rejects it or the session ends.
pub async fn clipboard_set(session: &Session, text: &str) -> Result<ClipboardStatus, CallError> {
    #[derive(Deserialize)]
    struct Answer {
        status: ClipboardStatus,
    }
    // Escaped for the message, it only gets longer, so a huge one need not be encoded to see that.
    if text.len() > MAX_MESSAGE_BYTES {
        return Err(CallError::TooLarge { bytes: text.len() });
    }
    let result = session
        .call("guestClipboardSet", json!({"text": text}))
        .await?;
    let Answer { status } = serde_json::from_value(result).map_err(CallError::Answer)?;
    Ok(status)
}

/// The rate the device asks OS Services to encode the target's video at.
///
/// It is a setting of the device, which keeps it for every client until it is changed again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoRate {
    /// The device chooses by the picture's size and the network.
    Automatic,
    /// A target, which full-screen motion can exceed.
    Fixed {
        /// The bitrate in kbit/s, or zero to let the device choose.
        kilobits_per_second: u32,
        /// The most frames a second, or zero to let the device choose.
        frames_per_second: u32,
    },
    /// Another value of the setting, as the device spells it.
    Other(String),
}

impl VideoRate {
    /// Reads the device's `adaptation` setting.
    fn from_setting(setting: String) -> Self {
        if matches!(setting.as_str(), "" | "off" | "auto") {
            return Self::Automatic;
        }
        let fixed = setting
            .strip_prefix("fixed:")
            .and_then(|rate| rate.split_once(':'))
            .and_then(|(bitrate, frames)| Some((bitrate.parse().ok()?, frames.parse().ok()?)));
        match fixed {
            Some((kilobits_per_second, frames_per_second)) => Self::Fixed {
                kilobits_per_second,
                frames_per_second,
            },
            None => Self::Other(setting),
        }
    }

    fn setting(&self) -> String {
        match self {
            Self::Automatic => "auto".into(),
            Self::Fixed {
                kilobits_per_second,
                frames_per_second,
            } => format!("fixed:{kilobits_per_second}:{frames_per_second}"),
            Self::Other(setting) => setting.clone(),
        }
    }

    /// Reads the rate from the device's OS Services settings.
    pub(crate) fn from_settings(settings: Value) -> Result<Self, serde_json::Error> {
        #[derive(Deserialize)]
        struct Settings {
            /// Left out while it was never set.
            #[serde(default)]
            adaptation: String,
        }
        let Settings { adaptation } = serde_json::from_value(settings)?;
        Ok(Self::from_setting(adaptation))
    }
}

/// Reads the rate of the target's video into the session's
/// [`DeviceState`](crate::state::DeviceState), where the device's reports of every later change
/// follow it.
///
/// # Errors
///
/// Returns [`CallError`] when the device has no OS Services or the session ends.
pub async fn read_video_rate(session: &Session) -> Result<VideoRate, CallError> {
    let settings = session.call("getOsServicesSettings", json!({})).await?;
    let rate = VideoRate::from_settings(settings).map_err(CallError::Answer)?;
    session.set_first_video_rate(rate.clone());
    Ok(rate)
}

/// Updates the JetKVM's video rates, keeping each rate the viewer leaves unset.
///
/// With no requested rates this sends nothing.
/// Only a partial request waits for the `current` device setting.
/// Returns `false` if an unspecified rate cannot be read from the device's setting.
///
/// # Errors
///
/// Returns [`CallError`] when the device refuses the rate, does not answer in time, or the
/// session ends; without an answer, the device may still set it.
pub async fn set_video_rate(
    session: &Session,
    video: crate::video::Rates,
    current: impl Future<Output = Result<VideoRate, CallError>>,
) -> Result<bool, CallError> {
    let bitrate = video.bitrate.map(crate::video::Bitrate::kbps);
    let fps = video.frame_rate;
    let (kbps, fps) = match (bitrate, fps) {
        (None, None) => return Ok(true),
        (Some(kbps), Some(fps)) => (kbps, fps),
        _ => match current.await? {
            VideoRate::Automatic => (bitrate.unwrap_or(0), fps.unwrap_or(0)),
            VideoRate::Fixed {
                kilobits_per_second,
                frames_per_second,
            } => (
                bitrate.unwrap_or(kilobits_per_second),
                fps.unwrap_or(frames_per_second),
            ),
            VideoRate::Other(_) => return Ok(false),
        },
    };
    let rate = match (kbps, fps) {
        (0, 0) => VideoRate::Automatic,
        _ => VideoRate::Fixed {
            kilobits_per_second: kbps,
            frames_per_second: fps,
        },
    };
    // The device keeps every setting the request leaves out.
    let settings = json!({"settings": {"adaptation": rate.setting()}});
    session.call("setOsServicesSettings", settings).await?;
    Ok(true)
}

/// Asks the device to stop capturing and encoding video while the session shows none, or to go on
/// with it.
///
/// # Errors
///
/// Returns [`CallError`] when the device does not know the call, does not answer in time, or the
/// session ends.
pub async fn set_video_paused(session: &Session, paused: bool) -> Result<(), CallError> {
    let parameters = json!({"paused": paused, "hiddenTab": false});
    session.call("setVideoStreamPaused", parameters).await?;
    Ok(())
}

/// A shell on the target, as the desktop user, in an `xterm-256color` terminal.
#[derive(Debug)]
pub struct Terminal {
    channel: DataChannel,
    /// The bytes read since the last credit, if the target waits for credit.
    owed: Option<usize>,
    /// The device's last text line, which is its reason when it closes the terminal; kept
    /// here so a read that is cancelled midway loses none of it.
    reason: String,
}

/// Something the terminal sent.
#[derive(Debug)]
pub enum TerminalOutput {
    /// Bytes for the terminal emulator.
    Bytes(TerminalBytes),
    /// The terminal ended, with the device's reason if it gave one.
    Closed(String),
    /// The session ended before the terminal did.
    SessionEnded(CloseReason),
}

/// Bytes for the terminal emulator, which hold their share of the channel's inbox until
/// they are dropped, so the terminal takes no more than its reader keeps up with.
#[derive(Debug)]
pub struct TerminalBytes {
    bytes: Vec<u8>,
    #[expect(
        dead_code,
        reason = "held, never read: dropping the bytes returns them to the channel's inbox"
    )]
    share: InboxShare,
}

impl TerminalBytes {
    /// Returns the bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// The half of a [`Terminal`] that sends input and size changes.
#[derive(Debug)]
pub struct TerminalWriter<'a> {
    sender: &'a ChannelSender,
}

/// The half of a [`Terminal`] that receives its output.
#[derive(Debug)]
pub struct TerminalReader<'a> {
    receiver: &'a mut ChannelReceiver,
    sender: &'a ChannelSender,
    owed: &'a mut Option<usize>,
    reason: &'a mut String,
}

impl Terminal {
    /// Opens a terminal of `rows` by `columns` characters.
    ///
    /// # Errors
    ///
    /// Returns [`CallError::Timeout`] when the device does not open the terminal in time, and
    /// [`CallError::SessionClosed`] when the session has ended or the device refused.
    pub async fn open(session: &Session, rows: u16, columns: u16) -> Result<Self, CallError> {
        let waits_for_credit = session.device_state().borrow().video.guest_credit_terminal;
        let mut terminal = Self {
            channel: session.open_channel(TERMINAL_LABEL).await?,
            owed: waits_for_credit.then_some(0),
            reason: String::new(),
        };
        // The first message gives the terminal's dimensions.
        let (writer, reader) = terminal.split();
        writer
            .resize(rows, columns)
            .await
            .map_err(|ChannelClosed| CallError::SessionClosed)?;
        let first = tokio::time::timeout(RPC_TIMEOUT, reader.receiver.recv())
            .await
            .map_err(|_| CallError::Timeout)?;
        match first.map(Delivery::into_parts) {
            Some((ChannelMessage::Open, _)) => Ok(terminal),
            _ => Err(CallError::SessionClosed),
        }
    }

    /// Borrows the two halves apart, so input waiting for send budget never holds up
    /// reading the output.
    pub fn split(&mut self) -> (TerminalWriter<'_>, TerminalReader<'_>) {
        let (sender, receiver) = self.channel.split();
        (
            TerminalWriter { sender },
            TerminalReader {
                receiver,
                sender,
                owed: &mut self.owed,
                reason: &mut self.reason,
            },
        )
    }
}

impl TerminalWriter<'_> {
    /// Sends keyboard input, such as typed or pasted text.
    ///
    /// # Errors
    ///
    /// Returns [`ChannelClosed`] when the terminal has ended.
    pub async fn write(&self, input: &[u8]) -> Result<(), ChannelClosed> {
        // A terminal takes its input as a byte stream, so a long paste can go in pieces
        // small enough to share the channel with what follows.
        for piece in input.chunks(TERMINAL_CHUNK_BYTES) {
            self.sender.send_binary(piece.to_vec()).await?;
        }
        Ok(())
    }

    /// Changes the terminal's size.
    ///
    /// # Errors
    ///
    /// Returns [`ChannelClosed`] when the terminal has ended.
    pub async fn resize(&self, rows: u16, columns: u16) -> Result<(), ChannelClosed> {
        self.sender
            .send_text(json!({"rows": rows, "cols": columns}).to_string())
            .await
    }
}

impl TerminalReader<'_> {
    /// Returns the next output, or `None` once the terminal ended.
    ///
    /// Calling it again acknowledges consumption of the previous output, for which OS Services
    /// itself then sends more.
    pub async fn recv(&mut self) -> Option<TerminalOutput> {
        if let Some(owed) = self.owed
            && *owed >= TERMINAL_CREDIT_BYTES
        {
            let credit = json!({"credit": *owed}).to_string();
            // A closed channel takes none, and says so below.
            if self.sender.send_text(credit).await.is_ok() {
                *owed = 0;
            }
        }
        loop {
            let (message, share) = self.receiver.recv().await?.into_parts();
            match message {
                ChannelMessage::Binary(bytes) => {
                    if let Some(owed) = self.owed {
                        *owed += bytes.len();
                    }
                    return Some(TerminalOutput::Bytes(TerminalBytes { bytes, share }));
                }
                // The device sends a refusal or exit reason as one text line before closing.
                ChannelMessage::Text(text) => *self.reason = text.trim().to_owned(),
                ChannelMessage::Closed(ChannelEnd::Closed) => {
                    return Some(TerminalOutput::Closed(std::mem::take(self.reason)));
                }
                ChannelMessage::Closed(ChannelEnd::SessionEnded(reason)) => {
                    return Some(TerminalOutput::SessionEnded(reason));
                }
                ChannelMessage::Closed(ChannelEnd::Overflowed) => {
                    return Some(TerminalOutput::Closed(
                        "the terminal's output came faster than it was shown".into(),
                    ));
                }
                ChannelMessage::Open => {}
            }
        }
    }
}

/// How much of a file has been sent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Progress {
    /// The bytes sent so far.
    pub sent: u64,
    /// The bytes of the whole file.
    pub size: u64,
}

/// How a file transfer ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileOutcome {
    /// The device's status: `ok`, `cancelled` or `failed`.
    pub status: String,
    /// Where the target saved the file, for a successful transfer.
    pub path: Option<String>,
}

/// A file drop that failed before the target reported an outcome.
#[derive(Debug, thiserror::Error)]
pub enum FileDropError {
    /// The local file could not be read.
    #[error("failed to read {path}")]
    Read {
        /// The file.
        path: std::path::PathBuf,
        /// The cause.
        #[source]
        source: std::io::Error,
    },
    /// The dropped path is not a regular file, such as a directory.
    #[error("{path} is not a regular file")]
    NotAFile {
        /// The path.
        path: std::path::PathBuf,
    },
    /// The device refused the drop or the session ended.
    #[error("the computer refused the file")]
    Call(#[from] CallError),
    /// The device answered with a number of transfers other than one for one file.
    #[error("the computer opened {0} transfers for one file")]
    Transfers(usize),
    /// The data channel closed before the target reported an outcome.
    #[error("the transfer ended without an outcome")]
    ChannelClosed,
    /// Neither a chunk nor a message from the target moved forward in time.
    #[error("the transfer stalled for {FILE_IDLE_TIMEOUT:?}")]
    Timeout,
}

/// Copies the local file at `path` to the target, which saves it in its Downloads folder.
///
/// `progress` is called after every chunk.
///
/// # Errors
///
/// Returns [`FileDropError`] when the path is not a regular file, cannot be read, the
/// device refuses it, the transfer stalls, or the channel closes without an outcome.
pub async fn drop_file(
    session: &Session,
    path: &Path,
    mut progress: impl FnMut(Progress),
) -> Result<FileOutcome, FileDropError> {
    #[derive(Deserialize)]
    struct DropAnswer {
        channel: String,
        transfers: Vec<u32>,
    }
    let read_error = |source| FileDropError::Read {
        path: path.to_path_buf(),
        source,
    };
    // Checked before opening, since Windows refuses to open a directory at all.
    let metadata = tokio::fs::metadata(path).await.map_err(read_error)?;
    if !metadata.is_file() {
        return Err(FileDropError::NotAFile {
            path: path.to_path_buf(),
        });
    }
    let size = metadata.len();
    let mut file = tokio::fs::File::open(path).await.map_err(read_error)?;
    let name = path
        .file_name()
        .map_or_else(|| "file".into(), |name| name.to_string_lossy().into_owned());

    // The device answers with a channel to attach and one transfer per file.
    let answer = session
        .call(
            "guestFileDrop",
            json!({"drop": {"files": [{"name": name, "size": size}]}}),
        )
        .await?;
    let DropAnswer { channel, transfers } =
        serde_json::from_value(answer).map_err(CallError::Answer)?;
    let &[transfer] = transfers.as_slice() else {
        return Err(FileDropError::Transfers(transfers.len()));
    };
    let mut channel = session.open_channel(&channel).await?;
    let (sender, receiver) = channel.split();

    // Send within the credit the target grants; credits and the outcome arrive as text,
    // and keep arriving while a chunk waits for send budget.
    let mut credit: u64 = 0;
    let mut sent: u64 = 0;
    loop {
        // Nothing to send: wait for credit or the outcome
        while credit == 0 || sent == size {
            if let Some(outcome) = next_file_message(receiver, &mut credit).await? {
                return Ok(outcome);
            }
        }

        // Each message is the transfer id, little-endian, then the bytes.
        let length = credit.min(size - sent).min(FILE_CHUNK_BYTES as u64);
        let mut message = transfer.to_le_bytes().to_vec();
        message.resize(4 + usize::try_from(length).unwrap_or(FILE_CHUNK_BYTES), 0);
        let (_, body) = message.split_at_mut(4);
        file.read_exact(body).await.map_err(read_error)?;
        let chunk = sender.send_binary(message);
        tokio::pin!(chunk);
        loop {
            tokio::select! {
                biased;
                message = receiver.recv() => {
                    let message = message.ok_or(FileDropError::ChannelClosed)?;
                    if let Some(outcome) = on_file_message(message.message(), &mut credit)? {
                        return Ok(outcome);
                    }
                }
                result = &mut chunk => {
                    if result.is_err() {
                        // The channel closed, perhaps after the target's outcome: what it
                        // already sent decides, and its end follows that.
                        loop {
                            if let Some(outcome) = next_file_message(receiver, &mut credit).await? {
                                return Ok(outcome);
                            }
                        }
                    }
                    break;
                }
                () = tokio::time::sleep(FILE_IDLE_TIMEOUT) => return Err(FileDropError::Timeout),
            }
        }
        sent += length;
        credit = credit.saturating_sub(length);
        progress(Progress { sent, size });
    }
}

/// Waits for the next message of the file channel and applies it; returns the outcome once
/// the target reports it.
async fn next_file_message(
    receiver: &mut ChannelReceiver,
    credit: &mut u64,
) -> Result<Option<FileOutcome>, FileDropError> {
    let delivery = tokio::time::timeout(FILE_IDLE_TIMEOUT, receiver.recv())
        .await
        .map_err(|_| FileDropError::Timeout)?
        .ok_or(FileDropError::ChannelClosed)?;
    on_file_message(delivery.message(), credit)
}

/// Applies a message of the file channel; returns the outcome once the target reports it.
fn on_file_message(
    message: &ChannelMessage,
    credit: &mut u64,
) -> Result<Option<FileOutcome>, FileDropError> {
    match message {
        ChannelMessage::Text(text) => match FileMessage::parse(text) {
            Some(FileMessage::Credit { bytes }) => *credit = credit.saturating_add(bytes),
            Some(FileMessage::Done { status, path }) => {
                return Ok(Some(FileOutcome { status, path }));
            }
            None => tracing::debug!(%text, "ignored file channel message"),
        },
        ChannelMessage::Closed(_) => return Err(FileDropError::ChannelClosed),
        ChannelMessage::Open | ChannelMessage::Binary(_) => {}
    }
    Ok(None)
}

/// A text message of a file channel, for this drop's one transfer.
enum FileMessage {
    Credit {
        bytes: u64,
    },
    Done {
        status: String,
        path: Option<String>,
    },
}

impl FileMessage {
    fn parse(text: &str) -> Option<Self> {
        #[derive(Deserialize)]
        #[serde(tag = "type", rename_all = "lowercase")]
        enum Raw {
            Credit {
                bytes: u64,
            },
            Done {
                status: String,
                #[serde(default)]
                path: Option<String>,
            },
        }
        match serde_json::from_str(text).ok()? {
            Raw::Credit { bytes } => Some(Self::Credit { bytes }),
            Raw::Done { status, path } => Some(Self::Done { status, path }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// File channel messages saturate credit on overflow, return Done outcomes and fail on close.
    #[test]
    fn file_channel_messages_saturate_and_terminate() -> googletest::Result<()> {
        let mut credit = u64::MAX - 10;
        let outcome = on_file_message(
            &ChannelMessage::Text(r#"{"type":"credit","bytes":100}"#.into()),
            &mut credit,
        )?;
        assert_that!(outcome, none());
        assert_that!(credit, eq(u64::MAX));

        let outcome = on_file_message(
            &ChannelMessage::Text(r#"{"type":"done","status":"ok","path":"/tmp/a.txt"}"#.into()),
            &mut credit,
        )?;
        assert_that!(
            outcome,
            some(eq(&FileOutcome {
                status: "ok".into(),
                path: Some("/tmp/a.txt".into()),
            }))
        );

        assert_that!(
            on_file_message(&ChannelMessage::Closed(ChannelEnd::Closed), &mut credit),
            err(matches_pattern!(FileDropError::ChannelClosed))
        );
        Ok(())
    }

    /// Every value of the device's setting reads as the rate it means, and is written back the
    /// way the device spells it; one the client does not understand stays as it is.
    #[test]
    fn video_rates_match_the_device_setting() -> googletest::Result<()> {
        let fixed = VideoRate::Fixed {
            kilobits_per_second: 2500,
            frames_per_second: 30,
        };
        assert_that!(fixed.setting(), eq("fixed:2500:30"));
        assert_that!(VideoRate::from_setting("fixed:2500:30".into()), eq(&fixed));

        // The device never spells out a setting it has not been given.
        assert_that!(
            VideoRate::from_settings(json!({"enabled": true}))?,
            eq(&VideoRate::Automatic)
        );
        assert_that!(
            VideoRate::from_setting("auto".into()),
            eq(&VideoRate::Automatic)
        );

        // A zero leaves that half to the device.
        let partial = VideoRate::from_setting("fixed:2500:0".into());
        assert_that!(
            partial,
            eq(&VideoRate::Fixed {
                kilobits_per_second: 2500,
                frames_per_second: 0,
            })
        );
        assert_that!(partial.setting(), eq("fixed:2500:0"));
        Ok(())
    }

    /// Dropping a directory is rejected locally before touching the session.
    #[tokio::test]
    async fn drop_file_rejects_directories() -> googletest::Result<()> {
        let dir = tempfile::tempdir()?;
        let session = Session::closed_for_test();
        let result = drop_file(&session, dir.path(), |_| {}).await;
        assert_that!(
            result,
            err(matches_pattern!(FileDropError::NotAFile { .. }))
        );
        Ok(())
    }
}
