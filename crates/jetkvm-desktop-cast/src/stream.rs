//! Plays the streams the TVs launch, one at a time.
//!
//! One task owns a stream from its first port to its last, so all of it begins and ends
//! together, and nothing of an earlier stream is left when the next one starts.
//! From outside, only the next stream, forgetting the TVs and switching off end a stream, and
//! none of them names one, so none can end another stream than it meant.

use tokio::net::UdpSocket;
use tokio::sync::{Notify, mpsc, oneshot};

use crate::audio::{self, Sounds};
use crate::control::Channel;
use crate::host::{Format, Host, Launch};
use crate::port::Port;
use crate::video::{self, Pictures};
use crate::{AUDIO_PORT, CONTROL_PORT, VIDEO_PORT};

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
    /// End the stream.
    Stop,
}

/// Has `stream` played in place of any other; returns whether it is there for the TV.
pub(crate) async fn play(orders: &mpsc::UnboundedSender<Order>, stream: Stream) -> bool {
    let (playing, played) = oneshot::channel();
    let order = Order::Play(Box::new(stream), playing);
    orders.send(order).is_ok() && played.await.is_ok()
}

/// Plays one stream after the other, until nobody is left to order one.
pub(crate) async fn serve<P>(
    host: &Host,
    mut orders: mpsc::UnboundedReceiver<Order>,
    pictures: &mut Pictures,
    sounds: &mut Sounds<P>,
) {
    let mut order = None;
    loop {
        order = match order {
            Some(Order::Play(stream, playing)) => {
                run(host, &stream, playing, &mut orders, pictures, sounds).await
            }
            // No TV plays, so what is fed is left out.
            Some(Order::Stop) | None => tokio::select! {
                order = orders.recv() => match order {
                    Some(order) => Some(order),
                    None => return,
                },
                _ = pictures.next(host) => None,
                _ = sounds.fed() => None,
            },
        };
    }
}

/// Plays a stream to its end, and returns the order that ended it, if one did.
async fn run<P>(
    host: &Host,
    stream: &Stream,
    playing: oneshot::Sender<()>,
    orders: &mut mpsc::UnboundedReceiver<Order>,
    pictures: &mut Pictures,
    sounds: &mut Sounds<P>,
) -> Option<Order> {
    // The TV is refused when one of them is missing.
    let Stream { launch, format } = stream;
    let mut control = Channel::new(stream.bind(CONTROL_PORT).await?, launch)?;
    let video = Port::open(stream, VIDEO_PORT, launch.video_ping).await?;
    let audio = Port::open(stream, AUDIO_PORT, launch.audio_ping).await?;
    playing.send(()).ok()?;
    tracing::info!(tv = %launch.tv, ?format, "a TV plays the stream");
    host.set_playing(Some(launch.tv));

    let refresh = Notify::new();
    let order = tokio::select! {
        order = orders.recv() => order,
        () = control.listen(&refresh) => None,
        () = video::play(host, stream, video, pictures, &refresh) => None,
        () = audio::play(stream, audio, sounds) => None,
    };
    control.end().await;
    tracing::info!("the TV's stream ended");
    host.set_playing(None);
    order
}
