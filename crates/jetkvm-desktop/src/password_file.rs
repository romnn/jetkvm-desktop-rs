//! The file from which the viewer takes the password of a JetKVM.

use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use color_eyre::eyre::{self, WrapErr as _};

/// The file that a connection names, which is read anew for each login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswordFile(PathBuf);

impl PasswordFile {
    /// Returns the file `named` in the settings file at `settings`, from whose folder a relative path
    /// starts.
    pub fn named(named: &Path, settings: &Path) -> Self {
        Self(settings.with_file_name("").join(named))
    }

    /// Reads the password, without the line end after it.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read, has no password, or is open to other users.
    pub fn read(&self) -> eyre::Result<String> {
        let Self(path) = self;
        read(path).wrap_err_with(|| format!("reading the password in {} failed", path.display()))
    }
}

fn read(path: &Path) -> eyre::Result<String> {
    let mut file = File::open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let others = file.metadata()?.permissions().mode() & 0o077;
        eyre::ensure!(
            others == 0,
            "other users may read it, which `chmod 600` ends"
        );
    }
    let mut password = String::new();
    file.read_to_string(&mut password)?;
    if password.ends_with('\n') {
        password.pop();
        if password.ends_with('\r') {
            password.pop();
        }
    }
    eyre::ensure!(!password.is_empty(), "it is empty");
    Ok(password)
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    fn write(path: &Path, text: &str) -> std::io::Result<()> {
        let mut options = File::options();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        std::io::Write::write_all(&mut options.open(path)?, text.as_bytes())
    }

    /// Only the line end that an editor or `echo` writes is no part of the password.
    #[gtest]
    fn a_password_ends_before_its_line_end() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let file = PasswordFile::named(Path::new("jetkvm"), &folder.path().join("config.toml"));
        for (text, password) in [
            ("open sesame", "open sesame"),
            (" open sesame \n", " open sesame "),
            ("open sesame\r\n", "open sesame"),
            ("open sesame\n\n", "open sesame\n"),
        ] {
            write(&folder.path().join("jetkvm"), text)?;
            expect_that!(file.read()?, eq(password), "{text:?}");
        }
        write(&folder.path().join("jetkvm"), "\n")?;
        expect_that!(file.read(), err(displays_as(contains_substring("jetkvm"))));
        Ok(())
    }

    /// A file that other users may read is refused, as `ssh` refuses such a key.
    #[cfg(unix)]
    #[gtest]
    fn a_file_for_everybody_is_refused() -> eyre::Result<()> {
        use std::os::unix::fs::PermissionsExt as _;

        let folder = tempfile::tempdir()?;
        let path = folder.path().join("jetkvm");
        write(&path, "open sesame\n")?;
        let file = PasswordFile::named(&path, Path::new("elsewhere/config.toml"));
        for (mode, is_read) in [(0o600, true), (0o400, true), (0o640, false), (0o604, false)] {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))?;
            expect_that!(file.read().is_ok(), eq(is_read), "{mode:o}");
        }
        Ok(())
    }
}
