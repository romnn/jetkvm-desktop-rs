//! The pairings with the TVs that need no app, which tvpipe reads and writes through here.
//!
//! tvpipe reads all of them, changes its copy and writes that back, on threads of its own, and
//! minutes later when it waits for a PIN in between.
//! So each of its calls gets an access of its own, which ends when the user forgets the TVs or
//! this copy of the program leaves them to another: nothing that began before brings a TV back.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use tvpipe::{Storage, StorageBackend};

/// The folder with this computer's identity to the TVs, and those it is paired with.
pub(crate) struct Pairings {
    folder: PathBuf,
    /// How often every access there was has ended.
    ended: Mutex<u64>,
}

impl Pairings {
    pub(crate) fn new(folder: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            folder,
            ended: Mutex::default(),
        })
    }

    /// Returns the pairings for one call of tvpipe's.
    pub(crate) fn storage(self: &Arc<Self>) -> Storage {
        Storage::custom(self.access())
    }

    fn access(self: &Arc<Self>) -> Access {
        Access {
            pairings: Arc::clone(self),
            ended: *self.ended.lock(),
        }
    }

    /// Forgets every paired TV, unless the folder cannot be removed.
    ///
    /// Whatever tvpipe still does with the pairings it has read fails from here on.
    pub(crate) fn forget(&self) -> io::Result<()> {
        let mut ended = self.ended.lock();
        *ended += 1;
        match std::fs::remove_dir_all(&self.folder) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        }
    }

    /// Ends every access there is, as another copy of the program may have the TVs from here on.
    pub(crate) fn end_accesses(&self) {
        *self.ended.lock() += 1;
    }
}

/// The way of one call of tvpipe's to the pairings.
struct Access {
    pairings: Arc<Pairings>,
    /// How often every access had ended when it began.
    ended: u64,
}

impl Access {
    /// Reads or writes with `access`, unless this one has ended.
    fn with<R>(&self, access: impl FnOnce(&Path) -> io::Result<R>) -> io::Result<R> {
        let Pairings { folder, ended } = &*self.pairings;
        let ended = ended.lock();
        if *ended != self.ended {
            return Err(io::Error::other("the pairings are not to be used any more"));
        }
        // tvpipe tells of it as of any other failure, such as one of the network.
        access(folder)
            .inspect_err(|err| tracing::error!(?err, "the pairings of the TVs cannot be used"))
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
        pairings.forget()?;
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
}
