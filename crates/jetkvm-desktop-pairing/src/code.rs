//! The code that a computer shows and a person types.

use std::fmt;
use std::str::FromStr;

use rand::Rng as _;
use rand::rngs::OsRng;
use zeroize::Zeroizing;

const DIGITS: usize = 8;

/// A text that is no [`Code`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a code has {DIGITS} digits")]
pub struct CodeError;

/// Eight digits that introduce one viewer.
///
/// It is wiped from memory when it is dropped, and [`fmt::Debug`] does not show it.
#[derive(Clone)]
pub struct Code(Zeroizing<String>);

impl Code {
    /// Makes a new one from the random numbers of the system.
    ///
    /// # Panics
    ///
    /// Panics when the system has no random numbers.
    #[must_use]
    pub fn random() -> Self {
        let number = OsRng.gen_range(0..10_u32.pow(8));
        Self(Zeroizing::new(format!("{number:08}")))
    }

    /// The digits alone.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Spaces and dashes do not count, as people group the digits, and neither does the end of a line.
impl FromStr for Code {
    type Err = CodeError;

    fn from_str(text: &str) -> Result<Self, CodeError> {
        let mut digits = Zeroizing::new(String::with_capacity(DIGITS));
        for character in text.trim_end().chars() {
            match character {
                ' ' | '-' => {}
                '0'..='9' if digits.len() < DIGITS => digits.push(character),
                _ => return Err(CodeError),
            }
        }
        if digits.len() < DIGITS {
            return Err(CodeError);
        }
        Ok(Self(digits))
    }
}

impl fmt::Debug for Code {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Code(…)")
    }
}
