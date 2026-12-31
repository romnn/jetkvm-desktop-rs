//! Pairing with a computer, and the computers that this viewer knows by their keys.
//!
//! See [ADR 38](../../../../adr/0038-each-side-knows-the-other-by-its-key.md).

mod folder;
mod key;
mod keyring;

use std::path::PathBuf;

use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::pairing::{Code, PublicKey};

pub use self::folder::{Change, ChosenDisplay, Folder, PairedComputer};
pub use self::key::{Key, KeyFile, Locked, StaysLocked, Unlocked};
pub use self::keyring::{Failure, Keyring};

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

/// The computer to pair with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partner {
    /// Where it may be, of which each has a short head start on the next.
    pub addresses: Vec<DeviceAddress>,
    pub before: Before,
}

/// Whether this viewer knew the computer before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Before {
    Nothing,
    /// It has this key, and does not know the viewer any more.
    Same(PublicKey),
    /// The user no longer expects this key there, which goes once the new one is saved.
    Replaced(PublicKey),
}

impl Partner {
    /// Tries `address` after all others from now on.
    ///
    /// The code did not fit there, and either the user mistyped it or something else answered.
    pub fn leave_for_last(&mut self, address: DeviceAddress) {
        self.addresses.retain(|other| *other != address);
        self.addresses.push(address);
    }
}

/// How to pair with a computer.
#[derive(Debug, Clone)]
pub struct PairOptions {
    pub partner: Partner,
    /// What it shows.
    pub code: Code,
}

/// Why this viewer and a computer are not paired.
#[derive(Debug, thiserror::Error)]
pub enum PairFailure {
    /// The code is wrong, or somebody sits in between.
    #[error("the code is wrong")]
    WrongCode {
        /// Where it did not fit.
        at: DeviceAddress,
    },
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
