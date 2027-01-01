//! `jetkvm-desktop machine terminal`: the target's shell, through OS Services, in the local
//! terminal.

use std::io::{IsTerminal as _, Write as _};
use std::time::Duration;

use color_eyre::eyre::{self, WrapErr as _};
use jetkvm_desktop_client::discovery::Kind;
use jetkvm_desktop_client::guest::{
    Terminal, TerminalOutput, TerminalReader, TerminalWriter, set_video_paused,
};
use jetkvm_desktop_client::session::Session;
use jetkvm_desktop_client::state::DeviceState;
use tokio::sync::mpsc;

use super::command;
use super::console::{self, Ending, RawConsole};
use crate::config::Target;
use crate::guest::Services;
use crate::terminal_password;

/// How long the device may take to say that the target offers a terminal.
const OFFER_TIMEOUT: Duration = Duration::from_secs(5);

/// How often the local terminal's size is compared with the shell's.
const RESIZE_INTERVAL: Duration = Duration::from_millis(250);

/// The reads from the local terminal that may wait for the network before it is read no
/// further.
const INPUT_QUEUE: usize = 16;

/// Runs the shell of the machine behind the device `target` in the local terminal until it ends.
///
/// The device may be OS Services on the machine itself.
/// For a saved connection with both addresses, the terminal uses the JetKVM.
/// A window using the direct connection stays connected.
///
/// # Errors
///
/// Fails without a terminal on stdin and stdout, when the device cannot be reached, when the target
/// offers no shell, or when the session ends before the shell does.
pub fn run(
    target: &Target,
    take_over: bool,
    runtime: &tokio::runtime::Runtime,
) -> eyre::Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        eyre::bail!("A terminal is required on stdin and stdout.");
    }
    let session = command::open(target, terminal_password::prompt(), take_over, runtime)
        .wrap_err_with(|| format!("connecting to {} failed", target.route.name))?;
    let result = runtime.block_on(attach(&session));
    session.close();
    runtime.block_on(session.closed());
    let reason = result?;
    if !reason.is_empty() {
        eprintln!("{reason}");
    }
    Ok(())
}

/// Connects the local terminal to a new shell, and returns why the shell ended, as far as the
/// device says.
async fn attach(session: &Session) -> eyre::Result<String> {
    wait_for_offer(session).await?;
    // Nobody watches a JetKVM's video in this session, which may last for hours.
    let has_jetkvm = session.device_state().borrow().video.guest_terminal;
    if has_jetkvm && let Err(err) = set_video_paused(session, true).await {
        tracing::debug!(%err, "the JetKVM keeps encoding video beside the terminal");
    }
    let size = Size::of_terminal()?;
    let mut terminal = Terminal::open(session, size.rows, size.columns)
        .await
        .wrap_err("opening the computer's shell failed")?;
    let mut ending = Ending::listen().wrap_err("listening for signals failed")?;
    // From here on the shell reads every key, and the local terminal is restored however this
    // ends.
    let _raw = RawConsole::enter().wrap_err("preparing the terminal failed")?;
    let input = read_input()?;
    let (writer, reader) = terminal.split();
    tokio::select! {
        reason = show_output(reader) => reason,
        sent = send_input(&writer, input, size) => sent.map(|()| String::new()),
        () = ending.wait() => Ok(String::new()),
    }
}

