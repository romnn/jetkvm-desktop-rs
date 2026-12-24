//! Which copy of the program has the TVs.
//!
//! The copies share the files that say who is paired, and one TV plays at a time, so only one of
//! them has anything to do with the TVs.

use std::fs::{File, TryLockError};
use std::path::PathBuf;
use std::time::Duration;

use crate::report::Report;

/// How long to wait before trying again while another copy has the TVs.
const RETRY: Duration = Duration::from_secs(2);

/// The lock of the copy that has the TVs, which the system lets go of when that copy ends.
pub(crate) struct Claim {
    path: PathBuf,
    is_held: bool,
    lock: Option<File>,
}

impl Claim {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            is_held: false,
            lock: None,
        }
    }

    /// Takes the TVs unless another copy has them; returns whether this one has them now.
    pub(crate) fn take(&mut self) -> bool {
        if !self.is_held {
            match self.lock() {
                Ok(file) => self.lock = Some(file),
                Err(TryLockError::WouldBlock) => return false,
                // No other copy is to blame, so this one goes on, and whatever is wrong with the
                // folder shows when the files with the paired TVs are used.
                Err(TryLockError::Error(err)) => {
                    let path = self.path.display();
                    tracing::warn!(%err, %path, "the TVs cannot be kept to one window");
                }
            }
            self.is_held = true;
        }
        true
    }

    fn lock(&self) -> Result<File, TryLockError> {
        if let Some(directory) = self.path.parent() {
            std::fs::create_dir_all(directory).map_err(TryLockError::Error)?;
        }
        let file = File::create(&self.path).map_err(TryLockError::Error)?;
        file.try_lock()?;
        Ok(file)
    }

    /// Waits until no other copy has the TVs and takes them, and reports while one has.
    pub(crate) async fn wait(&mut self, report: &Report<'_>) {
        loop {
            let is_taken = self.take();
            report.change(|status| status.is_elsewhere = !is_taken);
            if is_taken {
                return;
            }
            tokio::time::sleep(RETRY).await;
        }
    }

    /// Leaves the TVs to the other copies.
    pub(crate) fn release(&mut self) {
        self.is_held = false;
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
        assert_that!(one.take(), eq(true));
        assert_that!(one.take(), eq(true));
        assert_that!(other.take(), eq(false));
        one.release();
        assert_that!(other.take(), eq(true));
        assert_that!(one.take(), eq(false));
        Ok(())
    }
}
