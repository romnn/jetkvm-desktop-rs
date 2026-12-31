//! The key pair of this viewer, whose file a password can encrypt.
//!
//! Whatever finds computers or connects takes an [`Unlocked`], which only an open key gives.
//! See [ADR 91](../../../../adr/0091-a-password-for-the-viewer.md).

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use age::armor::ArmoredReader;
use age::{Decryptor, scrypt};
use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use jetkvm_desktop_client::pairing::KeyPair;
use zeroize::Zeroizing;

use super::Folder;

/// How an age file in ASCII armor begins.
const ARMOR: &str = "-----BEGIN AGE ENCRYPTED FILE-----";

/// The work of scrypt for each password, as a power of two: 256 MiB, and about a second.
///
/// It is also the most that a file may ask for.
/// It is fixed because `age` would measure what the computer does in a second, and get too little while
/// that is busy.
const WORK: u8 = 18;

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
    /// The password is wrong, or the part of the file that it opens is damaged, which looks the same.
    #[error("the password did not open the key")]
    NotOpened,
    /// The file is as somebody made it with another program, which no password changes.
    #[error("this key asks for more memory than the viewer allows. The file has not been changed")]
    TooMuchMemory,
    /// The file is damaged where that shows, as this says.
    #[error("{0}")]
    Damaged(String),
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
    /// Fails when the password does not open it, it asks for too much memory, or it is damaged.
    pub fn open(&self, password: &str) -> Result<Arc<KeyPair>, StaysLocked> {
        let damaged = |err: eyre::Report| {
            let reason = format!("{}: {DAMAGED}", does_not_work(&self.path));
            tracing::error!("{reason}: {err:#}");
            StaysLocked::Damaged(reason)
        };
        let mut identity = scrypt::Identity::new(password.into());
        identity.set_max_work_factor(WORK);
        let decryptor = self.decryptor().map_err(damaged)?;
        let identities = std::iter::once(&identity as &dyn age::Identity);
        let mut reader = decryptor.decrypt(identities).map_err(|err| match err {
            age::DecryptError::DecryptionFailed => StaysLocked::NotOpened,
            age::DecryptError::ExcessiveWork { .. } => StaysLocked::TooMuchMemory,
            err => damaged(err.into()),
        })?;
        let mut line = Zeroizing::new(String::with_capacity(LINE));
        reader
            .read_to_string(&mut line)
            .map_err(|err| damaged(err.into()))?;
        let pair = line
            .parse()
            .map_err(|err| damaged(eyre::Report::new(err)))?;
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
        match folder.key_file()? {
            Some(file) => Ok(Self::of(folder, file)),
            None => Self::make(folder),
        }
    }

    /// Makes a key where there was none, or takes that of another program that was first.
    fn make(folder: Folder) -> eyre::Result<Self> {
        let pair = KeyPair::generate();
        match folder.create_key(&pair) {
            Ok(true) => Ok(Self::of(folder, KeyFile::Plain(Arc::new(pair)))),
            Ok(false) => {
                let file = folder.key_file()?;
                let file = file.ok_or_eyre("the key of this viewer came and went")?;
                Ok(Self::of(folder, file))
            }
            Err(err) => Ok(Self::Open(Unlocked {
                folder,
                pair: Err(format!("{err:#}").into()),
            })),
        }
    }

    fn of(folder: Folder, file: KeyFile) -> Self {
        match file {
            KeyFile::Plain(pair) => Self::Open(Unlocked {
                folder,
                pair: Ok(pair),
            }),
            KeyFile::Encrypted(key) => Self::Locked(Locked { folder, key }),
        }
    }
}

impl Locked {
    /// Opens the key, which takes about a second by design.
    ///
    /// # Errors
    ///
    /// Fails when the password does not open it, it asks for too much memory, or it is damaged.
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
    use age::armor::{ArmoredWriter, Format};
    use googletest::prelude::*;
    use jetkvm_desktop_client::pairing::PublicKey;
    use std::io::Write as _;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    /// How long a change of the file has to show.
    const PATIENCE: Duration = Duration::from_secs(10);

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

    /// Another program can make a key after this one has looked for it: the first one counts, whatever it is, and
    /// one that does not work is no reason to start without a key.
    #[gtest]
    fn a_key_that_comes_first_counts() -> eyre::Result<()> {
        let made_elsewhere = |text: &str| -> eyre::Result<(tempfile::TempDir, Folder)> {
            let data = tempfile::tempdir()?;
            let folder = Folder::for_test(data.path());
            // As an older version does it, without the lock.
            let mut file = tempfile::NamedTempFile::new_in(data.path())?;
            file.write_all(text.as_bytes())?;
            file.persist_noclobber(folder.key_path())?;
            Ok((data, folder))
        };
        let first = KeyPair::generate();
        let (_data, folder) = made_elsewhere(&first.to_text())?;
        let Key::Open(unlocked) = Key::make(folder.clone())? else {
            return Err(eyre::eyre!("the key takes a password"));
        };
        expect_that!(unlocked.pair()?.public(), eq(first.public()));
        let late = folder.save_key(None, &KeyPair::generate(), Some("tulip"));
        expect_that!(
            late.map_err(|err| format!("{err:#}")),
            err(contains_substring(
                "another program has changed it meanwhile"
            ))
        );
        expect_that!(started(&folder)?, eq(first.public()));

        let (_data, folder) = made_elsewhere("private_pair_AAAA")?;
        let broken = Key::make(folder).err().map(|err| format!("{err:#}"));
        expect_that!(broken, some(contains_substring("does not work")));
        Ok(())
    }

