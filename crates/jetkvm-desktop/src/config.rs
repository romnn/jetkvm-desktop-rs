//! The settings file, which the user writes in TOML: settings for every JetKVM, and for each
//! connection its address and the settings that differ there.
//!
//! The app saves there what the user changes in the side window, and leaves the rest of the file
//! as it is.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use etcetera::BaseStrategy as _;
use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::pairing::PublicKey;
use jetkvm_desktop_client::session::{Cipher, Destination, Expected};
use jetkvm_desktop_client::system_state::Broker;
use jetkvm_desktop_video::Scaling;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
use tokio::sync::mpsc;
use tokio::task::block_in_place;
use toml_edit::de::{Error, from_document};
use toml_edit::{Document, DocumentMut, Item, Table, TableLike};

use crate::pairing::{Folder, Keyring, KnownBy, KnownKey, PairedComputer};
use crate::password_file::PasswordFile;
use crate::{UserEvent, WindowProxy};

/// The file in the working directory.
const LOCAL_FILE: &str = "jetkvm-desktop.toml";

/// The user's own file, in the folder the system has for settings.
const OWN_FILE: &str = "jetkvm-desktop/config.toml";

/// The settings one source gives, or the one the user just changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Settings {
    /// How the video is scaled to the window.
    pub scaling: Option<Scaling>,
    /// Whether the target's audio is heard.
    pub audio: Option<bool>,
    /// Whether video is decoded only in software.
    pub software_decoding: Option<bool>,
    /// The SRTP cipher to ask the device for first.
    pub cipher: Option<Cipher>,
    /// The MQTT broker to read the device's own state from, as `host[:port]`.
    #[serde(deserialize_with = "broker")]
    pub mqtt_broker: Option<String>,
    /// Whether the side window stays above other windows.
    pub always_on_top: Option<bool>,
    /// Whether the side window opens with the viewer.
    pub side_window: Option<bool>,
    /// Whether TVs with Moonlight can play the stream.
    pub tv: Option<bool>,
    /// Whether the target gets a password that is copied here, too.
    pub share_clipboard_passwords: Option<bool>,
}

impl Settings {
    /// Fills what is not set here from `other`.
    pub fn or(self, other: Self) -> Self {
        Self {
            scaling: self.scaling.or(other.scaling),
            audio: self.audio.or(other.audio),
            software_decoding: self.software_decoding.or(other.software_decoding),
            cipher: self.cipher.or(other.cipher),
            mqtt_broker: self.mqtt_broker.or(other.mqtt_broker),
            always_on_top: self.always_on_top.or(other.always_on_top),
            side_window: self.side_window.or(other.side_window),
            tv: self.tv.or(other.tv),
            share_clipboard_passwords: self
                .share_clipboard_passwords
                .or(other.share_clipboard_passwords),
        }
    }
}

/// Reads the address of a broker, checked here so that a mistake shows its line.
fn broker<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    let address = String::deserialize(deserializer)?;
    Broker::named(&address, None).map_err(D::Error::custom)?;
    Ok(Some(address))
}

/// What the settings file says.
#[derive(Debug, Default)]
struct Contents {
    /// The settings for every JetKVM.
    settings: Settings,
    connections: BTreeMap<String, Connection>,
}

/// A connection in the settings file.
#[derive(Debug)]
struct Connection {
    leads_to: LeadsTo,
    /// What differs from the settings for every JetKVM.
    settings: Settings,
}

/// What a connection leads to.
#[derive(Debug)]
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
#[derive(Debug, Clone)]
struct Computer {
    /// Where it may be, of which there is at least one.
    addresses: Vec<DeviceAddress>,
    /// The key that it has to have.
    key: Option<PublicKey>,
}

