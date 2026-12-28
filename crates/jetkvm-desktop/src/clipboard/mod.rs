//! Reads the local clipboard's text together with the marks that password managers put on a secret.
//!
//! No crate does: `arboard` sets the marks but does not read them, and others read the text in a
//! step of its own, when the clipboard may hold another one already.

cfg_select! {
    target_os = "linux" => {
        mod linux;
        pub use linux::Reader;
    }
    target_os = "macos" => {
        mod macos;
        pub use macos::Reader;
    }
    windows => {
        mod windows;
        pub use windows::Reader;
    }
}

/// What a clipboard says it holds.
pub enum Held {
    /// Nothing at all, not even a picture or files.
    Nothing,
    /// Its text, which is empty while it holds something else.
    Text(String),
    /// A text that is too long to share.
    TooLong,
    /// A password, which it keeps to itself.
    Withheld,
    /// What could not be read, and may be a password.
    Unknown,
}

impl Held {
    /// Returns its text, if it has one.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            Self::Nothing | Self::TooLong | Self::Withheld | Self::Unknown => None,
        }
    }
}
