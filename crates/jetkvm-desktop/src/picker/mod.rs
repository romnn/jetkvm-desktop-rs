//! The window that asks which machine to connect to, when the app starts without one.
//!
//! It shows the connections in the settings file and the machines that [`discovery`] finds, and takes
//! an address too.
//! See [ADR 28](../../../../adr/0028-machines-are-found-by-asking.md).

mod list;
#[cfg(test)]
mod preview;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the protocol that leads to these questions is not there yet"
    )
)]
mod question;

use std::sync::Arc;
use std::time::{Duration, Instant};

use color_eyre::eyre;
use egui::Key;
use futures_util::future::join_all;
use jetkvm_desktop_client::address::AddressError;
use jetkvm_desktop_client::discovery::{self, Kind, Machine};
use tokio::task::AbortHandle;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
use winit::window::Window;

use crate::config::{Config, Known, Target};
use crate::connection::error_chain;
use crate::side::canvas::{Acquired, Canvas};
use crate::side::snapshot::sentence;
use crate::side::theme;
use crate::{UserEvent, graphics};
use list::{Access, Computer, Computers, Pick, View};

const SIZE: LogicalSize<f64> = LogicalSize::new(340.0, 480.0);
const LEAST_SIZE: LogicalSize<f64> = LogicalSize::new(300.0, 340.0);

/// How long the search rests before it looks again.
const PAUSE: Duration = Duration::from_secs(30);

/// How long a frame that found nothing to draw on waits before it tries again.
const RETRY: Duration = Duration::from_millis(100);

/// News of the search.
#[derive(Debug)]
pub enum Finding {
    /// Whether the machine of the connection at this place in the settings answers.
    Connection { index: usize, reachable: bool },
    /// A machine answered.
    Machine(Machine),
    /// Every place was looked at once more.
    Everywhere,
}

/// What comes after an event.
pub enum Next {
    Ask,
    /// The user picked this one.
    Connect(Target),
    /// The user closed the window.
    Quit,
}

/// The window, what it shows, and the search that finds it.
pub struct Picker<'a> {
    config: &'a Config,
    runtime: tokio::runtime::Handle,
    instance: wgpu::Instance,
    machines: Machines,
    view: View,
    window: Option<Open>,
    search: AbortHandle,
}

impl Drop for Picker<'_> {
    fn drop(&mut self) {
        self.search.abort();
    }
}

/// The window while it is open.
struct Open {
    /// Dropped before the window that it draws on.
    canvas: Canvas,
    input: egui_winit::State,
    window: Arc<Window>,
    /// See [`graphics::needs_frame_callbacks`].
    needs_frame_callbacks: bool,
    /// While nothing of it shows, a frame could wait for the display without an end.
    occluded: bool,
}

impl<'a> Picker<'a> {
    pub fn new(
        config: &'a Config,
        runtime: tokio::runtime::Handle,
        instance: wgpu::Instance,
        proxy: EventLoopProxy<UserEvent>,
    ) -> Self {
        let connections = config.connections().unwrap_or_else(|err| {
            tracing::error!("the list leaves out what a code paired: {err:#}");
            Vec::new()
        });
        Self {
            config,
            machines: Machines::new(&connections),
            view: View::default(),
            window: None,
            search: runtime.spawn(search(connections, proxy)).abort_handle(),
            runtime,
            instance,
        }
    }

    /// Opens the window, unless it is open.
    pub fn open(&mut self, event_loop: &ActiveEventLoop) -> eyre::Result<()> {
        if self.window.is_none() {
            self.window = Some(Open::new(event_loop, &self.runtime, &self.instance)?);
        }
        Ok(())
    }

    pub fn close(&mut self) {
        self.window = None;
    }

    /// Draws what egui asked to draw later.
    pub fn redraw(&self) {
        if let Some(open) = &self.window {
            open.window.request_redraw();
        }
    }

    pub fn on_finding(&mut self, finding: Finding) {
        match finding {
            Finding::Connection { index, reachable } => {
                if let Some(connection) = self.machines.connections.get_mut(index) {
                    connection.reachable = Some(reachable);
                }
            }
            Finding::Machine(machine) => self.machines.add(machine),
            Finding::Everywhere => self.machines.searches += 1,
        }
        self.redraw();
    }

    pub fn on_window_event(&mut self, event_loop: &ActiveEventLoop, event: &WindowEvent) -> Next {
        let Some(open) = &mut self.window else {
            return Next::Ask;
        };
        match event {
            WindowEvent::CloseRequested => return Next::Quit,
            WindowEvent::RedrawRequested if open.occluded => return Next::Ask,
            WindowEvent::RedrawRequested => return self.draw(event_loop),
            WindowEvent::Resized(size) => open.canvas.resize(*size),
            WindowEvent::Occluded(occluded) => open.occluded = *occluded,
            _ => {}
        }
        if open.input.on_window_event(&open.window, event).repaint {
            open.window.request_redraw();
        }
        Next::Ask
    }

