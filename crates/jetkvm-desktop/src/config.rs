//! The settings file, which the user writes in TOML: settings for every JetKVM, and for each
//! connection its address and the settings that differ there.
//!
//! The app saves there what the user changes in the side window, and leaves the rest of the file
//! as it is.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use etcetera::BaseStrategy as _;
use jetkvm_desktop_cast_calibration::SoundLag;
use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::pairing::PublicKey;
use jetkvm_desktop_client::session::Cipher;
use jetkvm_desktop_client::system_state::Broker;
use jetkvm_desktop_client::video::{DirectVideo, Rates, Resolution};
use jetkvm_desktop_video::Scaling;
use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer, Serialize};
use tokio::sync::{mpsc, watch};
use tokio::task::block_in_place;
use tokio::time::{Duration, Instant, timeout_at};
use toml_edit::de::{Deserializer as Reading, Error, from_document};
use toml_edit::{Document, DocumentMut, Item, RawString, Table};

use crate::connection::brief;
use crate::pairing::{
    Before, ChosenDisplay, Keyring, KnownBy, KnownKey, PairedComputer, Partner, Unlocked,
};
use crate::password_file::PasswordFile;
use crate::route::{Goal, Route, Whom};
use crate::shortcut::Shortcut;
use crate::tasks::Tasks;
use crate::ways::{ByWay, Way};
use crate::{UserEvent, WindowProxy};

/// The file in the working directory.
const LOCAL_FILE: &str = "jetkvm-desktop.toml";

/// The user's own file, in the folder the system has for settings.
const OWN_FILE: &str = "jetkvm-desktop/config.toml";

/// The settings one source gives, or the one the user just changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Settings {
    /// How the video is scaled to the window.
    pub scaling: Option<Scaling>,
    /// What to show beside the picture in full screen.
    pub full_screen_bars: Option<crate::bars::Theme>,
    /// Whether macOS shows the viewer's icon and latency in the system menu bar.
    pub menu_bar_icon: Option<bool>,
    /// Whether the viewer starts unmuted.
    pub audio: Option<bool>,
    /// Whether this computer is silent while a TV plays the stream.
    pub mute_this_computer_on_tv: Option<bool>,
    /// Whether to receive sound, including for a TV.
    pub allow_sound: Option<bool>,
    /// Whether to offer the user's microphone.
    pub allow_microphone: Option<bool>,
    /// Whether video is decoded only in software.
    pub software_decoding: Option<bool>,
    /// Whether a picture shows at once, also in the middle of the display's refresh.
    pub tearing: Option<bool>,
    /// The weakest encryption to take.
    pub cipher: Option<Cipher>,
    /// The MQTT broker to read the device's own state from, as `host[:port]`.
    #[serde(deserialize_with = "broker")]
    pub mqtt_broker: Option<String>,
    /// Whether the side window stays above other windows.
    pub always_on_top: Option<bool>,
    /// Whether the side window opens with the viewer.
    pub side_window: Option<bool>,
    /// Whether a paste shortcut can send a marked password to the target.
    pub share_clipboard_passwords: Option<bool>,
    /// Whether the desktop also leaves its shortcuts to the viewer outside full screen.
    pub send_all_keys: Option<bool>,
    /// Whether the keyboard follows the mouse between full-screen viewers.
    pub follow_mouse: Option<bool>,
    /// The shortcuts to keep on this computer in either window size.
    pub keep_shortcuts: Option<Vec<Shortcut>>,
    /// Video limits, such as for direct connections.
    #[serde(skip_serializing)]
    pub video: VideoSettings,
}

/// Settings under `[video]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(from = "VideoTables")]
pub struct VideoSettings {
    pub resolution: Option<Resolution>,
    pub rates: ByWay<Rates>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
struct VideoTables {
    direct: DirectVideo,
    jetkvm: Rates,
}

impl From<VideoTables> for VideoSettings {
    fn from(tables: VideoTables) -> Self {
        let DirectVideo {
            resolution,
            frame_rate,
            bitrate,
        } = tables.direct;
        Self {
            resolution,
            rates: ByWay {
                direct: Rates {
                    frame_rate,
                    bitrate,
                },
                jetkvm: tables.jetkvm,
            },
        }
    }
}

impl VideoSettings {
    fn or(self, base: Self) -> Self {
        Self {
            resolution: self.resolution.or(base.resolution),
            rates: ByWay {
                direct: self.rates.direct.or(base.rates.direct),
                jetkvm: self.rates.jetkvm.or(base.rates.jetkvm),
            },
        }
    }
}

/// Video choices at the place the viewer edits and the defaults they inherit.
#[derive(Debug, Clone, Copy, Default)]
pub struct VideoChoices {
    pub chosen: VideoSettings,
    pub inherited: Option<VideoSettings>,
}

impl VideoChoices {
    pub fn direct(self) -> DirectVideo {
        let video = self.resolved();
        let Rates {
            frame_rate,
            bitrate,
        } = video.rates.direct;
        DirectVideo {
            resolution: video.resolution,
            frame_rate,
            bitrate,
        }
    }

    pub fn jetkvm(self) -> Rates {
        self.resolved().rates.jetkvm
    }

    fn resolved(self) -> VideoSettings {
        self.inherited
            .map_or(self.chosen, |base| self.chosen.or(base))
    }
}

/// Reads settings from a `table` at this `place`, and adds the keys that this version does not know to
/// `unknown`.
fn read_table<T: DeserializeOwned>(
    table: Table,
    place: Option<&str>,
    unknown: &mut Vec<String>,
) -> Result<T, Error> {
    serde_ignored::deserialize(Reading::from(DocumentMut::from(table)), |key| {
        unknown.push(place.map_or_else(|| key.to_string(), |place| format!("{place}.{key}")));
    })
}

impl Settings {
    /// Whether to open the Controls window when the viewer starts.
    pub fn open_at_launch(&self) -> bool {
        self.side_window.unwrap_or(true)
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn show_menu_bar_icon(&self) -> bool {
        self.menu_bar_icon.unwrap_or(true)
    }

    /// Fills what is not set here from `other`.
    pub fn or(self, other: Self) -> Self {
        Self {
            scaling: self.scaling.or(other.scaling),
            full_screen_bars: self.full_screen_bars.or(other.full_screen_bars),
            menu_bar_icon: self.menu_bar_icon.or(other.menu_bar_icon),
            audio: self.audio.or(other.audio),
            mute_this_computer_on_tv: self
                .mute_this_computer_on_tv
                .or(other.mute_this_computer_on_tv),
            allow_sound: self.allow_sound.or(other.allow_sound),
            allow_microphone: self.allow_microphone.or(other.allow_microphone),
            software_decoding: self.software_decoding.or(other.software_decoding),
            tearing: self.tearing.or(other.tearing),
            cipher: self.cipher.or(other.cipher),
            mqtt_broker: self.mqtt_broker.or(other.mqtt_broker),
            always_on_top: self.always_on_top.or(other.always_on_top),
            side_window: self.side_window.or(other.side_window),
            send_all_keys: self.send_all_keys.or(other.send_all_keys),
            follow_mouse: self.follow_mouse.or(other.follow_mouse),
            keep_shortcuts: self.keep_shortcuts.or(other.keep_shortcuts),
            share_clipboard_passwords: self
                .share_clipboard_passwords
                .or(other.share_clipboard_passwords),
            video: self.video.or(other.video),
        }
    }
}

/// Reads the address of a broker, checked here so that a mistake shows its line.
fn broker<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    let address = String::deserialize(deserializer)?;
    Broker::named(&address, None).map_err(D::Error::custom)?;
    Ok(Some(address))
}

/// What the settings file says of a TV.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
struct TvSettings {
    #[serde(deserialize_with = "sound_lag")]
    sound_lag: SoundLag,
}

/// Reads how far a TV puts its sound behind its picture, checked here so that a mistake shows its line.
fn sound_lag<'de, D: Deserializer<'de>>(deserializer: D) -> Result<SoundLag, D::Error> {
    let millis = i16::deserialize(deserializer)?;
    SoundLag::from_millis(millis).map_err(D::Error::custom)
}

/// How far the TV of this name puts its sound behind its picture, as the user saves it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TvSoundLag {
    pub tv: String,
    pub sound_lag: SoundLag,
}

/// Returns the lines for the settings file that say so of the TV of this `name`, for a file that another program
/// writes, such as a dotfile manager.
pub fn sound_lag_lines(name: &str, sound_lag: SoundLag) -> String {
    let name = toml_edit::Key::new(name);
    indoc::formatdoc! {"
        [tvs.{name}]
        sound-lag = {sound_lag}"}
}

/// What the settings file says.
#[derive(Debug, Default)]
struct Contents {
    /// The settings for every JetKVM.
    settings: Settings,
    connections: BTreeMap<String, Connection>,
    /// What it says of the TVs, by the name that each has in the list.
    tvs: BTreeMap<String, TvSettings>,
    /// The keys that this version does not know, such as those of a newer one.
    unknown: Vec<String>,
}

/// A connection in the settings file.
#[derive(Debug)]
struct Connection {
    leads_to: LeadsTo,
    /// What differs from the settings for every JetKVM.
    settings: Settings,
}

/// What a connection leads to.
#[derive(Debug, Clone, PartialEq)]
enum LeadsTo {
    /// A JetKVM, and OS Services on its computer if that has it.
    JetKvm {
        address: DeviceAddress,
        /// The file with its password, as it is named here.
        password_file: Option<PathBuf>,
        direct: Option<Computer>,
    },
    /// A computer without a JetKVM.
    Computer(Computer),
}

/// A computer that runs OS Services itself.
#[derive(Debug, Clone, PartialEq)]
struct Computer {
    /// Where it may be, of which there is at least one.
    addresses: Vec<DeviceAddress>,
    /// The key that it has to have.
    key: Option<PublicKey>,
}

impl Contents {
    fn open(path: &Path) -> eyre::Result<Self> {
        let text = std::fs::read_to_string(path).map_err(eyre::Report::from);
        let contents = text.and_then(|text| Ok(Self::parse(&text)?));
        let contents = contents
            .wrap_err_with(|| format!("reading the settings in {} failed", path.display()))?;
        tracing::info!(path = %path.display(), "read the settings");
        if !contents.unknown.is_empty() {
            let keys = contents.unknown.join(", ");
            tracing::warn!("this version does not know these settings and ignores them: {keys}");
        }
        Ok(contents)
    }

    /// Puts what the `command_line` says before the settings of every connection.
    fn after(mut self, command_line: &Settings) -> Self {
        let connections = self.connections.values_mut();
        for settings in connections
            .map(|connection| &mut connection.settings)
            .chain([&mut self.settings])
        {
            *settings = command_line.clone().or(std::mem::take(settings));
        }
        self
    }

    fn parse(text: &str) -> Result<Self, Error> {
        Document::parse(text)
            .map_err(Error::from)
            .and_then(|document| Self::from_table(document.into_table()))
            .map_err(|mut err| {
                // With the text, the error shows the line it is about.
                err.set_input(Some(text));
                err
            })
    }

    /// Reads the table of the whole file.
    fn from_table(mut root: Table) -> Result<Self, Error> {
        let mut connections = BTreeMap::new();
        let mut unknown = Vec::new();
        if let Some(tables) = root.remove("connections") {
            for (name, connection) in table("connections", tables)? {
                // Else a file could send whoever starts the app with a device's address elsewhere.
                if !name
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
                {
                    return Err(Error::custom(format!(
                        "the connection name {name:?} has more than letters, digits, `-` and `_`"
                    )));
                }
                let place = format!("connections.{name}");
                let connection = table(&name, connection)
                    .and_then(|table| Connection::from_table(table, &place, &mut unknown))
                    .map_err(|mut err| {
                        err.add_key(place);
                        err
                    })?;
                connections.insert(name, connection);
            }
        }
        let mut tvs = BTreeMap::new();
        if let Some(tables) = root.remove("tvs") {
            for (name, tv) in table("tvs", tables)? {
                let place = format!("tvs.{name:?}");
                let settings = table(&name, tv)
                    .and_then(|table| read_table(table, Some(&place), &mut unknown))
                    .map_err(|mut err| {
                        err.add_key(place);
                        err
                    })?;
                tvs.insert(name, settings);
            }
        }
        Ok(Self {
            settings: read_table(root, None, &mut unknown)?,
            connections,
            tvs,
            unknown,
        })
    }
}

impl LeadsTo {
    fn jetkvm(&self) -> Option<&DeviceAddress> {
        match self {
            Self::JetKvm { address, .. } => Some(address),
            Self::Computer(_) => None,
        }
    }

    fn computer(&self) -> Option<&Computer> {
        match self {
            Self::JetKvm { direct, .. } => direct.as_ref(),
            Self::Computer(computer) => Some(computer),
        }
    }
}

impl Connection {
    fn computer(&self) -> Option<&Computer> {
        self.leads_to.computer()
    }

    /// Whether it leads to the same machines as `other`, wherever their password is.
    fn is_same(&self, other: &LeadsTo) -> bool {
        let own = &self.leads_to;
        own.jetkvm() == other.jetkvm() && own.computer() == other.computer()
    }

    /// Reads the addresses apart from the rest, which is its [`Settings`].
    fn from_table(mut table: Table, place: &str, unknown: &mut Vec<String>) -> Result<Self, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "kebab-case")]
        struct Addressed {
            #[serde(default, deserialize_with = "address")]
            address: Option<DeviceAddress>,
            password_file: Option<PathBuf>,
            #[serde(default, deserialize_with = "addresses")]
            direct: Option<Vec<DeviceAddress>>,
            key: Option<PublicKey>,
        }

        #[derive(Deserialize)]
        #[serde(untagged, expecting = "expected an address or a list of them")]
        enum OneOrMore {
            One(String),
            More(Vec<String>),
        }

        fn address<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<DeviceAddress>, D::Error> {
            let address = String::deserialize(deserializer)?.parse::<DeviceAddress>();
            address
                .map(|address| Some(address.of_jetkvm()))
                .map_err(D::Error::custom)
        }

        fn addresses<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<Vec<DeviceAddress>>, D::Error> {
            let addresses = match OneOrMore::deserialize(deserializer)? {
                OneOrMore::One(address) => vec![address],
                OneOrMore::More(addresses) => addresses,
            };
            if addresses.is_empty() {
                return Err(D::Error::custom("the list has no address"));
            }
            let addresses = addresses.iter().map(|address| {
                let address = address.parse::<DeviceAddress>();
                address.map(DeviceAddress::of_os_services)
            });
            let addresses = addresses.collect::<Result<_, _>>();
            addresses.map(Some).map_err(D::Error::custom)
        }

        let Addressed {
            address,
            password_file,
            direct,
            key,
        } = from_document(DocumentMut::from(table.clone()))?;
        for key in ["address", "password-file", "direct", "key"] {
            table.remove(key);
        }
        if key.is_some() && direct.is_none() {
            return Err(Error::custom(
                "it has the `key` of a computer, whose address `direct` is missing",
            ));
        }
        if password_file.is_some() && address.is_none() {
            return Err(Error::custom(
                "it has the `password-file` of a JetKVM, whose `address` is missing",
            ));
        }
        let direct = direct.map(|addresses| Computer { addresses, key });
        let leads_to = match (address, direct) {
            (Some(address), direct) => LeadsTo::JetKvm {
                address,
                password_file,
                direct,
            },
            (None, Some(computer)) => LeadsTo::Computer(computer),
            (None, None) => {
                return Err(Error::custom(
                    "it has neither `address`, that of a JetKVM, nor `direct`, that of a computer \
                     that runs OS Services",
                ));
            }
        };
        Ok(Self {
            leads_to,
            settings: read_table(table, Some(place), unknown)?,
        })
    }
}

fn table(name: &str, item: Item) -> Result<Table, Error> {
    item.into_table()
        .map_err(|_| Error::custom(format!("`{name}` is not a table")))
}

