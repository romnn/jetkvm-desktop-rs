//! Checks a whole session of the viewer and OS Services, on the computer that `e2e/run.py` starts
//! for it.
//!
//! It connects to OS Services with the viewer's client, decoder and renderer, and judges by what the
//! window of `e2e/scene.py` reports.
//! Its argument names the monitor that OS Services has to show.
//! `VIEWER_KEY` names the file with the key pair of a viewer that OS Services knows, and
//! `COMPUTER_KEY` is the public key of OS Services.
//! Its exit code is the verdict: 0 for passed, 2 for failed and 3 for inconclusive.
//! What it prints on standard output is why.

use std::f32::consts::TAU;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use color_eyre::eyre;
use jetkvm_desktop_client::audio::EncodedAudio;
use jetkvm_desktop_client::download::{self, Copied};
use jetkvm_desktop_client::guest::{
    self, ClipboardContent, ClipboardStatus, FileDropError, FileOutcome, Terminal, TerminalOutput,
};
use jetkvm_desktop_client::hid::{ClientMessage, KeyUsage, MouseButtons};
use jetkvm_desktop_client::message::Message;
use jetkvm_desktop_client::microphone::{self, Offer, Voice, VoicePacket};
use jetkvm_desktop_client::numbers;
use jetkvm_desktop_client::reach::Reach;
use jetkvm_desktop_client::session::{
    Acquaintance, Audio, CallError, Cipher, ConnectError, Destination, EncodedFrame, Expected,
    KEYFRAME_RETRY, Session, SessionEvent, SessionOptions, VideoCodec, VideoCodecs,
};
use jetkvm_desktop_clipboard::CopiedText;
use jetkvm_desktop_offscreen::{Gpu, Target};
use jetkvm_desktop_video::{
    AccessUnit, Codec, Decoder, FrameSize, Scaling, VideoContext, VideoRenderer, Viewport,
};
use opus_rs::OpusDecoder;
use serde::{Deserialize, Serialize};
use tokio::runtime::Runtime;

/// Where the scene listens.
const SCENE: &str = "127.0.0.1:8081";
/// Where OS Services listens, as `e2e/programs.sh` starts it.
const OS_SERVICES: &str = "127.0.0.1:8080";
/// Where the last picture goes, beside the logs that `e2e/guest.py` brings back.
const PICTURE: &str = "/opt/e2e/evidence/viewer.png";
/// How long each wait lasts at most, which is longer than any limit of the two programs.
const LIMIT: Duration = Duration::from_mins(1);
/// How long to wait before looking again for what does not announce itself.
const PAUSE: Duration = Duration::from_millis(100);
/// How long the scene stands still at most on a computer that has time for the programs.
const PAUSED: Duration = Duration::from_secs(1);
/// How many access units wait for the decoder at most, as in the viewer.
const QUEUE: usize = 30;
/// The pitch that a program on the desktop plays, and the one that the viewer speaks.
const PLAYED: f32 = 1_000.0;
const SPOKEN: f32 = 1_500.0;
/// The rate of the sound both ways, and how many samples tell a pitch, which is a tenth of a second.
const SAMPLE_RATE: u16 = 48_000;
const PIECE: usize = 4_800;
/// Where OS Services saves files for the user at the screen.
const DOWNLOADS: &str = "/home/test/Downloads";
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
    let monitor = std::env::args().nth(1).unwrap_or_default();
    let (code, reason) = match check(&monitor) {
        Ok(()) => (0, "all is right".into()),
        Err(Failed(reason)) => (2, reason),
        Err(Expired(reason) | Inconclusive(reason)) => (3, reason),
    };
    // The launcher takes each line for a session.
    println!("{monitor}: {}", reason.replace('\n', " "));
    ExitCode::from(code)
}