    fn draw(&mut self, event_loop: &ActiveEventLoop) -> Next {
        let Some(open) = &mut self.window else {
            return Next::Ask;
        };
        let texture = match open.canvas.acquire() {
            Acquired::Texture(texture) => texture,
            Acquired::NotNow => {
                redraw_after(event_loop, RETRY);
                return Next::Ask;
            }
            Acquired::Lost => {
                match self.instance.create_surface(Arc::clone(&open.window)) {
                    Ok(surface) => open.canvas.replace_surface(surface),
                    Err(err) => tracing::warn!(%err, "creating the lost surface again failed"),
                }
                redraw_after(event_loop, RETRY);
                return Next::Ask;
            }
        };
        let input = open.input.take_egui_input(&open.window);
        let context = open.input.egui_ctx().clone();
        let mut picked = None;
        let mut output = context.run_ui(input, |ui| {
            picked = self.view.show(ui, &self.machines.listed());
        });
        let platform = std::mem::take(&mut output.platform_output);
        open.input.handle_platform_output(&open.window, platform);
        if open.needs_frame_callbacks {
            open.window.pre_present_notify();
        }
        redraw_after(event_loop, open.canvas.draw(texture, &context, output));

        // Without a menu bar, nothing else takes these keys on a Mac.
        if context.input(|input| {
            input.modifiers.mac_cmd && (input.key_pressed(Key::Q) || input.key_pressed(Key::W))
        }) {
            return Next::Quit;
        }
        let picked = match picked {
            Some(Pick::Connect(picked)) => picked,
            // Only a computer whose key this viewer knows can be forgotten.
            Some(Pick::Forget(_)) | None => return Next::Ask,
        };
        match self.config.find(&picked) {
            Ok(target) => return Next::Connect(target),
            Err(err) => {
                // Beside the field, what is wrong with the address says it all.
                let reason = match err.downcast_ref::<AddressError>() {
                    Some(err) => err.to_string(),
                    None => error_chain(err.as_ref()),
                };
                self.view.problem = Some(sentence(&reason));
                self.redraw();
            }
        }
        Next::Ask
    }
}

fn redraw_after(event_loop: &ActiveEventLoop, wait: Duration) {
    event_loop.set_control_flow(match Instant::now().checked_add(wait) {
        Some(due) => ControlFlow::WaitUntil(due),
        None => ControlFlow::Wait,
    });
}

impl Open {
    fn new(
        event_loop: &ActiveEventLoop,
        runtime: &tokio::runtime::Handle,
        instance: &wgpu::Instance,
    ) -> eyre::Result<Self> {
        let attributes = Window::default_attributes()
            .with_title(crate::NAME)
            .with_inner_size(SIZE)
            .with_min_inner_size(LEAST_SIZE);
        let window = Arc::new(event_loop.create_window(attributes)?);
        let surface = instance.create_surface(Arc::clone(&window))?;
        let adapter = runtime.block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..wgpu::RequestAdapterOptions::default()
        }))?;
        let canvas = Canvas::create(surface, &adapter, window.inner_size(), runtime)?;
        let context = egui::Context::default();
        theme::dress(&context);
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
        window.request_redraw();
        Ok(Self {
            canvas,
            input,
            needs_frame_callbacks: graphics::needs_frame_callbacks(&adapter, &window),
            window,
            occluded: false,
        })
    }
}

/// The machines to choose from.
#[derive(Debug, Default)]
struct Machines {
    connections: Vec<Connection>,
    /// What was found besides.
    /// None of them goes again, and new ones come last, so that no row moves away under the
    /// pointer.
    found: Vec<Found>,
    /// How many times the search has looked everywhere.
    searches: u32,
}

/// A machine that answered the search.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Found {
    machine: Machine,
    /// How many searches were over when it answered last.
    answered: u32,
}

/// A connection in the settings file.
#[derive(Debug)]
struct Connection {
    known: Known,
    /// Whether its machine answers, once that is known.
    reachable: Option<bool>,
}

impl Machines {
    fn new(connections: &[Known]) -> Self {
        let connections = connections.iter().map(|known| Connection {
            known: known.clone(),
            reachable: None,
        });
        Self {
            connections: connections.collect(),
            ..Self::default()
        }
    }

    /// Takes in a machine that answered, unless it is there already, by its connection or itself.
    fn add(&mut self, machine: Machine) {
        let mut connected = self
            .connections
            .iter()
            .flat_map(|connection| connection.known.addresses());
        let is_known = connected.any(|address| {
            let mut found = std::iter::once(&machine.address).chain(&machine.by_name);
            found.any(|found| address.leads_to(found))
        });
        if is_known {
            return;
        }
        let answered = self.searches;
        let mut found = self.found.iter_mut();
        match found.find(|found| found.machine.address == machine.address) {
            Some(found) => found.answered = answered,
            None => self.found.push(Found { machine, answered }),
        }
    }