    /// A link to nothing is no missing key, and the key behind a link is used and never replaced at the link.
    #[cfg(unix)]
    #[gtest]
    fn a_link_is_not_changed() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let folder = Folder::for_test(&data.path().join("viewer"));
        let elsewhere = data.path().join("elsewhere");
        folder.open()?;
        std::os::unix::fs::symlink(&elsewhere, folder.key_path())?;
        let started_with = started(&folder).map_err(|err| format!("{err:#}"));
        expect_that!(
            started_with,
            err(contains_substring("a link to a file that is not there"))
        );

        let pair = KeyPair::generate();
        let mut file = tempfile::NamedTempFile::new_in(data.path())?;
        file.write_all(pair.to_text().as_bytes())?;
        file.persist(&elsewhere)?;
        expect_that!(started(&folder)?, eq(pair.public()));
        let refused = folder.key_to_change().err().map(|err| err.to_string());
        expect_that!(refused, some(contains_substring("Put the file itself at")));
        Ok(())
    }

    /// Each kind of an encrypted file that does not open is told apart as far as `age` can.
    #[gtest]
    fn a_file_that_does_not_open_says_why() -> eyre::Result<()> {
        let text = EncryptedKey::text_of(&KeyPair::generate(), "tulip")?;
        let mut file = Vec::new();
        ArmoredReader::new(text.as_bytes()).read_to_end(&mut file)?;
        let position = |part: &[u8]| file.windows(part.len()).position(|window| window == part);
        let work = position(b" 18\n").ok_or_eyre("no work")?;
        let read = |at: usize, byte: u8| -> eyre::Result<KeyFile> {
            let mut file = file.clone();
            file[at] = if file[at] == byte { byte + 1 } else { byte };
            let mut armored = ArmoredWriter::wrap_output(Vec::new(), Format::AsciiArmor)?;
            armored.write_all(&file)?;
            KeyFile::parse(str::from_utf8(&armored.finish()?)?, "viewer/key".as_ref())
        };
        let open = |at, byte| match read(at, byte)? {
            KeyFile::Encrypted(key) => Ok(key.open("tulip").map(|pair| pair.public())),
            KeyFile::Plain(_) => Err(eyre::eyre!("it is not encrypted")),
        };

        // The version of age, which shows without a password
        let refused = read(0, b'x').err().map(|err| format!("{err:#}"));
        expect_that!(refused, some(starts_with("it is damaged")));
        // Twice the work
        expect_that!(open(work + 2, b'9')?, err(eq(&StaysLocked::TooMuchMemory)));
        // What the password opens: with the right one, it looks as with a wrong one
        expect_that!(open(work + 6, b'A')?, err(eq(&StaysLocked::NotOpened)));
        // The key itself, behind that
        let reason = "the key of this viewer in viewer/key does not work: it is damaged";
        let damaged = StaysLocked::Damaged(reason.into());
        expect_that!(open(file.len() - 1, 0)?, err(eq(&damaged)));
        Ok(())
    }

    /// Whoever reads the file while its password is set and removed always finds the one key, in either form,
    /// and a change of what is no longer there changes nothing.
    #[gtest]
    fn a_change_of_the_password_is_one_step() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let folder = Folder::for_test(data.path());
        let pair = Unlocked::for_test(data.path()).pair()?;
        let plain = folder.key_file()?;
        std::thread::scope(|scope| {
            // It ends once nobody listens, and what it says ends with the first reading that fails.
            let (tell, readings) = mpsc::sync_channel(1);
            scope.spawn(|| {
                let tell = tell;
                while let Ok(Some(file)) = folder.key_file() {
                    // It goes on reading while nobody listens, so that it sees the change itself.
                    if let Err(mpsc::TrySendError::Disconnected(_)) = tell.try_send(file) {
                        break;
                    }
                }
            });
            let wait_for = |encrypted: bool| -> eyre::Result<KeyFile> {
                let begun = Instant::now();
                while begun.elapsed() < PATIENCE {
                    let file = readings.recv_timeout(PATIENCE)?;
                    if let KeyFile::Plain(read) = &file {
                        expect_that!(read.public(), eq(pair.public()));
                    }
                    if matches!(file, KeyFile::Encrypted(_)) == encrypted {
                        return Ok(file);
                    }
                }
                Err(eyre::eyre!("the change does not arrive"))
            };
            wait_for(false)?;
            folder.save_key(plain.as_ref(), &pair, Some("tulip"))?;
            let encrypted = wait_for(true)?;
            let stale = folder.save_key(plain.as_ref(), &pair, None);
            expect_that!(
                stale.map_err(|err| format!("{err:#}")),
                err(contains_substring("another program has changed it"))
            );
            folder.save_key(Some(&encrypted), &pair, None)?;
            wait_for(false)?;
            drop(readings);
            let KeyFile::Encrypted(key) = encrypted else {
                return Err(eyre::eyre!("it is not encrypted"));
            };
            expect_that!(key.open("tulip")?.public(), eq(pair.public()));
            Ok(())
        })
    }
}
