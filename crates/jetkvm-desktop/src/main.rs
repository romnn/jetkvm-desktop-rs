//! A viewer that shows and controls another computer, directly or through a JetKVM.
//!
//! Three threads share the work: a tokio runtime runs the session, a decoder thread
//! decodes video, and the main thread owns the window, draws, and forwards input.

mod app;
mod audio;
mod bars;
mod clipboard;
mod computers;
mod config;
mod connection;
mod cursor;
mod displays;
mod drawing;
#[cfg(windows)]
mod error_window;
mod graphics;
mod guard;
mod guest;
mod hud;
mod input;
mod keymap;
mod machine;
mod measure;
mod motion;
mod native;
mod network;
mod notices;
mod pairing;
mod passes;
mod password_file;
mod picker;
mod pipeline;
mod placement;
mod press;
mod prompts;
mod question;
mod reach;
mod recording;
mod resolution;
mod route;
mod shape;
mod shortcut;
mod side;
mod stages;
mod tasks;
mod terminal_password;
mod touch;
mod tv;
mod unfinished;
mod verdict;
#[cfg(target_os = "linux")]
mod wayland_drops;
mod ways;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{ExitCode, Termination as _};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use clap::builder::{PathBufValueParser, TypedValueParser as _};
use clap::parser::ValueSource;
use clap::{CommandFactory as _, FromArgMatches as _};
use color_eyre::eyre;
use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::session::{Cipher, Session};
use jetkvm_desktop_client::state::DeviceState;
use jetkvm_desktop_client::system_state::{Broker, Feed, Login};
use jetkvm_desktop_video::{Acceleration, Scaling};
use tokio::sync::watch;
use tracing_subscriber::filter::{EnvFilter, filter_fn};
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;
use winit::event_loop::{DeviceEvents, EventLoop};

use crate::audio::SessionAudio;
use crate::audio::microphone::Which;
use crate::config::{Config, Settings, Target};
use crate::connection::Status;
use crate::displays::Displays;
use crate::guest::{Problem, TransferUpdate};
use crate::machine::command::MachineOptions;
use crate::pairing::{Folder, Key, StaysLocked, Unlocked};
use crate::pipeline::DecoderOutput;
use crate::stages::Envelope;
use crate::terminal_password::Prompt;
use crate::ways::Way;

/// The name of the app in the windows, the menu bar and the list of a TV.
pub const NAME: &str = env!("CARGO_PKG_NAME");

/// The version of this viewer.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// How long quitting waits for work that has not ended.
const QUIT_PATIENCE: Duration = Duration::from_millis(200);

/// The parts of other crates that log what the user types, or a login, and so never log at all.
const SECRETIVE: [&str; 5] = [
    // The request for signaling, with the login cookie
    "tungstenite::handshake::client",
    // Each key, and what an input method has composed so far
    "egui_winit",
    // Key events that come before or after their time, and the bytes of a key that are no text
    "winit::platform_impl::linux::common::xkb",
    "winit::platform_impl::linux::wayland::seat::keyboard",
    "winit::platform_impl::macos::app_state",
];