impl Contents {
    fn open(path: &Path) -> eyre::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        Ok(Self::parse(&text)?)
    }

    fn parse(text: &str) -> Result<Self, Error> {
        Document::parse(text)
            .map_err(Error::from)
            .and_then(|document| Self::from_table(document.into_table(), text))
            .map_err(|mut err| {
                // With the text, the error shows the line it is about.
                err.set_input(Some(text));
                err
            })
    }

    /// Reads the table of the whole `text`.
    fn from_table(mut root: Table, text: &str) -> Result<Self, Error> {
        let mut connections = BTreeMap::new();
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
                let connection = table(&name, connection)
                    .and_then(Connection::from_table)
                    .map_err(|mut err| {
                        err.add_key(format!("connections.{name}"));
                        if !err.message().starts_with("unknown field") {
                            return err;
                        }
                        // The error itself names only the settings that count everywhere.
                        err.set_input(Some(text));
                        Error::custom(format!(
                            "{err}a connection also takes `address`, `password-file`, `direct` and `key`"
                        ))
                    })?;
                connections.insert(name, connection);
            }
        }
        Ok(Self {
            settings: from_document(DocumentMut::from(root))?,
            connections,
        })
    }
}

impl Connection {
    fn jetkvm(&self) -> Option<&DeviceAddress> {
        match &self.leads_to {
            LeadsTo::JetKvm { address, .. } => Some(address),
            LeadsTo::Computer(_) => None,
        }
    }

    fn computer(&self) -> Option<&Computer> {
        match &self.leads_to {
            LeadsTo::JetKvm { direct, .. } => direct.as_ref(),
            LeadsTo::Computer(computer) => Some(computer),
        }
    }

    /// Reads the addresses apart from the rest, so that [`Settings`] can refuse unknown keys.
    fn from_table(mut table: Table) -> Result<Self, Error> {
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
            settings: from_document(DocumentMut::from(table))?,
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
    /// Where this program keeps its own files.
    folder: Folder,
}

/// The device to connect to, and what the settings file says for it.
#[derive(Debug)]
pub struct Target {
    pub route: Route,
    pub settings: Settings,
    pub place: Place,
}

/// The ways to a device, and whom it has to be.
#[derive(Debug, Clone)]
pub struct Route {
    /// What the user calls it: the name of the connection or of the computer, or else the address.
    pub name: String,
    /// The one way to it, or its JetKVM.
    pub main: Destination,
    /// The file with the password of its JetKVM, which nothing else gets.
    pub password_file: Option<PasswordFile>,
    /// OS Services on it, beside its JetKVM.
    pub direct: Option<Destination>,
    /// The key that the computer has to have, once that is known.
    pub key: Option<KnownKey>,
    pub keyring: Keyring,
}

impl Route {
    /// Returns the way to OS Services at `direct`, beside the JetKVM at the address of this one.
    pub fn beside(self, direct: DeviceAddress) -> Self {
        let addresses = self.main.addresses.into_iter();
        Self {
            // Its name so far may be the address of the JetKVM, which is not what is paired.
            name: direct.to_string(),
            main: Destination {
                addresses: addresses.map(DeviceAddress::of_jetkvm).collect(),
                expected: Expected::JetKvm,
            },
            direct: Some(Destination {
                addresses: vec![direct.of_os_services()],
                expected: Expected::Computer(None),
            }),
            key: None,
            ..self
        }
    }

    /// Returns the way to OS Services, or the one way where nobody knows yet what is there.
    pub fn to_computer(&self) -> &Destination {
        self.direct.as_ref().unwrap_or(&self.main)
    }

    /// Adds an address where the computer may be too, after those it has.
    pub fn also_at(&mut self, address: DeviceAddress) {
        let Destination { addresses, .. } = self.direct.as_mut().unwrap_or(&mut self.main);
        if !addresses.contains(&address) {
            addresses.push(address);
        }
    }