fn check(monitor: &str) -> Result<(), Verdict> {
    // There is one if a session went before this one.
    std::fs::remove_file(PICTURE).ok();
    let mut scene = Scene::connect(monitor)?;
    // It stays connected for the look at the scene, whose keyboard and mouse go with it.
    let mut viewer = None;
    let outcome = session(&mut scene, &mut viewer);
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

fn session(scene: &mut Scene, viewer: &mut Option<Viewer>) -> Result<(), Verdict> {
    // Each has the opposite of the other in every cell. Turned or mirrored, neither looks like itself
    // or like what the scene starts with.
    let [first, second] = [0x53, 0xac];
    scene.show(first)?;
    let viewer = viewer.insert(Viewer::connect(scene.window.size())?);
    viewer.wait_for_picture(first)?;
    scene.show(second)?;
    viewer.wait_for_picture(second)?;
    viewer.wait_for_offers()?;
    viewer.wait_for_numbers()?;
    scene.wait_for_input()?;
    use_input(scene, viewer)?;
    exchange(scene, viewer)?;
    hear(viewer)?;
    // Only PipeWire takes the microphone of a viewer.
    if std::env::var("SOUND")? == "pipewire" {
        speak(viewer)?;
    }
    Ok(())
}

/// Presses and releases keys and the mouse button, each once the one before arrived.
///
/// Sent at once, a desktop can take them for a switch that bounces and leave some out.
fn use_input(scene: &mut Scene, viewer: &Viewer) -> Result<(), Verdict> {
    let Viewer { session, reach, .. } = viewer;
    // OS Services releases a key by itself once it hears nothing more of it, but never a modifier, so
    // it is Shift that shows whether a release arrives.
    for (key, name) in [(KeyUsage(0xe1), "Shift_L"), (KeyUsage(0x04), "a")] {
        for pressed in [true, false] {
            session.send_hid(ClientMessage::Keypress { key, pressed });
            let name = name.into();
            scene.expect(&Report::Key { name, pressed })?;
        }
    }
    // On edges of cells, where the pointer hides nothing that a check judges after this one.
    let FrameSize { width, height } = scene.window.size();
    for (x, y) in [(width / 8, height / 8), (width * 7 / 8, height * 7 / 8)] {
        let place = |pixel, all| (f64::from(pixel) + 0.5) / f64::from(all);
        let place = reach.position(place(x, width), place(y, height));
        let Some((x_place, y_place)) = place else {
            return Err(Failed("the mouse does not reach the display".into()));
        };
        for (pressed, buttons) in [
            (true, MouseButtons::PRIMARY),
            (false, MouseButtons::default()),
        ] {
            session.send_hid(ClientMessage::Pointer {
                x: x_place,
                y: y_place,
                buttons,
            });
            scene.expect(&Report::Button { pressed, x, y })?;
        }
    }
    Ok(())
}

/// Copies a short text and a long one with formatting each way, sends a file and asks a shell.
///
/// The texts and the file are of this session alone, so nothing that an earlier one left passes for
/// them.
fn exchange(scene: &mut Scene, viewer: &Viewer) -> Result<(), Verdict> {
    let session = &viewer.session;
    let own = std::process::id();

    // The desktop's text goes first: after one of another program, Wayland takes none from a window
    // that got no key or click since.
    let desktop_text = format!("copied on the desktop for {own}");
    let viewer_text = format!("copied in the viewer for {own}");
    scene.copy(&Copy::plain(&desktop_text))?;
    viewer.wait_for_clipboard(|held| held.text == desktop_text && !held.truncated)?;
    let formatted = Copy {
        text: format!("formatted on the desktop for {own}"),
        html: Some(format!("<i>formatted for {own}</i>")),
    };
    scene.copy(&formatted)?;
    // The answer has a short text, and says that there is more to it.
    let count = viewer.wait_for_clipboard(|held| {
        held.text == formatted.text && !held.truncated && held.formatted
    })?;
    viewer.fetch(count, &formatted)?;
    let long = Copy::long("on the desktop");
    scene.copy(&long)?;
    let count = viewer.wait_for_clipboard(|held| held.truncated)?;
    viewer.fetch(count, &long)?;
    let long = Copy::long("in the viewer");
    viewer.send(count, &long)?;
    scene.wait_for_copy(&long)?;
    let status = viewer.call(
        "setting the clipboard",
        guest::clipboard_set(session, &viewer_text),
    )?;
    if status != ClipboardStatus::Ok {
        return Err(Failed(format!("the clipboard takes no text: {status:?}")));
    }
    scene.wait_for_copy(&Copy::plain(&viewer_text))?;

    // It takes many messages, and one that comes twice or late shows.
    let lines = (0..100_000).map(|line| format!("line {line} of {own}"));
    let contents = lines.collect::<Vec<_>>().join("\n");
    let name = format!("file-{own}");
    let source = std::env::temp_dir().join(&name);
    std::fs::write(&source, &contents)?;
    let saved = Path::new(DOWNLOADS).join(name);
    let sent = guest::drop_file(session, &source, |_| {});
    match viewer.runtime.block_on(sent) {
        Ok(FileOutcome { status, path })
            if status == "ok"
                && path.as_deref().map(Path::new) == Some(&saved)
                && std::fs::read_to_string(&saved).ok() == Some(contents) => {}
        Err(err @ FileDropError::Read { .. }) => return Err(err.into()),
        Err(err @ (FileDropError::Timeout | FileDropError::Call(CallError::Timeout))) => {
            return Err(Expired(format!("the file: {err}")));
        }
        other => return Err(Failed(format!("the file is not saved: {other:?}"))),
    }

    let mut terminal = viewer.call("opening a shell", Terminal::open(session, 24, 80))?;
    let (writer, mut reader) = terminal.split();
    viewer.wait_for("the shell's answer", async {
        // If the shell ended, the reader says why.
        writer.write(b"echo $(id -un) has $((6*7))\n").await.ok();
        let mut said = String::new();
        while !said.contains("test has 42") {
            match reader.recv().await {
                Some(TerminalOutput::Bytes(bytes)) => {
                    said += &String::from_utf8_lossy(bytes.bytes());
                }
                ended => return Err(Failed(format!("the shell: {ended:?} after {said:?}"))),
            }
        }
        Ok(())
    })
}

/// Hears what a program on the desktop plays, on the output that programs use by themselves.
fn hear(viewer: &Viewer) -> Result<(), Verdict> {
    let mut player = Tool::start("paplay", Stdio::piped(), Stdio::null())?;
    let speakers = player.child.stdin.take();
    // It ends with the program, which takes the sound as fast as it plays it.
    std::thread::spawn(move || {
        let second = tone(PLAYED).take(SAMPLE_RATE.into());
        let second: Vec<_> = second.flat_map(f32::to_le_bytes).collect();
        if let Some(mut speakers) = speakers {
            while speakers.write_all(&second).is_ok() {}
        }
    });
    let mut decoder = OpusDecoder::new(SAMPLE_RATE.into(), 2)
        .map_err(|err| Inconclusive(format!("no decoder for the sound: {err}")))?;
    // A packet of Opus has 120 ms at most.
    let most = usize::from(SAMPLE_RATE) * 120 / 1_000;
    let mut samples = vec![0.0; 2 * most];
    let mut heard = Vec::new();
    let mut packets = 0;
    let deadline = Instant::now() + LIMIT;
    while Instant::now() < deadline {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok(packet) = viewer.sound.recv_timeout(left) else {
            break;
        };
        packets += 1;
        let frames = decoder
            .decode(&packet.data, most, &mut samples)
            .map_err(|err| Failed(format!("the sound cannot be decoded: {err}")))?;
        heard.extend(samples.iter().step_by(2).take(frames));
        if heard.len() >= PIECE {
            if is_tone(&heard, PLAYED) {
                return Ok(());
            }
            heard.clear();
        }
    }
    Err(player.expired(format!(
        "the viewer does not hear what the desktop plays, in {packets} packets of sound"
    )))
}

/// Has a program on the desktop record what the viewer speaks, from the input that programs use by
/// themselves.
fn speak(viewer: &Viewer) -> Result<(), Verdict> {
    let session = &viewer.session;
    let offer = viewer.call("asking for the microphone", microphone::offer(session))?;
    let Some(voice) = session.open_voice().filter(|_| offer == Offer::Takes) else {
        return Err(Failed(format!("the desktop takes no voice: {offer:?}")));
    };
    let switch = |on| microphone::switch(session, on);
    viewer.call("adding the microphone", switch(true))?;
    viewer.runtime.spawn(say(voice.clone(), tone(SPOKEN)));
    let outcome = record();
    voice.end();
    outcome?;
    viewer.call("removing the microphone", switch(false))
}

/// Records on the desktop until there is what the viewer speaks.
fn record() -> Result<(), Verdict> {
    let mut recorder = Tool::start("parec", Stdio::null(), Stdio::piped())?;
    let recording = recorder.child.stdout.take();
    let (send, pieces) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut recording = recording?;
        let mut piece = vec![0; 4 * PIECE];
        while recording.read_exact(&mut piece).is_ok() {
            let (samples, _) = piece.as_chunks();
            let samples: Vec<_> = samples.iter().copied().map(f32::from_le_bytes).collect();
            send.send(samples).ok()?;
        }
        Some(())
    });
    let deadline = Instant::now() + LIMIT;
    while Instant::now() < deadline {
        let left = deadline.saturating_duration_since(Instant::now());
        match pieces.recv_timeout(left) {
            Ok(piece) if is_tone(&piece, SPOKEN) => return Ok(()),
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => break,
            // Its output ends before it does.
            Err(RecvTimeoutError::Disconnected) => {
                return Err(Inconclusive("parec stopped recording".into()));
            }
        }
    }
    let reason = "the desktop does not record what the viewer speaks";
    Err(recorder.expired(reason.into()))
}

