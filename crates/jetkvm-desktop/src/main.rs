//! A native desktop client for JetKVM devices.
//!
//! Three threads share the work: a tokio runtime runs the session, a decoder thread
//! decodes video, and the main thread owns the window, draws, and forwards input.

mod app;
mod audio;
mod config;
mod connection;
mod guest;
mod hud;
mod input;
mod keymap;
mod machine;
mod measure;
mod picker;
mod pipeline;
mod prompts;
mod reach;
mod side;
mod tv;
mod ways;

use std::path::PathBuf;
use std::process::{ExitCode, Termination as _};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use clap::Parser as _;
use color_eyre::eyre;
use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::session::{Cipher, Session};
use jetkvm_desktop_client::state::DeviceState;
use jetkvm_desktop_client::system_state::{Broker, Feed, Login};
use jetkvm_desktop_video::{Acceleration, Scaling};
use tokio::sync::{mpsc, watch};
use winit::event_loop::{DeviceEvents, EventLoop, EventLoopProxy};
use winit::platform::run_on_demand::EventLoopExtRunOnDemand as _;

use crate::app::App;
use crate::audio::{AudioControl, AudioStatus};
use crate::config::{Config, Place, Settings, Target};
use crate::connection::Status;
use crate::guest::TransferUpdate;
use crate::machine::MenuPick;
use crate::machine::command::MachineOptions;
use crate::pipeline::DecoderOutput;
use crate::ways::Way;

/// How long quitting waits for work that has not ended.
const QUIT_PATIENCE: Duration = Duration::from_millis(200);

/// Connects to a JetKVM and shows its screen.
#[derive(Debug, clap::Parser)]
#[command(version)]
struct Options {
    #[command(subcommand)]
    command: Option<Command>,
    /// Reads the settings from this file, instead of `jetkvm-desktop.toml` in the working
    /// directory or the user's own `jetkvm-desktop/config.toml`.
    #[arg(short, long, global = true, value_name = "FILE")]
    config: Option<PathBuf>,
    /// The name of a connection in the settings file, or the device's address, such as
    /// `192.168.1.50`, `jetkvm.local:8080` or the URL of its web page, `http://jetkvm.local/`.
    /// Without it, a window shows the machines there are to choose from.
    #[arg(env = "JETKVM_ADDRESS")]
    address: Option<String>,
    /// The address of OS Services on the computer behind the JetKVM, such as
    /// `office.example.ts.net:8080`, for a direct connection that the JetKVM stands in for
    /// whenever it fails.
    #[arg(long, value_name = "ADDRESS", requires = "address")]
    direct: Option<DeviceAddress>,
    /// Shows a heads-up display of the stream's frame rates, latency and network
    /// statistics in a corner of the video, and of the device's temperature, load and
    /// memory when it publishes them over MQTT.
    #[arg(long)]
    hud: bool,
    /// Reads the device's temperature, load and memory from this MQTT broker, as
    /// `host[:port]`, instead of the one in the device's settings; only a broker named here or
    /// in your own settings file gets the login in `JETKVM_MQTT_USERNAME` and
    /// `JETKVM_MQTT_PASSWORD`, in cleartext.
    #[arg(long, env = "JETKVM_MQTT_BROKER")]
    mqtt_broker: Option<String>,
    /// Decodes video only in software, without opening the GPU's video decoder: the way
    /// around a hardware decoder or driver that fails.
    #[arg(long)]
    software_decoding: bool,
    /// How the video is scaled to the window, from the cheapest to the sharpest: `bilinear`,
    /// `area`, `bicubic` or `lanczos`; `bilinear` unless the settings say otherwise.
    #[arg(long)]
    scaling: Option<Scaling>,
    /// The SRTP cipher to prefer for the media: `aes128-cm`, the default and the cheapest for
    /// the device, `aes128-gcm` or `aes256-gcm`.
    /// The DTLS server chooses among all three, which with the device's firmware is this
    /// client, so the preference holds there.
    #[arg(long)]
    cipher: Option<Cipher>,
    /// Leaves the target's audio out: the client asks the device for none, and looks at
    /// no sound device.
    #[arg(long)]
    no_audio: bool,
}

#[derive(Debug, clap::Subcommand)]
enum Command {
    Machine(MachineOptions),
}

/// Hands the window what other threads tell it.
#[derive(Clone)]
pub struct WindowProxy(Arc<dyn Fn(UserEvent) -> Result<(), WindowGone> + Send + Sync>);

/// The window went away.
#[derive(Debug)]
pub struct WindowGone;

impl WindowProxy {
    /// Hands every event to `send`.
    pub fn new(send: impl Fn(UserEvent) -> Result<(), WindowGone> + Send + Sync + 'static) -> Self {
        Self(Arc::new(send))
    }

    /// Hands `event` to the window.
    ///
    /// # Errors
    ///
    /// Fails once the window is gone.
    pub fn send_event(&self, event: UserEvent) -> Result<(), WindowGone> {
        let Self(send) = self;
        send(event)
    }