    /// Returns the address that is shown for it.
    pub fn address(&self) -> String {
        let address = self.main.addresses.first();
        address.map_or_else(|| self.name.clone(), ToString::to_string)
    }
}

/// Where the settings of a [`Target`] are saved.
#[derive(Debug)]
pub struct Place {
    path: PathBuf,
    /// The connection in the file they belong to, or else they are for every JetKVM.
    connection: Option<String>,
}

/// A machine that this viewer knows, from the settings or from pairing.
#[derive(Debug, Clone)]
pub struct Known {
    pub name: String,
    /// Where its JetKVM is.
    pub jetkvm: Option<DeviceAddress>,
    /// Where it runs OS Services itself.
    pub computer: Vec<DeviceAddress>,
    /// The key of the computer, once that is known.
    pub key: Option<KnownKey>,
}

impl Known {
    /// Returns every address where it may answer.
    pub fn addresses(&self) -> impl Iterator<Item = &DeviceAddress> {
        self.jetkvm.iter().chain(&self.computer)
    }
}

impl Config {
    /// Reads the file `named`, or else the one in the working directory, or else the user's own,
    /// which may not exist.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read or holds anything but settings, or the user has no
    /// home directory to look for it.
    pub fn read(named: Option<PathBuf>, folder: Folder) -> eyre::Result<Self> {
        let local = PathBuf::from(LOCAL_FILE);
        let found_locally = named.is_none() && local.exists();
        let path = match named {
            Some(named) => named,
            None if found_locally => local,
            None => {
                let own = etcetera::choose_base_strategy()?
                    .config_dir()
                    .join(OWN_FILE);
                if !own.exists() {
                    return Ok(Self {
                        path: own,
                        found_locally,
                        contents: Contents::default(),
                        folder,
                    });
                }
                own
            }
        };
        let contents = Contents::open(&path)
            .wrap_err_with(|| format!("reading the settings in {} failed", path.display()))?;
        tracing::info!(path = %path.display(), "read the settings");
        Ok(Self {
            path,
            found_locally,
            contents,
            folder,
        })
    }

    /// Returns the keys of this viewer and of the computers that it knows.
    pub fn keyring(&self) -> Keyring {
        let connections = self.contents.connections.values();
        let declared = connections.filter_map(|connection| connection.computer()?.key);
        // A file that was only found may be someone else's, who must not name whom to trust.
        let declared: Vec<_> = declared.filter(|_| !self.found_locally).collect();
        Keyring::new(self.folder.clone(), declared, self.path.clone())
    }

    /// Returns the connections in the file, and then the computers that only a code paired, each with a
    /// name by which [`Self::find`] finds it.
    ///
    /// # Errors
    ///
    /// Fails when the list of the paired computers cannot be read.
    pub fn connections(&self) -> eyre::Result<Vec<Known>> {
        let keys = Keys::read(self.keyring())?;
        let connections = self.contents.connections.iter();
        let mut known: Vec<_> = connections
            .map(|(name, connection)| Known {
                name: name.clone(),
                jetkvm: connection.jetkvm().cloned(),
                computer: connection
                    .computer()
                    .into_iter()
                    .flat_map(|computer| computer.addresses.clone())
                    .collect(),
                key: keys.of(connection),
            })
            .collect();
        for computer in &keys.paired {
            let has = |known: &Known| {
                known
                    .key
                    .as_ref()
                    .is_some_and(|key| key.key == computer.key)
            };
            if !known.iter().any(has) {
                let addresses = computer.addresses();
                // Computers name themselves, and two may do so alike.
                let mut others = keys.paired.iter().filter(|other| other.key != computer.key);
                let is_taken = others.any(|other| other.name == computer.name)
                    || self
                        .contents
                        .connections
                        .contains_key(computer.name.as_str());
                let name = match addresses.first() {
                    Some(address) if is_taken => address.to_string(),
                    _ => computer.name.to_string(),
                };
                known.push(Known {
                    name,
                    jetkvm: None,
                    computer: addresses,
                    key: Some(keys.keyring.known(computer.key)),
                });
            }
        }
        Ok(known)
    }

