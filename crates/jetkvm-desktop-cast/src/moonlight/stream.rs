//! Plays the streams the TVs launch, one at a time.
//!
//! One task owns a stream from its first port to its last, so all of it begins and ends
//! together, and nothing of an earlier stream is left when the next one starts.
//! From outside, only the next stream ends one, and the end of the orders.

use tokio::net::UdpSocket;
use tokio::sync::{Notify, mpsc, oneshot};

use crate::moonlight::audio;
use crate::moonlight::control::Channel;
use crate::moonlight::host::{Format, Host, Launch};
use crate::moonlight::port::Port;
use crate::moonlight::video;
use crate::moonlight::{AUDIO_PORT, CONTROL_PORT, VIDEO_PORT};
use crate::pictures::Pictures;
use crate::sounds::Sounds;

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

/// To play a stream in place of any other.
#[derive(Debug)]
pub(crate) struct Order {
    pub(crate) stream: Stream,
    /// Told once the stream is there for the TV, and dropped when it cannot be.
    pub(crate) playing: oneshot::Sender<()>,
}

/// Plays one stream after the other, until nobody is left to order one.
pub(crate) async fn serve<P>(
    host: &Host<'_>,
    mut orders: mpsc::UnboundedReceiver<Order>,
    pictures: &mut Pictures,
    sounds: &mut Sounds<P>,
) {
    let mut next = None;
    loop {
        let order = if let Some(order) = next.take() {
            order
        } else {
            tokio::select! {
                order = orders.recv() => match order {
                    Some(order) => order,
                    None => return,
                },
                // No TV plays, so what is fed is left out.
                unit = pictures.next() => {
                    host.set_codec(unit.picture.codec);
                    continue;
                }
                _ = sounds.fed() => continue,
            }
        };
        next = play(host, order, &mut orders, pictures, sounds).await;
    }
}

/// Plays a stream to its end, and returns the order that ended it, if one did.
async fn play<P>(
    host: &Host<'_>,
    Order { stream, playing }: Order,
    orders: &mut mpsc::UnboundedReceiver<Order>,
    pictures: &mut Pictures,
    sounds: &mut Sounds<P>,
) -> Option<Order> {
    // The TV is refused when one of them is missing.
    let Stream { launch, format } = &stream;
    let mut control = Channel::new(stream.bind(CONTROL_PORT).await?, launch)?;
    let video = Port::open(&stream, VIDEO_PORT, launch.video_ping).await?;
    let audio = Port::open(&stream, AUDIO_PORT, launch.audio_ping).await?;
    playing.send(()).ok()?;

    let refresh = Notify::new();
    let listen = async {
        if control.join().await {
            tracing::info!(tv = %launch.tv, ?format, "a TV plays the stream");
            host.set_playing(Some(launch.tv));
            control.listen(&refresh).await;
        }
    };
    let order = tokio::select! {
        order = orders.recv() => order,
        () = listen => None,
        () = video::play(host, &stream, video, pictures, &refresh) => None,
        () = audio::play(&stream, audio, sounds) => None,
    };
    control.end().await;
    tracing::info!("the TV's stream ended");
    host.set_playing(None);
    order
}
