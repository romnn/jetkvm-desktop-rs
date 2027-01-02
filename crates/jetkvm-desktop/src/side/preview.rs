//! Draws the side window in its states to image files, to look at without a device.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use color_eyre::eyre;
use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Ui, pos2};
use jetkvm_desktop_cast::{Failure, PinRequest, Playing, Stage, Status as TvStatus, Tv, TvError};
use jetkvm_desktop_cast_calibration::SoundLag;
use jetkvm_desktop_client::discovery::Kind;
use jetkvm_desktop_client::display::GuestDisplay;
use jetkvm_desktop_client::guest::{Progress, VideoRate};
use jetkvm_desktop_client::network::{Network, Road};
use jetkvm_desktop_client::power::{DirectAction, Extension, Power, WakeOnLanDevice};
use jetkvm_desktop_client::state::{GuestInput, GuestOs, VideoState};
use jetkvm_desktop_client::video::DEFAULT_RESOLUTION;
use jetkvm_desktop_offscreen::{Gpu, Target};
use jetkvm_desktop_video::Scaling;

use super::computers::HEADER;
use super::history::{History, Values};
use super::path::{Cable, Flow, Jetkvm, Link, Path as Way, Standby};
use super::snapshot::{Absence, Picture, Snapshot, Stream, WayState, Ways};
use super::theme;
use super::view::View;
use crate::audio::controls::{self, By, Change, Control};
use crate::audio::microphone::{Light, MicrophoneId, Switch};
use crate::computers::Computers;
use crate::guest::{Delivery, Services, Transfer, input_problem};
use crate::machine::{Controls, Direct, Machine, Offer};
use crate::measure::{Latency, Part};
use crate::press::{KeyboardId, Shortcuts};
use crate::tv;
use crate::ways::Preference;

/// The side window's size, in points.
const SIZE: [u16; 2] = [312, 834 + HEADER];

/// The smallest size it can have.
const LEAST_SIZE: [u16; 2] = [312, 418 + HEADER];

/// The pixels to a point.
const SCALE: u8 = 2;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// How long the measurements shown go back.
pub const HISTORY: Duration = Duration::from_secs(36);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Directly connected, beside a JetKVM.
    Normal,
    /// The same from far away, which is as it should be.
    Far,
    /// One can work, and this part of the latency is the slowest.
    Slow(Part),
    /// It gets in the way, and this part of the latency is the slowest.
    Bad(Part),
    /// OS Services sends the picture through the JetKVM.
    ThroughJetkvm,
    /// The same with an OS Services that does not say how long it encodes.
    OlderService,
    /// Directly connected to such an OS Services, which does not say how busy the computer is either.
    OlderServiceDirect,
    /// The pictures come more than a second late.
    Late,
    /// The JetKVM captures the picture from HDMI, and is too hot.
    Overheating,
    Disconnected,
    WithoutJetkvm,
}

/// The states besides the normal one that the first tab is drawn in.
const TROUBLES: [(&str, State); 12] = [
    ("far", State::Far),
    ("slow-target", State::Slow(Part::Encode)),
    ("bad-target", State::Bad(Part::Encode)),
    ("through-jetkvm", State::ThroughJetkvm),
    ("older-service", State::OlderService),
    ("older-service-direct", State::OlderServiceDirect),
    ("slow-network", State::Slow(Part::Network)),
    ("bad-network", State::Bad(Part::Network)),
    ("overheating", State::Overheating),
    ("slow-client", State::Slow(Part::Decode)),
    ("bad-client", State::Bad(Part::Decode)),
    ("disconnected", State::Disconnected),
];

fn tv(name: &str) -> Tv {
    Tv {
        id: name.into(),
        name: name.into(),
    }
}

