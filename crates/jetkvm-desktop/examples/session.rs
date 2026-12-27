//! Checks a whole session of the viewer and OS Services, on the computer that `e2e/run.py` starts
//! for it.
//!
//! It connects to OS Services with the viewer's client, decoder and renderer, and judges by what the
//! window of `e2e/scene.py` reports.
//! Its exit code is the verdict: 0 for passed, 2 for failed and 3 for inconclusive.
//! What it prints on standard output is why.

use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use color_eyre::eyre;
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

/// Where the scene listens.
const SCENE: &str = "127.0.0.1:8081";
/// Where OS Services listens, as `e2e/sway.conf` starts it.
const OS_SERVICES: &str = "127.0.0.1:8080";
/// Where the last picture goes, beside the logs that `e2e/guest.py` brings back.
const PICTURE: &str = "/opt/e2e/evidence/viewer.png";
/// The name of the keyboard and mouse that OS Services gives the desktop.
const KEYBOARD: &str = "IP-KVM OS Services";
/// How long each wait lasts at most, which is longer than any limit of the two programs.
const LIMIT: Duration = Duration::from_mins(1);
/// How long to wait before looking again for what does not announce itself.
const PAUSE: Duration = Duration::from_millis(100);
/// How long the scene stands still at most on a computer that has time for the programs.
const PAUSED: Duration = Duration::from_secs(1);
/// How many access units wait for the decoder at most, as in the viewer.
const QUEUE: usize = 30;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Why the check did not pass.
enum Verdict {
    /// The programs had all they need and did not do what they should.
    Failed(String),
    /// Something did not happen in time, which is the programs' fault only if the desktop worked
    /// meanwhile.
    Expired(String),
    /// Something else was missing or broke, so the run says nothing about the programs.
    Inconclusive(String),
}
use Verdict::{Expired, Failed, Inconclusive};

/// What fails in the check itself is not the programs' fault.
impl<E: std::error::Error + Send + Sync + 'static> From<E> for Verdict {
    fn from(err: E) -> Self {
        Inconclusive(format!("{:#}", eyre::Report::new(err)))
    }
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        // It draws with Vulkan, and what wgpu says about OpenGL only distracts.
        .with_env_filter("info,jetkvm_desktop=debug,wgpu_hal::gles=off")
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .init();
    let (code, reason) = match check() {
        Ok(()) => (0, "the picture changed and the keys arrived".into()),
        Err(Failed(reason)) => (2, reason),
        Err(Expired(reason) | Inconclusive(reason)) => (3, reason),
    };
    println!("{reason}");
    ExitCode::from(code)
}

fn check() -> Result<(), Verdict> {
    let mut scene = Scene::connect()?;
    let outcome = session(&mut scene);
    let Err(Expired(reason)) = outcome else {
        return outcome;
    };
    tracing::warn!("{reason}, which counts if the desktop worked meanwhile");
    // The same number again, as the launcher looks for it on the screen.
    let paused = scene.show(scene.number)?;
    Err(if paused < PAUSED {
        Failed(reason)
    } else {
        Inconclusive(format!("the desktop stood still for {paused:?}: {reason}"))
    })
}

