//! The folder that this program alone writes: its key pair, and the computers that a code paired.

use std::fs::{File, TryLockError};
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, WrapErr as _};
use etcetera::BaseStrategy as _;
use indoc::indoc;
use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::pairing::{KeyPair, Name, PublicKey};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::sync::watch;
use zeroize::Zeroizing;

use super::key::{EncryptedKey, KeyFile, does_not_work};

const KEY: &str = "key";
const PAIRED: &str = "paired.toml";
const DISPLAYS: &str = "displays.toml";
/// Held while one of the files above changes, as the file itself is replaced.
const LOCK: &str = "paired.lock";

/// The most addresses that are kept of a computer, which is in one or two networks at a time.
const ADDRESSES: usize = 4;

const HEADING: &str = indoc! {"
    # The computers that a code paired with this viewer, which writes this file itself.
    # Computers that you want to add by hand belong in the settings.

"};

const DISPLAYS_HEADING: &str = indoc! {"
    # The display that each computer shows, which this viewer writes itself as you choose one.

"};

/// How long a change waits for another program that changes something here.
const PATIENCE: Duration = Duration::from_secs(2);

/// A folder for the user alone.
#[derive(Debug, Clone)]
pub struct Folder {
    path: PathBuf,
    /// Has a receiver for each change that is under way, whoever began it.
    changes: watch::Sender<()>,
}

/// Keeps [`Folder::settled`] waiting until a change is done.
#[expect(dead_code, reason = "held, never read: the end of it is what counts")]
pub struct Change(watch::Receiver<()>);

/// A computer that a code paired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairedComputer {
    /// What it called itself.
    pub name: Name,
    pub key: PublicKey,
    /// Where it proved its key, the last one first, and none of which another computer has.
    #[serde(with = "addresses")]
    pub addresses: Vec<DeviceAddress>,
}

impl PairedComputer {
    /// Whether it was the last one that proved its key where this address leads.
    pub fn is_at(&self, address: &DeviceAddress) -> bool {
        self.addresses().iter().any(|own| address.leads_to(own))
    }

    /// Returns where it proved its key, each of which is one port of a host.
    pub fn addresses(&self) -> Vec<DeviceAddress> {
        let addresses = self.addresses.iter().cloned();
        addresses.map(DeviceAddress::of_os_services).collect()
    }
}

/// The display that the user chose to see of a computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChosenDisplay {
    /// How the computer knows it again.
    pub id: String,
    /// What the computer calls it, for as long as it is missing.
    pub name: String,
}

/// A list that this program alone writes, with a heading for whoever opens its file.
trait List: Default + Clone + PartialEq + Serialize + DeserializeOwned {
    const FILE: &str;
    const HEADING: &str;
    /// What an error calls it.
    const NAME: &str;
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Paired {
    #[serde(default)]
    computers: Vec<PairedComputer>,
}

impl List for Paired {
    const FILE: &str = PAIRED;
    const HEADING: &str = HEADING;
    const NAME: &str = "the paired computers";
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Displays {
    #[serde(default)]
    computers: Vec<DisplayOf>,
}

/// The display of the computer with this key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct DisplayOf {
    key: PublicKey,
    display: ChosenDisplay,
}

impl List for Displays {
    const FILE: &str = DISPLAYS;
    const HEADING: &str = DISPLAYS_HEADING;
    const NAME: &str = "the chosen displays";
}

mod addresses {
    use jetkvm_desktop_client::address::DeviceAddress;
    use serde::{Deserialize as _, Deserializer, Serializer, de::Error as _};

    pub fn serialize<S: Serializer>(
        addresses: &[DeviceAddress],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(addresses.iter().map(ToString::to_string))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<DeviceAddress>, D::Error> {
        let addresses = Vec::<String>::deserialize(deserializer)?.into_iter();
        let addresses = addresses.map(|address| address.parse().map_err(D::Error::custom));
        addresses.collect()
    }
}

impl Folder {
    /// The one of the user, in the folder the system has for the data of programs.
    ///
    /// # Errors
    ///
    /// Fails when the user has no home directory.
    pub fn of_user() -> eyre::Result<Self> {
        let data = etcetera::choose_base_strategy()?.data_dir();
        Ok(Self::at(data.join(env!("CARGO_PKG_NAME"))))
    }

