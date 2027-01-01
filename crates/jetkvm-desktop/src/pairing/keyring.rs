//! The key of this viewer and those it knows, from the settings and from its own folder together.

use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::SyncSender;

use color_eyre::eyre;
use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::pairing::{KeyPair, Name, PublicKey};
use jetkvm_desktop_client::session::{
    self, Audio, ConnectError, EncodedFrame, Expected, PairedAt, Session, SessionEvent,
    SessionOptions,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::{
    Before, Change, ChosenDisplay, Folder, Forgotten, KnownBy, KnownKey, PairFailure, PairOptions,
    PairedComputer, Partner, Unlocked,
};
use crate::connection::{brief, error_chain};

/// Why there is no session.
#[derive(Debug, thiserror::Error)]
pub enum Failure {
    /// A file of this viewer does not work, without which nobody knows who answers.
    #[error("{}", brief(.0))]
    Files(eyre::Report),
    #[error(transparent)]
    NoSession(ConnectError),
}

/// The keys that this viewer has and knows.
///
/// It reads the paired computers anew each time, as another viewer may have paired meanwhile.
#[derive(Debug, Clone)]
pub struct Keyring {
    unlocked: Unlocked,
    /// The keys of computers in the settings.
    declared: Arc<[PublicKey]>,
    settings: Arc<Path>,
}

impl Keyring {
    pub fn new(unlocked: Unlocked, declared: Vec<PublicKey>, settings: &Path) -> Self {
        Self {
            unlocked,
            declared: declared.into(),
            settings: settings.into(),
        }
    }

    /// Returns one with its own folder at `path` that knows the computers with these keys.
    #[cfg(test)]
    pub fn for_test(path: &Path, declared: Vec<PublicKey>) -> Self {
        Self::new(Unlocked::for_test(path), declared, "config.toml".as_ref())
    }

    /// Returns the folder of this viewer with its key.
    pub fn unlocked(&self) -> &Unlocked {
        &self.unlocked
    }

    fn folder(&self) -> &Folder {
        self.unlocked.folder()
    }

    /// Connects as this viewer, with the keys that it takes where these `options` lead, and remembers where a
    /// computer proved its key.
    ///
    /// # Errors
    ///
    /// Fails when there is no session, or a file does not work without which nobody knows who answers.
    pub async fn connect(
        &self,
        options: &mut SessionOptions,
        video: SyncSender<EncodedFrame>,
        audio: Option<Audio>,
    ) -> Result<(Session, mpsc::UnboundedReceiver<SessionEvent>), Failure> {
        let expected = options.destination.expected;
        let mut broken = None;
        match self.keys_for(expected).await {
            Ok((own, known)) => {
                options.acquaintance.own = own;
                options.acquaintance.known = known;
            }
            // A JetKVM may be there, which has no key, and no computer is known then.
            Err(err) if expected == Expected::Any => broken = Some(err),
            Err(err) => return Err(Failure::Files(err)),
        }
        // Its future is large and runs once, so it lives on the heap instead of in every caller's future.
        let connected = Box::pin(Session::connect(options, video, audio)).await;
        if let Expected::Computer(Some(key)) = options.destination.expected
            && let Some(address) = options.acquaintance.proved_at.take()
        {
            self.remember(key, address);
        }
        connected.map_err(|err| match broken {
            Some(broken) if matches!(err, ConnectError::NotPaired) => Failure::Files(broken),
            _ => Failure::NoSession(err),
        })
    }

    /// Returns the viewer's key pair if it takes one, and the keys of the computers of which any would do.
    async fn keys_for(
        &self,
        expected: Expected,
    ) -> eyre::Result<(Option<Arc<KeyPair>>, Vec<PublicKey>)> {
        match expected {
            Expected::JetKvm => Ok((None, Vec::new())),
            Expected::Computer(Some(_)) => Ok((Some(self.unlocked.pair()?), Vec::new())),
            Expected::Any | Expected::Computer(None) => {
                let own = self.unlocked.pair()?;
                let paired = self.on_disk(|keyring| keyring.folder().paired());
                let paired = paired.await??.into_iter().map(|computer| computer.key);
                let known = self.declared.iter().copied().chain(paired);
                Ok((Some(own), known.collect()))
            }
        }
    }

    /// Remembers that the computer with this key proved it at `address`.
    fn remember(&self, key: PublicKey, address: DeviceAddress) {
        let change = self.folder().begin_change();
        self.on_disk(move |keyring| {
            let _change = change;
            let remembered = keyring.folder().remember(&key, &address);
            if let Err(err) = &remembered {
                tracing::warn!("the new address of the computer is not saved: {err:#}");
            }
            remembered
        });
    }

    /// Returns the display that the user chose to see of the computer with this key, if any.
    ///
    /// # Errors
    ///
    /// Fails when the list of the displays cannot be read.
    pub async fn display_of(&self, key: PublicKey) -> eyre::Result<Option<ChosenDisplay>> {
        self.on_disk(move |keyring| keyring.folder().display_of(&key))
            .await?
    }

    /// Saves which `display` the user wants to see of the computer with this key.
    ///
    /// # Errors
    ///
    /// Fails when the list of the displays cannot be saved.
    pub async fn save_display(&self, key: PublicKey, display: ChosenDisplay) -> eyre::Result<()> {
        self.on_disk(move |keyring| keyring.folder().save_display(key, display))
            .await?
    }

    /// Returns `key` with what made it known, of which the settings count first.
    pub fn known(&self, key: PublicKey) -> KnownKey {
        let by = if self.declared.contains(&key) {
            KnownBy::Settings {
                file: self.settings.to_path_buf(),
            }
        } else {
            KnownBy::Code
        };
        KnownKey { key, by }
    }

    /// Runs `work` where a slow disk keeps no session from the network.
    ///
    /// It is under way as soon as this returns, whether or not anybody waits for it.
    fn on_disk<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Self) -> eyre::Result<T> + Send + 'static,
    ) -> JoinHandle<eyre::Result<T>> {
        let keyring = self.clone();
        tokio::task::spawn_blocking(move || work(&keyring))
    }

    /// Makes this viewer and a computer known to each other, saves its key, and disconnects.
    ///
    /// It needs no window, asks for no video, and leaves whoever is connected there alone.
    /// The key of a computer that has answered is saved also when nobody waits for this any more.
    ///
    /// # Errors
    ///
    /// Fails when there is no computer that knows the code, or its key cannot be saved.
    pub async fn pair(&self, options: PairOptions) -> Result<PairedComputer, PairFailure> {
        let PairOptions {
            partner: Partner { addresses, before },
            code,
        } = options;
        let (known, replaces) = match before {
            Before::Nothing => (None, None),
            Before::Same(key) => (Some(key), None),
            Before::Replaced(key) => (None, Some(key)),
        };
        // A list that is broken could not take the key, so it ends this before the computer knows us.
        let list = self.on_disk(|keyring| keyring.folder().paired());
        let list = list.await.map_err(eyre::Report::from).flatten();
        list.map_err(|err| failure(&err))?;
        let own = self.unlocked.pair().map_err(|err| failure(&err))?;
        let options = session::PairOptions {
            addresses: &addresses,
            known,
            code: &code,
            own: &own,
            name: &own_name(),
        };
        let paired = session::pair(options).await.map_err(|err| match err {
            session::PairError::WrongCode { at } => PairFailure::WrongCode { at },
            session::PairError::NoCode => PairFailure::NoneShown,
            session::PairError::Connect(
                err @ (ConnectError::NotFound(_)
                | ConnectError::Resolve(_)
                | ConnectError::Connect(_)
                | ConnectError::Timeout),
            ) => PairFailure::NoAnswer(error_chain(&err)),
            session::PairError::Connect(err) => PairFailure::Other(error_chain(&err)),
        })?;
        let PairedAt { computer, address } = paired;
        let computer = PairedComputer {
            name: computer.name().clone(),
            key: computer.key(),
            // The others may be anybody's.
            addresses: vec![address],
        };
        let saved = self.on_disk({
            let (computer, change) = (computer.clone(), self.folder().begin_change());
            move |keyring| {
                let _change = change;
                keyring.folder().save(computer, replaces)
            }
        });
        let saved = saved.await.map_err(eyre::Report::from).flatten();
        saved.map_err(|err| failure(&err))?;
        Ok(computer)
    }

    /// Announces that a computer is to be forgotten, until this is dropped.
    pub fn begin_change(&self) -> Change {
        self.folder().begin_change()
    }

    /// Waits until every computer that was paired, moved or forgotten is so on the disk.
    pub async fn settled(&self) {
        self.folder().settled().await;
    }

    /// Whether the computer with this `key` is still paired, which another viewer can end.
    ///
    /// # Errors
    ///
    /// Fails when the list of the paired computers cannot be read.
    pub fn is_paired(&self, key: &PublicKey) -> eyre::Result<bool> {
        let paired = self.folder().paired()?;
        Ok(paired.iter().any(|computer| computer.key == *key))
    }

    /// Forgets the key that a code made known.
    ///
    /// # Errors
    ///
    /// Fails when the list of the paired computers cannot be read or saved.
    pub fn forget(&self, key: &PublicKey) -> eyre::Result<Forgotten> {
        self.folder().forget(key)?;
        Ok(match self.known(*key).by {
            KnownBy::Code => Forgotten::Removed,
            KnownBy::Settings { file } => Forgotten::Settings { file },
        })
    }
}

