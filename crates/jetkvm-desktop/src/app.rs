//! The windows: the viewer draws the newest frame and forwards keyboard and mouse input to
//! the target, and [`crate::side`] shows the metrics, the power controls and the settings.
//!
//! The picture gets the keyboard except for local shortcuts and Ctrl+Escape to leave full screen.
//! The target hears of the release of each key whose press it got, as long as the session lasts.

use std::collections::HashMap;
use std::net::IpAddr;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use jetkvm_desktop_client::discovery::Kind;
use jetkvm_desktop_client::guest::VideoRate;
use jetkvm_desktop_client::hid::{AbsoluteCoordinate, ClientMessage, MediaKey, MouseButtons};
use jetkvm_desktop_client::numbers::Load;
use jetkvm_desktop_client::pairing::PublicKey;
use jetkvm_desktop_client::pointer;
use jetkvm_desktop_client::power::Action as PowerAction;
use jetkvm_desktop_client::reach::Reach;
use jetkvm_desktop_client::session::{Cipher, Session, Statistics};
use jetkvm_desktop_client::state::{DeviceState, GuestInput, GuestOs, VideoState};
use jetkvm_desktop_client::system_state::{self, Broker, Feed, SystemState};
use jetkvm_desktop_video::{GraphicsDevice, Scaling, TooLarge, VideoRenderer, Viewport};
use tokio::sync::watch;
use winit::dpi::{LogicalPosition, PhysicalPosition, PhysicalSize};
use winit::event::{
    DropEvent, ElementState, KeyEvent, MouseButton, MouseScrollDelta, Touch, TouchPhase,
    WindowEvent,
};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{KeyCode, ModifiersState};
use winit::window::{CursorIcon, Fullscreen, Window, WindowId};

use crate::audio::SessionAudio;
use crate::audio::controls::{self, Change};
use crate::audio::microphone::{Light, Microphone};
use crate::bars;
use crate::clipboard::{Asked, CopyArrival, Fields, LocalClipboard};
use crate::computers::{Computers, Go};
use crate::config::{Config, Edits, Identity, Reader, Saving, Target, Writer};
use crate::connection::{self, Answer, Decision, Pending, Status, Why};
use crate::cursor::Cursor;
use crate::displays::Displays;
use crate::drawing::Ended;
use crate::follow::{Link as KeyboardLink, Message as Keyboard, NativeHandover, NativeKey};
use crate::graphics::{Canvas, Device, Devices};
use crate::guard::Guard;
use crate::guest::{self, ClipboardSync, FileDrop, Problem, Services, Transfer};
use crate::hud::Hud;
use crate::input::{Keys, Scroll, Stroke, mouse_button};
use crate::keymap::{self, Usage};
use crate::machine::{Direct, Machine, Offer};
use crate::measure::{self, Counts, FrameReports, Meter, Timing, milliseconds};
use crate::native::{self, Facts};
use crate::network::Inquiry;
use crate::notices::{Message, Notices};
use crate::passes::Passes;
use crate::pipeline::{DecoderOutput, Fate, PictureReport, ReadyFrame};
use crate::press::{KeyboardId, Press, Shortcuts};
use crate::prompts::AtTop;
use crate::question::{Dialog, Gate, Outcome, Password, Question, Work};
use crate::reach::Drag;
use crate::route::Whom;
use crate::shape::Shape;
use crate::shortcut::Shortcut;
use crate::side::SideWindow;
use crate::side::history::{History, Values};
use crate::side::path::{Cable, Flow, Jetkvm, Link, Path, Standby};
use crate::side::snapshot::{
    self, Absence, Action, Picture, Setting, Snapshot, Stream, WayState, Ways, device_problem,
    may_wake,
};
use crate::side::theme::Palette;
use crate::tasks::Tasks;
use crate::touch::{self, Touches};
use crate::tv::Tv;
use crate::unfinished::Unfinished;
use crate::ways::{ByWay, Preference, Way};
use crate::{Hardware, Playback, Preferences, UserEvent, WindowProxy, graphics, prompts};

/// How long a redraw that has to wait for the GPU lets pass before it looks again.
const GPU_POLL_INTERVAL: Duration = Duration::from_millis(1);

/// How long a redraw that could not create the lost surface again lets pass before it
/// tries again.
const SURFACE_RETRY_INTERVAL: Duration = Duration::from_millis(100);

/// The resources shared by successive viewers.
#[derive(Clone)]
pub struct Resources {
    pub devices: Rc<Devices>,
    pub clipboard: LocalClipboard,
    pub writer: Writer,
    /// All viewers in this app use the same local login session.
    #[cfg(target_os = "linux")]
    pub screen_lock: Rc<crate::guard::ScreenLock>,
}

/// The viewer of one computer, from the user's choice of it until they leave.
///
/// What it starts ends with it, so that nothing of one computer is left for the next.
pub struct App {
    /// All that runs beside this thread for the computer.
    tasks: Tasks,
    /// Creates the windows' surfaces, also again when one is lost.
    devices: Rc<Devices>,
    proxy: WindowProxy,
    config: Arc<Config>,
    target: Target,
    computers: Arc<Computers>,
    reader: Reader,
    /// Which of the two the user wants, for as long as they want either.
    preference: watch::Sender<Preference>,
    /// How the connection on each way is doing.
    statuses: ByWay<Status>,
    /// The way in use.
    way: Option<Way>,
    /// Its session.
    session: Option<Session>,
    input_ready: bool,
    keyboard_id: KeyboardId,
    /// What the current session's decoder hands over.
    output: Arc<DecoderOutput>,
    /// Whether the target is known to have a JetKVM.
    has_jetkvm: bool,
    /// The JetKVM, while it is connected and says how it powers the target.
    hardware: Option<Hardware>,
    view: Option<View>,
    /// When the event loop last woke.
    round: Instant,
    /// When the window has to be drawn again without anything happening before, if ever.
    redraw_at: Option<Instant>,
    /// What the connection on this way asks the user.
    dialog: Option<(Way, Dialog)>,
    password: Password,
    /// What the current session's device reports, until its session ends.
    device_state: Option<watch::Receiver<DeviceState>>,
    /// How its pointer looks, as the current session tells.
    pointer_look: Option<watch::Receiver<pointer::Look>>,
    cursor: Cursor,
    /// The current session's statistics.
    statistics: Option<watch::Receiver<Option<Statistics>>>,
    /// Asks for the network that the session goes over.
    inquiry: Inquiry,
    /// What the device last reported of its video, as the window took it from there.
    video_state: VideoState,
    /// The rate of the target's video, as the device last reported it.
    video_rate: Option<VideoRate>,
    stats: Stats,
    /// The picture on screen, or that the newest one is too large to be drawn; none while the
    /// window says for another reason why it shows none.
    picture: Option<Result<PictureReport, TooLarge>>,
    meter: Meter,
    frame_reports: FrameReports,
    /// What the side window's graphs show, across its closing and opening again.
    history: History,
    side: Option<Box<SideWindow>>,
    /// The next launch can use a new address while power controls still name this JetKVM.
    next_address: Option<String>,
    /// Whether the side window stays above other windows.
    side_on_top: bool,
    /// Whether the buttons at the top edge show.
    offers_buttons: bool,
    tv: Tv,
    drag: Drag,
    touches: Touches,
    pointer_source: PointerSource,
    /// Keeps X11 touch-emulated pointer entry from claiming the keyboard.
    pointer_from_touch: bool,
    scroll: Scroll,
    keys: Keys,
    send_all_keys: bool,
    follow_mouse: bool,
    keyboard: Option<KeyboardLink>,
    #[cfg(target_os = "linux")]
    screen_lock: Rc<crate::guard::ScreenLock>,
    keep_shortcuts: Vec<Shortcut>,
    /// This computer's clipboard, and what shares it with the target.
    local_clipboard: LocalClipboard,
    /// Shares it from [`Self::activate`] on.
    clipboard: Option<ClipboardSync>,
    /// Whether a paste shortcut can send a marked password.
    shares_secrets: bool,
    /// Keeps what the user copies for a question from every target, while the viewer asks one.
    asked: Option<Asked>,
    /// Why the text copied last was not shared, if it was not.
    clipboard_problem: Option<Problem>,
    /// Takes the settings the user changed, to save them.
    writer: Writer,
    saving: Saving,
    /// The session and its decision for each list still on its way from X11 or Wayland.
    pending_drops: HashMap<u32, FileDrop<Session>>,
    /// Windows and macOS deliver one file at a time in the same event batch.
    dropped: Option<Result<FileDrop<Session>, &'static str>>,
    /// The files that were dropped last, and those before that were still on their way.
    transfers: Vec<Transfer>,
    paste: guest::Paste,
    next_transfer: u64,
    transfer_turns: Arc<tokio::sync::Semaphore>,
    machine: Machine,
    /// What the viewer says briefly over the picture.
    notices: Notices,
    /// The HUD, with `--hud`.
    hud: Option<Hud>,
    /// The broker the connection follows the JetKVM's state on, until the viewer opens and
    /// hands it over.
    broker: Option<Broker>,
    /// How media plays; whether video may be decoded in hardware decides the graphics
    /// device too.
    playback: Playback,
    /// Whether the user muted the audio, across sessions; the player reads it.
    muted: Arc<AtomicBool>,
    /// How the video is scaled to the window.
    scaling: Scaling,
    full_screen_bars: bars::Theme,
    #[cfg(target_os = "macos")]
    menu_bar_icon: bool,
    /// The weakest encryption that a session takes.
    cipher: Cipher,
    /// What the current session's audio player reports.
    audio: Arc<SessionAudio>,
    /// Which display the current session shows.
    displays: Displays,
    /// The user's microphone, which is on only for the current session and while the side window is
    /// open.
    microphone: Microphone,
}

/// What exists only while the window does.
struct View {
    guard: Guard,
    window: Arc<Window>,
    shape: Shape,
    /// Creates the surface again when it is lost.
    instance: wgpu::Instance,
    surface: wgpu::Surface<'static>,
    facts: Facts,
    /// Whether the viewer has presented a picture of its own there, also one of only its background.
    ///
    /// The user cannot mean it before that, so nothing of theirs reaches it: see [`App::activate`].
    is_active: bool,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    /// See [`graphics::needs_frame_callbacks`].
    needs_frame_callbacks: bool,
    /// What the surface needs before the next draw, if anything.
    repair: Option<SurfaceRepair>,
    /// How often the surface was configured again, for the latency log.
    reconfigures: u32,
    video: VideoRenderer,
    egui: egui::Context,
    fields: Fields,
    egui_renderer: egui_wgpu::Renderer,
    passes: Passes,
    bars: bars::Layer,
    hint_until: Option<Instant>,
    /// Creates the pipelines of `video` ahead.
    shaders: Option<JoinHandle<()>>,
}

/// What is left of a viewer or a list once the user has left, of which nothing hears of them any more.
#[derive(Default)]
pub struct Left {
    /// The computer that the viewer was for.
    pub target: Option<Target>,
    pub windows: Windows,
    /// Its end waits a moment for the TV, which only the end of the app waits for.
    pub tv: Option<Tv>,
    pub unfinished: Unfinished,
    pub shaders: Option<JoinHandle<()>>,
}

/// The windows that one viewer hands to the next.
#[derive(Default)]
pub struct Windows {
    keys: Keys,
    viewer: Option<Still>,
    side: Side,
}

#[derive(Default)]
enum Side {
    #[default]
    Closed,
    Open(Box<SideWindow>),
    Reopen,
}

/// The viewer's window, which shows nothing of the computer that the user has left.
struct Still {
    /// It goes before the window, and once nothing decodes any more.
    surface: wgpu::Surface<'static>,
    window: Arc<Window>,
    shape: Shape,
    facts: Facts,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    /// See [`graphics::needs_frame_callbacks`].
    needs_frame_callbacks: bool,
    /// Only a window on its way to another computer needs a clearing draw.
    needs_clear: bool,
}

impl Windows {
    pub fn on_access(&mut self, event: accesskit_winit::Event) {
        if let Side::Open(side) = &mut self.side
            && side.id() == event.window_id
            && !matches!(
                event.window_event,
                accesskit_winit::WindowEvent::ActionRequested(_)
            )
        {
            side.on_access(event.window_event);
        }
    }

    pub fn is_viewer(&self, id: WindowId) -> bool {
        self.viewer
            .as_ref()
            .is_some_and(|viewer| viewer.window.id() == id)
    }

    /// Clears the old picture only if the next computer will use this window.
    pub fn hand_over(&mut self) {
        if let Some(viewer) = &mut self.viewer {
            viewer.needs_clear = true;
            viewer.request_clear();
        }
    }

    /// Takes them off the screen.
    pub fn hide(&mut self) {
        self.side = Side::Closed;
        if let Some(viewer) = &mut self.viewer {
            viewer.needs_clear = false;
            viewer.window.set_visible(false);
        }
    }

    /// Keeps the window up to date during a switch and reports drops that nobody could take.
    /// Returns whether the user closed the viewer.
    pub fn on_event(&mut self, id: WindowId, event: &WindowEvent, left: &mut Unfinished) -> bool {
        let closes = matches!(event, WindowEvent::CloseRequested);
        if let Side::Open(side) = &mut self.side
            && side.id() == id
        {
            side.on_change(event);
            if closes {
                self.side = Side::Closed;
            }
            return false;
        }
        let Some(viewer) = self
            .viewer
            .as_mut()
            .filter(|viewer| viewer.window.id() == id)
        else {
            return false;
        };
        viewer
            .facts
            .follow_viewer(viewer.window.fullscreen().is_some(), Some(event));
        match event {
            WindowEvent::RedrawRequested => viewer.clear(),
            WindowEvent::DroppedFile(_) => left.dropped = true,
            WindowEvent::Occluded(false) | WindowEvent::Resized(_) => viewer.request_clear(),
            WindowEvent::Focused(false) => self.keys = Keys::default(),
            WindowEvent::KeyboardInput { event, .. } => self.keys.inherit_event(event),
            _ => {}
        }
        closes
    }

    /// Leaves the next viewer to replace a lost side window.
    pub fn lose(&mut self, ended: &Ended) {
        if let Side::Open(side) = &self.side
            && side.id() == ended.window.id()
        {
            self.side = if ended.failure.is_none() {
                Side::Reopen
            } else {
                Side::Closed
            };
        }
    }
}

impl Still {
    fn can_clear(&self) -> bool {
        self.needs_clear && self.facts.drawable_size().is_some()
    }

    fn request_clear(&self) {
        if self.can_clear() {
            self.window.request_redraw();
        }
    }

    /// Draws nothing but black, the background of every viewer, once.
    fn clear(&mut self) {
        if !self.can_clear() {
            return;
        }
        let texture = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture)
            | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => texture,
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(&self.device, &self.config);
                self.window.request_redraw();
                return;
            }
            // The next viewer takes nothing from the user before it has drawn over it.
            _ => return,
        };
        let view = texture
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..wgpu::RenderPassDescriptor::default()
        });
        self.queue.submit([encoder.finish()]);
        if self.needs_frame_callbacks {
            self.window.pre_present_notify();
        }
        self.queue.present(texture);
        self.needs_clear = false;
    }
}

/// What a pass of egui comes to.
struct Pass {
    output: egui::FullOutput,
    /// The video behind the panels, if any.
    picture: Option<PictureReport>,
    /// What the user chose in it.
    choice: Option<Choice>,
}

/// Why the surface has to be configured again; each variant covers the ones before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SurfaceRepair {
    /// The window's size changed.
    Resized,
    /// The swapchain no longer matches the surface.
    Outdated,
    /// The surface is gone and has to be created again.
    Lost,
}

impl Drag {
    /// Whether a panel is under the pointer or still holds it after a press.
    ///
    /// A click can arrive before egui sees the move in its next pass.
    fn is_over_panel(&self, egui: &egui::Context, position: Option<PhysicalPosition<f64>>) -> bool {
        let is_dragging = self.buttons() != MouseButtons::default();
        let panel = position.filter(|_| !is_dragging).and_then(|position| {
            let scale = f64::from(egui.pixels_per_point());
            let LogicalPosition { x, y } = position.to_logical(scale);
            egui.layer_id_at(egui::pos2(x, y))
        });
        egui.egui_is_using_pointer()
            || panel.is_some_and(|layer| layer.order != egui::Order::Background)
    }