    #[cfg(test)]
    pub fn for_test(path: &Path) -> Self {
        Self::at(path.to_owned())
    }

    fn at(path: PathBuf) -> Self {
        Self {
            path,
            changes: watch::Sender::default(),
        }
    }

    /// Announces a change, which begins before anything else is read.
    pub fn begin_change(&self) -> Change {
        Change(self.changes.subscribe())
    }

    /// Waits until no change is under way, also of those that nobody else waits for any more.
    pub async fn settled(&self) {
        self.changes.closed().await;
    }

    /// Makes the folder if it is not there, keeps other users out of it, and returns its path.
    ///
    /// Everything of this program that keeps something there begins with this.
    ///
    /// # Errors
    ///
    /// Fails when it cannot be made, or belongs to another user.
    pub fn open(&self) -> std::io::Result<&Path> {
        private::create_folder(&self.path)?;
        Ok(&self.path)
    }

    /// Returns the path of the file with the key of this viewer, whether or not that is there.
    pub fn key_path(&self) -> PathBuf {
        self.path(KEY)
    }

    /// Reads the file with the key of this viewer, if there is one.
    ///
    /// # Errors
    ///
    /// Fails when it is damaged, others can get at it, it is a link to nothing, or it cannot be read.
    pub fn key_file(&self) -> eyre::Result<Option<KeyFile>> {
        let path = self.key_path();
        let read = || match File::open(&path) {
            Ok(file) => KeyFile::parse(&read_private(file)?, &path).map(Some),
            Err(err) if err.kind() == ErrorKind::NotFound => {
                eyre::ensure!(
                    !path.is_symlink(),
                    "it is a link to a file that is not there"
                );
                Ok(None)
            }
            Err(err) => Err(err.into()),
        };
        read().wrap_err_with(|| does_not_work(&path))
    }

    /// Reads the file with the key of this viewer, if there is one, to put another in its place.
    ///
    /// # Errors
    ///
    /// Fails as [`Self::key_file`] does, and where that is a link, as the file that it leads to would stay
    /// what it is.
    pub fn key_to_change(&self) -> eyre::Result<Option<KeyFile>> {
        let path = self.key_path();
        eyre::ensure!(
            !path.is_symlink(),
            "{path} is a link, and a password would change nothing where it leads. Put the file itself at \
             {path} first",
            path = path.display()
        );
        self.key_file()
    }

    /// Writes this key pair without a password where there was no file; returns whether there still was none.
    ///
    /// # Errors
    ///
    /// Fails when it cannot be written.
    pub(super) fn create_key(&self, pair: &KeyPair) -> eyre::Result<bool> {
        let created = self.create(KEY, &line_of(pair));
        created.wrap_err_with(|| does_not_work(&self.key_path()))
    }

    /// Writes this key pair in the place of the file that was `before`, encrypted if there is a `password`.
    ///
    /// # Errors
    ///
    /// Fails when there is another file by now, which this does not change, or it cannot be written.
    pub fn save_key(
        &self,
        before: Option<&KeyFile>,
        pair: &KeyPair,
        password: Option<&str>,
    ) -> eyre::Result<()> {
        // Its second of work would keep other programs from the lock.
        let text = match password {
            Some(password) => Zeroizing::new(EncryptedKey::text_of(pair, password)?),
            None => line_of(pair),
        };
        let save = || -> eyre::Result<bool> {
            let Some(before) = before else {
                return self.create(KEY, &text);
            };
            let _lock = self.lock()?;
            let is_same = self.key_to_change()?.is_some_and(|now| now.is_same(before));
            if is_same {
                self.replace(KEY, &text)?;
            }
            Ok(is_same)
        };
        let saved = save().and_then(|is_saved| {
            eyre::ensure!(is_saved, "another program has changed it meanwhile");
            Ok(())
        });
        let path = self.key_path();
        saved
            .wrap_err_with(|| format!("saving the key of this viewer in {} failed", path.display()))
    }

    /// Makes `pair` the key pair of this viewer.
    #[cfg(test)]
    pub fn set_key(&self, pair: &KeyPair) -> eyre::Result<()> {
        self.save_key(self.key_to_change()?.as_ref(), pair, None)
    }

