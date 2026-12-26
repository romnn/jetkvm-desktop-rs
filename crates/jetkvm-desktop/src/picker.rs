//! The window that asks which machine to connect to, when the app starts without one.
//!
//! It shows the connections in the settings file and the machines that [`discovery`] finds, and
//! takes an address too.

use std::sync::Arc;
use std::time::{Duration, Instant};

use color_eyre::eyre;
use egui::{Align2, CornerRadius, Id, Rect, Sense, Ui, pos2, vec2};
use futures_util::future::join_all;
use jetkvm_desktop_client::address::{AddressError, DeviceAddress};
use jetkvm_desktop_client::discovery::{self, Kind, Machine, Network};
use parking_lot::Mutex;
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::platform::run_on_demand::EventLoopExtRunOnDemand as _;
use winit::window::{Window, WindowId};

use crate::UserEvent;
use crate::config::{Config, Target};
use crate::connection::error_chain;
use crate::side::canvas::{Acquired, Canvas};
use crate::side::snapshot::sentence;
use crate::side::theme::{self, Face, Palette, mix};
use crate::side::view::{INSET, PADDING, TEXT, list, write, write_short};

const SIZE: LogicalSize<f64> = LogicalSize::new(340.0, 480.0);
const LEAST_SIZE: LogicalSize<f64> = LogicalSize::new(300.0, 260.0);

/// The height of the part with the field for an address, below the machines.
const FOOTER_HEIGHT: f32 = 68.0;

/// How long the search rests before it looks again.
const PAUSE: Duration = Duration::from_secs(30);

/// How long a frame that found nothing to draw on waits before it tries again.
const RETRY: Duration = Duration::from_millis(100);

/// Asks the user which machine to connect to; `None` when they closed the window instead.
///
/// # Errors
///
/// Fails when the window cannot be opened or drawn.
pub fn pick(
    event_loop: &mut EventLoop<UserEvent>,
    config: &Config,
    runtime: &tokio::runtime::Handle,
) -> eyre::Result<Option<Target>> {
    let mut picker = Picker {
        config,
        runtime,
        state: State::Starting,
    };
    event_loop.run_app_on_demand(&mut picker)?;
    match picker.state {
        State::Ended(result) => result,
        State::Starting | State::Asking(_) => Ok(None),
    }
}

struct Picker<'a> {
    config: &'a Config,
    runtime: &'a tokio::runtime::Handle,
    state: State,
}

enum State {
    Starting,
    Asking(Box<Asking>),
    /// With the machine the user picked, if they did.
    Ended(eyre::Result<Option<Target>>),
}

/// The window while it is open.
struct Asking {
    /// Dropped before the window that it draws on.
    canvas: Canvas,
    input: egui_winit::State,
    window: Arc<Window>,
    view: View,
    machines: Arc<Mutex<Machines>>,
    search: AbortHandle,
}

impl Drop for Asking {
    fn drop(&mut self) {
        self.search.abort();
    }
}

