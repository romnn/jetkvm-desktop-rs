//! Checks a whole session of the viewer and OS Services, on the computer that `e2e/run.py` starts
//! for it.
//!
//! Usage: `session <folder for the evidence>`
//!
//! It connects to OS Services with the viewer's client, decoder and renderer, and judges by what the
//! window of `e2e/scene.py` reports.
//! Its verdict is all it prints on standard output: `passed`, `failed: …` or `inconclusive: …`.

use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpStream;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use jetkvm_desktop_client::hid::{ClientMessage, KeyUsage};
use jetkvm_desktop_client::session::{
    Cipher, ConnectError, EncodedFrame, KEYFRAME_RETRY, Session, SessionEvent, SessionOptions,
    VideoCodec, VideoCodecs,
};
use jetkvm_desktop_offscreen::{Gpu, Target};
use jetkvm_desktop_video::{
    AccessUnit, Codec, Decoder, FrameSize, Scaling, VideoContext, VideoRenderer, Viewport,
};
use serde::Deserialize;
use tokio::runtime::Runtime;
use tokio::sync::mpsc::UnboundedReceiver;

/// Where the scene listens.
const SCENE: &str = "127.0.0.1:8081";
/// Where OS Services listens, as `e2e/sway.conf` starts it.
const OS_SERVICES: &str = "127.0.0.1:8080";
/// The name of the keyboard and mouse that OS Services gives the desktop.
const KEYBOARD: &str = "IP-KVM OS Services";
/// How long each wait lasts at most, which is longer than any limit of the two programs.
const LIMIT: Duration = Duration::from_mins(1);
/// How long to wait before looking again for what does not announce itself.
const PAUSE: Duration = Duration::from_millis(100);
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// What the programs did wrong, although they had everything they need.
///
/// Every other error means that the check itself lacked something, so it says nothing about them.
#[derive(Debug)]
struct Failed(String);

impl std::fmt::Display for Failed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

fn failed<T>(reason: String) -> eyre::Result<T> {
    Err(eyre::Report::msg(Failed(reason)))
}

fn main() {
    tracing_subscriber::fmt()
        // It draws with Vulkan, and what wgpu says about OpenGL only distracts.
        .with_env_filter("info,jetkvm_desktop=debug,wgpu_hal::gles=off")
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .init();
    println!(
        "{}",
        match check() {
            Ok(()) => "passed".into(),
            Err(err) if err.is::<Failed>() => format!("failed: {err}"),
            Err(err) => format!("inconclusive: {err:#}"),
        }
    );
}

fn check() -> eyre::Result<()> {
    let evidence = std::env::args()
        .nth(1)
        .ok_or_eyre("no folder for the evidence")?;
    let mut scene = Scene::connect()?;
    let outcome = session(&mut scene, Path::new(&evidence));
    if let Err(err) = &outcome
        && err.is::<Failed>()
    {
        tracing::error!("{err}");
        // The programs are to blame only if the scene is still there and answers.
        scene.show(0)?;
    }
    outcome
}

fn session(scene: &mut Scene, evidence: &Path) -> eyre::Result<()> {
    let mut viewer = Viewer::connect()?;
    let outcome = picture_and_key(scene, &mut viewer);
    let saved = viewer.save_picture(&evidence.join("viewer.png"));
    outcome.and(saved)
}

/// A picture that changes, and a key that arrives.
fn picture_and_key(scene: &mut Scene, viewer: &mut Viewer) -> eyre::Result<()> {
    for number in [2, 3] {
        scene.show(number)?;
        viewer.wait_for_number(number)?;
        let size = viewer.renderer.frame_size();
        let monitor = scene.monitor;
        if size != Some(monitor) {
            return failed(format!(
                "the picture is {size:?} and the monitor {monitor:?}"
            ));
        }
    }

    viewer.wait_for_keyboard()?;
    for pressed in [true, false] {
        let key = KeyUsage(0x04);
        viewer
            .session
            .send_hid(ClientMessage::Keypress { key, pressed });
    }
    for pressed in [true, false] {
        let name = "a".into();
        let expected = Report::Key { name, pressed };
        let report = scene.next()?;
        if report.as_ref() != Some(&expected) {
            return failed(format!(
                "the scene got {report:?} within {LIMIT:?} and not {expected:?}"
            ));
        }
    }
    Ok(())
}

/// What the scene reports, as `e2e/scene.py` describes it.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Report {
    Ready { width: u32, height: u32 },
    Unready,
    Shown(u8),
    Key { name: String, pressed: bool },
}