    /// A sleeping screen has no picture to aim at.
    fn wake(
        &self,
        source: &VideoState,
        area: Viewport,
        position: Option<PhysicalPosition<f64>>,
    ) -> Option<ClientMessage> {
        if self.buttons() != MouseButtons::default() || !may_wake(source) {
            return None;
        }
        let position = position?;
        let (x, y) = area.fraction_at(position.x, position.y);
        Some(ClientMessage::Pointer {
            x: AbsoluteCoordinate::from_fraction(x),
            y: AbsoluteCoordinate::from_fraction(y),
            buttons: MouseButtons::default(),
        })
    }
}

/// Which input device last positioned the pointer on the target.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PointerSource {
    #[default]
    Mouse,
    Touch,
}

/// The current session's frames shown, and the frame rate of each second, which is logged.
#[derive(Default)]
struct Stats {
    shown: u64,
    last_picture: Option<Instant>,
    /// When the current second started, and how many frames were shown by then.
    window_start: Option<Instant>,
    shown_before_window: u64,
}

impl Stats {
    /// Let pictures carry bar changes until a whole second of measurement passes without one.
    fn still_at(&self, now: Instant) -> Instant {
        self.last_picture
            .map_or(now, |last| last + Duration::from_secs(1))
    }

    /// Counts a frame presented at `presented`, with its timing when the decoder said which
    /// access unit its picture came from.
    fn record(&mut self, timing: Option<Timing>, presented: Instant) {
        self.shown += 1;
        self.last_picture = Some(presented);
        let start = *self.window_start.get_or_insert(presented);
        let elapsed = presented.duration_since(start);
        if elapsed >= Duration::from_secs(1) {
            #[expect(
                clippy::cast_precision_loss,
                reason = "frames per second are far below f64's exact integer range"
            )]
            let frames = (self.shown - self.shown_before_window) as f64;
            let frames_per_second = frames / elapsed.as_secs_f64();
            self.window_start = Some(presented);
            self.shown_before_window = self.shown;
            tracing::debug!(
                fps = format_args!("{frames_per_second:.1}"),
                // A field without a timing sample is left out rather than printed as `None`.
                decoded_ms = timing.map(|timing| timing.handed_out.as_millis()),
                submitted_ms = timing.map(|timing| timing.submitted.as_millis()),
                "video"
            );
        }
    }
}

impl App {
    pub fn new(
        tasks: Tasks,
        resources: Resources,
        proxy: WindowProxy,
        config: Arc<Config>,
        target: Target,
        preferences: Preferences,
    ) -> Self {
        let mut streaming = Tv::new(proxy.clone());
        if preferences.tv {
            streaming.switch(true);
        }
        Self {
            #[cfg(target_os = "linux")]
            screen_lock: resources.screen_lock,
            machine: Machine::default(),
            keys: Keys::default(),
            send_all_keys: preferences.send_all_keys,
            follow_mouse: preferences.follow_mouse,
            keyboard: None,
            keep_shortcuts: preferences.keep_shortcuts,
            clipboard: None,
            shares_secrets: preferences.share_clipboard_passwords,
            local_clipboard: resources.clipboard,
            asked: None,
            clipboard_problem: None,
            writer: resources.writer,
            saving: Saving::default(),
            microphone: Microphone::new(proxy.clone()),
            inquiry: Inquiry::new(proxy.clone()),
            tasks,
            devices: resources.devices,
            proxy,
            has_jetkvm: target.route.direct.is_some() || target.route.main.whom == Whom::JetKvm,
            computers: Arc::new(Computers::of(&config.connections().targets, Some(&target))),
            reader: Reader::default(),
            config,
            #[cfg(target_os = "macos")]
            menu_bar_icon: target.settings.show_menu_bar_icon(),
            target,
            preference: watch::Sender::default(),
            statuses: ByWay {
                direct: Status::Connecting { failure: None },
                jetkvm: Status::Connecting { failure: None },
            },
            way: None,
            session: None,
            input_ready: false,
            keyboard_id: KeyboardId::default(),
            output: Arc::default(),
            hardware: None,
            view: None,
            round: Instant::now(),
            redraw_at: None,
            dialog: None,
            password: Password::default(),
            device_state: None,
            pointer_look: None,
            cursor: Cursor::default(),
            statistics: None,
            video_state: VideoState::default(),
            video_rate: None,
            stats: Stats::default(),
            picture: None,
            meter: Meter::begin(Instant::now()),
            frame_reports: FrameReports::default(),
            history: History::default(),
            side: None,
            next_address: None,
            side_on_top: preferences.always_on_top,
            offers_buttons: false,
            tv: streaming,
            drag: Drag::default(),
            touches: Touches::default(),
            pointer_source: PointerSource::Mouse,
            pointer_from_touch: false,
            scroll: Scroll::default(),
            pending_drops: HashMap::new(),
            dropped: None,
            transfers: Vec::new(),
            paste: guest::Paste::default(),
            next_transfer: 0,
            transfer_turns: Arc::new(tokio::sync::Semaphore::new(1)),
            notices: Notices::default(),
            hud: preferences
                .hud
                .then(|| Hud::new(preferences.state_source.login_ignored)),
            broker: Some(preferences.state_source.broker),
            playback: preferences.playback,
            muted: Arc::new(AtomicBool::new(preferences.muted)),
            scaling: preferences.scaling,
            full_screen_bars: preferences.full_screen_bars,
            cipher: preferences.cipher,
            audio: Arc::default(),
            displays: Displays::default(),
        }
    }

    fn use_session(
        &mut self,
        way: Way,
        session: Session,
        input_ready: bool,
        output: Arc<DecoderOutput>,
        audio: Arc<SessionAudio>,
        displays: Displays,
    ) {
        self.end_keyboard();
        self.touches.cancel();
        self.pointer_source = PointerSource::Mouse;
        self.way = Some(way);
        self.notices.use_way(way, Instant::now());
        self.say_not_paired();
        if let Some(key) = session.computer() {
            self.recognize(key);
        }
        self.has_jetkvm = way == Way::Direct || session.kind() == Kind::JetKvm;
        self.device_state = Some(session.device_state());
        self.statistics = Some(session.statistics());
        self.pointer_look = Some(session.pointer());
        self.session = Some(session);
        self.keyboard_id = KeyboardId::next();
        self.audio = audio;
        self.offer_microphone();
        self.follow_pointer();
        self.set_input_ready(input_ready);
        self.output = output;
        // A wake-up still queued from the last session stands in for this one's first.
        self.take_device_state();
        self.sync_media_key_system();
        self.displays = displays;
    }

    /// Clears the active session while keeping Wake available for the selected computer.
    fn forget_session(&mut self) {
        self.end_keyboard();
        self.paste.disconnect();
        self.machine.disconnected();
        self.session = None;
        self.pointer_look = None;
        self.cursor.take(&pointer::Look::Unknown);
        self.way = None;
        self.set_input_ready(false);
        self.drag = Drag::default();
        self.touches.cancel();
        self.pointer_source = PointerSource::Mouse;
        self.scroll.reset();
        self.device_state = None;
        self.statistics = None;
        self.frame_reports = FrameReports::default();
        self.set_video_state(VideoState::default());
        self.video_rate = None;
        self.picture = None;
        self.notices.end_session();
        self.measure_anew();
        // The ended session's decoder and pictures are its connection's to retire; the window
        // draws from them no more.
        self.output = Arc::default();
        self.audio = Arc::default();
        self.displays = Displays::default();
        self.microphone.withdraw();
        if let Some(hud) = &mut self.hud {
            hud.reset();
        }
    }

    /// Forgets what was measured of the pictures, as they ended: the next ones are from another source,
    /// another session, or the same source after a pause.
    fn measure_anew(&mut self) {
        let now = Instant::now();
        self.stats = Stats::default();
        self.meter = Meter::begin(now);
        self.frame_reports.end_capture(now);
        // The graphs break here instead of joining the one source to the next, and the numbers show
        // nothing until the new one is measured.
        self.history.push(now, Values::default());
    }

    pub fn change_audio(&mut self, event_loop: &ActiveEventLoop, change: Change) {
        // The session or its controls may have changed since the user clicked.
        if !self.audio_controls().offers(change) {
            return;
        }
        match change {
            Change::Mute(muted) => {
                self.muted.store(muted, Ordering::Relaxed);
                let mut edits = Edits::default();
                edits.settings.audio = Some(!muted);
                self.save(edits);
            }
            Change::Record(_) => {
                // A start from the Mac menu also needs the window with the recording light.
                self.open_side(event_loop);
                if !self.has_side() {
                    return;
                }
                self.microphone.turn_on(&mut self.tasks);
                if self.microphone.light() == Light::On {
                    self.notices
                        .withdraw(&Message::MICROPHONE_STOPPED, Instant::now());
                }
            }
            Change::Stop(_) => self.end_microphone(),
        }
        self.show_news();
    }

    fn end_microphone(&mut self) {
        self.microphone.turn_off();
        if let Some(view) = &mut self.view {
            view.request_redraw();
        }
    }

    /// Takes over the session's newest statistics, if they changed since the last time.
    fn take_statistics(&mut self) {
        let newest = self
            .statistics
            .as_mut()
            .filter(|statistics| statistics.has_changed().unwrap_or(false))
            .and_then(|statistics| *statistics.borrow_and_update());
        if let Some(statistics) = newest {
            self.measure(statistics);
            self.update_side();
        }
    }

    fn on_hardware(&mut self, hardware: Option<Hardware>) {
        if hardware.is_none() {
            self.machine.hardware_ended();
        }
        self.hardware = hardware;
        self.take_device_state();
    }

    /// Takes new reports from the active session and the JetKVM's power extension and returns whether either changed.
    fn take_device_state(&mut self) -> bool {
        let newest = |states: &mut watch::Receiver<DeviceState>| {
            let changed = states.has_changed().unwrap_or(false);
            changed.then(|| states.borrow_and_update().clone())
        };
        let shown = self.device_state.as_mut().and_then(newest);
        let powering = self.hardware.as_mut();
        let powering = powering.and_then(|hardware| newest(&mut hardware.state));
        let any = shown.is_some() || powering.is_some();
        if let Some(DeviceState {
            video, video_rate, ..
        }) = shown
        {
            let is_shown = self.shown().is_some();
            self.notices
                .use_video(is_shown, &self.video_state, &video, Instant::now());
            if Absence::of(&video).is_some() {
                self.release_buttons();
                self.picture = None;
            } else if Absence::of(&self.video_state).is_some() {
                // The new picture may have come before this report, and a still screen sends no other.
                self.request_keyframe();
            }
            let ended = measure::ends(&self.video_state, &video);
            if ended {
                self.measure_anew();
            }
            if let Some(session) = self.session.as_ref().filter(|s| s.kind() == Kind::Computer) {
                let direct = video
                    .guest_power
                    .map(|power| Direct::Connected(power.wake(session)));
                self.machine.set_direct(direct);
            }
            let reported_frames = self.offers_frame_reports();
            self.set_video_state(video);
            if ended || reported_frames != self.offers_frame_reports() {
                self.report_frames(Instant::now());
            }
            self.video_rate = video_rate;
            self.say_input_problem();
        }
        if let Some(reading) = powering.and_then(|state| state.power) {
            self.machine.set_reading(reading);
        }
        any
    }

    fn set_video_state(&mut self, video: VideoState) {
        self.video_state = video;
        self.sync_media_key_system();
    }

    fn sync_media_key_system(&mut self) {
        let own = self.media_key_system();
        if let Some(link) = &mut self.keyboard {
            link.sync_media_key_system(own);
        }
        #[cfg(windows)]
        if let Some(view) = &self.view {
            let system = self
                .keyboard
                .as_ref()
                .filter(|link| link.forwards_keys())
                .map_or(own, |link| link.media_key_system);
            view.guard.set_media_key_system(system);
        }
    }

    fn media_key_system(&self) -> Option<GuestOs> {
        (self
            .session
            .as_ref()
            .is_some_and(|session| session.kind() == Kind::Computer)
            && self
                .video_state
                .guest_input
                .is_some_and(|input| input.media_keys))
        .then_some(self.video_state.guest_system)
    }

    fn offers_frame_reports(&self) -> bool {
        self.video_state.guest_frame_stats
            && self.video_state.ready
            && self.video_state.fps > 60.0
            && self
                .session
                .as_ref()
                .is_some_and(|session| session.kind() == Kind::Computer)
    }

    fn report_frames(&mut self, now: Instant) {
        let offered = self.offers_frame_reports();
        let Some(session) = self
            .session
            .as_ref()
            .filter(|_| offered || self.frame_reports.due().is_some())
        else {
            return;
        };
        let hz = self
            .view
            .as_ref()
            .filter(|view| view.facts.drawable_size().is_some())
            .and_then(|view| graphics::refresh_millihertz(&view.window))
            .map_or(0, |rate| rate.saturating_add(500) / 1000);
        let misses = session.video_queue_drops()
            + self.output.skipped.load(Ordering::Relaxed)
            + self.output.slot.replaced();
        if let Some(report) = self.frame_reports.sample(now, offered, hz, misses) {
            session.report_frame_stats(report);
        }
    }

    /// Returns which input OS Services takes, which it can say only while it shows a picture: the
    /// desktop has no place for the mouse on a screen that sleeps.
    fn guest_input(&self) -> Option<GuestInput> {
        self.video_state
            .guest_input
            .filter(|_| self.video_state.ready)
    }

    /// Returns what is wrong with the keyboard and mouse on the target, if anything is.
    fn input_problem(&self) -> Option<Problem> {
        let is_beyond = self.shown_reach().is_empty();
        let beyond = is_beyond.then_some(guest::BEYOND_THE_MOUSE);
        self.guest_input().and_then(guest::input_problem).or(beyond)
    }

    /// Says what is wrong with the keyboard and mouse, if that is new.
    ///
    /// Without a picture, nothing tells whether it is over.
    fn say_input_problem(&mut self) {
        if self.guest_input().is_some() || self.shown().is_some() {
            let message = self.input_problem().map(|problem| problem.message);
            self.notices.use_input(message, Instant::now());
        }
    }

    /// Returns what the picture on screen is, while there is one.
    fn shown(&self) -> Option<PictureReport> {
        self.picture?.ok()
    }

    /// Measures the session as of its new `statistics`, for the HUD and the side window.
    fn measure(&mut self, statistics: Statistics) {
        let measurement = self.meter.measure(
            statistics,
            Counts {
                shown: self.stats.shown,
                replaced: self.output.slot.replaced(),
                skipped: self.output.skipped.load(Ordering::Relaxed),
                decoded: self.output.decoded.load(Ordering::Relaxed),
            },
        );
        let shown = self.shown();
        let hardware = self.hardware.as_ref();
        let feed = hardware.map(|hardware| hardware.device.borrow().clone());
        if let Some(hud) = &mut self.hud {
            hud.sample(
                &measurement,
                shown.as_ref(),
                &self.video_state,
                feed.as_ref(),
            );
        }

        let report = statistics.video.and_then(|video| video.receiver_report);
        let round_trip = statistics.ice_round_trip.map(milliseconds);
        let rates = &measurement.rates;
        let state = feed
            .as_ref()
            .and_then(|feed| fresh(feed, measurement.taken));
        self.history.push(
            measurement.taken,
            Values {
                latency: measurement.latency.filter(|_| self.video_state.ready),
                bitrate: rates.bits.map(|bits| bits / 1e6),
                round_trip,
                jitter: report.map(|report| milliseconds(report.jitter)),
                loss: report.map(|report| f64::from(report.loss) * 100.0),
                load: state.map(|state| state.load() * 100.0),
                temperature: state.and_then(SystemState::temperature),
                memory: state
                    .and_then(SystemState::memory)
                    .map(|memory| memory.share() * 100.0),
                cpu: measurement.cpu.map(|share| share * 100.0),
                target_load: self
                    .target_load()
                    .and_then(|load| load.at(measurement.taken))
                    .map(|share| share * 100.0),
                dropped: [rates.dropped, rates.skipped, rates.replaced]
                    .into_iter()
                    .sum(),
                shown: rates.shown.filter(|_| self.video_state.ready),
            },
        );
    }

    /// Returns how busy the target last said it is, which only a computer with a new enough OS
    /// Services says.
    fn target_load(&self) -> Option<Load> {
        *self.session.as_ref()?.load().borrow()
    }