/// Shows and controls another computer, directly over Tailscale or through a JetKVM.
#[derive(Debug, clap::Parser)]
#[command(version)]
struct Options {
    #[command(subcommand)]
    command: Option<Command>,
    /// Reads the settings from this file, instead of `jetkvm-desktop.toml` in the working
    /// directory or the user's own `jetkvm-desktop/config.toml`.
    #[arg(short, long, global = true, value_name = "FILE")]
    config: Option<PathBuf>,
    /// The name of a connection in the settings file, or the address of a computer that runs OS
    /// Services, such as `office`, or of a JetKVM, such as `jetkvm.local` or the URL of its web page.
    /// Without a port, either is found at its own, 8080 or 80.
    /// Without an address, a window lists the computers that it finds.
    #[arg(env = "JETKVM_ADDRESS")]
    address: Option<String>,
    /// Prints the public key of this viewer and ends, for the settings of a computer that is to know it.
    #[arg(long, group = "one thing")]
    print_key: bool,
    /// Sets a password that this viewer asks for each time that it starts, or another one, and ends.
    /// It encrypts the private key of this viewer, and is not the one that a computer asks for.
    #[arg(long, group = "one thing")]
    set_password: bool,
    /// Removes the password of this viewer and ends.
    #[arg(long, group = "one thing")]
    remove_password: bool,
    /// The address of OS Services on the computer behind the JetKVM, such as `office`, for a direct
    /// connection that the JetKVM stands in for whenever it fails; its port is 8080 unless the
    /// address names another.
    #[arg(
        long,
        value_name = "ADDRESS",
        requires = "address",
        conflicts_with = "one thing"
    )]
    direct: Option<DeviceAddress>,
    /// Shows a heads-up display of the stream's frame rates, latency and network
    /// statistics in a corner of the video, and of the JetKVM's temperature, load and
    /// memory when it publishes them over MQTT.
    #[arg(long)]
    hud: bool,
    /// Reads the JetKVM's temperature, load and memory from this MQTT broker, as
    /// `host[:port]`, instead of the one in the JetKVM's settings.
    /// Only a broker named here or in your own settings file gets the login in `JETKVM_MQTT_USERNAME` and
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
    /// The weakest encryption to take, for everything that goes over the connection: `aes128-cm`, the
    /// default and the cheapest for a JetKVM, `aes128-gcm`, or `aes256-gcm`, the strongest.
    #[arg(long, global = true)]
    cipher: Option<Cipher>,
    /// Disables sound and the microphone for this run without opening any sound device.
    #[arg(long)]
    no_audio: bool,
    /// Records the other computer's picture and sound into this new Matroska file, such as `demo.mkv`, from
    /// the first picture until the viewer ends.
    /// Another size of the picture goes on in `demo-2.mkv`.
    #[arg(
        long,
        value_name = "FILE",
        value_parser = PathBufValueParser::new().try_map(recording::matroska),
        conflicts_with = "one thing"
    )]
    record: Option<PathBuf>,
    /// Records the microphone of this computer too, in a track of its own: the default one, or the one with
    /// this name.
    /// The other computer does not hear it.
    #[arg(
        long,
        value_name = "NAME",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "",
        requires = "record",
        conflicts_with = "no_audio"
    )]
    include_microphone: Option<Which>,
}

#[derive(Debug, clap::Subcommand)]
enum Command {
    Machine(MachineOptions),
    /// Says from a video of a TV, made while it played the sound calibration, how late its sound is.
    #[cfg(feature = "calibration")]
    MeasureTv {
        /// The video, as the phone made it.
        video: PathBuf,
    },
}

/// Hands a window what other threads tell it, for as long as it is there.
#[derive(Clone)]
pub struct WindowProxy(Arc<dyn Fn(UserEvent) -> Result<(), WindowGone> + Send + Sync>);

/// The window went away.
#[derive(Debug, thiserror::Error)]
#[error("the window is gone")]
pub struct WindowGone;

impl WindowProxy {
    /// Whether both send to the same stage of the app.
    #[must_use]
    pub fn same(&self, other: &Self) -> bool {
        let (Self(this), Self(other)) = (self, other);
        Arc::ptr_eq(this, other)
    }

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

