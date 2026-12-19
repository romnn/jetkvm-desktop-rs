//! A native desktop client for JetKVM devices.
//!
//! Three threads share the work: a tokio runtime runs the session, a decoder thread
//! decodes video, and the main thread owns the window, draws, and forwards input.

mod app;
mod connection;
mod guest;
mod hud;
mod input;
mod keymap;
mod machine;
mod pipeline;
mod terminal;

use std::sync::Arc;
use std::time::Duration;

use clap::Parser as _;
use color_eyre::eyre;
use jetkvm_client::session::{Session, SessionEvent};
use jetkvm_client::system_state::{Broker, Feed};
use tokio::sync::watch;
use winit::event_loop::EventLoop;

use crate::app::App;
use crate::connection::Status;
use crate::guest::TransferUpdate;
use crate::hud::HudConfig;
use crate::machine::MenuPick;
use crate::machine::command::MachineOptions;
use crate::pipeline::DecoderOutput;
use crate::terminal::TerminalEvent;

/// Connects to a JetKVM and shows its screen.
#[derive(Debug, clap::Parser)]
#[command(version, args_conflicts_with_subcommands = true)]
struct Options {
    #[command(subcommand)]
    command: Option<Command>,
    /// The device's address, such as `192.168.1.50` or `jetkvm.local`.
    #[arg(env = "JETKVM_ADDRESS")]
    address: Option<String>,
    /// Shows a heads-up display of the stream's frame rates, latency and network
    /// statistics in a corner of the video, and of the device's temperature, load and
    /// memory when it publishes them over MQTT.
    #[arg(long)]
    hud: bool,
    /// With `--hud`, reads the device's state from this MQTT broker, as `host[:port]`,
    /// instead of the one in the device's settings; only a broker named here gets the
    /// password in `JETKVM_MQTT_PASSWORD`.
    #[arg(long, env = "JETKVM_MQTT_BROKER")]
    mqtt_broker: Option<String>,
}

#[derive(Debug, clap::Subcommand)]
enum Command {
    Machine(MachineOptions),
}

/// What other threads tell the window.
#[derive(Debug)]
pub enum UserEvent {
    /// A decoded frame is waiting in the current session's slot.
    FrameReady,
    /// A new session is connected.
    Session {
        /// Input goes to it from now on.
        session: Session,
        /// What its decoder hands over.
        output: Arc<DecoderOutput>,
        /// The device's state, while the HUD is on.
        device: Option<watch::Receiver<Feed>>,
    },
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
    /// What the current session's device offers to power the target with.
    Power(jetkvm_client::power::Power),
    /// What the current session's power extension reported as the session connected.
    PowerReading(jetkvm_client::power::Reading),
    /// The user picked an item of the Machine menu.
    Menu(MenuPick),
    /// The power action sent last ended: sent, or why its outcome is unknown.
    PowerSent(Result<(), String>),
}

fn main() -> eyre::Result<()> {
    color_eyre::install()?;
    // tungstenite logs the signaling upgrade request at trace level, and with it the login
    // cookie, so its handshake never logs.
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "info".into())
        .add_directive("tungstenite::handshake::client=off".parse()?);
    tracing_subscriber::fmt().with_env_filter(filter).init();
    let Options {
        command,
        address,
        hud,
        mqtt_broker,
    } = Options::parse();
    let hud = hud.then(|| hud_config(mqtt_broker)).transpose()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("network")
        .enable_all()
        .build()?;
    let result = match (command, address) {
        (Some(Command::Machine(options)), _) => machine::command::run(&options, &runtime),
        (None, Some(address)) => show(address, hud, &runtime),
        (None, None) => Err(eyre::eyre!(
            "pass the device's address, or set JETKVM_ADDRESS"
        )),
    };
    runtime.shutdown_timeout(Duration::from_millis(200));
    result
}

/// Sets the HUD up to read the device's state from `broker`, or the device's own.
///
/// The password comes only from the environment, never the command line, where other users
/// can read it, and goes only to a broker the user named.
fn hud_config(broker: Option<String>) -> eyre::Result<HudConfig> {
    let password = match std::env::var("JETKVM_MQTT_PASSWORD") {
        Ok(password) => Some(password),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            eyre::bail!("JETKVM_MQTT_PASSWORD is not valid UTF-8")
        }
    };
    if let Some(address) = broker {
        return Ok(HudConfig {
            broker: Broker::named(&address, password).map_err(|reason| eyre::eyre!(reason))?,
            password_ignored: false,
        });
    }
    let password_ignored = password.is_some();
    if password_ignored {
        tracing::warn!(
            "JETKVM_MQTT_PASSWORD goes only to a broker named with JETKVM_MQTT_BROKER; \
             connecting to the device's broker without it"
        );
    }
    Ok(HudConfig {
        broker: Broker::Device,
        password_ignored,
    })
}

/// Shows the device's screen in a window until it is closed, with the HUD when `hud` is
/// set.
fn show(
    address: String,
    hud: Option<HudConfig>,
    runtime: &tokio::runtime::Runtime,
) -> eyre::Result<()> {
    let mut event_loop = EventLoop::<UserEvent>::with_user_event();
    machine::prepare_event_loop(&mut event_loop);
    let event_loop = event_loop.build()?;
    let mut app = App::new(
        runtime.handle().clone(),
        event_loop.create_proxy(),
        address,
        hud,
    );
    event_loop.run_app(&mut app)?;
    // Closing releases every key and button the target holds, which stopping the runtime
    // first would cut short.
    if let Some(session) = app.take_session() {
        session.close();
        runtime.block_on(session.closed());
    }
    Ok(())
}
