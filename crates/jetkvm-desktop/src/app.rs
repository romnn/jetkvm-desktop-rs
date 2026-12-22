//! The window: draws the newest frame with small panels over it, and forwards keyboard
//! and mouse input to the target.
//!
//! Keys go to the target unless a panel, such as the terminal, has keyboard focus.
//! Every key release reaches the target regardless, so a key pressed before the focus
//! moved is never left held there.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::guest::VideoRate;
use jetkvm_desktop_client::hid::{AbsoluteCoordinate, ClientMessage, Modifiers, MouseButtons};
use jetkvm_desktop_client::power::Offer;
use jetkvm_desktop_client::session::{Cipher, Session, SessionEvent};
use jetkvm_desktop_client::state::{DeviceState, VideoState};
use jetkvm_desktop_client::system_state::Broker;
use jetkvm_desktop_video::{
    Acceleration, GraphicsDevice, Scaling, VideoContext, VideoRenderer, Viewport,
};
use tokio::sync::watch;
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalPosition;
use winit::event::{
    ElementState, KeyEvent, MouseButton, MouseScrollDelta, StartCause, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
use winit::keyboard::PhysicalKey;
use winit::window::{Window, WindowId};

use crate::audio::{AudioControl, AudioStatus, Control};
use crate::connection::{Answer, Status};
use crate::guest::{self, ClipboardSync, Transfer};
use crate::hud::{Hud, Local, Timing};
use crate::input::ScrollAccumulator;
use crate::keymap;
use crate::machine::Machine;
use crate::pipeline::{DecoderOutput, Fate, FrameSlot, ReadyFrame};
use crate::terminal::TerminalPanel;
use crate::{HudConfig, Playback, UserEvent};

/// How long a redraw that has to wait for the GPU lets pass before it looks again.
const GPU_POLL_INTERVAL: Duration = Duration::from_millis(1);

/// How long a redraw that could not create the lost surface again lets pass before it
/// tries again.
const SURFACE_RETRY_INTERVAL: Duration = Duration::from_millis(100);

/// The application state across the window's lifetime.
pub struct App {
    runtime: tokio::runtime::Handle,
    proxy: EventLoopProxy<UserEvent>,
    address: DeviceAddress,
    /// What the current session's decoder hands over.
    output: Arc<DecoderOutput>,
    view: Option<View>,
    session: Option<Session>,
    input_ready: bool,
    status: Status,
    /// What the password prompt holds until the user submits it.
    password: String,
    /// What the current session's device reports, until its session ends.
    device_state: Option<watch::Receiver<DeviceState>>,
    /// What the device last reported of its video, as the window took it from there.
    video_state: VideoState,
    /// The rate the device asks the target's video at, while it is known and not being changed.
    video_rate: Option<VideoRate>,
    stats: Stats,
    pointer: Pointer,
    scroll: ScrollAccumulator,
    clipboard: ClipboardSync,
    transfers: Vec<Transfer>,
    next_transfer: u64,
    transfer_turns: Arc<tokio::sync::Semaphore>,
    terminal: Option<TerminalPanel>,
    machine: Machine,
    occluded: bool,
    /// The current session's HUD, with `--hud`.
    hud: Option<Hud>,
    /// The broker the connection follows the device's state on, with `--hud`, until the
    /// window opens and hands it to the connection.
    hud_broker: Option<Broker>,
    /// How media plays; whether video may be decoded in hardware decides the graphics
    /// device too.
    playback: Playback,
    /// How the video is scaled to the window: the status panel changes it, and the draw and
    /// the HUD read it.
    scaling: Scaling,
    /// The SRTP cipher every session asks the device for first.
    cipher: Cipher,
    /// The current session's audio player, unless audio is off.
    audio: Option<AudioControl>,
    /// What the current session's audio player last reported.
    audio_status: Option<AudioStatus>,
}

/// What exists only while the window does.
struct View {
    window: Arc<Window>,
    /// Creates the surface again when it is lost.
    instance: wgpu::Instance,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// The decoder's side of the device, whose queues must be held while `wgpu` waits for
    /// the whole device.
    video_context: VideoContext,
    config: wgpu::SurfaceConfiguration,
    /// What the surface needs before the next draw, if anything.
    repair: Option<SurfaceRepair>,
    /// How often the surface was configured again, for the latency log.
    reconfigures: u32,
    video: VideoRenderer,
    egui: egui::Context,
    egui_input: egui_winit::State,
    egui_renderer: egui_wgpu::Renderer,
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

#[derive(Default)]
struct Pointer {
    position: Option<PhysicalPosition<f64>>,
    buttons: MouseButtons,
}

/// The current session's frames shown and the newest one's timing, with the frame rate
/// of each second, which is also logged.
#[derive(Default)]
struct Stats {
    /// Frames whose picture the renderer installed and presented.
    shown: u64,
    /// The newest frame's timing, unless its picture could not be matched to its access
    /// unit.
    timing: Option<Timing>,
    /// The frames presented per second over the last full second.
    frames_per_second: Option<f64>,
    /// When the current second started, and how many frames were shown by then.
    window_start: Option<Instant>,
    shown_before_window: u64,
}

impl Stats {
    /// Describes the frame rate and the newest frame's timing in one line.
    fn summary(&self) -> String {
        let unknown = || "–".to_owned();
        let milliseconds = |time: fn(&Timing) -> Duration| {
            self.timing.as_ref().map_or_else(unknown, |timing| {
                format!("{:.1}", time(timing).as_secs_f64() * 1000.0)
            })
        };
        format!(
            "{} fps · first packet → hand-out {} ms, → submit {} ms",
            self.frames_per_second
                .map_or_else(unknown, |fps| format!("{fps:.0}")),
            milliseconds(|timing| timing.handed_out),
            milliseconds(|timing| timing.submitted),
        )
    }

    /// Counts a frame presented at `presented`, whose picture the decoder handed out at
    /// `handed_out`, and whose access unit's first packet arrived at `received` when the
    /// decoder said which unit it was.
    fn record(&mut self, received: Option<Instant>, handed_out: Instant, presented: Instant) {
        self.shown += 1;
        self.timing = received.map(|received| Timing {
            handed_out: handed_out.duration_since(received),
            submitted: presented.duration_since(received),
        });
        let start = *self.window_start.get_or_insert(presented);
        let elapsed = presented.duration_since(start);
        if elapsed >= Duration::from_secs(1) {
            #[expect(
                clippy::cast_precision_loss,
                reason = "frames per second are far below f64's exact integer range"
            )]
            let frames = (self.shown - self.shown_before_window) as f64;
            let frames_per_second = frames / elapsed.as_secs_f64();
            self.frames_per_second = Some(frames_per_second);
            self.window_start = Some(presented);
            self.shown_before_window = self.shown;
            tracing::debug!(
                fps = format_args!("{frames_per_second:.1}"),
                // A field without a timing sample is left out rather than printed as `None`.
                decoded_ms = self.timing.map(|timing| timing.handed_out.as_millis()),
                submitted_ms = self.timing.map(|timing| timing.submitted.as_millis()),
                "video"
            );
        }
    }
}