    /// Returns what the list shows of them.
    fn listed(&self) -> Computers {
        let saved = self.connections.iter().map(|connection| Computer {
            name: connection.known.name.clone(),
            target: connection.known.name.clone(),
            access: Access::Open,
            reachable: connection.reachable != Some(false),
        });
        let found = self.found.iter().map(|found| Computer {
            name: found.machine.name.clone(),
            target: found.machine.address.to_string(),
            access: match found.machine.kind {
                Kind::JetKvm => Access::JetKvm,
                Kind::Computer => Access::Open,
            },
            reachable: self.answers(found),
        });
        Computers {
            saved: saved.collect(),
            found: found.collect(),
            searching: self.searches == 0,
        }
    }

    /// Whether `found` answered the last whole search, or the one that is under way.
    fn answers(&self, found: &Found) -> bool {
        found.answered + 1 >= self.searches
    }
}

/// Looks for machines again and again, and tells the window what it finds.
async fn search(connections: Vec<Known>, proxy: EventLoopProxy<UserEvent>) {
    let tell = |finding| {
        if proxy.send_event(UserEvent::Search(finding)).is_err() {
            tracing::debug!("a machine was found after the app ended");
        }
    };
    let ask = async |(index, known): (usize, &Known)| {
        let answers = known.addresses().map(discovery::identify);
        let reachable = join_all(answers).await.iter().any(Option::is_some);
        tell(Finding::Connection { index, reachable });
    };
    loop {
        tokio::join!(
            join_all(connections.iter().enumerate().map(ask)),
            discovery::look_around(|machine| tell(Finding::Machine(machine))),
        );
        tell(Finding::Everywhere);
        tokio::time::sleep(PAUSE).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    fn machine(name: &str, address: &str, by_name: &[&str]) -> eyre::Result<Machine> {
        let by_name = by_name.iter().map(|name| name.parse());
        Ok(Machine {
            name: name.into(),
            address: address.parse()?,
            by_name: by_name.collect::<std::result::Result<_, _>>()?,
            kind: if address.ends_with(":8080") {
                Kind::Computer
            } else {
                Kind::JetKvm
            },
            own_name: None,
            key: None,
        })
    }

    /// One connection that may answer, one that does not, and two machines that were found.
    fn machines() -> eyre::Result<Machines> {
        let known = |name: &str, addresses: &[&str]| -> eyre::Result<Known> {
            let addresses = addresses.iter().map(|address| address.parse());
            Ok(Known {
                name: name.into(),
                jetkvm: None,
                computer: addresses.collect::<std::result::Result<_, _>>()?,
                key: None,
            })
        };
        let office = known("office", &["192.0.2.50", "office:8080"])?;
        let attic = known("attic", &["attic.example.ts.net"])?;
        let mut machines = Machines::new(&[office, attic]);
        for connection in machines.connections.iter_mut().skip(1) {
            connection.reachable = Some(false);
        }
        machines.add(machine("lab", "100.64.0.7:8080", &[])?);
        machines.add(machine("192.0.2.77", "192.0.2.77:80", &[])?);
        Ok(machines)
    }

    /// A machine shows once: by its connection if it has one, whichever of its addresses answered,
    /// and in its place when it answers again.
    #[gtest]
    fn a_machine_shows_once() -> eyre::Result<()> {
        let mut machines = machines()?;
        let shown = machines.found.clone();
        assert_that!(shown, len(eq(2)));
        for again in [
            machine(
                "office",
                "100.64.0.9:8080",
                &["office.example.ts.net:8080", "office:8080"],
            )?,
            machine("192.0.2.50", "192.0.2.50:80", &[])?,
            machine(
                "attic",
                "100.64.0.10:8080",
                &["attic.example.ts.net:8080", "attic:8080"],
            )?,
            machine("lab-renamed", "100.64.0.7:8080", &[])?,
        ] {
            machines.add(again);
        }
        expect_that!(machines.found, eq(&shown));
        Ok(())
    }

    /// A machine that a whole search did not reach stays in its place and says so, until it answers
    /// again.
    #[gtest]
    fn a_machine_that_is_gone_says_so() -> eyre::Result<()> {
        let mut machines = machines()?;
        let answers = |machines: &Machines| -> Vec<bool> {
            let found = machines.found.iter();
            found.map(|found| machines.answers(found)).collect()
        };
        let other = || machine("192.0.2.77", "192.0.2.77:80", &[]);

        // The search that found both ends, and only one answers the next.
        machines.searches += 1;
        machines.add(other()?);
        expect_that!(answers(&machines), elements_are![eq(&true), eq(&true)]);
        machines.searches += 1;
        expect_that!(answers(&machines), elements_are![eq(&false), eq(&true)]);

        // Back in the search after that, before it is over
        machines.add(machine("lab", "100.64.0.7:8080", &[])?);
        expect_that!(answers(&machines), elements_are![eq(&true), eq(&true)]);
        Ok(())
    }
}
