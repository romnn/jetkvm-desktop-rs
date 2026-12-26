//! `jetkvm-desktop machine terminal`: the target's shell, through OS Services, in the local
//! terminal.

use std::io::{IsTerminal as _, Write as _};
use std::time::Duration;

use color_eyre::eyre::{self, WrapErr as _};
use jetkvm_desktop_client::discovery::Kind;
use jetkvm_desktop_client::guest::{
    Terminal, TerminalOutput, TerminalReader, TerminalWriter, set_video_paused,
};
use jetkvm_desktop_client::session::{Session, SessionEvent};
use jetkvm_desktop_client::state::VideoState;
use tokio::sync::mpsc;

use super::command;
use super::console::{self, Ending, RawConsole};
use crate::config::Target;
use crate::guest::Services;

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
pub fn run(target: &Target, runtime: &tokio::runtime::Runtime) -> eyre::Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        eyre::bail!("the target's shell needs a terminal on stdin and stdout");
    }
    let (session, mut events) = command::open(target, true, runtime)
        .wrap_err_with(|| format!("connecting to {} failed", target.address))?;
    let result = runtime.block_on(attach(&session));
    // The shell ends with the session, which tells why before it closes the shell's channel.
    while let Ok(event) = events.try_recv() {
        if let SessionEvent::Closed(reason) = event {
            eyre::bail!("the session ended: {reason}");
        }
    }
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
        tracing::debug!(%err, "the device keeps encoding video beside the terminal");
    }
    let size = Size::of_terminal()?;
    let mut terminal = Terminal::open(session, size.rows, size.columns)
        .await
        .wrap_err("opening the target's shell failed")?;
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
    // A JetKVM may still be waiting for the target's OS Services, while a computer's first report
    // is final.
    let is_final = |video: &VideoState| {
        video.offers_terminal() || session.kind() == Kind::Computer && !video.source.is_empty()
    };
    let mut states = session.device_state();
    let offered = tokio::time::timeout(
        OFFER_TIMEOUT,
        states.wait_for(|state| is_final(&state.video)),
    )
    .await
    .is_ok_and(|state| state.is_ok_and(|state| state.video.offers_terminal()));
    if offered {
        return Ok(());
    }
    let video = states.borrow().video.clone();
    eyre::bail!(match Services::of(&video) {
        Services::Off => "OS Services is off in the device's settings".to_owned(),
        Services::AwaitingApproval { fingerprint } => format!(
            "OS Services waits for approval on the target, for the device with the \
             fingerprint {fingerprint}"
        ),
        Services::NotConnected => "OS Services is not connected to the device".to_owned(),
        // Without a JetKVM in between, nothing reports the state of OS Services.
        Services::Connected if video.os_services.is_none() => {
            "OS Services on the target offers no terminal: it has to be started with --terminal, \
             which older versions lack"
                .to_owned()
        }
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
        }
    }
    Ok(String::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    use googletest::prelude::*;
    use jetkvm_desktop_client::address::DeviceAddress;
    use jetkvm_desktop_client::session::{Cipher, SessionOptions, VideoCodecs};
    use jetkvm_desktop_device::{Device, DeviceOptions};
    use serde_json::json;

    /// A computer that offers no terminal is not waited for, as it would have said so by then.
    #[gtest]
    #[tokio::test]
    async fn a_computer_refuses_at_once() -> googletest::Result<()> {
        let mut device = Device::start(DeviceOptions {
            computer: true,
            ..DeviceOptions::default()
        })
        .await?;
        let options = SessionOptions {
            address: DeviceAddress::from(device.address()),
            codecs: VideoCodecs {
                h265: true,
                h264: true,
            },
            video_from_computer: false,
            cipher: Cipher::default(),
            login: None,
            statistics: false,
            tap: None,
            silence_limit: None,
        };
        let (video, _) = std::sync::mpsc::sync_channel(1);
        let (session, _events) = Session::connect(options, video, None).await?;
        let viewer = device.accept().await.or_fail()?;
        viewer.notify("videoInputState", &json!({"source": "guest"}));
        let asked = Instant::now();
        expect_that!(
            wait_for_offer(&session).await,
            err(displays_as(contains_substring("--terminal")))
        );
        expect_that!(asked.elapsed(), lt(OFFER_TIMEOUT / 2));
        Ok(())
    }
}