impl App {
    pub fn new(
        runtime: tokio::runtime::Handle,
        proxy: EventLoopProxy<UserEvent>,
        address: DeviceAddress,
        hud: Option<HudConfig>,
        playback: Playback,
        scaling: Scaling,
        cipher: Cipher,
    ) -> Self {
        Self {
            machine: Machine::new(address.clone(), &proxy),
            runtime,
            proxy,
            address,
            output: Arc::default(),
            view: None,
            session: None,
            input_ready: false,
            status: Status::Connecting,
            password: String::new(),
            device_state: None,
            video_state: VideoState::default(),
            video_rate: None,
            stats: Stats::default(),
            pointer: Pointer::default(),
            scroll: ScrollAccumulator::default(),
            clipboard: ClipboardSync::new(),
            transfers: Vec::new(),
            next_transfer: 0,
            transfer_turns: Arc::new(tokio::sync::Semaphore::new(1)),
            terminal: None,
            occluded: false,
            hud: hud.as_ref().map(|config| Hud::new(config.login_ignored)),
            hud_broker: hud.map(|config| config.broker),
            playback,
            scaling,
            cipher,
            audio: None,
            audio_status: None,
        }
    }

    /// Forgets what belonged to the session that ended, so nothing of it shows with the
    /// next.
    fn forget_session(&mut self) {
        self.input_ready = false;
        self.pointer.buttons = MouseButtons::default();
        self.scroll.reset();
        self.device_state = None;
        self.video_state = VideoState::default();
        self.video_rate = None;
        self.stats = Stats::default();
        self.audio = None;
        self.audio_status = None;
        // The ended session's decoder and pictures are its connection's to retire; the window
        // draws from them no more.
        self.output = Arc::default();
        if let Some(hud) = &mut self.hud {
            hud.reset(None);
        }
    }

    /// Takes what the current session's device reported since the window last did, and returns
    /// whether there was anything.
    fn take_device_state(&mut self) -> bool {
        let Some(states) = self
            .device_state
            .as_mut()
            .filter(|states| states.has_changed().unwrap_or(false))
        else {
            return false;
        };
        let DeviceState { video, power } = states.borrow_and_update().clone();
        self.video_state = video;
        if let Some(reading) = power {
            self.machine.set_reading(reading);
        }
        true
    }

    /// Takes the session to close it as the app exits.
    pub fn take_session(&mut self) -> Option<Session> {
        self.session.take()
    }

    /// Sends a report to the target, unless a power confirmation is open, which owns all
    /// input, releases included.
    fn send(&self, message: ClientMessage) {
        if let Some(session) = self
            .session
            .as_ref()
            .filter(|_| self.input_ready && !self.machine.confirming())
        {
            session.send_hid(message);
        }
    }

    /// Releases every key and button on the target, for example when the window loses focus.
    fn release_all(&mut self) {
        self.pointer.buttons = MouseButtons::default();
        self.scroll.reset();
        self.send(ClientMessage::KeyboardReport {
            modifiers: Modifiers::default(),
            keys: Vec::new(),
        });
        self.send_pointer(true);
    }