    /// Puts something that is no list in the place of the paired computers.
    #[cfg(test)]
    pub fn break_list(&self) -> eyre::Result<()> {
        // The file that this makes has the right permissions.
        let computer = PairedComputer {
            name: Name::new("office")?,
            key: KeyPair::generate().public(),
            addresses: Vec::new(),
        };
        self.save(computer, None)?;
        Ok(std::fs::write(self.path(PAIRED), "computers = 7")?)
    }

    /// Returns the computers that a code paired.
    ///
    /// # Errors
    ///
    /// Fails when the file is broken, others can get at it, or it cannot be read.
    pub fn paired(&self) -> eyre::Result<Vec<PairedComputer>> {
        let Paired { computers } = self.read()?;
        Ok(computers)
    }

    /// Returns the display that the user chose to see of the computer with this key, if any.
    ///
    /// # Errors
    ///
    /// Fails when the file is broken, others can get at it, or it cannot be read.
    pub fn display_of(&self, key: &PublicKey) -> eyre::Result<Option<ChosenDisplay>> {
        let Displays { computers } = self.read()?;
        let chosen = computers.into_iter().find(|chosen| chosen.key == *key);
        Ok(chosen.map(|chosen| chosen.display))
    }

    /// Saves which `display` the user wants to see of the computer with this key.
    ///
    /// # Errors
    ///
    /// Fails when the file is broken, which this does not change, or cannot be written.
    pub fn save_display(&self, key: PublicKey, display: ChosenDisplay) -> eyre::Result<()> {
        self.change(|Displays { computers }| {
            computers.retain(|chosen| chosen.key != key);
            computers.push(DisplayOf { key, display });
        })
    }

    fn read<L: List>(&self) -> eyre::Result<L> {
        let path = self.path(L::FILE);
        let read = || -> eyre::Result<L> {
            match File::open(&path) {
                Ok(file) => Ok(toml_edit::de::from_str(&read_private(file)?)?),
                Err(err) if err.kind() == ErrorKind::NotFound => Ok(L::default()),
                Err(err) => Err(err.into()),
            }
        };
        read().wrap_err_with(|| format!("reading {} in {} failed", L::NAME, path.display()))
    }

    /// Saves `computer`, which proved its key at its first address, in the place of the one with the same key
    /// and of the one it `replaces`.
    ///
    /// # Errors
    ///
    /// Fails when the file is broken, which this does not change, or cannot be written.
    pub fn save(
        &self,
        mut computer: PairedComputer,
        replaces: Option<PublicKey>,
    ) -> eyre::Result<()> {
        self.change(|Paired { computers }| {
            computers.retain_mut(|old| {
                if old.key == computer.key {
                    old.addresses.retain(|address| !computer.is_at(address));
                    computer.addresses.append(&mut old.addresses);
                    return false;
                }
                Some(old.key) != replaces
            });
            let (key, address) = (computer.key, computer.addresses.first().cloned());
            computers.push(computer);
            if let Some(address) = address {
                proved(computers, &key, &address);
            }
        })
    }

    /// Takes it that the computer with this key has proved it at `address`, which no other has any more.
    ///
    /// # Errors
    ///
    /// Fails when the file is broken, which this does not change, or cannot be written.
    pub fn remember(&self, key: &PublicKey, address: &DeviceAddress) -> eyre::Result<()> {
        self.change(|Paired { computers }| proved(computers, key, address))
    }

    /// Forgets the computer with this key, and returns whether it was there.
    ///
    /// # Errors
    ///
    /// Fails when the file is broken, which this does not change, or cannot be written.
    pub fn forget(&self, key: &PublicKey) -> eyre::Result<bool> {
        let was_there = self.change(|Paired { computers }| {
            let before = computers.len();
            computers.retain(|computer| computer.key != *key);
            computers.len() < before
        })?;
        self.change(|Displays { computers }| computers.retain(|chosen| chosen.key != *key))?;
        Ok(was_there)
    }

    /// Changes a list in one step for every process, and leaves the file alone where nothing changes.
    fn change<L: List, T>(&self, change: impl FnOnce(&mut L) -> T) -> eyre::Result<T> {
        let path = self.path(L::FILE);
        let write = || -> eyre::Result<T> {
            let _lock = self.lock()?;
            let mut list = self.read::<L>()?;
            let before = list.clone();
            let output = change(&mut list);
            if list == before {
                return Ok(output);
            }
            let text = toml_edit::ser::to_string_pretty(&list)?;
            self.replace(L::FILE, &[L::HEADING, &text].concat())?;
            Ok(output)
        };
        write().wrap_err_with(|| format!("saving {} in {} failed", L::NAME, path.display()))
    }