struct Scene {
    reports: BufReader<TcpStream>,
    /// The size of the monitor that its window fills.
    monitor: FrameSize,
}

impl Scene {
    /// Connects to the scene once its window has the focus and the whole monitor.
    fn connect() -> eyre::Result<Self> {
        let stream = TcpStream::connect(SCENE).wrap_err("no connection to the scene")?;
        stream.set_read_timeout(Some(LIMIT))?;
        let mut reports = BufReader::new(stream);
        loop {
            match read(&mut reports)?.ok_or_eyre("the scene did not get the focus")? {
                Report::Ready { width, height } => {
                    let monitor = FrameSize { width, height };
                    return Ok(Self { reports, monitor });
                }
                report => tracing::info!(?report, "the scene is not ready"),
            }
        }
    }

    /// Returns the next report, or `None` when none comes within the limit.
    fn next(&mut self) -> eyre::Result<Option<Report>> {
        let report = read(&mut self.reports)?;
        eyre::ensure!(report != Some(Report::Unready), "the scene lost the focus");
        Ok(report)
    }

    /// Has the scene show `number`, and waits until the desktop took its picture.
    ///
    /// What it reported before that is old, and is skipped.
    fn show(&mut self, number: u8) -> eyre::Result<()> {
        writeln!(self.reports.get_mut(), r#"{{"show": {number}}}"#)
            .wrap_err("the scene is gone")?;
        while self.next()?.ok_or_eyre("the scene does not answer")? != Report::Shown(number) {}
        Ok(())
    }
}

fn read(reports: &mut BufReader<TcpStream>) -> eyre::Result<Option<Report>> {
    let mut line = String::new();
    let read = reports.read_line(&mut line);
    // The limit of the stream passed.
    if matches!(&read, Err(err) if err.kind() == std::io::ErrorKind::WouldBlock) {
        return Ok(None);
    }
    eyre::ensure!(read.wrap_err("the scene is gone")? > 0, "the scene is gone");
    tracing::info!("the scene says {}", line.trim());
    Ok(Some(serde_json::from_str(&line)?))
}

/// The viewer without its window.
struct Viewer {
    runtime: Runtime,
    session: Session,
    events: UnboundedReceiver<SessionEvent>,
    video: Receiver<EncodedFrame>,
    decoder: Decoder,
    gpu: Gpu,
    renderer: VideoRenderer,
    /// When it last asked for a keyframe; the first one comes by itself.
    asked: Instant,
    /// How many access units arrived.
    units: u64,
    /// The number that the newest picture shows, if it shows one.
    number: Option<u8>,
}

impl Viewer {
    fn connect() -> eyre::Result<Self> {
        let options = SessionOptions {
            address: OS_SERVICES.parse()?,
            codecs: VideoCodecs {
                h265: true,
                h264: true,
            },
            video_from_computer: true,
            cipher: Cipher::default(),
            login: None,
            statistics: false,
            tap: None,
            silence_limit: None,
        };
        let runtime = Runtime::new()?;
        let gpu = Gpu::new(wgpu::Features::empty())?;
        let renderer = VideoRenderer::new(&gpu.device, FORMAT);
        let deadline = Instant::now() + LIMIT;
        let (session, events, video) = loop {
            // Room for all pictures of a check, so that a slow decoder loses none.
            let (sender, video) = std::sync::mpsc::sync_channel(10_000);
            match runtime.block_on(Session::connect(options.clone(), sender, None)) {
                Ok((session, events)) => break (session, events, video),
                // OS Services starts with the desktop and may not listen yet.
                Err(ConnectError::Connect(_)) if Instant::now() < deadline => {
                    std::thread::sleep(PAUSE);
                }
                Err(err) => {
                    let err = eyre::Report::new(err);
                    return failed(format!("no connection to OS Services: {err:#}"));
                }
            }
        };
        Ok(Self {
            runtime,
            session,
            events,
            video,
            decoder: Decoder::with_context(&VideoContext::software(), Arc::default()),
            gpu,
            renderer,
            asked: Instant::now(),
            units: 0,
            number: None,
        })
    }

    /// Waits until OS Services takes input and the desktop has the keyboard that it comes from.
    fn wait_for_keyboard(&mut self) -> eyre::Result<()> {
        let events = &mut self.events;
        let ready = async {
            while !matches!(events.recv().await?, SessionEvent::InputReady) {}
            Some(())
        };
        let ready = self
            .runtime
            .block_on(async { tokio::time::timeout(LIMIT, ready).await });
        if !matches!(ready, Ok(Some(()))) {
            return failed(format!("OS Services took no input within {LIMIT:?}"));
        }
        // What a keyboard sends before the desktop opened it is lost.
        let deadline = Instant::now() + LIMIT;
        loop {
            let inputs = Command::new("swaymsg")
                .args(["-t", "get_inputs"])
                .output()?;
            if String::from_utf8_lossy(&inputs.stdout).contains(KEYBOARD) {
                return Ok(());
            }
            if Instant::now() > deadline {
                return failed(format!("the desktop had no {KEYBOARD:?} within {LIMIT:?}"));
            }
            std::thread::sleep(PAUSE);
        }
    }