    /// Returns the picture that the viewer shows, or why it shows none.
    fn presented(&self) -> Result<PictureReport, Absence> {
        let status = self.statuses.of(self.shown_way());
        snapshot::presented(status, &self.video_state, self.picture.as_ref())
    }

    /// Returns the positions of the mouse that reach what the picture on screen shows.
    fn shown_reach(&self) -> Reach {
        self.shown()
            .and_then(|picture| picture.reach)
            .unwrap_or(Reach::ALL)
    }

    /// Returns the way whose state the viewer shows and whose questions it asks: the one in use, or else
    /// the JetKVM's, which always leads to the target.
    ///
    /// While somebody else is connected directly, the JetKVM's leads nowhere before the user has decided.
    fn shown_way(&self) -> Way {
        self.way.unwrap_or(match self.statuses.direct {
            Status::Asking(_) => Way::Direct,
            _ => Way::JetKvm,
        })
    }

    /// Returns how the two ways to the target are doing, where there are two.
    fn ways(&self) -> Option<Ways> {
        self.target.route.direct.as_ref()?;
        let preference = *self.preference.borrow();
        let state = |way| {
            WayState::of(
                way,
                self.statuses.of(way),
                self.way == Some(way),
                preference,
                self.asks_password().is_some(),
            )
        };
        Some(Ways {
            preference,
            direct: state(Way::Direct),
            jetkvm: state(Way::JetKvm),
        })
    }

    /// Returns the way the picture takes, over the session in use.
    fn path(&self) -> Path {
        let Some(way) = self.way else {
            let direct = self.target.route.direct.as_ref().map(|_| Way::Direct);
            let ways = direct.into_iter().chain([Way::JetKvm]);
            let wanted = ways.filter(|way| way.is_wanted(*self.preference.borrow()));
            let statuses = wanted.map(|way| self.statuses.of(way));
            return Path::without_session(self.has_jetkvm, statuses);
        };
        let jetkvm = self.has_jetkvm.then(|| match way {
            Way::Direct => Jetkvm::Beside(Standby::of(&self.statuses.jetkvm)),
            Way::JetKvm => Jetkvm::OnTheWay(Cable::of(&self.video_state)),
        });
        let link = Link::Connected {
            network: self
                .remote()
                .and_then(|address| self.inquiry.answer(address)),
            picture: if self.shown().is_some() {
                Flow::Shown
            } else if Absence::of(&self.video_state).is_some() {
                Flow::Missing
            } else {
                Flow::Waiting
            },
            tv: self.tv.state().plays(),
        };
        Path { jetkvm, link }
    }

    /// Returns the address that the session in use runs to, once it has found one.
    fn remote(&self) -> Option<IpAddr> {
        self.statistics.as_ref()?.borrow().as_ref()?.remote
    }

    pub fn microphone_control(&self) -> controls::Control {
        self.microphone
            .view()
            .control(self.playback, &self.video_state)
    }

    fn audio_controls(&self) -> controls::Controls {
        let mut controls = controls::Controls::new(
            self.playback,
            &self.video_state,
            self.audio.status().as_ref(),
            self.muted.load(Ordering::Relaxed),
            self.microphone.view(),
        );
        if self.audio.speakers_playing() {
            let note = controls.sound_note.get_or_insert_with(String::new);
            if !note.is_empty() {
                note.push(' ');
            }
            note.push_str("The other computer's speakers are still on.");
        }
        controls
    }

    /// Returns everything the side window shows, as of now.
    fn snapshot(&self) -> Snapshot {
        let path = self.path();
        let address = self.target.route.address();
        let command = self.config.command_line();
        Snapshot {
            computers: Arc::clone(&self.computers),
            history: self.history.clone(),
            path,
            stream: match self.presented() {
                Ok(report) => Stream::Picture(Picture::of(path, &report, &self.video_state)),
                Err(absence) => Stream::Absent(absence),
            },
            tells_load: self.target_load().is_some(),
            machine: self.machine.controls(self.computers.title(), &address),
            services: self
                .session
                .as_ref()
                .map(|_| Services::of(&self.video_state)),
            clipboard_problem: self
                .clipboard_problem
                .as_ref()
                .or_else(|| guest::clipboard_problem(&self.video_state))
                .map(|problem| problem.reason),
            input_problem: self.input_problem().map(|problem| problem.reason),
            paste: self.paste.state.clone(),
            shortcuts: self.shortcuts(),
            paste_offer: self.paste_offer(),
            transfers: self.transfers.clone(),
            video_rate: self.video_rate.clone(),
            displays: self.video_state.guest_displays.clone(),
            missing_display: self.displays.missing(&self.video_state.guest_displays),
            audio: self.audio_controls(),
            scaling: self.scaling,
            full_screen_bars: self.full_screen_bars,
            #[cfg(target_os = "macos")]
            menu_bar_icon: self.menu_bar_icon,
            decoder: self.shown().and_then(|picture| picture.backend),
            software_decoding: command
                .software_decoding
                .is_none()
                .then_some(self.target.settings.software_decoding.unwrap_or(false)),
            open_at_launch: self.target.settings.open_at_launch(),
            mqtt_broker: (self.has_jetkvm && command.mqtt_broker.is_none())
                .then(|| self.target.settings.mqtt_broker.clone().unwrap_or_default()),
            saved_address: self.target.saved_address().map(|saved| {
                self.next_address
                    .clone()
                    .unwrap_or_else(|| saved.to_string())
            }),
            uses_password_file: self.target.route.password_file.is_some(),
            address,
            has_jetkvm: self.has_jetkvm,
            ways: self.ways(),
            device_problem: self
                .hardware
                .as_ref()
                .and_then(|hardware| device_problem(&hardware.device.borrow())),
            network_hint: self
                .statistics
                .as_ref()
                .and_then(|statistics| statistics.borrow().as_ref()?.network_hint),
            on_top: self
                .view
                .as_ref()
                // On Wayland, no window can stay above the others.
                .filter(|view| !graphics::is_on_wayland(&view.window))
                .map(|_| self.side_on_top),
            is_full: self.is_full(),
            send_all_keys: self.send_all_keys,
            follow_mouse: self
                .follow_mouse
                .then(|| self.has_keyboard() && self.takes_input()),
            #[cfg(target_os = "linux")]
            needs_lock: self
                .view
                .as_ref()
                .is_some_and(|view| self.screen_lock.needed(&view.guard)),
            tv_on: self.tv.is_switched_on(),
            tv: self.tv.state().clone(),
            tvs_unforgotten: self.tv.unforgotten().map(ToOwned::to_owned),
            settings_unsaved: self.saving.problem().cloned(),
        }
    }

    /// Asks the JetKVM for a keyframe, which the TV needs.
    fn request_keyframe(&self) {
        if let Some(session) = &self.session {
            session.request_keyframe();
        }
    }

    fn bar_facts(&self) -> Option<bars::Facts> {
        let picture = self.shown()?;
        let jetkvm = match self.path().jetkvm {
            Some(Jetkvm::OnTheWay(Some(Cable::Hdmi))) => bars::Jetkvm::Encodes,
            Some(Jetkvm::OnTheWay(_)) => bars::Jetkvm::Passes,
            Some(Jetkvm::Beside(_)) | None => bars::Jetkvm::Aside,
        };
        let latest = self.history.latest()?;
        let numbers = if matches!(
            self.statuses.of(self.shown_way()),
            Status::Connected { failure: Some(_) }
        ) {
            Err(bars::Stopped::Reconnecting)
        } else if let Some(last) = self.stats.last_picture
            && last.elapsed() >= Duration::from_secs(3)
        {
            Err(bars::Stopped::Silent(last.elapsed().as_secs()))
        } else {
            Ok(bars::Numbers {
                latency: self.history.live()?,
                frames: latest.shown?,
                loss: latest.loss,
                rate: latest.bitrate,
            })
        };
        Some(bars::Facts {
            name: self.computers.title().to_owned(),
            jetkvm,
            size: [picture.size.width, picture.size.height],
            numbers,
            verdict: self.history.verdict(),
            microphone: self.microphone.light() != Light::Off,
        })
    }

    /// Brings both views of the connection up to date, even with the side window closed.
    fn update_side(&mut self) {
        if self.full_screen_bars != bars::Theme::Off && self.is_full() {
            let facts = self.bar_facts();
            if let Some(view) = &mut self.view {
                view.bars.tell(facts);
            }
        }
        let sees_network = self.side.as_deref().is_some_and(SideWindow::shows_metrics);
        let address = self.remote().filter(|_| sees_network);
        self.inquiry.follow(address, &mut self.tasks);
        if let Some(side) = &self.side {
            side.show(self.snapshot());
        }
    }

    /// Brings the side window to the front, opening it if needed.
    pub fn show_side(&mut self, event_loop: &ActiveEventLoop) {
        self.open_side(event_loop);
        if let (Some(side), Some(view)) = (&self.side, &self.view) {
            side.focus(&view.window);
        }
    }

    fn open_side(&mut self, event_loop: &ActiveEventLoop) {
        let (None, Some(view)) = (&self.side, &self.view) else {
            return;
        };
        let opened = SideWindow::open(
            event_loop,
            &self.devices,
            &view.window,
            &self.proxy,
            self.snapshot(),
            #[cfg(target_os = "linux")]
            self.local_clipboard.clone(),
        );
        match opened {
            Ok(side) => {
                self.side = Some(Box::new(side));
                self.keep_side_on_top();
            }
            Err(err) => {
                tracing::error!(%err, "opening the side window failed");
                self.machine.cancel();
            }
        }
    }

    /// Suspends the side window's always-on-top setting while the viewer fills the screen.
    fn keep_side_on_top(&self) {
        if let Some(side) = &self.side {
            side.keep_on_top(self.side_on_top && !self.is_full());
        }
    }

    /// Closes the side window, and with it the microphone and a confirmation that waits there.
    fn close_side(&mut self) {
        self.machine.cancel();
        self.end_microphone();
        self.side = None;
        self.update_side();
    }

    pub fn has_side(&self) -> bool {
        self.side.is_some()
    }

    /// Carries on after the thread of a window `ended` by itself, if it was that of the side window.
    pub fn lose_side(&mut self, event_loop: &ActiveEventLoop, ended: &Ended) {
        let lost = self.side.take_if(|side| side.id() == ended.window.id());
        if lost.is_some() {
            self.close_side();
            if ended.failure.is_none() {
                self.open_side(event_loop);
            }
        }
    }

    /// An unsaved address can acquire a settings destination as soon as the computer proves its key.
    fn recognize(&mut self, key: PublicKey) {
        let known = self.target.route.to_computer().whom.key();
        let is_known = known.is_some_and(|known| known.key == key);
        if !is_known {
            self.machine.set_direct(None);
        } else if !matches!(self.target.identity, Identity::Address(_)) {
            return;
        }
        self.config.proved(&mut self.target, key);
        self.list_computers();
        self.reader
            .begin(&self.config, &mut self.tasks, &self.proxy);
    }

    /// Refreshes the list after the viewer has learned a computer's key.
    fn on_read(&mut self, number: u64, config: Result<Arc<Config>, String>) {
        if !self.reader.is_last(number) {
            return;
        }
        self.config = match config {
            Ok(config) => config,
            Err(reason) => {
                tracing::warn!("{reason}");
                return;
            }
        };
        if let Some(known) = self.target.route.to_computer().whom.key()
            && let Some(target) = self.config.recognize(&self.target, &known.key)
        {
            self.target = target;
        }
        self.list_computers();
    }

    /// Takes the names and the list of the computers from the settings as they are now.
    fn list_computers(&mut self) {
        let saved = self.config.connections().targets;
        self.computers = Arc::new(Computers::of(&saved, Some(&self.target)));
        if let Some(view) = &mut self.view {
            if view.is_active {
                view.window.set_title(self.computers.title());
            }
            view.request_redraw();
        }
    }

    /// Returns the computers to go to, and the one that this viewer is for.
    pub fn computers(&self) -> &Arc<Computers> {
        &self.computers
    }

    /// Returns the settings that it goes by.
    pub fn config(&self) -> &Arc<Config> {
        &self.config
    }

    /// Returns the one that this viewer is for.
    pub fn target(&self) -> &Target {
        &self.target
    }

    /// Listen from the moment the window opens so even an early drop gets an answer.
    #[cfg(target_os = "linux")]
    pub fn take_files(&self, taker: &crate::wayland_drops::Taker) {
        if let Some(view) = &self.view {
            taker.set(&view.window, self.proxy.clone());
        }
    }

    /// Begins to be the one that the user means, as they can see from now on.
    ///
    /// Their keys, clicks, files, clipboard and microphone are for this computer from here on, and nothing else
    /// begins any of it.
    fn activate(&mut self) {
        let Some(view) = &mut self.view else {
            return;
        };
        view.is_active = true;
        view.window.set_title(self.computers.title());
        self.keys.begin();
        self.clipboard = Some(ClipboardSync::new(
            &mut self.tasks,
            self.proxy.clone(),
            self.local_clipboard.share(self.shares_secrets),
        ));
        self.offer_microphone();
    }

    /// Only ask about the microphone if the active session can carry our voice.
    fn offer_microphone(&mut self) {
        if self.is_active()
            && let Some(session) = &self.session
            && session.voice_codec().is_some()
        {
            self.microphone
                .offer(session.clone(), Arc::clone(&self.audio), &mut self.tasks);
        }
    }

    /// Whether what the user does with this computer's keyboard, mouse and clipboard is meant for the target.
    pub fn is_active(&self) -> bool {
        self.view.as_ref().is_some_and(|view| view.is_active)
    }

    fn is_focused(&self) -> bool {
        self.view.as_ref().is_some_and(|view| view.facts.is_focused)
    }

    /// Takes the viewer out of the app, as the user leaves its computer.
    ///
    /// The peers let go of every key and button before their decoders stop.
    pub fn leave(mut self) -> (Left, Tasks) {
        // Nothing that is said from now on goes there.
        self.microphone.withdraw();
        self.end_keyboard();
        self.notices.finish_drop(&mut self.transfers);
        let unfinished = Unfinished {
            name: self.computers.title().to_owned(),
            previous: self.notices.unseen(),
            dropped: self.dropped.is_some(),
            pending_drops: self.pending_drops.into_keys().collect(),
            saving: self.saving,
            transfers: self.transfers,
            paste: self.paste.active(),
            missed: self.notices.missed(),
            action: self.machine.into_sending(),
        };
        let Self {
            tasks,
            target,
            view,
            side,
            tv,
            ..
        } = self;
        let (viewer, shaders) = view.map(View::into_still).unzip();
        self.keys.leave();
        let left = Left {
            target: Some(target),
            windows: Windows {
                viewer,
                side: side.map_or(Side::Closed, Side::Open),
                keys: self.keys,
            },
            tv: Some(tv),
            unfinished,
            shaders: shaders.flatten(),
        };
        (left, tasks)
    }

    /// Asks in the side window whether to power the target as `offer` says.
    pub fn ask(&mut self, event_loop: &ActiveEventLoop, offer: Offer) {
        self.machine.ask(offer);
        self.show_side(event_loop);
        self.update_side();
    }

    /// Returns the power controls, which the menu bar shows too.
    pub fn machine(&self) -> &Machine {
        &self.machine
    }

    #[cfg(target_os = "macos")]
    pub fn shows_menu_bar_icon(&self) -> bool {
        self.menu_bar_icon
    }

    #[cfg(target_os = "macos")]
    pub fn menu_bar_latency(&self) -> Option<crate::verdict::Live> {
        let reading = self.history.reading()?;
        self.presented().ok()?;
        Some(reading)
    }

    /// Whether the user has begun to type the JetKVM's password in the viewer.
    ///
    /// Where the direct way comes up meanwhile, the prompt stays until that is done, and the target
    /// gets no input, which would be the rest of the password.
    fn types_password(&self) -> bool {
        self.password.is_typed() && matches!(self.statuses.jetkvm, Status::PasswordRequired { .. })
    }

    /// Returns what the JetKVM says to a password, where the viewer asks for that.
    fn asks_password(&self) -> Option<Gate> {
        let is_shown = self.shown_way() == Way::JetKvm;
        match &self.statuses.jetkvm {
            Status::PasswordRequired { reason, password } if is_shown || self.types_password() => {
                let reason = reason.clone();
                Some(match password {
                    Some(_) => Gate::Open { reason },
                    None => Gate::Shut {
                        reason: reason.unwrap_or_default(),
                    },
                })
            }
            Status::Connecting { failure: None } if is_shown && self.password.is_checking() => {
                Some(Gate::Checking)
            }
            _ => None,
        }
    }

