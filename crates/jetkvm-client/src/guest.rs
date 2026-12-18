//! OS Services features of the target computer, reached through the device: its
//! clipboard, a terminal, and files dropped onto it.
//!
//! They need IP-KVM OS Services running on the target; the `videoInputState` event says
//! which of them it offers.

use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use tokio::io::AsyncReadExt as _;

use crate::session::{CallError, ChannelClosed, ChannelMessage, DataChannel, Session};

/// The largest clipboard text the device relays, in bytes of UTF-8.
pub const CLIPBOARD_MAX_BYTES: usize = 65_528;

/// The data channel label the device serves the guest terminal on.
const TERMINAL_LABEL: &str = "guest-terminal";

/// The largest terminal input message.
const TERMINAL_CHUNK_BYTES: usize = 16 * 1024;

/// The largest file message: the device forwards each one as one USB chunk.
const FILE_CHUNK_BYTES: usize = 32 * 1024;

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
    /// The target tried and failed.
    Failed,
}

/// The target's clipboard text.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ClipboardContent {
    /// Whether the read succeeded; `text` is empty unless it is [`ClipboardStatus::Ok`].
    pub status: ClipboardStatus,
    /// The text.
    #[serde(default)]
    pub text: String,
    /// Whether the text was cut at [`CLIPBOARD_MAX_BYTES`].
    #[serde(default)]
    pub truncated: bool,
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
/// Returns [`CallError`] when the device rejects the text, for example because it is
/// longer than [`CLIPBOARD_MAX_BYTES`], or the session ends.
pub async fn clipboard_set(session: &Session, text: &str) -> Result<ClipboardStatus, CallError> {
    #[derive(Deserialize)]
    struct Answer {
        status: ClipboardStatus,
    }
    let result = session
        .call("guestClipboardSet", json!({"text": text}))
        .await?;
    let Answer { status } = serde_json::from_value(result).map_err(CallError::Answer)?;
    Ok(status)
}

/// A shell on the target, as the desktop user, in an `xterm-256color` terminal.
#[derive(Debug)]
pub struct Terminal {
    channel: DataChannel,
}

/// Something the terminal sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalOutput {
    /// Bytes for the terminal emulator.
    Bytes(Vec<u8>),
    /// The terminal ended, with the device's reason if it gave one.
    Closed(String),
}

impl Terminal {
    /// Opens a terminal of `rows` by `columns` characters.
    ///
    /// # Errors
    ///
    /// Returns [`CallError::SessionClosed`] when the session has ended.
    pub async fn open(session: &Session, rows: u16, columns: u16) -> Result<Self, CallError> {
        let terminal = Self {
            channel: session.open_channel(TERMINAL_LABEL).await?,
        };
        // The device opens the shell at 0 by 0 and waits for the first size.
        terminal
            .resize(rows, columns)
            .await
            .map_err(|ChannelClosed| CallError::SessionClosed)?;
        Ok(terminal)
    }

    /// Sends keyboard input, such as typed or pasted text.
    ///
    /// # Errors
    ///
    /// Returns [`ChannelClosed`] when the terminal has ended.
    pub async fn write(&self, input: &[u8]) -> Result<(), ChannelClosed> {
        // A terminal takes its input as a byte stream, so a long paste can go in pieces
        // small enough to share the channel with what follows.
        for piece in input.chunks(TERMINAL_CHUNK_BYTES) {
            self.channel.send_binary(piece.to_vec()).await?;
        }
        Ok(())
    }

    /// Changes the terminal's size.
    ///
    /// # Errors
    ///
    /// Returns [`ChannelClosed`] when the terminal has ended.
    pub async fn resize(&self, rows: u16, columns: u16) -> Result<(), ChannelClosed> {
        self.channel
            .send_text(json!({"rows": rows, "cols": columns}).to_string())
            .await
    }