impl ApplicationHandler<UserEvent> for Picker<'_> {
    fn new_events(&mut self, _event_loop: &ActiveEventLoop, cause: StartCause) {
        // What egui asked to draw later is due.
        if let (StartCause::ResumeTimeReached { .. }, State::Asking(asking)) = (cause, &self.state)
        {
            asking.window.request_redraw();
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if matches!(self.state, State::Starting) {
            match Asking::open(event_loop, self.config, self.runtime) {
                Ok(asking) => self.state = State::Asking(Box::new(asking)),
                Err(err) => self.end(event_loop, Err(err)),
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let State::Asking(asking) = &mut self.state else {
            return;
        };
        match event {
            WindowEvent::CloseRequested => self.end(event_loop, Ok(None)),
            WindowEvent::RedrawRequested => {
                let (picked, wait) = match asking.draw() {
                    Ok(drawn) => drawn,
                    Err(err) => return self.end(event_loop, Err(err)),
                };
                event_loop.set_control_flow(match Instant::now().checked_add(wait) {
                    Some(due) => ControlFlow::WaitUntil(due),
                    None => ControlFlow::Wait,
                });
                match picked.map(|target| self.config.find(&target)) {
                    Some(Ok(target)) => self.end(event_loop, Ok(Some(target))),
                    Some(Err(err)) => {
                        // Beside the field, what is wrong with the address says it all.
                        let reason = match err.downcast_ref::<AddressError>() {
                            Some(err) => err.to_string(),
                            None => error_chain(err.as_ref()),
                        };
                        asking.view.problem = Some(sentence(&reason));
                        asking.window.request_redraw();
                    }
                    None => {}
                }
            }
            event => {
                if let WindowEvent::Resized(size) = event {
                    asking.canvas.resize(size);
                }
                if asking.input.on_window_event(&asking.window, &event).repaint {
                    asking.window.request_redraw();
                }
            }
        }
    }
}

impl Picker<'_> {
    /// Closes the window with what came of it.
    fn end(&mut self, event_loop: &ActiveEventLoop, picked: eyre::Result<Option<Target>>) {
        self.state = State::Ended(picked);
        event_loop.exit();
    }
}

impl Asking {
    fn open(
        event_loop: &ActiveEventLoop,
        config: &Config,
        runtime: &tokio::runtime::Handle,
    ) -> eyre::Result<Self> {
        let attributes = Window::default_attributes()
            .with_title("JetKVM")
            .with_inner_size(SIZE)
            .with_min_inner_size(LEAST_SIZE);
        let window = Arc::new(event_loop.create_window(attributes)?);
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let surface = instance.create_surface(Arc::clone(&window))?;
        let adapter = runtime.block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..wgpu::RequestAdapterOptions::default()
        }))?;
        let canvas = Canvas::create(surface, &adapter, window.inner_size(), runtime)?;
        let context = egui::Context::default();
        context.set_fonts(theme::fonts());
        #[expect(
            clippy::cast_possible_truncation,
            reason = "display scale factors are small numbers"
        )]
        let input = egui_winit::State::new(
            context,
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            window.theme(),
            None,
        );
        let connections = config.connections();
        let machines = Arc::new(Mutex::new(Machines::new(&connections)));
        let search = runtime.spawn(search(
            connections,
            Arc::clone(&machines),
            Arc::clone(&window),
        ));
        window.request_redraw();
        Ok(Self {
            canvas,
            input,
            window,
            view: View::default(),
            machines,
            search: search.abort_handle(),
        })
    }

    /// Draws the window; returns the machine the user picked, and how long the next frame can
    /// wait.
    fn draw(&mut self) -> eyre::Result<(Option<String>, Duration)> {
        let texture = match self.canvas.acquire() {
            Acquired::Texture(texture) => texture,
            Acquired::NotNow => return Ok((None, RETRY)),
            Acquired::Lost => eyre::bail!("the window lost its surface"),
        };
        let input = self.input.take_egui_input(&self.window);
        let context = self.input.egui_ctx().clone();
        let machines = self.machines.lock().clone();
        let mut picked = None;
        let mut output = context.run_ui(input, |ui| {
            picked = self.view.show(ui, &machines);
        });
        let platform = std::mem::take(&mut output.platform_output);
        self.input.handle_platform_output(&self.window, platform);
        let wait = self.canvas.draw(texture, &context, output);
        Ok((picked, wait))
    }
}

/// A connection in the settings file.
#[derive(Debug, Clone)]
pub struct Known {
    pub name: String,
    /// Where its machine is asked whether it is there: its JetKVM, and then the computer itself.
    pub addresses: Vec<DeviceAddress>,
}

/// The machines to choose from.
#[derive(Debug, Clone, Default)]
struct Machines {
    /// The connections, and whether each one's machine answers, once that is known.
    connections: Vec<(Known, Option<bool>)>,
    /// What was found besides, in the order it answered, so that no row moves away under the
    /// pointer.
    found: Vec<Machine>,
    /// Whether the search has looked everywhere once.
    searched: bool,
}

impl Machines {
    fn new(connections: &[Known]) -> Self {
        Self {
            connections: connections
                .iter()
                .map(|known| (known.clone(), None))
                .collect(),
            ..Self::default()
        }
    }

    /// Takes in a machine that answered, unless it is there already, by its connection or itself.
    fn add(&mut self, machine: &Machine) {
        let mut known = self
            .connections
            .iter()
            .flat_map(|(known, _)| &known.addresses);
        if !known.any(|address| *address == machine.address) && !self.found.contains(machine) {
            self.found.push(machine.clone());
        }
    }
}

/// Looks for machines again and again, and has the window show each change.
async fn search(connections: Vec<Known>, machines: Arc<Mutex<Machines>>, window: Arc<Window>) {
    let change = |change: &mut dyn FnMut(&mut Machines)| {
        change(&mut machines.lock());
        window.request_redraw();
    };
    loop {
        let (found, mut answers) = mpsc::unbounded_channel();
        let look = async move { discovery::search(&found).await };
        let take = async {
            let mut answered = Vec::new();
            while let Some(machine) = answers.recv().await {
                change(&mut |machines| machines.add(&machine));
                answered.push(machine);
            }
            // The others are gone.
            change(&mut |machines| {
                machines.found.retain(|machine| answered.contains(machine));
                machines.searched = true;
            });
        };
        let ask = async |(index, known): (usize, &Known)| {
            let mut answers = false;
            for address in &known.addresses {
                answers = answers || discovery::identify(address).await.is_some();
            }
            change(&mut |machines| {
                if let Some((_, reachable)) = machines.connections.get_mut(index) {
                    *reachable = Some(answers);
                }
            });
        };
        tokio::join!(
            look,
            take,
            join_all(connections.iter().enumerate().map(ask))
        );
        tokio::time::sleep(PAUSE).await;
    }
}

