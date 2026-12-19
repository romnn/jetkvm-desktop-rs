//! A native desktop client for JetKVM devices.
//!
//! Three threads share the work: a tokio runtime runs the session, a decoder thread
//! decodes video, and the main thread owns the window, draws, and forwards input.

mod app;
mod connection;
mod guest;
mod input;
mod keymap;
mod pipeline;
mod terminal;

use std::sync::Arc;
use std::time::Duration;

use clap::Parser as _;
use color_eyre::eyre;
use jetkvm_client::session::{Session, SessionEvent};
use winit::event_loop::EventLoop;

use crate::app::App;
use crate::connection::Status;
use crate::guest::TransferUpdate;
use crate::pipeline::FrameSlot;
use crate::terminal::TerminalEvent;

/// Connects to a JetKVM and shows its screen.
#[derive(Debug, clap::Parser)]
#[command(version)]
struct Options {
    /// The device's address, such as `192.168.1.50` or `jetkvm.local`.
    #[arg(env = "JETKVM_ADDRESS")]
    address: String,
}

/// What other threads tell the window.
#[derive(Debug)]
pub enum UserEvent {
    /// A decoded frame is waiting in the slot.
    FrameReady,
    /// A new session is connected; input goes to it from now on.
    Session(Session),
    /// The current session reported something.
    SessionEvent(SessionEvent),
    /// The connection's state changed.
    Status(Status),
    /// The target's clipboard text, read when the window lost focus.
    GuestClipboard(String),
    /// A file drop progressed or ended.
    Transfer(TransferUpdate),
    /// The guest terminal sent output or ended.
    Terminal(TerminalEvent),
}

fn main() -> eyre::Result<()> {
    color_eyre::install()?;
    // tungstenite logs the signaling upgrade request at trace level, and with it the login
    // cookie, so its handshake never logs.
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "info".into())
        .add_directive("tungstenite::handshake::client=off".parse()?);
    tracing_subscriber::fmt().with_env_filter(filter).init();
    let Options { address } = Options::parse();

    let event_loop = EventLoop::<UserEvent>::with_user_event().build()?;
    let slot = Arc::new(FrameSlot::default());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("network")
        .enable_all()
        .build()?;

    let mut app = App::new(
        runtime.handle().clone(),
        event_loop.create_proxy(),
        address,
        slot,
    );
    event_loop.run_app(&mut app)?;
    // Closing releases every key and button the target holds, which stopping the runtime
    // first would cut short.
    if let Some(session) = app.take_session() {
        session.close();
        runtime.block_on(session.closed());
    }
    runtime.shutdown_timeout(Duration::from_millis(200));
    Ok(())
}