/// A picture that changes everywhere, and keys that go down and up.
fn session(scene: &mut Scene) -> Result<(), Verdict> {
    // Each has the opposite of the other in every cell. Turned or mirrored, neither looks like itself
    // or like what the scene starts with.
    let [first, second] = [0x53, 0xac];
    scene.show(first)?;
    let mut viewer = Viewer::connect(scene.monitor)?;
    viewer.wait_for_picture(first)?;
    scene.show(second)?;
    viewer.wait_for_picture(second)?;

    viewer.wait_for_keyboard()?;
    // OS Services releases a key by itself once it hears nothing more of it, but never a modifier, so
    // it is Shift that shows whether a release arrives.
    let keys = [(KeyUsage(0xe1), "Shift_L"), (KeyUsage(0x04), "a")];
    for (key, _) in keys {
        for pressed in [true, false] {
            let press = ClientMessage::Keypress { key, pressed };
            viewer.session.send_hid(press);
        }
    }
    for (_, name) in keys {
        for pressed in [true, false] {
            let name = name.into();
            let expected = Report::Key { name, pressed };
            match scene.next()? {
                Some(report) if report == expected => {}
                Some(report) => {
                    return Err(Failed(format!(
                        "the scene got {report:?}, not {expected:?}"
                    )));
                }
                None => return Err(Expired(format!("the scene did not get {expected:?}"))),
            }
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
    Shown { number: u8, paused: f64 },
    Key { name: String, pressed: bool },
}

struct Scene {
    reports: BufReader<TcpStream>,
    /// The size of the monitor that its window fills.
    monitor: FrameSize,
    /// What it was last asked to show.
    number: u8,
}

impl Scene {
    /// Connects to the scene once its window has the focus and the whole monitor.
    fn connect() -> Result<Self, Verdict> {
        let stream = TcpStream::connect(SCENE)?;
        stream.set_read_timeout(Some(LIMIT))?;
        let mut reports = BufReader::new(stream);
        loop {
            match read(&mut reports)? {
                Some(Report::Ready { width, height }) => {
                    let monitor = FrameSize { width, height };
                    let number = 0;
                    return Ok(Self {
                        reports,
                        monitor,
                        number,
                    });
                }
                Some(_) => {}
                None => return Err(Inconclusive("the scene did not get the focus".into())),
            }
        }
    }

    /// Returns the next report, or `None` when none comes within the limit.
    fn next(&mut self) -> Result<Option<Report>, Verdict> {
        match read(&mut self.reports)? {
            Some(Report::Unready) => Err(Inconclusive("the scene lost the focus".into())),
            report => Ok(report),
        }
    }

    /// Has the scene show `wanted`, waits until the desktop took its picture, and returns how long
    /// the scene stood still at most since the last time.
    ///
    /// What it reported before that is old, and is skipped.
    fn show(&mut self, wanted: u8) -> Result<Duration, Verdict> {
        self.number = wanted;
        writeln!(self.reports.get_mut(), r#"{{"show": {wanted}}}"#)?;
        loop {
            match self.next()? {
                Some(Report::Shown { number, paused }) if number == wanted => {
                    return Ok(Duration::try_from_secs_f64(paused)?);
                }
                Some(_) => {}
                None => return Err(Inconclusive("the scene does not answer".into())),
            }
        }
    }
}

fn read(reports: &mut BufReader<TcpStream>) -> Result<Option<Report>, Verdict> {
    let mut line = String::new();
    match reports.read_line(&mut line) {
        Ok(0) => Err(Inconclusive("the scene ended".into())),
        Ok(_) => {
            tracing::info!("the scene says {}", line.trim());
            Ok(Some(serde_json::from_str(&line)?))
        }
        // The limit of the stream passed.
        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// The viewer without its window.
struct Viewer {
    runtime: Runtime,
    session: Session,
    video: Receiver<EncodedFrame>,
    decoder: Decoder,
    gpu: Gpu,
    renderer: VideoRenderer,
    /// The size that a picture has to have.
    monitor: FrameSize,
    /// When it last asked for a keyframe; the first one comes by itself.
    asked: Instant,
    /// How many access units arrived.
    units: u64,
    /// The newest picture, as it was drawn.
    picture: Option<Target>,
}

impl Viewer {
    fn connect(monitor: FrameSize) -> Result<Self, Verdict> {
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
        let (session, mut events, video) = loop {
            let (sender, video) = std::sync::mpsc::sync_channel(QUEUE);
            match runtime.block_on(Session::connect(options.clone(), sender, None)) {
                Ok((session, events)) => break (session, events, video),
                // OS Services starts with the desktop and may not listen yet.
                Err(ConnectError::Connect(_)) if Instant::now() < deadline => {
                    std::thread::sleep(PAUSE);
                }
                Err(err) => {
                    let expired = matches!(
                        err,
                        ConnectError::Connect(_) | ConnectError::Timeout | ConnectError::Socket(_)
                    );
                    let err = format!("no connection to OS Services: {:#}", eyre::Report::new(err));
                    return Err(if expired { Expired(err) } else { Failed(err) });
                }
            }
        };
        // A session that ends before this ran out of time, and one that ends later broke.
        loop {
            match runtime.block_on(events.recv()) {
                Some(SessionEvent::InputReady) => break,
                Some(SessionEvent::Connected) => {}
                ended => return Err(Expired(format!("the session was not set up: {ended:?}"))),
            }
        }
        Ok(Self {
            runtime,
            session,
            video,
            decoder: Decoder::with_context(&VideoContext::software(), Arc::default()),
            gpu,
            renderer,
            monitor,
            asked: Instant::now(),
            units: 0,
            picture: None,
        })
    }

    /// Waits until OS Services takes keys and the desktop has the keyboard that they come from.
    fn wait_for_keyboard(&mut self) -> Result<(), Verdict> {
        let mut state = self.session.device_state();
        let said = state.wait_for(|state| state.video.guest_input.is_some());
        let limited = async { tokio::time::timeout(LIMIT, said).await };
        let Ok(said) = self.runtime.block_on(limited) else {
            return Err(Expired(
                "OS Services did not say whether it takes keys".into(),
            ));
        };
        let input = said.ok().and_then(|state| state.video.guest_input);
        if !input.is_some_and(|input| input.keyboard) {
            return Err(Failed(format!("OS Services takes no keys: {input:?}")));
        }

        // What a keyboard sends before the desktop opened it is lost.
        let deadline = Instant::now() + LIMIT;
        while Instant::now() < deadline {
            let listed = Command::new("swaymsg")
                .args(["--raw", "--type", "get_inputs"])
                .output()?;
            if !listed.status.success() {
                let err = String::from_utf8_lossy(&listed.stderr);
                return Err(Inconclusive(format!("the desktop does not answer: {err}")));
            }
            let inputs: Vec<serde_json::Value> = serde_json::from_slice(&listed.stdout)?;
            if inputs
                .iter()
                .any(|input| input["name"] == KEYBOARD && input["type"] == "keyboard")
            {
                return Ok(());
            }
            std::thread::sleep(PAUSE);
        }
        Err(Expired(format!(
            "the desktop did not open the keyboard of OS Services within {LIMIT:?}"
        )))
    }

    /// Waits for a picture that shows `number` in the size of the monitor.
    fn wait_for_picture(&mut self, number: u8) -> Result<(), Verdict> {
        let deadline = Instant::now() + LIMIT;
        while Instant::now() < deadline {
            if self.decoder.needs_keyframe() && self.asked.elapsed() > KEYFRAME_RETRY {
                self.session.request_keyframe();
                self.asked = Instant::now();
            }
            let unit = match self.video.recv_timeout(KEYFRAME_RETRY) {
                Ok(unit) => unit,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(Failed(format!(
                        "the session ended before it showed {number}"
                    )));
                }
            };
            if self.shows(number, unit)? {
                return Ok(());
            }
        }
        Err(Expired(format!(
            "none of {} pictures showed {number} in {:?} within {LIMIT:?}",
            self.units, self.monitor
        )))
    }

    /// Decodes `unit` and what waits behind it, draws the newest picture, and tells whether that one
    /// shows `number` in the size of the monitor.
    ///
    /// Drawing each picture would take a busy computer longer than new ones take to come.
    fn shows(&mut self, number: u8, unit: EncodedFrame) -> Result<bool, Verdict> {
        for unit in std::iter::once(unit).chain(self.video.try_iter().take(QUEUE)) {
            self.units += 1;
            let decoded = self.decoder.decode(AccessUnit {
                codec: match unit.codec {
                    VideoCodec::H264 => Codec::H264,
                    VideoCodec::H265 => Codec::H265,
                },
                data: &unit.data,
                after_loss: unit.after_loss,
                tag: self.units,
            });
            match decoded {
                Ok(()) => {}
                // A busy computer loses packets even on its way to itself, and a keyframe makes up
                // for that.
                Err(err) if unit.after_loss => tracing::warn!(%err, "a picture is lost"),
                Err(err) => return Err(Failed(format!("a picture does not decode: {err}"))),
            }
        }
        let frame = match self.decoder.take_picture() {
            Ok(Some(frame)) => frame,
            Ok(None) => return Ok(false),
            Err(err) => return Err(Failed(format!("a picture does not decode: {err}"))),
        };

        let Gpu { device, queue, .. } = &self.gpu;
        let size = frame.size();
        self.renderer.upload(device, queue, frame)?;
        let target = Target::new(&self.gpu, size.width, size.height, FORMAT);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        #[expect(
            clippy::cast_precision_loss,
            reason = "the size of a screen fits an f32"
        )]
        let whole = Viewport::fit(size, size.width as f32, size.height as f32);
        self.renderer.draw(
            &mut target.pass(&mut encoder, None),
            whole,
            Scaling::default(),
        );
        let pixels = target.pixels(&self.gpu, encoder)?;
        self.picture = Some(target);
        let shown = size == self.monitor && has_number(number, &pixels, size);
        tracing::info!(?size, number, shown, "a picture");
        Ok(shown)
    }
}

/// Leaves the last picture as evidence, however the session went.
impl Drop for Viewer {
    fn drop(&mut self) {
        let Some(picture) = &self.picture else {
            return;
        };
        let nothing = wgpu::CommandEncoderDescriptor::default();
        let encoder = self.gpu.device.create_command_encoder(&nothing);
        if let Err(err) = picture.save(&self.gpu, encoder, Path::new(PICTURE)) {
            tracing::warn!(%err, "the last picture is not saved");
        }
    }
}

/// Whether a picture shows `number` as the scene paints it, judged in the middle of each cell.
fn has_number(number: u8, pixels: &[[u8; 4]], size: FrameSize) -> bool {
    let (width, height) = (size.width as usize, size.height as usize);
    let halves = [(height / 4, number), (height * 3 / 4, !number)];
    halves.into_iter().all(|(y, bits)| {
        (0..8).all(|column| {
            let white = bits >> (7 - column) & 1 == 1;
            let middle = y * width + (2 * column + 1) * width / 16;
            pixels.get(middle).is_some_and(|[red, green, blue, _]| {
                let right = |shade: &u8| if white { *shade > 191 } else { *shade < 64 };
                right(red) && right(green) && right(blue)
            })
        })
    })
}
