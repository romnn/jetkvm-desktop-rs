//! The password that a computer can ask for besides the key of a viewer.

use std::fmt;

use zeroize::Zeroizing;

/// The longest password, in bytes.
const LONGEST: usize = 1024;

/// A text that is no [`Password`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a password has 1 to {LONGEST} bytes")]
pub struct PasswordError;

/// The password of a computer, as somebody typed it.
///
/// It is wiped from memory when it is dropped, and [`fmt::Debug`] does not show it.
#[derive(Clone)]
pub struct Password(Zeroizing<String>);

impl Password {
    /// Takes `text` as a password, as it is.
    ///
    /// # Errors
    ///
    /// Fails when it is empty, or has more than 1024 bytes.
    pub fn new(text: &str) -> Result<Self, PasswordError> {
        let fits = (1..=LONGEST).contains(&text.len());
        fits.then(|| Self(Zeroizing::new(text.to_owned())))
            .ok_or(PasswordError)
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Password(…)")
    }
}