/// Half a minute of measurements from `start` on, the last half of them in `state`.
fn history(state: State, start: Instant) -> History {
    let mut history = History::default();
    let known = !matches!(
        state,
        State::OlderService | State::OlderServiceDirect | State::Overheating
    );
    let tells_load = tells_load(state);
    for second in 1..=36_u32 {
        let age = 36 - second;
        // Something moves on the target's screen now and then.
        let busy = ((f64::from(age) * 0.53).sin() * (f64::from(age) * 0.19).cos()).max(0.0);
        // What each end has to do besides.
        let working = (f64::from(age) * 0.47 + 2.0 * (f64::from(age) * 0.29).sin()).sin();
        let state = if age < 16 { state } else { State::Normal };
        let strain = |part| match state {
            State::Slow(slow) if slow == part => 0.4,
            State::Bad(bad) if bad == part => 1.0,
            _ => 0.0,
        };
        let [slow_target, slow_network, slow_client] =
            [Part::Encode, Part::Network, Part::Decode].map(strain);
        let far = f64::from(u8::from(state == State::Far));
        let late = f64::from(u8::from(state == State::Late));
        let hot = f64::from(u8::from(state == State::Overheating));
        let round_trip = 1.8 + busy + slow_network * (60.0 + 22.0 * busy) + far * 36.0;
        let values = Values {
            latency: Some(Latency {
                encode: known.then_some(7.0 + 2.0 * busy + slow_target * (110.0 + 9.0 * busy)),
                network: round_trip / 2.0 + 2.5 + busy + slow_network * 80.0 + late * 1220.0,
                decode: 9.0 + 0.6 * working + slow_client * 105.0,
            }),
            repeats: false,
            bitrate: Some((18.0 + 26.0 * busy) * (1.0 - 0.5 * slow_network)),
            round_trip: Some(round_trip),
            jitter: Some(0.6 + 0.5 * busy + slow_network * 8.0),
            loss: Some(slow_network * 2.0),
            load: Some(44.0 + 9.0 * working + 30.0 * hot),
            temperature: Some(52.0 + busy + hot * 31.0),
            memory: Some(56.0),
            cpu: Some(5.0 + 3.0 * busy + slow_client * 60.0),
            target_load: tells_load
                .then_some(14.0 + 4.0 * working + 12.0 * busy + slow_target * 66.0),
            dropped: Some(slow_client * 24.0),
            shown: Some(60.0 - 14.0 * slow_network - 26.0 * slow_client - 32.0 * slow_target),
        };
        let values = if state == State::Disconnected {
            Values::default()
        } else {
            values
        };
        history.push(start + Duration::from_secs(second.into()), values);
    }
    history
}

/// Whether the computer says how busy it is in `state`, which takes a direct connection.
fn tells_load(state: State) -> bool {
    state != State::OlderServiceDirect && !matches!(path(state).jetkvm, Some(Jetkvm::OnTheWay(_)))
}

/// Connected over a tailnet and the internet, with a picture.
const SHOWN: Link = connected(Some(Road::Internet), Flow::Shown);
const HDMI: Option<Jetkvm> = Some(Jetkvm::OnTheWay(Some(Cable::Hdmi)));
const USB: Option<Jetkvm> = Some(Jetkvm::OnTheWay(Some(Cable::Usb)));
const UNKNOWN: Option<Jetkvm> = Some(Jetkvm::OnTheWay(None));
const READY: Option<Jetkvm> = Some(Jetkvm::Beside(Standby::Ready));

const fn connected(road: Option<Road>, picture: Flow) -> Link {
    Link::Connected {
        network: Some(Network::Tailscale(road)),
        picture,
        tv: false,
    }
}

/// The way the picture takes in `state`.
fn path(state: State) -> Way {
    let (jetkvm, link) = match state {
        State::ThroughJetkvm | State::OlderService => (USB, SHOWN),
        State::Overheating => (HDMI, SHOWN),
        State::Disconnected => (UNKNOWN, Link::Disconnected),
        State::WithoutJetkvm => (None, SHOWN),
        State::Normal
        | State::OlderServiceDirect
        | State::Far
        | State::Slow(_)
        | State::Bad(_)
        | State::Late => (READY, SHOWN),
    };
    Way { jetkvm, link }
}

