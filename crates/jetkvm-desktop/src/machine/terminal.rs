//! `jetkvm-desktop machine terminal`: the target's shell, through OS Services, in the local
//! terminal.

use std::io::{IsTerminal as _, Write as _};
use std::time::Duration;

use color_eyre::eyre::{self, WrapErr as _};
use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::guest::{
    Terminal, TerminalOutput, TerminalReader, TerminalWriter, pause_video,
};
use jetkvm_desktop_client::session::Session;
use tokio::sync::mpsc;

use super::command;
use super::console::{self, RawConsole};
use crate::guest::Services;

/// How long the device may take to say that the target offers a terminal.
const OFFER_TIMEOUT: Duration = Duration::from_secs(5);

/// How often the local terminal's size is compared with the shell's.
const RESIZE_INTERVAL: Duration = Duration::from_millis(250);

/// The reads from the local terminal that may wait for the network before it is read no
/// further.
const INPUT_QUEUE: usize = 16;

/// Runs the shell of the target at `address` in the local terminal until it ends.
///
/// # Errors
///
/// Fails without a terminal on stdin and stdout, when the device cannot be reached, or when the
/// target offers no shell.
pub fn run(address: &DeviceAddress, runtime: &tokio::runtime::Runtime) -> eyre::Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        eyre::bail!("the target's shell needs a terminal on stdin and stdout");
    }
    let session = command::open(address, true, runtime)
        .wrap_err_with(|| format!("connecting to {address} failed"))?;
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
    // Nobody watches the video of this session, which may last for hours.
    if let Err(err) = pause_video(session).await {
        tracing::debug!(%err, "the device keeps encoding video beside the terminal");
    }
    let size = Size::of_terminal()?;
    let mut terminal = Terminal::open(session, size.rows, size.columns)
        .await
        .wrap_err("opening the target's shell failed")?;
    // From here on the shell reads every key, and the local terminal is restored however this
    // ends.
    let _raw = RawConsole::enter().wrap_err("preparing the terminal failed")?;
    let input = read_input()?;
    let (writer, reader) = terminal.split();
    tokio::select! {
        reason = show_output(reader) => reason,
        () = send_input(&writer, input, size) => Ok(String::new()),
        told = console::told_to_end() => {
            told.wrap_err("waiting for the end of the command failed")?;
            Ok(String::new())
        }
    }
}

/// Waits until the device reports that the target offers a terminal.
async fn wait_for_offer(session: &Session) -> eyre::Result<()> {
    let mut states = session.device_state();
    let offered = tokio::time::timeout(
        OFFER_TIMEOUT,
        states.wait_for(|state| state.video.guest_terminal),
    )
    .await
    .is_ok_and(|offered| offered.is_ok());
    if offered {
        return Ok(());
    }
    let services = Services::of(&states.borrow().video);
    eyre::bail!(match services {
        Services::Off => "OS Services is off in the device's settings".to_owned(),
        Services::AwaitingApproval { fingerprint } => format!(
            "OS Services waits for approval on the target, for the device with the \
             fingerprint {fingerprint}"
        ),
        Services::NotConnected => "OS Services is not connected to the device".to_owned(),
        Services::Connected => "the target's OS Services offers no terminal".to_owned(),
    })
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
fn read_input() -> eyre::Result<mpsc::Receiver<Vec<u8>>> {
    let (sender, input) = mpsc::channel(INPUT_QUEUE);
    std::thread::Builder::new()
        .name("terminal input".into())
        .spawn(move || {
            loop {
                let typed = match console::read() {
                    Ok(typed) => typed,
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(err) => {
                        tracing::debug!(%err, "reading the terminal failed");
                        return;
                    }
                };
                if typed.is_empty() || sender.blocking_send(typed).is_err() {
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
    mut input: mpsc::Receiver<Vec<u8>>,
    mut size: Size,
) {
    let mut resize = tokio::time::interval(RESIZE_INTERVAL);
    loop {
        let sent = tokio::select! {
            bytes = input.recv() => {
                let Some(bytes) = bytes else {
                    return;
                };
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
        }
    }
    Ok(String::new())
}
