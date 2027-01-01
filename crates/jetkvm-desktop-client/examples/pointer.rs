//! Draws the pointer of a computer itself, as far as saying what it looks like, while it records the
//! video.
//!
//! Usage: `cargo run --example pointer -- <address> <output.h265> <shape.png>`
//!
//! The standard input says `draw`, for a picture without the pointer, or `leave`, for one with it.
//! It prints each look: `unknown`, `hidden`, or `shape <x> <y>` with the pixel that points, once the
//! image is saved.

mod common;

use std::io::Write as _;

use color_eyre::eyre::{self, OptionExt as _};
use jetkvm_desktop_client::pointer::{self, Look};
use jetkvm_desktop_client::session::{Cipher, Destination, Session, SessionOptions, VideoCodecs};

#[tokio::main]
async fn main() -> eyre::Result<()> {
    color_eyre::install()?;
    let usage = "usage: pointer <address> <output> <shape>";
    let mut arguments = std::env::args().skip(1);
    let address = arguments.next().ok_or_eyre(usage)?.parse()?;
    let mut output = std::fs::File::create(arguments.next().ok_or_eyre(usage)?)?;
    let image = arguments.next().ok_or_eyre(usage)?;

    let (video, pictures) = std::sync::mpsc::sync_channel(8);
    let mut options = SessionOptions {
        cipher: Cipher::default(),
        destination: Destination::any(address),
        acquaintance: common::acquaintance()?,
        codecs: VideoCodecs {
            h265: true,
            h264: false,
        },
        video_from_computer: Some(jetkvm_desktop_client::session::SILENCE_LIMIT),
        login: None,
        statistics: false,
        tap: None,
    };
    let (session, _events) = Session::connect(&mut options, video, None).await?;
    let recorder = std::thread::spawn(move || {
        pictures
            .iter()
            .try_for_each(|picture| output.write_all(&picture.data))
    });

    let (sender, mut lines) = tokio::sync::mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let mut looks = session.pointer();
    loop {
        tokio::select! {
            () = session.closed() => eyre::bail!("the session ended"),
            line = lines.recv() => {
                let drawn = match line.as_deref() {
                    None => break,
                    Some("draw") => true,
                    Some("leave") => false,
                    Some(line) => eyre::bail!("no such line: {line}"),
                };
                eyre::ensure!(pointer::draw(&session, drawn).await?, "it cannot leave the pointer out");
            }
            Ok(()) = looks.changed() => match &*looks.borrow_and_update() {
                Look::Unknown => println!("unknown"),
                Look::Hidden => println!("hidden"),
                Look::Caught => println!("caught"),
                Look::Shape(shape) => {
                    std::fs::write(&image, &shape.png)?;
                    let (x, y) = shape.hot_spot;
                    println!("shape {x} {y}");
                }
            },
        }
    }
    session.close();
    session.closed().await;
    recorder
        .join()
        .map_err(|_| eyre::eyre!("the recorder panicked"))??;
    Ok(())
}