/// Sends `sound` until the `voice` ends, each packet once its last sample would have been recorded.
async fn say(voice: Voice, mut sound: impl Iterator<Item = f32>) {
    let codec = voice.codec();
    let mut recorded = tokio::time::interval(codec.packet_time());
    while voice.is_open() {
        let recorded = recorded.tick().await.into_std();
        let samples = (0..codec.samples(codec.packet_time())).zip(sound.by_ref());
        let samples = samples.map(|(_, sample)| sample).collect();
        voice.send(VoicePacket { samples, recorded });
    }
}

/// A program of the desktop that plays or records, which ends with this.
struct Tool {
    name: &'static str,
    child: Child,
}

impl Tool {
    fn start(name: &'static str, input: Stdio, output: Stdio) -> Result<Self, Verdict> {
        let mut command = Command::new(name);
        command.args(["--raw", "--format=float32le", "--channels=1"]);
        command.arg(format!("--rate={SAMPLE_RATE}"));
        let child = command.stdin(input).stdout(output).spawn();
        let child = child.map_err(|err| Inconclusive(format!("{name} does not start: {err}")))?;
        Ok(Self { name, child })
    }

    /// Returns the verdict on a wait that ran out for this `reason`, which is not the programs' fault
    /// if this one is gone.
    fn expired(&mut self, reason: String) -> Verdict {
        match self.child.try_wait() {
            Ok(None) => Expired(reason),
            ended => Inconclusive(format!("{} ended with {ended:?}: {reason}", self.name)),
        }
    }
}

