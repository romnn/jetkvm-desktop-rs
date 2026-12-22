use std::io;

/// The terminal in raw mode, until this is dropped.
pub struct RawConsole(());

impl RawConsole {
    pub fn enter() -> io::Result<Self> {
        crossterm::terminal::enable_raw_mode()?;
        Ok(Self(()))
    }
}

impl Drop for RawConsole {
    fn drop(&mut self) {
        if let Err(err) = crossterm::terminal::disable_raw_mode() {
            tracing::warn!(%err, "restoring the terminal failed; the command `reset` does it");
        }
    }
}