    /// Sends the pointer position and buttons.
    ///
    /// Outside the picture nothing is sent, unless `always` is set, in which case the
    /// position is clamped to the picture's edge so that a release is never lost.
    fn send_pointer(&self, always: bool) {
        let Some((view, position)) = self.view.as_ref().zip(self.pointer.position) else {
            return;
        };
        let Some(viewport) = view.viewport() else {
            return;
        };
        let fraction = viewport.fraction_at(position.x, position.y);
        if fraction.is_none() && !always {
            return;
        }
        let (fraction_x, fraction_y) = fraction.unwrap_or_else(|| {
            (
                (position.x - f64::from(viewport.x)) / f64::from(viewport.width),
                (position.y - f64::from(viewport.y)) / f64::from(viewport.height),
            )
        });
        self.send(ClientMessage::Pointer {
            x: AbsoluteCoordinate::from_fraction(fraction_x),
            y: AbsoluteCoordinate::from_fraction(fraction_y),
            buttons: self.pointer.buttons,
        });
    }

    /// Shares the clipboard as the window's focus changes: the local clipboard goes to the
    /// target on focus, and the target's comes back when the focus leaves.
    fn on_focus(&mut self, focused: bool) {
        let Some(session) = &self.session else {
            return;
        };
        let clipboard = self.video_state.guest_clipboard.unwrap_or_default();
        if focused && clipboard.write {
            self.clipboard.push(session, &self.runtime);
        } else if !focused && clipboard.read {
            ClipboardSync::pull(session, &self.runtime, &self.proxy);
        }
    }

    fn on_dropped_file(&mut self, path: std::path::PathBuf) {
        let receives = self.video_state.guest_file.is_some_and(|file| file.receive);
        let Some(session) = self.session.as_ref().filter(|_| receives) else {
            tracing::info!(path = %path.display(), "the target does not take files now");
            return;
        };
        let id = self.next_transfer;
        self.next_transfer += 1;
        let transfer = crate::guest::start_transfer(
            id,
            path,
            &self.transfer_turns,
            session,
            &self.runtime,
            &self.proxy,
        );
        self.transfers.push(transfer);
    }

    fn on_key(&self, event: &KeyEvent) {
        // The target repeats held keys itself, so local auto-repeat is not forwarded.
        if event.repeat {
            return;
        }
        let PhysicalKey::Code(code) = event.physical_key else {
            return;
        };
        let Some(key) = keymap::usage(code) else {
            tracing::debug!(?code, "key has no usb usage");
            return;
        };
        self.send(ClientMessage::Keypress {
            key,
            pressed: event.state == ElementState::Pressed,
        });
    }

    fn on_mouse_button(&mut self, state: ElementState, button: MouseButton) {
        let bit = match button {
            MouseButton::Left => MouseButtons::PRIMARY,
            MouseButton::Right => MouseButtons::SECONDARY,
            MouseButton::Middle => MouseButtons::MIDDLE,
            MouseButton::Back => MouseButtons::BACK,
            MouseButton::Forward => MouseButtons::FORWARD,
            MouseButton::Other(_) => return,
        };
        let pressed = state == ElementState::Pressed;
        let inside =
            self.view
                .as_ref()
                .zip(self.pointer.position)
                .is_some_and(|(view, position)| {
                    view.viewport()
                        .and_then(|viewport| viewport.fraction_at(position.x, position.y))
                        .is_some()
                });
        // A press in the bars around the picture does nothing; a release always counts
        // when that button was actually pressed on the target.
        if pressed && !inside {
            return;
        }
        let next = self.pointer.buttons.with(bit, pressed);
        if !pressed && next == self.pointer.buttons {
            return;
        }
        self.pointer.buttons = next;
        self.send_pointer(true);
    }

    fn on_wheel(&mut self, delta: MouseScrollDelta, scale_factor: f64) {
        let notches = match delta {
            MouseScrollDelta::LineDelta(x, y) => self.scroll.add_lines(f64::from(x), f64::from(y)),
            MouseScrollDelta::PixelDelta(position) => self
                .scroll
                .add_pixels(position.x / scale_factor, position.y / scale_factor),
        };
        if notches.vertical != 0 || notches.horizontal != 0 {
            self.send(ClientMessage::Wheel {
                vertical: notches.vertical,
                horizontal: notches.horizontal,
            });
        }
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        if self.occluded {
            return;
        }
        let Some(view) = self.view.as_mut() else {
            return;
        };
        // Acknowledge the frame-ready wake-up before anything can skip this redraw, so a
        // skipped redraw cannot leave `FrameSlot` permanently muted.
        self.output.slot.clear_notified();
        // Configuring the surface waits for the whole device while the decoder's queues are
        // held, and replacing a picture in the decoder's images gives them back to the
        // decoder to write, so both wait until the GPU has finished every draw.
        // Until then this thread submits nothing and looks again shortly.
        let waits_for_gpu =
            (view.repair.is_some() || view.video.draws_decoder_images()) && !view.draws_finished();
        if waits_for_gpu && (view.repair.is_some() || self.output.slot.is_waiting()) {
            redraw_after(event_loop, GPU_POLL_INTERVAL);
            return;
        }
        if let Some(repair) = view.repair.take()
            && !view.repair_surface(repair)
        {
            redraw_after(event_loop, SURFACE_RETRY_INTERVAL);
            return;
        }
        // Acquire the surface before taking the frame, so waiting for the surface cannot
        // age a frame already chosen.
        let Some(surface_texture) = view.acquire() else {
            return;
        };
        // A frame that arrived after the check above asks for a redraw of its own.
        let ready = if waits_for_gpu {
            None
        } else {
            self.output.slot.take()
        };
        let timing = ready.and_then(|ready| {
            let taken = Instant::now();
            let ReadyFrame {
                frame,
                handed_out,
                unit,
                report,
            } = ready;
            if !view.install(frame) {
                if let Some(unit) = unit {
                    unit.log(Fate::Failed);
                }
                return None;
            }
            if let Some((hud, report)) = self.hud.as_mut().zip(report) {
                hud.on_picture(report);
            }
            Some((unit, handed_out, taken))
        });
        let viewport = view.viewport();
        let raw_input = view.egui_input.take_egui_input(&view.window);
        let egui = view.egui.clone();
        let mut action = None;
        let output = egui.run_pass(raw_input, |context| {
            action = self.panels(context, viewport);
        });
        if let Some(view) = self.view.as_mut() {
            // After a full draw the timer serves egui alone, which may want the next redraw
            // at once, after a delay, as for a blinking cursor, or never.
            let repaint_delay = view.draw(surface_texture, output, viewport, self.scaling);
            redraw_after(event_loop, repaint_delay);
            if let Some((unit, handed_out, taken)) = timing {
                let presented = Instant::now();
                let received = unit.as_ref().map(|unit| unit.received);
                self.stats.record(received, handed_out, presented);
                if let Some(unit) = unit {
                    unit.log(Fate::Presented {
                        handed_out,
                        taken,
                        presented,
                    });
                }
            }
        }
        if let Some(action) = action {
            self.act(action);
        }
    }