impl Drop for Tool {
    fn drop(&mut self) {
        self.child.kill().and_then(|()| self.child.wait()).ok();
    }
}

fn tone(pitch: f32) -> impl Iterator<Item = f32> {
    // It has whole waves in a second, so one second goes over into the next.
    (0..SAMPLE_RATE)
        .cycle()
        .map(move |sample| 0.5 * (pitch * angle(sample)).sin())
}

/// How far a wave of 1 Hz is at this `sample` of a second.
fn angle(sample: u16) -> f32 {
    TAU * f32::from(sample) / f32::from(SAMPLE_RATE)
}

/// Whether nearly all that `samples` have is a tone of this `pitch`.
fn is_tone(samples: &[f32], pitch: f32) -> bool {
    let (mut sine, mut cosine, mut power, mut count) = (0.0, 0.0, 0.0, 0.0);
    for (place, sample) in (0..).zip(samples) {
        let (at_sine, at_cosine) = (pitch * angle(place)).sin_cos();
        sine += sample * at_sine;
        cosine += sample * at_cosine;
        power += sample * sample;
        count += 1.0;
    }
    // Of a pure tone, all the power is at its pitch.
    let at_pitch = 2.0 * (sine * sine + cosine * cosine) / count;
    power / count > 1e-4 && at_pitch > 0.8 * power
}

/// Says why a clipboard did not go over, which is not certain where the time ran out.
fn not_copied(what: &str, err: &std::io::Error) -> Verdict {
    let reason = format!("{what}: {err}");
    if err.kind() == std::io::ErrorKind::TimedOut {
        Expired(reason)
    } else {
        Failed(reason)
    }
}

/// What the scene reports, as `e2e/scene.py` describes it.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Report {
    Window(Option<Window>),
    Shown { number: u8, paused: f64 },
    Key { name: String, pressed: bool },
    Button { pressed: bool, x: u32, y: u32 },
    Copied(Copy),
}

/// A text on the clipboard, and its formatting if it has one.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Copy {
    text: String,
    html: Option<String>,
}

