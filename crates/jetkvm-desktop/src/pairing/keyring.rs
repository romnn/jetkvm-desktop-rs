//! The key of this viewer and those it knows, from the settings and from its own folder together.

use std::path::PathBuf;
use std::sync::Arc;

use color_eyre::eyre;
use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::pairing::viewer::Occupied;
use jetkvm_desktop_client::pairing::{KeyPair, Name, PublicKey};
use jetkvm_desktop_client::session::{self, Acquaintance, ConnectError, Expected, PairedAt};
use tokio::task::JoinHandle;

use super::{
    Before, Folder, Forgotten, KnownBy, KnownKey, PairFailure, PairOptions, PairedComputer, Partner,
};
use crate::connection::error_chain;

/// The keys that this viewer has and knows.
///
/// It reads its folder anew each time, as another viewer may have paired meanwhile.
#[derive(Debug, Clone)]
pub struct Keyring {
    folder: Folder,
    /// The keys of computers in the settings.
    declared: Vec<PublicKey>,
    settings: PathBuf,
}

impl Keyring {
    pub fn new(folder: Folder, declared: Vec<PublicKey>, settings: PathBuf) -> Self {
        Self {
            folder,
            declared,
            settings,
        }
    }

    /// Returns one with its own folder at `path` that knows the computers with these keys.
    #[cfg(test)]
    pub fn for_test(path: &std::path::Path, declared: Vec<PublicKey>) -> Self {
        Self::new(Folder::for_test(path), declared, "config.toml".into())
    }

    /// Returns the key pair of this viewer, which it makes when there is none yet.
    ///
    /// # Errors
    ///
    /// Fails when its file does not work.
    pub fn own(&self) -> eyre::Result<Arc<KeyPair>> {
        self.folder.key()
    }

    /// Returns what a connection needs to be known where this is `expected`, and to replace whom the
    /// user agreed to.
    ///
    /// What is broken is left out, as it may not matter there; [`Self::check`] says what it is.
    pub async fn acquaintance(
        &self,
        expected: Expected,
        take_over: Option<Occupied>,
    ) -> Acquaintance {
        // One key alone is expected or none counts, whatever else this viewer knows.
        let (needs_own, needs_known) = match expected {
            Expected::JetKvm => (false, false),
            Expected::Computer(Some(_)) => (true, false),
            Expected::Any | Expected::Computer(None) => (true, true),
        };
        let read = self.on_disk(move |keyring| {
            let own = needs_own.then(|| keyring.own().ok()).flatten();
            let paired = needs_known.then(|| keyring.folder.paired().ok()).flatten();
            Ok((own, paired.unwrap_or_default()))
        });
        let (own, paired) = read.await.ok().and_then(Result::ok).unwrap_or_default();
        let paired = paired.into_iter().map(|computer| computer.key);
        Acquaintance {
            own,
            known: self.declared.iter().copied().chain(paired).collect(),
            take_over,
        }
    }

    /// Finds out whether the files of this viewer work.
    ///
    /// # Errors
    ///
    /// Fails with what does not.
    pub async fn check(&self) -> eyre::Result<()> {
        let read = self.on_disk(|keyring| {
            keyring.own()?;
            keyring.folder.paired()?;
            Ok(())
        });
        read.await?
    }

    /// Remembers that the computer with this key proved it at `address`, if a code paired it.
    pub fn remember(&self, key: PublicKey, address: DeviceAddress) {
        self.on_disk(move |keyring| {
            let remembered = keyring.folder.remember(&key, &address);
            if let Err(err) = &remembered {
                tracing::warn!("the new address of the computer is not saved: {err:#}");
            }
            remembered
        });
    }

    /// Returns `key` with what made it known, of which the settings count first.
    pub fn known(&self, key: PublicKey) -> KnownKey {
        let by = if self.declared.contains(&key) {
            KnownBy::Settings {
                file: self.settings.clone(),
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
        let own = self.on_disk(|keyring| {
            keyring.folder.paired()?;
            keyring.own()
        });
        let own = own.await.map_err(eyre::Report::from).flatten();
        let own = own.map_err(|err| failure(&err))?;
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
                | ConnectError::Resolve { .. }
                | ConnectError::Connect(_)
                | ConnectError::Timeout),
            ) => PairFailure::NoAnswer(error_chain(&err)),
            session::PairError::Connect(err) => PairFailure::Other(error_chain(&err)),
        })?;
        let PairedAt { computer, address } = paired;
        // The others may be anybody's, and count only after the one where it proved itself.
        let others = addresses.into_iter().filter(|other| *other != address);
        let computer = PairedComputer {
            name: computer.name().clone(),
            key: computer.key(),
            addresses: std::iter::once(address.clone()).chain(others).collect(),
        };
        let saved = self.on_disk({
            let computer = computer.clone();
            move |keyring| keyring.folder.save(computer, replaces)
        });
        let saved = saved.await.map_err(eyre::Report::from).flatten();
        saved.map_err(|err| failure(&err))?;
        Ok(computer)
    }

    /// Forgets the key that a code made known.
    ///
    /// # Errors
    ///
    /// Fails when the list of the paired computers cannot be read or saved.
    pub fn forget(&self, key: &PublicKey) -> eyre::Result<Forgotten> {
        self.folder.forget(key)?;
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
        let gone = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = gone.local_addr()?.to_string();
        drop(gone);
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
}