    /// Carries out what the user chose in a panel.
    fn act(&mut self, action: PanelAction) {
        match action {
            PanelAction::Reconnect => {
                if let Status::Stopped { reconnect, .. } = &mut self.status {
                    answer(reconnect, ());
                }
            }
            PanelAction::LogIn(entered) => {
                if let Status::PasswordRequired { password, .. } = &mut self.status {
                    answer(password, entered);
                }
            }
            PanelAction::OpenTerminal => {
                if let Some(session) = &self.session {
                    self.terminal = Some(TerminalPanel::open(session, &self.runtime, &self.proxy));
                }
            }
            PanelAction::Scale(scaling) => {
                // The held picture is drawn again at once, scaled the new way.
                self.scaling = scaling;
                if let Some(view) = &self.view {
                    view.window.request_redraw();
                }
            }
            PanelAction::Power(offer) => {
                // Release what the target holds before the confirmation takes all input.
                self.release_all();
                self.machine.ask(offer);
            }
            PanelAction::SetVideoRate(rate) => {
                if let Some(session) = &self.session {
                    // Unknown until the device answers, so the panel offers no second change
                    // meanwhile.
                    self.video_rate = None;
                    guest::set_video_rate(rate, session, &self.runtime, &self.proxy);
                }
            }
            PanelAction::SetMuted(muted) => {
                if let Some(audio) = &self.audio {
                    audio.send(Control::SetMuted(muted));
                }
            }
        }
    }

    /// Shows the panels, and the HUD over the video drawn in `viewport`.
    fn panels(
        &mut self,
        context: &egui::Context,
        viewport: Option<Viewport>,
    ) -> Option<PanelAction> {
        let mut action = status_panel(
            context,
            &StatusView {
                address: &self.address,
                status: &self.status,
                input_ready: self.input_ready,
                decoder_started: self.output.started.load(Ordering::Relaxed),
                video_state: &self.video_state,
                video_rate: self.video_rate,
                stats: &self.stats,
                slot: &self.output.slot,
                terminal_open: self.terminal.is_some(),
                machine: &self.machine,
                scaling: self.scaling,
                audio: self.audio_status.as_ref(),
            },
        );
        if let Status::PasswordRequired { reason, password } = &self.status
            && let Some(entered) = password_prompt(
                context,
                reason.as_deref(),
                password.is_some(),
                &mut self.password,
            )
        {
            action = Some(PanelAction::LogIn(entered));
        }
        if self
            .terminal
            .as_mut()
            .is_some_and(|terminal| !terminal.show(context, !self.machine.confirming()))
        {
            self.terminal = None;
        }
        if files_panel(context, &self.transfers) {
            self.transfers.retain(|transfer| transfer.outcome.is_none());
        }
        if let Some(offer) = self.machine.show_confirmation(context)
            && let Some(session) = &self.session
        {
            self.machine
                .send(offer, session, &self.runtime, &self.proxy);
        }
        if let Some(hud) = &mut self.hud {
            if let Some(statistics) = self.session.as_mut().and_then(Session::new_statistics) {
                let local = Local {
                    shown: self.stats.shown,
                    replaced: self.output.slot.replaced(),
                    decoded: self.output.decoded.load(Ordering::Relaxed),
                    timing: self.stats.timing,
                    source: &self.video_state,
                };
                hud.sample(statistics, &local);
            }
            let video = viewport.map_or_else(
                || context.content_rect(),
                |viewport| crate::hud::video_rect(viewport, context.pixels_per_point()),
            );
            hud.paint(context, video, self.scaling);
        }
        action
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(view) = self.view.take() {
            view.close();
        }
    }
}

