use std::io::{self, Read as _};

use tokio::signal::unix::{SignalKind, signal};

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

/// Waits for what is typed next and returns it, empty once the terminal is gone.
pub fn read() -> io::Result<Vec<u8>> {
    let mut typed = vec![0; 4096];
    let length = io::stdin().read(&mut typed)?;
    typed.truncate(length);
    Ok(typed)
}

/// Waits until `kill` asks the process to end, which would leave the terminal in raw mode.
pub async fn told_to_end() -> io::Result<()> {
    signal(SignalKind::terminate())?.recv().await;
    Ok(())
}
