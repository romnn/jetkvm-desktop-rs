//! Data channels opened during a session, such as the guest terminal and file drops.

use std::sync::Arc;

use str0m::channel::ChannelId;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

use super::Command;

/// The bytes a channel may have queued for SCTP; a sender waits while they are used up.
pub(super) const OUTBOX_BYTES: usize = 64 * 1024;

/// The bytes a channel may have in SCTP, sent but not yet acknowledged, before its
/// queued messages wait.
///
/// With a file message on top this stays under 100 KiB in flight, which the device's
/// receive buffer takes in one burst; more is lost and collapses the congestion window.
pub(super) const CHANNEL_WINDOW_BYTES: usize = 64 * 1024;

/// The bytes SCTP may hold across all channels.
///
/// It leaves room beside several channel windows, so a keystroke or call is never
/// refused because a transfer filled the buffer.
pub(super) const SCTP_BUFFER_BYTES: usize = 1024 * 1024;

/// A message received on a data channel, or a change of its state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelMessage {
    /// The channel opened; messages sent before this were queued and go out now.
    Open,
    /// A text message.
    Text(String),
    /// A binary message.
    Binary(Vec<u8>),
    /// The channel closed; nothing follows.
    Closed,
}

/// The channel closed before a message could be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the data channel is closed")]
pub struct ChannelClosed;

/// A message on its way out, holding its share of the channel's send budget until SCTP
/// has taken it.
pub(super) struct Outgoing {
    pub(super) binary: bool,
    pub(super) data: Vec<u8>,
    #[expect(
        dead_code,
        reason = "held, never read: dropping the message returns its bytes to the budget"
    )]
    pub(super) budget: OwnedSemaphorePermit,
}

/// A data channel of a session.
///
/// Dropping the handle closes the channel.
#[derive(Debug)]
pub struct DataChannel {
    pub(super) id: ChannelId,
    pub(super) commands: mpsc::UnboundedSender<Command>,
    pub(super) budget: Arc<Semaphore>,
    pub(super) incoming: mpsc::UnboundedReceiver<ChannelMessage>,
}

impl DataChannel {
    /// Sends a binary message, waiting while earlier messages fill the send budget.
    ///
    /// # Errors
    ///
    /// Returns [`ChannelClosed`] when the channel or its session has ended.
    pub async fn send_binary(&self, data: Vec<u8>) -> Result<(), ChannelClosed> {
        self.send(true, data).await
    }

    /// Sends a text message, waiting while earlier messages fill the send budget.
    ///
    /// # Errors
    ///
    /// Returns [`ChannelClosed`] when the channel or its session has ended.
    pub async fn send_text(&self, text: String) -> Result<(), ChannelClosed> {
        self.send(false, text.into_bytes()).await
    }

    /// Returns the next message, or `None` once [`ChannelMessage::Closed`] was returned.
    pub async fn recv(&mut self) -> Option<ChannelMessage> {
        self.incoming.recv().await
    }

    /// Returns a message that has already arrived, without waiting.
    pub fn try_recv(&mut self) -> Option<ChannelMessage> {
        self.incoming.try_recv().ok()
    }

    /// Returns a future that sends a binary message without borrowing `self`, so callers
    /// can select it against [`Self::recv`].
    pub(crate) fn send_binary_detached(
        &self,
        data: Vec<u8>,
    ) -> impl std::future::Future<Output = Result<(), ChannelClosed>> + Send + 'static {
        let id = self.id;
        let commands = self.commands.clone();
        let budget = Arc::clone(&self.budget);
        async move { send_with(id, &commands, &budget, true, data).await }
    }

    async fn send(&self, binary: bool, data: Vec<u8>) -> Result<(), ChannelClosed> {
        send_with(self.id, &self.commands, &self.budget, binary, data).await
    }
}

async fn send_with(
    id: ChannelId,
    commands: &mpsc::UnboundedSender<Command>,
    budget: &Arc<Semaphore>,
    binary: bool,
    data: Vec<u8>,
) -> Result<(), ChannelClosed> {
    // A message larger than the whole budget takes all of it rather than waiting forever.
    let cost = u32::try_from(data.len().clamp(1, OUTBOX_BYTES)).unwrap_or(u32::MAX);
    let permit = Arc::clone(budget)
        .acquire_many_owned(cost)
        .await
        .map_err(|_| ChannelClosed)?;
    let message = Outgoing {
        binary,
        data,
        budget: permit,
    };
    commands
        .send(Command::ChannelSend { id, message })
        .map_err(|_| ChannelClosed)
}

impl Drop for DataChannel {
    fn drop(&mut self) {
        // A session that has ended has closed the channel already.
        if self.commands.send(Command::CloseChannel(self.id)).is_err() {
            tracing::debug!("channel dropped after its session ended");
        }
    }
}