/// What the window remembers between frames.
#[derive(Debug, Clone, Default)]
struct View {
    /// The address the user typed.
    typed: String,
    /// What is wrong with the last one.
    problem: Option<String>,
    /// Whether the field was given the keyboard, which it gets first.
    focused: bool,
}

impl View {
    /// Draws the window, and returns the name or address of the machine the user picked.
    fn show(&mut self, ui: &mut Ui, machines: &Machines) -> Option<String> {
        let palette = Palette::of(ui.ctx().theme());
        let window = ui.max_rect();
        ui.painter()
            .rect_filled(window, CornerRadius::ZERO, palette.surface);
        let (above, footer) = window.split_top_bottom_at_y(window.bottom() - FOOTER_HEIGHT);
        let mut picked = None;
        ui.scope_builder(egui::UiBuilder::new().max_rect(above), |ui| {
            ui.set_clip_rect(above);
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| picked = choose(ui, machines, &palette));
        });
        picked.or_else(|| self.address(ui, footer, &palette))
    }

    /// Draws the field for an address in `footer`; returns the address once the user entered it.
    fn address(&mut self, ui: &mut Ui, footer: Rect, palette: &Palette) -> Option<String> {
        let rect = Rect::from_min_size(
            footer.min + vec2(INSET, 8.0),
            vec2(footer.width() - 2.0 * INSET, 34.0),
        );
        ui.painter()
            .rect_filled(rect, CornerRadius::same(10), palette.raised);
        let hint = egui::RichText::new("Address").color(palette.quiet);
        let field = egui::TextEdit::singleline(&mut self.typed)
            .id(Id::unique("address"))
            .frame(egui::Frame::NONE)
            .font(egui::FontId::proportional(TEXT))
            .text_color(palette.ink)
            .align(Align2::LEFT_CENTER)
            .hint_text(hint);
        let inside = egui::UiBuilder::new().max_rect(rect.shrink2(vec2(PADDING, 0.0)));
        let response = ui
            .new_child(inside)
            .add_sized(rect.shrink2(vec2(PADDING, 0.0)).size(), field);
        if !std::mem::replace(&mut self.focused, true) {
            response.request_focus();
        }
        if response.changed() {
            self.problem = None;
        }
        if let Some(problem) = &self.problem {
            let below = pos2(rect.left() + PADDING, rect.bottom() + 12.0);
            write_short(
                ui,
                below,
                problem,
                rect.width() - PADDING,
                palette.trouble_ink,
            );
        }
        let entered =
            response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        if entered {
            // Back to the field, where the address is corrected if it is wrong.
            self.focused = false;
        }
        (entered && !self.typed.trim().is_empty()).then(|| self.typed.trim().to_owned())
    }
}

/// Draws the machines, and returns the name or address of the one the user picked.
fn choose(ui: &mut Ui, machines: &Machines, palette: &Palette) -> Option<String> {
    let mut picked = None;
    let connections: Vec<_> = machines
        .connections
        .iter()
        .map(|(known, reachable)| Row {
            name: &known.name,
            state: match reachable {
                Some(false) => "Not reachable",
                Some(true) | None => "",
            },
            target: known.name.clone(),
        })
        .collect();
    let found = |network| -> Vec<_> {
        let machines = machines.found.iter();
        machines
            .filter(|machine| machine.network == network)
            .map(|machine| Row {
                name: &machine.name,
                state: match machine.kind {
                    Kind::JetKvm => "JetKVM",
                    Kind::Computer => "Computer",
                },
                target: machine.address.to_string(),
            })
            .collect()
    };
    let nothing = connections.is_empty() && machines.found.is_empty();
    for (title, rows) in [
        ("Connections", connections),
        ("Tailnet", found(Network::Tailnet)),
        ("Local network", found(Network::Local)),
    ] {
        if rows.is_empty() {
            continue;
        }
        let frames = list(ui, title, rows.len(), palette);
        for (row, frame) in rows.into_iter().zip(frames) {
            if row.show(ui, frame, palette) {
                picked = Some(row.target);
            }
        }
    }
    let hint = match (machines.searched, nothing) {
        (false, _) => "Looking for machines…",
        (true, true) => "No machine found. Enter its address below.",
        (true, false) => return picked,
    };
    // Below the machines, or in the middle of what is empty.
    let height = if nothing { ui.available_height() } else { 40.0 };
    let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let (at, anchor) = (line.center(), Align2::CENTER_CENTER);
    write(ui, at, anchor, hint, Face::Regular, 12.0, palette.quiet);
    picked
}