impl View {
    /// Opens the window and its graphics device, shared with the hardware decoder only when
    /// `acceleration` allows hardware.
    fn create(
        event_loop: &ActiveEventLoop,
        runtime: &tokio::runtime::Handle,
        acceleration: Acceleration,
    ) -> color_eyre::eyre::Result<(Self, VideoContext)> {
        let window =
            Arc::new(event_loop.create_window(Window::default_attributes().with_title("JetKVM"))?);
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let surface = instance.create_surface(Arc::clone(&window))?;
        let adapter = runtime.block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: Some(&surface),
            apply_limit_buckets: false,
        }))?;
        let GraphicsDevice {
            device,
            queue,
            video: video_context,
        } = runtime.block_on(jetkvm_desktop_video::request_device(&adapter, acceleration))?;
        let capabilities = surface.get_capabilities(&adapter);
        // Decoded video is gamma-encoded already, so the surface must not encode it again.
        let format = capabilities
            .formats
            .iter()
            .copied()
            .find(|format| !format.is_srgb())
            .or_else(|| capabilities.formats.first().copied())
            .ok_or_else(|| color_eyre::eyre::eyre!("the surface supports no format"))?;
        let present_mode = if capabilities
            .present_modes
            .contains(&wgpu::PresentMode::Mailbox)
        {
            wgpu::PresentMode::Mailbox
        } else {
            wgpu::PresentMode::Fifo
        };
        tracing::info!(?format, ?present_mode, adapter = ?adapter.get_info().name, "surface ready");
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            desired_maximum_frame_latency: 1,
            alpha_mode: wgpu::CompositeAlphaMode::Auto,
            view_formats: Vec::new(),
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        video_context.with_decoder_queues_locked(|| surface.configure(&device, &config));

        let video = VideoRenderer::new(&device, format);
        let egui = egui::Context::default();
        #[expect(
            clippy::cast_possible_truncation,
            reason = "display scale factors are small numbers"
        )]
        let pixels_per_point = window.scale_factor() as f32;
        let egui_input = egui_winit::State::new(
            egui.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(pixels_per_point),
            None,
            Some(device.limits().max_texture_dimension_2d as usize),
        );
        let egui_renderer =
            egui_wgpu::Renderer::new(&device, format, egui_wgpu::RendererOptions::default());
        Ok((
            Self {
                window,
                instance,
                surface,
                device,
                queue,
                video_context: video_context.clone(),
                config,
                repair: None,
                reconfigures: 0,
                video,
                egui,
                egui_input,
                egui_renderer,
            },
            video_context,
        ))
    }

    /// Makes `frame` the picture to draw, and returns whether it is.
    fn install(&mut self, frame: jetkvm_desktop_video::DecodedFrame) -> bool {
        match self.video.upload(&self.device, &self.queue, frame) {
            Ok(true) => true,
            // A size the renderer cannot take would repeat with every picture of the stream,
            // so only the frame's fate records it.
            Ok(false) => false,
            Err(err) => {
                tracing::warn!(%err, "uploading the decoded picture failed");
                false
            }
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
                self.window.request_redraw();
                None
            }
            wgpu::CurrentSurfaceTexture::Lost => {
                self.needs(SurfaceRepair::Lost);
                self.window.request_redraw();
                None
            }
            wgpu::CurrentSurfaceTexture::Timeout => {
                tracing::debug!("surface texture acquire timed out");
                self.window.request_redraw();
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
        // A lost device runs nothing any more, so there is nothing left to wait for.
        self.device
            .poll(wgpu::PollType::Poll)
            .map_or(true, |status| status.is_queue_empty())
    }

    /// Configures the surface again, after creating it again when it was lost, and logs how
    /// long that held the decoder up; returns whether there is a surface to draw on.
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
        let requested = Instant::now();
        let locked = self.video_context.with_decoder_queues_locked(|| {
            let locked = Instant::now();
            if let Some(surface) = replacement {
                // Replacing the lost surface releases its swapchain, which also waits for
                // the whole device.
                self.surface = surface;
            }
            self.surface.configure(&self.device, &self.config);
            locked
        });
        tracing::debug!(
            ?repair,
            count = self.reconfigures,
            lock_wait_ms = format_args!(
                "{:.1}",
                locked.duration_since(requested).as_secs_f64() * 1000.0
            ),
            configure_ms = format_args!("{:.1}", locked.elapsed().as_secs_f64() * 1000.0),
            "surface reconfigured"
        );
        true
    }

    /// Tears the window down, dropping the surface while the decoder's queues are held, as
    /// `wgpu` waits for the whole device when it releases the swapchain.
    fn close(self) {
        let Self {
            surface,
            video_context,
            ..
        } = self;
        video_context.with_decoder_queues_locked(|| {
            // Dropping the surface releases its swapchain, which is the operation the lock
            // guards.
            // ast-grep-ignore: no-explicit-drop
            drop(surface);
        });
    }

    /// Draws the uploaded video, scaled with `scaling`, with the panels over it and presents
    /// the result; returns how long egui wants the next redraw to wait.
    fn draw(
        &mut self,
        surface_texture: wgpu::SurfaceTexture,
        output: egui::FullOutput,
        viewport: Option<Viewport>,
        scaling: Scaling,
    ) -> Duration {
        self.egui_input
            .handle_platform_output(&self.window, output.platform_output);
        let jobs = self.egui.tessellate(output.shapes, output.pixels_per_point);
        let mut textures_delta = output.textures_delta;
        for (id, deltas) in &textures_delta.set {
            for delta in deltas {
                self.egui_renderer
                    .update_texture(&self.device, &self.queue, *id, delta);
            }
        }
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
            if let Some(viewport) = viewport {
                self.video.draw(&mut pass, viewport, scaling);
            }
            self.egui_renderer.render(&mut pass, &jobs, &screen);
        }
        commands.push(encoder.finish());
        self.queue.submit(commands);
        self.window.pre_present_notify();
        self.queue.present(surface_texture);
        for id in &textures_delta.free {
            self.egui_renderer.free_texture(id);
        }
        // Every change is applied, which egui requires to be acknowledged.
        textures_delta.clear();
        output
            .viewport_output
            .values()
            .map(|viewport| viewport.repaint_delay)
            .min()
            .unwrap_or(Duration::MAX)
    }

    /// Returns where the picture is drawn, once a picture exists.
    fn viewport(&self) -> Option<Viewport> {
        let frame = self.video.frame_size()?;
        #[expect(
            clippy::cast_precision_loss,
            reason = "surface sizes are far below f32's exact integer range"
        )]
        let (width, height) = (self.config.width as f32, self.config.height as f32);
        Some(Viewport::fit(frame, width, height))
    }

    fn resize(&mut self, width: u32, height: u32) {
        let max_dim = self.device.limits().max_texture_dimension_2d.max(1);
        let (width, height) = (width.clamp(1, max_dim), height.clamp(1, max_dim));
        if (width, height) != (self.config.width, self.config.height) {
            self.config.width = width;
            self.config.height = height;
            self.needs(SurfaceRepair::Resized);
        }
    }
}

