//! Uses the mouse and the keyboard of a device as the lines of the standard input say.
//!
//! Usage: `cargo run --example input -- <address>`
//!
//! - `move <x> <y>` moves the pointer, from `0 0` in the top left corner of the picture to `1 1`.
//! - `click` clicks with the primary button at that place of the picture.
//! - `press <usage>...` presses these keys one after the other and then releases them.
//!   The numbers are their USB usages, so `press 227 6` is Command+C.
//!
//! It prints `ready` once the device takes both and has sent a picture, and leaves when the standard
//! input ends.
//! Leaving drops what is not sent yet, so a script keeps the input open until its last line has
//! had its effect.

mod common;

use color_eyre::eyre::{self, OptionExt as _};
use jetkvm_desktop_client::hid::{ClientMessage, KeyUsage, MouseButtons};
use jetkvm_desktop_client::message::Message;
use jetkvm_desktop_client::reach::Reach;
use jetkvm_desktop_client::session::{
    Cipher, Destination, EncodedFrame, Session, SessionEvent, SessionOptions, VideoCodecs,
};
use tokio::sync::{mpsc, watch};

#[tokio::main]
async fn main() -> eyre::Result<()> {
    color_eyre::install()?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let address = std::env::args()
        .nth(1)
        .ok_or_eyre("usage: input <address>")?
        .parse()?;

    // OS Services takes the pointer only while it shows its screen, and its pictures say which positions
    // reach that.
    let (video, pictures) = std::sync::mpsc::sync_channel(1);
    let mut reach = follow_reach(pictures);
    let mut options = SessionOptions {
        cipher: Cipher::default(),
        destination: Destination::any(address),
        acquaintance: common::acquaintance()?,
        codecs: VideoCodecs {
            h265: true,
            h264: true,
        },
        video_from_computer: Some(jetkvm_desktop_client::session::SILENCE_LIMIT),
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
    session
        .device_state()
        .wait_for(|state| {
            let input = state.video.guest_input;
            state.video.ready && input.is_none_or(|input| input.keyboard && input.mouse)
        })
        .await?;
    reach.changed().await?;
    println!("ready");

    let mut lines = lines();
    let mut pointer = (0.0, 0.0);
    loop {
        tokio::select! {
            () = session.closed() => eyre::bail!("the session ended"),
            line = lines.recv() => {
                let Some(line) = line else { break };
                let reach = *reach.borrow();
                for message in messages(&line, reach, &mut pointer)? {
                    session.send_hid(message);
                }
            }
        }
    }
    session.close();
    session.closed().await;
    Ok(())
}

/// Returns the reach that the newest of `pictures` names, which a thread reads until the session ends.
///
/// It changes for the first time with the first picture.
fn follow_reach(pictures: std::sync::mpsc::Receiver<EncodedFrame>) -> watch::Receiver<Reach> {
    let (sender, receiver) = watch::channel(Reach::ALL);
    std::thread::spawn(move || {
        for EncodedFrame { codec, data, .. } in pictures {
            sender.send_replace(Message::of(codec, &data).reach);
        }
    });
    receiver
}

/// Reads the standard input on a thread, which does not keep the program from ending while it
/// waits for a line.
fn lines() -> mpsc::UnboundedReceiver<String> {
    let (sender, receiver) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    receiver
}

/// Returns the input that `line` asks for on a picture with this `reach`, and keeps where it moves
/// the `pointer`.
fn messages(
    line: &str,
    reach: Reach,
    pointer: &mut (f64, f64),
) -> eyre::Result<Vec<ClientMessage>> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let point = |(x, y): (f64, f64), buttons| -> eyre::Result<_> {
        let (x, y) = reach
            .position(x, y)
            .ok_or_eyre("the mouse does not reach the display")?;
        Ok(ClientMessage::Pointer { x, y, buttons })
    };
    Ok(match &words[..] {
        ["move", x, y] => {
            *pointer = (x.parse()?, y.parse()?);
            vec![point(*pointer, MouseButtons::default())?]
        }
        ["click"] => vec![
            point(*pointer, MouseButtons::PRIMARY)?,
            point(*pointer, MouseButtons::default())?,
        ],
        ["press", usages @ ..] => {
            let keys = usages
                .iter()
                .map(|usage| usage.parse().map(KeyUsage))
                .collect::<Result<Vec<_>, _>>()?;
            let set = |pressed| move |&key| ClientMessage::Keypress { key, pressed };
            let presses = keys.iter().map(set(true));
            presses.chain(keys.iter().rev().map(set(false))).collect()
        }
        _ => eyre::bail!("{line:?} is no command"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    #[gtest]
    fn keys_work_beyond_the_mouse() -> eyre::Result<()> {
        let reach = Reach::named([0xff, 0xff, 0x80, 0, 0xff, 0xff, 0x80, 0]);
        let mut pointer = (0.0, 0.0);
        let key = |pressed| ClientMessage::Keypress {
            key: KeyUsage(4),
            pressed,
        };
        expect_that!(
            messages("press 4", reach, &mut pointer)?,
            elements_are![eq(&key(true)), eq(&key(false))]
        );
        for line in ["move 0 0", "click"] {
            expect_that!(messages(line, reach, &mut pointer).is_err(), eq(true));
        }
        Ok(())
    }
}