    /// Hands `event` to the window, for those who need not know that it is gone.
    pub fn tell(&self, event: UserEvent) {
        if self.send_event(event).is_err() {
            tracing::debug!("the window is gone");
        }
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
        /// What its audio player reports.
        audio: Arc<SessionAudio>,
        /// Which display it shows.
        displays: Displays,
    },
    /// The current session's audio player reported something new, which the session's
    /// [`SessionAudio`] holds.
    Audio,
    /// Why the text copied last was not shared with the target, or that one is again.
    Clipboard(Option<Problem>),
    /// A paste was left out, for which the viewer says this.
    NotPasted(notices::Message),
    /// The job of the app's microphone, or the device that is asked about one, has something to tell.
    Microphone(audio::microphone::News),
    /// The current session has new statistics, which it holds.
    Statistics,
    /// The side window has something else to show, which it learns apart from drawing a picture.
    SideOutdated,
    /// The side window has a new tree for the screen reader.
    SideTree(winit::window::WindowId),
    /// A change beside the picture is ready for the next draw.
    Bars(Box<bars::Ready>),
    /// The current session takes input from now on.
    InputReady,
    /// The current session ended, and none is in use.
    SessionEnded,
    /// A device reported something new, which its session holds; clearing the flag before reading
    /// it asks for the next wake-up.
    DeviceState(Arc<AtomicBool>),
    /// The pointer looks different on the target of the current session, which holds that.
    Pointer,
    /// The state of this way's connection changed, whether or not it is in use.
    Status(Way, Status),
    /// Files are dropped on the viewer under Wayland.
    #[cfg(target_os = "linux")]
    Drop(winit::event::DropEvent),
    /// A file drop progressed or ended.
    Transfer(TransferUpdate),
    /// A paste from the computer progressed or ended.
    Paste(TransferUpdate),
    /// The JetKVM takes calls, or its session ended.
    Hardware(Option<Hardware>),
    /// What the JetKVM offers to power the target with.
    Power(jetkvm_desktop_client::power::Power),
    /// What its power extension reported as its session connected.
    PowerReading(jetkvm_desktop_client::power::Reading),
    /// News of the search for machines to connect to.
    Search(picker::Finding),
    /// Wakes the window to collect a pairing result or a paste into a field.
    Redraw,
    /// The password that the user entered opened the key of this viewer, or why not.
    Unlocked(Result<Unlocked, StaysLocked>),
    /// The user had a computer forgotten, so the list may have changed.
    Forgotten,
    /// The settings and the paired computers, as the [`crate::config::Reader`] has read them with this number.
    Read(u64, Result<Arc<Config>, String>),
    /// Streaming to TVs has news, which wait where the window looks for them.
    TvNews,
    /// A TV does not play the stream it was to play.
    TvFailed(jetkvm_desktop_cast::Failure),
    /// The TV that plays needs a keyframe to start or go on.
    TvNeedsKeyframe,
    /// The paired TVs are forgotten, or why they are not.
    TvsForgotten(Result<(), String>),
    /// The settings file has everything the user changed, or where and why it has not.
    SettingsSaved(Result<(), String>),
    /// The power action sent last ended: sent, or why its outcome is unknown.
    PowerSent(Result<(), String>),
    /// The user did something in this side window.
    Side(winit::window::WindowId, crate::side::snapshot::Action),
    /// The keyboard hook has input waiting for the viewer.
    #[cfg(windows)]
    Captured,
    /// The user pressed Caps Lock, whose release goes unreported.
    CapsLock,
    /// The next stage can start with this list, or show why the old list could not be refreshed.
    Left(Arc<Config>, Option<String>),
}

fn main() -> eyre::Result<()> {
    // Where in the code an error arose, and how to get a backtrace, tell the user nothing.
    color_eyre::config::HookBuilder::default()
        .display_location_section(false)
        .display_env_section(false)
        .install()?;
    let options = Options::read(std::env::args_os()).unwrap_or_else(|err| err.exit());
    // A command of a script has nobody to close a window.
    #[cfg(windows)]
    let shows_errors = options.command.is_none();
    let result = run(&options);
    #[cfg(windows)]
    if let Err(report) = &result
        && shows_errors
    {
        error_window::show(report);
    }
    end(result.report() != ExitCode::SUCCESS)
}

fn run(options: &Options) -> eyre::Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    let log = tracing_subscriber::fmt().with_env_filter(filter).finish();
    log.with(filter_fn(is_loggable)).init();
    dispatch(options, Folder::of_user()?, terminal_password::prompt())
}

/// Prints what the `video` of a TV says of its sound, and what to do with that.
#[cfg(feature = "calibration")]
fn measure_tv(video: &std::path::Path) -> eyre::Result<()> {
    use color_eyre::eyre::WrapErr as _;
    use jetkvm_desktop_cast_calibration::measure::{Measured, measure};

    let measured = measure(video).wrap_err_with(|| video.display().to_string())?;
    let Measured {
        sound_lag,
        spread,
        beeps,
    } = measured;
    println!("sound-lag = {sound_lag}");
    println!();
    println!("This is from {beeps} beeps, which lie within {spread} ms of each other.");
    println!(
        r#"Put the line below [tvs."NAME"] in your settings file, with the name of the TV in the viewer."#
    );
    Ok(())
}

/// Whether this comes from none of the [`SECRETIVE`], whatever `RUST_LOG` says.
fn is_loggable(metadata: &tracing::Metadata<'_>) -> bool {
    let target = metadata.target();
    !SECRETIVE.iter().any(|part| target.starts_with(part))
}