    /// Hands `event` to the window, for those who need not know that it is gone: the app ends
    /// with it.
    pub fn tell(&self, event: UserEvent) {
        if self.send_event(event).is_err() {
            tracing::debug!("the window is gone");
        }
    }
}

impl From<EventLoopProxy<UserEvent>> for WindowProxy {
    fn from(proxy: EventLoopProxy<UserEvent>) -> Self {
        Self::new(move |event| proxy.send_event(event).map_err(|_| WindowGone))
    }
}

/// The JetKVM behind a session, which stays the same whichever way is in use.
#[derive(Debug)]
pub struct Hardware {
    /// Its session, which powers the target.
    pub session: Session,
    /// What its session reports, of which the power extension's readings count.
    pub state: watch::Receiver<DeviceState>,
    /// Its own temperature, load and memory.
    pub device: watch::Receiver<Feed>,
}

/// What other threads tell the window.
#[derive(Debug)]
pub enum UserEvent {
    /// A decoded frame is waiting in the current session's slot.
    FrameReady,
    /// This way is in use from now on, with this session; the one before has ended.
    Session {
        /// The way.
        way: Way,
        /// Input goes to it from now on.
        session: Session,
        /// Whether it takes input already.
        input_ready: bool,
        /// What its decoder hands over.
        output: Arc<DecoderOutput>,
    },
    /// The player of the target's audio, or that there is none any more.
    Sound(Option<AudioControl>),
    /// The audio changed.
    Audio(AudioStatus),
    /// The current session has new statistics, which it holds.
    Statistics,
    /// The current session takes input from now on.
    InputReady,
    /// The current session ended, and none is in use.
    SessionEnded,
    /// A device reported something new, which its session holds; clearing the flag before reading
    /// it asks for the next wake-up.
    DeviceState(Arc<AtomicBool>),
    /// The state of this way's connection changed, whether or not it is in use.
    Status(Way, Status),
    /// A file drop progressed or ended.
    Transfer(TransferUpdate),
    /// The JetKVM takes calls, or its session ended.
    Hardware(Option<Hardware>),
    /// What the JetKVM offers to power the target with.
    Power(jetkvm_desktop_client::power::Power),
    /// What its power extension reported as its session connected.
    PowerReading(jetkvm_desktop_client::power::Reading),
    /// The user pressed Caps Lock, whose release goes unreported.
    CapsLock,
    /// The user picked an item of the Machine menu.
    Menu(MenuPick),
    /// Streaming to TVs has news, which wait where the window looks for them.
    TvNews,
    /// The TV that plays needs a keyframe to start or go on.
    TvNeedsKeyframe,
    /// The paired TVs are forgotten, or why they are not.
    TvsForgotten(Result<(), String>),
    /// The power action sent last ended: sent, or why its outcome is unknown.
    PowerSent(Result<(), String>),
    /// The user did something in the side window.
    Side(crate::side::snapshot::Action),
    /// The side window's thread ended, and let go of the window's surface.
    SideEnded {
        /// Whether it could not draw the window.
        failed: bool,
    },
    /// Quitting has waited long enough for the side window.
    Quit,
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
        config,
        address,
        direct,
        hud,
        mqtt_broker,
        software_decoding,
        scaling,
        cipher,
        no_audio,
    } = Options::parse();
    let config = Config::read(config)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("network")
        .enable_all()
        .build()?;
    let result = match command {
        Some(Command::Machine(options)) => machine::command::run(&options, &config, &runtime),
        // Looked up only here, so a `JETKVM_ADDRESS` set for the window cannot fail a subcommand.
        None => 'viewer: {
            let mut event_loop = event_loop()?;
            let target = match address {
                Some(address) => Some(config.find(&address)?),
                None => picker::pick(&mut event_loop, &config, runtime.handle())?,
            };
            let Some(Target {
                address,
                direct: known,
                settings,
                place,
            }) = target
            else {
                // The user closed the window without picking a machine.
                break 'viewer Ok(());
            };
            let login_allowed = mqtt_broker.is_some() || !config.found_locally;
            let chosen = Settings {
                scaling,
                software_decoding: software_decoding.then_some(true),
                cipher,
                mqtt_broker,
                ..Settings::default()
            };
            let Settings {
                scaling,
                audio,
                software_decoding,
                cipher,
                mqtt_broker,
                always_on_top,
                side_window,
                tv,
            } = chosen.or(settings);
            show(
                event_loop,
                address,
                direct.or(known),
                Preferences {
                    hud,
                    state_source: state_source(mqtt_broker, login_allowed)?,
                    playback: Playback {
                        acceleration: if software_decoding.unwrap_or(false) {
                            Acceleration::Off
                        } else {
                            Acceleration::Hardware
                        },
                        audio: !no_audio,
                    },
                    muted: !audio.unwrap_or(true),
                    scaling: scaling.unwrap_or_default(),
                    cipher: cipher.unwrap_or_default(),
                    always_on_top: always_on_top.unwrap_or(false),
                    side_window: side_window.unwrap_or(true),
                    tv: tv.unwrap_or(false),
                },
                place,
                &runtime,
            )
        }
    };
    runtime.shutdown_timeout(QUIT_PATIENCE);
    end(result.report() != ExitCode::SUCCESS)
}

