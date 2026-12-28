//! Exercises the OS Services features of a device end to end: the clipboard, the guest
//! terminal and a file drop.
//!
//! Usage: `cargo run --example guest -- <address>`
//!
//! It overwrites the target's clipboard briefly, if it can restore it, runs `echo` in a
//! terminal, and saves a small file in the target's Downloads folder.

mod common;

use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _};
use jetkvm_desktop_client::guest::{self, ClipboardStatus, Terminal, TerminalOutput};
use jetkvm_desktop_client::session::{
    Cipher, Destination, Session, SessionEvent, SessionOptions, VideoCodecs,
};

#[tokio::main]
async fn main() -> eyre::Result<()> {
    color_eyre::install()?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();
    let address = std::env::args()
        .nth(1)
        .ok_or_eyre("usage: guest <address>")?
        .parse()?;

    // Video is not needed; a closed receiver makes the session discard it.
    let (video, _) = std::sync::mpsc::sync_channel(1);
    let mut options = SessionOptions {
        cipher: Cipher::default(),
        destination: Destination::any(address),
        acquaintance: common::acquaintance()?,
        codecs: VideoCodecs {
            h265: true,
            h264: true,
        },
        video_from_computer: false,
        login: None,
        statistics: false,
        tap: None,
    };
    let (session, mut events) = Session::connect(&mut options, video, None).await?;
    while let Some(event) = events.recv().await {
        if matches!(event, SessionEvent::InputReady) {
            break;
        }
    }

    // Clipboard: set, read back and restore, without printing anyone's clipboard
    let original = guest::clipboard_get(&session).await?;
    println!(
        "clipboard read: {:?}, {} bytes",
        original.status,
        original.text.len()
    );
    // That it takes its own text again shows that the way back works, before that text is replaced.
    let can_be_restored = original.status == ClipboardStatus::Ok
        && !original.truncated
        && matches!(
            guest::clipboard_set(&session, &original.text).await,
            Ok(ClipboardStatus::Ok)
        );
    if can_be_restored {
        let marker = "jetkvm-desktop-rs clipboard test";
        let set = guest::clipboard_set(&session, marker).await;
        let echoed = guest::clipboard_get(&session).await;
        let restored = guest::clipboard_set(&session, &original.text).await?;
        eyre::ensure!(
            restored == ClipboardStatus::Ok,
            "the clipboard was not restored: {restored:?}"
        );
        println!("clipboard set: {:?}", set?);
        println!("clipboard round trip: {}", echoed?.text == marker);
    } else {
        println!("clipboard left alone, as it holds no text that can be put back");
    }

    // Terminal, closed at the end of its block
    {
        let mut terminal = Terminal::open(&session, 24, 80).await?;
        let (writer, mut reader) = terminal.split();
        writer.write(b"echo terminal-says-$((6*7))\n").await?;
        let mut output = Vec::new();
        let deadline = tokio::time::sleep(Duration::from_secs(3));
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                () = &mut deadline => break,
                received = reader.recv() => match received {
                    Some(TerminalOutput::Bytes(bytes)) => output.extend(bytes.bytes()),
                    Some(TerminalOutput::Closed(reason)) => {
                        println!("terminal closed: {reason}");
                        break;
                    }
                    Some(TerminalOutput::SessionEnded(reason)) => return Err(reason.into()),
                    None => break,
                },
            }
        }
        let text = String::from_utf8_lossy(&output);
        println!("terminal answered: {}", text.contains("terminal-says-42"));
    }

    // File drop
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("jetkvm-desktop-rs-drop-test.txt");
    let contents = "dropped by jetkvm-desktop-rs\n".repeat(300_000);
    std::fs::write(&path, &contents)?;
    let started = std::time::Instant::now();
    let outcome = guest::drop_file(&session, &path, |_| {}).await?;
    #[expect(clippy::cast_precision_loss, reason = "a rate needs no exact integers")]
    let megabytes_per_second =
        contents.len() as f64 / 1_000_000.0 / started.elapsed().as_secs_f64();
    println!(
        "file drop: {} -> {:?}, {} bytes at {megabytes_per_second:.1} MB/s",
        outcome.status,
        outcome.path,
        contents.len()
    );

    // Closing releases what the target holds and ends the peer connection first.
    session.close();
    session.closed().await;
    Ok(())
}
