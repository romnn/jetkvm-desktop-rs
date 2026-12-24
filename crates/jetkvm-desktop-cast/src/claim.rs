//! Which copy of the program has the TVs.
//!
//! The copies share the files that say who is paired, and one TV plays at a time, so only one of
//! them has anything to do with the TVs.

use std::fs::{File, TryLockError};
use std::path::PathBuf;
use std::time::Duration;

use crate::{ClaimError, Event};

/// How long to wait before trying again while this copy cannot have the TVs.
const RETRY: Duration = Duration::from_secs(2);

/// What gives this copy of the program the TVs, which is the lock of a file.
///
/// The system lets go of the lock when the copy ends.
pub(crate) struct Claim {
    path: PathBuf,
    lock: Option<File>,
}

impl Claim {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path, lock: None }
    }

    /// Takes the TVs, unless this copy has them already.
    pub(crate) fn take(&mut self) -> Result<(), ClaimError> {
        if self.lock.is_none() {
            let lock = self.lock().map_err(|err| match err {
                TryLockError::WouldBlock => ClaimError::Elsewhere,
                TryLockError::Error(err) => ClaimError::Lock {
                    path: self.path.clone(),
                    reason: err.to_string(),
                },
            });
            self.lock = Some(lock?);
        }
        Ok(())
    }

    fn lock(&self) -> Result<File, TryLockError> {
        if let Some(directory) = self.path.parent() {
            std::fs::create_dir_all(directory).map_err(TryLockError::Error)?;
        }
        let file = File::create(&self.path).map_err(TryLockError::Error)?;
        file.try_lock()?;
        Ok(file)
    }

    /// Waits until this copy can have the TVs and takes them, and tells `events` why it cannot
    /// until then.
    pub(crate) async fn wait(&mut self, events: &dyn Fn(Event)) {
        let mut told = None;
        while let Err(err) = self.take() {
            if told.as_ref() != Some(&err) {
                events(Event::Waiting(err.clone()));
                told = Some(err);
            }
            tokio::time::sleep(RETRY).await;
        }
    }

    /// Leaves the TVs to the other copies.
    pub(crate) fn release(&mut self) {
        self.lock = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// One copy has the TVs at a time, and the next one gets them once that lets go.
    #[test]
    fn one_copy_has_the_tvs() -> googletest::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("folder").join("tv.lock");
        let (mut one, mut other) = (Claim::new(path.clone()), Claim::new(path));
        assert_that!(one.take(), ok(anything()));
        assert_that!(one.take(), ok(anything()));
        assert_that!(other.take(), err(eq(&ClaimError::Elsewhere)));
        one.release();
        assert_that!(other.take(), ok(anything()));
        assert_that!(one.take(), err(eq(&ClaimError::Elsewhere)));
        Ok(())
    }

    /// A copy that cannot lock the file does not have the TVs, as another one may.
    #[test]
    fn nobody_has_the_tvs_without_the_lock() -> googletest::Result<()> {
        let directory = tempfile::tempdir()?;
        // A directory is in the file's place.
        let mut claim = Claim::new(directory.path().to_owned());
        assert_that!(claim.take(), err(matches_pattern!(ClaimError::Lock { .. })));
        Ok(())
    }
}