/// Every other way that the diagram has a drawing for, with the state that has its measurements.
pub(super) fn paths(start: Instant) -> Vec<(&'static str, Snapshot)> {
    use State::{Disconnected, Normal, OlderService, Slow, ThroughJetkvm, WithoutJetkvm};
    let over = |network, tv| Link::Connected {
        network: Some(network),
        picture: Flow::Shown,
        tv,
    };
    let (local, internet) = (Network::Local, Network::Tailscale(Some(Road::Internet)));
    let beside = |standby| Some(Jetkvm::Beside(standby));
    let shown = [
        ("direct-local", WithoutJetkvm, None, over(local, false)),
        (
            "direct-unknown",
            WithoutJetkvm,
            None,
            connected(None, Flow::Shown),
        ),
        (
            "direct-other",
            WithoutJetkvm,
            None,
            over(Network::Other, false),
        ),
        (
            "direct-relay",
            Slow(Part::Network),
            READY,
            connected(Some(Road::Relay), Flow::Shown),
        ),
        (
            "direct-tailnet-local",
            Normal,
            READY,
            connected(Some(Road::Local), Flow::Shown),
        ),
        ("direct-offline", Normal, beside(Standby::Offline), SHOWN),
        ("direct-not-ready", Normal, beside(Standby::NotReady), SHOWN),
        ("direct-tv", WithoutJetkvm, None, over(internet, true)),
        ("standby-tv", Normal, READY, over(internet, true)),
        ("hdmi", OlderService, HDMI, SHOWN),
        ("hdmi-tv", OlderService, HDMI, over(internet, true)),
        ("usb-tv", ThroughJetkvm, USB, over(local, true)),
    ];
    let shown = shown.map(|(what, state, jetkvm, link)| {
        let mut snapshot = snapshot(state, start);
        snapshot.path = Way { jetkvm, link };
        if jetkvm == HDMI {
            snapshot.stream = Stream::Picture(Picture {
                name: "1080p via HDMI".into(),
                format: "1920 × 1080, 60 Hz, H.264".into(),
                rate: Some("60".into()),
            });
        }
        (what, snapshot)
    });
    let missing = connected(Some(Road::Internet), Flow::Missing);
    let waiting = connected(Some(Road::Internet), Flow::Waiting);
    let connecting = ("Connecting", "Waiting for an answer.");
    let ended = ("Disconnected", "Another viewer took over.");
    let absent = [
        ("connecting", None, Link::Connecting, connecting),
        ("connecting-jetkvm", UNKNOWN, Link::Connecting, connecting),
        ("disconnected-direct", None, Link::Disconnected, ended),
        (
            "no-signal",
            HDMI,
            missing,
            ("No signal", "A key or a mouse move may wake it."),
        ),
        (
            "screen-off",
            READY,
            missing,
            ("No picture", "The screen is off."),
        ),
        (
            "waiting",
            UNKNOWN,
            waiting,
            ("Connected", "Waiting for a picture."),
        ),
    ];
    let absent = absent.map(|(what, jetkvm, link, (headline, text))| {
        let mut snapshot = snapshot(Disconnected, start);
        snapshot.path = Way { jetkvm, link };
        snapshot.stream = Stream::Absent(Absence {
            headline,
            text: text.into(),
        });
        (what, snapshot)
    });
    shown.into_iter().chain(absent).collect()
}

/// Names the computer, or only the address of its JetKVM.
pub fn rename(snapshot: &mut Snapshot, name: Result<&str, &str>) {
    let mut computers = Computers::for_test(&[], name.unwrap_or_else(|address| address));
    if let Some(current) = &mut computers.current {
        current.names_computer = name.is_ok();
    }
    snapshot.computers = Arc::new(computers);
}

fn shortcuts(state: State) -> Shortcuts {
    let kind = match state {
        State::Disconnected | State::OlderServiceDirect => return Shortcuts::default(),
        State::Overheating | State::ThroughJetkvm | State::OlderService => Kind::JetKvm,
        _ => Kind::Computer,
    };
    let video = VideoState {
        guest_system: if state == State::WithoutJetkvm {
            GuestOs::MacOs
        } else {
            GuestOs::Linux
        },
        guest_input: Some(GuestInput {
            keyboard: true,
            ..GuestInput::default()
        }),
        ..VideoState::default()
    };
    KeyboardId::default().offers(Some(kind), &video)
}

fn stream(state: State) -> Stream {
    if state == State::Disconnected {
        Stream::Absent(Absence {
            headline: "Disconnected",
            text: "Another viewer took over.".into(),
        })
    } else {
        Stream::Picture(Picture {
            name: match state {
                State::Overheating => "1080p via HDMI",
                State::ThroughJetkvm | State::OlderService => "4K via OS Services",
                _ => "4K direct",
            }
            .into(),
            format: match state {
                State::OlderServiceDirect | State::WithoutJetkvm => "3840 × 2160, H.265",
                _ => "3840 × 2160, 60 Hz, H.265",
            }
            .into(),
            // The screen of the one without a JetKVM changes its rate by itself.
            rate: match state {
                State::OlderServiceDirect | State::WithoutJetkvm => None,
                _ => Some("60".into()),
            },
        })
    }
}