    /// Keeps other programs from changing anything here until the file is dropped.
    fn lock(&self) -> eyre::Result<File> {
        self.open()?;
        let lock = private::create_file(&self.path(LOCK))?;
        wait_for(&lock)?;
        Ok(lock)
    }

    /// Puts a file with this `text` in the place of the one called `name`, as a whole.
    fn replace(&self, name: &str, text: &str) -> eyre::Result<()> {
        // Windows lets the standard library replace a file that a process reads at this moment, and not the
        // function of `tempfile`.
        std::fs::rename(self.fresh_file(text)?.into_temp_path(), self.path(name))?;
        private::keep_new_names(&self.path);
        Ok(())
    }

    /// Puts a file with this `text` where none is called `name`, as a whole; returns whether none was there.
    ///
    /// That needs no lock, which an older version does not take for its key.
    fn create(&self, name: &str, text: &str) -> eyre::Result<bool> {
        self.open()?;
        match self.fresh_file(text)?.persist_noclobber(self.path(name)) {
            Ok(_) => {
                private::keep_new_names(&self.path);
                Ok(true)
            }
            Err(err) if err.error.kind() == ErrorKind::AlreadyExists => Ok(false),
            Err(err) => Err(err.error.into()),
        }
    }

    /// Returns a file with this `text` that only its user can read, and that goes unless it gets a name.
    fn fresh_file(&self, text: &str) -> eyre::Result<NamedTempFile> {
        let mut file = NamedTempFile::new_in(&self.path)?;
        file.write_all(text.as_bytes())?;
        // The name can reach the disk before the content, and a power failure between the two would leave an
        // empty file.
        file.as_file().sync_all()?;
        Ok(file)
    }