struct StatusView<'a> {
    address: &'a DeviceAddress,
    status: &'a Status,
    input_ready: bool,
    decoder_started: bool,
    video_state: &'a VideoState,
    video_rate: Option<VideoRate>,
    stats: &'a Stats,
    slot: &'a FrameSlot<ReadyFrame>,
    terminal_open: bool,
    machine: &'a Machine,
    scaling: Scaling,
    audio: Option<&'a AudioStatus>,
}

/// What the user asked for in the status panel or the password prompt.
enum PanelAction {
    Reconnect,
    LogIn(String),
    OpenTerminal,
    Power(Offer),
    Scale(Scaling),
    SetVideoRate(VideoRate),
    SetMuted(bool),
}

/// Gives the connection the user's answer to what the status asks, once.
fn answer<T>(answer: &mut Answer<T>, value: T) {
    if let Some(sender) = answer.take()
        && sender.send(value).is_err()
    {
        tracing::debug!("the connection no longer waits for the answer");
    }
}

/// Asks for the device's password in a window of its own, and returns it once the user
/// submits it.
///
/// While the device refuses logins, `enabled` is false and only `reason` explains why.
fn password_prompt(
    context: &egui::Context,
    reason: Option<&str>,
    enabled: bool,
    password: &mut String,
) -> Option<String> {
    let mut submitted = None;
    egui::Window::new("Password")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(context, |ui| {
            ui.label("The device requires a password.");
            if let Some(reason) = reason {
                ui.colored_label(ui.visuals().warn_fg_color, reason);
            }
            ui.add_enabled_ui(enabled, |ui| {
                let field = ui.add(
                    egui::TextEdit::singleline(password)
                        .password(true)
                        .hint_text("password"),
                );
                let entered =
                    field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                let clicked = ui.button("Log in").clicked();
                if (entered || clicked) && !password.is_empty() {
                    submitted = Some(std::mem::take(password));
                    // The field's undo history holds what was typed, in plain text.
                    ui.data_mut(|data| data.remove::<egui::text_edit::TextEditState>(field.id));
                } else if ui.memory(|memory| memory.focused().is_none()) {
                    field.request_focus();
                }
            });
        });
    submitted
}