    /// Finds the connection called `target`, or else the paired computer, or else the one to the
    /// address `target`, which need not be known.
    ///
    /// # Errors
    ///
    /// Fails when `target` is neither a name nor an address, several have that name or address, or
    /// the list of the paired computers cannot be read.
    pub fn find(&self, target: &str) -> eyre::Result<Target> {
        let keys = Keys::read(self.keyring())?;
        let connections = &self.contents.connections;
        if let Some((name, connection)) = connections.get_key_value(target) {
            return Ok(self.connection(name, connection, keys));
        }
        let mut called = keys.paired.iter();
        let mut called = called
            .by_ref()
            .filter(|computer| computer.name.as_str() == target);
        if let Some(computer) = called.next().cloned() {
            if called.next().is_some() {
                eyre::bail!("several computers are called {target:?}, start one by its address");
            }
            return Ok(self.computer(&computer, keys));
        }
        let address = target.parse::<DeviceAddress>().wrap_err_with(|| {
            format!("{target:?} is no connection in the settings and no device address")
        })?;
        let is_there = |other: &DeviceAddress| address.leads_to(other);
        let mut matching =
            connections
                .iter()
                .filter(|(_, connection)| match &connection.leads_to {
                    LeadsTo::JetKvm { address, .. } => is_there(address),
                    LeadsTo::Computer(Computer { addresses, .. }) => addresses.iter().any(is_there),
                });
        let found = matching.next();
        if let (Some((name, _)), Some((other, _))) = (found, matching.next()) {
            eyre::bail!(
                "the connections {name:?} and {other:?} both have the address {address}, \
                 start one by its name"
            );
        }
        if let Some((name, connection)) = found {
            return Ok(self.connection(name, connection, keys));
        }
        let key = keys
            .keyring
            .at(&keys.paired, std::slice::from_ref(&address));
        let expected = match &key {
            Some(KnownKey { key, .. }) => Expected::Computer(Some(*key)),
            None => Expected::Any,
        };
        let main = Destination {
            addresses: vec![match &key {
                Some(_) => address.of_os_services(),
                None => address,
            }],
            expected,
        };
        Ok(self.target(target.trim().to_owned(), main, key, keys.keyring))
    }

    /// Finds the machine whose computer has this key, which a code may have paired just now.
    ///
    /// # Errors
    ///
    /// Fails when there is none any more, or the list of the paired computers cannot be read.
    pub fn find_key(&self, key: &PublicKey) -> eyre::Result<Target> {
        let keys = Keys::read(self.keyring())?;
        let mut connections = self.contents.connections.iter();
        let connection = connections.find(|(_, connection)| {
            let known = keys.of(connection);
            known.is_some_and(|known| known.key == *key)
        });
        if let Some((name, connection)) = connection {
            return Ok(self.connection(name, connection, keys));
        }
        let computer = keys.paired.iter().find(|computer| computer.key == *key);
        let computer = computer
            .cloned()
            .ok_or_eyre("the computer is not paired any more")?;
        Ok(self.computer(&computer, keys))
    }

    /// Returns the target of a connection in the file.
    fn connection(&self, name: &str, connection: &Connection, keys: Keys) -> Target {
        let key = keys.of(connection);
        let to_computer = |computer: &Computer| Destination {
            addresses: computer.addresses.clone(),
            expected: Expected::Computer(key.as_ref().map(|known| known.key)),
        };
        let (main, direct) = match &connection.leads_to {
            LeadsTo::JetKvm {
                address, direct, ..
            } => {
                let main = Destination {
                    addresses: vec![address.clone()],
                    expected: Expected::JetKvm,
                };
                (main, direct.as_ref().map(to_computer))
            }
            LeadsTo::Computer(computer) => (to_computer(computer), None),
        };
        let every = self.contents.settings.clone();
        Target {
            route: Route {
                name: name.to_owned(),
                main,
                password_file: self.password_file(connection),
                direct,
                key,
                keyring: keys.keyring,
            },
            settings: connection.settings.clone().or(every),
            place: Place {
                path: self.path.clone(),
                connection: Some(name.to_owned()),
            },
        }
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
    fn computer(&self, computer: &PairedComputer, keys: Keys) -> Target {
        let main = Destination {
            addresses: computer.addresses(),
            expected: Expected::Computer(Some(computer.key)),
        };
        let key = keys.keyring.known(computer.key);
        self.target(computer.name.to_string(), main, Some(key), keys.keyring)
    }

    /// Returns a target with the settings for every machine.
    fn target(
        &self,
        name: String,
        main: Destination,
        key: Option<KnownKey>,
        keyring: Keyring,
    ) -> Target {
        Target {
            route: Route {
                name,
                main,
                password_file: None,
                direct: None,
                key,
                keyring,
            },
            settings: self.contents.settings.clone(),
            place: Place {
                path: self.path.clone(),
                connection: None,
            },
        }
    }
}

/// The keys of computers, and where those that a code paired are.
struct Keys {
    keyring: Keyring,
    paired: Vec<PairedComputer>,
}

impl Keys {
    fn read(keyring: Keyring) -> eyre::Result<Self> {
        Ok(Self {
            paired: keyring.paired()?,
            keyring,
        })
    }