pub fn snapshot(state: State, start: Instant) -> Snapshot {
    let offers = Power {
        extension: Some(Extension::Atx),
        wake_on_lan: vec![WakeOnLanDevice {
            name: "nas".into(),
            mac_address: "00:11:22:33:44:55".into(),
            broadcast_ip: None,
        }],
    }
    .offers();
    let connected = state != State::Disconnected;
    Snapshot {
        computers: Arc::new(Computers::for_test(
            &["attic", "office", "studio"],
            "office",
        )),
        history: history(state, start),
        stream: stream(state),
        machine: Controls {
            offers: connected.then_some(offers),
            direct: None,
            enabled: true,
            question: None,
            power: Some(true),
            state: "Power LED on",
            last: None,
        },
        services: connected.then_some(Services::Connected),
        services_version: connected.then(|| "1.1.0".into()),
        clipboard_problem: None,
        input_problem: None,
        transfers: Vec::new(),
        displays: Vec::new(),
        missing_display: None,
        shortcuts: shortcuts(state),
        paste_offer: None,
        paste: None,
        video_rate: (state != State::WithoutJetkvm).then_some(VideoRate::Automatic),
        video: crate::config::VideoChoices::default(),
        resolution_pending: false,
        has_direct_video: !matches!(
            state,
            State::ThroughJetkvm | State::OlderService | State::Overheating | State::Disconnected
        ),
        audio: controls::Controls {
            sound: Control::On(Change::Mute(true)),
            microphone: Control::Off(Change::Record(MicrophoneId::default())),
            light: Light::Off,
            sound_note: None,
            microphone_note: None,
        },
        scaling: Scaling::Bilinear,
        full_screen_bars: crate::bars::Theme::default(),
        #[cfg(target_os = "macos")]
        menu_bar_icon: true,
        decoder: Some("vulkan"),
        software_decoding: Some(false),
        open_at_launch: true,
        uses_password_file: false,
        saved_address: (state != State::WithoutJetkvm).then(|| "192.0.2.50".into()),
        mqtt_broker: (state != State::WithoutJetkvm).then(String::new),
        address: "192.168.1.50".into(),
        has_jetkvm: state != State::WithoutJetkvm,
        tells_load: tells_load(state),
        path: path(state),
        ways: None,
        device_problem: None,
        network_hint: None,
        on_top: Some(false),
        is_full: false,
        send_all_keys: false,
        hold_mouse: None,
        tv: tv::State::Off,
        beep: SoundLag::default(),
        sound_lag: None,
        mute_on_tv: true,
        tv_failure: None,
        tvs_unforgotten: None,
        settings_unsaved: None,
    }
}

/// Draws two seconds of what `show` shows as of each time given to it, clicking at `clicks` on
/// the way, and writes the last frame, of `size` in points, to `file` as a PNG.
pub fn draw(
    gpu: &Gpu,
    file: &Path,
    size: [u16; 2],
    theme: egui::Theme,
    clicks: &[Pos2],
    show: impl FnMut(&mut Ui, Duration),
) -> eyre::Result<()> {
    draw_frame(gpu, file, size, theme, clicks, 120, show)
}

/// As [`draw`], with the picture of frame `last` at 60 a second.
pub fn draw_frame(
    gpu: &Gpu,
    file: &Path,
    size: [u16; 2],
    theme: egui::Theme,
    clicks: &[Pos2],
    last: u32,
    mut show: impl FnMut(&mut Ui, Duration),
) -> eyre::Result<()> {
    let context = egui::Context::default();
    theme::dress(&context);
    context.set_theme(theme);
    // The caret would be gone in the last frame.
    context.all_styles_mut(|style| style.visuals.text_cursor.blink = false);
    let mut renderer =
        egui_wgpu::Renderer::new(&gpu.device, FORMAT, egui_wgpu::RendererOptions::default());
    let [width, height] = size.map(|points| u32::from(points) * u32::from(SCALE));
    let target = Target::new(gpu, width, height, FORMAT);
    let mut clicks = clicks.iter();
    for frame in 1..=last {
        let elapsed = (frame - 1) * Duration::from_micros(16_667);
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size.map(f32::from).into())),
            time: Some(elapsed.as_secs_f64()),
            focused: true,
            ..RawInput::default()
        };
        if let Some(viewport) = input.viewports.get_mut(&egui::ViewportId::ROOT) {
            viewport.native_pixels_per_point = Some(SCALE.into());
        }
        if frame % 10 == 6
            && let Some(&position) = clicks.next()
        {
            input.events.push(Event::PointerMoved(position));
            for pressed in [true, false] {
                input.events.push(Event::PointerButton {
                    pos: position,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                });
            }
        }
        let output = context.run_ui(input, |ui| {
            show(ui, HISTORY + elapsed);
        });
        let mut textures_delta = output.textures_delta;
        for (id, deltas) in &textures_delta.set {
            for delta in deltas {
                renderer.update_texture(&gpu.device, &gpu.queue, *id, delta);
            }
        }
        textures_delta.clear();
        if frame < last {
            continue;
        }
        let jobs = context.tessellate(output.shapes, output.pixels_per_point);
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [width, height],
            pixels_per_point: output.pixels_per_point,
        };
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let commands =
            renderer.update_buffers(&gpu.device, &gpu.queue, &mut encoder, &jobs, &screen);
        gpu.queue.submit(commands);
        renderer.render(
            &mut target.pass(&mut encoder, None).forget_lifetime(),
            &jobs,
            &screen,
        );
        target.save(gpu, encoder, file)?;
    }
    Ok(())
}

