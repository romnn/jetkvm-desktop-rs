use std::io::{self, Read as _};

use tokio::signal::unix::{Signal, SignalKind, signal};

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
    loop {
        match io::stdin().read(&mut typed) {
            Ok(length) => {
                typed.truncate(length);
                return Ok(typed);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
}

/// The signals that ask the process to end, which would leave the terminal in raw mode.
///
/// In raw mode, Ctrl+C is a key like any other, and only another process sends an interrupt.
pub struct Ending {
    terminate: Signal,
    interrupt: Signal,
    hang_up: Signal,
}

impl Ending {
    pub fn listen() -> io::Result<Self> {
        Ok(Self {
            terminate: signal(SignalKind::terminate())?,
            interrupt: signal(SignalKind::interrupt())?,
            hang_up: signal(SignalKind::hangup())?,
        })
    }

    pub async fn wait(&mut self) {
        tokio::select! {
            _ = self.terminate.recv() => {}
            _ = self.interrupt.recv() => {}
            _ = self.hang_up.recv() => {}
        }
    }
}
