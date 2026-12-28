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
use jetkvm_desktop_client::session::Cipher;
use jetkvm_desktop_client::system_state::Broker;
use jetkvm_desktop_video::Scaling;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
use tokio::sync::mpsc;
use tokio::task::block_in_place;
use toml_edit::de::{Error, from_document};
use toml_edit::{Document, DocumentMut, Item, Table, TableLike};

use crate::pairing::KnownKey;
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
    address: DeviceAddress,
    /// The address of OS Services on the target, beside its JetKVM's.
    direct: Option<DeviceAddress>,
    /// The file with the JetKVM's password, as it is named here.
    password_file: Option<PathBuf>,
    /// What differs from the settings for every JetKVM.
    settings: Settings,
}

impl Contents {
    fn open(path: &Path) -> eyre::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        Ok(Self::parse(&text)?)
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

    fn from_table(mut root: Table) -> Result<Self, Error> {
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
                        err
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
    /// Reads what only a connection has apart from the rest, so that [`Settings`] can refuse unknown
    /// keys.
    fn from_table(mut table: Table) -> Result<Self, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "kebab-case")]
        struct Addressed {
            #[serde(deserialize_with = "address")]
            address: DeviceAddress,
            #[serde(default, deserialize_with = "optional_address")]
            direct: Option<DeviceAddress>,
            password_file: Option<PathBuf>,
        }

        fn address<'de, D: Deserializer<'de>>(deserializer: D) -> Result<DeviceAddress, D::Error> {
            String::deserialize(deserializer)?
                .parse()
                .map_err(D::Error::custom)
        }

        fn optional_address<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<DeviceAddress>, D::Error> {
            address(deserializer).map(Some)
        }

        let Addressed {
            address,
            direct,
            password_file,
        } = from_document(DocumentMut::from(table.clone()))?;
        for key in ["address", "direct", "password-file"] {
            table.remove(key);
        }
        Ok(Self {
            address,
            direct,
            password_file,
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
}

/// The device to connect to, and what the settings file says for it.
#[derive(Debug)]
pub struct Target {
    pub address: DeviceAddress,
    /// The address of OS Services on the target, beside its JetKVM's.
    pub direct: Option<DeviceAddress>,
    /// The file with the JetKVM's password.
    pub password_file: Option<PasswordFile>,
    pub settings: Settings,
    pub place: Place,
}

impl Target {
    /// Returns the target with OS Services at `direct`.
    ///
    /// The other address is then that of its JetKVM, as nothing else can stand in.
    pub fn beside(self, direct: DeviceAddress) -> Self {
        Self {
            address: self.address.of_jetkvm(),
            direct: Some(direct.of_os_services()),
            ..self
        }
    }
}

/// Where the settings of a [`Target`] are saved.
#[derive(Debug)]
pub struct Place {
    path: PathBuf,
    /// The connection in the file they belong to, or else they are for every JetKVM.
    connection: Option<String>,
}

/// A connection's name, and the addresses its machine answers at.
#[derive(Debug, Clone)]
pub struct Known {
    pub name: String,
    pub addresses: Vec<DeviceAddress>,
    /// The key of its computer, once that is known.
    pub key: Option<KnownKey>,
}

impl Config {
    /// Reads the file `named`, or else the one in the working directory, or else the user's own,
    /// which may not exist.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read or holds anything but settings, or the user has no
    /// home directory to look for it.
    pub fn read(named: Option<PathBuf>) -> eyre::Result<Self> {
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
        })
    }

    /// The connections in the file.
    pub fn connections(&self) -> Vec<Known> {
        let connections = self.contents.connections.iter();
        connections
            .map(|(name, connection)| {
                let target = self.target(connection.address.clone(), Some((name, connection)));
                Known {
                    name: name.clone(),
                    addresses: std::iter::once(target.address)
                        .chain(target.direct)
                        .collect(),
                    key: None,
                }
            })
            .collect()
    }

    /// Finds the connection called `target`, or else the one to the address `target`, which
    /// need not be in the file.
    ///
    /// # Errors
    ///
    /// Fails when `target` is neither a connection's name nor an address, or several
    /// connections have that address.
    pub fn find(&self, target: &str) -> eyre::Result<Target> {
        let connections = &self.contents.connections;
        let (address, found) = if let Some((name, connection)) = connections.get_key_value(target) {
            (connection.address.clone(), Some((name, connection)))
        } else {
            let address = target.parse::<DeviceAddress>().wrap_err_with(|| {
                format!("{target:?} is no connection in the settings and no device address")
            })?;
            let mut matching = connections
                .iter()
                .filter(|(_, connection)| connection.address == address);
            let found = matching.next();
            if let (Some((name, _)), Some((other, _))) = (found, matching.next()) {
                eyre::bail!(
                    "the connections {name:?} and {other:?} both have the address {address}, \
                     start one by its name"
                );
            }
            (address, found)
        };
        Ok(self.target(address, found))
    }

    /// Returns the target at `address`, for which `found` is the connection in the file.
    fn target(&self, address: DeviceAddress, found: Option<(&String, &Connection)>) -> Target {
        let every = self.contents.settings.clone();
        let own = found.map(|(_, connection)| connection.settings.clone());
        let password_file = found.and_then(|(_, connection)| connection.password_file.as_ref());
        let password_file = match password_file {
            // Whoever wrote these settings could have any file of the user sent anywhere.
            Some(_) if self.found_locally => {
                tracing::warn!(
                    "password-file counts only in your own settings file or one named with -c"
                );
                None
            }
            named => named.map(|named| PasswordFile::named(named, &self.path)),
        };
        let target = Target {
            address,
            direct: None,
            password_file,
            settings: own.unwrap_or_default().or(every),
            place: Place {
                path: self.path.clone(),
                connection: found.map(|(name, _)| name.clone()),
            },
        };
        let direct = found.and_then(|(_, connection)| connection.direct.clone());
        match direct {
            Some(direct) => target.beside(direct),
            None => target,
        }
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
    use googletest::prelude::*;
    use indoc::{formatdoc, indoc};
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

    fn config(text: &str) -> Config {
        Config {
            path: "config.toml".into(),
            found_locally: false,
            contents: Contents::parse(text).expect("the settings are valid"),
        }
    }

    /// A connection is found by its name and by its address in any form, and its own settings
    /// win over those for every JetKVM; any other address gets only the latter.
    #[gtest]
    fn a_connection_overrides_the_settings_for_every_jetkvm() -> eyre::Result<()> {
        let config = config(FILE);
        let every = Settings {
            scaling: Some(Scaling::Bicubic),
            always_on_top: Some(true),
            ..Settings::default()
        };
        for (target, address, direct, connection, settings) in [
            (
                "office",
                "192.168.1.50",
                Some("office.example.ts.net"),
                Some("office"),
                Settings {
                    scaling: Some(Scaling::Area),
                    ..every.clone()
                },
            ),
            (
                "http://homelab.local:8080/",
                "homelab.local:8080",
                None,
                Some("homelab"),
                Settings {
                    audio: Some(false),
                    ..every.clone()
                },
            ),
            ("192.168.1.51", "192.168.1.51", None, None, every),
        ] {
            let found = config.find(target)?;
            // Beside a direct connection, each address is that of one of the two.
            let address = address.parse::<DeviceAddress>()?;
            let (address, direct) = match direct {
                Some(direct) => {
                    let direct = direct.parse::<DeviceAddress>()?;
                    (address.of_jetkvm(), Some(direct.of_os_services()))
                }
                None => (address, None),
            };
            expect_that!(found.address, eq(&address), "{target}");
            expect_that!(found.direct, eq(&direct), "{target}");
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
        let mut config = config(indoc! {r#"
            [connections.office]
            address = "jetkvm"
            password-file = "secrets/jetkvm"
        "#});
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
            let found = config.find(target)?;
            expect_that!(found.password_file, eq(&named), "{target} {found_locally}");
        }
        Ok(())
    }

    /// The list asks for a connection where the viewer would connect to it.
    #[gtest]
    fn a_connection_is_looked_for_where_it_goes() -> eyre::Result<()> {
        let config = config(FILE);
        for Known {
            name, addresses, ..
        } in config.connections()
        {
            let found = config.find(&name)?;
            let goes_to: Vec<_> = std::iter::once(found.address).chain(found.direct).collect();
            expect_that!(addresses, eq(&goes_to), "{name}");
        }
        Ok(())
    }

    /// Which of two connections to one device is meant only their names can say.
    #[gtest]
    fn an_address_two_connections_have_needs_a_name() -> eyre::Result<()> {
        let config = config(indoc! {r#"
            [connections.fast]
            address = "jetkvm.local"
            [connections.sharp]
            address = "http://jetkvm.local/"
        "#});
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
                indoc! {"
                    [connections.office]
                    audio = true
                "},
                1,
                "missing field `address`",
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

    /// A mistake about a connection as a whole names the connection.
    #[gtest]
    fn a_mistake_names_its_connection() {
        for (connection, reason) in [
            (r#""jetkvm.local""#, "is not a table"),
            ("{ audio = true }", "missing field `address`"),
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