    /// Whether the viewer asks the user something, which has the whole window and all that they enter.
    fn is_asking(&self) -> bool {
        self.dialog.is_some() || self.asks_password().is_some()
    }

    fn set_input_ready(&mut self, ready: bool) {
        self.input_ready = ready;
        if ready {
            self.keys.begin();
        }
    }

    fn takes_input(&self) -> bool {
        self.input_ready && self.is_active() && !self.is_asking()
    }

    fn wants_shortcuts(&self, is_full: bool) -> bool {
        (is_full || self.send_all_keys) && self.takes_input() && self.is_focused()
    }

    fn forwards_keys(&self) -> bool {
        self.keyboard
            .as_ref()
            .is_some_and(KeyboardLink::forwards_keys)
    }

    fn has_keyboard(&self) -> bool {
        self.keyboard.as_ref().map_or_else(
            || self.is_focused(),
            |link| {
                if link.finished {
                    self.is_focused()
                } else {
                    link.has_keyboard()
                }
            },
        )
    }

    fn can_follow(&self, full: bool) -> bool {
        self.follow_mouse
            && full
            && self.takes_input()
            && !self.tv.asks_pin()
            && self.view.as_ref().is_some_and(|view| {
                view.facts.drawable_size().is_some() && !view.egui.egui_wants_keyboard_input()
            })
    }

    fn close_keyboard_link(&mut self) -> Option<KeyboardLink> {
        let link = self.keyboard.take()?;
        if let Some(clipboard) = &self.clipboard {
            clipboard.copy_arrived(CopyArrival::Failed);
        }
        Some(link)
    }

    fn stop_following(&mut self) {
        if let Some(mut link) = self.close_keyboard_link() {
            if link.focused {
                self.keys.stop_forwarding();
            } else if !link.finished && self.keys.has_presses() {
                self.release_keys();
                self.keys = Keys::default();
            }
            self.share_clipboard();
            self.sync_media_key_system();
            if let Some(native) = link.native.take() {
                self.deliver_native_keys(native.keys);
            }
            self.update_side();
        }
    }

    fn hand_over_clipboard(&mut self) {
        if !self.local_clipboard.needs_focus()
            && let (Some(link), Some(clipboard)) = (&self.keyboard, &self.clipboard)
        {
            if link.has_keyboard() {
                clipboard.expect_copy();
            } else {
                link.acknowledge(clipboard.relinquish(), &mut self.tasks);
            }
        }
        self.share_clipboard();
    }

    fn follow_mouse(&mut self, full: bool) {
        if !self.can_follow(full) {
            self.stop_following();
            return;
        }
        let focused = self.is_focused();
        let here = !self.pointer_from_touch
            && self
                .view
                .as_ref()
                .is_some_and(|view| view.facts.is_pointed_at);
        if self.keyboard.as_ref().is_some_and(|link| {
            if link.focused {
                link.finished && focused
            } else {
                !link.connected() && (focused || !here)
                    || link
                        .native
                        .as_ref()
                        .is_some_and(|native| native.deadline <= Instant::now())
            }
        }) {
            self.stop_following();
        }
        if self.touches.owns_pointer() {
            self.close_finished_keyboard();
            return;
        }
        if self.keyboard.is_none() && (focused || here) {
            self.keyboard = Some(KeyboardLink::start(
                focused,
                &mut self.tasks,
                self.proxy.clone(),
            ));
        }
        self.sync_media_key_system();
        if let Some(link) = &mut self.keyboard
            && !link.finished
            && link.focused == focused
            && link.follow(here, self.drag.buttons())
        {
            self.hand_over_clipboard();
            self.sync_media_key_system();
            self.update_side();
        }
        self.close_finished_keyboard();
    }

    fn close_finished_keyboard(&mut self) {
        if self.is_focused()
            && self
                .keyboard
                .as_ref()
                .is_some_and(|link| !link.focused && link.finished)
            && !self
                .clipboard
                .as_ref()
                .is_some_and(ClipboardSync::awaiting_copy)
        {
            self.stop_following();
        }
    }

    fn queue_native_key(&mut self, key: impl FnOnce() -> NativeKey) -> bool {
        let Some(native) = self.keyboard.as_mut().and_then(|link| link.native.as_mut()) else {
            return false;
        };
        if native.push(key) {
            return true;
        }
        self.stop_following();
        false
    }

    fn deliver_native_keys(&mut self, keys: Vec<NativeKey>) {
        if !self.is_focused() {
            return;
        }
        for key in keys {
            match key {
                NativeKey::Window(event, counting, synthetic) => {
                    self.on_key(&event, counting, synthetic, self.is_full());
                }
                #[cfg(target_os = "macos")]
                NativeKey::Modifiers(modifiers) => self.release_inactive_modifiers(modifiers),
                #[cfg(windows)]
                NativeKey::Captured(stroke) => {
                    self.on_stroke(stroke, false, false, self.is_full());
                }
                NativeKey::CapsLock => self.send_caps_lock(),
            }
        }
    }

    fn on_keyboard(&mut self) {
        use tokio::sync::mpsc::error::TryRecvError;
        let full = self.is_full();
        if !self.can_follow(full) {
            return self.stop_following();
        }
        while let Some(link) = &mut self.keyboard {
            let message = match link.next() {
                Ok(message) => message,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return self.stop_following(),
            };
            match message {
                Keyboard::Pointing(here) if link.focused => {
                    link.pointing = here;
                    self.follow_mouse(full);
                }
                Keyboard::MediaKeys(system) if link.focused => {
                    link.media_key_system = system;
                    self.sync_media_key_system();
                }
                Keyboard::Grant(granted) if !link.focused => {
                    link.grant(granted);
                    self.hand_over_clipboard();
                    self.update_side();
                    if granted && !self.touches.owns_pointer() {
                        self.on_pointer_move();
                    }
                }
                Keyboard::ClipboardDone { turn, copy } => {
                    if turn == link.turn
                        && let Some(clipboard) = &self.clipboard
                    {
                        clipboard.copy_arrived(copy);
                    }
                }
                Keyboard::Finish if !link.focused && !link.finished => {
                    link.finished = true;
                    let native = link.native.take();
                    self.share_clipboard();
                    let held = native
                        .as_ref()
                        .map_or(&[][..], |native| native.held.as_slice());
                    for release in self.keys.release_unconfirmed(held, &self.keep_shortcuts) {
                        self.send(release);
                    }
                    if let Some(native) = native {
                        self.deliver_native_keys(native.keys);
                    }
                    self.update_side();
                }
                Keyboard::Key { stroke, repeat }
                    if !link.focused
                        && !link.finished
                        && (link.has_keyboard() || !stroke.state.is_pressed()) =>
                {
                    self.route_stroke(stroke, repeat, false, full);
                }
                Keyboard::ExitFullScreen if !link.focused && link.has_keyboard() => {
                    self.exit_full_screen();
                    return self.stop_following();
                }
                Keyboard::CapsLock if !link.focused && link.has_keyboard() => self.send_caps_lock(),
                #[cfg(target_os = "linux")]
                Keyboard::CancelSuper if !link.focused => self.keys.cancel_super_tap(),
                _ => return self.stop_following(),
            }
        }
        self.close_finished_keyboard();
    }

    fn send(&mut self, message: ClientMessage) -> bool {
        let Some(session) = self.session.as_ref().filter(|_| self.takes_input()) else {
            return false;
        };
        for report in self.keys.reports(message, &self.keep_shortcuts) {
            session.send_hid(report);
        }
        true
    }

    /// Only native presses can still deliver a release after the link closes.
    fn end_keyboard(&mut self) {
        match self.close_keyboard_link() {
            Some(link) if !link.focused => self.keys = Keys::default(),
            Some(_) => {
                self.keys.stop_forwarding();
                self.keys.end_session();
            }
            None => self.keys.end_session(),
        }
    }

    /// Releases every key and button on the target, for example when the window loses focus.
    fn release_all(&mut self) {
        self.end_keyboard();
        self.release_keys();
        self.release_buttons();
    }

    fn release_keys(&mut self) {
        let release = self.keys.release();
        self.send(release);
    }

    pub fn shortcuts(&self) -> Shortcuts {
        let session = self.session.as_ref().filter(|_| self.takes_input());
        self.keyboard_id
            .offers(session.map(Session::kind), &self.video_state)
    }

    pub fn press(&mut self, press: Press) {
        if self.shortcuts().presses().any(|offered| offered == press) {
            for message in press.messages(&mut self.keys) {
                self.send(message);
            }
        }
    }

    fn release_buttons(&mut self) {
        self.touches.cancel();
        self.scroll.reset();
        if let Some(release) = self.drag.release() {
            self.send(release);
        }
    }

    /// Returns where the picture on screen is drawn, if the pointer is on it and the target takes
    /// input.
    fn picture_at_pointer(&self) -> Option<Viewport> {
        self.shown().filter(|_| self.takes_input())?;
        self.view.as_ref()?.viewport_at_pointer()
    }

    /// Sends a move over the picture, or anywhere in the window where any move may wake the target.
    fn on_pointer_move(&mut self) {
        if let Some(viewport) = self.picture_at_pointer() {
            self.send_pointer(viewport, self.drag.buttons());
        } else if let Some(position) = self.view.as_ref().and_then(|view| view.facts.pointer) {
            self.wake_pointer(PointerSource::Mouse, position);
        }
    }

    fn wake_pointer(&mut self, source: PointerSource, position: PhysicalPosition<f64>) {
        if self.shown().is_some() {
            return;
        }
        let Some(view) = &self.view else {
            return;
        };
        if let Some(report) = self
            .drag
            .wake(&self.video_state, view.area(), Some(position))
            && self.send(report)
        {
            self.pointer_source = source;
        }
    }

    /// Sends the buttons and the position in `viewport` or at its nearest edge.
    fn send_pointer(&mut self, viewport: Viewport, buttons: MouseButtons) {
        let Some(position) = self.view.as_ref().and_then(|view| view.facts.pointer) else {
            return;
        };
        self.send_pointer_at(PointerSource::Mouse, viewport, position, buttons);
    }

    fn send_pointer_at(
        &mut self,
        source: PointerSource,
        viewport: Viewport,
        position: PhysicalPosition<f64>,
        buttons: MouseButtons,
    ) {
        let fraction = viewport.fraction_at(position.x, position.y);
        let shown = self.shown_reach();
        if let Some(report) = self.drag.report(&self.displays, shown, fraction, buttons)
            && self.send(report)
        {
            self.pointer_source = source;
        }
    }

    /// Shares the clipboard as the viewer's focus, the session or what the target allows changed.
    fn share_clipboard(&mut self) {
        if self.is_asking() || self.tv.asks_pin() {
            let clipboard = &self.local_clipboard;
            self.asked.get_or_insert_with(|| clipboard.ask());
        } else {
            self.asked = None;
        }
        let shares = if self.local_clipboard.needs_focus() {
            self.is_focused()
        } else {
            self.has_keyboard()
        };
        if let Some(clipboard) = &self.clipboard {
            clipboard.update(shares, self.session.as_ref(), &self.video_state);
        }
    }

    /// Takes why a text was not shared, if that is so.
    fn on_clipboard(&mut self, problem: Option<Problem>) {
        if let Some(Problem { message, .. }) = &problem {
            self.notices.say(message.clone(), Instant::now());
        }
        self.clipboard_problem = problem;
    }

    fn paste_offer(&self) -> Option<u64> {
        self.paste.offer(
            self.session
                .as_ref()
                .filter(|_| self.is_active() && !self.is_asking()),
        )
    }

    pub fn on_drop(&mut self, event: DropEvent) {
        if !self.is_active() {
            if matches!(event, DropEvent::Began(_)) {
                self.report(guest::DROPPED.into());
            }
            return;
        }
        let asking = self.is_asking();
        if let Some(result) = guest::receive_drop(&mut self.pending_drops, event, || {
            FileDrop::new(self.session.as_ref(), &self.video_state, asking)
        }) {
            self.on_dropped_files(result);
        }
    }

    fn on_dropped_files(&mut self, result: Result<FileDrop<Session>, &'static str>) {
        match result {
            Ok(drop) => self.send_files(drop),
            Err(reason) => self.report(format!("{}: {reason}", self.computers.title())),
        }
        self.show_news();
    }

    /// Sends the files of one drop to the target, and lists what becomes of each until the next drop.
    fn send_files(&mut self, dropped: FileDrop<Session>) {
        self.notices.finish_drop(&mut self.transfers);
        let message = dropped.start(
            &mut self.transfers,
            &mut self.next_transfer,
            |id, path, session| {
                guest::start_transfer(
                    id,
                    path,
                    &self.transfer_turns,
                    session,
                    &mut self.tasks,
                    &self.proxy,
                )
            },
        );
        let now = Instant::now();
        match message {
            Some(message) => self.notices.delivery(message, now),
            None => self.notices.say(Message::SENDING, now),
        }
    }

    /// Whether the window fills the screen, which the desktop decides.
    fn is_full(&self) -> bool {
        let window = self.view.as_ref().map(|view| &view.window);
        window.is_some_and(|window| window.fullscreen().is_some())
    }

    /// Requests full screen or restores the window.
    fn fill_screen(&self, fills: bool, clicked: &Window) {
        if let Some(View { window, .. }) = &self.view {
            if fills {
                // Windows cannot put a minimized window in full screen.
                graphics::bring_to_front(window, clicked);
            }
            window.set_fullscreen(fills.then_some(Fullscreen::Borderless(None)));
        }
    }

    /// Ends a drag before a queued move can use the new window size.
    fn follow_window(&mut self, is_full: bool, event: Option<&WindowEvent>) {
        let Some(view) = &mut self.view else {
            return;
        };
        #[cfg(target_os = "linux")]
        if let Some(event) = event
            && (is_input(event)
                || matches!(
                    event,
                    WindowEvent::KeyboardInput {
                        is_synthetic: false,
                        ..
                    }
                )
                || matches!(event, WindowEvent::CursorMoved { position, .. } if view.facts.pointer != Some(*position)))
        {
            view.guard.input();
        }
        let changed_full_screen = view.facts.follow_viewer(is_full, event);
        if matches!(event, Some(WindowEvent::Focused(true)))
            && let Some(link) = &self.keyboard
        {
            link.on_native_focus(&mut view.facts);
        }
        if changed_full_screen {
            view.hint_until = None;
        }
        if changed_full_screen
            || matches!(
                event,
                Some(
                    WindowEvent::Moved(_)
                        | WindowEvent::Occluded(_)
                        | WindowEvent::Resized(_)
                        | WindowEvent::ScaleFactorChanged { .. }
                )
            )
        {
            self.report_frames(Instant::now());
        }
        if !changed_full_screen {
            return;
        }
        self.release_buttons();
        self.offers_buttons = false;
        if is_full {
            self.notices.say_anew(Message::FULL_SCREEN, Instant::now());
        } else {
            let now = Instant::now();
            self.notices.withdraw(&Message::FULL_SCREEN, now);
        }
        if self.side_on_top && self.side.is_some() {
            self.keep_side_on_top();
            // GNOME puts a window in front of all others as it stops being on top.
            if let (true, Some(view)) = (is_full, &self.view) {
                view.window.focus_window();
            }
        }
        self.show_news();
    }

    /// Forwards a key to its owner and returns whether a prompt can see it.
    fn on_key(
        &mut self,
        event: &KeyEvent,
        counting: ModifiersState,
        synthetic: bool,
        is_full: bool,
    ) -> bool {
        if self.queue_native_key(|| NativeKey::Window(event.clone(), counting, synthetic)) {
            return false;
        }
        let Some(view) = &self.view else {
            return false;
        };
        if synthetic || !view.is_active {
            self.keys.inherit_event(event);
            return false;
        }
        #[cfg(target_os = "linux")]
        if event.state.is_pressed() && !event.repeat {
            self.keys.cancel_super_tap();
            if self.keys.forwarded_super()
                && let Some(link) = &mut self.keyboard
            {
                link.send(Keyboard::CancelSuper);
            }
        }
        let panel = view.egui.egui_wants_keyboard_input();
        let Some(stroke) = Stroke::of(event, counting) else {
            return panel;
        };
        #[cfg(target_os = "macos")]
        let Some(stroke) = view
            .guard
            .destination(stroke, self.forwards_keys() && !panel)
        else {
            return false;
        };
        #[cfg(target_os = "linux")]
        let stroke = {
            if !event.repeat && self.keys.take_lock(stroke) {
                self.lock_screen();
                return false;
            }
            let mut stroke = stroke;
            stroke.super_tap = stroke.state.is_pressed()
                && matches!(
                    stroke.code(),
                    Some(KeyCode::SuperLeft | KeyCode::SuperRight)
                )
                && self.wants_shortcuts(is_full)
                && self
                    .view
                    .as_mut()
                    .is_some_and(|view| view.guard.allows_super_tap());
            stroke
        };
        self.on_stroke(stroke, event.repeat, panel, is_full)
    }

