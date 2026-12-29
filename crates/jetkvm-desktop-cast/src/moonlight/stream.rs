//! Plays a stream a TV launched, from its first port to its last.

use tokio::net::UdpSocket;
use tokio::sync::{Notify, mpsc, oneshot};

use crate::moonlight::audio;
use crate::moonlight::control::Channel;
use crate::moonlight::host::{Format, Launch};
use crate::moonlight::port::Port;
use crate::moonlight::video;
use crate::moonlight::{AUDIO_PORT, CONTROL_PORT, VIDEO_PORT};
use crate::pictures::Pictures;
use crate::playback::Order;
use crate::report::Report;
use crate::sounds::Sounds;
use crate::{Playing, Stage, Tv};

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

/// A stream to play, and who waits for that.
#[derive(Debug)]
pub(crate) struct Launched {
    pub(crate) stream: Stream,
    /// Told once the stream is there for the TV, and dropped when it cannot be.
    pub(crate) playing: oneshot::Sender<()>,
}

/// Plays a stream to its end, and returns the order that ended it, if one did.
pub(crate) async fn play<P>(
    report: &Report<'_>,
    Launched { stream, playing }: Launched,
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
            let playing = Playing {
                tv: Tv {
                    id: launch.tv.to_string(),
                    name: launch.tv.to_string(),
                },
                stage: Stage::Streaming,
                from: None,
                needs_h264: false,
            };
            report.change(|status| {
                status.playing = Some(playing);
                status.failure = None;
            });
            control.listen(&refresh).await;
        }
    };
    let order = tokio::select! {
        order = orders.recv() => order,
        () = listen => None,
        () = video::play(report, &stream, video, pictures, &refresh) => None,
        () = audio::play(&stream, audio, sounds) => None,
    };
    control.end().await;
    tracing::info!("the TV's stream ended");
    order
}