    /// Waits for a picture that shows `number`.
    fn wait_for_number(&mut self, number: u8) -> eyre::Result<()> {
        let deadline = Instant::now() + LIMIT;
        while self.number != Some(number) {
            if Instant::now() > deadline {
                let (units, last) = (self.units, self.number);
                return failed(format!(
                    "no picture showed {number} within {LIMIT:?}: {units} arrived, and the last showed {last:?}"
                ));
            }
            if self.decoder.needs_keyframe() && self.asked.elapsed() > KEYFRAME_RETRY {
                self.session.request_keyframe();
                self.asked = Instant::now();
            }
            match self.video.recv_timeout(KEYFRAME_RETRY) {
                Ok(unit) => self.look(&unit)?,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return failed(format!("the video ended before it showed {number}"));
                }
            }
        }
        Ok(())
    }

    /// Decodes `unit` and all that wait behind it, and reads the number in the newest picture.
    ///
    /// Drawing each of them would take a busy computer longer than new ones take to come.
    fn look(&mut self, unit: &EncodedFrame) -> eyre::Result<()> {
        self.decode(unit);
        while let Ok(unit) = self.video.try_recv() {
            self.decode(&unit);
        }
        let Some(frame) = self.decoder.take_picture()? else {
            return Ok(());
        };
        let Gpu { device, queue, .. } = &self.gpu;
        self.renderer.upload(device, queue, frame)?;
        if let Some((target, encoder)) = self.draw() {
            let pixels = target.pixels(&self.gpu, encoder)?;
            let size = self.renderer.frame_size();
            self.number = size.and_then(|size| number_in(&pixels, size));
            tracing::info!(units = self.units, number = ?self.number, "a picture");
        }
        Ok(())
    }

    fn decode(&mut self, unit: &EncodedFrame) {
        self.units += 1;
        let access_unit = AccessUnit {
            codec: match unit.codec {
                VideoCodec::H264 => Codec::H264,
                VideoCodec::H265 => Codec::H265,
            },
            data: &unit.data,
            after_loss: unit.after_loss,
            tag: self.units,
        };
        // A busy computer loses packets even on its way to itself, and a keyframe makes up for that.
        if let Err(err) = self.decoder.decode(access_unit) {
            tracing::warn!(%err, "a picture is lost");
        }
    }

    /// Draws the newest picture, if there is one, in its own size.
    fn draw(&self) -> Option<(Target, wgpu::CommandEncoder)> {
        let size = self.renderer.frame_size()?;
        let FrameSize { width, height } = size;
        let target = Target::new(&self.gpu, width, height, FORMAT);
        let mut encoder = self
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        #[expect(
            clippy::cast_precision_loss,
            reason = "the size of a screen fits an f32"
        )]
        let whole = Viewport::fit(size, width as f32, height as f32);
        self.renderer.draw(
            &mut target.pass(&mut encoder, None),
            whole,
            Scaling::default(),
        );
        Some((target, encoder))
    }

    fn save_picture(&self, file: &Path) -> eyre::Result<()> {
        if let Some((target, encoder)) = self.draw() {
            target.save(&self.gpu, encoder, file)?;
        }
        Ok(())
    }
}

/// Reads the number that the scene paints in the middle of each cell, or `None` when a cell is
/// neither black nor white or the halves of the screen do not match.
fn number_in(pixels: &[[u8; 4]], size: FrameSize) -> Option<u8> {
    let (width, height) = (size.width as usize, size.height as usize);
    let byte = |row: usize| {
        let line = (2 * row + 1) * height / 4 * width;
        (0..8).try_fold(0_u8, |byte, column| {
            let [red, green, blue, _] = pixels.get(line + (2 * column + 1) * width / 16)?;
            match (u32::from(*red) + u32::from(*green) + u32::from(*blue)) / 3 {
                0..64 => Some(byte << 1),
                192.. => Some(byte << 1 | 1),
                _ => None,
            }
        })
    };
    let (upper, lower) = (byte(0)?, byte(1)?);
    (upper == !lower).then_some(upper)
}