/// The settings file, whether or not it exists yet.
#[derive(Debug)]
pub struct Config {
    path: PathBuf,
    /// Whether it was found in the working directory, where someone else may have put it.
    pub found_locally: bool,
    contents: Contents,
    /// What the command line says, which counts first however often the file is read.
    command_line: Settings,
    /// The list of the paired computers, read together with the settings, or why it cannot be read.
    ///
    /// Whoever looks something up goes by both as they were then, and nothing waits for the disk.
    paired: Read,
    keyring: Keyring,
}

/// Who an entry of the list was when it was read, which its name alone does not tell.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Identity {
    /// The connection with this name in the settings file, and the machines that it leads to.
    Connection {
        name: String,
        jetkvm: Option<DeviceAddress>,
        computer: Option<Who>,
    },
    /// The computer with this key, which only a code paired.
    Paired(PublicKey),
    /// Whatever is at the address that the user gave, or that the search found, and that is not saved.
    Address(String),
}

/// Which computer a connection leads to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Who {
    /// The one with this key, wherever it is.
    Key(PublicKey),
    /// Whichever is at one of these addresses, as its key is not known.
    At(Vec<DeviceAddress>),
}

impl Who {
    fn of(goal: &Goal) -> Self {
        let known = goal.whom.key();
        known.map_or_else(
            || Self::At(goal.addresses.clone()),
            |known| Self::Key(known.key),
        )
    }
}

pub const READING: Duration = Duration::from_secs(2);
const TOO_LONG: &str = "Reading the settings and paired computers took too long.";

/// Reads the settings and the paired computers again beside the thread of the windows, which a disk could hold up.
#[derive(Debug, Default)]
pub struct Reader {
    /// How many readings have begun, of which only the last one counts.
    begun: u64,
}

impl Reader {
    /// Begins to read what `config` was read from, and has `window` told.
    pub fn begin(&mut self, config: &Arc<Config>, tasks: &mut Tasks, window: &WindowProxy) {
        self.begun += 1;
        let (number, config, window) = (self.begun, Arc::clone(config), window.clone());
        tasks.spawn(async move {
            let deadline = Instant::now() + READING;
            let read = match config.settle_by(deadline).await {
                Ok(()) => config.read_by(deadline).await,
                Err(reason) => Err(reason),
            };
            window.tell(UserEvent::Read(number, read));
        });
    }

    /// Whether the reading with this `number` began last.
    pub fn is_last(&self, number: u64) -> bool {
        number == self.begun
    }
}

/// What a name, an address or an entry of the list stands for: whom to connect to, and with what settings.
#[derive(Debug, Clone)]
pub struct Target {
    pub identity: Identity,
    pub route: Route,
    /// What the command line says, then its connection in the file, and then what is there for every one.
    pub settings: Settings,
    pub place: Place,
}

/// Where the settings of a [`Target`] are saved.
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    path: PathBuf,
    /// The connection in the file they belong to, or else they are for every JetKVM.
    connection: Option<Entry>,
}

/// A connection in the file, which another one with its name is not.
#[derive(Debug, Clone, PartialEq)]
struct Entry {
    name: String,
    leads_to: LeadsTo,
}

impl Entry {
    fn jetkvm_mut(&mut self) -> Option<&mut DeviceAddress> {
        match &mut self.leads_to {
            LeadsTo::JetKvm { address, .. } => Some(address),
            LeadsTo::Computer(_) => None,
        }
    }

    /// Returns it as it is among these `connections`, if it still is.
    fn among<'a>(&self, connections: &'a BTreeMap<String, Connection>) -> Option<&'a Connection> {
        let same = connections.get(&self.name);
        same.filter(|connection| connection.is_same(&self.leads_to))
    }
}

impl Target {
    /// Returns it by the way of `chosen`: through the JetKVM or to the computer alone, and at the addresses that
    /// `chosen` has for the computer too.
    fn along(mut self, chosen: &Route) -> Self {
        let route = &mut self.route;
        let goes_through = |route: &Route| route.main.whom == Whom::JetKvm;
        match (goes_through(chosen), goes_through(route)) {
            (true, false) => {
                let computer = std::mem::replace(&mut route.main, chosen.main.clone());
                route.direct = Some(computer);
            }
            (false, true) => {
                if let Some(computer) = route.direct.take() {
                    route.main = computer;
                    route.password_file = None;
                }
            }
            (true, true) | (false, false) => {}
        }
        let Goal { addresses, whom } = chosen.to_computer();
        if *whom != Whom::JetKvm {
            for address in addresses {
                route.also_at(address.clone().of_os_services());
            }
        }
        self
    }

    /// Only a saved JetKVM has an `address` to change.
    pub fn saved_address(&self) -> Option<&DeviceAddress> {
        let saved = self.place.connection.as_ref()?.leads_to.jetkvm()?;
        self.jetkvm()?.contains(saved).then_some(saved)
    }

    /// Returns the address of its JetKVM, if it goes through one.
    fn jetkvm(&self) -> Option<&[DeviceAddress]> {
        let Goal { addresses, whom } = &self.route.main;
        (*whom == Whom::JetKvm).then_some(addresses)
    }

    fn connection(&self) -> Option<&str> {
        self.place
            .connection
            .as_ref()
            .map(|entry| entry.name.as_str())
    }
}

impl Listed<'_> {
    /// Returns the entry that is still the one with this `identity`, if there is one.
    pub fn entry(&self, identity: &Identity) -> Option<&Target> {
        self.targets
            .iter()
            .find(|target| target.identity == *identity)
    }
}

/// What came of reading the list of the paired computers.
type Read = eyre::Result<Vec<PairedComputer>>;

/// A machine that this viewer knows: a connection in the file, or a computer that only a code paired.
///
/// Which paired computer belongs to which connection is decided once, as the list is made.
struct Machine<'a> {
    target: Target,
    /// What the list of the paired computers has of its computer: one entry, or without a key in the settings
    /// every one at its addresses, among which nobody chooses.
    paired: Vec<&'a PairedComputer>,
}

impl Machine<'_> {
    /// Whether its computer has this key, or may have it.
    fn has(&self, key: &PublicKey) -> bool {
        let known = self.target.route.to_computer().whom.key();
        known.is_some_and(|known| known.key == *key)
            || self.paired.iter().any(|paired| paired.key == *key)
    }
}

/// What a text stands for: a machine, or of one with a JetKVM its computer alone, and how the text names it.
///
/// Whoever goes on from a text reads the rest here, and looks nothing up again.
struct Found<'a> {
    machine: Machine<'a>,
    named: Named,
}

/// How a text names a machine.
enum Named {
    /// By the name of its connection.
    Connection,
    /// By the address of its JetKVM.
    JetKvm,
    /// By the name that a code paired its computer under.
    Paired,
    /// By these addresses of its computer, or by the one that nothing knows.
    At(Vec<DeviceAddress>),
}

impl Target {
    /// Returns it without its JetKVM, or nothing if it is only a JetKVM.
    fn computer_alone(mut self) -> Option<Self> {
        let route = &mut self.route;
        match route.direct.take() {
            Some(computer) => {
                route.main = computer;
                route.password_file = None;
            }
            None if route.main.whom == Whom::JetKvm => return None,
            None => {}
        }
        Some(self)
    }
}

/// The machines that this viewer knows, from the settings and from pairing.
#[derive(Debug)]
pub struct Listed<'a> {
    pub targets: Vec<Target>,
    /// The keys that a code made known, also those that the settings have too.
    pub paired: Vec<PublicKey>,
    /// Why those that only a code paired are missing.
    pub problem: Option<&'a eyre::Report>,
}

impl Config {
    /// Returns the settings in `text` beside the files in `data`.
    #[cfg(test)]
    pub fn for_test(text: &str, data: &Path) -> eyre::Result<Self> {
        let contents = Contents::parse(text)?;
        let nothing = Settings::default();
        Ok(Self::new(
            "config.toml".into(),
            false,
            contents,
            Unlocked::for_test(data),
            nothing,
        ))
    }

    /// Returns the folder in which a test changes the paired computers.
    #[cfg(test)]
    fn folder(&self) -> &crate::pairing::Folder {
        self.keyring.unlocked().folder()
    }

    /// Reads the list of the paired computers again after a test has changed it.
    #[cfg(test)]
    fn pairings_changed(&mut self) {
        self.paired = self.folder().paired();
    }

    fn new(
        path: PathBuf,
        found_locally: bool,
        contents: Contents,
        unlocked: Unlocked,
        command_line: Settings,
    ) -> Self {
        let connections = contents.connections.values();
        let declared = connections.filter_map(|connection| connection.computer()?.key);
        // A file that was only found may be someone else's, who must not name whom to trust.
        let mut declared: Vec<_> = declared.collect();
        if found_locally && !declared.is_empty() {
            tracing::warn!(
                "the keys of computers count only in your own settings file or one named with -c"
            );
            declared.clear();
        }
        Self {
            paired: unlocked.folder().paired(),
            keyring: Keyring::new(unlocked, declared, &path),
            path,
            found_locally,
            contents: contents.after(&command_line),
            command_line,
        }
    }

    pub fn command_line(&self) -> &Settings {
        &self.command_line
    }

    /// How far the TV of this `name` puts its sound behind its picture, which is nothing unless the file says so.
    pub fn sound_lag(&self, name: &str) -> SoundLag {
        let tv = self.contents.tvs.get(name);
        tv.map(|tv| tv.sound_lag).unwrap_or_default()
    }

    /// Clearing a connection's broker restores the one for every connection.
    pub fn inherited_broker(&self, target: &Target) -> Option<String> {
        target.connection()?;
        self.contents.settings.mqtt_broker.clone()
    }

    /// Returns the video choices where edits are made, before applying inheritance.
    pub fn video_choices(&self, target: &Target) -> VideoChoices {
        let connection = target.place.connection.as_ref();
        let global = self.contents.settings.video;
        let local = connection.and_then(|entry| entry.among(&self.contents.connections));
        if let Some(local) = local {
            VideoChoices {
                chosen: local.settings.video,
                inherited: Some(global),
            }
        } else {
            VideoChoices {
                chosen: global,
                ..VideoChoices::default()
            }
        }
    }

    /// Reads the file `named`, or else the one in the working directory, or else the user's own,
    /// which may not exist.
    /// What the `command_line` says counts before it, for every machine.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read or holds anything but settings, or the user has no
    /// home directory to look for it.
    pub fn read(
        named: Option<PathBuf>,
        unlocked: Unlocked,
        command_line: Settings,
    ) -> eyre::Result<Self> {
        let local = PathBuf::from(LOCAL_FILE);
        let is_named = named.is_some();
        let found_locally = !is_named && local.exists();
        let path = match named {
            Some(named) => named,
            None if found_locally => local,
            None => etcetera::choose_base_strategy()?
                .config_dir()
                .join(OWN_FILE),
        };
        // The user's own file may not be there yet.
        let contents = if path.exists() || is_named {
            Contents::open(&path)?
        } else {
            Contents::default()
        };
        Ok(Self::new(
            path,
            found_locally,
            contents,
            unlocked,
            command_line,
        ))
    }

    /// A choice cannot be confirmed while a pairing change is outstanding.
    pub async fn settle_by(&self, deadline: Instant) -> Result<(), String> {
        timeout_at(deadline, self.keyring().settled())
            .await
            .map_err(|_| TOO_LONG.to_owned())
    }

    /// Reads both files once the pairing changes have settled.
    pub async fn read_by(self: &Arc<Self>, deadline: Instant) -> Result<Arc<Self>, String> {
        let config = Arc::clone(self);
        let read = async move { tokio::task::spawn_blocking(move || config.read_again()).await? };
        match timeout_at(deadline, read).await {
            Ok(Ok(config)) => Ok(config),
            Ok(Err(err)) => {
                tracing::warn!("reading the settings failed: {err:#}");
                Err(format!("Could not read the settings. {}", brief(&err)))
            }
            Err(_) => Err(TOO_LONG.into()),
        }
    }

    fn read_again(&self) -> eyre::Result<Arc<Self>> {
        let contents = if self.path.try_exists()? {
            Contents::open(&self.path)?
        } else {
            Contents::default()
        };
        Ok(Arc::new(Self::new(
            self.path.clone(),
            self.found_locally,
            contents,
            self.keyring.unlocked().clone(),
            self.command_line.clone(),
        )))
    }

    /// Returns `target` as the entry that it was chosen from is here, or with the settings of now where it never
    /// was in the list.
    ///
    /// The way that the user chose stays, and `None` means that the entry is gone or leads to somebody else.
    pub fn renew(&self, target: &Target) -> Option<Target> {
        let known = target.route.to_computer().whom.key();
        match (&target.identity, known) {
            (Identity::Address(_), None) => Some(Target {
                settings: self.contents.settings.clone(),
                route: Route {
                    keyring: self.keyring.clone(),
                    ..target.route.clone()
                },
                ..target.clone()
            }),
            // The user can leave before the list has caught up with a newly proved key.
            (
                Identity::Address(_)
                | Identity::Connection {
                    computer: Some(_), ..
                },
                Some(known),
            ) => self.recognize(target, &known.key),
            _ => {
                let entry = self.connections().entry(&target.identity)?.clone();
                Some(entry.along(&target.route))
            }
        }
    }

    /// A key identifies the computer and can supply a connection for an unsaved address.
    pub fn proved(&self, target: &mut Target, key: PublicKey) {
        if let Some(saved) = self.recognize(target, &key) {
            *target = saved;
        } else {
            // A new pairing may only be in the next reading.
            target.route.expect(key);
        }
    }

    /// Returns the chosen connection once it has this key, or a match by key for an unsaved address.
    pub fn recognize(&self, target: &Target, key: &PublicKey) -> Option<Target> {
        if let Identity::Connection { name, jetkvm, .. } = &target.identity {
            let identity = Identity::Connection {
                name: name.clone(),
                jetkvm: jetkvm.clone(),
                computer: Some(Who::Key(*key)),
            };
            let entry = self.connections().entry(&identity)?.clone();
            return Some(entry.along(&target.route));
        }
        let machines = self.machines().into_iter();
        let entry = machines.map(|machine| machine.target).find(|machine| {
            let known = machine.route.to_computer().whom.key();
            let other = machine.jetkvm().filter(|_| target.jetkvm().is_some());
            known.is_some_and(|known| known.key == *key)
                && other.is_none_or(|other| target.jetkvm() == Some(other))
        })?;
        Some(entry.along(&target.route))
    }

    /// Returns the keys of this viewer and of the computers that it knows.
    pub fn keyring(&self) -> &Keyring {
        &self.keyring
    }