    fn path(&self, file: &str) -> PathBuf {
        self.path.join(file)
    }
}

/// Returns the text of a file that has this key pair without a password.
fn line_of(pair: &KeyPair) -> Zeroizing<String> {
    Zeroizing::new([&*pair.to_text(), "\n"].concat())
}

/// Gives `address` to the computer with this key, and takes it from any other.
fn proved(computers: &mut [PairedComputer], key: &PublicKey, address: &DeviceAddress) {
    for computer in computers {
        if computer.key != *key {
            computer.addresses.retain(|own| {
                let own = own.clone().of_os_services();
                !address.leads_to(&own)
            });
        } else if !computer.is_at(address) {
            computer.addresses.insert(0, address.clone());
        }
        computer.addresses.truncate(ADDRESSES);
    }
}

/// Reads a file of this program, which nobody else can have changed.
fn read_private(file: File) -> eyre::Result<Zeroizing<String>> {
    private::check(&file)?;
    Ok(Zeroizing::new(std::io::read_to_string(file)?))
}

cfg_select! {
    unix => {
        /// What keeps a folder and a file from other users.
        mod private {
            use std::fs::File;
            use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
            use std::path::Path;

            use color_eyre::eyre;

            pub fn create_folder(path: &Path) -> std::io::Result<()> {
                std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path)?;
                let mut permissions = path.metadata()?.permissions();
                if permissions.mode() & 0o077 != 0 {
                    permissions.set_mode(0o700);
                    std::fs::set_permissions(path, permissions)?;
                }
                Ok(())
            }

            /// Opens an empty file.
            pub fn create_file(path: &Path) -> std::io::Result<File> {
                File::options().write(true).create(true).truncate(true).mode(0o600).open(path)
            }

            /// Has the disk keep the new names in the `folder` through a power failure.
            ///
            /// They count already, and some file systems cannot do this for a folder.
            pub fn keep_new_names(folder: &Path) {
                if let Err(err) = File::open(folder).and_then(|folder| folder.sync_all()) {
                    tracing::debug!(%err, "a power failure may bring an earlier file back");
                }
            }

            /// Refuses a file that others can get at.
            pub fn check(file: &File) -> eyre::Result<()> {
                let mode = file.metadata()?.permissions().mode();
                if mode & 0o077 != 0 {
                    eyre::bail!("other users can get at it: only its owner may, as with `chmod 600`");
                }
                Ok(())
            }
        }
    }
    _ => {
        /// The profile of a Windows user keeps the folder and its files from other users.
        mod private {
            use std::fs::File;
            use std::path::Path;

            use color_eyre::eyre;

            pub fn create_folder(path: &Path) -> std::io::Result<()> {
                std::fs::create_dir_all(path)
            }

            /// Opens an empty file.
            pub fn create_file(path: &Path) -> std::io::Result<File> {
                File::create(path)
            }

            /// NTFS writes a new name to its own log.
            pub fn keep_new_names(_: &Path) {}

            #[expect(clippy::unnecessary_wraps, reason = "it can fail on other systems")]
            pub fn check(_: &File) -> eyre::Result<()> {
                Ok(())
            }
        }
    }
}

/// Waits for the `lock` that another program may have, for a while at the most, as leaving a computer waits
/// for each change.
fn wait_for(lock: &File) -> eyre::Result<()> {
    let deadline = Instant::now() + PATIENCE;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(TryLockError::WouldBlock) => {
                eyre::bail!("another program has been changing it for too long")
            }
            Err(TryLockError::Error(err)) => return Err(err.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use parking_lot::Mutex;
    use std::collections::HashSet;

    fn computer(name: &str, address: &str) -> eyre::Result<PairedComputer> {
        Ok(PairedComputer {
            name: Name::new(name)?,
            key: KeyPair::generate().public(),
            addresses: vec![address.parse()?],
        })
    }

    /// What a code paired is there the next time, until the user forgets it or pairs anew.
    #[gtest]
    fn paired_computers_are_kept() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let folder = Folder::for_test(&data.path().join("viewer"));
        expect_that!(folder.paired()?, is_empty());

        let (office, laptop) = (
            computer("office", "office:8080")?,
            computer("Anna's laptop", "[::1]")?,
        );
        folder.save(office.clone(), None)?;
        folder.save(laptop.clone(), None)?;
        expect_that!(
            folder.paired()?,
            container_eq([office.clone(), laptop.clone()])
        );

        // Paired again, by the same key and by a new one
        let moved = PairedComputer {
            addresses: vec!["attic".parse()?],
            ..office.clone()
        };
        folder.save(moved, None)?;
        let both = PairedComputer {
            addresses: vec!["attic".parse()?, "office:8080".parse()?],
            ..office.clone()
        };
        expect_that!(folder.paired()?, container_eq([laptop.clone(), both]));
        let anew = computer("office", "attic")?;
        folder.save(anew.clone(), Some(office.key))?;
        expect_that!(
            folder.paired()?,
            container_eq([laptop.clone(), anew.clone()])
        );

        expect_that!(folder.forget(&laptop.key)?, eq(true));
        expect_that!(folder.forget(&laptop.key)?, eq(false));
        expect_that!(folder.paired()?, container_eq([anew]));
        Ok(())
    }

    /// Each computer keeps its own display choice until the viewer forgets that computer.
    #[gtest]
    fn the_display_of_each_computer_is_kept() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let folder = Folder::for_test(&data.path().join("viewer"));
        let [office, studio] = [(); 2].map(|()| KeyPair::generate().public());
        let display = |id: &str| ChosenDisplay {
            id: id.into(),
            name: format!("Monitor {id}"),
        };
        expect_that!(folder.display_of(&office)?, none());
        folder.save_display(office, display("1"))?;
        folder.save_display(studio, display("2"))?;
        folder.save_display(office, display("3"))?;
        expect_that!(folder.display_of(&office)?, some(eq(&display("3"))));
        folder.forget(&office)?;
        expect_that!(folder.display_of(&office)?, none());
        expect_that!(folder.display_of(&studio)?, some(eq(&display("2"))));
        Ok(())
    }

