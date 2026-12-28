//! The folder that this program alone writes: its key pair, and the computers that a code paired.

use std::fs::File;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use color_eyre::eyre::{self, WrapErr as _};
use etcetera::BaseStrategy as _;
use indoc::indoc;
use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::pairing::{KeyPair, Name, PublicKey};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

const KEY: &str = "key";
const PAIRED: &str = "paired.toml";
/// Held while [`PAIRED`] changes, as the file itself is replaced.
const LOCK: &str = "paired.lock";

const HEADING: &str = indoc! {"
    # The computers that a code paired with this viewer, which writes this file itself.
    # Computers that you want to add by hand belong in the settings.

"};

/// A folder for the user alone.
#[derive(Debug, Clone)]
pub struct Folder(PathBuf);

/// A computer that a code paired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairedComputer {
    /// What it called itself.
    pub name: Name,
    pub key: PublicKey,
    /// Where it was then.
    #[serde(with = "addresses")]
    pub addresses: Vec<DeviceAddress>,
}

impl PairedComputer {
    /// Returns where OS Services on it was.
    pub fn addresses(&self) -> Vec<DeviceAddress> {
        let addresses = self.addresses.iter().cloned();
        addresses.map(DeviceAddress::of_os_services).collect()
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Contents {
    #[serde(default)]
    computers: Vec<PairedComputer>,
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
        Ok(Self(data.join(env!("CARGO_PKG_NAME"))))
    }

    #[cfg(test)]
    pub fn for_test(path: &Path) -> Self {
        Self(path.to_owned())
    }

    /// Returns the key pair of this viewer, which it makes when there is none yet.
    ///
    /// # Errors
    ///
    /// Fails when the file is broken or others can read it, neither of which this changes, or it
    /// cannot be made.
    pub fn key(&self) -> eyre::Result<Arc<KeyPair>> {
        let path = self.path(KEY);
        read_or_make_key(&path)
            .map(Arc::new)
            .wrap_err_with(|| format!("the key of this viewer in {} does not work", path.display()))
    }

    /// Makes `pair` the key pair of this viewer.
    #[cfg(test)]
    pub fn set_key(&self, pair: &KeyPair) -> eyre::Result<()> {
        // The file that this makes has the right permissions.
        self.key()?;
        Ok(std::fs::write(self.path(KEY), pair.to_text().as_bytes())?)
    }

    /// Returns the computers that a code paired.
    ///
    /// # Errors
    ///
    /// Fails when the file is broken or cannot be read.
    pub fn paired(&self) -> eyre::Result<Vec<PairedComputer>> {
        let path = self.path(PAIRED);
        let read = || -> eyre::Result<Contents> {
            match std::fs::read_to_string(&path) {
                Ok(text) => Ok(toml_edit::de::from_str(&text)?),
                Err(err) if err.kind() == ErrorKind::NotFound => Ok(Contents::default()),
                Err(err) => Err(err.into()),
            }
        };
        let Contents { computers } = read().wrap_err_with(|| {
            format!("reading the paired computers in {} failed", path.display())
        })?;
        Ok(computers)
    }

    /// Saves `computer` in the place of the one with the same key, and of the one it `replaces`.
    ///
    /// # Errors
    ///
    /// Fails when the file is broken, which this does not change, or cannot be written.
    pub fn save(&self, computer: PairedComputer, replaces: Option<PublicKey>) -> eyre::Result<()> {
        self.change(|computers| {
            computers.retain(|old| old.key != computer.key && Some(old.key) != replaces);
            computers.push(computer);
        })
    }

    /// Forgets the computer with this key, and returns whether it was there.
    ///
    /// # Errors
    ///
    /// Fails when the file is broken, which this does not change, or cannot be written.
    pub fn forget(&self, key: &PublicKey) -> eyre::Result<bool> {
        self.change(|computers| {
            let before = computers.len();
            computers.retain(|computer| computer.key != *key);
            computers.len() < before
        })
    }

    /// Changes the list in one step for every process.
    fn change<T>(&self, change: impl FnOnce(&mut Vec<PairedComputer>) -> T) -> eyre::Result<T> {
        let path = self.path(PAIRED);
        let write = || -> eyre::Result<T> {
            let Self(folder) = self;
            private::create_folder(folder)?;
            let lock = File::create(self.path(LOCK))?;
            lock.lock()?;
            let mut computers = self.paired()?;
            let output = change(&mut computers);
            let text = toml_edit::ser::to_string_pretty(&Contents { computers })?;
            let mut file = NamedTempFile::new_in(folder)?;
            file.write_all(HEADING.as_bytes())?;
            file.write_all(text.as_bytes())?;
            file.as_file().sync_all()?;
            file.persist(&path)?;
            Ok(output)
        };
        write()
            .wrap_err_with(|| format!("saving the paired computers in {} failed", path.display()))
    }

    fn path(&self, file: &str) -> PathBuf {
        let Self(folder) = self;
        folder.join(file)
    }
}

fn read_or_make_key(path: &Path) -> eyre::Result<KeyPair> {
    match File::open(path) {
        Ok(file) => return read_key(file),
        Err(err) if err.kind() != ErrorKind::NotFound => return Err(err.into()),
        Err(_) => {}
    }
    let folder = path.parent().unwrap_or(path);
    private::create_folder(folder)?;
    let pair = KeyPair::generate();
    // Only its user can read a temporary file.
    let mut file = NamedTempFile::new_in(folder)?;
    file.write_all(pair.to_text().as_bytes())?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    match file.persist_noclobber(path) {
        Ok(_) => Ok(pair),
        // Another viewer that started at the same time has made one.
        Err(err) if err.error.kind() == ErrorKind::AlreadyExists => read_key(File::open(path)?),
        Err(err) => Err(err.error.into()),
    }
}

fn read_key(file: File) -> eyre::Result<KeyPair> {
    private::check(&file)?;
    let text = zeroize::Zeroizing::new(std::io::read_to_string(file)?);
    Ok(text.parse()?)
}

cfg_select! {
    unix => {
        /// What keeps a folder and a file from other users.
        mod private {
            use std::fs::File;
            use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
            use std::path::Path;

            use color_eyre::eyre;

            pub fn create_folder(path: &Path) -> std::io::Result<()> {
                std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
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

            #[expect(clippy::unnecessary_wraps, reason = "it can fail on other systems")]
            pub fn check(_: &File) -> eyre::Result<()> {
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    fn computer(name: &str, address: &str) -> eyre::Result<PairedComputer> {
        Ok(PairedComputer {
            name: Name::new(name)?,
            key: KeyPair::generate().public(),
            addresses: vec![address.parse()?],
        })
    }

    /// The viewer keeps the key pair that it made, and one that is broken stays as it is.
    #[gtest]
    fn a_viewer_has_one_key() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let folder = Folder::for_test(&data.path().join("viewer"));
        let key = folder.key()?.public();
        expect_that!(folder.key()?.public(), eq(key));

        let path = folder.path(KEY);
        let broken = "private_pair_AAAA\n";
        std::fs::write(&path, broken)?;
        expect_that!(folder.key(), err(anything()));
        expect_that!(std::fs::read_to_string(&path)?, eq(broken));
        Ok(())
    }

    /// Viewers that start at once end up with the same key.
    #[gtest]
    fn viewers_that_start_together_agree_on_the_key() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let folder = Folder::for_test(&data.path().join("viewer"));
        let keys: Vec<_> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8).map(|_| scope.spawn(|| folder.key())).collect();
            let keys = threads.into_iter().filter_map(|thread| thread.join().ok());
            keys.collect()
        });
        let key = folder.key()?.public();
        expect_that!(keys, len(eq(8)));
        for made in keys {
            expect_that!(made?.public(), eq(key));
        }
        Ok(())
    }