    /// Returns the connections in the file, and then the computers that only a code paired, each with a
    /// name of its own.
    pub fn connections(&self) -> Listed<'_> {
        let machines = self.machines().into_iter();
        let targets = machines.map(|machine| machine.target).collect();
        let paired = self.paired.as_deref().unwrap_or_default().iter();
        Listed {
            targets,
            paired: paired.map(|computer| computer.key).collect(),
            problem: self.paired.as_ref().err(),
        }
    }

    /// Returns every machine that this viewer knows, each of them once.
    ///
    /// Whoever asks what a name, an address or a key stands for looks here, and nowhere else.
    fn machines(&self) -> Vec<Machine<'_>> {
        let connections = self.contents.connections.iter();
        let mut machines: Vec<_> = connections
            .map(|(name, connection)| self.connection(name, connection))
            .collect();
        let paired = self.paired.as_deref().unwrap_or_default();
        for computer in paired {
            if machines.iter().any(|machine| machine.has(&computer.key)) {
                continue;
            }
            // Computers name themselves, and two may do so alike.
            let mut others = paired.iter().filter(|other| other.key != computer.key);
            let is_taken = others.any(|other| other.name == computer.name)
                || self
                    .contents
                    .connections
                    .contains_key(computer.name.as_str());
            let mut target = self.computer(computer);
            if is_taken {
                let Route { name, .. } = &target.route;
                target.route.name = format!("{name} ({})", target.route.address());
            }
            machines.push(Machine {
                target,
                paired: vec![computer],
            });
        }
        machines
    }

    /// Finds the one machine that `text` names, or else takes `text` for an address that nothing knows.
    ///
    /// Only what the user typed is looked up here, and only once.
    ///
    /// # Errors
    ///
    /// Fails when `text` names several machines, when it names none and is no address, or when nobody can
    /// tell which computer it leads to.
    pub fn find(&self, text: &str) -> eyre::Result<Target> {
        let found = self.look_up(text)?;
        Ok(found.machine.target)
    }

    fn look_up(&self, text: &str) -> eyre::Result<Found<'_>> {
        // Every text that names a machine passes here, so the space around one counts nowhere.
        let text = text.trim();
        let address = text.parse::<DeviceAddress>();
        let named = self.named(text, address.as_ref().ok());
        let found = match <[Found; 1]>::try_from(named) {
            Ok([only]) => only,
            Err(none) if none.is_empty() => {
                let address = match (address, &self.paired) {
                    (Ok(address), _) => address,
                    // It may be the name of a computer in the list, which cannot be read.
                    (Err(_), Err(broken)) => eyre::bail!("{broken:#}"),
                    (Err(err), Ok(_)) => {
                        return Err(err).wrap_err_with(|| {
                            format!("{text:?} is no connection in the settings and no address")
                        });
                    }
                };
                let main = Goal {
                    addresses: vec![address.clone()],
                    whom: Whom::Anybody,
                };
                Found {
                    machine: Machine {
                        target: self.target(
                            Identity::Address(text.to_owned()),
                            text.to_owned(),
                            main,
                        ),
                        paired: Vec::new(),
                    },
                    named: Named::At(vec![address]),
                }
            }
            Err(several) => {
                let several = several.into_iter().map(|found| found.machine.target);
                let several: Vec<_> = several.collect();
                eyre::bail!(self.ambiguous(text, &several))
            }
        };
        if let Whom::Unclear(reason) = &found.machine.target.route.main.whom {
            eyre::bail!("{reason}");
        }
        Ok(found)
    }

    /// Returns what `text` names: the connection called so and nothing else, or else every machine that has
    /// the `address` that it is, or whose computer a code paired under that name.
    ///
    /// The computer beside a JetKVM comes alone where the JetKVM is not meant, with the settings of its
    /// connection.
    fn named(&self, text: &str, address: Option<&DeviceAddress>) -> Vec<Found<'_>> {
        if let Some((name, connection)) = self.contents.connections.get_key_value(text) {
            let machine = self.connection(name, connection);
            let named = Named::Connection;
            return vec![Found { machine, named }];
        }
        let machines = self.machines().into_iter();
        let found = machines.filter_map(|Machine { target, paired }| {
            let main = &target.route.main;
            if main.whom == Whom::JetKvm && address.is_some_and(|at| main.is_at(at)) {
                let machine = Machine { target, paired };
                let named = Named::JetKvm;
                return Some(Found { machine, named });
            }
            let target = target.computer_alone()?;
            let own = target.route.main.addresses.iter();
            let at = own.filter(|own| address.is_some_and(|at| at.leads_to(own)));
            let at: Vec<_> = at.cloned().collect();
            let is_called = paired.iter().any(|paired| paired.name.as_str() == text);
            let named = match at.as_slice() {
                [] if is_called => Named::Paired,
                [] => return None,
                _ => Named::At(at),
            };
            let machine = Machine { target, paired };
            Some(Found { machine, named })
        });
        found.collect()
    }

    /// Returns what starts `target` alone, or what has to be done before anything does.
    fn way(&self, target: &Target) -> String {
        let Route { name, main, .. } = &target.route;
        match (target.connection(), &main.whom) {
            (Some(connection), Whom::Unclear(reason)) => {
                return format!("first settle the connection `{connection}`: {reason}");
            }
            (Some(connection), _) => return format!("start the connection `{connection}`"),
            (None, _) => {}
        }
        let addresses = main.addresses.iter().map(ToString::to_string);
        let mut texts = std::iter::once(name.clone()).chain(addresses);
        let alone = texts.find(|text| {
            let address = text.parse::<DeviceAddress>().ok();
            let named = self.named(text, address.as_ref());
            matches!(named.as_slice(), [only] if only.machine.target.route.main.whom == main.whom)
        });
        match alone {
            Some(text) => format!("start the paired computer `{text}`"),
            None => format!(
                "give the paired computer {name:?} a connection with its `key` in the settings"
            ),
        }
    }

    /// Returns what to say about a `text` that names `several` machines: each of them, with what starts it
    /// alone.
    fn ambiguous(&self, text: &str, several: &[Target]) -> String {
        let ways = several.iter().map(|target| self.way(target));
        let ways: Vec<_> = ways.collect();
        let ways = ways.join(", or ");
        format!("{text:?} is ambiguous: {ways}")
    }

    /// Returns the computer to pair with that `text` names.
    ///
    /// The name of a connection means every address of its computer, and an address that one alone.
    ///
    /// # Errors
    ///
    /// Fails as [`Self::find`] does, when nobody can tell which computer it is, or when the text does not
    /// say where the code goes.
    pub fn partner(&self, text: &str) -> eyre::Result<Partner> {
        let Found { machine, named } = self.look_up(text)?;
        let Route { name, .. } = &machine.target.route;
        let Goal { addresses, whom } = machine.target.route.to_computer();
        let addresses = match (named, whom) {
            (Named::JetKvm, _) => eyre::bail!(
                "that is the JetKVM of `{name}`: give the name of the connection, or the address of its \
                 computer"
            ),
            (_, Whom::JetKvm) => eyre::bail!(
                "`{name}` is only a JetKVM: give the address of the computer to pair with"
            ),
            (Named::Connection | Named::Paired, _) => addresses.clone(),
            (Named::At(at), _) => match <[DeviceAddress; 1]>::try_from(at) {
                Ok(one) => one.into(),
                Err(several) => {
                    let several = several.iter().map(ToString::to_string);
                    let several: Vec<_> = several.collect();
                    eyre::bail!(
                        "`{name}` is at {} there: give the one where the code goes, with its port",
                        several.join(" and ")
                    )
                }
            },
        };
        let before = match whom {
            Whom::Unclear(reason) => eyre::bail!("{reason}"),
            // That this viewer knows the computer does not mean that the computer knows this viewer.
            Whom::Computer(Some(KnownKey {
                key,
                by: KnownBy::Settings { .. },
            })) => Before::Same(*key),
            // Only a pairing of this machine goes, and only from where the code goes.
            _ => {
                let mut paired = machine.paired.iter();
                let there =
                    paired.find(|paired| addresses.iter().any(|address| paired.is_at(address)));
                there.map_or(Before::Nothing, |paired| Before::Replaced(paired.key))
            }
        };
        Ok(Partner { addresses, before })
    }

    /// Returns `target` with its JetKVM, and beside it the computer at the address `direct`.
    ///
    /// The name, the settings and where they are saved are those of the connection that either of the two is.
    ///
    /// # Errors
    ///
    /// Fails when `target` is a computer itself, or when the address is that of several machines, or of
    /// another one than `target` has for its computer.
    pub fn beside(&self, mut target: Target, direct: DeviceAddress) -> eyre::Result<Target> {
        let direct = direct.of_os_services();
        let main = &mut target.route.main;
        let is_known = match &main.whom {
            Whom::JetKvm => true,
            // Only an address that nothing knows is a JetKVM because a computer is named beside it.
            Whom::Anybody => {
                let addresses = std::mem::take(&mut main.addresses).into_iter();
                main.addresses = addresses.map(DeviceAddress::of_jetkvm).collect();
                main.whom = Whom::JetKvm;
                false
            }
            Whom::Computer(_) | Whom::Unclear(_) => eyre::bail!(
                "`{}` is a computer, and --direct is for the computer beside a JetKVM: leave it out, or \
                 give the JetKVM first",
                target.route.name
            ),
        };
        let own = target.route.direct.take();
        // The computer of the connection that the address is given with comes first.
        let there = if own.as_ref().is_some_and(|own| own.is_at(&direct)) {
            Vec::new()
        } else {
            let machines = self.machines().into_iter();
            let computers = machines.filter_map(|machine| machine.target.computer_alone());
            computers
                .filter(|computer| computer.route.main.is_at(&direct))
                .collect()
        };
        let has_key = own.as_ref().is_some_and(|own| own.whom.key().is_some());
        let whom = match <[Target; 1]>::try_from(there) {
            // A machine of the list gets the JetKVM that nothing knew.
            Ok([mut other]) if !is_known => {
                let computer = std::mem::replace(&mut other.route.main, target.route.main);
                target = other;
                computer.whom
            }
            Ok([other]) if other.place.connection.is_some() || has_key => {
                let name = &target.route.name;
                let other = self.way(&other);
                eyre::bail!(
                    "{direct} does not belong to `{name}`: {other}, or start `{name}` without --direct"
                )
            }
            Ok([other]) => other.route.main.whom,
            Err(none) if none.is_empty() => {
                if !is_known {
                    // Its name so far is the address of the JetKVM, which is not what is paired.
                    target.route.name = direct.to_string();
                    target.identity = Identity::Address(direct.to_string());
                }
                match (own, &self.paired) {
                    (Some(own), _) => own.whom,
                    (None, Ok(_)) => Whom::Computer(None),
                    (None, Err(broken)) => unreadable(broken),
                }
            }
            Err(several) => eyre::bail!(self.ambiguous(&direct.to_string(), &several)),
        };
        target.route.direct = Some(Goal {
            addresses: vec![direct],
            whom,
        });
        Ok(target)
    }

    /// Returns the target of a JetKVM that the search found at this address.
    pub fn jetkvm_at(&self, address: DeviceAddress) -> Target {
        let name = address.to_string();
        let main = Goal {
            addresses: vec![address.of_jetkvm()],
            whom: Whom::JetKvm,
        };
        self.target(Identity::Address(name.clone()), name, main)
    }

    /// Returns the machine that a computer is which a code has just paired.
    ///
    /// # Errors
    ///
    /// Fails when several connections have that computer, which it names, or when the list does not have it.
    pub fn just_paired(&self, computer: &PairedComputer) -> eyre::Result<Target> {
        let machines = self.machines().into_iter();
        let machines = machines.filter(|machine| machine.has(&computer.key));
        let machines: Vec<_> = machines.map(|machine| machine.target).collect();
        match (machines.as_slice(), &self.paired) {
            ([only], _) => Ok(only.clone()),
            ([], Err(broken)) => eyre::bail!("{broken:#}"),
            ([], Ok(_)) => eyre::bail!("{} is not paired any more", computer.name),
            (several, _) => eyre::bail!(self.ambiguous(computer.name.as_str(), several)),
        }
    }

    /// Returns the key that the settings have for the computer of `connection`.
    fn declared(&self, connection: &Connection) -> Option<KnownKey> {
        let key = connection.computer()?.key?;
        // A file that was only found may be someone else's, who must not name whom to trust.
        (!self.found_locally).then(|| self.keyring.known(key))
    }

    /// Returns the machine that a connection in the file is.
    ///
    /// Its computer is the one with the key in the settings, or else the one that a code paired at an address
    /// in the settings, and nobody where there are several.
    /// It is also where that computer proved its key.
    fn connection(&self, name: &str, connection: &Connection) -> Machine<'_> {
        let declared = self.declared(connection);
        let computer = connection.computer();
        let is_its = |paired: &&PairedComputer| match (&declared, computer) {
            (Some(known), _) => paired.key == known.key,
            (None, Some(computer)) => computer.addresses.iter().any(|own| paired.is_at(own)),
            (None, None) => false,
        };
        let paired = self.paired.as_deref().unwrap_or_default().iter();
        let paired: Vec<_> = paired.filter(is_its).collect();
        let to_computer = |computer: &Computer| {
            let whom = match (declared.clone(), &self.paired, paired.as_slice()) {
                (Some(declared), ..) => Whom::Computer(Some(declared)),
                (None, Err(broken), _) => unreadable(broken),
                (None, Ok(_), [one, other, ..]) => Whom::Unclear(format!(
                    "the addresses of {name} belong to {} and to {}, and `key` in the settings decides \
                     which of the two it is",
                    one.name, other.name
                )),
                (None, Ok(_), one) => {
                    let known = one.first().map(|paired| self.keyring.known(paired.key));
                    Whom::Computer(known)
                }
            };
            let mut addresses = computer.addresses.clone();
            for proved in paired.iter().flat_map(|paired| paired.addresses()) {
                if !addresses.iter().any(|own| own.leads_to(&proved)) {
                    addresses.push(proved);
                }
            }
            Goal { addresses, whom }
        };
        let (main, direct) = match &connection.leads_to {
            LeadsTo::JetKvm {
                address, direct, ..
            } => {
                let main = Goal {
                    addresses: vec![address.clone()],
                    whom: Whom::JetKvm,
                };
                (main, direct.as_ref().map(to_computer))
            }
            LeadsTo::Computer(computer) => (to_computer(computer), None),
        };
        let computer = match &main.whom {
            Whom::JetKvm => direct.as_ref(),
            _ => Some(&main),
        };
        let place = Place {
            path: self.path.clone(),
            connection: Some(Entry {
                name: name.to_owned(),
                leads_to: connection.leads_to.clone(),
            }),
        };
        let target = Target {
            identity: Identity::Connection {
                name: name.to_owned(),
                jetkvm: connection.leads_to.jetkvm().cloned(),
                computer: computer.map(Who::of),
            },
            route: Route {
                name: name.to_owned(),
                main,
                password_file: self.password_file(connection),
                direct,
                keyring: self.keyring.clone(),
            },
            settings: connection
                .settings
                .clone()
                .or(self.contents.settings.clone()),
            place,
        };
        Machine { target, paired }
    }

    fn password_file(&self, connection: &Connection) -> Option<PasswordFile> {
        let LeadsTo::JetKvm {
            password_file: Some(named),
            ..
        } = &connection.leads_to
        else {
            return None;
        };
        // Whoever wrote these settings could have any file of the user sent anywhere.
        if self.found_locally {
            tracing::warn!(
                "password-file counts only in your own settings file or one named with -c"
            );
            return None;
        }
        Some(PasswordFile::named(named, &self.path))
    }

    /// Returns the target of a computer that only a code paired.
    fn computer(&self, computer: &PairedComputer) -> Target {
        let main = Goal {
            addresses: computer.addresses(),
            whom: Whom::Computer(Some(self.keyring.known(computer.key))),
        };
        let identity = Identity::Paired(computer.key);
        self.target(identity, computer.name.to_string(), main)
    }

    /// Returns a target with the settings for every machine.
    fn target(&self, identity: Identity, name: String, main: Goal) -> Target {
        Target {
            identity,
            route: Route {
                name,
                main,
                password_file: None,
                direct: None,
                keyring: self.keyring.clone(),
            },
            settings: self.contents.settings.clone(),
            place: Place {
                path: self.path.clone(),
                connection: None,
            },
        }
    }
}

/// Returns whom a connection means that needs the list of the paired computers, which is `broken`.
fn unreadable(broken: &eyre::Report) -> Whom {
    Whom::Unclear(format!(
        "{}. Nobody can tell which computer it is without that file, which the viewer reads as it starts",
        brief(broken)
    ))
}

/// What one viewer knows about its settings, also while it is closing.
#[derive(Default)]
pub struct Saving {
    pub pending: usize,
    failed: Option<String>,
    /// A later reply cannot cover a change that never reached the writer.
    refused: Option<String>,
}

impl Saving {
    pub fn queued(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) => self.pending += 1,
            Err(reason) => self.refused = Some(reason),
        }
    }

    pub fn reported(&mut self, result: Result<(), String>) {
        self.pending -= 1;
        self.failed = result.err();
    }

    pub fn problem(&self) -> Option<&String> {
        self.refused.as_ref().or(self.failed.as_ref())
    }
}