/// The window with two TVs, one of which asks for its PIN.
pub fn with_tvs(normal: &Snapshot) -> Snapshot {
    Snapshot {
        tv: tv::State::On(TvStatus {
            pairing: Some(PinRequest(1)),
            moonlight: None,
            found: vec![tv("Bedroom"), tv("Living Room")],
            playing: Some(Playing {
                tv: tv("Living Room"),
                stage: Stage::Connecting,
                needs_h264: false,
                has_sound: true,
                is_test: false,
            }),
        }),
        ..normal.clone()
    }
}

/// The window with its microphone in this state.
fn with_microphone(normal: &Snapshot, light: Light, note: Option<&str>) -> Snapshot {
    let mut snapshot = normal.clone();
    snapshot.audio.light = light;
    snapshot.audio.microphone =
        Control::microphone(Switch::Offered(MicrophoneId::default()), light);
    snapshot.audio.microphone_note = note.map(Into::into);
    snapshot
}

/// The window while it asks for the confirmation of a power action.
fn with_question(computer: &Snapshot) -> Snapshot {
    let mut snapshot = computer.clone();
    let mut machine = Machine::default();
    machine.set_direct(Some(Direct::Connected(None)));
    machine.ask(Offer::Computer(DirectAction::Restart));
    snapshot.machine = machine.controls(snapshot.computers.title(), &snapshot.address);
    snapshot
}

/// The only display of a computer, with this size.
pub fn display_of(width: u32, height: u32) -> GuestDisplay {
    GuestDisplay {
        width,
        height,
        shown: true,
        ..GuestDisplay::default()
    }
}

/// The window directly connected to a computer with several displays, whose `missing` one was chosen.
fn with_displays(direct: &Snapshot, missing: Option<&str>) -> Snapshot {
    let display = |id: &str, name: &str, width, height| GuestDisplay {
        id: id.into(),
        name: name.into(),
        width,
        height,
        shown: id == "1",
        ..GuestDisplay::default()
    };
    let mut snapshot = direct.clone();
    snapshot.displays = vec![
        display("1", "DELL U2723QE", 3840, 2160),
        display("2", "Built-in display", 3024, 1964),
        display("3", "LG ULTRAGEAR+ (2)", 2560, 1440),
    ];
    snapshot.missing_display = missing.map(Into::into);
    snapshot
}

/// The window while files are on their way to a target that takes no input.
fn with_files(normal: &Snapshot) -> Snapshot {
    let file = |id, name: &str, sent, outcome| Transfer {
        id,
        name: name.into(),
        progress: Progress { sent, size: 100 },
        outcome,
    };
    let mut snapshot = with_microphone(normal, Light::Off, None);
    snapshot.input_problem = input_problem(GuestInput::default()).map(|problem| problem.reason);
    snapshot.transfers = vec![
        file(0, "photos.zip", 42, None),
        file(
            1,
            "report.pdf",
            10,
            Some(Delivery::Failed("the disk is full".into())),
        ),
        file(
            2,
            "letter.txt",
            100,
            Some(Delivery::Saved("Downloads/letter.txt".into())),
        ),
    ];
    snapshot
}

/// The window after the direct connection was given up for this `reason`, with the button for the `remedy`, and
/// the JetKVM took over.
fn without_direct(normal: &Snapshot, reason: &str, remedy: &'static str) -> Snapshot {
    let mut snapshot = with_microphone(normal, Light::Off, None);
    snapshot.shortcuts = shortcuts(State::ThroughJetkvm);
    snapshot.ways = Some(Ways {
        preference: Preference::Automatic,
        direct: WayState {
            name: "Disconnected",
            problem: Some(reason.into()),
            remedy: Some(remedy),
        },
        jetkvm: WayState {
            name: "In use",
            problem: None,
            remedy: None,
        },
    });
    snapshot
}

fn next_launch(normal: &Snapshot) -> Snapshot {
    Snapshot {
        software_decoding: Some(true),
        open_at_launch: false,
        uses_password_file: true,
        mqtt_broker: Some("broker.example:1883".into()),
        ..normal.clone()
    }
}

fn below_header(x: f32, y: f32) -> Pos2 {
    pos2(x, f32::from(HEADER) + y)
}

