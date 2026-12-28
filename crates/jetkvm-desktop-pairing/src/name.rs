//! What a viewer is called in the list of the service.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, de::Error as _};

/// The longest name, in bytes: a close frame has room for one.
const LONGEST: usize = 64;

/// A text that is no [`Name`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a name has 1 to {LONGEST} bytes and no control characters")]
pub struct NameError;

/// What a viewer is called, such as `laptop`: short, and safe to print on a terminal.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct Name(String);

impl Name {
    /// Takes `text` as a name, without the white space around it.
    ///
    /// # Errors
    ///
    /// Fails when nothing is left, or more than 64 bytes, or control characters are in it.
    pub fn new(text: &str) -> Result<Self, NameError> {
        let text = text.trim();
        let fits = (1..=LONGEST).contains(&text.len()) && !text.chars().any(char::is_control);
        fits.then(|| Self(text.to_owned())).ok_or(NameError)
    }

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Name {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Name {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(&String::deserialize(deserializer)?).map_err(D::Error::custom)
    }
}