/// A machine to choose.
struct Row<'a> {
    name: &'a str,
    /// What is worth knowing about it.
    state: &'a str,
    /// What it is found by in the settings.
    target: String,
}

impl Row<'_> {
    /// Draws the machine in `frame`; returns whether the user picked it.
    fn show(&self, ui: &Ui, frame: Rect, palette: &Palette) -> bool {
        let id = Id::unique(("machine", &self.target));
        let whole = frame.expand2(vec2(PADDING, 0.0));
        let response = ui.interact(whole, id, Sense::click());
        let chosen = response.hovered() || response.has_focus();
        let shade = ui.ctx().animate_bool_with_time(id, chosen, 0.12);
        let highlight = whole.shrink2(vec2(4.0, 3.0));
        let fill = mix(palette.raised, palette.hovered, shade);
        ui.painter()
            .rect_filled(highlight, CornerRadius::same(7), fill);
        write_short(
            ui,
            frame.left_center(),
            self.name,
            frame.width() * 0.68,
            palette.ink,
        );
        write(
            ui,
            frame.right_center(),
            Align2::RIGHT_CENTER,
            self.state,
            Face::Regular,
            TEXT,
            palette.quiet,
        );
        response.clicked()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::side::preview::draw;
    use googletest::prelude::*;
    use jetkvm_desktop_offscreen::Gpu;
    use std::path::Path;

    fn machine(name: &str, address: &str, network: Network) -> eyre::Result<Machine> {
        Ok(Machine {
            name: name.into(),
            address: address.parse()?,
            kind: if address.ends_with(":8080") {
                Kind::Computer
            } else {
                Kind::JetKvm
            },
            network,
        })
    }

    /// One connection that answers, one that does not, and two machines that were found.
    fn machines() -> eyre::Result<Machines> {
        let known = |name: &str, addresses: &[&str]| -> eyre::Result<Known> {
            let addresses = addresses.iter().map(|address| address.parse());
            Ok(Known {
                name: name.into(),
                addresses: addresses.collect::<std::result::Result<_, _>>()?,
            })
        };
        let office = known("office", &["192.0.2.50", "office.example.ts.net:8080"])?;
        let mut machines = Machines::new(&[office, known("attic", &["192.0.2.60"])?]);
        for (_, reachable) in machines.connections.iter_mut().skip(1) {
            *reachable = Some(false);
        }
        machines.add(&machine(
            "lab",
            "lab.example.ts.net:8080",
            Network::Tailnet,
        )?);
        machines.add(&machine("192.0.2.77", "192.0.2.77", Network::Local)?);
        Ok(machines)
    }

    /// A machine shows once: by its connection if it has one, whichever of its addresses answered.
    #[gtest]
    fn a_machine_shows_once() -> eyre::Result<()> {
        let mut machines = machines()?;
        let found = machines.found.clone();
        for again in [
            machine("office", "office.example.ts.net:8080", Network::Tailnet)?,
            machine("192.0.2.50", "192.0.2.50", Network::Local)?,
            machine("lab", "lab.example.ts.net:8080", Network::Tailnet)?,
        ] {
            machines.add(&again);
        }
        expect_that!(machines.found, eq(&found));
        Ok(())
    }

    /// Writes the window's states, light and dark, to `target/picker`.
    #[test]
    #[ignore = "draws on a GPU, for a person to look at"]
    fn draw_the_picker() -> eyre::Result<()> {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/picker");
        std::fs::create_dir_all(&directory)?;
        let gpu = Gpu::new(wgpu::Features::empty())?;
        let mut searched = machines()?;
        searched.searched = true;
        let nothing = Machines {
            searched: true,
            ..Machines::default()
        };
        let refused = View {
            typed: "https://office".into(),
            problem: Some("The client reaches devices over http, not https.".into()),
            focused: false,
        };
        for (theme, name) in [(egui::Theme::Light, "light"), (egui::Theme::Dark, "dark")] {
            for (state, view, machines) in [
                ("searching", View::default(), &Machines::default()),
                ("some", View::default(), &machines()?),
                ("all", View::default(), &searched),
                ("nothing", View::default(), &nothing),
                ("refused", refused.clone(), &searched),
            ] {
                let file = directory.join(format!("{name}-{state}.ppm"));
                let (mut view, size) = (view, vec2(340.0, 480.0));
                draw(&gpu, &file, theme, size, &[], |ui, _| {
                    view.show(ui, machines);
                })?;
            }
        }
        Ok(())
    }
}
