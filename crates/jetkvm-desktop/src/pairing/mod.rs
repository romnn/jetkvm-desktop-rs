//! Pairing with a computer, and the computers that this viewer knows by their keys.
//!
//! See [ADR 38](../../../../adr/0038-each-side-knows-the-other-by-its-key.md).

mod folder;
mod keyring;

use std::path::PathBuf;

use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::pairing::{Code, PublicKey};

pub use self::folder::{Folder, PairedComputer};
pub use self::keyring::Keyring;

/// What made the key of a computer known to this viewer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KnownBy {
    /// A code, after which this viewer saved the key by itself.
    Code,
    /// A line in this `file`, which only the user changes.
    Settings { file: PathBuf },
}

/// The key that a computer has to prove.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownKey {
    pub key: PublicKey,
    pub by: KnownBy,
}

/// Why a code is asked for once more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// The computer was paired, and does not know this viewer any more.
    Forgotten,
    /// The code was wrong.
    Wrong,
    /// The computer shows none now: there was none, or its time or its tries are over.
    NoneShown,
    /// The computer did not answer, so the code may still be valid.
    NoAnswer,
}

/// What came of forgetting a computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Forgotten {
    /// This viewer does not know it any more.
    Removed,
    /// It stays known by a line in this `file`, which only the user changes.
    Settings { file: PathBuf },
}

/// Whom to pair with, by a code that it shows.
#[derive(Debug, Clone)]
pub struct PairOptions {
    /// Where it may be reached, of which the next one counts only when one cannot be.
    pub addresses: Vec<DeviceAddress>,
    pub code: Code,
    /// The key that the user no longer expects there, which goes once the new one is saved.
    pub replaces: Option<PublicKey>,
}

/// Why this viewer and a computer are not paired.
#[derive(Debug, thiserror::Error)]
pub enum PairFailure {
    /// The code is wrong, or somebody sits in between.
    #[error("the code is wrong")]
    WrongCode,
    /// The computer shows no code now.
    #[error("the computer shows no code now")]
    NoneShown,
    /// Nothing answers at any of its addresses, for this reason.
    #[error("{0}")]
    NoAnswer(String),
    /// Anything else, in words for the user.
    #[error("{0}")]
    Other(String),
}