    /// Returns the key of a connection's computer: the one in the file, or else one that a code paired
    /// at an address of the connection.
    fn of(&self, connection: &Connection) -> Option<KnownKey> {
        let Computer { addresses, key } = connection.computer()?;
        // The keyring has it unless the file cannot be trusted.
        let declared = key.map(|key| self.keyring.known(key));
        let declared = declared.filter(|known| matches!(known.by, KnownBy::Settings { .. }));
        declared.or_else(|| self.keyring.at(&self.paired, addresses))
    }
}

impl Place {
    /// Saves `changes` one after the other until nobody can send any more, and tells `window` each
    /// time whether the file has all of them.
    ///
    /// A disk may take long, so this never runs on the thread that draws.
    pub async fn save_all(
        self,
        mut changes: mpsc::UnboundedReceiver<Settings>,
        window: WindowProxy,
    ) {
        // The next change tries again what the file does not have yet.
        let mut unsaved = Settings::default();
        while let Some(change) = changes.recv().await {
            unsaved = change.or(unsaved);
            let saved = block_in_place(|| self.save(&unsaved));
            let path = self.path.display();
            match &saved {
                Ok(()) => unsaved = Settings::default(),
                Err(err) => tracing::warn!(%path, "saving the settings failed: {err:#}"),
            }
            let saved = saved.map_err(|err| format!("{path}: {err}"));
            window.tell(UserEvent::SettingsSaved(saved));
        }
    }

    /// Writes what `change` sets into the file as it is now, which the user may have edited
    /// since it was read.
    fn save(&self, change: &Settings) -> eyre::Result<()> {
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
        let table: &mut dyn TableLike = match &self.connection {
            Some(name) => document
                .get_mut("connections")
                .and_then(|connections| connections.get_mut(name))
                .and_then(Item::as_table_like_mut)
                .ok_or_eyre("the connection is no longer there")?,
            None => document.as_table_mut(),
        };
        for (key, item) in toml_edit::ser::to_document(change)?.iter() {
            let mut item = item.clone();
            match table.get_mut(key) {
                Some(old) => {
                    // The spaces and the comment around a value belong to it.
                    if let (Some(old), Some(new)) = (old.as_value(), item.as_value_mut()) {
                        *new.decor_mut() = old.decor().clone();
                    }
                    *old = item;
                }
                None => {
                    table.insert(key, item);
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
            file.persist(&path)?;
        } else {
            // Whatever has taken the place meanwhile stays, and so does a link to a missing file.
            file.persist_noclobber(&path).map_err(|err| err.error)?;
        }
        Ok(())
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
    use tokio::task::JoinSet;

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

    /// Returns the settings in `text` beside the files in `data`.
    fn config(text: &str, data: &Path) -> Config {
        Config {
            path: "config.toml".into(),
            found_locally: false,
            contents: Contents::parse(text).expect("the settings are valid"),
            folder: Folder::for_test(data),
        }
    }

    fn jetkvm(address: &str) -> eyre::Result<Destination> {
        Ok(Destination {
            addresses: vec![address.parse::<DeviceAddress>()?.of_jetkvm()],
            expected: Expected::JetKvm,
        })
    }

    fn computer(addresses: &[&str], key: Option<PublicKey>) -> eyre::Result<Destination> {
        let addresses = addresses.iter().map(|address| {
            let address = address.parse::<DeviceAddress>()?;
            eyre::Ok(address.of_os_services())
        });
        Ok(Destination {
            addresses: addresses.collect::<eyre::Result<_>>()?,
            expected: Expected::Computer(key),
        })
    }

    /// A connection is found by its name and by its address in any form, and its own settings
    /// win over those for every JetKVM; any other address gets only the latter.
    #[gtest]
    fn a_connection_overrides_the_settings_for_every_jetkvm() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let config = config(FILE, data.path());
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
                Destination::any("192.168.1.51".parse()?),
                None,
                None,
                every,
            ),
        ] {
            let found = config.find(target)?;
            expect_that!(found.route.main, eq(&main), "{target}");
            expect_that!(found.route.direct, eq(&direct), "{target}");
            expect_that!(found.route.name, eq(connection.unwrap_or(target)));
            expect_that!(
                found.place.connection.as_deref(),
                eq(connection),
                "{target}"
            );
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
        let mut config = config(text, data.path());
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

    /// The list asks for a machine where the viewer would connect to it.
    #[gtest]
    fn a_connection_is_looked_for_where_it_goes() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let config = config(FILE, data.path());
        for known in config.connections()? {
            let Route { main, direct, .. } = config.find(&known.name)?.route;
            let goes_to = main
                .addresses
                .iter()
                .chain(direct.iter().flat_map(|it| &it.addresses));
            let asked: Vec<_> = known.addresses().collect();
            expect_that!(asked, eq(&goes_to.collect::<Vec<_>>()), "{}", known.name);
        }
        Ok(())
    }

    /// A code goes to the computer, and never to its JetKVM.
    #[gtest]
    fn a_code_never_goes_to_a_jetkvm() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let config = config(FILE, data.path());
        let office = config.find("office")?.route;
        expect_that!(
            office.to_computer(),
            eq(&computer(&["office.example.ts.net"], None)?)
        );
        // A question about that names the computer, too.
        let beside = config.find("192.0.2.50")?.route.beside("studio".parse()?);
        expect_that!(beside.to_computer(), eq(&computer(&["studio"], None)?));
        expect_that!(beside.name, eq("studio"));
        Ok(())
    }

