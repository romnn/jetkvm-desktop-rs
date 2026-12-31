//! The key pair of this viewer, whose file a password can encrypt.
//!
//! Whatever finds computers or connects takes an [`Unlocked`], which only an open key gives.
//! See [ADR 91](../../../../adr/0091-a-password-for-the-viewer.md).

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use age::armor::ArmoredReader;
use age::{Decryptor, scrypt};
use color_eyre::eyre::{self, WrapErr as _};
use jetkvm_desktop_client::pairing::KeyPair;
use zeroize::Zeroizing;

use super::Folder;

/// How an age file in ASCII armor begins.
const ARMOR: &str = "-----BEGIN AGE ENCRYPTED FILE-----";

/// The work of scrypt for each password, as a power of two: 256 MiB, and about a second.
///
/// It is fixed because `age` would measure what the computer does in a second, and get too little while
/// that is busy.
const WORK: u8 = 18;
/// The most work that a file may ask for, up to which `age` calls it safe.
const MOST_WORK: u8 = 22;

/// Room for the line with the key, so that reading it leaves no copies of a part.
const LINE: usize = 128;

/// What the file with the key of this viewer says.
pub enum KeyFile {
    /// The line with the key pair.
    Plain(Arc<KeyPair>),
    Encrypted(EncryptedKey),
}

impl KeyFile {
    /// Reads the `text` of the file at `path`.
    ///
    /// # Errors
    ///
    /// Fails when it is damaged, as far as that shows without the password.
    pub(super) fn parse(text: &str, path: &Path) -> eyre::Result<Self> {
        if !text.starts_with(ARMOR) {
            return Ok(Self::Plain(Arc::new(text.parse()?)));
        }
        let key = EncryptedKey {
            text: text.to_owned(),
            path: path.to_owned(),
        };
        key.decryptor().wrap_err(DAMAGED)?;
        Ok(Self::Encrypted(key))
    }

    /// Whether both have the same key in the same form, and with the same password.
    pub(super) fn is_same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Plain(one), Self::Plain(other)) => one.public() == other.public(),
            (Self::Encrypted(one), Self::Encrypted(other)) => one.text == other.text,
            (Self::Plain(_), Self::Encrypted(_)) | (Self::Encrypted(_), Self::Plain(_)) => false,
        }
    }
}

const DAMAGED: &str = "it is damaged";

/// Why the key does not open.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StaysLocked {
    #[error("the password of the viewer did not work")]
    WrongPassword,
    /// No password opens it, for this reason.
    #[error("{0}")]
    Broken(String),
}

/// The key pair of this viewer in an age file, which takes the password.
pub struct EncryptedKey {
    text: String,
    path: PathBuf,
}

impl EncryptedKey {
    /// Encrypts the line with the key pair, and returns the text of the file.
    ///
    /// # Errors
    ///
    /// Fails when `age` does.
    pub fn text_of(pair: &KeyPair, password: &str) -> eyre::Result<String> {
        let mut recipient = scrypt::Recipient::new(password.into());
        recipient.set_work_factor(WORK);
        let text = age::encrypt_and_armor(&recipient, pair.to_text().as_bytes());
        text.wrap_err("encrypting the key of this viewer failed")
    }

    /// Opens the key, which takes about a second by design.
    ///
    /// # Errors
    ///
    /// Fails when the password is wrong or the file is damaged.
    pub fn open(&self, password: &str) -> Result<Arc<KeyPair>, StaysLocked> {
        let broken = |err: eyre::Report| {
            let reason = format!("{}: {DAMAGED}", does_not_work(&self.path));
            tracing::error!("{reason}: {err:#}");
            StaysLocked::Broken(reason)
        };
        let mut identity = scrypt::Identity::new(password.into());
        identity.set_max_work_factor(MOST_WORK);
        let decryptor = self.decryptor().map_err(broken)?;
        let identities = std::iter::once(&identity as &dyn age::Identity);
        let mut reader = decryptor.decrypt(identities).map_err(|err| match err {
            age::DecryptError::DecryptionFailed => StaysLocked::WrongPassword,
            err => broken(err.into()),
        })?;
        let mut line = Zeroizing::new(String::with_capacity(LINE));
        reader
            .read_to_string(&mut line)
            .map_err(|err| broken(err.into()))?;
        let pair = line.parse().map_err(|err| broken(eyre::Report::new(err)))?;
        Ok(Arc::new(pair))
    }