    #[cfg(unix)]
    #[gtest]
    fn a_key_that_others_can_read_is_refused() -> eyre::Result<()> {
        use std::os::unix::fs::PermissionsExt as _;

        let data = tempfile::tempdir()?;
        let folder = Folder::for_test(&data.path().join("viewer"));
        folder.key()?;
        let mode = |path: &Path| -> eyre::Result<u32> {
            Ok(path.metadata()?.permissions().mode() & 0o777)
        };
        expect_that!(mode(&folder.path(KEY))?, eq(0o600));
        expect_that!(mode(&folder.path(""))?, eq(0o700));

        std::fs::set_permissions(folder.path(KEY), std::fs::Permissions::from_mode(0o640))?;
        let refused = folder.key().map_err(|err| format!("{err:#}"));
        expect_that!(refused, err(contains_substring("chmod 600")));
        Ok(())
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
        folder.save(moved.clone(), None)?;
        expect_that!(folder.paired()?, container_eq([laptop.clone(), moved]));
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

    /// Several viewers that pair at once lose none of the computers.
    #[gtest]
    fn a_change_is_one_step() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let folder = Folder::for_test(&data.path().join("viewer"));
        let computers = (0..8).map(|index| computer(&format!("computer {index}"), "office"));
        let computers = computers.collect::<eyre::Result<Vec<_>>>()?;
        std::thread::scope(|scope| {
            for computer in &computers {
                scope.spawn(|| folder.save(computer.clone(), None));
            }
        });
        expect_that!(folder.paired()?, len(eq(8)));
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
}