    /// Computers that call themselves the same are several entries, each of which leads to its own.
    #[gtest]
    fn computers_with_one_name_stay_apart() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let config = config(FILE, data.path());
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
            config.folder.save(computer, None)?;
        }
        let known = config.connections()?;
        expect_that!(known, len(eq(5)));
        for known in known {
            let key = config.find(&known.name)?.route.key;
            expect_that!(key, eq(&known.key), "{}", known.name);
        }
        Ok(())
    }

    /// A computer has the key in the settings, which counts before one that a code paired, and is the
    /// same machine under either name.
    #[gtest]
    fn a_computer_has_the_key_that_is_known() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let key = || KeyPair::generate().public();
        let (declared, paired, another) = (key(), key(), key());
        let text = formatdoc! {r#"
            [connections.office]
            direct = ["office.example.ts.net", "office.lan:9000"]
            key = "{declared}"
            [connections.attic]
            address = "jetkvm.local"
            direct = "attic"
        "#};
        let mut config = config(&text, data.path());
        for (name, key, address) in [
            ("office pc", declared, "office.lan"),
            ("attic pc", paired, "attic:8080"),
            ("laptop", another, "laptop"),
        ] {
            let computer = PairedComputer {
                name: Name::new(name)?,
                key,
                addresses: vec![address.parse()?],
            };
            config.folder.save(computer, None)?;
        }
        let by_settings = |key| KnownKey {
            key,
            by: KnownBy::Settings {
                file: "config.toml".into(),
            },
        };
        let by_code = |key| KnownKey {
            key,
            by: KnownBy::Code,
        };

        // One entry for each machine
        let known = config.connections()?.into_iter();
        let known: Vec<_> = known.map(|known| (known.name, known.key)).collect();
        let expected = [
            ("attic", by_code(paired)),
            ("office", by_settings(declared)),
            ("laptop", by_code(another)),
        ];
        let expected = expected.map(|(name, key)| (name.to_owned(), Some(key)));
        expect_that!(known, container_eq(expected));

        let office = ["office.example.ts.net", "office.lan:9000"];
        for target in ["office", "office.lan:9000", "office.example.ts.net"] {
            let route = config.find(target)?.route;
            expect_that!(
                route.main,
                eq(&computer(&office, Some(declared))?),
                "{target}"
            );
            expect_that!(route.key, some(eq(&by_settings(declared))), "{target}");
        }
        let attic = config.find_key(&paired)?.route;
        expect_that!(attic.name, eq("attic"));
        expect_that!(attic.main, eq(&jetkvm("jetkvm.local")?));
        expect_that!(attic.direct, some(eq(&computer(&["attic"], Some(paired))?)));
        // By its name, its address, and its key
        let laptop = computer(&["laptop"], Some(another))?;
        for target in [
            config.find("laptop")?,
            config.find("laptop:8080")?,
            config.find_key(&another)?,
        ] {
            expect_that!(target.route.main.expected, eq(laptop.expected));
        }

        // Forgotten, one leaves the list, and the other stays without a key.
        expect_that!(config.keyring().forget(&another)?, eq(&Forgotten::Removed));
        expect_that!(config.keyring().forget(&paired)?, eq(&Forgotten::Removed));
        let stays = matches_pattern!(Forgotten::Settings { .. });
        expect_that!(config.keyring().forget(&declared)?, stays);
        let known = config.connections()?.into_iter();
        let known: Vec<_> = known
            .map(|known| (known.name, known.key.is_some()))
            .collect();
        let expected = [("attic", false), ("office", true)];
        expect_that!(
            known,
            container_eq(expected.map(|(name, has)| (name.to_owned(), has)))
        );

        // A file that was merely found may be someone else's, and declares no keys.
        config.found_locally = true;
        let office = config.find("office")?.route;
        expect_that!(office.main.expected, eq(Expected::Computer(None)));
        Ok(())
    }