/// One writer saves settings and display choices in order across viewers.
#[derive(Clone)]
pub struct Writer {
    changes: mpsc::Sender<(Change, watch::Receiver<()>)>,
    pending: watch::Sender<()>,
}

/// A change of address belongs only to a saved connection.
#[derive(Default)]
pub struct Edits {
    pub settings: Settings,
    pub address: Option<DeviceAddress>,
    /// The sound lag of each TV by its name.
    pub sound_lags: BTreeMap<String, SoundLag>,
    /// Keys to set or clear (`None`) in each video settings table.
    pub video: BTreeMap<(Way, &'static str), Option<toml_edit::Value>>,
}

enum Change {
    Settings {
        place: Place,
        edits: Box<Edits>,
        window: WindowProxy,
    },
    Display {
        keyring: Keyring,
        computer: PublicKey,
        display: ChosenDisplay,
    },
}

struct Unsaved {
    place: Place,
    edits: Edits,
    reason: String,
}

impl Writer {
    pub fn new(runtime: &tokio::runtime::Handle) -> Self {
        let (changes, queue) = mpsc::channel(64);
        runtime.spawn(Self::write(queue));
        Self {
            changes,
            pending: watch::Sender::default(),
        }
    }

    /// Queues a change for the place it belonged to when the user made it.
    pub fn save(&self, place: &Place, edits: Edits, window: &WindowProxy) -> Result<(), String> {
        let change = Change::Settings {
            place: place.clone(),
            edits: Box::new(edits),
            window: window.clone(),
        };
        self.changes
            .try_send((change, self.pending.subscribe()))
            .map_err(|err| {
                let path = place.path.display();
                tracing::warn!(%path, %err, "could not queue a settings change");
                format!("{path}: the settings writer could not take the change")
            })
    }

    pub fn save_display(&self, keyring: &Keyring, computer: PublicKey, display: ChosenDisplay) {
        let change = Change::Display {
            keyring: keyring.clone(),
            computer,
            display,
        };
        if let Err(err) = self.changes.try_send((change, self.pending.subscribe())) {
            tracing::warn!(%err, "could not queue a display choice");
        }
    }

    pub async fn settled(&self) {
        self.pending.closed().await;
    }

    async fn write(mut queue: mpsc::Receiver<(Change, watch::Receiver<()>)>) {
        let mut viewer: Option<WindowProxy> = None;
        let mut unsaved: Vec<Unsaved> = Vec::new();
        // The live route stays put while later saves follow the address we wrote.
        let mut moved: Option<(Place, DeviceAddress)> = None;
        // Keep the receiver until the write and any reply to the window are finished.
        while let Some((change, _pending)) = queue.recv().await {
            let (place, mut edits, window) = match change {
                Change::Settings {
                    place,
                    edits,
                    window,
                } => (place, *edits, window),
                Change::Display {
                    keyring,
                    computer,
                    display,
                } => {
                    if let Err(err) = keyring.save_display(computer, display).await {
                        tracing::warn!("cannot save the chosen display: {err:#}");
                    }
                    continue;
                }
            };
            if viewer.as_ref().is_none_or(|last| !last.same(&window)) {
                viewer = Some(window.clone());
                unsaved.clear();
                moved = None;
            }
            // Only another change in the same place can retry what failed.
            if let Some(at) = unsaved.iter().position(|failed| failed.place == place) {
                let previous = unsaved.swap_remove(at).edits;
                edits.settings = edits.settings.or(previous.settings);
                edits.address = edits.address.or(previous.address);
                for (tv, sound_lag) in previous.sound_lags {
                    edits.sound_lags.entry(tv).or_insert(sound_lag);
                }
                for (key, value) in previous.video {
                    edits.video.entry(key).or_insert(value);
                }
            }
            let mut destination = place.clone();
            if let Some((original, address)) = &moved
                && original == &place
                && let Some(saved) = destination.connection.as_mut().and_then(Entry::jetkvm_mut)
            {
                saved.clone_from(address);
            }
            if let Err(err) = block_in_place(|| destination.write(&edits)) {
                let path = place.path.display();
                tracing::warn!(%path, "saving the settings failed: {err:#}");
                let reason = format!("{path}: {err}");
                unsaved.push(Unsaved {
                    place,
                    edits,
                    reason,
                });
            } else if let Some(address) = edits.address {
                moved = Some((place, address));
            }
            let saved = unsaved
                .last()
                .map_or(Ok(()), |failed| Err(failed.reason.clone()));
            window.tell(UserEvent::SettingsSaved(saved));
        }
    }
}

impl Place {
    #[cfg(test)]
    fn save(&self, change: &Settings, address: Option<&DeviceAddress>) -> eyre::Result<()> {
        let edits = Edits {
            settings: change.clone(),
            address: address.cloned(),
            ..Edits::default()
        };
        self.write(&edits)
    }