impl Copy {
    fn plain(text: &str) -> Self {
        Self {
            text: text.into(),
            html: None,
        }
    }

    /// Returns one of this session alone, which needs many messages, no two of them alike.
    fn long(place: &str) -> Self {
        let own = std::process::id();
        let lines = (0..20_000).map(|line| format!("line {line} {place} for {own}\n"));
        Self {
            text: lines.collect(),
            html: Some(format!("<b>formatted {place} for {own}</b>")),
        }
    }

    fn bytes(&self) -> Vec<u8> {
        let Self { text, html } = self;
        let (text, html) = (text.clone(), html.clone());
        CopiedText { text, html }.into_bytes()
    }
}

/// Where the scene's window is and what it gets.
#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Window {
    monitor: String,
    width: u32,
    height: u32,
    /// Whether the desktop has a keyboard and a mouse.
    input: bool,
    /// Whether the window has their focus.
    active: bool,
}

impl Window {
    fn size(&self) -> FrameSize {
        let &Self { width, height, .. } = self;
        FrameSize { width, height }
    }
}

struct Scene {
    reports: BufReader<TcpStream>,
    window: Window,
    /// What it was last asked to show.
    number: u8,
}

impl Scene {
    /// Connects to the scene once its window has the whole of the monitor `wanted`.
    fn connect(wanted: &str) -> Result<Self, Verdict> {
        let stream = TcpStream::connect(SCENE)?;
        stream.set_read_timeout(Some(LIMIT))?;
        let mut reports = BufReader::new(stream);
        loop {
            match read(&mut reports)? {
                Some(Report::Window(Some(window))) if window.monitor == wanted => {
                    return Ok(Self {
                        reports,
                        window,
                        number: 0,
                    });
                }
                Some(_) => {}
                None => return Err(Inconclusive(format!("the scene is not on {wanted}"))),
            }
        }
    }

    /// Returns the next report, or `None` when none comes within the limit.
    ///
    /// The window has to stay where it is and to keep the input that it has.
    fn next(&mut self) -> Result<Option<Report>, Verdict> {
        let report = read(&mut self.reports)?;
        if let Some(Report::Window(window)) = &report {
            let had = &self.window;
            let stays = |new: &&Window| new.monitor == had.monitor && new.size() == had.size();
            let Some(window) = window.as_ref().filter(stays) else {
                return Err(Inconclusive(format!("the scene left {had:?}")));
            };
            if had.input && !window.input {
                return Err(Failed("the keyboard or mouse of OS Services went".into()));
            }
            if had.active && !window.active {
                return Err(Inconclusive("the scene lost the focus".into()));
            }
            self.window = window.clone();
        }
        Ok(report)
    }

    /// Waits for the next report, which has to be `expected`.
    fn expect(&mut self, expected: &Report) -> Result<(), Verdict> {
        loop {
            return match self.next()? {
                Some(report) if report == *expected => Ok(()),
                // Wayland shows a window the clipboard each time that it gets the focus.
                Some(Report::Copied(_)) => continue,
                Some(report) => Err(Failed(format!(
                    "the scene got {report:?}, not {expected:?}"
                ))),
                None => Err(Expired(format!("the scene did not get {expected:?}"))),
            };
        }
    }

    /// Waits until the scene has the focus of the keyboard and the mouse.
    ///
    /// What they send before that is lost.
    fn wait_for_input(&mut self) -> Result<(), Verdict> {
        while !(self.window.input && self.window.active) {
            if self.next()?.is_none() {
                let reason = format!(
                    "the scene has no keyboard, mouse or focus: {:?}",
                    self.window
                );
                return Err(Inconclusive(reason));
            }
        }
        Ok(())
    }

    /// Has the scene put `copy` on the desktop's clipboard.
    fn copy(&mut self, copy: &Copy) -> Result<(), Verdict> {
        writeln!(
            self.reports.get_mut(),
            "{}",
            serde_json::json!({ "copy": copy })
        )?;
        self.wait_for_copy(copy)
    }