    /// An address belongs to the computer that last proved its key there, whose oldest ones go in time.
    #[gtest]
    fn a_computer_that_moved_is_remembered() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let folder = Folder::for_test(&data.path().join("viewer"));
        let (office, attic) = (computer("office", "office")?, computer("attic", "attic")?);
        folder.save(office.clone(), None)?;
        folder.save(attic.clone(), None)?;
        for address in ["office:8080", "a", "b", "c", "d", "c:8080"] {
            folder.remember(&office.key, &address.parse()?)?;
        }
        // Another port of the same computer is another place.
        let ports = [computer("web", "nas:80")?, computer("other", "nas:8080")?];
        for computer in &ports {
            folder.save(computer.clone(), None)?;
        }
        expect_that!(folder.paired()?.get(2..), some(container_eq(ports)));
        // One that no code paired stays unknown.
        folder.remember(&KeyPair::generate().public(), &"laptop".parse()?)?;
        // Another computer has the address now, and later one that only the settings know.
        folder.remember(&attic.key, &"b".parse()?)?;
        folder.remember(&KeyPair::generate().public(), &"attic".parse()?)?;

        let kept = folder.paired()?;
        let kept = kept.iter().map(|computer| {
            let addresses = computer.addresses.iter().map(ToString::to_string);
            addresses.collect::<Vec<_>>().join(" ")
        });
        expect_that!(
            kept.collect::<Vec<_>>(),
            elements_are![eq("d c a"), eq("b"), eq("nas:80"), eq("nas:8080")]
        );
        Ok(())
    }

    /// The folder is the user's alone, whoever made it before.
    #[cfg(unix)]
    #[gtest]
    fn the_folder_is_private() -> eyre::Result<()> {
        use std::os::unix::fs::PermissionsExt as _;

        let data = tempfile::tempdir()?;
        let path = data.path().join("viewer");
        std::fs::create_dir(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o775))?;
        let folder = Folder::for_test(&path);
        folder.save(computer("office", "office")?, None)?;
        expect_that!(path.metadata()?.permissions().mode() & 0o777, eq(0o700));

        // What others could have written does not count.
        let list = folder.path(PAIRED);
        std::fs::set_permissions(&list, std::fs::Permissions::from_mode(0o664))?;
        expect_that!(folder.paired(), err(anything()));
        Ok(())
    }

    /// Several viewers that pair at once lose none of the computers that they were told are saved.
    #[gtest]
    fn a_change_is_one_step() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let folder = Folder::for_test(&data.path().join("viewer"));
        let computers = (0..8).map(|index| computer(&format!("computer {index}"), "office"));
        let computers = computers.collect::<eyre::Result<Vec<_>>>()?;
        let saved = Mutex::new(HashSet::new());
        std::thread::scope(|scope| {
            for computer in &computers {
                scope.spawn(|| match folder.save(computer.clone(), None) {
                    Ok(()) => assert!(saved.lock().insert(computer.key)),
                    // Where the disk is slow, the others can take longer than one waits for them.
                    Err(err) => assert!(format!("{err:#}").contains("for too long"), "{err:#}"),
                });
            }
        });
        let paired = folder.paired()?;
        let saved = saved.into_inner();
        expect_that!(paired, len(eq(saved.len())));
        let listed: HashSet<_> = paired.iter().map(|computer| computer.key).collect();
        expect_that!(listed, eq(&saved));
        // All of them were at one address, which the last one has.
        let last = paired.last().map(|computer| computer.key);
        let there = paired
            .iter()
            .filter(|computer| !computer.addresses.is_empty());
        let there: Vec<_> = there.map(|computer| Some(computer.key)).collect();
        expect_that!(there, elements_are![eq(&last)]);
        Ok(())
    }

    /// A list that cannot be read is an error, and never replaced.
    #[gtest]
    fn a_broken_list_stays() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let folder = Folder::for_test(data.path());
        let broken = "[[computers]]\nname = 7\n";
        std::fs::write(folder.path(PAIRED), broken)?;
        expect_that!(folder.paired(), err(anything()));
        expect_that!(
            folder.save(computer("office", "office")?, None),
            err(anything())
        );
        expect_that!(std::fs::read_to_string(folder.path(PAIRED))?, eq(broken));
        Ok(())
    }

    /// Another program that never lets go of the list ends a change with an error, and changes nothing.
    #[gtest]
    fn a_change_waits_only_a_while() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let folder = Folder::for_test(data.path());
        let key = KeyPair::generate().public();
        expect_that!(folder.forget(&key)?, eq(false));
        let held = File::open(folder.path(LOCK))?;
        held.lock()?;
        let failed = folder.forget(&key).map_err(|err| format!("{err:#}"));
        expect_that!(failed, err(contains_substring("for too long")));
        Ok(())
    }
}