/// Draws why the direct way is not in use.
fn draw_ways(
    normal: &Snapshot,
    write: impl Fn(&str, &Snapshot) -> eyre::Result<()>,
) -> eyre::Result<()> {
    let no_input = input_problem(GuestInput::default()).map(|problem| problem.reason);
    for (what, reason, remedy) in [
        ("", "Another viewer took over.", "Reconnect"),
        ("-occupied", "laptop is connected.", "Reconnect"),
        ("-unpaired", "not paired yet.", "Pair"),
        (
            "-locked",
            "The computer requires a password.",
            "Enter Password",
        ),
        ("-changed", "The password did not work.", "Enter Password"),
        ("-no-input", no_input.unwrap_or_default(), "Reconnect"),
    ] {
        let snapshot = without_direct(normal, reason, remedy);
        write(&format!("settings-ways{what}"), &snapshot)?;
    }
    Ok(())
}

fn draw_audio(
    normal: &Snapshot,
    start: Instant,
    settings: Pos2,
    write: impl Fn(&str, &[Pos2], &Snapshot) -> eyre::Result<()>,
) -> eyre::Result<()> {
    let records =
        "This computer records Built-in Audio Analog Stereo and sends it to the computer.";
    let records = with_microphone(normal, Light::On, Some(records));
    let ending = with_microphone(normal, Light::Stopping, None);
    let mut muted = normal.clone();
    muted.audio.sound = Control::Off(Change::Mute(false));
    let mut denied = normal.clone();
    denied.audio.microphone = Control::Denied(By::Viewer);
    denied.audio.sound = Control::Denied(By::Computer);
    let mut blocked = with_microphone(
        normal,
        Light::Off,
        Some("The JetKVM's USB microphone is off. It can be turned on in its web interface."),
    );
    blocked.audio.microphone = Control::Unavailable;
    write("microphone", &[], &records)?;
    write("muted", &[], &muted)?;
    write("audio-denied", &[], &denied)?;
    write("settings-audio-denied", &[settings], &denied)?;
    write("microphone-blocked", &[], &blocked)?;
    write("settings-microphone", &[settings], &records)?;
    write("settings-microphone-ending", &[settings], &ending)?;
    write("microphone-ending", &[], &ending)?;
    for (what, state) in [("late", State::Late), ("disconnected", State::Disconnected)] {
        let shown = with_microphone(&snapshot(state, start), Light::Stopping, None);
        write(&format!("microphone-{what}"), &[], &shown)?;
    }
    write("settings-microphone-blocked", &[settings], &blocked)?;
    Ok(())
}