fn status_panel(context: &egui::Context, view: &StatusView<'_>) -> Option<PanelAction> {
    let mut action = None;
    egui::Window::new("JetKVM")
        .default_open(false)
        .resizable(false)
        .anchor(egui::Align2::LEFT_TOP, [8.0, 8.0])
        .show(context, |ui| {
            let status = match view.status {
                Status::Connecting => "connecting".to_owned(),
                // The decoder thread is still in the previous session's decoder, which the
                // driver has not let go of.
                Status::Connected if !view.decoder_started => {
                    "connected, video waits for the previous decoder to finish".to_owned()
                }
                Status::Connected if view.input_ready => "connected".to_owned(),
                Status::Connected => "connected, waiting for input".to_owned(),
                Status::Retrying { after, reason } => format!("retrying in {after:?}: {reason}"),
                Status::Stopped { reason, .. } => format!("stopped: {reason}"),
                Status::PasswordRequired { .. } => "waiting for the password".to_owned(),
            };
            ui.label(format!("{} · {status}", view.address));
            if matches!(
                view.status,
                Status::Stopped {
                    reconnect: Some(_),
                    ..
                }
            ) && ui.button("Reconnect").clicked()
            {
                action = Some(PanelAction::Reconnect);
            }

            // Video
            let state = view.video_state;
            ui.label(format!(
                "{} source, {}x{}",
                state.source, state.width, state.height
            ));
            ui.label(view.stats.summary());
            ui.label(format!(
                "{} frames replaced before drawing",
                view.slot.replaced()
            ));
            let mut scaling = view.scaling;
            egui::ComboBox::from_label("Scaling")
                .selected_text(scaling.name())
                .show_ui(ui, |ui| {
                    for &choice in Scaling::all() {
                        ui.selectable_value(&mut scaling, choice, choice.name());
                    }
                });
            if scaling != view.scaling {
                action = Some(PanelAction::Scale(scaling));
            }

            // Audio
            if let Some(audio) = view.audio {
                ui.separator();
                ui.label(audio.summary());
                let label = if audio.muted { "Unmute" } else { "Mute" };
                if ui.button(label).clicked() {
                    action = Some(PanelAction::SetMuted(!audio.muted));
                }
            }

            // OS Services
            ui.separator();
            ui.label(os_services_summary(state));
            if state
                .os_services
                .as_ref()
                .is_some_and(|services| services.connected)
                && let Some(rate) = video_rate_choice(ui, view.video_rate)
            {
                action = Some(PanelAction::SetVideoRate(rate));
            }
            let terminal = ui.add_enabled(
                state.guest_terminal && !view.terminal_open,
                egui::Button::new("Open terminal"),
            );
            if terminal.clicked() {
                action = Some(PanelAction::OpenTerminal);
            }

            // Machine
            ui.separator();
            if let Some(offer) = view.machine.show_status(ui) {
                action = Some(PanelAction::Power(offer));
            }
        });
    action
}

/// Offers the rates of the target's video, unless the device's is unknown, and returns the one
/// the user picked.
fn video_rate_choice(ui: &mut egui::Ui, current: Option<VideoRate>) -> Option<VideoRate> {
    let mut picked = current;
    ui.add_enabled_ui(current.is_some(), |ui| {
        egui::ComboBox::from_label("Guest video")
            .selected_text(current.map_or_else(|| "...".into(), guest::video_rate_name))
            .show_ui(ui, |ui| {
                for rate in guest::VIDEO_RATES {
                    ui.selectable_value(&mut picked, Some(rate), guest::video_rate_name(rate));
                }
            })
            .response
            .on_hover_text("A setting of the device, which keeps it for every client.");
    });
    picked.filter(|_| picked != current)
}

/// Describes what OS Services on the target offers.
fn os_services_summary(state: &VideoState) -> String {
    let Some(services) = state
        .os_services
        .as_ref()
        .filter(|services| services.enabled)
    else {
        return "OS Services off".into();
    };
    if services.approval_pending {
        return format!(
            "OS Services waits for approval on the target, fingerprint {}",
            services.fingerprint
        );
    }
    if !services.connected {
        return "OS Services not connected".into();
    }
    let version = services
        .sender
        .as_ref()
        .map_or("", |sender| sender.version.as_str());
    let clipboard = match state.guest_clipboard {
        Some(clipboard) if clipboard.read && clipboard.write => "shared clipboard",
        Some(clipboard) if clipboard.write => "clipboard to the target only",
        Some(clipboard) if clipboard.read => "clipboard from the target only",
        _ => "no clipboard",
    };
    let files = if state.guest_file.is_some_and(|file| file.receive) {
        "drop files to copy them"
    } else {
        "no file drop"
    };
    format!("OS Services {version}: {clipboard}, {files}")
}

/// Shows the dropped files while any exist; returns whether the user cleared the finished ones.
fn files_panel(context: &egui::Context, transfers: &[Transfer]) -> bool {
    if transfers.is_empty() {
        return false;
    }
    let mut clear = false;
    egui::Window::new("Files")
        .resizable(false)
        .anchor(egui::Align2::LEFT_BOTTOM, [8.0, -8.0])
        .show(context, |ui| {
            for transfer in transfers {
                match &transfer.outcome {
                    None => {
                        #[expect(
                            clippy::cast_precision_loss,
                            reason = "a progress bar needs no exact byte counts"
                        )]
                        let progress = transfer.sent as f32 / transfer.size.max(1) as f32;
                        ui.add(egui::ProgressBar::new(progress).text(transfer.name.as_str()));
                    }
                    Some(Ok(path)) => {
                        ui.label(format!("{} saved to {path}", transfer.name));
                    }
                    Some(Err(reason)) => {
                        ui.label(format!("{} failed: {reason}", transfer.name));
                    }
                }
            }
            let finished = transfers.iter().any(|transfer| transfer.outcome.is_some());
            if finished && ui.button("Clear").clicked() {
                clear = true;
            }
        });
    clear
}

/// Asks for a redraw once `delay` has passed, on the event loop's one timer, which a delay
/// too long to reach, such as egui's `Duration::MAX` for none, stops.
fn redraw_after(event_loop: &ActiveEventLoop, delay: Duration) {
    event_loop.set_control_flow(
        Instant::now()
            .checked_add(delay)
            .map_or(ControlFlow::Wait, ControlFlow::WaitUntil),
    );
}

