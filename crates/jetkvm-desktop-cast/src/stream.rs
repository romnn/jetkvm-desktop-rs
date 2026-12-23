//! Plays the streams the TVs launch, one at a time.
//!
//! One task owns a stream from its first port to its last, so all of it begins and ends
//! together, and nothing of an earlier stream is left when the next one starts.

use std::net::IpAddr;
use std::sync::Arc;

use tokio::net::UdpSocket;
use tokio::sync::{Notify, mpsc, oneshot};

use crate::audio::{self, Sounds};
use crate::control::Channel;
use crate::host::{Format, Host, Launch};
use crate::port::Port;
use crate::video::{self, Pictures};
use crate::{AUDIO_PORT, VIDEO_PORT};

/// A stream a TV launched and set up.
#[derive(Debug)]
pub(crate) struct Stream {
    pub(crate) launch: Launch,
    pub(crate) format: Format,
}

impl Stream {
    /// Opens one of the stream's ports, or returns `None` when another program has it.
    pub(crate) async fn bind(&self, port: u16) -> Option<UdpSocket> {
        UdpSocket::bind((self.launch.local, port))
            .await
            .inspect_err(|err| tracing::warn!(%err, port, "a port for the TV is not available"))
            .ok()
    }
}

/// What the task is told.
#[derive(Debug)]
pub(crate) enum Order {
    /// Play this stream in place of any other, and tell once it is there for the TV.
    Play(Box<Stream>, oneshot::Sender<()>),
    /// End the stream, if it is the one of the TV at this address or there is none.
    Stop(Option<IpAddr>),
    /// End the stream and the task.
    Quit,
}

/// Plays one stream after the other until it is told to quit.
pub(crate) async fn serve(
    host: Arc<Host>,
    mut orders: mpsc::UnboundedReceiver<Order>,
    pictures: &mut Pictures,
    sounds: &mut Sounds,
) {
    let mut next = None;
    loop {
        let order = if let Some(order) = next.take() {
            order
        } else {
            tokio::select! {
                order = orders.recv() => order.unwrap_or(Order::Quit),
                () = pictures.skip(&host) => continue,
                () = sounds.skip() => continue,
            }
        };
        match order {
            Order::Play(stream, playing) => {
                next = play(&host, &stream, playing, &mut orders, pictures, sounds).await;
            }
            Order::Stop(_) => {}
            Order::Quit => return,
        }
    }
}

/// Plays a stream to its end, and returns the order that ended it, if one did.
async fn play(
    host: &Host,
    stream: &Stream,
    playing: oneshot::Sender<()>,
    orders: &mut mpsc::UnboundedReceiver<Order>,
    pictures: &mut Pictures,
    sounds: &mut Sounds,
) -> Option<Order> {
    // The TV is refused when one of them is missing.
    let Stream { launch, format } = stream;
    let mut control = Channel::open(stream).await?;
    let video = Port::open(stream, VIDEO_PORT, launch.video_ping).await?;
    let audio = Port::open(stream, AUDIO_PORT, launch.audio_ping).await?;
    playing.send(()).ok()?;
    tracing::info!(tv = %launch.tv, ?format, "a TV plays the stream");
    host.report_playing(Some(launch.tv));

    let refresh = Notify::new();
    let order = tokio::select! {
        order = ending(orders, launch.tv) => Some(order),
        () = control.listen(&refresh) => None,
        () = video::play(host, stream, video, pictures, &refresh) => None,
        () = audio::play(stream, audio, sounds) => None,
    };
    control.end().await;
    tracing::info!("the TV's stream ended");
    host.report_playing(None);
    order
}

/// Waits for an order that ends the stream of the TV at `tv`.
async fn ending(orders: &mut mpsc::UnboundedReceiver<Order>, tv: IpAddr) -> Order {
    loop {
        match orders.recv().await {
            Some(Order::Stop(Some(other))) if other != tv => {}
            order => return order.unwrap_or(Order::Quit),
        }
    }
}
