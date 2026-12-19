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
pub(super) const SCTP_BUFFER_BYTES: usize = 1024 * 1024;

/// The part of [`SCTP_BUFFER_BYTES`] that channels opened with
/// [`Session::open_channel`](super::Session::open_channel) never take, so HID reports and
/// calls always find room: the largest call, and a full HID queue.
pub(super) const CONTROL_RESERVE_BYTES: usize = super::MAX_MESSAGE_BYTES + 16 * 1024;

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
    pub(super) sender: ChannelSender,
    pub(super) receiver: ChannelReceiver,
}

/// The sending half of a [`DataChannel`].
#[derive(Debug)]
pub struct ChannelSender {
    pub(super) id: ChannelId,
    pub(super) commands: mpsc::UnboundedSender<Command>,
    pub(super) budget: Arc<Semaphore>,
}

/// The receiving half of a [`DataChannel`].
#[derive(Debug)]
pub struct ChannelReceiver {
    pub(super) incoming: mpsc::UnboundedReceiver<ChannelMessage>,
}

impl DataChannel {
    /// Borrows the two halves apart, so a send can wait for budget while messages are
    /// received.
    pub fn split(&mut self) -> (&ChannelSender, &mut ChannelReceiver) {
        (&self.sender, &mut self.receiver)
    }

    /// Sends a binary message, waiting while earlier messages fill the send budget.
    ///
    /// # Errors
    ///
    /// Returns [`ChannelClosed`] when the channel or its session has ended.
    pub async fn send_binary(&self, data: Vec<u8>) -> Result<(), ChannelClosed> {
        self.sender.send_binary(data).await
    }

    /// Sends a text message, waiting while earlier messages fill the send budget.
    ///
    /// # Errors
    ///
    /// Returns [`ChannelClosed`] when the channel or its session has ended.
    pub async fn send_text(&self, text: String) -> Result<(), ChannelClosed> {
        self.sender.send(false, text.into_bytes()).await
    }

    /// Returns the next message, or `None` once [`ChannelMessage::Closed`] was returned.
    pub async fn recv(&mut self) -> Option<ChannelMessage> {
        self.receiver.recv().await
    }
}

impl ChannelSender {
    /// Sends a binary message, waiting while earlier messages fill the send budget.
    ///
    /// # Errors
    ///
    /// Returns [`ChannelClosed`] when the channel or its session has ended.
    pub async fn send_binary(&self, data: Vec<u8>) -> Result<(), ChannelClosed> {
        self.send(true, data).await
    }

    async fn send(&self, binary: bool, data: Vec<u8>) -> Result<(), ChannelClosed> {
        // A message larger than the whole budget takes all of it rather than waiting forever.
        let cost = u32::try_from(data.len().clamp(1, OUTBOX_BYTES)).unwrap_or(u32::MAX);
        let permit = Arc::clone(&self.budget)
            .acquire_many_owned(cost)
            .await
            .map_err(|_| ChannelClosed)?;
        let message = Outgoing {
            binary,
            data,
            budget: permit,
        };
        self.commands
            .send(Command::ChannelSend {
                id: self.id,
                message,
            })
            .map_err(|_| ChannelClosed)
    }
}

impl ChannelReceiver {
    /// Returns the next message, or `None` once [`ChannelMessage::Closed`] was returned.
    pub async fn recv(&mut self) -> Option<ChannelMessage> {
        self.incoming.recv().await
    }
}

impl Drop for DataChannel {
    fn drop(&mut self) {
        // A session that has ended has closed the channel already.
        if self
            .sender
            .commands
            .send(Command::CloseChannel(self.sender.id))
            .is_err()
        {
            tracing::debug!("channel dropped after its session ended");
        }
    }
}
