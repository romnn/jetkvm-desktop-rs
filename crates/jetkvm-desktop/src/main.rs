//! A native desktop client for JetKVM devices.
//!
//! Three threads share the work: a tokio runtime runs the session, a decoder thread
//! decodes video, and the main thread owns the window, draws, and forwards input.

mod app;
mod audio;
mod connection;
mod guest;
mod hud;
mod input;
mod keymap;
mod machine;
mod measure;
mod pipeline;
mod prompts;
mod side;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use clap::Parser as _;
use color_eyre::eyre::{self, WrapErr as _};
use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::session::{Cipher, Session, SessionEvent, Statistics};
use jetkvm_desktop_client::system_state::{Broker, Feed, Login};
use jetkvm_desktop_video::{Acceleration, Scaling};
use tokio::sync::watch;
use winit::event_loop::{DeviceEvents, EventLoop};
use winit::window::WindowId;

use crate::app::App;
use crate::audio::{AudioControl, AudioStatus};
use crate::connection::Status;
use crate::guest::TransferUpdate;
use crate::machine::MenuPick;
use crate::machine::command::MachineOptions;
use crate::pipeline::DecoderOutput;

/// Connects to a JetKVM and shows its screen.
#[derive(Debug, clap::Parser)]
#[command(version, args_conflicts_with_subcommands = true)]
struct Options {
    #[command(subcommand)]
    command: Option<Command>,
    /// The device's address, such as `192.168.1.50`, `jetkvm.local:8080` or the URL of its web
    /// page, `http://jetkvm.local/`.
    #[arg(env = "JETKVM_ADDRESS")]
    address: Option<String>,
    /// Shows a heads-up display of the stream's frame rates, latency and network
    /// statistics in a corner of the video, and of the device's temperature, load and
    /// memory when it publishes them over MQTT.
    #[arg(long)]
    hud: bool,
    /// Reads the device's temperature, load and memory from this MQTT broker, as
    /// `host[:port]`, instead of the one in the device's settings; only a broker named here
    /// gets the login in `JETKVM_MQTT_USERNAME` and `JETKVM_MQTT_PASSWORD`, in cleartext.
    #[arg(long, env = "JETKVM_MQTT_BROKER")]
    mqtt_broker: Option<String>,
    /// Decodes video only in software, without opening the GPU's video decoder: the way
    /// around a hardware decoder or driver that fails.
    #[arg(long)]
    software_decoding: bool,
    /// How the video is scaled to the window, from the cheapest to the sharpest: `bilinear`,
    /// `area`, `bicubic` or `lanczos`; the status panel changes it while the window is
    /// open.
    #[arg(long, default_value_t)]
    scaling: Scaling,
    /// The SRTP cipher to prefer for the media: `aes128-cm`, the cheapest for the device,
    /// `aes128-gcm` or `aes256-gcm`.
    /// The DTLS server chooses among all three, which with the device's firmware is this
    /// client, so the preference holds there.
    #[arg(long, default_value_t)]
    cipher: Cipher,
    /// Leaves the target's audio out: the client asks the device for none, and looks at
    /// no sound device.
    #[arg(long)]
    no_audio: bool,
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
    /// The decoder thread took the current session's video.
    DecoderStarted,
    /// A new session is connected.
    Session {
        /// Input goes to it from now on.
        session: Session,
        /// What its decoder hands over.
        output: Arc<DecoderOutput>,
        /// The device's own state.
        device: watch::Receiver<Feed>,
        /// Its audio player, unless audio is off.
        audio: Option<AudioControl>,
    },
    /// The current session's audio changed.
    Audio(AudioStatus),
    /// The current session's newest statistics.
    Statistics(Statistics),
    /// The current session went a step further.
    SessionEvent(SessionEvent),
    /// The current session's device reported something new, which the session holds; clearing
    /// the flag before reading it asks for the next wake-up.
    DeviceState(Arc<AtomicBool>),
    /// The connection's state changed.
    Status(Status),
    /// The target's clipboard text, read when the window lost focus.
    GuestClipboard(String),
    /// A file drop progressed or ended.
    Transfer(TransferUpdate),
    /// What the current session's device offers to power the target with.
    Power(jetkvm_desktop_client::power::Power),
    /// What the current session's power extension reported as the session connected.
    PowerReading(jetkvm_desktop_client::power::Reading),
    /// The user picked an item of the Machine menu.
    Menu(MenuPick),
    /// The power action sent last ended: sent, or why its outcome is unknown.
    PowerSent(Result<(), String>),
    /// The user did something in the side window.
    Side(crate::side::snapshot::Action),
    /// The side window's thread ended, and let go of the window.
    SideEnded {
        /// The window.
        window: WindowId,
        /// Why the thread ended.
        ended: crate::side::Ended,
    },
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
        software_decoding,
        scaling,
        cipher,
        no_audio,
    } = Options::parse();
    let acceleration = if software_decoding {
        Acceleration::Off
    } else {
        Acceleration::Hardware
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("network")
        .enable_all()
        .build()?;
    let result = match (command, address) {
        (Some(Command::Machine(options)), _) => machine::command::run(&options, &runtime),
        // Parsed only here, so a `JETKVM_ADDRESS` set for the window cannot fail a subcommand.
        (None, Some(address)) => show(
            address
                .parse::<DeviceAddress>()
                .wrap_err_with(|| format!("{address:?} is no device address"))?,
            Preferences {
                hud,
                state_source: state_source(mqtt_broker)?,
                playback: Playback {
                    acceleration,
                    audio: !no_audio,
                },
                scaling,
                cipher,
            },
            &runtime,
        ),
        (None, None) => Err(eyre::eyre!(
            "pass the device's address, or set JETKVM_ADDRESS"
        )),
    };
    runtime.shutdown_timeout(Duration::from_millis(200));
    result
}