/// Does what the `options` say as the viewer with this `folder`, whose `prompt` is there on a terminal.
fn dispatch(options: &Options, folder: Folder, prompt: Option<Prompt<'_>>) -> eyre::Result<()> {
    if options.set_password {
        println!("{}", terminal_password::set(&folder, prompt)?);
        return Ok(());
    }
    if options.remove_password {
        println!("{}", terminal_password::remove(&folder, prompt)?);
        return Ok(());
    }
    #[cfg(feature = "calibration")]
    if let Some(Command::MeasureTv { video }) = &options.command {
        return measure_tv(video);
    }
    let key = Key::find(folder)?;
    if options.print_key {
        let unlocked = terminal_password::open(key, prompt)?;
        println!("{}", unlocked.pair()?.public());
        return Ok(());
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("network")
        .enable_all()
        .build()?;
    let result = match &options.command {
        // It was done before this.
        #[cfg(feature = "calibration")]
        Some(Command::MeasureTv { .. }) => Ok(()),
        Some(Command::Machine(machine)) => {
            let config = options.config(terminal_password::open(key, prompt)?)?;
            machine::command::run(machine, &config, &runtime)
        }
        None => stages::run(event_loop()?, key, options, &runtime),
    };
    runtime.shutdown_timeout(QUIT_PATIENCE);
    result
}

impl Options {
    /// Reads the arguments of the command line.
    ///
    /// # Errors
    ///
    /// Fails when they make no sense, also where one of them would do its own thing and leave out the rest.
    fn read<T: Into<OsString> + Clone>(
        arguments: impl IntoIterator<Item = T>,
    ) -> Result<Self, clap::Error> {
        let mut command = Self::command();
        let matches = command.try_get_matches_from_mut(arguments)?;
        let options = Self::from_arg_matches(&matches)?;
        // One in the environment is there for the window.
        let has_address = matches.value_source("address") == Some(ValueSource::CommandLine);
        let does_one_thing = options.print_key || options.set_password || options.remove_password;
        if does_one_thing && (has_address || options.command.is_some()) {
            return Err(command.error(
                clap::error::ErrorKind::ArgumentConflict,
                "--print-key, --set-password and --remove-password are about this viewer, and take no \
                 address and no command",
            ));
        }
        Ok(options)
    }

    /// Reads the settings, now that the key of this viewer is open.
    fn config(&self, unlocked: Unlocked) -> eyre::Result<Config> {
        Config::read(self.config.clone(), unlocked, self.settings())
    }

    /// Returns what the window is started for, if the command line names it.
    ///
    /// Only the window looks, so a `JETKVM_ADDRESS` set for that cannot fail a subcommand.
    fn target(&self, config: &Config) -> eyre::Result<Option<Target>> {
        let Some(address) = &self.address else {
            return Ok(None);
        };
        let target = config.find(address)?;
        Ok(Some(match self.direct.clone() {
            Some(direct) => config.beside(target, direct)?,
            None => target,
        }))
    }

    /// What can stand in the settings file too.
    fn settings(&self) -> Settings {
        let allow_audio = self.no_audio.then_some(false);
        Settings {
            scaling: self.scaling,
            allow_sound: allow_audio,
            allow_microphone: allow_audio,
            software_decoding: self.software_decoding.then_some(true),
            cipher: self.cipher,
            mqtt_broker: self.mqtt_broker.clone(),
            ..Settings::default()
        }
    }

    /// What to record, if the user wants that.
    fn recording(&self) -> Option<recording::Options> {
        Some(recording::Options {
            path: self.record.clone()?,
            microphone: self.include_microphone.clone(),
        })
    }

    /// What the viewer is started with, by the `settings` of its target.
    fn preferences(&self, settings: Settings, config: &Config) -> eyre::Result<Preferences> {
        // A file that was only found may be someone else's, who must not get at the user's secrets.
        let trusted = !config.found_locally;
        let login_allowed = self.mqtt_broker.is_some() || trusted;
        let Settings {
            scaling,
            full_screen_bars,
            menu_bar_icon: _,
            audio,
            mute_this_computer_on_tv,
            allow_sound,
            allow_microphone,
            software_decoding,
            tearing,
            cipher,
            mqtt_broker,
            always_on_top,
            side_window: _,
            share_clipboard_passwords,
            send_all_keys,
            follow_mouse,
            keep_shortcuts,
            video: _,
        } = settings;
        let share_clipboard_passwords = share_clipboard_passwords.unwrap_or(false);
        if share_clipboard_passwords && !trusted {
            tracing::warn!(
                "share-clipboard-passwords counts only in your own settings file or one named \
                 with -c; passwords stay on this computer"
            );
        }
        Ok(Preferences {
            hud: self.hud,
            state_source: state_source(mqtt_broker, login_allowed)?,
            playback: Playback {
                acceleration: if software_decoding.unwrap_or(false) {
                    Acceleration::Off
                } else {
                    Acceleration::Hardware
                },
                allow_sound: allow_sound.unwrap_or(true),
                allow_microphone: allow_microphone.unwrap_or(true),
                tearing: tearing.unwrap_or(true),
            },
            muted: !audio.unwrap_or(true),
            mute_on_tv: mute_this_computer_on_tv.unwrap_or(true),
            scaling: scaling.unwrap_or_default(),
            full_screen_bars: full_screen_bars.unwrap_or_default(),
            cipher: cipher.unwrap_or_default(),
            always_on_top: always_on_top.unwrap_or(false),
            share_clipboard_passwords: share_clipboard_passwords && trusted,
            send_all_keys: send_all_keys.unwrap_or(false),
            follow_mouse: follow_mouse.unwrap_or(true),
            keep_shortcuts: keep_shortcuts.unwrap_or_default(),
        })
    }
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
    pub allow_sound: bool,
    /// Whether the user may turn on the microphone for this connection.
    pub allow_microphone: bool,
    /// Whether a picture shows at once, also in the middle of the display's refresh.
    pub tearing: bool,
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
    /// Whether this computer is silent while a TV plays the stream.
    pub mute_on_tv: bool,
    /// How the video is scaled, until the user picks another way.
    pub scaling: Scaling,
    /// What to show beside the picture in full screen.
    pub full_screen_bars: bars::Theme,
    /// The weakest encryption to take.
    pub cipher: Cipher,
    /// Whether the side window stays above other windows, until the user changes it.
    pub always_on_top: bool,
    /// Whether a paste shortcut can send a marked password to the target.
    pub share_clipboard_passwords: bool,
    /// Whether the desktop leaves its shortcuts to the viewer outside full screen too.
    pub send_all_keys: bool,
    /// Whether the keyboard follows the mouse between full-screen viewers.
    pub follow_mouse: bool,
    /// The shortcuts the other computer never gets.
    pub keep_shortcuts: Vec<shortcut::Shortcut>,
}

fn event_loop() -> eyre::Result<EventLoop<Envelope>> {
    let mut event_loop = EventLoop::with_user_event();
    machine::prepare_event_loop(&mut event_loop);
    #[cfg(windows)]
    native::filter_promoted_touch(&mut event_loop);
    let event_loop = event_loop.build()?;
    // Input comes from the window's own events; raw device input, which winit otherwise
    // delivers on Windows and X11 while the window has focus, would wake the loop a second
    // time for every mouse movement.
    event_loop.listen_device_events(DeviceEvents::Never);
    Ok(event_loop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use color_eyre::eyre::OptionExt as _;
    use googletest::prelude::*;
    use indoc::indoc;
    use jetkvm_desktop_client::pairing::KeyPair;
    use zeroize::Zeroizing;

    /// The settings file can be named before a subcommand as well as after it.
    #[gtest]
    fn the_settings_file_goes_with_every_command() -> eyre::Result<()> {
        for arguments in [
            ["-c", "file.toml", "office"].as_slice(),
            &["office", "--config", "file.toml"],
            &["-c", "file.toml", "machine", "terminal", "office"],
            &["machine", "terminal", "office", "-c", "file.toml"],
        ] {
            let options = Options::read([&["jetkvm-desktop"], arguments].concat())?;
            expect_that!(options.config, some(eq("file.toml")), "{arguments:?}");
        }
        Ok(())
    }

    /// The cipher on the command line counts before that of a connection, however the connection is named:
    /// for the window, with `--direct`, for a shell and for the power.
    #[gtest]
    fn the_cipher_goes_with_every_command() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("config.toml");
        let text = indoc! {r#"
            [connections.office]
            address = "jetkvm"
            direct = "studio"
            cipher = "aes128-gcm"
        "#};
        std::fs::write(&path, text)?;
        let strongest = ["--cipher", "aes256-gcm"].as_slice();
        let commands: [&[&str]; 6] = [
            &["office"],
            // The address of its computer, alone and beside a JetKVM that the settings do not have
            &["studio"],
            &["192.0.2.50", "--direct", "studio"],
            &["machine", "terminal", "office"],
            &["machine", "terminal", "studio"],
            &["machine", "power-button", "office"],
        ];
        for command in commands {
            for (arguments, cipher) in [
                (command.to_vec(), Cipher::Aes128Gcm),
                ([strongest, command].concat(), Cipher::Aes256Gcm),
                ([command, strongest].concat(), Cipher::Aes256Gcm),
            ] {
                let options = [&["jetkvm-desktop"], arguments.as_slice()].concat();
                let options = Options::read(options)?;
                let data = Unlocked::for_test(folder.path());
                let config = Config::read(Some(path.clone()), data, options.settings())?;
                let target = match &options.command {
                    Some(Command::Machine(machine)) => config.find(machine.address())?,
                    _ => options.target(&config)?.ok_or_eyre("no target")?,
                };
                expect_that!(target.settings.cipher, some(eq(cipher)), "{arguments:?}");
            }
        }
        Ok(())
    }

    #[gtest]
    fn sound_and_microphone_follow_the_connection_and_mute_is_independent() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("config.toml");
        let file = indoc! {r#"
            allow-microphone = false
            [connections.office]
            direct = "desk"
            allow-sound = false
            allow-microphone = true
            [connections.calls]
            address = "device"
            allow-sound = true
            allow-microphone = true
            audio = false
        "#};
        for (text, args, sound, microphone, muted) in [
            ("", &["other"][..], true, true, false),
            (file, &["other"], true, false, false),
            (file, &["office"], false, true, false),
            (file, &["calls"], true, true, true),
            (file, &["--no-audio", "calls"], false, false, true),
        ] {
            std::fs::write(&path, text)?;
            let options = Options::read([&["jetkvm-desktop"], args].concat())?;
            let config = Config::read(
                Some(path.clone()),
                Unlocked::for_test(folder.path()),
                options.settings(),
            )?;
            let target = options.target(&config)?.ok_or_eyre("no target")?;
            let preferences = options.preferences(target.settings, &config)?;
            expect_that!(preferences.playback.allow_sound, eq(sound), "{args:?}");
            expect_that!(
                preferences.playback.allow_microphone,
                eq(microphone),
                "{args:?}"
            );
            expect_that!(preferences.muted, eq(muted), "{args:?}");
        }
        Ok(())
    }

    /// Passwords are shared only when the user's own settings file says so.
    #[gtest]
    fn only_the_users_own_file_shares_passwords() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("config.toml");
        for (text, found_locally, shares) in [
            ("", false, false),
            ("share-clipboard-passwords = true", false, true),
            ("share-clipboard-passwords = true", true, false),
        ] {
            std::fs::write(&path, text)?;
            let options = Options::read(["jetkvm-desktop"])?;
            let data = Unlocked::for_test(folder.path());
            let mut config = Config::read(Some(path.clone()), data, options.settings())?;
            config.found_locally = found_locally;
            let settings = config.find("192.168.1.50")?.settings;
            let preferences = options.preferences(settings, &config)?;
            expect_that!(
                preferences.share_clipboard_passwords,
                eq(shares),
                "{text} {found_locally}"
            );
        }
        Ok(())
    }

    /// An option that does one thing and ends goes with no other one, no command and no address.
    #[gtest]
    fn no_option_swallows_another() {
        let one_thing = ["--print-key", "--set-password", "--remove-password"];
        let reset = ["machine", "reset", "--yes", "office"];
        for (index, option) in one_thing.into_iter().enumerate() {
            let next = [one_thing[(index + 1) % one_thing.len()]];
            for others in [&next[..], &reset, &["office"], &["--direct", "office"]] {
                let refused = Options::read([&["jetkvm-desktop", option], others].concat());
                let kind = refused.err().map(|err| err.kind());
                let conflict = clap::error::ErrorKind::ArgumentConflict;
                expect_that!(kind, some(eq(conflict)), "{option} {others:?}");
            }
            expect_that!(Options::read(["jetkvm-desktop", option]), ok(anything()));
        }
    }

    /// What is recorded is a new file, with a microphone only if the user asks for one.
    #[gtest]
    fn the_options_of_a_recording_go_together() -> eyre::Result<()> {
        let microphone = |arguments: &[&str]| {
            let options = Options::read([&["jetkvm-desktop"], arguments].concat())?;
            let recording = options.recording().ok_or_eyre("nothing to record")?;
            expect_that!(recording.path, eq(std::path::Path::new("demo.mkv")));
            eyre::Ok(recording.microphone)
        };
        let record = ["--record", "demo.mkv"];
        let with = |option| [&record[..], &[option, "office"]].concat();
        expect_that!(microphone(&record)?, none());
        // The address of the computer is no name of a microphone.
        let default = microphone(&with("--include-microphone"))?;
        expect_that!(default, some(eq(&Which::Default)));
        let named = microphone(&with("--include-microphone=Desk Mic"))?;
        expect_that!(named, some(eq(&Which::Named("Desk Mic".into()))));

        for refused in [
            &["--record", "demo.mp4"][..],
            &["--include-microphone"],
            &[&record[..], &["--include-microphone", "--no-audio"]].concat(),
            &[&record[..], &["--print-key"]].concat(),
        ] {
            let options = Options::read([&["jetkvm-desktop"], refused].concat());
            expect_that!(options.is_err(), eq(true), "{refused:?}");
        }
        Ok(())
    }

    /// With a password of this viewer, a command reads no settings and so knows no computer before the key is
    /// open, also with `--yes`, which answers for the power alone.
    #[gtest]
    fn a_command_does_nothing_before_the_key_is_open() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let folder = Folder::for_test(data.path());
        folder.save_key(None, &KeyPair::generate(), Some("tulip"))?;
        let settings = data.path().join("config.toml");
        std::fs::write(&settings, "never = to be read")?;
        let settings = settings.to_str().ok_or_eyre("no text")?;

        let power = ["machine", "reset", "--yes", "office", "-c", settings];
        let typed = |text: &'static str| {
            move |question: &str| {
                expect_that!(question, eq("Password of the viewer on this computer: "));
                Ok(Zeroizing::new(text.to_owned()))
            }
        };
        let (right, wrong) = (typed("tulip"), typed("rose"));
        for (arguments, prompt, refusal) in [
            (
                &["--print-key"][..],
                None,
                "which this command asks for on a terminal",
            ),
            (&power, None, "which this command asks for on a terminal"),
            (
                &power,
                Some(&wrong as Prompt<'_>),
                "the password did not open the key",
            ),
            (&power, Some(&right as Prompt<'_>), "config.toml"),
        ] {
            let options = Options::read([&["jetkvm-desktop"], arguments].concat())?;
            let done = dispatch(&options, folder.clone(), prompt);
            expect_that!(
                done.map_err(|err| format!("{err:#}")),
                err(contains_substring(refusal)),
                "{arguments:?}"
            );
        }
        Ok(())
    }

    /// What the crates below log of the keys never reaches the log, however much `RUST_LOG` asks for, and
    /// neither does what comes through the `log` crate, as from egui.
    #[gtest]
    fn no_key_is_logged() -> eyre::Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let filter = "trace,egui_winit=trace,egui_winit[{message}]=trace";
        let log = tracing_subscriber::fmt()
            .with_env_filter(EnvFilter::new(filter))
            .with_writer(Arc::new(file.reopen()?))
            .finish();
        let logging = log.with(filter_fn(is_loggable)).set_default();
        for part in SECRETIVE {
            log::trace!(target: part, "tulip");
            log::warn!(target: part, "tulip");
        }
        tracing::debug!(target: "winit::platform_impl::macos::app_state", "tulip");
        log::trace!(target: "egui", "rose");
        tracing::trace!(target: "winit::window", "rose");
        drop(logging);
        let text = std::fs::read_to_string(file.path())?;
        expect_that!(text, not(contains_substring("tulip")));
        expect_that!(text.matches("rose").count(), eq(2));
        Ok(())
    }
}