    /// Returns the next output, or `None` after [`TerminalOutput::Closed`].
    pub async fn recv(&mut self) -> Option<TerminalOutput> {
        // The device sends a refusal or exit reason as one text line before closing.
        let mut reason = String::new();
        loop {
            match self.channel.recv().await? {
                ChannelMessage::Binary(bytes) => return Some(TerminalOutput::Bytes(bytes)),
                ChannelMessage::Text(text) => reason = text.trim().to_owned(),
                ChannelMessage::Closed => return Some(TerminalOutput::Closed(reason)),
                ChannelMessage::Open => {}
            }
        }
    }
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
    #[error("the device refused the file")]
    Call(#[from] CallError),
    /// The device answered with a number of transfers other than one for one file.
    #[error("the device opened {0} transfers for one file")]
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
/// `progress` is called with the bytes sent so far after every chunk.
///
/// # Errors
///
/// Returns [`FileDropError`] when the path is not a regular file, cannot be read, the
/// device refuses it, the transfer stalls, or the channel closes without an outcome.
pub async fn drop_file(
    session: &Session,
    path: &Path,
    mut progress: impl FnMut(u64),
) -> Result<FileOutcome, FileDropError> {
    #[derive(Deserialize)]
    struct DropAnswer {
        channel: String,
        transfers: Vec<u32>,
    }
    struct PendingSend {
        length: u64,
        future:
            std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), ChannelClosed>> + Send>>,
    }
    let read_error = |source| FileDropError::Read {
        path: path.to_path_buf(),
        source,
    };
    let mut file = tokio::fs::File::open(path).await.map_err(read_error)?;
    let metadata = file.metadata().await.map_err(read_error)?;
    if !metadata.is_file() {
        return Err(FileDropError::NotAFile {
            path: path.to_path_buf(),
        });
    }
    let size = metadata.len();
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

    // Send within the credit the target grants; credits and the outcome arrive as text.
    // Select incoming messages while waiting for send budget so an early Done, cancel or
    // channel close is acted on immediately instead of deadlocking.
    let mut credit: u64 = 0;
    let mut sent: u64 = 0;
    let mut pending_send: Option<PendingSend> = None;
    loop {
        while let Some(message) = channel.try_recv() {
            if let Some(outcome) = on_file_message(message, &mut credit)? {
                return Ok(outcome);
            }
        }
        if pending_send.is_none() && credit > 0 && sent < size {
            let length = credit.min(size - sent).min(FILE_CHUNK_BYTES as u64);
            // Each message is the transfer id, little-endian, then the bytes.
            let mut message = transfer.to_le_bytes().to_vec();
            message.resize(4 + usize::try_from(length).unwrap_or(FILE_CHUNK_BYTES), 0);
            let (_, body) = message.split_at_mut(4);
            file.read_exact(body).await.map_err(read_error)?;
            pending_send = Some(PendingSend {
                length,
                future: Box::pin(channel.send_binary_detached(message)),
            });
        }
        if let Some(pending) = pending_send.as_mut() {
            let chunk_length = pending.length;
            tokio::select! {
                biased;
                received = channel.recv() => {
                    let message = received.ok_or(FileDropError::ChannelClosed)?;
                    if let Some(outcome) = on_file_message(message, &mut credit)? {
                        return Ok(outcome);
                    }
                }
                result = &mut pending.future => {
                    pending_send = None;
                    result.map_err(|ChannelClosed| FileDropError::ChannelClosed)?;
                    sent += chunk_length;
                    credit = credit.saturating_sub(chunk_length);
                    progress(sent);
                }
                () = tokio::time::sleep(FILE_IDLE_TIMEOUT) => {
                    return Err(FileDropError::Timeout);
                }
            }
        } else {
            let message = tokio::time::timeout(FILE_IDLE_TIMEOUT, channel.recv())
                .await
                .map_err(|_| FileDropError::Timeout)?
                .ok_or(FileDropError::ChannelClosed)?;
            if let Some(outcome) = on_file_message(message, &mut credit)? {
                return Ok(outcome);
            }
        }
    }
}

/// Applies a message of the file channel; returns the outcome once the target reports it.
fn on_file_message(
    message: ChannelMessage,
    credit: &mut u64,
) -> Result<Option<FileOutcome>, FileDropError> {
    match message {
        ChannelMessage::Text(text) => match FileMessage::parse(&text) {
            Some(FileMessage::Credit { bytes }) => *credit = credit.saturating_add(bytes),
            Some(FileMessage::Done { status, path }) => {
                return Ok(Some(FileOutcome { status, path }));
            }
            None => tracing::debug!(%text, "ignored file channel message"),
        },
        ChannelMessage::Closed => return Err(FileDropError::ChannelClosed),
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
            ChannelMessage::Text(r#"{"type":"credit","bytes":100}"#.into()),
            &mut credit,
        )?;
        assert_that!(outcome, none());
        assert_that!(credit, eq(u64::MAX));

        let outcome = on_file_message(
            ChannelMessage::Text(r#"{"type":"done","status":"ok","path":"/tmp/a.txt"}"#.into()),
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
            on_file_message(ChannelMessage::Closed, &mut credit),
            err(matches_pattern!(FileDropError::ChannelClosed))
        );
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