    /// Which of two connections to one device is meant only their names can say.
    #[gtest]
    fn an_address_two_connections_have_needs_a_name() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let text = indoc! {r#"
            [connections.fast]
            address = "jetkvm.local"
            [connections.sharp]
            address = "http://jetkvm.local/"
        "#};
        let config = config(text, data.path());
        expect_that!(
            config.find("jetkvm.local").map_err(|err| err.to_string()),
            err(contains_substring(r#""fast" and "sharp""#))
        );
        expect_that!(config.find("sharp")?.place.connection, some(eq("sharp")));
        Ok(())
    }

    /// A mistake is refused with its line and key, never ignored.
    #[gtest]
    fn a_mistake_names_its_line() {
        for (text, line, reason) in [
            (r#"scalling = "area""#, 1, "unknown field `scalling`"),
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
            (r#"address = "jetkvm.local""#, 1, "unknown field `address`"),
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
            (
                indoc! {r#"
                    [connections.office]
                    address = "jetkvm.local"
                    hud = true
                "#},
                3,
                "unknown field `hud`",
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

    /// An unknown key in a connection is refused with every key that one takes.
    #[gtest]
    fn an_unknown_key_of_a_connection_names_the_known_ones() {
        let text = indoc! {r#"
            [connections.office]
            address = "jetkvm.local"
            password = "jetkvm"
        "#};
        let refused = Contents::parse(text).map_err(|err| err.to_string());
        for part in ["line 3", "`scaling`", "`password-file`"] {
            expect_that!(refused, err(contains_substring(part)));
        }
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
        .save(&Settings {
            audio: Some(false),
            ..Settings::default()
        })?;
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
        let save = |connection: Option<&str>, change| {
            Place {
                path: path.clone(),
                connection: connection.map(ToOwned::to_owned),
            }
            .save(&change)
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
        let saved = place.save(&Settings {
            audio: Some(false),
            ..Settings::default()
        });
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
        let saved = place.save(&Settings {
            audio: Some(false),
            ..Settings::default()
        });
        expect_that!(saved.is_err(), eq(true));
        expect_that!(std::fs::read_link(&path)?, eq(&elsewhere));
        Ok(())
    }

    /// The window learns where and why a change is not saved, and the next change saves both.
    #[gtest]
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn the_next_change_saves_what_was_missing() -> googletest::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("config.toml");
        std::fs::write(&path, "scaling = \n")?;
        let place = Place {
            path: path.clone(),
            connection: None,
        };
        let (changes, to_save) = mpsc::unbounded_channel();
        let (events, mut told) = mpsc::unbounded_channel();
        let window = WindowProxy::new(move |event| events.send(event).map_err(|_| WindowGone));
        let mut saving = JoinSet::new();
        saving.spawn(place.save_all(to_save, window));

        changes.send(Settings {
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
        changes.send(Settings {
            tv: Some(true),
            ..Settings::default()
        })?;
        expect_that!(
            told.recv().await,
            some(matches_pattern!(UserEvent::SettingsSaved(ok(eq(&())))))
        );
        expect_that!(
            std::fs::read_to_string(&path)?,
            eq("audio = false\ntv = true\n")
        );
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
        place.save(&Settings {
            audio: Some(false),
            ..Settings::default()
        })?;
        expect_that!(std::fs::read_to_string(&path)?, eq("audio = false\n"));
        Ok(())
    }
}
