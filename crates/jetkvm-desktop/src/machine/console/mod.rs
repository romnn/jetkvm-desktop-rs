//! The local terminal, handed over to a shell on the target: every key goes through as the
//! bytes a terminal sends for it, and the shell's escape sequences take effect.

use std::io::{self, Write as _};

cfg_select! {
    windows => {
        mod windows;
        use windows::RawMode;
        pub use windows::{Ending, read};
    }
    _ => {
        mod unix;
        use unix::RawMode;
        pub use unix::{Ending, read};
    }
}

/// Turns off what the target's programs can have turned on in the terminal.
///
/// They do so themselves when they end, but not when the session is cut off. The keys and the
/// mouse would then reach the local shell, and the next one on the target, as sequences that they
/// do not expect.
const TAKE_BACK: &str = concat!(
    // The screen of an editor. Leaving it also moves the cursor to where it was when a program
    // last entered it, which may be long ago. Entering it first makes that the current place,
    // and changes nothing inside an editor.
    "\x1b[?1049h\x1b[?1049l",
    // The cursor is visible, and the text plain.
    "\x1b[?25h\x1b[m",
    // The cursor keys and the keypad send what they do by default.
    "\x1b[?1l\x1b>",
    // Nothing tells of the mouse, of the focus or of what is pasted.
    "\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?1004l\x1b[?2004l",
    // Keys are text again, and not what vim, fish or the terminal of Windows asks for instead.
    "\x1b[>4m\x1b[=0u\x1b[?9001l",
);

/// The terminal in raw mode, until this is dropped.
pub struct RawConsole {
    _mode: RawMode,
}

impl RawConsole {
    pub fn enter() -> io::Result<Self> {
        Ok(Self {
            _mode: RawMode::enter()?,
        })
    }
}

impl Drop for RawConsole {
    fn drop(&mut self) {
        // The raw mode ends after this, and on Windows only that one takes sequences for sure.
        let mut stdout = io::stdout();
        let written = stdout.write_all(TAKE_BACK.as_bytes());
        if let Err(err) = written.and_then(|()| stdout.flush()) {
            tracing::warn!(%err, "restoring the terminal failed");
        }
    }
}
