use std::io;

use crossterm_winapi::{ConsoleMode, Handle};
use tokio::signal::windows::{CtrlBreak, ctrl_break};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Console::ReadConsoleW;

const ENABLE_PROCESSED_INPUT: u32 = 0x0001;
const ENABLE_LINE_INPUT: u32 = 0x0002;
const ENABLE_ECHO_INPUT: u32 = 0x0004;
const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x0200;
const ENABLE_PROCESSED_OUTPUT: u32 = 0x0001;
const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;

/// The console in raw mode, with escape sequences both ways, until this is dropped.
pub struct RawConsole {
    _output: SavedMode,
    _input: SavedMode,
}

/// A console handle in another mode, until this is dropped.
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
}

impl Drop for SavedMode {
    fn drop(&mut self) {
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
        })?;
        Ok(Self {
            _output: output,
            _input: input,
        })
    }
}

/// Waits for what is typed next and returns it as UTF-8.
///
/// The standard library's stdin takes Ctrl+Z for the end of the input, which here belongs to
/// the shell.
#[expect(
    unsafe_code,
    reason = "only the raw Win32 call reads the console without that rule"
)]
pub fn read() -> io::Result<Vec<u8>> {
    let console = Handle::current_in_handle()?;
    let mut typed = Vec::new();
    // A character outside the basic plane is two units, which two reads may split.
    while matches!(typed.last(), None | Some(0xd800..=0xdbff)) {
        let mut units = [0_u16; 1024];
        let mut length = 0;
        // SAFETY: `console` is open until the end of this function, `units` has room for the
        // 1024 units asked for, and it and `length` outlive the call.
        unsafe {
            ReadConsoleW(
                HANDLE((*console).cast()),
                units.as_mut_ptr().cast(),
                1024,
                &raw mut length,
                None,
            )
        }?;
        typed.extend(
            units
                .iter()
                .take(usize::try_from(length).unwrap_or_default()),
        );
    }
    Ok(String::from_utf16_lossy(&typed).into_bytes())
}

/// Ctrl+Break, which ends a process even in raw mode and would leave the console so.
pub struct Ending(CtrlBreak);

impl Ending {
    pub fn listen() -> io::Result<Self> {
        Ok(Self(ctrl_break()?))
    }

    pub async fn wait(&mut self) {
        let Self(ctrl_break) = self;
        ctrl_break.recv().await;
    }
}