/// Waits until the device reports that the target offers a terminal.
async fn wait_for_offer(session: &Session) -> eyre::Result<()> {
    // OS Services may still connect to a JetKVM, while the first report of a computer is final.
    let is_final = |state: &DeviceState| match session.kind() {
        Kind::JetKvm => state.video.offers_terminal(),
        Kind::Computer => !state.video.source.is_empty(),
    };
    let mut states = session.device_state();
    let reported = tokio::time::timeout(OFFER_TIMEOUT, states.wait_for(is_final));
    if reported.await.is_err() {
        tracing::debug!("the computer offers no terminal in time");
    }
    let video = states.borrow().video.clone();
    if video.offers_terminal() {
        return Ok(());
    }
    let problem = Services::of(&video).problem();
    eyre::bail!(problem.unwrap_or_else(|| {
        match session.kind() {
            Kind::Computer => {
                "OS Services on the computer offers no terminal: its settings have to say \
                 allow-terminal = true"
            }
            // It does not say which of the two allows none.
            Kind::JetKvm => {
                "OS Services on the computer offers no terminal: look whether the JetKVM's settings \
                 allow it, and whether those of OS Services say allow-terminal = true"
            }
        }
        .into()
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Size {
    rows: u16,
    columns: u16,
}

impl Size {
    fn of_terminal() -> eyre::Result<Self> {
        let (columns, rows) =
            crossterm::terminal::size().wrap_err("reading the terminal's size failed")?;
        Ok(Self { rows, columns })
    }
}

/// Reads the local terminal on a thread of its own, as such a read cannot be cancelled; the
/// thread ends with the process.
fn read_input() -> eyre::Result<mpsc::Receiver<std::io::Result<Vec<u8>>>> {
    let (sender, input) = mpsc::channel(INPUT_QUEUE);
    std::thread::Builder::new()
        .name("terminal input".into())
        .spawn(move || {
            loop {
                let typed = console::read();
                let more = typed.as_ref().is_ok_and(|typed| !typed.is_empty());
                if sender.blocking_send(typed).is_err() || !more {
                    return;
                }
            }
        })
        .wrap_err("starting to read the terminal failed")?;
    Ok(input)
}

/// Sends what is typed and every change of the terminal's size, until the local terminal goes
/// away.
async fn send_input(
    writer: &TerminalWriter<'_>,
    mut input: mpsc::Receiver<std::io::Result<Vec<u8>>>,
    mut size: Size,
) -> eyre::Result<()> {
    let mut resize = tokio::time::interval(RESIZE_INTERVAL);
    loop {
        let sent = tokio::select! {
            bytes = input.recv() => {
                let Some(bytes) = bytes else {
                    return Ok(());
                };
                let bytes = bytes.wrap_err("reading the terminal failed")?;
                writer.write(&bytes).await
            }
            _ = resize.tick() => {
                let Ok(current) = Size::of_terminal() else {
                    continue;
                };
                if current == size {
                    continue;
                }
                size = current;
                writer.resize(size.rows, size.columns).await
            }
        };
        if sent.is_err() {
            // The shell ended, and its output says why.
            std::future::pending::<()>().await;
        }
    }
}

/// Writes the shell's output to the local terminal until the shell ends, and returns why.
async fn show_output(mut reader: TerminalReader<'_>) -> eyre::Result<String> {
    // Not locked between two outputs, as the log goes there too.
    let mut stdout = std::io::stdout();
    while let Some(output) = reader.recv().await {
        match output {
            TerminalOutput::Bytes(bytes) => stdout
                .write_all(bytes.bytes())
                .and_then(|()| stdout.flush())
                .wrap_err("writing to the terminal failed")?,
            TerminalOutput::Closed(reason) => return Ok(reason),
            TerminalOutput::SessionEnded(reason) => eyre::bail!("the session ended: {reason}"),
        }
    }
    Ok(String::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt as _;
    use googletest::prelude::*;
    use jetkvm_desktop_client::session::{Cipher, Destination};
    use jetkvm_desktop_device::{Computer, Device, DeviceOptions};
    use serde_json::json;

    use super::command::Attempt;
    use crate::pairing::Keyring;

    /// A computer that offers no terminal is not waited for, as it would have said so by then.
    #[gtest]
    #[tokio::test]
    async fn a_computer_refuses_at_once() -> googletest::Result<()> {
        let computer = Computer::default();
        let data = tempfile::tempdir()?;
        let keyring = Keyring::for_test(data.path(), vec![computer.key.public()]);
        let mut device = Device::start(DeviceOptions {
            computer: Some(computer),
            ..DeviceOptions::default()
        })
        .await?;
        let mut attempt = Attempt {
            destination: Destination::any(device.address().to_string().parse()?),
            cipher: Cipher::default(),
            login: None,
            password: None,
            replaces: None,
        };
        let (session, _events) = command::connect(&mut attempt, &keyring).await?;
        let viewer = device.accept().await.or_fail()?;
        let mut offer = std::pin::pin!(wait_for_offer(&session));
        expect_that!(offer.as_mut().now_or_never(), none());
        viewer.notify("videoInputState", &json!({"source": "guest"}));
        let mut states = session.device_state();
        states
            .wait_for(|state| !state.video.source.is_empty())
            .await?;
        expect_that!(
            offer.now_or_never(),
            some(err(displays_as(contains_substring("allow-terminal"))))
        );
        Ok(())
    }
}