/// Writes every state and tab, light and dark, to `target/side-window`.
#[test]
#[ignore = "draws on a GPU, for a person to look at"]
fn draw_the_side_window() -> eyre::Result<()> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/side-window");
    std::fs::create_dir_all(&directory)?;
    let gpu = Gpu::new(wgpu::Features::empty())?;
    let start = Instant::now();
    let tab = |x| below_header(x, 22.0);
    let (power, settings) = (tab(156.0), tab(250.0));
    let normal = snapshot(State::Normal, start);
    let on_tv = |change: fn(&mut TvStatus)| {
        let mut snapshot = with_tvs(&normal);
        if let tv::State::On(status) = &mut snapshot.tv {
            status.pairing = None;
            change(status);
        }
        snapshot
    };
    let plays = on_tv(|status| {
        if let Some(playing) = &mut status.playing {
            playing.stage = Stage::Streaming;
        }
    });
    let mut tests = on_tv(|status| {
        if let Some(playing) = &mut status.playing {
            playing.stage = Stage::Streaming;
            playing.is_test = true;
        }
    });
    tests.beep = SoundLag::from_millis(370)?;
    let looks = on_tv(|status| *status = TvStatus::default());
    let long = "The TV With a Name That Is Too Long for Its Row";
    let mut fails = on_tv(|status| status.playing = None);
    if let tv::State::On(status) = &mut fails.tv {
        status.found.push(tv(long));
    }
    fails.tv_failure = Some(Failure {
        tv: long.into(),
        reason: TvError::PinExpired,
    });
    fails.tvs_unforgotten = Some("another window of this app has the TVs".into());
    let mut unsaved = normal.clone();
    unsaved.settings_unsaved = Some(
        "/home/max/.config/jetkvm-desktop/config.toml: Permission denied (os error 13)".into(),
    );
    let computer = snapshot(State::WithoutJetkvm, start);
    for (theme, name) in [(egui::Theme::Light, "light"), (egui::Theme::Dark, "dark")] {
        let write_at = |size, what: &str, clicks: &[Pos2], snapshot: &Snapshot| {
            let file = directory.join(format!("{name}-{what}.png"));
            let mut view = View::new();
            draw(&gpu, &file, size, theme, clicks, |ui, elapsed| {
                view.show(ui, snapshot, start + elapsed);
            })
        };
        let write = |what: &str, clicks: &[Pos2], snapshot: &Snapshot| {
            write_at(SIZE, what, clicks, snapshot)
        };
        write("normal", &[], &normal)?;
        draw_audio(&normal, start, settings, write)?;
        write_at(LEAST_SIZE, "smallest", &[], &normal)?;
        for (what, state) in TROUBLES {
            write(what, &[], &snapshot(state, start))?;
        }
        write("computer-load", &[below_header(106.0, 474.0)], &normal)?;
        write("power", &[power], &normal)?;
        // The groups below the first ones are out of sight in a smaller window.
        let write_all = |what: &str, snapshot: &Snapshot| {
            write_at([312, 1660 + HEADER], what, &[settings], snapshot)
        };
        write_all("settings", &normal)?;
        write(
            "settings-keyboard",
            &[settings],
            &snapshot(State::ThroughJetkvm, start),
        )?;
        write("settings-launch", &[settings], &next_launch(&normal))?;
        draw_ways(&normal, write_all)?;
        write("playing", &[], &plays)?;
        let on_the_button = [below_header(273.0, 106.0)];
        for (what, clicks, tvs) in [
            // The question opens the panel by itself.
            ("pin", &[][..], &with_tvs(&normal)),
            ("playing", &on_the_button, &plays),
            ("test", &on_the_button, &tests),
            ("failed", &on_the_button, &fails),
            ("looking", &on_the_button, &looks),
        ] {
            write(&format!("tvs-{what}"), clicks, tvs)?;
            write_at(LEAST_SIZE, &format!("tvs-{what}-smallest"), clicks, tvs)?;
        }
        write_at(LEAST_SIZE, "settings-unsaved", &[settings], &unsaved)?;
        write("settings-files", &[settings], &with_files(&normal))?;
        write("confirmation", &[], &with_question(&computer))?;
        write("without-jetkvm", &[], &computer)?;
        write("settings-without-jetkvm", &[tab(215.0)], &computer)?;
    }
    Ok(())
}

/// Writes the name of the computer at the top and the menu below it, light and dark, to
/// `target/side-window`.
#[test]
#[ignore = "draws on a GPU, for a person to look at"]
fn draw_the_computers() -> eyre::Result<()> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/side-window");
    std::fs::create_dir_all(&directory)?;
    let gpu = Gpu::new(wgpu::Features::empty())?;
    let start = Instant::now();
    let mut snapshot = snapshot(State::Normal, start);
    let on_the_name = [pos2(60.0, 19.0)];
    let long = "build-server-frankfurt-02.internal.example.ts.net";
    let twins = ["office", "studio (192.0.2.21)", "studio (192.0.2.22)"];
    let many: Vec<_> = (1..=30).map(|number| format!("rack-{number:02}")).collect();
    let many: Vec<_> = many.iter().map(String::as_str).collect();
    let three = ["attic", "office", "studio"];
    for (what, size, saved, current) in [
        ("computers", SIZE, &three[..], "office"),
        ("computers-one", SIZE, &["office"], "office"),
        ("computers-typed", SIZE, &three, "192.0.2.90"),
        ("computers-twins", SIZE, &twins, "studio (192.0.2.21)"),
        ("computers-long", SIZE, &[long, "office"], long),
        ("computers-many", LEAST_SIZE, &many, "rack-02"),
    ] {
        snapshot.computers = Arc::new(Computers::for_test(saved, current));
        for (theme, name) in [(egui::Theme::Light, "light"), (egui::Theme::Dark, "dark")] {
            for (clicks, suffix) in [(&[][..], ""), (&on_the_name, "-menu")] {
                let file = directory.join(format!("{name}-{what}{suffix}.png"));
                let mut view = View::new();
                draw(&gpu, &file, size, theme, clicks, |ui, elapsed| {
                    view.show(ui, &snapshot, start + elapsed);
                })?;
            }
        }
    }
    Ok(())
}