impl ApplicationHandler<UserEvent> for App {
    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        if matches!(cause, StartCause::Init) {
            self.machine.install_menu();
        }
        // The only timer is the one `redraw_after` sets.
        if matches!(cause, StartCause::ResumeTimeReached { .. }) {
            event_loop.set_control_flow(ControlFlow::Wait);
            if let Some(view) = &self.view {
                view.window.request_redraw();
            }
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.view.is_some() {
            return;
        }
        match View::create(event_loop, &self.runtime, self.playback.acceleration) {
            Ok((view, video_context)) => {
                view.window.request_redraw();
                self.view = Some(view);
                self.runtime.spawn(crate::connection::run(
                    self.address.clone(),
                    self.cipher,
                    video_context,
                    self.proxy.clone(),
                    self.hud_broker.take(),
                    self.playback.audio,
                ));
            }
            Err(err) => {
                tracing::error!(%err, "failed to create the window");
                event_loop.exit();
            }
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            // A redraw since the wake-up may have taken the picture already.
            UserEvent::FrameReady if !self.output.slot.is_waiting() => return,
            // The redraw takes the picture, or the terminal's output, that waits, and shows that
            // the decoder started.
            UserEvent::FrameReady | UserEvent::TerminalOutput | UserEvent::DecoderStarted => {}
            UserEvent::Session {
                session,
                output,
                device,
                audio,
            } => {
                self.forget_session();
                self.device_state = Some(session.device_state());
                self.session = Some(session);
                // A wake-up still queued from the last session stands in for this one's first.
                self.take_device_state();
                self.output = output;
                self.audio = audio;
                if let Some(hud) = &mut self.hud {
                    hud.reset(device);
                }
            }
            UserEvent::SessionEvent(event) => match event {
                SessionEvent::InputReady => self.input_ready = true,
                SessionEvent::Closed(_) => {
                    self.machine.session_ended();
                    self.session = None;
                    self.forget_session();
                }
                // The connection's status, which came first, shows it.
                SessionEvent::Connected => return,
            },
            UserEvent::DeviceState(waiting) => {
                // Swapped before the state is read, so a report that found the flag still set is
                // seen here, and a later one wakes the window again.
                waiting.swap(false, Ordering::AcqRel);
                if !self.take_device_state() {
                    return;
                }
            }
            UserEvent::Status(status) => self.status = status,
            // Only the current session's player is running: the connection joins each before
            // the next attempt starts.
            UserEvent::Audio(status) => {
                if self.audio.is_some() {
                    self.audio_status = Some(status);
                }
            }
            UserEvent::GuestClipboard(text) => self.clipboard.accept(text),
            UserEvent::GuestVideoRate(rate) => self.video_rate = Some(rate),
            UserEvent::Transfer(update) => {
                if let Some(transfer) = self
                    .transfers
                    .iter_mut()
                    .find(|transfer| transfer.id == update.id)
                {
                    transfer.apply(update);
                }
            }
            UserEvent::Power(power) => self.machine.set_power(&power),
            UserEvent::PowerReading(reading) => self.machine.set_first_reading(reading),
            UserEvent::Menu(pick) => {
                // Release what the target holds before the confirmation takes all input.
                self.release_all();
                self.machine.on_menu(pick);
            }
            UserEvent::PowerSent(outcome) => self.machine.on_sent(outcome),
        }
        if let Some(view) = &self.view {
            view.window.request_redraw();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        // egui answers every redraw with a request for the next, so the redraws stay the app's.
        if matches!(event, WindowEvent::RedrawRequested) {
            self.redraw(event_loop);
            return;
        }
        let Some(view) = self.view.as_mut() else {
            return;
        };
        // Keys reach egui only while one of its panels has focus; egui would otherwise take
        // Tab to move focus into a panel and keep every key after it from the target.
        // A power confirmation takes all input, whatever has the focus.
        let confirming = self.machine.confirming();
        let panel_has_keyboard = view.egui.egui_wants_keyboard_input() || confirming;
        let to_egui = panel_has_keyboard || !matches!(event, WindowEvent::KeyboardInput { .. });
        if to_egui
            && view
                .egui_input
                .on_window_event(&view.window, &event)
                .repaint
        {
            view.window.request_redraw();
        }
        let over_panel = view.egui.egui_wants_pointer_input() || confirming;
        let scale_factor = view.window.scale_factor();
        match event {
            // The session closes as the app exits, releasing what the target holds.
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Occluded(occluded) => {
                self.occluded = occluded;
                if !occluded {
                    view.window.request_redraw();
                }
            }
            WindowEvent::Resized(size) => {
                view.resize(size.width, size.height);
                view.window.request_redraw();
            }
            WindowEvent::Focused(focused) => {
                if !focused {
                    self.release_all();
                }
                self.on_focus(focused);
            }
            WindowEvent::DroppedFile(path) => self.on_dropped_file(path),
            // Synthetic events stand for keys held while the focus moved, which the target
            // must not see as presses; `release_all` covers the focus leaving.
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } if !panel_has_keyboard || event.state == ElementState::Released => {
                self.on_key(&event);
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.pointer.position = Some(position);
                if !over_panel {
                    self.send_pointer(false);
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.scroll.reset();
            }
            WindowEvent::MouseInput { state, button, .. }
                if !over_panel || state == ElementState::Released =>
            {
                self.on_mouse_button(state, button);
            }
            WindowEvent::MouseWheel { delta, .. } if !over_panel => {
                self.on_wheel(delta, scale_factor);
            }
            _ => {}
        }
    }
}
