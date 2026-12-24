//! The pairings with the TVs that need no app, which tvpipe reads and writes through here.
//!
//! tvpipe reads all of them, changes its copy and writes that back, on threads of its own, and
//! minutes later when it waits for a PIN in between.
//! So each of its calls gets an access of its own, which ends when the user forgets the TVs:
//! nothing that began before brings one of them back.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use tvpipe::{Storage, StorageBackend};

/// The folder with this computer's identity to the TVs, and those it is paired with.
pub(crate) struct Pairings {
    folder: PathBuf,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// How often the user has forgotten the TVs.
    forgotten: u64,
    /// Whether the folder may still hold what the user has forgotten, as it could not be
    /// removed.
    stale: bool,
}

impl State {
    /// Removes the `folder` if it may still hold what the user has forgotten.
    fn clear(&mut self, folder: &Path) -> io::Result<()> {
        if self.stale {
            match std::fs::remove_dir_all(folder) {
                Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
                _ => self.stale = false,
            }
        }
        Ok(())
    }
}

impl Pairings {
    pub(crate) fn new(folder: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            folder,
            state: Mutex::default(),
        })
    }

    /// Returns the pairings for one call of tvpipe's, which has them until the user forgets the
    /// TVs.
    pub(crate) fn storage(self: &Arc<Self>) -> Storage {
        Storage::custom(self.access())
    }

    fn access(self: &Arc<Self>) -> Access {
        Access {
            pairings: Arc::clone(self),
            forgotten: self.state.lock().forgotten,
        }
    }

    /// Forgets every paired TV: at once where the folder can be removed, and before it is read
    /// again where not.
    ///
    /// Whatever tvpipe still does with the pairings it has read fails from here on.
    pub(crate) fn forget(&self) {
        let mut state = self.state.lock();
        state.forgotten += 1;
        state.stale = true;
        if let Err(err) = state.clear(&self.folder) {
            tracing::error!(
                ?err,
                "the TVs that need no app are not forgotten in their folder yet"
            );
        }
    }
}

/// The way of one call of tvpipe's to the pairings, which ends when the user forgets the TVs.
struct Access {
    pairings: Arc<Pairings>,
    /// How often the user had forgotten the TVs when it began.
    forgotten: u64,
}

impl Access {
    /// Reads or writes with `access`, while nothing else does and nobody forgets the TVs.
    fn with<R>(&self, access: impl FnOnce(&Path) -> io::Result<R>) -> io::Result<R> {
        let Pairings { folder, state } = &*self.pairings;
        let mut state = state.lock();
        if state.forgotten != self.forgotten {
            return Err(io::Error::other("the user has forgotten the TVs"));
        }
        state.clear(folder)?;
        access(folder)
    }
}

/// The file tvpipe's `item` is in, by the name tvpipe gives it in a folder of its own.
fn file(folder: &Path, item: &str) -> PathBuf {
    folder.join(format!("{item}.txt"))
}

impl StorageBackend for Access {
    fn load(&self, item: &str) -> io::Result<Option<String>> {
        self.with(|folder| match std::fs::read_to_string(file(folder, item)) {
            Ok(text) => Ok(Some(text)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        })
    }

    fn save(&self, item: &str, text: &str) -> io::Result<()> {
        self.with(|folder| crate::replace_file(&file(folder, item), text.as_bytes()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    const ITEM: &str = "credentials";

    /// tvpipe saves a pairing with all the others it read before it asked for the PIN, so one
    /// that is underway when the user forgets the TVs must not save itself after that.
    #[test]
    fn a_pairing_underway_cannot_save_itself_after_forgetting() -> googletest::Result<()> {
        let directory = tempfile::tempdir()?;
        let folder = directory.path().join("tvs");
        let pairings = Pairings::new(folder.clone());
        pairings.access().save(ITEM, "one TV")?;

        // It has read the pairings, and waits for its PIN.
        let underway = pairings.access();
        assert_that!(underway.load(ITEM)?, some(eq("one TV")));
        pairings.forget();
        assert_that!(folder.exists(), eq(false));

        // The PIN came, and the pairing saves what it read with what it added.
        assert_that!(underway.save(ITEM, "one TV, and another"), err(anything()));
        assert_that!(underway.load(ITEM), err(anything()));
        assert_that!(folder.exists(), eq(false));

        // What begins after that starts with no TV, and keeps what it pairs.
        let next = pairings.access();
        assert_that!(next.load(ITEM)?, none());
        next.save(ITEM, "a new TV")?;
        assert_that!(pairings.access().load(ITEM)?, some(eq("a new TV")));
        Ok(())
    }

    /// While the folder cannot be removed, nothing reads what may be in it, and it is removed
    /// before the first thing that does.
    #[test]
    fn forgotten_pairings_stay_forgotten() -> googletest::Result<()> {
        let directory = tempfile::tempdir()?;
        let folder = directory.path().join("tvs");
        let pairings = Pairings::new(folder.clone());
        // A file is in the folder's place, which is not removed as a folder.
        std::fs::write(&folder, "")?;
        pairings.forget();
        assert_that!(pairings.access().load(ITEM), err(anything()));
        assert_that!(pairings.access().save(ITEM, "a new TV"), err(anything()));

        std::fs::remove_file(&folder)?;
        assert_that!(pairings.access().load(ITEM)?, none());
        pairings.access().save(ITEM, "a new TV")?;
        assert_that!(pairings.access().load(ITEM)?, some(eq("a new TV")));
        Ok(())
    }
}