/// Where the device's own state comes from.
pub struct StateSource {
    /// The broker it publishes to.
    pub broker: Broker,
    /// Whether a login is set without a broker named to send it to.
    pub login_ignored: bool,
}

/// Reads the device's state from `broker`, or the one in the device's settings.
///
/// The login comes only from the environment, never the command line, where other users
/// can read it, and goes only to a broker the user named.
fn state_source(broker: Option<String>) -> eyre::Result<StateSource> {
    // An empty username is no username: the broker would get a password without one.
    let username = environment("JETKVM_MQTT_USERNAME")?.filter(|name| !name.is_empty());
    let login = match (username, environment("JETKVM_MQTT_PASSWORD")?) {
        (Some(username), password) => Some(Login { username, password }),
        (None, Some(_)) => eyre::bail!("JETKVM_MQTT_PASSWORD needs JETKVM_MQTT_USERNAME"),
        (None, None) => None,
    };
    if let Some(address) = broker {
        return Ok(StateSource {
            broker: Broker::named(&address, login).map_err(|reason| eyre::eyre!(reason))?,
            login_ignored: false,
        });
    }
    let login_ignored = login.is_some();
    if login_ignored {
        tracing::warn!(
            "the MQTT login goes only to a broker named with JETKVM_MQTT_BROKER; connecting \
             to the device's broker without it"
        );
    }
    Ok(StateSource {
        broker: Broker::Device,
        login_ignored,
    })
}

/// Returns the environment variable `name`, if set.
fn environment(name: &str) -> eyre::Result<Option<String>> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => eyre::bail!("{name} is not valid UTF-8"),
    }
}

/// How the window plays the device's media.
#[derive(Debug, Clone, Copy)]
pub struct Playback {
    /// How far video may be decoded in hardware.
    pub acceleration: Acceleration,
    /// Whether the target's audio plays.
    pub audio: bool,
}

/// What the command line chose for the windows.
pub struct Preferences {
    /// Whether the HUD shows over the video.
    pub hud: bool,
    /// Where the device's own state comes from.
    pub state_source: StateSource,
    /// How media plays.
    pub playback: Playback,
    /// How the video is scaled, until the user picks another way.
    pub scaling: Scaling,
    /// The SRTP cipher to ask the device for first.
    pub cipher: Cipher,
}

/// Shows the device's screen in the viewer, with the side window beside it, until the viewer is
/// closed.
fn show(
    address: DeviceAddress,
    preferences: Preferences,
    runtime: &tokio::runtime::Runtime,
) -> eyre::Result<()> {
    let mut event_loop = EventLoop::<UserEvent>::with_user_event();
    machine::prepare_event_loop(&mut event_loop);
    let event_loop = event_loop.build()?;
    // Input comes from the window's own events; raw device input, which winit otherwise
    // delivers on Windows and X11 while the window has focus, would wake the loop a second
    // time for every mouse movement.
    event_loop.listen_device_events(DeviceEvents::Never);
    let mut app = App::new(
        runtime.handle().clone(),
        event_loop.create_proxy(),
        address,
        preferences,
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