fn failure(err: &eyre::Report) -> PairFailure {
    PairFailure::Other(format!("{err:#}"))
}

/// What this viewer calls itself: the name of its computer, without the domain.
fn own_name() -> Name {
    let host = gethostname::gethostname();
    let host = host.to_string_lossy();
    let (name, _) = host.split_once('.').unwrap_or((&host, ""));
    #[expect(clippy::expect_used, reason = "the text is short and has only letters")]
    Name::new(name).unwrap_or_else(|_| Name::new("viewer").expect("a name"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Where nobody listens, the code is not to blame.
    #[gtest]
    #[tokio::test]
    async fn a_computer_that_is_off_gives_no_answer() -> googletest::Result<()> {
        let folder = tempfile::tempdir()?;
        // The port is taken, so no other test gets it, and refuses every connection.
        let unused = tokio::net::TcpSocket::new_v4()?;
        unused.bind("127.0.0.1:0".parse()?)?;
        let address = unused.local_addr()?.to_string();
        let options = PairOptions {
            partner: Partner {
                addresses: vec![address.parse()?],
                before: Before::Nothing,
            },
            code: "12345678".parse()?,
        };
        let paired = Keyring::for_test(folder.path(), Vec::new())
            .pair(options)
            .await;
        expect_that!(paired, err(matches_pattern!(PairFailure::NoAnswer(_))));
        Ok(())
    }

    /// Whoever reads the computers after what has settled sees all that was begun before, also where nobody
    /// waits for it any more, through whichever keyring that was.
    #[gtest]
    #[tokio::test]
    async fn what_was_begun_settles_first() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let key = KeyPair::generate().public();
        let computer = PairedComputer {
            name: Name::new("office")?,
            key,
            addresses: vec!["192.0.2.50".parse()?],
        };
        let unlocked = Unlocked::for_test(data.path());
        let folder = unlocked.folder().clone();
        folder.save(computer, None)?;
        let keyring = Keyring::new(unlocked.clone(), Vec::new(), "config.toml".as_ref());
        let change = keyring.begin_change();
        keyring.remember(key, "192.0.2.51".parse()?);
        let next = Keyring::new(unlocked, Vec::new(), "config.toml".as_ref());
        let mut settled = std::pin::pin!(next.settled());
        expect_that!(futures_util::poll!(settled.as_mut()).is_pending(), eq(true));

        drop(change);
        settled.await;
        let addresses = folder.paired()?.remove(0).addresses;
        expect_that!(addresses, contains(eq(&"192.0.2.51".parse()?)));
        Ok(())
    }
}