    fn decryptor(&self) -> eyre::Result<Decryptor<ArmoredReader<impl std::io::BufRead + '_>>> {
        let decryptor = Decryptor::new_buffered(ArmoredReader::new(self.text.as_bytes()))?;
        eyre::ensure!(decryptor.is_scrypt(), "it takes a key and no password");
        Ok(decryptor)
    }
}

/// Says that the key at `path` does not work, before the reason.
pub(super) fn does_not_work(path: &Path) -> String {
    format!("the key of this viewer in {} does not work", path.display())
}

/// The key of this viewer as a program finds it when it starts.
pub enum Key {
    Open(Unlocked),
    Locked(Locked),
}

/// The folder of this viewer with its key open, for as long as the program runs.
///
/// A password that somebody sets or removes meanwhile changes nothing here.
#[derive(Debug, Clone)]
pub struct Unlocked {
    folder: Folder,
    /// Or why this viewer could not make one, which keeps nobody from a JetKVM.
    pair: Result<Arc<KeyPair>, Arc<str>>,
}

/// The folder of this viewer, whose key takes the password first.
pub struct Locked {
    folder: Folder,
    key: EncryptedKey,
}

impl Key {
    /// Looks for the key in `folder`, and makes one when there is none yet.
    ///
    /// # Errors
    ///
    /// Fails when there is one that does not work, as it may have had a password.
    pub fn find(folder: Folder) -> eyre::Result<Self> {
        let file = match folder.key_file()? {
            Some(file) => Ok(file),
            None => folder.make_key(),
        };
        let pair = match file {
            Ok(KeyFile::Encrypted(key)) => return Ok(Self::Locked(Locked { folder, key })),
            Ok(KeyFile::Plain(pair)) => Ok(pair),
            Err(err) => Err(format!("{err:#}").into()),
        };
        Ok(Self::Open(Unlocked { folder, pair }))
    }
}

impl Locked {
    /// Opens the key, which takes about a second by design.
    ///
    /// # Errors
    ///
    /// Fails when the password is wrong or the file is damaged.
    pub fn open(&self, password: &str) -> Result<Unlocked, StaysLocked> {
        Ok(Unlocked {
            pair: Ok(self.key.open(password)?),
            folder: self.folder.clone(),
        })
    }
}

impl Unlocked {
    #[cfg(test)]
    pub fn for_test(path: &Path) -> Self {
        match Key::find(Folder::for_test(path)) {
            Ok(Key::Open(unlocked)) => unlocked,
            Ok(Key::Locked(_)) => panic!("the key takes a password"),
            Err(err) => panic!("{err:#}"),
        }
    }

    pub fn folder(&self) -> &Folder {
        &self.folder
    }

