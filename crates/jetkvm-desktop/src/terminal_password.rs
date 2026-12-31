//! The passwords that a command asks for in the terminal, and the commands that set the one of this viewer.

use std::io::IsTerminal as _;
use std::sync::Arc;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use indoc::formatdoc;
use jetkvm_desktop_client::pairing::KeyPair;
use zeroize::Zeroizing;

use crate::pairing::{Folder, Key, KeyFile, Unlocked};

/// What a command calls the password of this viewer, unlike that of a computer or a JetKVM.
const OWN: &str = "Password of the viewer on this computer: ";

/// Asks for a password with this text, and returns what the user typed.
pub type Prompt<'a> = &'a dyn Fn(&str) -> std::io::Result<Zeroizing<String>>;

/// Returns what asks on the terminal and shows nothing of what is typed, or nothing where nobody types.
pub fn prompt() -> Option<Prompt<'static>> {
    let ask: Prompt<'static> = &|text| rpassword::prompt_password(text).map(Zeroizing::new);
    std::io::stdin().is_terminal().then_some(ask)
}

/// Returns what the user types after this `text`.
///
/// # Errors
///
/// Fails when the terminal does.
pub fn ask(prompt: Prompt<'_>, text: &str) -> eyre::Result<Zeroizing<String>> {
    prompt(text).wrap_err("reading the password failed")
}

/// Asks for the password of this viewer.
fn ask_for_own(prompt: Option<Prompt<'_>>) -> eyre::Result<Zeroizing<String>> {
    let prompt = prompt.ok_or_eyre(
        "the viewer on this computer has a password, which this command asks for on a terminal",
    )?;
    ask(prompt, OWN)
}

/// Opens the `key` of this viewer, for which it asks for the password if there is one.
///
/// # Errors
///
/// Fails when the password does not open it, or there is one and no terminal to ask on.
pub fn open(key: Key, prompt: Option<Prompt<'_>>) -> eyre::Result<Unlocked> {
    match key {
        Key::Open(unlocked) => Ok(unlocked),
        Key::Locked(locked) => Ok(locked.open(&ask_for_own(prompt)?)?),
    }
}

/// Sets the password of this viewer in the place of the one it may have, and returns what to say about it.
///
/// # Errors
///
/// Fails when there is no terminal, the present password does not open the key, the new one is not typed alike
/// twice, or the key is a link or cannot be saved, after each of which everything is as before.
pub fn set(folder: &Folder, prompt: Option<Prompt<'_>>) -> eyre::Result<String> {
    let before = folder.key_to_change()?;
    let new = prompt.ok_or_eyre("there is no terminal to type the password on")?;
    let pair = match &before {
        Some(KeyFile::Encrypted(key)) => key.open(&ask_for_own(prompt)?)?,
        Some(KeyFile::Plain(pair)) => Arc::clone(pair),
        None => Arc::new(KeyPair::generate()),
    };
    let password = ask(new, "New password: ")?;
    eyre::ensure!(
        !password.is_empty(),
        "the new password is empty, so nothing has changed"
    );
    eyre::ensure!(
        password == ask(new, "New password again: ")?,
        "the two passwords are not the same, so nothing has changed"
    );
    folder.save_key(before.as_ref(), &pair, Some(&password))?;
    Ok(formatdoc! {"
        The password is set. The viewer on this computer asks for it each time that it starts.
        Nobody can recover it if you forget it. To start over, remove this viewer from every computer that knows it, delete {}, and pair again, or put the new public key in the settings of those computers.",
        folder.key_path().display()
    })
}

/// Removes the password of this viewer, and returns what to say about it.
///
/// # Errors
///
/// Fails when the password does not open the key, there is no terminal to ask for it, or the key is a link or
/// cannot be saved.
pub fn remove(folder: &Folder, prompt: Option<Prompt<'_>>) -> eyre::Result<&'static str> {
    let before = folder.key_to_change()?;
    let Some(KeyFile::Encrypted(key)) = &before else {
        return Ok("The viewer on this computer has no password.");
    };
    let pair = key.open(&ask_for_own(prompt)?)?;
    folder.save_key(before.as_ref(), &pair, None)?;
    Ok("The password is removed, and the viewer on this computer starts without one.")
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::pairing::StaysLocked;
    use googletest::prelude::*;
    use jetkvm_desktop_client::pairing::PublicKey;

    /// Types these `answers`, one for each question, and returns what the command says or why it failed.
    fn typing<T>(
        answers: &[&str],
        command: impl FnOnce(Option<Prompt<'_>>) -> eyre::Result<T>,
    ) -> std::result::Result<T, String> {
        let left = RefCell::new(answers.iter());
        let prompt = |_: &str| {
            let answer = left.borrow_mut().next();
            answer
                .map(|answer| Zeroizing::new((*answer).to_owned()))
                .ok_or_else(|| std::io::Error::other("nothing more was to be asked"))
        };
        let done = command(Some(&prompt)).map_err(|err| format!("{err:#}"));
        expect_that!(left.borrow().len(), eq(0), "{answers:?}");
        done
    }

    /// Returns the public key that this password opens.
    fn opened(folder: &Folder, password: &str) -> std::result::Result<PublicKey, StaysLocked> {
        match Key::find(folder.clone()) {
            Ok(Key::Locked(locked)) => {
                let unlocked = locked.open(password)?;
                Ok(unlocked.pair().expect("a key").public())
            }
            _ => panic!("the key takes no password"),
        }
    }

    /// The first key is encrypted from the outset, stays the same with another password and without one, and
    /// a command that fails leaves the file as it was.
    #[gtest]
    fn a_password_comes_changes_and_goes() -> eyre::Result<()> {
        let data = tempfile::tempdir()?;
        let path = data.path().join("viewer");
        let folder = Folder::for_test(&path);
        let text = || std::fs::read_to_string(folder.key_path());

        // Nothing is written before both are the same.
        let set = |prompt: Option<Prompt<'_>>| super::set(&folder, prompt);
        expect_that!(
            typing(&["one", "two"], set),
            err(contains_substring("not the same"))
        );
        expect_that!(typing(&[""], set), err(contains_substring("is empty")));
        expect_that!(path.exists(), eq(false));

        let said = typing(&["open sesame", "open sesame"], set);
        expect_that!(said, ok(contains_substring("Nobody can recover it")));
        expect_that!(text()?, starts_with("-----BEGIN AGE ENCRYPTED FILE-----"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = folder.key_path().metadata()?.permissions().mode();
            expect_that!(mode & 0o777, eq(0o600));
        }
        let key = opened(&folder, "open sesame")?;

        // Another password
        let before = text()?;
        let remove = |prompt: Option<Prompt<'_>>| super::remove(&folder, prompt);
        let refused = "the password did not open the key";
        expect_that!(typing(&["open says me"], set), err(eq(refused)));
        expect_that!(typing(&["open says me"], remove), err(eq(refused)));
        expect_that!(text()?, eq(&before));
        expect_that!(
            typing(&["open sesame", "tulip", "tulip"], set),
            ok(anything())
        );
        expect_that!(
            opened(&folder, "open sesame"),
            err(eq(&StaysLocked::NotOpened))
        );
        expect_that!(opened(&folder, "tulip"), ok(eq(&key)));

        // None any more
        expect_that!(
            typing(&["tulip"], remove),
            ok(contains_substring("is removed"))
        );
        expect_that!(Unlocked::for_test(&path).pair()?.public(), eq(key));
        expect_that!(
            typing(&[], remove),
            ok(contains_substring("has no password"))
        );
        Ok(())
    }
}