    #[cfg(windows)]
    fn deliver_captured(&mut self, before: Option<&WindowEvent>) {
        while let Some(stroke) = self.view.as_ref().and_then(|view| view.guard.next(before)) {
            let focused = self.is_focused();
            if self.queue_native_key(|| NativeKey::Captured(stroke)) {
                continue;
            }
            if focused && self.takes_input() {
                self.on_stroke(stroke, false, false, self.is_full());
            } else {
                self.keys.inherit(stroke.key(), stroke.state);
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn lock_screen(&mut self) {
        if let Some(view) = &mut self.view {
            self.screen_lock.request(&mut view.guard);
        }
    }

    #[cfg(target_os = "linux")]
    pub fn lock_finished(&mut self, confirmed: bool) {
        if !confirmed {
            self.notices.report(Message::LOCK_UNCONFIRMED);
        }
        self.show_news();
    }

    fn on_stroke(&mut self, stroke: Stroke, repeat: bool, panel: bool, is_full: bool) -> bool {
        let away = self.forwards_keys();
        if is_full && self.keys.exits(stroke, repeat) {
            if away && !panel {
                self.keys.inherit(stroke.key(), stroke.state);
                if let Some(link) = &mut self.keyboard {
                    link.send(Keyboard::ExitFullScreen);
                }
            } else {
                for release in self.keys.take_exit(stroke, &self.keep_shortcuts) {
                    self.send(release);
                }
                self.exit_full_screen();
            }
            return false;
        }
        if let Some(link) = self
            .keyboard
            .as_mut()
            .filter(|link| link.focused && !link.finished)
            && self.keys.forward(stroke, repeat, away && !panel)
        {
            let forwards_repeat = repeat
                && away
                && matches!(
                    stroke.key(),
                    Usage::Consumer(MediaKey::BrightnessUp | MediaKey::BrightnessDown)
                );
            if !repeat || forwards_repeat {
                link.send(Keyboard::Key {
                    stroke: stroke.forwarded(),
                    repeat,
                });
            }
            return false;
        }
        self.route_stroke(stroke, repeat, panel, is_full)
    }

    fn exit_full_screen(&self) {
        if let Some(view) = &self.view {
            self.fill_screen(false, &view.window);
        }
    }

    fn route_stroke(&mut self, stroke: Stroke, repeat: bool, panel: bool, is_full: bool) -> bool {
        let key = stroke.key();
        if !self.keys.take(key, stroke.state, repeat) {
            return false;
        }
        if repeat && !self.keys.repeats(key) || panel && stroke.state.is_pressed() {
            return panel;
        }
        #[cfg(target_os = "linux")]
        if self.keys.wait_for_super(stroke) {
            return false;
        }
        let takes_input = self.takes_input() && key.supported(self.media_key_system());
        let defer_control = is_full && keymap::COMMAND_IS_CONTROL;
        let reports = self
            .keys
            .route(stroke, &self.keep_shortcuts, takes_input, defer_control);
        if let Some(session) = self.session.as_ref().filter(|_| takes_input) {
            for report in reports {
                if let Some((key, shortcut)) = self.keys.paste(stroke, &report)
                    && let Some(clipboard) = &self.clipboard
                    && clipboard.paste(key, shortcut, &mut self.tasks)
                {
                    continue;
                }
                session.send_hid(report);
            }
        }
        panel
    }

    /// Presses and releases Caps Lock on the target, if the viewer has the keyboard.
    fn on_caps_lock(&mut self) {
        let is_wanted = |view: &View| view.egui.egui_wants_keyboard_input();
        let focused = self.is_focused();
        if self.queue_native_key(|| NativeKey::CapsLock) {
            return;
        }
        if focused && !self.view.as_ref().is_some_and(is_wanted) {
            if let Some(link) = self.keyboard.as_mut().filter(|link| link.forwards_keys()) {
                link.send(Keyboard::CapsLock);
            } else {
                self.send_caps_lock();
            }
        }
    }

    fn send_caps_lock(&mut self) {
        let key = keymap::usage(KeyCode::CapsLock);
        for (key, pressed) in key.into_iter().flat_map(|key| [(key, true), (key, false)]) {
            self.send(ClientMessage::Keypress { key, pressed });
        }
    }

    fn on_mouse_button(&mut self, state: ElementState, button: MouseButton) {
        let Some(bit) = mouse_button(button) else {
            return;
        };
        let pressed = state == ElementState::Pressed;
        // A press beside the picture, or without one, does nothing; a release always counts when that
        // button was actually pressed on the target.
        if pressed {
            if let Some(viewport) = self.picture_at_pointer() {
                // The buttons that are held can be from a picture of another display.
                if self.drag.is_from_another(self.shown_reach()) {
                    self.release_buttons();
                }
                self.send_pointer(viewport, self.drag.buttons().with(bit, true));
            }
            return;
        }
        let buttons = self.drag.buttons();
        let next = buttons.with(bit, false);
        if next != buttons
            && let Some(viewport) = self.view.as_ref().and_then(View::viewport)
        {
            self.send_pointer(viewport, next);
        }
    }

    fn on_wheel(
        &mut self,
        source: PointerSource,
        position: Option<(Viewport, PhysicalPosition<f64>)>,
        delta: MouseScrollDelta,
        scale_factor: f64,
    ) {
        // The wheel turns where the pointer is, which can only be on another display then.
        if self.shown().is_none() || self.shown_reach().is_empty() || self.displays.pending() {
            return;
        }
        let fine = self.guest_input().is_some_and(|input| input.fine_wheel);
        let mut reports = self.scroll.add(delta, scale_factor, fine).peekable();
        if reports.peek().is_none() {
            return;
        }
        if self.pointer_source != source
            && let Some((viewport, at)) = position
        {
            // Moving the pointer to the wheel's position first would move a touch drag with it.
            if source == PointerSource::Mouse
                && self.touches.owns_pointer()
                && self.drag.buttons() != MouseButtons::default()
            {
                self.release_buttons();
            }
            // A wheel report has no position, and touch and mouse can be over different panes.
            self.send_pointer_at(source, viewport, at, self.drag.buttons());
        }
        for report in reports {
            self.send(report);
        }
    }

    fn touch_target(&self) -> Option<touch::Target> {
        let view = self.view.as_ref()?;
        view.facts.drawable_size()?;
        if !self.takes_input() {
            return None;
        }
        if let Some(picture) = self.shown() {
            let reach = picture.reach.unwrap_or(Reach::ALL);
            (!reach.is_empty() && !self.displays.pending()).then_some(touch::Target::Picture(
                touch::Picture {
                    viewport: view.viewport()?,
                    reach,
                },
            ))
        } else {
            may_wake(&self.video_state).then_some(touch::Target::Wake)
        }
    }

    fn check_touches(&mut self, target: Option<touch::Target>) {
        if self
            .touches
            .target()
            .is_some_and(|start| Some(start) != target)
        {
            self.release_buttons();
        }
    }

    /// Returns whether this contact belongs to the remote pointer.
    fn on_touch(&mut self, touch: Touch) -> bool {
        let Some(view) = &self.view else {
            return false;
        };
        let scale = view.window.scale_factor();
        let target = self.touch_target();
        let start = target.filter(|target| {
            touch.phase == TouchPhase::Started
                && self.drag.buttons() == MouseButtons::default()
                && !self.drag.is_over_panel(&view.egui, Some(touch.location))
                && match target {
                    touch::Target::Picture(picture) => picture
                        .viewport
                        .contains(touch.location.x, touch.location.y),
                    touch::Target::Wake => true,
                }
        });
        self.check_touches(target);
        let action = self.touches.event(touch, start, scale, Instant::now());
        if action == touch::Action::Local {
            return false;
        }
        self.touch_action(action, target, scale);
        true
    }

    fn touch_action(&mut self, action: touch::Action, target: Option<touch::Target>, scale: f64) {
        use touch::{Action, Target};
        let picture = match target {
            Some(Target::Picture(picture)) => Some(picture.viewport),
            Some(Target::Wake) | None => None,
        };
        match action {
            Action::Wake(at) => self.wake_pointer(PointerSource::Touch, at),
            Action::Release => self.release_buttons(),
            Action::Click(at, button) => {
                if let Some(viewport) = picture {
                    self.click_at(viewport, at, button);
                }
            }
            Action::Point(at, buttons) => {
                if let Some(viewport) = picture {
                    self.send_pointer_at(PointerSource::Touch, viewport, at, buttons);
                }
            }
            Action::BeginDrag(from, to) => {
                if let Some(viewport) = picture {
                    self.send_pointer_at(
                        PointerSource::Touch,
                        viewport,
                        from,
                        MouseButtons::PRIMARY,
                    );
                    self.send_pointer_at(PointerSource::Touch, viewport, to, self.drag.buttons());
                }
            }
            Action::Scroll { at, by } => {
                if let Some(viewport) = picture {
                    let position = viewport.contains(at.x, at.y).then_some((viewport, at));
                    self.on_wheel(
                        PointerSource::Touch,
                        position,
                        MouseScrollDelta::PixelDelta(by),
                        scale,
                    );
                }
            }
            Action::Local | Action::Ignore => {}
        }
    }

    fn click_at(&mut self, viewport: Viewport, at: PhysicalPosition<f64>, button: MouseButtons) {
        self.send_pointer_at(PointerSource::Touch, viewport, at, button);
        self.send_pointer_at(PointerSource::Touch, viewport, at, MouseButtons::default());
    }

    /// Takes the first picture and any change to what the decoder reports about it.
    fn update_picture(&mut self, picture: Result<PictureReport, TooLarge>) {
        // A picture still on its way when the target lost video cannot clear the reason shown.
        if self.picture == Some(picture) || Absence::of(&self.video_state).is_some() {
            return;
        }
        if let Err(err) = picture {
            tracing::warn!(%err, "the target's picture is not shown");
        }
        self.picture = Some(picture);
        if picture.is_err() || self.shown_reach().is_empty() {
            self.release_buttons();
        }
        self.say_input_problem();
        if let Status::Connected { failure } = self.statuses.of_mut(self.shown_way()) {
            *failure = None;
        }
        // Building the side window must not hold up this picture.
        self.proxy.tell(UserEvent::SideOutdated);
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) -> Option<Go> {
        let view = self.view.as_mut()?;
        // While hidden, leave the newest frame in its slot with the wake-up still pending.
        // Uncovering the window requests a redraw even if no more pictures arrive.
        view.facts.drawable_size()?;
        self.output.slot.clear_notified();
        // Configuring the surface would block this thread until the GPU has finished every
        // draw, and replacing a picture in the decoder's images gives them back to the
        // decoder to write, so both wait for that here.
        // Until then this thread submits nothing and looks again shortly.
        let replaces_picture = view.video.draws_decoder_images() && self.output.slot.is_waiting();
        if (view.repair.is_some() || replaces_picture) && !view.draws_finished() {
            self.redraw_at = after(GPU_POLL_INTERVAL);
            return None;
        }
        if let Some(repair) = view.repair.take()
            && !view.repair_surface(repair)
        {
            self.redraw_at = after(SURFACE_RETRY_INTERVAL);
            return None;
        }
        // Acquire the surface before taking the frame, so waiting for the surface cannot
        // age a frame already chosen.
        let surface_texture = view.acquire()?;
        view.bars.present(&view.egui);
        // The GPU has had time to finish meanwhile, which this asks anew for a frame that arrived since
        // the check above.
        // One that still has to wait asks for a redraw of its own.
        let ready = if view.video.draws_decoder_images() && !view.draws_finished() {
            None
        } else {
            self.output.slot.take()
        };
        let mut timing = None;
        if let Some(ReadyFrame {
            frame,
            handed_out,
            unit,
            report,
        }) = ready
        {
            let taken = Instant::now();
            let uploaded = view.video.upload(&view.device, &view.queue, frame);
            if uploaded.is_ok() {
                timing = Some((unit, handed_out, taken));
            } else if let Some(unit) = unit {
                self.output.skip(&unit, Fate::Failed);
            }
            self.update_picture(uploaded.map(|()| report.after(self.shown())));
        }
        let now = Instant::now();
        let Pass {
            output,
            picture,
            choice,
        } = self.run_pass(now)?;
        let icon = output.platform_output.cursor_icon;
        if let Some(view) = self.view.as_mut() {
            let look = picture.map(|_| Look {
                scaling: self.scaling,
                blur: self.notices.blur(),
            });
            view.passes.drawn(&output, now);
            let drew_picture = view.draw(surface_texture, output, look);
            self.notices.presented();
            let refresh = || graphics::refresh(&view.window);
            let notices = self.notices.next_draw(now, timing.is_some(), refresh);
            // Counted from the start of this draw, so that a fade keeps pace with the display
            let next_draw =
                notices.map_or(Duration::MAX, |wait| wait.saturating_sub(now.elapsed()));
            self.redraw_at = after(next_draw);
            if let Some((unit, handed_out, taken)) = timing {
                let presented = Instant::now();
                let timing = unit.as_ref().map(|unit| Timing {
                    received: unit.received,
                    rtp_time: unit.rtp_time,
                    encode: unit.message.encode,
                    complete: unit.handed_over.saturating_duration_since(unit.received),
                    handed_out: handed_out.saturating_duration_since(unit.received),
                    submitted: presented.saturating_duration_since(unit.received),
                });
                self.stats.record(timing, presented);
                if let Some(timing) = timing
                    && self.meter.record(timing)
                    && drew_picture
                {
                    self.frame_reports.record(timing);
                }
                if let Some(unit) = unit {
                    unit.log(Fate::Presented {
                        handed_out,
                        taken,
                        presented,
                    });
                }
            }
            if drew_picture && let Some(picture) = picture {
                self.displays.presented(picture.choice);
                if let Some(size) = view.shape.presented(&view.window, picture.size) {
                    view.resize(size);
                }
            }
        }
        #[cfg(target_os = "macos")]
        self.present_camera_bars();
        if !self.is_active() {
            self.activate();
        }
        self.show_cursor(event_loop, icon, picture);
        self.conclude(event_loop, choice)
    }

    /// Gives egui what has happened since its last pass, or returns nothing without a window.
    fn run_pass(&mut self, now: Instant) -> Option<Pass> {
        let view = self.view.as_mut()?;
        let raw_input = view.fields.take(&view.window);
        let egui = view.egui.clone();
        let mut choice = None;
        let output = egui.run_pass(raw_input, |context| {
            choice = self.panels(context, now);
        });
        #[cfg(target_os = "linux")]
        let output = {
            let mut output = output;
            self.local_clipboard.copy_field(&mut output.platform_output);
            output
        };
        // What the viewer asks has the window for itself, also where there is a picture on the other way.
        let picture = self.presented().ok().filter(|_| !self.is_asking());
        Some(Pass {
            output,
            picture,
            choice,
        })
    }

    /// Lets egui look at its panels, and draws the window again if they changed.
    fn update_panels(&mut self, event_loop: &ActiveEventLoop) -> Option<Go> {
        let now = Instant::now();
        let Pass {
            output,
            picture,
            choice,
        } = self.run_pass(now)?;
        if let Some(view) = self.view.as_mut() {
            if view.passes.changed(&output, now) {
                view.request_redraw();
            }
            let icon = output.platform_output.cursor_icon;
            view.take_undrawn(output);
            self.show_cursor(event_loop, icon, picture);
        }
        self.conclude(event_loop, choice)
    }

    fn draw_waiting_picture(&mut self) {
        // A redraw since the wake-up may have taken it already.
        if self.output.slot.is_waiting()
            && let Some(view) = &mut self.view
        {
            view.request_redraw();
        }
    }

    /// Takes how the pointer looks on the target, which a pass of egui shows without a draw.
    fn follow_pointer(&mut self) {
        // Taking one again would hide the pointer that the user has moved since.
        if let Some(look) = &mut self.pointer_look
            && look.has_changed().unwrap_or(false)
            && let Some(view) = &mut self.view
        {
            self.cursor.take(&look.borrow_and_update());
            view.passes.on_input(Instant::now());
        }
    }

    /// The picture decides who draws the pointer even before the target takes input.
    fn show_cursor(
        &mut self,
        event_loop: &ActiveEventLoop,
        icon: egui::CursorIcon,
        picture: Option<PictureReport>,
    ) {
        let Some(view) = &self.view else {
            return;
        };
        let egui = &view.egui;
        let pointer = picture
            .filter(|_| !egui.egui_wants_pointer_input())
            .and_then(|picture| {
                let viewport = view.viewport_at_pointer()?;
                let scale = f64::from(viewport.width) / f64::from(picture.size.width);
                Some(self.cursor.over_picture(picture.local_pointer, scale))
            });
        let is_here = view.fields.input.is_pointer_in_window();
        self.cursor
            .show(&view.window, event_loop, is_here.then_some(icon), pointer);
    }

    /// Does what the user chose in a pass, if anything, and shows what comes of it; returns where they want
    /// to go.
    fn conclude(&mut self, event_loop: &ActiveEventLoop, choice: Option<Choice>) -> Option<Go> {
        let go = choice.and_then(|choice| {
            let go = self.act(event_loop, choice);
            if let Some(view) = &mut self.view {
                view.request_redraw();
            }
            go
        });
        self.share_clipboard();
        go
    }

    /// Carries out what the user chose in the viewer, and returns where they want to go.
    fn act(&mut self, event_loop: &ActiveEventLoop, choice: Choice) -> Option<Go> {
        match choice {
            Choice::Reconnect | Choice::Pair | Choice::TakeBack => self.reconnect(self.shown_way()),
            Choice::LogIn(entered) => {
                if let Status::PasswordRequired { password, .. } = &mut self.statuses.jetkvm {
                    answer(password, entered);
                }
            }
            Choice::Decide(outcome) => self.decide(outcome),
            Choice::Power(offer) => self.ask(event_loop, offer),
            Choice::AtTop(AtTop::Controls) => self.show_side(event_loop),
            Choice::AtTop(AtTop::FillScreen(fills)) => {
                if let Some(View { window, .. }) = &self.view {
                    self.fill_screen(fills, window);
                }
            }
            Choice::AnotherComputer => return Some(Go::ToList),
        }
        self.update_side();
        None
    }

    /// The decoder and connections keep running with the settings they started with.
    fn change(&mut self, setting: Setting) {
        let mut edits = Edits::default();
        let settings = &mut edits.settings;
        match setting {
            Setting::Scaling(scaling) => {
                self.scaling = scaling;
                settings.scaling = Some(scaling);
            }
            Setting::FullScreenBars(theme) => {
                self.full_screen_bars = theme;
                settings.full_screen_bars = Some(theme);
            }
            #[cfg(target_os = "macos")]
            Setting::MenuBarIcon(on) => {
                self.menu_bar_icon = on;
                settings.menu_bar_icon = Some(on);
            }
            Setting::SendAllKeys(on) => {
                self.send_all_keys = on;
                settings.send_all_keys = Some(on);
            }
            Setting::FollowMouse(on) => {
                self.follow_mouse = on;
                settings.follow_mouse = Some(on);
            }
            Setting::AlwaysOnTop(on) => {
                self.side_on_top = on;
                self.keep_side_on_top();
                settings.always_on_top = Some(on);
            }
            Setting::Tv(on) => {
                self.tv.switch(on);
                settings.tv = Some(on);
            }
            Setting::OpenAtLaunch(open) => {
                self.target.settings.side_window = Some(open);
                settings.side_window = Some(open);
            }
            Setting::SoftwareDecoding(on) => {
                self.target.settings.software_decoding = Some(on);
                settings.software_decoding = Some(on);
            }
            Setting::Address(address) => {
                self.next_address = Some(address.to_string());
                edits.address = Some(address);
            }
            Setting::MqttBroker(broker) => {
                self.target.settings.mqtt_broker = if broker.is_empty() {
                    self.config.inherited_broker(&self.target)
                } else {
                    Some(broker.clone())
                };
                settings.mqtt_broker = Some(broker);
            }
        }
        self.save(edits);
    }

    fn save(&mut self, edits: Edits) {
        self.saving
            .queued(self.writer.save(&self.target.place, edits, &self.proxy));
    }

    /// Shows what was left unfinished even while this computer is still connecting.
    pub fn report(&mut self, message: String) {
        self.notices.report(Message::left(message));
    }

    /// Takes the `status` of the connection on `way`, and asks what that asks.
    fn on_status(&mut self, way: Way, status: Status) {
        if way == Way::JetKvm && !matches!(status, Status::Connecting { failure: None }) {
            self.password.checked();
        }
        self.dialog.take_if(|(asked, _)| *asked == way);
        if let Status::Asking(Pending { request, .. }) = &status {
            // The dialog has the keyboard and the mouse from now on.
            self.release_all();
            let dialog = Dialog::new(self.computers.title().to_owned(), Question::of(request));
            self.dialog = Some((way, dialog));
        }
        *self.statuses.of_mut(way) = status;
        self.say_not_paired();
    }

    /// Says that the direct way takes a code, where nothing else would tell, as the picture comes
    /// through the JetKVM.
    fn say_not_paired(&mut self) {
        let is_missing = matches!(
            self.statuses.direct,
            Status::Stopped {
                why: Why::NotPaired,
                ..
            }
        );
        if is_missing && self.way == Some(Way::JetKvm) {
            self.notices
                .not_paired(self.computers.title(), Instant::now());
        }
    }

    /// Says that the computer was paired for this viewer.
    pub fn say_paired(&mut self) {
        self.notices.say(Message::PAIRED, Instant::now());
    }

    /// Hands the connection that asked what came of the dialog.
    fn decide(&mut self, outcome: Outcome) {
        let Some((way, _)) = self.dialog.take() else {
            return;
        };
        let decision = match outcome {
            Outcome::Closed => Decision::Cancelled,
            Outcome::Paired(computer) => {
                self.say_paired();
                self.recognize(computer.key);
                Decision::Paired(computer.key)
            }
            Outcome::TakeOver => Decision::TakeOver,
        };
        if let Status::Asking(Pending { answer: to, .. }) = self.statuses.of_mut(way) {
            answer(to, decision);
        }
    }

    /// Has the connection on `way` try again after it stopped.
    fn reconnect(&mut self, way: Way) {
        if let Status::Stopped { reconnect, .. } = self.statuses.of_mut(way) {
            answer(reconnect, ());
        }
    }

    /// Carries out what the user did in the side window, and returns where they want to go.
    fn act_on_side(&mut self, event_loop: &ActiveEventLoop, action: Action) -> Option<Go> {
        match action {
            Action::LookAtMetrics(looks) => {
                if let Some(side) = &mut self.side {
                    side.look_at_metrics(looks);
                }
            }
            Action::Go(go) => return Some(go),
            Action::Press(press) => self.press(press),
            Action::Paste(id) => {
                if self.paste_offer() == Some(id)
                    && let Some(session) = &self.session
                {
                    self.paste
                        .start(session.clone(), &mut self.tasks, self.proxy.clone());
                }
            }
            Action::StopPaste(id) => self.paste.stop(id),
            Action::Change(setting) => self.change(setting),
            Action::SetVideoRate(rate) => {
                if let Some(session) = &self.session {
                    guest::set_video_rate(rate, session, &mut self.tasks);
                }
            }
            Action::ShowDisplay(display) => {
                if let Some(computer) = self.session.as_ref().and_then(Session::computer) {
                    self.release_buttons();
                    self.displays.choose(display.clone());
                    self.writer
                        .save_display(&self.target.route.keyring, computer, display);
                }
            }
            Action::Audio(change) => {
                self.change_audio(event_loop, change);
                return None;
            }
            #[cfg(target_os = "linux")]
            Action::LockScreen => self.lock_screen(),
            Action::FillScreen(fills) => {
                if let Some(side) = &self.side {
                    self.fill_screen(fills, side.window());
                }
            }
            Action::EnterPin { request, pin } => self.tv.enter_pin(request, pin),
            Action::PlayOnTv(tv) => self.tv.play(tv),
            Action::StopTv => self.tv.stop(),
            Action::ForgetTvs => self.tv.forget_tvs(),
            Action::Prefer(preference) => {
                self.preference.send_replace(preference);
            }
            Action::Reconnect(way) => {
                self.reconnect(way);
                // The viewer asks what there is to ask, and its keyboard is to answer.
                if let (Some(_), Some(view)) = (&self.dialog, &self.view) {
                    view.window.focus_window();
                }
            }
            Action::Ask(offer) => self.ask(event_loop, offer),
            Action::Answer { question, send } => {
                if let Some(offer) = self.machine.answer(question, send) {
                    self.machine.send(
                        offer,
                        self.session.as_ref(),
                        self.hardware.as_ref(),
                        &mut self.tasks,
                        &self.proxy,
                    );
                }
            }
        }
        self.show_news();
        None
    }

    fn bar_display(&self, is_full: bool) -> Option<bars::Display> {
        let theme = self.full_screen_bars;
        if !is_full || theme == bars::Theme::Off || self.shown().is_none() {
            return None;
        }
        let view = self.view.as_ref()?;
        view.facts.drawable_size()?;
        let scale = view.egui.pixels_per_point();
        let viewport = view.viewport()?;
        let pointer = view.facts.pointer.filter(|_| view.facts.is_pointed_at);
        let is_looked_at = self.drag.buttons() == MouseButtons::default()
            && pointer.is_some_and(|point| !viewport.contains(point.x, point.y));
        let place = bars::Place {
            screen: crate::hud::video_rect(view.area(), scale),
            picture: crate::hud::video_rect(viewport, scale),
            camera: None,
            is_looked_at,
        };
        #[cfg(target_os = "macos")]
        let (place, scale) = if let Some((areas, scale, hovered)) = view.bars.camera.place()
            && bars::camera_fits(theme, areas)
        {
            let place = bars::Place {
                camera: Some(areas),
                is_looked_at: hovered && self.drag.buttons() == MouseButtons::default(),
                ..place
            };
            (place, scale)
        } else {
            (place, scale)
        };
        place.fits(theme).then_some(bars::Display {
            place,
            scale,
            theme,
            hint: view.hint_until.is_some(),
        })
    }

    /// Shows what the last pass drew for the areas beside the camera, in the window of their own there.
    #[cfg(target_os = "macos")]
    fn present_camera_bars(&mut self) {
        let display = self.visible_bars(self.is_full());
        if let Some(view) = &mut self.view
            && let Some(paint) = view.bars.take_camera()
        {
            view.bars.present_camera(paint, display);
        }
    }

    fn visible_bars(&self, is_full: bool) -> Option<bars::Display> {
        self.bar_display(is_full)
            .filter(|_| !self.is_asking() && self.presented().is_ok())
    }

    /// Shows what the viewer has besides the picture as of `now`, and the HUD over it; returns what
    /// the user chose there.
    fn panels(&mut self, context: &egui::Context, now: Instant) -> Option<Choice> {
        let mut choice = None;
        let mut middle_is_free = false;
        if let Some((_, dialog)) = &mut self.dialog {
            let begin = |task| {
                let keyring = self.target.route.keyring.clone();
                Work::begin(task, keyring, &mut self.tasks, self.proxy.clone())
            };
            let palette = Palette::of(egui::Theme::Dark);
            choice = dialog.show(context, &palette, begin).map(Choice::Decide);
        } else if let Some(gate) = self.asks_password() {
            let palette = Palette::of(egui::Theme::Dark);
            choice = self
                .password
                .show(context, &gate, &palette)
                .map(Choice::LogIn);
        } else if let Err(absence) = self.presented() {
            let offers = self.remedy().into_iter().chain(self.another_computer());
            choice = prompts::absence(context, &absence, offers, |offer| match offer {
                Choice::Power(_) => "Press Power Button…",
                Choice::Pair => "Pair",
                Choice::TakeBack => "Take Back",
                Choice::AnotherComputer => "Choose Another Computer",
                _ => "Reconnect",
            });
        } else {
            middle_is_free = true;
        }
        let is_full = self.is_full();
        if middle_is_free
            && let Some(mut display) = self.bar_display(is_full)
            && let Some(view) = &mut self.view
        {
            if self.notices.take_full_screen_hint() {
                view.hint_until = Some(now + Duration::from_secs(5));
                display.hint = true;
            }
            view.bars.show(context, display);
        }
        // On macOS, the menu bar comes at the edge, also in full screen.
        if !cfg!(target_os = "macos") {
            let has_side = self.side.is_some();
            let offered = &mut self.offers_buttons;
            let clicked = prompts::top_buttons(context, offered, has_side, is_full);
            choice = clicked.map(Choice::AtTop).or(choice);
        }
        self.notices.use_microphone(self.microphone.light(), now);
        self.notices.paint(context, now, middle_is_free);
        if let Some(hud) = &mut self.hud {
            let viewport = self.view.as_ref().and_then(View::viewport);
            let video = viewport.map_or_else(
                || context.content_rect(),
                |viewport| crate::hud::video_rect(viewport, context.pixels_per_point()),
            );
            hud.paint(context, video, self.scaling);
        }
        choice
    }

    /// What may bring the picture back: a reconnect after another client took over, or the
    /// power button of a target that sends no signal.
    fn remedy(&self) -> Option<Choice> {
        match self.statuses.of(self.shown_way()) {
            Status::Stopped {
                why,
                reconnect: Some(_),
            } => Some(match why {
                Why::NotPaired => Choice::Pair,
                Why::TakenOver { .. } => Choice::TakeBack,
                Why::Failed(_) | Why::AnotherKey | Why::Occupied { .. } => Choice::Reconnect,
            }),
            Status::Connected { .. } if self.video_state.error.as_deref() == Some("no_signal") => {
                self.machine
                    .hardware_offers()
                    .iter()
                    .find(|offer| *offer.action() == PowerAction::PowerButton)
                    .cloned()
                    .map(Offer::JetKvm)
                    .map(Choice::Power)
            }
            _ => None,
        }
    }

    /// Leads to the list while no connection comes about, as the user may have meant another computer.
    fn another_computer(&self) -> Option<Choice> {
        let failed = matches!(
            self.statuses.of(self.shown_way()),
            Status::Connecting { failure: Some(_) } | Status::Stopped { .. }
        );
        failed.then_some(Choice::AnotherComputer)
    }
}

/// The device's state in `feed`, unless the newest report is older than three periods, after
/// which the device stopped publishing.
fn fresh(feed: &Feed, now: Instant) -> Option<&SystemState> {
    match feed {
        Feed::Reading { state, received }
            if now.saturating_duration_since(*received) <= 3 * system_state::PUBLISH_PERIOD =>
        {
            Some(state)
        }
        _ => None,
    }
}

/// What the user chose in the viewer.
enum Choice {
    Reconnect,
    /// Asks for the code of the computer.
    Pair,
    /// Reconnects in the place of the one who took over.
    TakeBack,
    /// Answers the dialog.
    Decide(Outcome),
    LogIn(String),
    Power(Offer),
    AtTop(AtTop),
    /// Leaves this computer for the list.
    AnotherComputer,
}

/// How the picture is drawn.
#[derive(Clone, Copy)]
struct Look {
    scaling: Scaling,
    /// See [`VideoRenderer::blur`].
    blur: f32,
}

impl View {
    /// Creates what draws into the window.
    fn new(window: Arc<Window>, shape: Shape, facts: Facts, canvas: Canvas, guard: Guard) -> Self {
        let Canvas {
            surface,
            config,
            device:
                Device {
                    instance,
                    adapter,
                    graphics: GraphicsDevice { device, queue, .. },
                },
        } = canvas;
        let info = adapter.get_info();
        tracing::info!(
            format = ?config.format,
            present_mode = ?config.present_mode,
            adapter = ?info.name,
            api = ?info.backend,
            "surface ready"
        );
        let video = VideoRenderer::new(&device, config.format);
        let egui = egui::Context::default();
        crate::side::theme::dress(&egui);
        let mut egui_input = native::egui_input(egui.clone(), &window, facts, None);
        egui_input.set_max_texture_side(device.limits().max_texture_dimension_2d as usize);
        let egui_renderer = egui_wgpu::Renderer::new(
            &device,
            config.format,
            egui_wgpu::RendererOptions::default(),
        );
        Self {
            needs_frame_callbacks: graphics::needs_frame_callbacks(&adapter, &window),
            window,
            shape,
            instance,
            facts,
            surface,
            guard,
            is_active: false,
            device,
            queue,
            config,
            repair: None,
            reconfigures: 0,
            video,
            egui,
            fields: Fields::new(egui_input),
            egui_renderer,
            passes: Passes::default(),
            bars: bars::Layer::default(),
            hint_until: None,
            shaders: None,
        }
    }

    /// Keeps the surface alive until the shader thread has finished.
    fn into_still(self) -> (Still, Option<JoinHandle<()>>) {
        let Self {
            window,
            shape,
            surface,
            facts,
            device,
            queue,
            config,
            needs_frame_callbacks,
            shaders,
            ..
        } = self;
        let still = Still {
            surface,
            window,
            shape,
            facts,
            device,
            queue,
            config,
            needs_frame_callbacks,
            needs_clear: false,
        };
        (still, shaders)
    }

    fn request_redraw(&mut self) {
        self.passes.await_draw();
        if self.facts.drawable_size().is_some() {
            self.window.request_redraw();
        }
    }

    /// Returns the next surface texture, or `None` when this redraw has to be skipped.
    fn acquire(&mut self) -> Option<wgpu::SurfaceTexture> {
        match self.surface.get_current_texture() {
            // A suboptimal swapchain still presents correctly, so it is kept until the
            // window's size changes.
            wgpu::CurrentSurfaceTexture::Success(texture)
            | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => Some(texture),
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.needs(SurfaceRepair::Outdated);
                self.request_redraw();
                None
            }
            wgpu::CurrentSurfaceTexture::Lost => {
                self.needs(SurfaceRepair::Lost);
                self.request_redraw();
                None
            }
            wgpu::CurrentSurfaceTexture::Timeout => {
                tracing::debug!("surface texture acquire timed out");
                self.request_redraw();
                None
            }
            other => {
                tracing::debug!(?other, "no surface texture this time");
                None
            }
        }
    }

    /// Records that the surface needs `repair` before the next draw.
    fn needs(&mut self, repair: SurfaceRepair) {
        self.repair = self.repair.max(Some(repair));
    }

    /// Whether the GPU has finished every draw submitted so far.
    fn draws_finished(&self) -> bool {
        // Only a poll that waits can fail.
        self.device
            .poll(wgpu::PollType::Poll)
            .map_or(true, |status| status.is_queue_empty())
    }

    /// Configures the surface again, after creating it again when it was lost, and logs how
    /// long that took; returns whether there is a surface to draw on.
    fn repair_surface(&mut self, repair: SurfaceRepair) -> bool {
        let replacement = match repair {
            SurfaceRepair::Resized | SurfaceRepair::Outdated => None,
            SurfaceRepair::Lost => match self.instance.create_surface(Arc::clone(&self.window)) {
                Ok(surface) => Some(surface),
                Err(err) => {
                    tracing::warn!(%err, "creating the lost surface again failed");
                    self.needs(SurfaceRepair::Lost);
                    return false;
                }
            },
        };
        self.reconfigures += 1;
        let started = Instant::now();
        if let Some(surface) = replacement {
            self.surface = surface;
        }
        self.surface.configure(&self.device, &self.config);
        tracing::debug!(
            ?repair,
            count = self.reconfigures,
            configure_ms = format_args!("{:.1}", started.elapsed().as_secs_f64() * 1000.0),
            "surface reconfigured"
        );
        true
    }

    /// Presents the window and returns whether it drew the video picture.
    fn draw(
        &mut self,
        surface_texture: wgpu::SurfaceTexture,
        output: egui::FullOutput,
        look: Option<Look>,
    ) -> bool {
        self.fields
            .input
            .handle_platform_output(&self.window, output.platform_output);
        let jobs = self.egui.tessellate(output.shapes, output.pixels_per_point);
        self.update_textures(&output.textures_delta);
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.config.width, self.config.height],
            pixels_per_point: output.pixels_per_point,
        };

        let target = surface_texture
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("frame"),
            });
        let mut commands = self.egui_renderer.update_buffers(
            &self.device,
            &self.queue,
            &mut encoder,
            &jobs,
            &screen,
        );
        let look = look.and_then(|look| Some((look, self.viewport()?)));
        let blurred = look.and_then(|(Look { blur, .. }, viewport)| {
            self.video
                .blur(&self.device, &self.queue, &mut encoder, viewport, blur)
        });
        {
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("frame"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                })
                .forget_lifetime();
            if let Some((Look { scaling, .. }, viewport)) = look {
                match blurred {
                    Some(blurred) => {
                        self.video
                            .draw_blurred(&mut pass, viewport, scaling, &blurred);
                    }
                    None => self.video.draw(&mut pass, viewport, scaling),
                }
            }
            self.egui_renderer.render(&mut pass, &jobs, &screen);
        }
        commands.push(encoder.finish());
        self.queue.submit(commands);
        // With `Mailbox`, a newer picture is submitted without waiting for the compositor.
        if self.needs_frame_callbacks {
            self.window.pre_present_notify();
        }
        self.queue.present(surface_texture);
        self.free_textures(output.textures_delta);
        look.is_some()
    }

    /// Takes the output of a pass that nothing is drawn of.
    fn take_undrawn(&mut self, output: egui::FullOutput) {
        self.fields
            .input
            .handle_platform_output(&self.window, output.platform_output);
        self.update_textures(&output.textures_delta);
        self.free_textures(output.textures_delta);
    }

    fn update_textures(&mut self, textures_delta: &egui::TexturesDelta) {
        for (id, deltas) in &textures_delta.set {
            for delta in deltas {
                self.egui_renderer
                    .update_texture(&self.device, &self.queue, *id, delta);
            }
        }
    }

    /// Frees what egui no longer draws with, once its other changes are applied.
    fn free_textures(&mut self, mut textures_delta: egui::TexturesDelta) {
        for id in &textures_delta.free {
            self.egui_renderer.free_texture(id);
        }
        // Every change is applied, which egui requires to be acknowledged.
        textures_delta.clear();
    }

    fn viewport_at_pointer(&self) -> Option<Viewport> {
        let position = self.facts.pointer?;
        self.viewport()
            .filter(|viewport| viewport.contains(position.x, position.y))
    }

    /// Returns where the picture is drawn, once a picture exists.
    fn viewport(&self) -> Option<Viewport> {
        let Viewport { width, height, .. } = self.area();
        Some(Viewport::fit(self.video.frame_size()?, width, height))
    }

    /// Returns where a picture can be drawn.
    fn area(&self) -> Viewport {
        #[expect(
            clippy::cast_precision_loss,
            reason = "surface sizes are far below f32's exact integer range"
        )]
        let (width, height) = (self.config.width as f32, self.config.height as f32);
        Viewport {
            x: 0.0,
            y: 0.0,
            width,
            height,
        }
    }

    fn resize(&mut self, size: PhysicalSize<u32>) {
        // A minimized window has no size, and keeps the one it had.
        if let Some(PhysicalSize { width, height }) = graphics::surface_size(&self.device, size)
            && (width, height) != (self.config.width, self.config.height)
        {
            self.config.width = width;
            self.config.height = height;
            self.needs(SurfaceRepair::Resized);
        }
    }
}