/// Writes the top of the window with the button for full screen, light and dark, to `target/side-window`.
#[test]
#[ignore = "draws on a GPU, for a person to look at"]
fn draw_the_full_screen_button() -> eyre::Result<()> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/side-window");
    std::fs::create_dir_all(&directory)?;
    let gpu = Gpu::new(wgpu::Features::empty())?;
    let start = Instant::now();
    let mut snapshot = snapshot(State::Normal, start);
    for (theme, name) in [(egui::Theme::Light, "light"), (egui::Theme::Dark, "dark")] {
        for (what, is_full, clicks) in [
            ("full-screen", false, &[][..]),
            ("full-screen-pointer", false, &[pos2(285.0, 19.0)]),
            ("full-screen-exit", true, &[]),
        ] {
            snapshot.is_full = is_full;
            let file = directory.join(format!("{name}-{what}.png"));
            let mut view = View::new();
            draw(&gpu, &file, SIZE, theme, clicks, |ui, elapsed| {
                view.show(ui, &snapshot, start + elapsed);
            })?;
        }
    }
    Ok(())
}

/// Writes the settings for a computer with several displays, light and dark, to `target/side-window`.
#[test]
#[ignore = "draws on a GPU, for a person to look at"]
fn draw_the_displays() -> eyre::Result<()> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/side-window");
    std::fs::create_dir_all(&directory)?;
    let gpu = Gpu::new(wgpu::Features::empty())?;
    let start = Instant::now();
    let computer = snapshot(State::WithoutJetkvm, start);
    let several = with_displays(&computer, None);
    let missing = with_displays(&computer, Some("Studio Display"));
    let settings = below_header(215.0, 22.0);
    let choice = below_header(200.0, 134.0);
    for (theme, name) in [(egui::Theme::Light, "light"), (egui::Theme::Dark, "dark")] {
        for (what, clicks, snapshot) in [
            ("settings", &[settings][..], &several),
            ("choice", &[settings, choice], &several),
            ("missing", &[settings], &missing),
        ] {
            let file = directory.join(format!("{name}-displays-{what}.png"));
            let mut view = View::new();
            draw(&gpu, &file, SIZE, theme, clicks, |ui, elapsed| {
                view.show(ui, snapshot, start + elapsed);
            })?;
        }
    }
    Ok(())
}

/// Writes the settings just after the user chose 4K, and for a computer whose display is smaller, light and
/// dark, to `target/side-window`.
#[test]
#[ignore = "draws on a GPU, for a person to look at"]
fn draw_the_resolutions() -> eyre::Result<()> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/side-window");
    std::fs::create_dir_all(&directory)?;
    let gpu = Gpu::new(wgpu::Features::empty())?;
    let start = Instant::now();
    let mut large = snapshot(State::WithoutJetkvm, start);
    large.displays = vec![display_of(3840, 2160)];
    large.video.chosen.resolution = Some(DEFAULT_RESOLUTION);
    let mut small = large.clone();
    small.displays = vec![display_of(1920, 1080)];
    large.resolution_pending = true;
    let size = [SIZE[0], 1200];
    let settings = below_header(215.0, 22.0);
    for (theme, name) in [(egui::Theme::Light, "light"), (egui::Theme::Dark, "dark")] {
        for (what, clicks, snapshot) in [
            ("pending", &[settings][..], &large),
            ("choice", &[settings, pos2(200.0, 647.0)], &small),
        ] {
            let file = directory.join(format!("{name}-resolution-{what}.png"));
            let mut view = View::new();
            draw(&gpu, &file, size, theme, clicks, |ui, elapsed| {
                view.show(ui, snapshot, start + elapsed);
            })?;
        }
    }
    Ok(())
}

/// Writes the first tab with every way of the picture, light and dark, to `target/side-window`.
#[test]
#[ignore = "draws on a GPU, for a person to look at"]
fn draw_the_paths() -> eyre::Result<()> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/side-window");
    std::fs::create_dir_all(&directory)?;
    let gpu = Gpu::new(wgpu::Features::empty())?;
    let start = Instant::now();
    let mut long = snapshot(State::Normal, start);
    rename(&mut long, Ok("build-server-frankfurt-02.example.internal"));
    let mut found = snapshot(State::Overheating, start);
    rename(&mut found, Err("192.0.2.50"));
    for (theme, name) in [(egui::Theme::Light, "light"), (egui::Theme::Dark, "dark")] {
        let write = |size, what: &str, snapshot: &Snapshot| {
            let file = directory.join(format!("{name}-path-{what}.png"));
            let mut view = View::new();
            draw(&gpu, &file, size, theme, &[], |ui, elapsed| {
                view.show(ui, snapshot, start + elapsed);
            })
        };
        for (what, snapshot) in &paths(start) {
            write(SIZE, what, snapshot)?;
        }
        write(LEAST_SIZE, "long-name", &long)?;
        write(SIZE, "found", &found)?;
    }
    Ok(())
}
