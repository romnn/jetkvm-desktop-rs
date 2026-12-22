use std::io;

use crossterm_winapi::{ConsoleMode, Handle};

const ENABLE_PROCESSED_INPUT: u32 = 0x0001;
const ENABLE_LINE_INPUT: u32 = 0x0002;
const ENABLE_ECHO_INPUT: u32 = 0x0004;
const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x0200;
const ENABLE_PROCESSED_OUTPUT: u32 = 0x0001;
const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;

/// The console in raw mode, with escape sequences both ways, until this is dropped.
pub struct RawConsole {
    input: SavedMode,
    output: SavedMode,
}

/// A console handle's mode, and what it was before.
struct SavedMode {
    mode: ConsoleMode,
    before: u32,
}

impl SavedMode {
    fn change(handle: Handle, change: impl FnOnce(u32) -> u32) -> io::Result<Self> {
        let mode = ConsoleMode::from(handle);
        let before = mode.mode()?;
        mode.set_mode(change(before))?;
        Ok(Self { mode, before })
    }

    fn restore(&self) {
        if let Err(err) = self.mode.set_mode(self.before) {
            tracing::warn!(%err, "restoring the console failed");
        }
    }
}

impl RawConsole {
    pub fn enter() -> io::Result<Self> {
        let input = SavedMode::change(Handle::current_in_handle()?, |mode| {
            mode & !(ENABLE_PROCESSED_INPUT | ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT)
                | ENABLE_VIRTUAL_TERMINAL_INPUT
        })?;
        let output = SavedMode::change(Handle::current_out_handle()?, |mode| {
            mode | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING
        })
        .inspect_err(|_| input.restore())?;
        Ok(Self { input, output })
    }
}

impl Drop for RawConsole {
    fn drop(&mut self) {
        self.output.restore();
        self.input.restore();
    }
}