/// Whether the user means this non-keyboard event for what the window shows.
fn is_input(event: &WindowEvent) -> bool {
    matches!(
        event,
        WindowEvent::Ime(_)
            | WindowEvent::MouseInput { .. }
            | WindowEvent::MouseWheel { .. }
            | WindowEvent::Touch(_)
            | WindowEvent::HoveredFile(_)
    )
}

/// Whether egui gets `event`, which can be meant for the target alone.
fn is_for_egui(event: &WindowEvent, over_panel: bool) -> bool {
    match event {
        // egui-winit pastes at such a press, for which it waits for the program that owns this
        // computer's selection.
        WindowEvent::MouseInput {
            button: MouseButton::Middle,
            state: ElementState::Pressed,
            ..
        } => over_panel,
        // The app takes dropped files itself, and egui would want a pass after the other for as long as
        // some are held over the window.
        WindowEvent::HoveredFile(_)
        | WindowEvent::HoveredFileCancelled
        | WindowEvent::DroppedFile(_) => false,
        _ => true,
    }
}

/// Gives the connection the user's answer to what the status asks, once.
fn answer<T>(answer: &mut Answer<T>, value: T) {
    if let Some(sender) = answer.take()
        && sender.send(value).is_err()
    {
        tracing::debug!("the connection no longer waits for the answer");
    }
}