    /// The user may have edited the file since we read it.
    /// Write only the changed values, after checking the connection still leads to the same machines.
    fn write(&self, edits: &Edits) -> eyre::Result<()> {
        let (change, address) = (&edits.settings, edits.address.as_ref());
        // Behind a link, this is the file it points to.
        let existing = match self.path.canonicalize() {
            Ok(path) => Some(path),
            Err(err) if err.kind() == ErrorKind::NotFound => None,
            Err(err) => return Err(err.into()),
        };
        // Replacing the file, as below, needs only its folder's permission, so opening it for writing
        // is what keeps a read-only one as it is.
        let text = match &existing {
            Some(path) => {
                std::io::read_to_string(File::options().read(true).write(true).open(path)?)?
            }
            None => String::new(),
        };
        let mut document: DocumentMut = text.parse().wrap_err("the file has a mistake")?;
        for (tv, sound_lag) in &edits.sound_lags {
            apply_sound_lag(&mut document, tv, *sound_lag)?;
        }
        let destination = match &self.connection {
            Some(entry) => {
                let now = Contents::parse(&text).wrap_err("the file has a mistake")?;
                entry
                    .among(&now.connections)
                    .and(document.get_mut("connections"))
                    .and_then(|connections| connections.get_mut(&entry.name))
                    .ok_or_eyre("the connection is no longer there, or leads to something else")?
            }
            None => document.as_item_mut(),
        };
        let mut changes = toml_edit::ser::to_document(change)?;
        if let Some(address) = address {
            eyre::ensure!(
                self.connection
                    .as_ref()
                    .and_then(|entry| entry.leads_to.jetkvm())
                    .is_some(),
                "there is no saved JetKVM address"
            );
            changes.insert("address", toml_edit::value(address.to_string()));
        }
        if change.mqtt_broker.as_deref() == Some("") {
            changes.remove("mqtt-broker");
            remove_key(destination, "mqtt-broker");
        }
        apply_video(destination, Way::Direct, &edits.video);
        apply_video(destination, Way::JetKvm, &edits.video);
        let table = destination
            .as_table_like_mut()
            .ok_or_eyre("expected a table of settings")?;
        for (key, mut item) in changes.into_table() {
            match table.get_mut(&key) {
                Some(old) => {
                    // The spaces and the comment around a value belong to it.
                    if let (Some(old), Some(new)) = (old.as_value(), item.as_value_mut()) {
                        *new.decor_mut() = old.decor().clone();
                    }
                    *old = item;
                }
                None => {
                    table.insert(&key, item);
                }
            }
        }

        let mut saved = document.to_string();
        // `toml_edit` ends lines the way Unix does, except within a text of several lines.
        if text.contains("\r\n") {
            saved = saved.replace("\r\n", "\n").replace('\n', "\r\n");
        }

        // The file appears or is replaced as a whole, so nothing that goes wrong leaves half of one.
        let path = match &existing {
            Some(path) => path.clone(),
            None => std::path::absolute(&self.path)?,
        };
        let folder = path.parent().ok_or_eyre("the path names no file")?;
        std::fs::create_dir_all(folder)?;
        let mut file = tempfile::NamedTempFile::new_in(folder)?;
        file.write_all(saved.as_bytes())?;
        if existing.is_some() {
            file.as_file()
                .set_permissions(path.metadata()?.permissions())?;
            // Windows lets the standard library replace a file that a process reads at this moment, and not the
            // function of `tempfile`.
            std::fs::rename(file.into_temp_path(), &path)?;
        } else {
            // Whatever has taken the place meanwhile stays, and so does a link to a missing file.
            file.persist_noclobber(&path).map_err(|err| err.error)?;
        }
        Ok(())
    }
}

/// Sets the sound lag of the TV with this `name`, which belongs to no connection, and keeps the comment behind it.
fn apply_sound_lag(
    document: &mut DocumentMut,
    name: &str,
    sound_lag: SoundLag,
) -> eyre::Result<()> {
    const KEY: &str = "sound-lag";
    let mut tvs = Table::new();
    // Only the tables in it get a line of their own.
    tvs.set_implicit(true);
    let tv = document
        .entry("tvs")
        .or_insert(Item::Table(tvs))
        .as_table_like_mut()
        .ok_or_eyre("`tvs` is not a table")?
        .entry(name)
        .or_insert(Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or_eyre("the TV is not a table")?;
    let mut value = toml_edit::Value::from(i64::from(sound_lag.millis()));
    if let Some(old) = tv.get(KEY).and_then(Item::as_value) {
        *value.decor_mut() = old.decor().clone();
    }
    tv.insert(KEY, Item::Value(value));
    Ok(())
}

/// Preserves comments on updated or removed keys in a video settings table.
fn apply_video(
    destination: &mut Item,
    way: Way,
    edits: &BTreeMap<(Way, &str), Option<toml_edit::Value>>,
) {
    let mut edits = edits
        .iter()
        .filter_map(|(&(edited_way, key), value)| (edited_way == way).then_some((key, value)))
        .peekable();
    if edits.peek().is_none() {
        return;
    }
    let create = edits.clone().any(|(_, value)| value.is_some());
    let name = match way {
        Way::Direct => "direct",
        Way::JetKvm => "jetkvm",
    };
    let mut cursor = &mut *destination;
    for (key, implicit) in [("video", true), (name, false)] {
        let inline = cursor.is_inline_table();
        let Some(table) = cursor.as_table_like_mut() else {
            return;
        };
        if create && !table.contains_key(key) {
            let mut sub = Table::new();
            sub.set_implicit(implicit);
            let item = if inline {
                toml_edit::InlineTable::new().into()
            } else {
                Item::Table(sub)
            };
            table.insert(key, item);
        }
        let Some(next) = table.get_mut(key) else {
            return;
        };
        cursor = next;
    }
    for (key, value) in edits {
        match (value, cursor.as_table_like_mut()) {
            (Some(val), Some(table)) => {
                let mut val = val.clone();
                if let Some(old) = table.get(key).and_then(Item::as_value) {
                    *val.decor_mut() = old.decor().clone();
                }
                table.insert(key, Item::Value(val));
            }
            (None, _) => remove_key(cursor, key),
            _ => {}
        }
    }
    let empty = |item: &Item| {
        item.as_table_like()
            .is_some_and(toml_edit::TableLike::is_empty)
    };
    if let Some(video) = destination.get_mut("video") {
        if video.get(name).is_some_and(empty) {
            remove_key(video, name);
        }
        if empty(video) {
            remove_key(destination, "video");
        }
    }
}

/// The key owns the comments above it and the value or table owns the comment on its line.
fn remove_key(destination: &mut Item, name: &str) {
    fn text(raw: Option<&RawString>) -> &str {
        raw.and_then(RawString::as_str).unwrap_or_default()
    }

    let Some(table) = destination.as_table_like_mut() else {
        return;
    };
    let Some((position, (key, item))) = table
        .iter_mut()
        .enumerate()
        .find(|(_, (key, _))| key.get() == name)
    else {
        return;
    };
    let (prefix, suffix) = if let Some(sub) = item.as_table() {
        let before = text(sub.decor().prefix());
        (
            if before.contains('#') { before } else { "" },
            text(sub.decor().suffix()),
        )
    } else {
        (
            text(key.leaf_decor().prefix()),
            text(item.as_value().and_then(|v| v.decor().suffix())),
        )
    };
    let mut comments = prefix.trim_end_matches([' ', '\t']).to_owned();
    if suffix.contains('#') {
        comments.push_str(suffix.trim_start().trim_end_matches(['\r', '\n']));
        comments.push('\n');
    }
    table.remove(name);

    // Leave the comments before the next setting, or at the end of this table.
    if comments.is_empty() {
        return;
    }
    if let Some((mut next, _)) = table
        .iter_mut()
        .skip(position)
        .find(|(_, item)| item.is_value())
    {
        let decor = next.leaf_decor_mut();
        comments.push_str(text(decor.prefix()));
        decor.set_prefix(comments);
        return;
    }
    if let Some(inline) = destination.as_inline_table_mut() {
        comments.push_str(text(Some(inline.trailing())));
        inline.set_trailing(comments);
    } else if let Some(table) = destination.as_table_mut() {
        let previous = table
            .iter_mut()
            .filter_map(|(_, item)| item.as_value_mut())
            .last();
        if let Some(previous) = previous {
            let decor = previous.decor_mut();
            let after = text(decor.suffix());
            let lines = comments.strip_suffix('\n').unwrap_or(&comments);
            decor.set_suffix(format!("{after}\n{lines}"));
        } else {
            let before = text(table.decor().prefix()).to_owned();
            table.decor_mut().set_prefix(format!("{before}{comments}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WindowGone;
    use crate::pairing::Forgotten;
    use googletest::prelude::*;
    use indoc::{formatdoc, indoc};
    use jetkvm_desktop_client::pairing::{KeyPair, Name};

    const FILE: &str = indoc! {r#"
        # Mine
        scaling = "bicubic"  # sharp enough
        always-on-top = true

        [connections.office]
        address = "192.168.1.50"
        direct = "office.example.ts.net"
        scaling = "area"

        [connections]
        homelab = { address = "homelab.local:8080", audio = false }
    "#};

    fn jetkvm(address: &str) -> eyre::Result<Goal> {
        Ok(Goal {
            addresses: vec![address.parse::<DeviceAddress>()?.of_jetkvm()],
            whom: Whom::JetKvm,
        })
    }

    fn computer(addresses: &[&str], key: Option<KnownKey>) -> eyre::Result<Goal> {
        let addresses = addresses.iter().map(|address| {
            let address = address.parse::<DeviceAddress>()?;
            eyre::Ok(address.of_os_services())
        });
        Ok(Goal {
            addresses: addresses.collect::<eyre::Result<_>>()?,
            whom: Whom::Computer(key),
        })
    }

    fn declared(key: PublicKey) -> KnownKey {
        KnownKey {
            key,
            by: KnownBy::Settings {
                file: "config.toml".into(),
            },
        }
    }

    fn by_code(key: PublicKey) -> KnownKey {
        KnownKey {
            key,
            by: KnownBy::Code,
        }
    }

    /// Returns each connection's name and the key of its computer.
    fn listed(config: &Config) -> Vec<(String, Option<KnownKey>)> {
        let targets = config.connections().targets.into_iter();
        let named = targets.map(|Target { route, .. }| {
            let key = route.to_computer().whom.key().cloned();
            (route.name, key)
        });
        named.collect()
    }

    #[gtest]
    fn shortcuts_can_be_replaced_for_one_connection() -> eyre::Result<()> {
        let defaults = Contents::parse(r#"keep-shortcuts = ["Alt+D"]"#)?.settings;
        let window = Contents::parse(indoc! {"
            send-all-keys = true
            follow-mouse = false
        "})?
        .settings
        .or(defaults);
        expect_that!(window.send_all_keys, some(eq(true)));
        expect_that!(window.keep_shortcuts.as_ref(), some(len(eq(1))));
        let cleared = Contents::parse("keep-shortcuts = []")?.settings.or(window);
        expect_that!(cleared.keep_shortcuts, some(is_empty()));
        expect_that!(cleared.send_all_keys, some(eq(true)));
        expect_that!(cleared.follow_mouse, some(eq(false)));
        let enabled = Contents::parse("follow-mouse = true")?.settings.or(cleared);
        expect_that!(enabled.follow_mouse, some(eq(true)));
        expect_that!(
            Contents::parse(r#"keep-shortcuts = ["Alt+Oops"]"#).is_err(),
            eq(true)
        );
        Ok(())
    }

    /// A connection is found by its name and by its address in any form, and its own settings
    /// win over those for every JetKVM; any other address gets only the latter.
    #[gtest]
    fn a_connection_overrides_the_settings_for_every_jetkvm() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let config = Config::for_test(FILE, data.path())?;
        let every = Settings {
            scaling: Some(Scaling::Bicubic),
            always_on_top: Some(true),
            ..Settings::default()
        };
        let office = Settings {
            scaling: Some(Scaling::Area),
            ..every.clone()
        };
        let homelab = Settings {
            audio: Some(false),
            ..every.clone()
        };
        let beside = Some(computer(&["office.example.ts.net"], None)?);
        for (target, main, direct, connection, settings) in [
            (
                "office",
                jetkvm("192.168.1.50")?,
                beside,
                Some("office"),
                office,
            ),
            (
                "http://homelab.local:8080/",
                jetkvm("homelab.local:8080")?,
                None,
                Some("homelab"),
                homelab,
            ),
            (
                "192.168.1.51",
                Goal {
                    addresses: vec!["192.168.1.51".parse()?],
                    whom: Whom::Anybody,
                },
                None,
                None,
                every,
            ),
        ] {
            let found = config.find(target)?;
            expect_that!(found.route.main, eq(&main), "{target}");
            expect_that!(found.route.direct, eq(&direct), "{target}");
            expect_that!(found.route.name, eq(connection.unwrap_or(target)));
            expect_that!(found.connection(), eq(connection), "{target}");
            expect_that!(found.settings, eq(&settings), "{target}");
        }
        Ok(())
    }

    /// A file with a password belongs to one connection, and only the user can name it.
    #[gtest]
    fn a_password_file_is_the_users_own() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let text = indoc! {r#"
            [connections.office]
            address = "jetkvm"
            password-file = "secrets/jetkvm"
        "#};
        let mut config = Config::for_test(text, data.path())?;
        config.path = "settings/config.toml".into();
        for (target, found_locally, named) in [
            ("office", false, Some("settings/secrets/jetkvm")),
            ("jetkvm", false, Some("settings/secrets/jetkvm")),
            ("another", false, None),
            ("office", true, None),
        ] {
            config.found_locally = found_locally;
            let named =
                named.map(|named| PasswordFile::named(named.as_ref(), Path::new("config.toml")));
            let found = config.find(target)?.route;
            expect_that!(found.password_file, eq(&named), "{target} {found_locally}");
        }
        Ok(())
    }

    /// A code goes to the computer, and never to its JetKVM.
    #[gtest]
    fn a_code_never_goes_to_a_jetkvm() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let config = Config::for_test(FILE, data.path())?;
        let office = config.find("office")?.route;
        expect_that!(
            office.to_computer(),
            eq(&computer(&["office.example.ts.net"], None)?)
        );
        // A question about that names the computer, too.
        let beside = config.beside(config.find("192.0.2.50")?, "studio".parse()?)?;
        let beside = beside.route;
        expect_that!(beside.to_computer(), eq(&computer(&["studio"], None)?));
        expect_that!(beside.name, eq("studio"));
        Ok(())
    }

    /// The address of a JetKVM is no name of the computer behind it, however the user came to it.
    #[gtest]
    fn a_jetkvm_that_was_found_does_not_name_its_computer() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let config = Config::for_test(FILE, data.path())?;
        let found = config.jetkvm_at("192.0.2.50".parse()?);
        let typed = config.find("http://192.0.2.50/")?;
        let beside = config.beside(typed.clone(), "studio".parse()?)?;
        for (target, names_computer) in [
            (found, false),
            (typed, false),
            (beside, true),
            (config.find("office")?, true),
            (config.find("http://homelab.local:8080/")?, true),
        ] {
            let route = target.route;
            expect_that!(route.names_computer(), eq(names_computer), "{}", route.name);
        }
        Ok(())
    }

    /// Computers that call themselves the same are several entries, each of which leads to its own.
    #[gtest]
    fn computers_with_one_name_stay_apart() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let mut config = Config::for_test(FILE, data.path())?;
        for (name, address) in [
            ("office", "192.0.2.30"),
            ("studio", "192.0.2.31"),
            ("studio", "192.0.2.32"),
        ] {
            let computer = PairedComputer {
                name: Name::new(name)?,
                key: KeyPair::generate().public(),
                addresses: vec![address.parse()?],
            };
            config.folder().save(computer, None)?;
        }
        config.pairings_changed();
        let names = listed(&config).into_iter().map(|(name, _)| name);
        let names: Vec<_> = names.collect();
        let expected = [
            "homelab",
            "office",
            "office (192.0.2.30)",
            "studio (192.0.2.31)",
            "studio (192.0.2.32)",
        ];
        expect_that!(names, container_eq(expected.map(ToOwned::to_owned)));
        Ok(())
    }

    /// A computer has the key in the settings, which counts before one that a code paired, and is the
    /// same machine under either name.
    #[gtest]
    fn a_computer_has_the_key_that_is_known() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let key = || KeyPair::generate().public();
        let (own, paired, another) = (key(), key(), key());
        let text = formatdoc! {r#"
            [connections.office]
            direct = ["office.example.ts.net", "office.lan:9000"]
            key = "{own}"
            [connections.attic]
            address = "jetkvm.local"
            direct = "attic"
            [connections.studio]
            address = "jetkvm.lan"
            direct = "studio"
            key = "{own}"
        "#};
        let mut config = Config::for_test(&text, data.path())?;
        for (name, key, address) in [
            ("office pc", own, "office.lan"),
            ("old attic pc", another, "attic:8080"),
            ("attic pc", paired, "attic:8080"),
            ("laptop", another, "laptop"),
        ] {
            let computer = PairedComputer {
                name: Name::new(name)?,
                key,
                addresses: vec![address.parse()?],
            };
            config.folder().save(computer, None)?;
        }
        config.pairings_changed();

        // One entry for each machine
        let expected = [
            ("attic", by_code(paired)),
            ("office", declared(own)),
            ("studio", declared(own)),
            ("laptop", by_code(another)),
        ];
        let expected = expected.map(|(name, key)| (name.to_owned(), Some(key)));
        expect_that!(listed(&config), container_eq(expected));
        // One of them can be forgotten, and stays known by the settings.
        let paired_keys = config.connections().paired;
        expect_that!(paired_keys, container_eq([own, paired, another]));

        // A computer is also where it proved its key, after the addresses in the settings.
        let office = computer(
            &["office.example.ts.net", "office.lan:9000", "office.lan"],
            Some(declared(own)),
        )?;
        for target in ["office", "office.lan:9000", "office.example.ts.net"] {
            expect_that!(config.find(target)?.route.main, eq(&office), "{target}");
        }
        let attic = config.find("attic")?.route;
        let at_attic = computer(&["attic"], Some(by_code(paired)))?;
        expect_that!(attic.main, eq(&jetkvm("jetkvm.local")?));
        expect_that!(attic.direct, some(eq(&at_attic)));
        for target in ["laptop", "laptop:8080"] {
            let known = Whom::Computer(Some(by_code(another)));
            expect_that!(config.find(target)?.route.main.whom, eq(&known), "{target}");
        }

        // The key counts however its computer is named: alone, beside a JetKVM, and once paired.
        let at_studio = computer(&["studio"], Some(declared(own)))?;
        expect_that!(
            config.find("studio:8080")?.route.main.whom,
            eq(&at_studio.whom)
        );
        let beside = config.beside(config.find("jetkvm.lan")?, "studio".parse()?)?;
        expect_that!(beside.route.direct, some(eq(&at_studio)));

        // Forgotten, one leaves the list, and the other stays without a key.
        expect_that!(config.keyring().forget(&another)?, eq(&Forgotten::Removed));
        expect_that!(config.keyring().forget(&paired)?, eq(&Forgotten::Removed));
        let stays = matches_pattern!(Forgotten::Settings { .. });
        expect_that!(config.keyring().forget(&own)?, stays);
        config.pairings_changed();
        let expected = [
            ("attic", None),
            ("office", Some(declared(own))),
            ("studio", Some(declared(own))),
        ];
        let expected = expected.map(|(name, key)| (name.to_owned(), key));
        expect_that!(listed(&config), container_eq(expected));

        // A file that was merely found may be someone else's, and declares no keys.
        config.found_locally = true;
        let office = config.find("office")?.route;
        expect_that!(office.main.whom, eq(&Whom::Computer(None)));
        Ok(())
    }

    /// Without the list of the paired computers, a JetKVM and a declared computer are there as ever.
    #[gtest]
    fn a_broken_list_keeps_nobody_from_the_settings() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let own = KeyPair::generate().public();
        let text = formatdoc! {r#"
            [connections.office]
            address = "jetkvm.local"
            [connections.studio]
            address = "jetkvm.lan"
            direct = "studio"
            key = "{own}"
            [connections.attic]
            address = "jetkvm.attic"
            direct = "attic"
        "#};
        let mut config = Config::for_test(&text, data.path())?;
        config.folder().break_list()?;
        config.pairings_changed();

        let known = config.connections();
        expect_that!(known.targets, len(eq(3)));
        expect_that!(known.problem, some(anything()));
        for (target, at) in [
            ("office", "jetkvm.local"),
            ("studio", "jetkvm.lan"),
            ("attic", "jetkvm.attic"),
            ("jetkvm.lan", "jetkvm.lan"),
        ] {
            expect_that!(
                config.find(target)?.route.main,
                eq(&jetkvm(at)?),
                "{target}"
            );
        }
        let studio = config.find("studio")?.route;
        expect_that!(
            studio.to_computer().whom,
            eq(&Whom::Computer(Some(declared(own))))
        );
        // A computer that may be in the list is no other one that this viewer knows.
        let unclear = || {
            matches_pattern!(Whom::Unclear(all![
                contains_substring("paired.toml failed: TOML parse error at line 1"),
                not(contains_substring("\n"))
            ]))
        };
        let attic = config.find("attic")?.route;
        expect_that!(attic.to_computer().whom, unclear());
        let beside = config.beside(config.find("office")?, "laptop".parse()?)?;
        expect_that!(beside.route.to_computer().whom, unclear());
        expect_that!(config.find("attic:8080").is_err(), eq(true));
        let refused = config.find("Anna's laptop").map_err(|err| err.to_string());
        expect_that!(refused.err(), some(contains_substring("paired.toml")));
        Ok(())
    }

    /// Where the addresses of a connection lead to several computers, nobody chooses one of them.
    #[gtest]
    fn a_connection_never_changes_its_computer() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let text = indoc! {r#"
            [connections.office]
            address = "jetkvm.local"
            direct = ["office.example.ts.net", "192.0.2.30"]
            [connections.spare]
            direct = "192.0.2.30"
        "#};
        let mut config = Config::for_test(text, data.path())?;
        let pair = |config: &mut Config, name: &str, address: &str| -> eyre::Result<PublicKey> {
            let key = KeyPair::generate().public();
            let computer = PairedComputer {
                name: Name::new(name)?,
                key,
                addresses: vec![address.parse()?],
            };
            config.folder().save(computer, None)?;
            config.pairings_changed();
            Ok(key)
        };
        let whom = |config: &Config| -> eyre::Result<Whom> {
            let Route { main, direct, .. } = config.find("office")?.route;
            expect_that!(main, eq(&jetkvm("jetkvm.local")?));
            Ok(direct.ok_or_eyre("no computer")?.whom)
        };
        let desk = pair(&mut config, "desk", "office.example.ts.net")?;
        expect_that!(whom(&config)?, eq(&Whom::Computer(Some(by_code(desk)))));

        // The router gave the other address to another computer, which was paired there.
        let couch = pair(&mut config, "couch", "192.0.2.30")?;
        let unclear = || {
            all![
                contains_substring("desk"),
                contains_substring("couch"),
                contains_substring("`key`")
            ]
        };
        expect_that!(whom(&config)?, matches_pattern!(Whom::Unclear(unclear())));
        // Either of them may be the computer of the connection, so neither stands in the list without its
        // settings, and neither is found without them.
        let names = listed(&config).into_iter().map(|(name, _)| name);
        expect_that!(names.collect::<Vec<_>>(), container_eq(["office", "spare"]));
        for text in ["desk", "office.example.ts.net"] {
            let refused = config.find(text).map_err(|err| err.to_string());
            expect_that!(refused.err(), some(unclear()), "{text}");
        }
        // What also names another connection says how to settle this one, and what starts the other.
        for text in ["couch", "192.0.2.30"] {
            let refused = config.find(text).map_err(|err| err.to_string());
            let both = all![
                unclear(),
                contains_substring("start the connection `spare`")
            ];
            expect_that!(refused.err(), some(both), "{text}");
        }

        // One of them alone had both addresses in the end.
        config.folder().remember(&desk, &"192.0.2.30".parse()?)?;
        config.pairings_changed();
        expect_that!(whom(&config)?, eq(&Whom::Computer(Some(by_code(desk)))));
        expect_that!(config.connections().paired, container_eq([desk, couch]));
        Ok(())
    }

    /// Two networks can have the same address for different computers, of which the connection's own counts.
    #[gtest]
    fn an_address_has_the_key_of_its_connection() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let (home, work) = (KeyPair::generate().public(), KeyPair::generate().public());
        let text = formatdoc! {r#"
            [connections.home]
            address = "jetkvm.home"
            direct = "192.0.2.30"
            key = "{home}"
            [connections.work]
            address = "jetkvm.work"
            direct = "192.0.2.30"
            key = "{work}"
        "#};
        let config = Config::for_test(&text, data.path())?;
        for (name, key) in [("home", home), ("work", work)] {
            let beside = config.beside(config.find(name)?, "192.0.2.30:8080".parse()?)?;
            expect_that!(
                beside.route.to_computer().whom,
                eq(&Whom::Computer(Some(declared(key)))),
                "{name}"
            );
        }
        // Nothing says which of them this is.
        let both = all![contains_substring("home"), contains_substring("work")];
        let refused = config.find("192.0.2.30").map_err(|err| err.to_string());
        expect_that!(refused.err(), some(both));
        let beside = config.beside(config.find("jetkvm.lan")?, "192.0.2.30".parse()?);
        let refused = beside.map_err(|err| err.to_string());
        let both = all![contains_substring("`home`"), contains_substring("`work`")];
        expect_that!(refused.err(), some(both));
        Ok(())
    }

    /// With `--direct`, the connection that either address names stays whole, and a known computer stays
    /// the one that is expected.
    #[gtest]
    fn a_direct_address_keeps_the_whole_machine() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let (studio, couch) = (KeyPair::generate().public(), KeyPair::generate().public());
        let text = formatdoc! {r#"
            [connections.office]
            direct = "office"
            cipher = "aes256-gcm"
            [connections.rack]
            address = "jetkvm"
            direct = "studio"
            key = "{studio}"
            [connections.den]
            address = "192.0.2.60"
            [connections.spare]
            direct = "192.0.2.40"
            key = "{studio}"
        "#};
        let mut config = Config::for_test(&text, data.path())?;
        let paired = PairedComputer {
            name: Name::new("couch")?,
            key: couch,
            addresses: vec!["192.0.2.32".parse()?],
        };
        config.folder().save(paired, None)?;
        config.pairings_changed();

        let found = [
            // A JetKVM for a connection that has none: its name, its settings and where they are saved
            ("192.0.2.50", "office", "office", Some("office"), None),
            // Another address for a computer whose key is known
            (
                "rack",
                "192.0.2.70",
                "rack",
                Some("rack"),
                Some(declared(studio)),
            ),
            // A paired computer beside the JetKVM of a connection, and beside one that nothing knows
            (
                "den",
                "192.0.2.32",
                "den",
                Some("den"),
                Some(by_code(couch)),
            ),
            (
                "192.0.2.50",
                "192.0.2.32",
                "couch",
                None,
                Some(by_code(couch)),
            ),
        ];
        for (address, direct, name, connection, key) in found {
            let found = config.beside(config.find(address)?, direct.parse()?)?;
            let case = format!("{address} --direct {direct}");
            expect_that!(found.route.name, eq(name), "{case}");
            expect_that!(found.connection(), eq(connection), "{case}");
            let Target {
                route, settings, ..
            } = found;
            expect_that!(route.main.whom, eq(&Whom::JetKvm), "{case}");
            expect_that!(route.direct, some(eq(&computer(&[direct], key)?)), "{case}");
            let cipher = (connection == Some("office")).then_some(Cipher::Aes256Gcm);
            expect_that!(settings.cipher, eq(cipher), "{case}");
        }

        let without = "start `rack` without --direct";
        let refused: [(&str, &str, [&str; 2]); 5] = [
            // Another computer than the one whose key the connection has
            (
                "rack",
                "192.0.2.32",
                ["start the paired computer `couch`", without],
            ),
            // Another connection, also where it has the same computer
            ("rack", "office", ["start the connection `office`", without]),
            (
                "rack",
                "192.0.2.40",
                ["start the connection `spare`", without],
            ),
            // What is a computer itself has no computer beside it, and keeps its key.
            ("studio", "192.0.2.32", ["`rack` is a computer", "--direct"]),
            (
                "office",
                "192.0.2.70",
                ["`office` is a computer", "--direct"],
            ),
        ];
        for (address, direct, parts) in refused {
            let beside = config.beside(config.find(address)?, direct.parse()?);
            let refused = beside.map_err(|err| err.to_string());
            for part in parts {
                let case = format!("{address} --direct {direct}");
                expect_that!(refused, err(contains_substring(part)), "{case}");
            }
        }
        Ok(())
    }

    /// A code goes to the one address that was typed, or to the computer of the machine that was named, and
    /// takes the place of a key of that machine alone, where that was proven.
    #[gtest]
    fn a_code_replaces_only_the_key_at_its_address() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let key = || KeyPair::generate().public();
        let (desk, tower, lamp) = (key(), key(), key());
        let text = formatdoc! {r#"
            [connections.office]
            direct = ["192.0.2.30", "192.0.2.31"]
            [connections.work]
            direct = "192.0.2.40"
            key = "{tower}"
            [connections.rack]
            address = "192.0.2.50"
            direct = ["192.0.2.52:80", "192.0.2.52:8080"]
            [connections.closet]
            address = "192.0.2.62:8080"
        "#};
        let mut config = Config::for_test(&text, data.path())?;
        // The last one had the address of the JetKVM `closet` once.
        for (name, key, address) in [
            ("desk", desk, "192.0.2.30"),
            ("lamp", lamp, "192.0.2.62:8080"),
        ] {
            let paired = PairedComputer {
                name: Name::new(name)?,
                key,
                addresses: vec![address.parse()?],
            };
            config.folder().save(paired, None)?;
        }
        config.folder().remember(&lamp, &"192.0.2.63".parse()?)?;
        config.pairings_changed();

        let office = ["192.0.2.30", "192.0.2.31"].as_slice();
        for (text, addresses, before) in [
            // Another computer may be at the other address of the connection.
            ("192.0.2.31", ["192.0.2.31"].as_slice(), Before::Nothing),
            ("192.0.2.30", &["192.0.2.30"], Before::Replaced(desk)),
            // The name of a connection, and the one that its computer was paired under
            ("office", office, Before::Replaced(desk)),
            ("desk", office, Before::Replaced(desk)),
            ("work", &["192.0.2.40"], Before::Same(tower)),
            (
                "rack",
                &["192.0.2.52:80", "192.0.2.52:8080"],
                Before::Nothing,
            ),
            ("192.0.2.52:8080", &["192.0.2.52:8080"], Before::Nothing),
            ("192.0.2.77:8080", &["192.0.2.77:8080"], Before::Nothing),
        ] {
            let Goal { addresses, .. } = computer(addresses, None)?;
            let partner = Partner { addresses, before };
            expect_that!(config.partner(text)?, eq(&partner), "{text}");
        }

        let refused: [(&str, &[&str]); 3] = [
            // The address of a JetKVM says nothing of where its computer is.
            ("192.0.2.50", &["JetKVM of `rack`"]),
            // Two ports of one host
            ("192.0.2.52", &["192.0.2.52:80 and 192.0.2.52:8080", "port"]),
            // A JetKVM alone has no pairing, whoever was paired at its address.
            ("closet", &["`closet` is only a JetKVM"]),
        ];
        for (text, parts) in refused {
            let refused = config.partner(text).map_err(|err| err.to_string());
            for part in parts {
                expect_that!(refused, err(contains_substring(*part)), "{text}");
            }
        }
        Ok(())
    }

    /// A computer that was just paired is the one machine of the list that has it, with its settings.
    #[gtest]
    fn what_was_paired_is_a_machine_of_the_list() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let desk = KeyPair::generate().public();
        let text = formatdoc! {r#"
            [connections.rack]
            address = "jetkvm"
            direct = "studio"
            [connections.fast]
            direct = "192.0.2.30"
            key = "{desk}"
            [connections.sharp]
            direct = "192.0.2.31"
            key = "{desk}"
        "#};
        let mut config = Config::for_test(&text, data.path())?;
        let pair =
            |config: &mut Config, name: &str, key, address: &str| -> eyre::Result<PairedComputer> {
                let paired = PairedComputer {
                    name: Name::new(name)?,
                    key,
                    addresses: vec![address.parse()?],
                };
                config.folder().save(paired.clone(), None)?;
                config.pairings_changed();
                Ok(paired)
            };
        // The connection that has its address, whole
        let studio = pair(
            &mut config,
            "studio",
            KeyPair::generate().public(),
            "studio",
        )?;
        let found = config.just_paired(&studio)?;
        expect_that!(found.connection(), some(eq("rack")));
        let route = found.route;
        expect_that!(route.main, eq(&jetkvm("jetkvm")?));
        // Itself, where no connection has it
        let couch = pair(
            &mut config,
            "couch",
            KeyPair::generate().public(),
            "192.0.2.32",
        )?;
        let Target { route, place, .. } = config.just_paired(&couch)?;
        expect_that!(place.connection, none());
        expect_that!(route.name, eq("couch"));
        // Neither of two connections that have its key
        let both = pair(&mut config, "desk", desk, "192.0.2.30")?;
        let both = config.just_paired(&both);
        let names = all![contains_substring("`fast`"), contains_substring("`sharp`")];
        expect_that!(both.map_err(|err| err.to_string()).err(), some(names));
        // Nothing where another viewer has forgotten it meanwhile
        config.folder().forget(&couch.key)?;
        config.pairings_changed();
        let gone = config.just_paired(&couch).map_err(|err| err.to_string());
        expect_that!(gone, err(contains_substring("not paired any more")));
        Ok(())
    }

    /// What a text has to stand for.
    #[derive(Debug)]
    struct Means {
        name: &'static str,
        /// The connection whose settings count.
        connection: Option<&'static str>,
        main: Goal,
        direct: Option<Goal>,
    }

    /// However a text names a machine of the list, it stands for that machine with its settings, and for
    /// nothing where it could be two.
    #[gtest]
    fn a_text_stands_for_one_machine() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let key = || KeyPair::generate().public();
        let (studio, desk, laptop, couch, tower) = (key(), key(), key(), key(), key());
        let text = formatdoc! {r#"
            [connections.rack]
            address = "jetkvm"
            direct = "studio"
            cipher = "aes256-gcm"
            [connections.work]
            direct = "work.example.ts.net"
            key = "{desk}"
            cipher = "aes256-gcm"
            [connections.attic]
            direct = "laptop"
            [connections.den]
            address = "box"
            [connections.hall]
            address = "192.0.2.60"
            direct = "box"
            [connections.fast]
            address = "192.0.2.61"
            [connections.sharp]
            address = "http://192.0.2.61/"
            [connections.closet]
            address = "192.0.2.62:8080"
        "#};
        let mut config = Config::for_test(&text, data.path())?;
        for (name, key, address) in [
            // The computer of `rack`, which has its address
            ("studio", studio, "studio"),
            // The computer of `work`, which has its key
            ("desk", desk, "192.0.2.30"),
            // No connection has these, and the first is called like the address of `attic`.
            ("laptop", laptop, "192.0.2.31"),
            ("couch", couch, "192.0.2.32"),
            ("sofa", key(), "192.0.2.40"),
            ("sofa", key(), "192.0.2.41"),
            // It had the address of the JetKVM `closet` once.
            ("tower", tower, "192.0.2.62:8080"),
        ] {
            let computer = PairedComputer {
                name: Name::new(name)?,
                key,
                addresses: vec![address.parse()?],
            };
            config.folder().save(computer, None)?;
        }
        config.folder().remember(&tower, &"192.0.2.63".parse()?)?;
        config.pairings_changed();

        let means = |name, connection, main| Means {
            name,
            connection,
            main,
            direct: None,
        };
        let at_studio = computer(&["studio"], Some(by_code(studio)))?;
        let at_work = |addresses: &[&str]| computer(addresses, Some(declared(desk)));
        let unknown = Goal {
            addresses: vec!["192.0.2.77".parse()?],
            whom: Whom::Anybody,
        };
        let found: [(&[&str], Means); 9] = [
            // The name of a connection, also with space around it, and the address of its JetKVM
            (
                &["rack", " rack\n", "jetkvm"],
                Means {
                    direct: Some(at_studio.clone()),
                    ..means("rack", Some("rack"), jetkvm("jetkvm")?)
                },
            ),
            // The computer beside a JetKVM, alone and with the settings of its connection
            (
                &["studio", "studio:8080"],
                means("rack", Some("rack"), at_studio.clone()),
            ),
            // A paired computer that a connection has, by its name and where the code paired it, which is
            // one more address of the connection
            (
                &["desk", "192.0.2.30"],
                means(
                    "work",
                    Some("work"),
                    at_work(&["work.example.ts.net", "192.0.2.30"])?,
                ),
            ),
            // Paired computers that no connection has, by their names and by their addresses
            (
                &["couch", "192.0.2.32"],
                means(
                    "couch",
                    None,
                    computer(&["192.0.2.32"], Some(by_code(couch)))?,
                ),
            ),
            (
                &["192.0.2.31"],
                means(
                    "laptop",
                    None,
                    computer(&["192.0.2.31"], Some(by_code(laptop)))?,
                ),
            ),
            // The name of a connection, whatever else its address is.
            // A name counts as it is written, so that address in capitals is not the other computer.
            (
                &["attic", "Laptop"],
                means("attic", Some("attic"), computer(&["laptop"], None)?),
            ),
            // A paired computer that had the address of a JetKVM once, which makes them no pair
            (
                &["tower", "192.0.2.63"],
                means(
                    "tower",
                    None,
                    computer(&["192.0.2.63", "192.0.2.62:8080"], Some(by_code(tower)))?,
                ),
            ),
            // The computer beside a JetKVM that has the host of another JetKVM, by its port
            (
                &["box:8080"],
                means("hall", Some("hall"), computer(&["box"], None)?),
            ),
            // An address that nothing knows
            (&["192.0.2.77"], means("192.0.2.77", None, unknown)),
        ];
        for (texts, means) in &found {
            for text in *texts {
                let found = config.find(text)?;
                expect_that!(found.connection(), eq(means.connection), "{text}");
                let Target {
                    route, settings, ..
                } = found;
                expect_that!(route.name, eq(means.name), "{text}");
                expect_that!(route.main, eq(&means.main), "{text}");
                expect_that!(route.direct, eq(&means.direct), "{text}");
                let own = matches!(means.connection, Some("rack" | "work"));
                let cipher = own.then_some(Cipher::Aes256Gcm);
                expect_that!(settings.cipher, eq(cipher), "{text}");
            }
        }

        let refused: [(&str, &[&str]); 7] = [
            // Two connections to one JetKVM, and a JetKVM where a computer was paired
            ("192.0.2.61", &["is ambiguous", "`fast`", "`sharp`"]),
            ("192.0.2.62:8080", &["`closet`", "`tower`"]),
            // The address of a connection that another computer is called by
            ("laptop", &["`attic`", "`192.0.2.31`"]),
            // The host of a JetKVM and of the computer of another connection
            ("box", &["`den`", "`hall`"]),
            // Two computers that call themselves the same
            ("sofa", &["`192.0.2.40`", "`192.0.2.41`"]),
            // Neither a name nor an address
            ("no address", &["is no connection in the settings"]),
            (" ", &["is no connection in the settings"]),
        ];
        for (text, parts) in refused {
            let refused = config.find(text).map_err(|err| err.to_string());
            for part in parts {
                expect_that!(refused, err(contains_substring(*part)), "{text}");
            }
        }
        Ok(())
    }

    /// A mistake is refused with its line and key, never ignored.
    #[gtest]
    fn a_mistake_names_its_line() {
        for (text, line, reason) in [
            (
                r#"scaling = "sharp""#,
                1,
                "expected one of `bilinear`, `area`, `bicubic`, `lanczos`",
            ),
            (
                r#"cipher = "aes""#,
                1,
                "expected one of `aes128-cm`, `aes128-gcm`, `aes256-gcm`",
            ),
            (r#"audio = "off""#, 1, "expected a boolean"),
            (
                r#"mqtt-broker = "nas:99999""#,
                1,
                "99999 is not a valid port",
            ),
            (
                indoc! {r#"
                    [connections.office]
                    address = "jetkvm.local"
                    key = "pair_AAAA"
                "#},
                3,
                "not a public key",
            ),
            (
                indoc! {r#"
                    [tvs."Living Room"]
                    sound-lag = 800
                "#},
                2,
                "expected a number of milliseconds from -500 to 500",
            ),
            (
                indoc! {"
                    [connections.office]
                    direct = []
                "},
                2,
                "the list has no address",
            ),
            (
                indoc! {"
                    [connections.office]
                    direct = 8080
                "},
                2,
                "expected an address or a list of them",
            ),
            (
                indoc! {r#"
                    [connections]
                    office = { address = "jetkvm.local", audio = 1 }
                "#},
                2,
                "expected a boolean",
            ),
            (
                indoc! {r#"
                    [connections.office]
                    address = "https://jetkvm.local"
                "#},
                2,
                "leave out https://",
            ),
            (
                indoc! {r#"
                    [connections.office]
                    address = "jetkvm.local"
                    direct = "https://office.local"
                "#},
                3,
                "leave out https://",
            ),
        ] {
            expect_that!(
                Contents::parse(text).map_err(|err| err.to_string()),
                err(all![
                    contains_substring(format!("at line {line},")),
                    contains_substring(reason)
                ]),
                "{text}"
            );
        }
    }

    /// A file for a newer version still works in this one, which names what it ignores.
    #[gtest]
    fn a_key_of_a_newer_version_is_ignored() -> googletest::Result<()> {
        let contents = Contents::parse(indoc! {r#"
            scaling = "area"
            hologram = true

            [connections.office]
            address = "jetkvm.local"
            audio = false
            smell = { strength = 3 }

            [someday]
            maybe = 1
        "#})?;
        expect_that!(contents.settings.scaling, some(eq(Scaling::Area)));
        let office = contents.connections.get("office").or_fail()?;
        expect_that!(office.settings.audio, some(eq(false)));
        expect_that!(
            contents.unknown,
            unordered_elements_are![
                eq("hologram"),
                eq("someday"),
                eq("connections.office.smell")
            ]
        );
        Ok(())
    }

    /// A TV has what the file says of its name, which can have anything in it, and nothing of its own
    /// otherwise.
    #[gtest]
    fn a_tv_has_the_sound_lag_of_its_name() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let text = indoc! {r#"
            scaling = "area"

            [tvs."[LG] webOS TV"]
            sound-lag = 370

            [tvs.Kitchen]
            sound-lag = -40
            smell = 3
        "#};
        let config = Config::for_test(text, data.path())?;
        let lag = |name| config.sound_lag(name);
        expect_that!(lag("[LG] webOS TV"), eq(SoundLag::from_millis(370)?));
        expect_that!(lag("Kitchen"), eq(SoundLag::from_millis(-40)?));
        expect_that!(lag("Bedroom"), eq(SoundLag::default()));
        expect_that!(
            config.contents.unknown,
            elements_are![eq(r#"tvs."Kitchen".smell"#)]
        );
        Ok(())
    }

    /// The lines that the test shows say the same once they are in the file, whatever the TV is called.
    #[gtest]
    fn the_lines_of_the_test_are_read_back() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let lag = SoundLag::from_millis(-120)?;
        for name in ["[LG] webOS TV", r#"Ann's "big" \ TV"#, "Küche"] {
            let config = Config::for_test(&sound_lag_lines(name, lag), data.path())?;
            expect_that!(config.sound_lag(name), eq(lag), "{name}");
        }
        Ok(())
    }

    /// The sound lag of a TV is saved for every connection, in the table of the TV if there is one, and the rest of
    /// the file stays as it is.
    #[gtest]
    fn the_sound_lag_of_a_tv_is_saved() -> eyre::Result<()> {
        let before = indoc! {r#"
            scaling = "area" # mine

            # As filmed
            [tvs."[LG] webOS TV"]
            sound-lag = 370 # ms

            [connections.office]
            direct = "office"
        "#};
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("config.toml");
        std::fs::write(&path, before)?;
        let place = Place {
            path: path.clone(),
            connection: None,
        };
        let save = |tv: &str, millis| -> eyre::Result<String> {
            let edits = Edits {
                sound_lags: BTreeMap::from([(tv.into(), SoundLag::from_millis(millis)?)]),
                ..Edits::default()
            };
            place.write(&edits)?;
            Ok(std::fs::read_to_string(&path)?)
        };
        expect_that!(
            save("[LG] webOS TV", 390)?,
            eq(before.replace("370 # ms", "390 # ms").as_str())
        );
        let after = save("Kitchen", -40)?;
        expect_that!(
            after,
            contains_substring(indoc! {"
                [tvs.Kitchen]
                sound-lag = -40
            "})
        );
        let config = Config::for_test(&after, directory.path())?;
        expect_that!(
            config.sound_lag("[LG] webOS TV"),
            eq(SoundLag::from_millis(390)?)
        );
        Ok(())
    }

    /// A mistake about a connection as a whole names the connection.
    #[gtest]
    fn a_mistake_names_its_connection() {
        let key = KeyPair::generate().public();
        let without_computer = format!(r#"{{ address = "jetkvm.local", key = "{key}" }}"#);
        for (connection, reason) in [
            (r#""jetkvm.local""#, "is not a table"),
            ("{ audio = true }", "it has neither `address`"),
            (
                without_computer.as_str(),
                "whose address `direct` is missing",
            ),
            (
                r#"{ direct = "office", password-file = "jetkvm" }"#,
                "whose `address` is missing",
            ),
        ] {
            let text = formatdoc! {"
                [connections]
                office = {connection}
            "};
            expect_that!(
                Contents::parse(&text).map_err(|err| err.to_string()),
                err(all![
                    contains_substring(reason),
                    contains_substring("connections.office")
                ])
            );
        }
    }

    /// What the user changes for one computer is there when they come back to it, another one that shares the
    /// changed settings has them too, and what the command line says still counts first.
    #[gtest]
    fn a_change_counts_for_the_next_computer() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("config.toml");
        std::fs::write(&path, FILE)?;
        let command_line = Settings {
            cipher: Some(Cipher::Aes256Gcm),
            ..Settings::default()
        };
        let data = Unlocked::for_test(folder.path());
        let config = Config::read(Some(path.clone()), data, command_line)?;
        let [office, typed] = ["office", "192.0.2.77"].map(|name| config.find(name));
        let (office, typed) = (office?, typed?);
        let scaled = |scaling| Settings {
            scaling: Some(scaling),
            ..Settings::default()
        };
        office.place.save(&scaled(Scaling::Lanczos), None)?;
        typed.place.save(&scaled(Scaling::Bilinear), None)?;

        let now = config.read_again()?;
        let homelab = now.find("homelab")?;
        for (target, scaling) in [
            (&office, Scaling::Lanczos),
            (&typed, Scaling::Bilinear),
            (&homelab, Scaling::Bilinear),
        ] {
            let Settings {
                scaling: scaled,
                cipher,
                ..
            } = now.renew(target).ok_or_eyre("it is gone")?.settings;
            expect_that!(scaled, some(eq(scaling)));
            expect_that!(cipher, some(eq(Cipher::Aes256Gcm)));
        }

        // A broken file cannot confirm a choice from an earlier reading.
        std::fs::write(&path, "[")?;
        expect_that!(now.read_again().is_err(), eq(true));
        Ok(())
    }

    /// The theme follows the connection across a switch, including one that turns the bars off.
    #[gtest]
    fn full_screen_bars_follow_the_computer() -> eyre::Result<()> {
        use crate::bars::Theme;
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("config.toml");
        std::fs::write(
            &path,
            formatdoc! {r#"
            full-screen-bars = "path"
            {FILE}
        "#},
        )?;
        let config = Config::read(
            Some(path),
            Unlocked::for_test(folder.path()),
            Settings::default(),
        )?;
        let office = config.find("office")?;
        expect_that!(office.settings.full_screen_bars, some(eq(Theme::Path)));
        office.place.save(
            &Settings {
                full_screen_bars: Some(Theme::Off),
                ..Settings::default()
            },
            None,
        )?;
        let now = config.read_again()?;
        expect_that!(
            now.find("office")?.settings.full_screen_bars,
            some(eq(Theme::Off))
        );
        expect_that!(
            now.find("homelab")?.settings.full_screen_bars,
            some(eq(Theme::Path))
        );
        Ok(())
    }

    #[gtest]
    fn menu_bar_icon_can_be_saved_for_one_connection() -> eyre::Result<()> {
        expect_that!(Settings::default().show_menu_bar_icon(), eq(true));
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("config.toml");
        std::fs::write(&path, format!("menu-bar-icon = false\n{FILE}"))?;
        let config = Config::read(
            Some(path),
            Unlocked::for_test(folder.path()),
            Settings::default(),
        )?;
        let target = config.find("office")?;
        expect_that!(target.settings.show_menu_bar_icon(), eq(false));
        target.place.save(
            &Settings {
                menu_bar_icon: Some(true),
                ..Settings::default()
            },
            None,
        )?;
        let saved = config.read_again()?;
        expect_that!(
            saved.find("office")?.settings.show_menu_bar_icon(),
            eq(true)
        );
        expect_that!(
            saved.find("homelab")?.settings.show_menu_bar_icon(),
            eq(false)
        );
        Ok(())
    }

    /// A choice is the machine that the user saw, so one whose name leads elsewhere by then is gone, and
    /// nothing is written into its place.
    #[gtest]
    fn a_choice_never_leads_to_another_machine() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("config.toml");
        let [old, new] = [(); 2].map(|()| KeyPair::generate().public());
        let text = |jetkvm: &str, direct: &str, key: PublicKey| {
            formatdoc! {r#"
                [connections.office]
                address = "{jetkvm}"
                direct = "{direct}"
                key = "{key}"
                scaling = "area"
            "#}
        };
        std::fs::write(&path, text("192.0.2.50", "office", old))?;
        let data = Unlocked::for_test(folder.path());
        let config = Config::read(Some(path.clone()), data, Settings::default())?;
        let config = Arc::new(config);
        // By its name, and by the address of its computer alone
        let [whole, alone] = ["office", "office:8080"].map(|name| config.find(name));
        let (whole, alone) = (whole?, alone?);
        expect_that!(alone.route.direct, none());

        // The same machines, wherever the computer is now
        std::fs::write(
            &path,
            text("192.0.2.50", "studio", old).replace("area", "lanczos"),
        )?;
        let now = config.read_again()?;
        for target in [&whole, &alone] {
            let renewed = now.renew(target).ok_or_eyre("it is gone")?;
            expect_that!(renewed.settings.scaling, some(eq(Scaling::Lanczos)));
            expect_that!(renewed.route.main.whom, eq(&target.route.main.whom));
            let addresses = &renewed.route.to_computer().addresses;
            expect_that!(addresses.len(), eq(2), "{addresses:?}");
            expect_that!(renewed.connection(), some(eq("office")));
        }

        // Another JetKVM, another computer, and none
        for text in [
            text("192.0.2.51", "office", old),
            text("192.0.2.50", "office", new),
            String::new(),
        ] {
            std::fs::write(&path, &text)?;
            let now = config.read_again()?;
            for target in [&whole, &alone] {
                expect_that!(now.renew(target).is_none(), eq(true), "{text}");
                let saved = target.place.save(&target.settings, None);
                expect_that!(saved.is_err(), eq(true), "{text}");
            }
            expect_that!(std::fs::read_to_string(&path)?, eq(&text));
        }
        Ok(())
    }

    #[gtest]
    fn a_setting_changed_at_proof_belongs_to_the_saved_computer() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("config.toml");
        let key = KeyPair::generate().public();
        let text = formatdoc! {r#"
            [connections.desk]
            direct = "192.0.2.1"
            key = "{key}"
            side-window = false
        "#};
        std::fs::write(&path, text)?;
        let data = Unlocked::for_test(folder.path());
        let config = Config::read(Some(path), data, Settings::default())?;
        let mut target = config.find("192.0.2.2")?;
        expect_that!(target.settings.open_at_launch(), eq(true));
        config.proved(&mut target, key);
        expect_that!(target.settings.open_at_launch(), eq(false));
        target.place.save(
            &Settings {
                scaling: Some(Scaling::Area),
                ..Settings::default()
            },
            None,
        )?;

        let now = config.read_again()?;
        expect_that!(now.find("desk")?.settings.scaling, some(eq(Scaling::Area)));
        expect_that!(now.contents.settings.scaling, none());
        Ok(())
    }

    #[gtest]
    fn a_proven_key_keeps_the_chosen_connection() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let text = indoc! {r#"
            [connections.local]
            direct = "192.0.2.1"
            [connections.remote]
            direct = "192.0.2.2"
            scaling = "area"
        "#};
        let mut config = Config::for_test(text, folder.path())?;
        let key = KeyPair::generate().public();
        config.folder().save(
            PairedComputer {
                name: Name::new("desk")?,
                key,
                addresses: vec!["192.0.2.1".parse()?],
            },
            None,
        )?;
        config.pairings_changed();

        // Only the local connection knows the key when the computer answers at the other address.
        let mut target = config.find("remote")?;
        let place = target.place.clone();
        config.proved(&mut target, key);
        expect_that!(target.place, eq(&place));
        expect_that!(
            target.route.to_computer().whom.key(),
            some(eq(&by_code(key)))
        );

        config.folder().remember(&key, &"192.0.2.2".parse()?)?;
        config.pairings_changed();
        let refreshed = config.renew(&target).ok_or_eyre("missing connection")?;
        expect_that!(refreshed.place, eq(&place));
        expect_that!(refreshed.settings.scaling, some(eq(Scaling::Area)));
        Ok(())
    }

    #[gtest]
    fn leaving_at_proof_never_preserves_a_forgotten_key() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let mut config = Config::for_test("", folder.path())?;
        let key = KeyPair::generate().public();
        let mut typed = config.find("192.0.2.2")?;
        config.folder().save(
            PairedComputer {
                name: Name::new("desk")?,
                key,
                addresses: vec!["192.0.2.1".parse()?],
            },
            None,
        )?;
        // A new pairing can first appear in the reading on departure.
        let mut paired = typed.clone();
        config.proved(&mut paired, key);
        config.pairings_changed();
        let saved = config.renew(&paired).ok_or_eyre("missing pairing")?;
        expect_that!(saved.identity, eq(&Identity::Paired(key)));

        // A pairing already in memory takes effect before the viewer reads again.
        config.proved(&mut typed, key);
        expect_that!(typed.identity, eq(&saved.identity));
        config.folder().forget(&key)?;
        config.pairings_changed();
        for left in [typed, paired] {
            expect_that!(config.renew(&left).is_none(), eq(true));
        }
        Ok(())
    }

    /// A computer that proves a key is the entry with that key from then on, with its settings and their place,
    /// and by the way that the user chose.
    #[gtest]
    fn a_proven_key_finds_its_entry() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let [office, desk, stranger] = [(); 3].map(|()| KeyPair::generate().public());
        let text = formatdoc! {r#"
            [connections.copy]
            direct = "office"
            key = "{office}"
            [connections.office]
            address = "192.0.2.50"
            direct = "office"
            key = "{office}"
            scaling = "area"
        "#};
        let mut config = Config::for_test(&text, folder.path())?;
        config.folder().save(
            PairedComputer {
                name: Name::new("desk")?,
                key: desk,
                addresses: vec!["192.0.2.60".parse()?],
            },
            None,
        )?;
        config.pairings_changed();

        // At an address that nothing knows, it is reached there and without the JetKVM.
        let typed = config.find("192.0.2.77")?;
        let known = config.recognize(&typed, &desk).ok_or_eyre("not known")?;
        expect_that!(known.identity, eq(&Identity::Paired(desk)));
        let addresses = known.route.main.addresses.iter().map(ToString::to_string);
        let addresses: Vec<_> = addresses.collect();
        expect_that!(addresses, contains(eq("192.0.2.77")));
        expect_that!(addresses, contains(eq("192.0.2.60")));
        let known = config.recognize(&typed, &office).ok_or_eyre("not known")?;
        expect_that!(known.connection(), some(eq("copy")));
        expect_that!(config.recognize(&typed, &stranger).is_none(), eq(true));

        // The entry that the user started stays, also where another one has the same computer.
        let started = config.find("192.0.2.50")?;
        let known = config
            .recognize(&started, &office)
            .ok_or_eyre("not known")?;
        expect_that!(known.connection(), some(eq("office")));
        expect_that!(known.settings.scaling, some(eq(Scaling::Area)));
        expect_that!(known.route.direct.is_some(), eq(true));

        // The address of a JetKVM given beside it stays, also when the list is read again.
        let beside = config.beside(config.find("192.0.2.78")?, "192.0.2.60".parse()?)?;
        expect_that!(beside.identity, eq(&Identity::Paired(desk)));
        let now = config.renew(&beside).ok_or_eyre("it is gone")?;
        for target in [&beside, &now] {
            expect_that!(target.route.main.whom, eq(&Whom::JetKvm));
            expect_that!(target.route.main.is_at(&"192.0.2.78".parse()?), eq(true));
            expect_that!(target.route.direct.is_some(), eq(true));
        }
        Ok(())
    }

    /// A file with the line ends of Windows keeps them, within a text of several lines too.
    #[gtest]
    fn saving_keeps_the_line_ends() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("config.toml");
        let before = indoc! {"
            mqtt-broker = '''
            nas'''
        "};
        std::fs::write(&path, before.replace('\n', "\r\n"))?;
        Place {
            path: path.clone(),
            connection: None,
        }
        .save(
            &Settings {
                audio: Some(false),
                ..Settings::default()
            },
            None,
        )?;
        let after = format!("{before}audio = false\n");
        expect_that!(
            std::fs::read_to_string(&path)?,
            eq(&after.replace('\n', "\r\n"))
        );
        Ok(())
    }

    /// An address with more than a bare host always means that address, whatever a file from
    /// someone else says.
    #[gtest]
    fn a_name_has_nothing_only_an_address_has() {
        for name in ["192.168.1.50", "jetkvm.local", "::1", "jetkvm/"] {
            let text = formatdoc! {r#"
                [connections."{name}"]
                address = "other"
            "#};
            expect_that!(
                Contents::parse(&text).map_err(|err| err.to_string()),
                err(contains_substring("has more than letters"))
            );
        }
    }

    /// A saved change replaces one value where it belongs, and everything else in the file, as
    /// it is by then, stays as the user wrote it.
    #[gtest]
    fn saving_changes_only_what_was_changed() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("config.toml");
        std::fs::write(&path, FILE)?;
        let data = Unlocked::for_test(folder.path());
        let config = Config::read(Some(path.clone()), data, Settings::default())?;
        // An address that nothing knows has no connection.
        let save = |connection: Option<&str>, change| {
            let target = config.find(connection.unwrap_or("192.0.2.77"))?;
            target.place.save(&change, None)
        };

        save(
            None,
            Settings {
                scaling: Some(Scaling::Lanczos),
                ..Settings::default()
            },
        )?;
        save(
            Some("office"),
            Settings {
                always_on_top: Some(false),
                ..Settings::default()
            },
        )?;
        save(
            Some("homelab"),
            Settings {
                audio: Some(true),
                ..Settings::default()
            },
        )?;
        expect_that!(
            std::fs::read_to_string(&path)?,
            eq(indoc! {r#"
                # Mine
                scaling = "lanczos"  # sharp enough
                always-on-top = true

                [connections.office]
                address = "192.168.1.50"
                direct = "office.example.ts.net"
                scaling = "area"
                always-on-top = false

                [connections]
                homelab = { address = "homelab.local:8080", audio = true }
            "#})
        );

        // A connection the user removed meanwhile does not come back without its address.
        std::fs::write(&path, "audio = true\n")?;
        let removed = save(
            Some("office"),
            Settings {
                audio: Some(false),
                ..Settings::default()
            },
        );
        expect_that!(removed.is_err(), eq(true));
        expect_that!(std::fs::read_to_string(&path)?, eq("audio = true\n"));
        Ok(())
    }

    #[gtest]
    fn clearing_the_broker_keeps_the_comments_in_place() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("config.toml");
        let before = indoc! {r#"
            # Shared settings
            mqtt-broker = "shared.example"  # Default for every connection

            [connections.desk]
            address = "device.example" # Device
            # Readings
            mqtt-broker = "desk.example" # Local override
            # End

            [connections.other]
            # Readings
            mqtt-broker = "other.example"
            # Device
            address = "other.example"

            [connections]
            spare = {
                address = "spare.example",
                # Spare
                mqtt-broker = "shared.example"
            }
        "#};
        std::fs::write(&path, before)?;
        let config = Config::read(
            Some(path.clone()),
            Unlocked::for_test(folder.path()),
            Settings::default(),
        )?;
        let clear = Settings {
            mqtt_broker: Some(String::new()),
            ..Settings::default()
        };
        for name in ["192.0.2.77", "desk", "other", "spare"] {
            config.find(name)?.place.save(&clear, None)?;
        }
        let after = indoc! {r#"
            # Shared settings
            # Default for every connection

            [connections.desk]
            address = "device.example" # Device
            # Readings
            # Local override
            # End

            [connections.other]
            # Readings
            # Device
            address = "other.example"

            [connections]
            spare = {
                address = "spare.example"
                # Spare
            }
        "#};
        expect_that!(std::fs::read_to_string(path)?, eq(after));
        Ok(())
    }

    #[gtest]
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn later_saves_follow_only_an_address_the_viewer_wrote() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("config.toml");
        let text = indoc! {r#"
            mqtt-broker = "shared.example"

            [connections.desk]
            address = "first.example" # keep this
            direct = ["one.example", "two.example"]
            mqtt-broker = "other.example"
        "#};
        std::fs::write(&path, text)?;
        let data = Unlocked::for_test(folder.path());
        let config = Config::read(Some(path.clone()), data, Settings::default())?;
        let target = config.find("desk")?;
        expect_that!(target.saved_address().is_some(), eq(true));
        for name in ["one.example", "unknown.example"] {
            expect_that!(config.find(name)?.saved_address(), none());
        }

        let writer = Writer::new(&tokio::runtime::Handle::current());
        let (events, mut told) = mpsc::unbounded_channel();
        let window = WindowProxy::new(move |event| events.send(event).map_err(|_| WindowGone));
        let save = |edits| {
            writer
                .save(&target.place, edits, &window)
                .map_err(eyre::Report::msg)
        };
        save(Edits {
            address: Some("second.example".parse::<DeviceAddress>()?.of_jetkvm()),
            ..Edits::default()
        })?;
        save(Edits {
            settings: Settings {
                software_decoding: Some(true),
                side_window: Some(false),
                mqtt_broker: Some(String::new()),
                ..Settings::default()
            },
            ..Edits::default()
        })?;
        writer.settled().await;
        for _ in 0..2 {
            expect_that!(
                told.try_recv(),
                ok(matches_pattern!(UserEvent::SettingsSaved(ok(eq(&())))))
            );
        }
        let saved = std::fs::read_to_string(&path)?;
        expect_that!(
            saved,
            contains_substring(r#"address = "second.example" # keep this"#)
        );
        let next = config.read_again()?.find("desk")?;
        expect_that!(next.route.address(), eq("second.example"));
        expect_that!(
            next.settings.mqtt_broker,
            eq(&config.inherited_broker(&target))
        );
        expect_that!(next.settings.software_decoding, some(eq(true)));
        expect_that!(next.settings.side_window, some(eq(false)));
        expect_that!(next.route.direct, eq(&target.route.direct));

        // Even a return to the original address is somebody else's edit.
        std::fs::write(&path, text)?;
        save(Edits {
            address: Some("third.example".parse::<DeviceAddress>()?.of_jetkvm()),
            ..Edits::default()
        })?;
        writer.settled().await;
        expect_that!(
            told.try_recv(),
            ok(matches_pattern!(UserEvent::SettingsSaved(err(anything()))))
        );
        expect_that!(std::fs::read_to_string(path)?, eq(text));
        Ok(())
    }

    /// A file the user made read-only stays as it is, although its folder takes another in its place.
    #[gtest]
    fn a_read_only_file_stays_as_it_is() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("config.toml");
        std::fs::write(&path, "audio = true\n")?;
        let mut permissions = path.metadata()?.permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&path, permissions)?;
        let place = Place {
            path: path.clone(),
            connection: None,
        };
        let saved = place.save(
            &Settings {
                audio: Some(false),
                ..Settings::default()
            },
            None,
        );
        expect_that!(saved.is_err(), eq(true));
        expect_that!(std::fs::read_to_string(&path)?, eq("audio = true\n"));
        Ok(())
    }

    /// A link to a file that is missing right now, as while its drive is away, stays a link.
    #[cfg(unix)]
    #[gtest]
    fn a_link_to_a_missing_file_stays() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("config.toml");
        let elsewhere = folder.path().join("drive/config.toml");
        std::os::unix::fs::symlink(&elsewhere, &path)?;
        let place = Place {
            path: path.clone(),
            connection: None,
        };
        let saved = place.save(
            &Settings {
                audio: Some(false),
                ..Settings::default()
            },
            None,
        );
        expect_that!(saved.is_err(), eq(true));
        expect_that!(std::fs::read_link(&path)?, eq(&elsewhere));
        Ok(())
    }

    /// The window learns where and why a change is not saved, and the next change saves both.
    #[gtest]
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn the_next_change_saves_what_was_missing() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("config.toml");
        std::fs::write(&path, "scaling = \n")?;
        let place = Place {
            path: path.clone(),
            connection: None,
        };
        let writer = Writer::new(&tokio::runtime::Handle::current());
        let (events, mut told) = mpsc::unbounded_channel();
        let window = WindowProxy::new(move |event| events.send(event).map_err(|_| WindowGone));
        let save = |settings| {
            let edits = Edits {
                settings,
                ..Edits::default()
            };
            writer
                .save(&place, edits, &window)
                .map_err(eyre::Report::msg)
        };

        save(Settings {
            audio: Some(false),
            ..Settings::default()
        })?;
        let problem = format!("{}: the file has a mistake", path.display());
        expect_that!(
            told.recv().await,
            some(matches_pattern!(UserEvent::SettingsSaved(err(eq(
                &problem
            )))))
        );
        std::fs::write(&path, "")?;
        save(Settings {
            always_on_top: Some(true),
            ..Settings::default()
        })?;
        expect_that!(
            told.recv().await,
            some(matches_pattern!(UserEvent::SettingsSaved(ok(eq(&())))))
        );
        expect_that!(
            std::fs::read_to_string(&path)?,
            eq("audio = false\nalways-on-top = true\n")
        );
        Ok(())
    }

    /// Recognizing a connection changes where the next write goes, without forgiving an earlier failure.
    #[gtest]
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn one_writer_keeps_changes_in_order_and_failures_with_their_place() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("config.toml");
        std::fs::write(&path, FILE)?;
        let config = Config::read(
            Some(path.clone()),
            Unlocked::for_test(folder.path()),
            Settings::default(),
        )?;
        let place = config.find("office")?.place;
        let global = Place {
            path: path.clone(),
            connection: None,
        };
        let writer = Writer::new(&tokio::runtime::Handle::current());
        let (events, mut told) = mpsc::unbounded_channel();
        let first = WindowProxy::new(move |event| events.send(event).map_err(|_| WindowGone));
        let next = WindowProxy::new(|_| Ok(()));
        let audio = |place, enabled, window| {
            let edits = Edits {
                settings: Settings {
                    audio: Some(enabled),
                    ..Settings::default()
                },
                ..Edits::default()
            };
            writer.save(place, edits, window).map_err(eyre::Report::msg)
        };

        // This connection has disappeared, but the file can still take a global change.
        std::fs::write(&path, "")?;
        audio(&place, false, &first)?;
        audio(&global, true, &first)?;
        // A later viewer writes without waiting for either reply.
        audio(&global, false, &next)?;
        writer.settled().await;
        for _ in 0..2 {
            expect_that!(
                told.try_recv(),
                ok(matches_pattern!(UserEvent::SettingsSaved(err(anything()))))
            );
        }
        expect_that!(std::fs::read_to_string(path)?, eq("audio = false\n"));
        Ok(())
    }

    /// Closing the viewer drains the queue and keeps the last display in its own file.
    #[gtest]
    #[tokio::test]
    async fn the_last_display_choice_is_saved_on_exit() -> googletest::Result<()> {
        let data = tempfile::tempdir()?;
        let keyring = Keyring::for_test(data.path(), Vec::new());
        let computer = KeyPair::generate().public();
        let path = data.path().join("config.toml");
        let writer = Writer::new(&tokio::runtime::Handle::current());
        let display = |id: &str| ChosenDisplay {
            id: id.into(),
            name: id.into(),
        };
        for id in ["first", "second"] {
            writer.save_display(&keyring, computer, display(id));
        }
        writer.settled().await;
        expect_that!(
            keyring.display_of(computer).await.or_fail()?,
            some(eq(&display("second")))
        );
        expect_that!(path.exists(), eq(false));
        Ok(())
    }

    /// The first change creates the file and its folder.
    #[gtest]
    fn saving_creates_the_file() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("jetkvm-desktop/config.toml");
        let place = Place {
            path: path.clone(),
            connection: None,
        };
        place.save(
            &Settings {
                audio: Some(false),
                ..Settings::default()
            },
            None,
        )?;
        expect_that!(std::fs::read_to_string(&path)?, eq("audio = false\n"));
        Ok(())
    }

    /// `[video.direct]` inherits value by value, rejects invalid values, and preserves comments.
    #[gtest]
    fn direct_video_settings_inherit_validate_and_save() -> eyre::Result<()> {
        use jetkvm_desktop_client::video::Bitrate;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.toml");
        let text = indoc! {r#"
            [video.direct]
            resolution = "3840x2160" # global
            bitrate = 100
            [connections.office]
            direct = "office.example"
            # office video
            [connections.office.video.direct]
            frame-rate = 120 # fast
        "#};
        std::fs::write(&path, text)?;
        let data = Unlocked::for_test(dir.path());
        let cfg = Config::read(Some(path.clone()), data, Settings::default())?;
        let office = cfg.find("office")?;
        let r = |width, height| Some(Resolution { width, height });
        let got = cfg.video_choices(&office).direct();
        assert_eq!(got.resolution, r(3840, 2160));
        let bitrate = Some(Bitrate::from_kbps(100_000));
        assert_eq!((got.frame_rate, got.bitrate), (Some(120), bitrate));
        let bad = [
            r#"resolution = "4K""#,
            "frame-rate = 0",
            "bitrate = 0",
            "x = 1",
        ];
        assert!(
            bad.iter()
                .all(|b| Contents::parse(&format!("video.direct.{b}")).is_err())
        );
        let mut edits = Edits::default();
        edits
            .video
            .insert((Way::Direct, "resolution"), Some("1920x1080".into()));
        edits.video.insert((Way::Direct, "frame-rate"), None);
        office.place.write(&edits)?;
        let saved = std::fs::read_to_string(&path)?;
        assert!(saved.contains(r#"resolution = "3840x2160" # global"#) && saved.contains("# fast"));
        let reread = cfg.read_again()?;
        let got = reread.video_choices(&reread.find("office")?).direct();
        assert_eq!(got.resolution, r(1920, 1080));
        assert_eq!((got.frame_rate, got.bitrate), (None, bitrate));
        edits.video = [((Way::Direct, "resolution"), None)].into();
        office.place.write(&edits)?;
        let cleared = std::fs::read_to_string(&path)?;
        assert!(cleared.contains("# office video") && !cleared.contains("office.video.direct"));
        let reread = cfg.read_again()?;
        let after = reread.video_choices(&reread.find("office")?).direct();
        assert_eq!(after.resolution, r(3840, 2160));
        Ok(())
    }

    #[gtest]
    fn jetkvm_video_settings_inherit_and_save_each_rate() -> eyre::Result<()> {
        use jetkvm_desktop_client::video::Bitrate;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            indoc! {r#"
                [video.jetkvm]
                frame-rate = 60
                bitrate = 2.5
                [connections.office]
                address = "jetkvm"
                [connections.office.video.jetkvm]
                frame-rate = 30 # keep
                [connections.office.video.direct]
                frame-rate = 120
            "#},
        )?;
        let cfg = Config::read(
            Some(path.clone()),
            Unlocked::for_test(dir.path()),
            Settings::default(),
        )?;
        let office = cfg.find("office")?;
        assert_eq!(
            cfg.video_choices(&office).jetkvm(),
            Rates {
                frame_rate: Some(30),
                bitrate: Some(Bitrate::from_kbps(2500)),
            }
        );
        assert!(Contents::parse(r#"video.jetkvm.resolution = "1920x1080""#).is_err());
        let mut edits = Edits {
            video: [
                ((Way::JetKvm, "frame-rate"), Some(0_i64.into())),
                ((Way::JetKvm, "bitrate"), Some(5_i64.into())),
            ]
            .into(),
            ..Edits::default()
        };
        office.place.write(&edits)?;
        assert!(std::fs::read_to_string(&path)?.contains("# keep"));
        let saved = cfg.read_again()?.find("office")?.settings.video;
        assert_eq!(saved.rates.jetkvm.frame_rate, Some(0));
        assert_eq!(saved.rates.jetkvm.bitrate, Some(Bitrate::from_kbps(5000)));
        edits.video = [
            ((Way::JetKvm, "frame-rate"), None),
            ((Way::JetKvm, "bitrate"), Some(0_i64.into())),
        ]
        .into();
        office.place.write(&edits)?;
        let saved = cfg.read_again()?.find("office")?.settings.video;
        assert_eq!(saved.rates.jetkvm.frame_rate, Some(60));
        assert_eq!(saved.rates.jetkvm.bitrate, Some(Bitrate::from_kbps(0)));
        assert_eq!(saved.rates.direct.frame_rate, Some(120));
        Ok(())
    }
}
