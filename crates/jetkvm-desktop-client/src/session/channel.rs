//! Data channels opened during a session, such as the guest terminal and file drops.

use std::sync::Arc;

use str0m::channel::ChannelId;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

use super::{CloseReason, Command};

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

/// The received bytes a channel's reader may hold before the session closes the channel,
/// room for four of the largest messages str0m takes in, of 256 KiB.
pub(super) const INBOX_BYTES: usize = 1024 * 1024;

/// The received bytes the readers of all channels may hold together, however many channels
/// were opened and however long their messages are kept; a message that finds no room closes
/// its channel too.
pub(super) const SESSION_INBOX_BYTES: usize = 4 * INBOX_BYTES;

/// What a received message costs at the least, so that however small its messages are, a
/// channel holds no more than a bounded number.
const INBOX_MESSAGE_FLOOR: usize = 256;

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
    Closed(ChannelEnd),
}

/// Why a data channel closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelEnd {
    /// The device or the handle closed it.
    Closed,
    /// The session ended, for this reason.
    SessionEnded(CloseReason),
    /// Its reader held [`INBOX_BYTES`] of received messages, so the session closed it rather
    /// than hold more.
    Overflowed,
}

/// A received message, which holds its share of the channel's inbox until it is dropped, so
/// whoever consumes it last decides when the channel takes more.
#[derive(Debug)]
pub struct Delivery {
    message: ChannelMessage,
    share: InboxShare,
}

/// A received message's share of its channel's inbox and the session's, which go back when
/// it is dropped; a change of state holds neither.
#[derive(Debug)]
pub(crate) struct InboxShare {
    #[expect(
        dead_code,
        reason = "held, never read: dropping the share returns its bytes to the channel's inbox"
    )]
    channel: Option<OwnedSemaphorePermit>,
    #[expect(
        dead_code,
        reason = "held, never read: dropping the share returns its bytes to the session's inbox"
    )]
    session: Option<OwnedSemaphorePermit>,
}

impl Delivery {
    /// Charges `message` to its channel's `inbox` and the `session`'s, or returns `None` when
    /// either is full.
    pub(super) fn charge(
        message: ChannelMessage,
        inbox: &Arc<Semaphore>,
        session: &Arc<Semaphore>,
    ) -> Option<Self> {
        let bytes = match &message {
            ChannelMessage::Text(text) => text.len(),
            ChannelMessage::Binary(bytes) => bytes.len(),
            ChannelMessage::Open | ChannelMessage::Closed(_) => 0,
        };
        // A message larger than the whole inbox never fits, which closes the channel too.
        let cost = u32::try_from(bytes.max(INBOX_MESSAGE_FLOOR)).unwrap_or(u32::MAX);
        let channel = Arc::clone(inbox).try_acquire_many_owned(cost).ok()?;
        let session = Arc::clone(session).try_acquire_many_owned(cost).ok()?;
        Some(Self {
            message,
            share: InboxShare {
                channel: Some(channel),
                session: Some(session),
            },
        })
    }

    /// A change of the channel's state, of which a channel has one of each kind, outside the
    /// inbox's bytes.
    pub(super) fn state(message: ChannelMessage) -> Self {
        Self {
            message,
            share: InboxShare {
                channel: None,
                session: None,
            },
        }
    }

    /// Returns the message.
    #[must_use]
    pub fn message(&self) -> &ChannelMessage {
        &self.message
    }

    /// Returns the message and its share of the inbox, for a consumer that keeps the
    /// message's contents until it is done with them.
    pub(crate) fn into_parts(self) -> (ChannelMessage, InboxShare) {
        (self.message, self.share)
    }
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
    /// The channel's share of the session's requests, which goes along with its close.
    pub(super) permit: Option<OwnedSemaphorePermit>,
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
    pub(super) incoming: mpsc::UnboundedReceiver<Delivery>,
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
        self.sender.send_text(text).await
    }

    /// Returns the next message, or `None` once [`ChannelMessage::Closed`] was returned.
    pub async fn recv(&mut self) -> Option<Delivery> {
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

    /// Sends a text message, waiting while earlier messages fill the send budget.
    ///
    /// # Errors
    ///
    /// Returns [`ChannelClosed`] when the channel or its session has ended.
    pub async fn send_text(&self, text: String) -> Result<(), ChannelClosed> {
        self.send(false, text.into_bytes()).await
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
    pub async fn recv(&mut self) -> Option<Delivery> {
        self.incoming.recv().await
    }
}

impl Drop for DataChannel {
    fn drop(&mut self) {
        // A session that has ended has closed the channel already.
        if self
            .sender
            .commands
            .send(Command::CloseChannel {
                id: self.sender.id,
                permit: self.permit.take(),
            })
            .is_err()
        {
            tracing::debug!("channel dropped after its session ended");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Received messages fill their channel's inbox by their size, or by the floor for small
    /// ones, until the reader lets go of one; a change of state costs nothing.
    #[test]
    fn deliveries_hold_their_share_of_the_inbox_until_dropped() {
        let inbox = Arc::new(Semaphore::new(INBOX_BYTES));
        let session = Arc::new(Semaphore::new(SESSION_INBOX_BYTES));
        let message = |bytes: usize| ChannelMessage::Binary(vec![0; bytes]);

        // Four of the largest messages fill the inbox, and a fifth finds no room.
        {
            let held: Vec<Delivery> = (0..4)
                .filter_map(|_| Delivery::charge(message(INBOX_BYTES / 4), &inbox, &session))
                .collect();
            assert_that!(held, len(eq(4)));
            assert_that!(inbox.available_permits(), eq(0));
            assert_that!(
                Delivery::charge(message(1), &inbox, &session).is_none(),
                eq(true)
            );
        }

        // Letting go of them makes room again, for a small message at the floor's cost; a
        // change of state takes no share.
        {
            let _small = Delivery::charge(message(1), &inbox, &session);
            let _open = Delivery::state(ChannelMessage::Open);
            assert_that!(
                inbox.available_permits(),
                eq(INBOX_BYTES - INBOX_MESSAGE_FLOOR)
            );
        }

        // A message longer than the whole inbox never fits, even once nothing else is held.
        assert_that!(
            Delivery::charge(message(INBOX_BYTES + 1), &inbox, &session).is_none(),
            eq(true)
        );
    }

    /// The session's inbox bounds what all channels hold together: once channels whose
    /// readers keep their messages fill it, a message on another channel finds no room, and
    /// it finds room again once those messages go.
    #[test]
    fn the_session_bounds_what_all_channels_hold() {
        let session = Arc::new(Semaphore::new(SESSION_INBOX_BYTES));
        let message = || ChannelMessage::Binary(vec![0; INBOX_BYTES]);

        let other = Arc::new(Semaphore::new(INBOX_BYTES));
        {
            // Channels that each fill their own inbox fill the session's.
            let full: Vec<Delivery> = (0..4)
                .filter_map(|_| {
                    Delivery::charge(message(), &Arc::new(Semaphore::new(INBOX_BYTES)), &session)
                })
                .collect();
            assert_that!(full, len(eq(4)));

            // Another channel, with its own inbox empty, finds no room until they let go.
            assert_that!(
                Delivery::charge(message(), &other, &session).is_none(),
                eq(true)
            );
        }
        assert_that!(
            Delivery::charge(message(), &other, &session).is_some(),
            eq(true)
        );
    }
}