    /// Returns the key pair of this viewer.
    ///
    /// # Errors
    ///
    /// Fails when there was none and this viewer could not make one.
    pub fn pair(&self) -> eyre::Result<Arc<KeyPair>> {
        self.pair.clone().map_err(|reason| eyre::eyre!("{reason}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use color_eyre::eyre::OptionExt as _;
    use googletest::prelude::*;
    use jetkvm_desktop_client::pairing::PublicKey;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Returns the public key that a viewer with this folder starts with.
    fn started(folder: &Folder) -> eyre::Result<PublicKey> {
        match Key::find(folder.clone())? {
            Key::Open(unlocked) => Ok(unlocked.pair()?.public()),
            Key::Locked(_) => eyre::bail!("the key takes a password"),
        }
    }

    /// The viewer keeps the key pair that it made, and one that is broken stays as it is.
    #[gtest]
    fn a_viewer_has_one_key() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let folder = Folder::for_test(&data.path().join("viewer"));
        let key = started(&folder)?;
        expect_that!(started(&folder)?, eq(key));

        let broken = "private_pair_AAAA\n";
        std::fs::write(folder.key_path(), broken)?;
        expect_that!(started(&folder), err(anything()));
        expect_that!(std::fs::read_to_string(folder.key_path())?, eq(broken));
        Ok(())
    }

    /// Viewers that start at once end up with the same key.
    #[gtest]
    fn viewers_that_start_together_agree_on_the_key() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let folder = Folder::for_test(&data.path().join("viewer"));
        let keys: Vec<_> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8).map(|_| scope.spawn(|| started(&folder))).collect();
            let keys = threads.into_iter().filter_map(|thread| thread.join().ok());
            keys.collect()
        });
        let key = started(&folder)?;
        expect_that!(keys, len(eq(8)));
        for made in keys {
            expect_that!(made?, eq(key));
        }
        Ok(())
    }

    #[cfg(unix)]
    #[gtest]
    fn a_key_that_others_can_read_is_refused() -> eyre::Result<()> {
        use std::os::unix::fs::PermissionsExt as _;

        let data = tempfile::tempdir()?;
        let folder = Folder::for_test(&data.path().join("viewer"));
        started(&folder)?;
        let mode = |path: &Path| -> eyre::Result<u32> {
            Ok(path.metadata()?.permissions().mode() & 0o777)
        };
        let path = folder.key_path();
        expect_that!(mode(&path)?, eq(0o600));
        expect_that!(mode(&data.path().join("viewer"))?, eq(0o700));

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640))?;
        let refused = started(&folder).map_err(|err| format!("{err:#}"));
        expect_that!(refused, err(contains_substring("chmod 600")));
        Ok(())
    }

    /// Where no key can be made, the viewer starts all the same, as a JetKVM needs none.
    #[cfg(target_os = "linux")]
    #[gtest]
    fn a_viewer_starts_where_it_can_save_nothing() -> eyre::Result<()> {
        let Key::Open(unlocked) = Key::find(Folder::for_test("/proc/viewer".as_ref()))? else {
            return Err(eyre::eyre!("the key takes a password"));
        };
        let reason = unlocked.pair().map_err(|err| err.to_string());
        expect_that!(reason, err(contains_substring("/proc/viewer/key")));
        Ok(())
    }

    /// An encrypted file that is damaged is one that no password opens, wherever the damage is.
    #[gtest]
    fn a_damaged_file_is_no_wrong_password() -> eyre::Result<()> {
        let path = Path::new("viewer/key");
        let text = EncryptedKey::text_of(&KeyPair::generate(), "open sesame")?;
        let lines: Vec<&str> = text.lines().collect();
        // The first line has the version of age, and the last the end of the encrypted key.
        let damaged = |line: usize| {
            let mut lines: Vec<String> = lines.iter().map(ToString::to_string).collect();
            let first = if lines[line].starts_with('A') {
                "B"
            } else {
                "A"
            };
            lines[line].replace_range(..1, first);
            lines.join("\n")
        };
        let header = KeyFile::parse(&damaged(1), path).err();
        expect_that!(
            header.map(|err| format!("{err:#}")),
            some(starts_with("it is damaged"))
        );
        let Ok(KeyFile::Encrypted(key)) = KeyFile::parse(&damaged(lines.len() - 2), path) else {
            return Err(eyre::eyre!("only the password shows that it is damaged"));
        };
        let broken = key.open("open sesame").map(|pair| pair.public());
        expect_that!(
            broken,
            err(matches_pattern!(StaysLocked::Broken(eq(
                "the key of this viewer in viewer/key does not work: it is damaged"
            ))))
        );
        Ok(())
    }

    /// Whoever reads the file while its password is set and removed finds the one key in either form, and a
    /// change of what is no longer there changes nothing.
    #[gtest]
    fn a_change_of_the_password_is_one_step() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let folder = Folder::for_test(data.path());
        let key = started(&folder)?;
        let pair = Unlocked::for_test(data.path()).pair()?;
        let plain = folder.key_file()?;
        let changed = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let reader = scope.spawn(|| -> eyre::Result<Vec<PublicKey>> {
                let mut keys = Vec::new();
                while !changed.load(Ordering::Relaxed) {
                    let file = folder.key_file()?.ok_or_eyre("there was no file")?;
                    if let KeyFile::Plain(pair) = file {
                        keys.push(pair.public());
                        keys.dedup();
                    }
                }
                Ok(keys)
            });
            let change = || -> eyre::Result<()> {
                folder.save_key(plain.as_ref(), &pair, Some("open sesame"))?;
                let encrypted = folder.key_file()?;
                let stale = folder.save_key(plain.as_ref(), &pair, None);
                expect_that!(
                    stale.map_err(|err| format!("{err:#}")),
                    err(contains_substring("another program has changed it"))
                );
                folder.save_key(encrypted.as_ref(), &pair, None)
            };
            let change = change();
            changed.store(true, Ordering::Relaxed);
            change?;
            let read = reader.join();
            let read = read.map_err(|_| eyre::eyre!("the reader broke off"))??;
            expect_that!(read, each(eq(&key)));
            eyre::Ok(())
        })?;
        expect_that!(started(&folder)?, eq(key));
        Ok(())
    }
}