/// Returns when `delay` has passed, or `None` for one too long to reach, such as egui's
/// `Duration::MAX` for no redraw.
pub fn after(delay: Duration) -> Option<Instant> {
    Instant::now().checked_add(delay)
}

/// What the event loop calls while the viewer is open.
impl App {
    pub fn new_events(&mut self) {
        self.round = Instant::now();
        if self.redraw_at.is_some_and(|due| due <= self.round) {
            self.redraw_at = None;
            if let Some(view) = &mut self.view {
                view.request_redraw();
            }
        }
    }

    /// Does what is due once all that has happened by now is taken in, and returns where the user wants to go.
    pub fn on_idle(&mut self, event_loop: &ActiveEventLoop) -> Option<Go> {
        #[cfg(windows)]
        self.deliver_captured(None);
        let is_full = self.is_full();
        self.follow_window(is_full, None);
        let now = Instant::now();
        if self.frame_reports.due().is_some_and(|due| due <= now) {
            self.report_frames(now);
        }
        if let Some(start) = self.touches.target() {
            let target = self.touch_target();
            self.check_touches(target);
            if let touch::Target::Picture(picture) = start
                && let Some(at) = self.touches.long_press(Instant::now())
            {
                self.click_at(picture.viewport, at, MouseButtons::SECONDARY);
            }
        }
        self.follow_mouse(is_full);
        let on = self.wants_shortcuts(is_full);
        #[cfg(windows)]
        let on = on
            && !self
                .keyboard
                .as_ref()
                .is_some_and(|link| link.awaiting_finish(self.is_focused()));
        if let Some(view) = &mut self.view {
            #[cfg(target_os = "linux")]
            view.guard.set(
                on,
                view.facts.is_pointed_at
                    || self
                        .keyboard
                        .as_ref()
                        .is_some_and(KeyboardLink::forwards_keys),
                &self.screen_lock,
            );
            #[cfg(target_os = "macos")]
            {
                view.guard.set(on, is_full);
                let uses_bars = is_full && self.full_screen_bars != bars::Theme::Off;
                view.bars.camera.follow(uses_bars.then_some(&*view.window));
            }
            #[cfg(windows)]
            view.guard.set(on, is_full, &self.keys);
            view.hint_until.take_if(|until| *until <= self.round);
        }
        let display = self.visible_bars(is_full);
        if let Some(view) = &mut self.view {
            view.bars.prepare(display, &mut self.tasks, &self.proxy);
        }
        // Give Escape and releases already in this batch their turn before sending a hold.
        if let Some(session) = self.session.as_ref().filter(|_| self.takes_input()) {
            for report in self.keys.controls_due(self.round, &self.keep_shortcuts) {
                session.send_hid(report);
            }
        }
        // Windows and macOS have now reported every file in this batch.
        if let Some(dropped) = self.dropped.take() {
            self.on_dropped_files(dropped);
        }
        // All that has happened by now goes into one pass.
        let pass_at = self.pass_at().filter(|due| *due <= Instant::now());
        pass_at.and_then(|_| self.update_panels(event_loop))
    }

    /// Returns when egui has to look at its panels.
    fn pass_at(&self) -> Option<Instant> {
        let view = self.view.as_ref()?;
        view.facts.drawable_size()?;
        view.passes.due()
    }

    /// Returns when there is something to do again without anything happening before, if ever.
    pub fn wake_at(&self) -> Option<Instant> {
        // By now, this thread has handled every key release from before this round began, but maybe not
        // one from since then, as when drawing held it up.
        let session = self.session.as_ref();
        let confirm_at = session.and_then(|session| session.confirm_keys(self.round));
        let control_at = self.keys.control_at().filter(|_| self.takes_input());
        let due = [
            self.redraw_at,
            self.frame_reports.due(),
            self.pass_at(),
            confirm_at,
            control_at,
            self.touches.due(),
            self.keyboard
                .as_ref()
                .and_then(|link| link.native.as_ref())
                .map(|native| native.deadline),
            #[cfg(target_os = "linux")]
            self.view.as_ref().and_then(|view| view.guard.idle_at()),
            self.view.as_ref().and_then(|view| view.bars.wake_at()),
            self.view.as_ref().and_then(|view| view.hint_until),
        ];
        due.into_iter().flatten().min()
    }

    /// Opens the window unless it is open, or takes over the `last` ones, and starts to connect.
    pub fn open(
        &mut self,
        event_loop: &ActiveEventLoop,
        last: Windows,
    ) -> color_eyre::eyre::Result<()> {
        if self.view.is_some() {
            return Ok(());
        }
        let Windows { viewer, side, keys } = last;
        self.keys = keys;
        let (window, shape, facts) = if let Some(last) = viewer {
            // Its surface goes at the end of this block, as a window has one at a time.
            let Still {
                window,
                shape,
                facts,
                ..
            } = last;
            // The other computer may have given it a pointer of its own, or hidden it.
            window.set_cursor(CursorIcon::Default);
            window.set_cursor_visible(true);
            (window, shape, facts)
        } else {
            let attributes = Window::default_attributes().with_title(self.computers.title());
            let window = event_loop.create_window(attributes)?;
            let size = window.inner_size();
            (Arc::new(window), Shape::Opening(size), Facts::new(size))
        };
        let canvas =
            self.devices
                .open(&window, self.playback.acceleration, self.playback.tearing)?;
        // The connection needs no more than the device, so it does not wait for what draws.
        if let Some(broker) = self.broker.take() {
            let options = connection::Options {
                route: self.target.route.clone(),
                preference: self.preference.subscribe(),
                cipher: self.cipher,
                broker,
                audio: self.playback.allow_sound.then(|| Arc::clone(&self.muted)),
                microphone: self.playback.allow_microphone,
                tv: self.tv.link(),
            };
            let video_context = canvas.device.graphics.video.clone();
            let connections = connection::run(options, video_context, self.proxy.clone());
            self.tasks.spawn_to_its_end(connections);
        }
        #[cfg(any(windows, target_os = "macos"))]
        let guard = Guard::new(&window, &self.keep_shortcuts, &self.proxy);
        #[cfg(target_os = "linux")]
        let guard = Guard::new(event_loop, &window, &mut self.tasks, &self.proxy);
        let mut view = View::new(window, shape, facts, canvas, guard);
        #[cfg(windows)]
        view.guard.set_media_key_system(self.media_key_system());
        view.shaders = view.video.create_ahead(self.scaling);
        view.request_redraw();
        self.view = Some(view);
        match side {
            Side::Open(mut side) => {
                side.hand_over(self.snapshot(), &self.proxy);
                self.side = Some(side);
                self.keep_side_on_top();
            }
            Side::Closed if !self.target.settings.open_at_launch() => {}
            Side::Closed | Side::Reopen => self.open_side(event_loop),
        }
        Ok(())
    }