/// Ends the process at once, from any thread.
///
/// Returning from `main` would run the exit handlers of the graphics driver, which crash or hang
/// the process when the decoder's thread is still destroying the graphics device.
pub fn end(failed: bool) -> ! {
    #[expect(unsafe_code, reason = "`_exit` takes any status and never returns")]
    unsafe {
        libc::_exit(i32::from(failed))
    }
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
/// can read it, and goes only to a broker the user named, not to one from a file that may be
/// someone else's, for which `login_allowed` is false.
fn state_source(broker: Option<String>, login_allowed: bool) -> eyre::Result<StateSource> {
    // An empty username is no username: the broker would get a password without one.
    let username = environment("JETKVM_MQTT_USERNAME")?.filter(|name| !name.is_empty());
    let login = match (username, environment("JETKVM_MQTT_PASSWORD")?) {
        (Some(username), password) => Some(Login { username, password }),
        (None, Some(_)) => eyre::bail!("JETKVM_MQTT_PASSWORD needs JETKVM_MQTT_USERNAME"),
        (None, None) => None,
    };
    let login_allowed = login_allowed && broker.is_some();
    let login_ignored = login.is_some() && !login_allowed;
    if login_ignored {
        tracing::warn!(
            "the MQTT login goes only to a broker named with JETKVM_MQTT_BROKER or in your own \
             settings file; connecting without it"
        );
    }
    let login = login.filter(|_| login_allowed);
    let broker = match broker {
        Some(address) => Broker::named(&address, login).map_err(|reason| eyre::eyre!(reason))?,
        None => Broker::Device,
    };
    Ok(StateSource {
        broker,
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
    /// Whether to ask the device for the target's audio.
    pub audio: bool,
}

/// What the user chose for the windows, on the command line or in the settings file.
pub struct Preferences {
    /// Whether the HUD shows over the video.
    pub hud: bool,
    /// Where the device's own state comes from.
    pub state_source: StateSource,
    /// How media plays.
    pub playback: Playback,
    /// Whether the audio starts muted.
    pub muted: bool,
    /// How the video is scaled, until the user picks another way.
    pub scaling: Scaling,
    /// The SRTP cipher to ask the device for first.
    pub cipher: Cipher,
    /// Whether the side window stays above other windows, until the user changes it.
    pub always_on_top: bool,
    /// Whether the side window opens with the viewer.
    pub side_window: bool,
    /// Whether TVs can play the stream, until the user changes it.
    pub tv: bool,
}

/// The one event loop there can be, for every window the app opens.
fn event_loop() -> eyre::Result<EventLoop<UserEvent>> {
    let mut event_loop = EventLoop::with_user_event();
    machine::prepare_event_loop(&mut event_loop);
    let event_loop = event_loop.build()?;
    // Input comes from the window's own events; raw device input, which winit otherwise
    // delivers on Windows and X11 while the window has focus, would wake the loop a second
    // time for every mouse movement.
    event_loop.listen_device_events(DeviceEvents::Never);
    Ok(event_loop)
}

/// Shows the device's screen in the viewer, with the side window beside it, until the viewer is
/// closed, and saves the settings the user changes in `place`.
fn show(
    mut event_loop: EventLoop<UserEvent>,
    address: DeviceAddress,
    direct: Option<DeviceAddress>,
    preferences: Preferences,
    place: Place,
    runtime: &tokio::runtime::Runtime,
) -> eyre::Result<()> {
    let (changes, to_save) = mpsc::unbounded_channel();
    let saving = runtime.spawn(place.save_all(to_save));
    let mut app = App::new(
        runtime.handle().clone(),
        event_loop.create_proxy(),
        address,
        direct,
        preferences,
        changes,
    );
    // Only this way of running starts again after the window that asked for the machine.
    event_loop.run_app_on_demand(&mut app)?;
    // Closing releases every key and button the target holds, which stopping the runtime
    // first would cut short.
    for session in app.take_sessions() {
        session.close();
        runtime.block_on(session.closed());
    }
    // Without the app nothing changes any more, so the saving ends with the last change.
    drop(app);
    let saved = runtime.block_on(async { tokio::time::timeout(QUIT_PATIENCE, saving).await });
    if saved.is_err() {
        tracing::warn!("the last change of the settings was not saved in time");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// The settings file can be named before a subcommand as well as after it.
    #[gtest]
    fn the_settings_file_goes_with_every_command() -> eyre::Result<()> {
        for arguments in [
            ["-c", "file.toml", "office"].as_slice(),
            &["office", "--config", "file.toml"],
            &["-c", "file.toml", "machine", "terminal", "office"],
            &["machine", "terminal", "office", "-c", "file.toml"],
        ] {
            let options = Options::try_parse_from([&["jetkvm-desktop"], arguments].concat())?;
            expect_that!(options.config, some(eq("file.toml")), "{arguments:?}");
        }
        Ok(())
    }
}
