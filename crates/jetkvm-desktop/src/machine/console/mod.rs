//! The local terminal, handed over to a shell on the target: every key goes through as the
//! bytes a terminal sends for it, and the shell's escape sequences take effect.

cfg_select! {
    windows => {
        mod windows;
        pub use windows::{RawConsole, read, told_to_end};
    }
    _ => {
        mod unix;
        pub use unix::{RawConsole, read, told_to_end};
    }
}