    /// Takes what another thread tells the viewer, and returns where the user wants to go.
    pub fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) -> Option<Go> {
        if let UserEvent::Side(window, action) = event {
            // What the user did just before closing the window is not carried out after it.
            self.side.as_ref().filter(|side| side.id() == window)?;
            return self.act_on_side(event_loop, action);
        }
        self.take(event);
        None
    }

    fn take_bars(&mut self, ready: bars::Ready) {
        if let Some(view) = &mut self.view
            && view.bars.take(ready)
            && view.facts.drawable_size().is_some()
        {
            let due = self.stats.still_at(Instant::now());
            self.redraw_at = Some(self.redraw_at.map_or(due, |before| before.min(due)));
        }
    }

    fn take(&mut self, event: UserEvent) {
        match event {
            UserEvent::Keyboard => return self.on_keyboard(),
            UserEvent::FrameReady => return self.draw_waiting_picture(),
            UserEvent::Pointer => return self.follow_pointer(),
            UserEvent::Bars(ready) => return self.take_bars(*ready),
            UserEvent::Statistics => return self.take_statistics(),
            // The list hears of these, and `user_event` has the last.
            UserEvent::Search(_)
            | UserEvent::Forgotten
            | UserEvent::Side(..)
            | UserEvent::Left(..) => return,
            UserEvent::SideOutdated => return self.update_side(),
            UserEvent::SideTree(id) => return self.publish_side_tree(id),
            UserEvent::Session {
                way,
                session,
                input_ready,
                output,
                audio,
                displays,
            } => self.use_session(way, session, input_ready, output, audio, displays),
            #[cfg(target_os = "linux")]
            UserEvent::ShortcutsReady => return,
            #[cfg(windows)]
            UserEvent::Captured => return self.deliver_captured(None),
            UserEvent::CapsLock => return self.on_caps_lock(),
            UserEvent::Read(number, config) => self.on_read(number, config),
            UserEvent::InputReady => self.set_input_ready(true),
            UserEvent::SessionEnded => self.forget_session(),
            UserEvent::DeviceState(waiting) => {
                // Swapped before the state is read, so a report that found the flag still set is
                // seen here, and a later one wakes the window again.
                waiting.swap(false, Ordering::AcqRel);
                if !self.take_device_state() {
                    return;
                }
            }
            UserEvent::Status(way, status) => self.on_status(way, status),
            UserEvent::Redraw | UserEvent::Audio => {}
            #[cfg(target_os = "linux")]
            UserEvent::Drop(news) => return self.on_drop(news),
            UserEvent::Clipboard(problem) => self.on_clipboard(problem),
            UserEvent::NotPasted(message) => self.notices.say(message, Instant::now()),
            UserEvent::Microphone(news) => {
                if self.microphone.hear(news) {
                    self.notices
                        .say(Message::MICROPHONE_STOPPED, Instant::now());
                }
            }
            UserEvent::Paste(update) => {
                let Some(message) = self.paste.update(update) else {
                    return self.update_side();
                };
                self.notices.paste(message, Instant::now());
            }
            UserEvent::Transfer(update) => {
                let Some(message) = guest::update(&mut self.transfers, update) else {
                    // Only the side window shows how far a file is.
                    return self.update_side();
                };
                self.notices.delivery(message, Instant::now());
            }
            UserEvent::Hardware(hardware) => self.on_hardware(hardware),
            UserEvent::Power(power) => self.machine.set_power(&power),
            UserEvent::PowerReading(reading) => self.machine.set_first_reading(reading),
            UserEvent::SettingsSaved(saved) => self.saving.reported(saved),
            UserEvent::PowerSent(outcome) => {
                if let Some(message) = self.machine.on_sent(outcome) {
                    self.notices.say(message, Instant::now());
                }
            }
            UserEvent::TvsForgotten(outcome) => self.tv.on_forgotten(outcome),
            // Neither of the TV's two changes the viewer.
            UserEvent::TvNews => {
                self.tv.take_news();
                self.share_clipboard();
                return self.update_side();
            }
            UserEvent::TvNeedsKeyframe => return self.request_keyframe(),
        }
        self.show_news();
    }

    fn show_news(&mut self) {
        self.update_side();
        self.share_clipboard();
        if let Some(view) = &mut self.view {
            view.request_redraw();
        }
    }

    fn publish_side_tree(&mut self, id: WindowId) {
        if let Some(side) = self.side.as_mut().filter(|side| side.id() == id) {
            side.publish_tree();
        }
    }

    pub fn on_access(&mut self, event: accesskit_winit::Event) {
        if let Some(side) = self
            .side
            .as_mut()
            .filter(|side| side.id() == event.window_id)
        {
            side.on_access(event.window_event);
        }
    }

    pub fn is_viewer(&self, id: WindowId) -> bool {
        self.view
            .as_ref()
            .is_some_and(|view| view.window.id() == id)
    }

    /// Keeps touch-caused pointer events from claiming the keyboard on X11.
    fn track_pointer_source(&mut self, event: &WindowEvent) {
        match event {
            WindowEvent::CursorEntered { .. } => {
                self.pointer_from_touch = self.touches.has_contacts();
            }
            WindowEvent::CursorMoved { .. }
            | WindowEvent::CursorLeft { .. }
            | WindowEvent::MouseInput { .. }
                if !self.touches.has_contacts() =>
            {
                self.pointer_from_touch = false;
            }
            WindowEvent::Touch(touch)
                if touch.phase == TouchPhase::Started && !self.has_keyboard() =>
            {
                self.pointer_from_touch = true;
                if !self.is_focused() {
                    self.stop_following();
                }
            }
            _ => {}
        }
    }

    fn lose_focus(&mut self) {
        if let Some(link) = self
            .keyboard
            .as_mut()
            .filter(|link| link.focused && link.connected())
        {
            link.finish();
        } else {
            self.stop_following();
        }
        self.release_keys();
        self.release_buttons();
        self.keys = Keys::default();
    }

    fn on_focus(&mut self, focused: bool, over_panel: bool) {
        if focused {
            self.keys.begin();
            if let Some(link) = self
                .keyboard
                .as_mut()
                .filter(|link| link.awaiting_finish(focused))
            {
                #[cfg(target_os = "linux")]
                if let Some(view) = &mut self.view {
                    link.native = Some(NativeHandover::new(view.guard.held_keys()));
                }
                #[cfg(any(windows, target_os = "macos"))]
                {
                    link.native = Some(NativeHandover::new(keymap::held_keys()));
                }
            }
        }
        // The pointer may have moved meanwhile, and neither the wheel nor a key says where.
        if focused
            && !over_panel
            && !self.touches.owns_pointer()
            && !self.pointer_from_touch
            && self
                .view
                .as_ref()
                .is_some_and(|view| view.facts.is_pointed_at)
            && let Some(viewport) = self.picture_at_pointer()
        {
            self.send_pointer(viewport, self.drag.buttons());
        }
        self.share_clipboard();
        self.update_side();
    }

    #[cfg(target_os = "macos")]
    fn release_inactive_modifiers(&mut self, modifiers: ModifiersState) {
        for release in self
            .keys
            .release_inactive_modifiers(modifiers, &self.keep_shortcuts)
        {
            self.send(release);
        }
    }

    fn side_event(&mut self, id: WindowId, event: &WindowEvent) {
        // A window that is closing takes no more events.
        let Some(side) = self.side.as_mut().filter(|side| side.id() == id) else {
            return;
        };
        if matches!(event, WindowEvent::CloseRequested) {
            self.close_side();
        } else {
            let metrics = side.shows_metrics();
            side.on_event(event);
            if metrics != side.shows_metrics() {
                self.update_side();
            }
        }
    }

    /// Takes an event of one of the windows, and returns where the user wants to go.
    pub fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        event: WindowEvent,
    ) -> Option<Go> {
        if !self.is_viewer(id) {
            self.side_event(id, &event);
            return None;
        }
        #[cfg(windows)]
        self.deliver_captured(Some(&event));
        let is_full = self.is_full();
        self.follow_window(is_full, Some(&event));
        if matches!(event, WindowEvent::Focused(false)) {
            self.lose_focus();
        }
        self.track_pointer_source(&event);
        self.follow_mouse(is_full);
        // egui answers every redraw with a request for the next, so the redraws stay the app's.
        if matches!(event, WindowEvent::RedrawRequested) {
            return self.redraw(event_loop);
        }
        // Otherwise egui could take Tab from the target and keep every key after it.
        if let WindowEvent::KeyboardInput {
            event,
            is_synthetic,
            ..
        } = &event
            && !self.on_key(
                event,
                self.view.as_ref()?.facts.modifiers,
                *is_synthetic,
                is_full,
            )
        {
            return None;
        }
        if !self.is_active() && is_input(&event) {
            return None;
        }
        if let WindowEvent::Touch(touch) = &event
            && self.on_touch(*touch)
        {
            return None;
        }
        let has_keyboard = self.has_keyboard();
        let view = self.view.as_mut()?;
        // X11 also reports motion of the first finger as mouse motion.
        let touch_owns_pointer = self.touches.owns_pointer();
        let over_panel = self.drag.is_over_panel(&view.egui, view.facts.pointer);
        if is_for_egui(&event, over_panel)
            && view
                .fields
                .on_event(&self.local_clipboard, &view.window, &event, &self.proxy)
        {
            view.passes.on_input(Instant::now());
        }
        let facts = view.facts;
        match event {
            WindowEvent::CloseRequested => return Some(Go::Quit),
            WindowEvent::Occluded(false) => view.request_redraw(),
            WindowEvent::Resized(size) => {
                view.resize(size);
                view.request_redraw();
            }
            WindowEvent::Focused(focused) => self.on_focus(focused, over_panel),
            #[cfg(target_os = "macos")]
            WindowEvent::ModifiersChanged(modifiers) if facts.is_focused => {
                let modifiers = modifiers.state();
                if !self.queue_native_key(|| NativeKey::Modifiers(modifiers)) {
                    self.release_inactive_modifiers(modifiers);
                }
            }
            WindowEvent::DroppedFile(path) => {
                let active = view.is_active;
                let asking = self.is_asking();
                guest::receive_file(&mut self.dropped, path, active, || {
                    FileDrop::new(self.session.as_ref(), &self.video_state, asking)
                });
            }
            WindowEvent::CursorMoved { .. } if !touch_owns_pointer => {
                self.cursor.on_move();
                if !over_panel && has_keyboard {
                    self.on_pointer_move();
                }
            }
            WindowEvent::CursorLeft { .. } if !touch_owns_pointer => self.scroll.reset(),
            WindowEvent::MouseInput { state, button, .. } if !touch_owns_pointer => {
                let local_pointer = self.shown().is_some_and(|picture| picture.local_pointer);
                if state == ElementState::Released
                    || (!over_panel && facts.can_press(local_pointer, has_keyboard))
                {
                    self.on_mouse_button(state, button);
                }
            }
            WindowEvent::MouseWheel { delta, .. } if !over_panel && has_keyboard => {
                let scale_factor = view.window.scale_factor();
                let position = facts
                    .is_pointed_at
                    .then(|| self.picture_at_pointer().zip(facts.pointer))
                    .flatten();
                self.on_wheel(PointerSource::Mouse, position, delta, scale_factor);
            }
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use winit::event::DeviceId;

    /// Even a slow, uneven stream brings the bars along before they ask for their own redraw.
    #[gtest]
    fn only_a_still_picture_needs_a_redraw_for_the_bars() {
        let mut stats = Stats::default();
        let mut now = Instant::now();
        for gap in [40, 40, 84, 125, 500] {
            stats.record(None, now);
            let due = stats.still_at(now);
            now += Duration::from_millis(gap);
            expect_that!(due, gt(now));
        }
        let later = now + Duration::from_secs(1);
        expect_that!(stats.still_at(later), le(later));
    }

    /// The desktop can resize, move the pointer and report the release before the next idle event.
    #[gtest]
    fn a_drag_ends_in_place() -> googletest::Result<()> {
        let mut facts = Facts::default();
        let device_id = DeviceId::dummy();
        let moved = |position| WindowEvent::CursorMoved {
            device_id,
            position,
        };
        let old = moved(PhysicalPosition::new(200.0, 450.0));
        facts.follow_viewer(false, Some(&old));
        let first = Reach::named([0, 0, 0x3f, 0xff, 0, 0, 0x3f, 0xff]);
        let displays = Displays::default();
        let mut drag = Drag::default();
        let buttons = MouseButtons::PRIMARY.with(MouseButtons::SECONDARY, true);
        drag.report(&displays, first, (0.0, 0.0), buttons)
            .or_fail()?;
        drag.report(&displays, Reach::ALL, (0.25, 0.75), buttons)
            .or_fail()?;
        let (x, y) = first.position(0.25, 0.75).or_fail()?;
        let release = ClientMessage::Pointer {
            x,
            y,
            buttons: MouseButtons::default(),
        };
        let resized = WindowEvent::Resized(PhysicalSize::new(1600, 1200));
        assert_that!(facts.follow_viewer(true, Some(&resized)), eq(true));
        assert_that!(facts.pointer, none());
        assert_that!(drag.release(), some(eq(&release)));
        assert_that!(drag.buttons(), eq(MouseButtons::default()));
        assert_that!(drag.is_from_another(Reach::ALL), eq(false));

        let new = PhysicalPosition::new(800.0, 600.0);
        assert_that!(facts.follow_viewer(true, Some(&moved(new))), eq(false));
        let (x, y) = Reach::ALL.position(0.5, 0.5).or_fail()?;
        let movement = ClientMessage::Pointer {
            x,
            y,
            buttons: MouseButtons::default(),
        };
        assert_that!(
            drag.report(&displays, Reach::ALL, (0.5, 0.5), MouseButtons::default()),
            some(eq(&movement))
        );
        let up = WindowEvent::MouseInput {
            device_id,
            state: ElementState::Released,
            button: MouseButton::Left,
        };
        assert_that!(facts.follow_viewer(true, Some(&up)), eq(false));
        assert_that!(drag.release(), none());
        assert_that!(facts.follow_viewer(true, None), eq(false));
        assert_that!(facts.pointer, some(eq(new)));
        Ok(())
    }

    /// A press belongs to what is under the pointer even before egui sees the move.
    /// A drag on the picture continues over a panel.
    #[test]
    fn a_press_belongs_to_what_is_under_the_pointer() {
        let egui = egui::Context::default();
        // The first pass that has the button only measures it.
        for _ in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                events: vec![egui::Event::PointerMoved(egui::pos2(400.0, 1.0))],
                ..Default::default()
            };
            let output = egui.run_pass(input, |context| {
                prompts::top_buttons(context, &mut false, true, false);
            });
            output.drop_without_applying_deltas();
        }

        let mut drag = Drag::default();
        let at = |y| Some(PhysicalPosition::new(400.0, y));
        for (y, on_the_button) in [(1.0, false), (22.0, true), (300.0, false)] {
            assert_that!(
                drag.is_over_panel(&egui, at(y)),
                eq(on_the_button),
                "at {y}"
            );
        }
        assert_that!(
            drag.report(
                &Displays::default(),
                Reach::ALL,
                (0.5, 0.5),
                MouseButtons::PRIMARY
            ),
            some(anything())
        );
        assert_that!(drag.is_over_panel(&egui, at(22.0)), eq(false));
    }

    #[gtest]
    fn a_move_can_wake_the_screen_while_its_display_is_pending() {
        let mut drag = Drag::default();
        let position = Some(PhysicalPosition::new(0.0, 99.0));
        let area = Viewport {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        let asleep = VideoState {
            source: "guest".into(),
            error: Some("the screen is off".into()),
            ..VideoState::default()
        };
        let mut displays = Displays::default();
        let _requests = displays.requests();
        displays.choose(crate::pairing::ChosenDisplay {
            id: "1".into(),
            name: "Monitor".into(),
        });
        let press = |drag: &mut Drag, displays: &Displays| {
            drag.report(displays, Reach::ALL, (0.0, 1.0), MouseButtons::PRIMARY)
        };
        expect_that!(press(&mut drag, &displays), none());
        expect_that!(drag.wake(&VideoState::default(), area, position), none());
        expect_that!(
            drag.wake(&asleep, area, position),
            some(eq(&ClientMessage::Pointer {
                x: AbsoluteCoordinate::FIRST,
                y: AbsoluteCoordinate::LAST,
                buttons: MouseButtons::default(),
            }))
        );
        expect_that!(press(&mut drag, &displays), none());
        displays.presented(Some(1));
        expect_that!(press(&mut drag, &displays), some(anything()));
        expect_that!(drag.wake(&asleep, area, position), none());
    }

    /// A middle click on the picture stays away from egui, which would paste with it, while other
    /// clicks reach egui and take the focus from its panels.
    #[test]
    fn egui_gets_no_middle_click_on_the_picture() {
        let click = |button| WindowEvent::MouseInput {
            device_id: DeviceId::dummy(),
            state: ElementState::Pressed,
            button,
        };
        assert_that!(is_for_egui(&click(MouseButton::Middle), false), eq(false));
        assert_that!(is_for_egui(&click(MouseButton::Middle), true), eq(true));
        assert_that!(is_for_egui(&click(MouseButton::Left), false), eq(true));
    }
}