    /// Waits until the desktop's clipboard has `copy`.
    fn wait_for_copy(&mut self, copy: &Copy) -> Result<(), Verdict> {
        loop {
            match self.next()? {
                Some(Report::Copied(copied)) if copied == *copy => return Ok(()),
                Some(_) => {}
                None => {
                    let start = copy.text.lines().next();
                    return Err(Expired(format!("the scene did not see {start:?} copied")));
                }
            }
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
            tracing::info!("the scene says {:.200}", line.trim());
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
    sound: Receiver<EncodedAudio>,
    decoder: Decoder,
    gpu: Gpu,
    renderer: VideoRenderer,
    /// The size that a picture has to have.
    monitor: FrameSize,
    /// When it last asked for a keyframe; the first one comes by itself.
    asked: Instant,
    /// How many access units arrived.
    units: u64,
    /// The positions of the mouse that reach what the newest picture shows.
    reach: Reach,
    /// The newest picture, as it was drawn.
    picture: Option<Target>,
}

impl Viewer {
    fn connect(monitor: FrameSize) -> Result<Self, Verdict> {
        let viewer = std::fs::read_to_string(std::env::var("VIEWER_KEY")?)?;
        let options = SessionOptions {
            destination: Destination {
                addresses: vec![OS_SERVICES.parse()?],
                expected: Expected::Computer(Some(std::env::var("COMPUTER_KEY")?.parse()?)),
            },
            acquaintance: Acquaintance {
                own: Some(Arc::new(viewer.parse()?)),
                ..Acquaintance::default()
            },
            codecs: VideoCodecs {
                h265: true,
                h264: true,
            },
            video_from_computer: true,
            cipher: Cipher::default(),
            login: None,
            statistics: false,
            tap: None,
        };
        let runtime = Runtime::new()?;
        let gpu = Gpu::new(wgpu::Features::empty())?;
        let renderer = VideoRenderer::new(&gpu.device, FORMAT);
        let deadline = Instant::now() + LIMIT;
        let (session, mut events, video, sound) = loop {
            let (sender, video) = std::sync::mpsc::sync_channel(QUEUE);
            // Sound that nobody takes from it in time is dropped.
            let (speakers, sound) = std::sync::mpsc::sync_channel(QUEUE);
            let (mut options, audio) = (options.clone(), Some(Audio::Both(speakers)));
            match runtime.block_on(Session::connect(&mut options, sender, audio)) {
                Ok((session, events)) => break (session, events, video, sound),
                // OS Services starts with the desktop and may not listen yet.
                Err(ConnectError::Connect(_)) if Instant::now() < deadline => {
                    std::thread::sleep(PAUSE);
                }
                Err(err @ ConnectError::Socket(_)) => return Err(err.into()),
                Err(err) => {
                    let expired = matches!(err, ConnectError::Connect(_) | ConnectError::Timeout);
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
            sound,
            decoder: Decoder::with_context(&VideoContext::software(), Arc::default()),
            gpu,
            renderer,
            monitor,
            asked: Instant::now(),
            units: 0,
            reach: Reach::ALL,
            picture: None,
        })
    }

    /// Waits until OS Services offers all that the session uses, without which the viewer uses none of
    /// it.
    fn wait_for_offers(&self) -> Result<(), Verdict> {
        let mut state = self.session.device_state();
        self.wait_for("an offer of input, clipboard, files and a shell", async {
            let offered = state.wait_for(|state| {
                let video = &state.video;
                tracing::info!(?video, "OS Services offers");
                video
                    .guest_input
                    .is_some_and(|input| input.keyboard && input.mouse)
                    && video.guest_clipboard.is_some_and(|clipboard| {
                        clipboard.read && clipboard.write && clipboard.long_text
                    })
                    && video.guest_file.is_some_and(|file| file.receive)
                    && video.offers_terminal()
            });
            match offered.await {
                Ok(_) => Ok(()),
                Err(_) => Err(Failed("the session ended before the keys".into())),
            }
        })
    }

    /// Checks the rate and CPU usage together while both are current.
    fn wait_for_numbers(&self) -> Result<(), Verdict> {
        let state = self.session.device_state();
        let mut told = self.session.load();
        self.wait_for("the rate of the monitor and the load", async {
            let readings = numbers::follow(&self.session);
            tokio::pin!(readings);
            loop {
                tokio::select! {
                    done = &mut readings => {
                        done.map_err(|err| Failed(err.to_string()))?;
                        tracing::info!("this OS Services tells no numbers");
                        return Ok(());
                    }
                    changed = told.changed() => changed.map_err(|err| Failed(err.to_string()))?,
                }
                let rate = state.borrow().video.frame_rate();
                let load = told
                    .borrow_and_update()
                    .and_then(|load| load.at(Instant::now()));
                if let (Some(rate), Some(load)) = (rate, load) {
                    tracing::info!(rate, load, "OS Services tells its numbers");
                    if !(0.0..=1.0).contains(&load) {
                        return Err(Failed(format!("the load is no share: {load:?}")));
                    }
                    return Ok(());
                }
            }
        })
    }

    /// Makes a call of the viewer, which has a time limit of its own.
    fn call<T>(
        &self,
        what: &str,
        call: impl Future<Output = Result<T, CallError>>,
    ) -> Result<T, Verdict> {
        self.runtime.block_on(call).map_err(|err| match err {
            CallError::Timeout => Expired(format!("{what}: {err}")),
            err => Failed(format!("{what}: {:#}", eyre::Report::new(err))),
        })
    }

    fn wait_for(
        &self,
        what: &str,
        happens: impl Future<Output = Result<(), Verdict>>,
    ) -> Result<(), Verdict> {
        let limited = async { tokio::time::timeout(LIMIT, happens).await };
        let late = |_| Err(Expired(format!("{what} takes longer than {LIMIT:?}")));
        self.runtime.block_on(limited).unwrap_or_else(late)
    }

    /// Waits until the viewer reads what `is_there` takes from the desktop's clipboard, and returns
    /// its count, which an answer lacks while the clipboard changes.
    ///
    /// Its change can come after the scene has it.
    fn wait_for_clipboard(
        &self,
        is_there: impl Fn(&ClipboardContent) -> bool,
    ) -> Result<u64, Verdict> {
        let deadline = Instant::now() + LIMIT;
        loop {
            let held = self.call("reading the clipboard", guest::clipboard_get(&self.session))?;
            let count = held.count.filter(|_| is_there(&held));
            match (held.status, count) {
                (ClipboardStatus::Ok, Some(count)) => return Ok(count),
                // What was there before, while the new copy is on its way.
                (ClipboardStatus::Ok | ClipboardStatus::Empty, _) if Instant::now() < deadline => {
                    std::thread::sleep(PAUSE);
                }
                (ClipboardStatus::Ok | ClipboardStatus::Empty, _) => {
                    return Err(Expired(format!("the viewer still reads {held:?}")));
                }
                _ => return Err(Failed(format!("the viewer reads {held:?}"))),
            }
        }
    }

    /// Fetches what the desktop's clipboard has at this `count`, which has to be `copy`.
    fn fetch(&self, count: u64, copy: &Copy) -> Result<(), Verdict> {
        let what = "fetching the clipboard";
        self.wait_for(what, async {
            let read = download::read_copy(&self.session, Copied::Text, count).await;
            let read = read.map_err(|err| not_copied(what, &err))?;
            if read != copy.bytes() {
                return Err(Failed(format!("{what} brings another text or formatting")));
            }
            Ok(())
        })
    }

    /// Sends `copy` to the desktop, whose clipboard is at this `count`.
    fn send(&self, count: u64, copy: &Copy) -> Result<(), Verdict> {
        let what = "sending a long text";
        let bytes = copy.bytes();
        self.wait_for(what, async {
            let sent = download::write_copy(&self.session, Copied::Text, count, &bytes).await;
            match sent.map_err(|err| not_copied(what, &err))? {
                Some(_) => Ok(()),
                None => Err(Failed(format!("{what}: the desktop refuses it"))),
            }
        })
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
        let mut reaches = Vec::new();
        for unit in std::iter::once(unit).chain(self.video.try_iter().take(QUEUE)) {
            self.units += 1;
            reaches.push((self.units, Message::of(unit.codec, &unit.data).reach));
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
        let origin = reaches
            .into_iter()
            .find(|(tag, _)| frame.tag() == Some(*tag));
        let Some((_, reach)) = origin else {
            let reason = "the decoder does not say which unit a picture came from";
            return Err(Inconclusive(reason.into()));
        };
        self.reach = reach;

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
        let scaling = Scaling::default();
        let prepared = self
            .renderer
            .prepare(device, queue, &mut encoder, whole, scaling, 0.0);
        if let Some(prepared) = prepared {
            let mut pass = target.pass(&mut encoder, None);
            self.renderer.draw(&mut pass, &prepared);
        }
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
