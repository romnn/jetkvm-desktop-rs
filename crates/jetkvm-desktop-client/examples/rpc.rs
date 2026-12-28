//! Calls one JSON-RPC method on a device and prints its answer as JSON.
//!
//! Usage: `cargo run --example rpc -- <address> <method> [params as JSON]`
//!
//! `getOsServicesSettings` with no parameters reads the OS Services settings, and a `set`
//! method changes one, such as `setOsServicesSettings '{"settings": {...}}'` with the whole
//! settings object it read, edited.

mod common;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use jetkvm_desktop_client::session::{
    Cipher, Destination, Session, SessionEvent, SessionOptions, VideoCodecs,
};
use serde_json::Value;

#[tokio::main]
async fn main() -> eyre::Result<()> {
    color_eyre::install()?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();
    let usage = "usage: rpc <address> <method> [params as JSON]";
    let mut args = std::env::args().skip(1);
    let address = args.next().ok_or_eyre(usage)?.parse()?;
    let method = args.next().ok_or_eyre(usage)?;
    let params = match args.next() {
        Some(text) => serde_json::from_str(&text).wrap_err("the parameters are not JSON")?,
        None => Value::Object(serde_json::Map::new()),
    };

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

    let answer = session.call(&method, params).await?;
    println!("{}", serde_json::to_string_pretty(&answer)?);
    session.close();
    Ok(())
}
