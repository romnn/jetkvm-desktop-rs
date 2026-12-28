//! The window that asks which machine to connect to, when the app starts without one.
//! It also pairs with one that this viewer does not know, and forgets one that it does.
//!
//! It shows the connections in the settings file and the machines that [`discovery`] finds, and takes
//! an address too.
//! See [ADR 28](../../../../adr/0028-machines-are-found-by-asking.md).

mod list;
#[cfg(test)]
pub mod preview;

use std::sync::Arc;
use std::time::{Duration, Instant};

use color_eyre::eyre;
use egui::Key;
use futures_util::future::join_all;
use jetkvm_desktop_client::address::{AddressError, DeviceAddress};
use jetkvm_desktop_client::discovery::{self, Kind, Machine};
use jetkvm_desktop_client::pairing::PublicKey;
use tokio::task::AbortHandle;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
use winit::window::Window;

use crate::config::{Config, Listed, Target};
use crate::connection::error_chain;
use crate::pairing::{Before, Forgotten, KnownBy, KnownKey, Partner};
use crate::question::{About, Dialog, Exchange, Outcome, Question};
use crate::route::Whom;
use crate::side::canvas::{Acquired, Canvas};
use crate::side::snapshot::sentence;
use crate::side::theme::{self, Palette};
use crate::{UserEvent, WindowProxy, graphics};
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
    /// The machine of the connection with this name answered.
    Connection(String),
    /// A machine answered.
    Machine(Machine),
    /// Every place was looked at once more.
    Everywhere,
}

/// What comes after an event.
pub enum Next {
    Ask,
    /// The user picked this one.
    Connect(Box<Target>),
    /// The user picked this one, and it was paired for that.
    Paired(Box<Target>),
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
    /// What stands in place of the list, and for which [`Computer::target`].
    dialog: Option<(Dialog, String)>,
    window: Option<Open>,
    proxy: EventLoopProxy<UserEvent>,
    search: Option<AbortHandle>,
}

impl Drop for Picker<'_> {
    fn drop(&mut self) {
        if let Some(search) = &self.search {
            search.abort();
        }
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
        let mut picker = Self {
            config,
            machines: Machines::default(),
            view: View::default(),
            dialog: None,
            window: None,
            search: None,
            proxy,
            runtime,
            instance,
        };
        picker.look_again();
        picker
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
            Finding::Connection(name) => self.machines.on_answer(&name),
            Finding::Machine(machine) => self.machines.add(machine),
            Finding::Everywhere => self.machines.searches += 1,
        }
        self.redraw();
    }

    /// Takes what came of forgetting a computer, and says so where it stays known.
    pub fn on_forgotten(&mut self, outcome: Result<Forgotten, String>) {
        match outcome {
            Ok(Forgotten::Removed) => self.look_again(),
            Ok(Forgotten::Settings { file }) => {
                if let Some((dialog, _)) = &mut self.dialog {
                    let question = Question::Forget(KnownBy::Settings { file });
                    *dialog = Dialog::new(dialog.about().clone(), question);
                }
            }
            Err(reason) => {
                self.dialog = None;
                self.view.problem = Some(sentence(&reason));
            }
        }
        self.redraw();
    }

    /// Goes to the list with the connections there are now, and looks for them.
    fn look_again(&mut self) {
        self.dialog = None;
        let Listed {
            targets, problem, ..
        } = self.config.connections();
        self.machines.problem = problem.map(|err| {
            // What a parser found is several lines, which belong in the log.
            tracing::error!("the paired computers are missing: {err:#}");
            sentence(&err.to_string())
        });
        let search = search(targets.clone(), self.proxy.clone());
        self.machines.connect(targets);
        let search = self.runtime.spawn(search).abort_handle();
        if let Some(before) = self.search.replace(search) {
            before.abort();
        }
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
        let mut outcome = None;
        // egui may run it more than once for a frame.
        let mut output = context.run_ui(input, |ui| match &mut self.dialog {
            Some((dialog, _)) => {
                let palette = Palette::of(ui.ctx().theme());
                ui.painter().rect_filled(ui.max_rect(), 0, palette.surface);
                let begin = |options| {
                    let keyring = self.config.keyring().clone();
                    Exchange::begin(options, keyring, &self.runtime, self.proxy.clone().into())
                };
                outcome = dialog.show(ui.ctx(), &palette, begin).or(outcome.take());
            }
            None => {
                picked = self
                    .view
                    .show(ui, &self.machines.listed())
                    .or(picked.take());
            }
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
        if let Some(outcome) = outcome {
            return self.decide(outcome);
        }
        match picked {
            None => Next::Ask,
            Some(Pick::Connect(target)) => self.connect(&target).map_or(Next::Ask, Next::Connect),
            Some(Pick::Pair(target)) => {
                self.ask(target, Question::pair(None));
                Next::Ask
            }
            Some(Pick::Forget(target)) => {
                let known = self.machines.known(&target);
                let known = known.and_then(|known| known.route.to_computer().whom.key().cloned());
                if let Some(KnownKey { by, .. }) = known {
                    self.ask(target, Question::Forget(by));
                }
                Next::Ask
            }
        }
    }

    /// Returns the machine of the row `target`, or else the one that this text names, or says why there is
    /// none.
    fn connect(&mut self, target: &str) -> Option<Box<Target>> {
        let machine = self.machines.selected(target, self.config);
        self.or_problem(machine.map_or_else(|| self.config.find(target), Ok))
    }

    /// Returns what was `found`, or else says why there is none.
    fn or_problem(&mut self, found: eyre::Result<Target>) -> Option<Box<Target>> {
        let found = found.inspect_err(|err| {
            // Beside the field, what is wrong with the address says it all.
            let reason = match err.downcast_ref::<AddressError>() {
                Some(err) => err.to_string(),
                None => error_chain(err.as_ref()),
            };
            self.view.problem = Some(sentence(&reason));
            self.redraw();
        });
        found.ok().map(Box::new)
    }

    /// Puts `question` about the computer `target` in place of the list.
    fn ask(&mut self, target: String, question: Question) {
        if let Some(about) = self.machines.about(&target) {
            self.dialog = Some((Dialog::new(about, question), target));
            self.redraw();
        }
    }

    /// Goes on with what came of the dialog.
    fn decide(&mut self, outcome: Outcome) -> Next {
        match outcome {
            Outcome::Paired(computer) => {
                let asked = self.dialog.take();
                let saved = asked.and_then(|(_, target)| {
                    let mut saved = self.machines.known(&target)?.clone();
                    saved.route.expect(computer.key);
                    Some(saved)
                });
                let target = saved.unwrap_or_else(|| self.config.just_paired(&computer));
                return Next::Paired(Box::new(target));
            }
            Outcome::Forget => {
                let asked = self.dialog.as_ref();
                let known = asked.and_then(|(_, target)| self.machines.known(target));
                if let Some(known) = known.and_then(|known| known.route.to_computer().whom.key()) {
                    let key = known.key;
                    let keyring = self.config.keyring().clone();
                    let proxy = self.proxy.clone();
                    self.runtime.spawn_blocking(move || {
                        let forgotten = keyring.forget(&key);
                        let outcome = forgotten.map_err(|err| error_chain(err.as_ref()));
                        WindowProxy::from(proxy).tell(UserEvent::Forgotten(outcome));
                    });
                }
            }
            // Only the viewer asks whether to take over.
            Outcome::Cancelled | Outcome::TakeOver => {
                self.dialog = None;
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
    /// Why the connections are not known.
    problem: Option<String>,
    /// How many times the search has looked everywhere, after a certain number of which a machine counts
    /// as gone.
    searches: u32,
}

/// A machine that answered the search.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Found {
    machine: Machine,
    /// Where the same one answered too, the local network first.
    addresses: Vec<DeviceAddress>,
    /// See [`Machines::searches`].
    gone_after: u32,
}

/// A connection that is saved.
#[derive(Debug)]
struct Connection {
    known: Target,
    /// Where a computer says to have its key too, which the connection makes it prove.
    elsewhere: Vec<DeviceAddress>,
    /// See [`Machines::searches`].
    gone_after: u32,
}

impl Machines {
    /// Takes these for the connections there are, which the next search is to find.
    fn connect(&mut self, targets: Vec<Target>) {
        let connections = targets.into_iter().map(|known| Connection {
            known,
            elsewhere: Vec::new(),
            gone_after: self.searches + 1,
        });
        self.connections = connections.collect();
    }

    /// Returns after how many searches a machine is gone that answers now: once a whole one that begins
    /// after this did not reach it.
    fn gone_after(&self) -> u32 {
        self.searches + 2
    }

    /// Takes it that the machine of the connection called `name` answered.
    fn on_answer(&mut self, name: &str) {
        let gone_after = self.gone_after();
        let mut connections = self.connections.iter_mut();
        if let Some(connection) = connections.find(|connection| connection.known.route.name == name)
        {
            connection.gone_after = gone_after;
        }
    }

    /// Takes in a machine that answered, unless it is there already, by its connection or itself.
    fn add(&mut self, machine: Machine) {
        let gone_after = self.gone_after();
        for connection in &mut self.connections {
            let known = &connection.known;
            let is_there = known.route.addresses().any(|address| {
                let mut found = std::iter::once(&machine.address).chain(&machine.by_name);
                found.any(|found| address.leads_to(found))
            });
            let key = known.route.to_computer().whom.key();
            let key = key.map(|known| known.key);
            if !is_same(key, machine.key, is_there) {
                continue;
            }
            if !is_there && !connection.elsewhere.contains(&machine.address) {
                connection.elsewhere.push(machine.address);
            }
            connection.gone_after = gone_after;
            return;
        }
        // The key is what the machine says, which is enough to show it once.
        let mut found = self.found.iter_mut();
        let same = found.find(|found| {
            let is_there = found.addresses.contains(&machine.address);
            is_same(found.machine.key, machine.key, is_there)
        });
        let Some(same) = same else {
            self.found.push(Found {
                addresses: vec![machine.address.clone()],
                machine,
                gone_after,
            });
            return;
        };
        same.gone_after = gone_after;
        if !same.addresses.contains(&machine.address) {
            // Only one in the tailnet has names there.
            let place = if machine.by_name.is_empty() {
                0
            } else {
                same.addresses.len()
            };
            same.addresses.insert(place, machine.address);
        }
    }

    /// Returns the connection called `name`.
    fn known(&self, name: &str) -> Option<&Target> {
        let mut known = self.connections.iter().map(|connection| &connection.known);
        known.find(|known| known.route.name == name)
    }

    /// Returns what the row `target` leads to, with where its computer answered besides.
    fn selected(&self, target: &str, config: &Config) -> Option<Target> {
        let mut connections = self.connections.iter();
        if let Some(connection) = connections.find(|it| it.known.route.name == target) {
            let mut known = connection.known.clone();
            for address in &connection.elsewhere {
                known.route.also_at(address.clone());
            }
            return Some(known);
        }
        let found = self.found.iter().find(|found| found.target() == target)?;
        let is_jetkvm = found.machine.kind == Kind::JetKvm;
        is_jetkvm.then(|| config.jetkvm_at(found.machine.address.clone()))
    }

    /// Returns what a question about the computer `target` of the list needs.
    fn about(&self, target: &str) -> Option<About> {
        if let Some(Target { route, .. }) = self.known(target) {
            let goal = route.to_computer();
            return Some(About {
                name: route.name.clone(),
                partner: Partner {
                    addresses: goal.addresses.clone(),
                    before: Before::Nothing,
                },
            });
        }
        let found = self.found.iter().find(|found| found.target() == target)?;
        Some(About {
            name: found.name(),
            partner: Partner {
                addresses: found.addresses.clone(),
                before: Before::Nothing,
            },
        })
    }

    /// Returns what the list shows of them.
    fn listed(&self) -> Computers {
        let saved = self.connections.iter().map(|connection| Computer {
            name: connection.known.route.name.clone(),
            target: connection.known.route.name.clone(),
            access: match &connection.known.route.to_computer().whom {
                Whom::Computer(Some(_)) => Access::Known,
                Whom::JetKvm | Whom::Anybody | Whom::Unclear(_) => Access::Open,
                Whom::Computer(None) if connection.known.route.direct.is_some() => Access::Open,
                Whom::Computer(None) => Access::Unknown,
            },
            reachable: self.searches < connection.gone_after,
        });
        let found = self.found.iter().map(|found| Computer {
            name: found.name(),
            target: found.target(),
            access: match found.machine.kind {
                Kind::JetKvm => Access::JetKvm,
                Kind::Computer => Access::Unknown,
            },
            reachable: self.searches < found.gone_after,
        });
        Computers {
            saved: saved.collect(),
            found: found.collect(),
            searching: self.searches == 0,
            problem: self.problem.clone(),
        }
    }
}

/// Whether a machine with the key `known` and one that `says` its key are the same.
///
/// Their address decides only where a key is missing, as another machine can have that address later.
fn is_same(known: Option<PublicKey>, says: Option<PublicKey>, is_at_its_address: bool) -> bool {
    match (known, says) {
        (Some(known), Some(says)) => known == says,
        _ => is_at_its_address,
    }
}

impl Found {
    /// Returns what it calls itself, or else its name in the tailnet or its address.
    fn name(&self) -> String {
        let own = self.machine.own_name.as_ref();
        own.map_or_else(|| self.machine.name.clone(), ToString::to_string)
    }

    /// Returns the address that stands for it, which stays the same.
    fn target(&self) -> String {
        self.machine.address.to_string()
    }
}

/// Looks for machines again and again, and tells the window what it finds.
async fn search(connections: Vec<Target>, proxy: EventLoopProxy<UserEvent>) {
    let tell = |finding| {
        if proxy.send_event(UserEvent::Search(finding)).is_err() {
            tracing::debug!("a machine was found after the app ended");
        }
    };
    let ask = async |known: &Target| {
        let answers = known.route.addresses().map(discovery::identify);
        if join_all(answers).await.iter().any(Option::is_some) {
            tell(Finding::Connection(known.route.name.clone()));
        }
    };
    loop {
        tokio::join!(
            join_all(connections.iter().map(ask)),
            discovery::look_around(|machine| tell(Finding::Machine(machine))),
        );
        tell(Finding::Everywhere);
        tokio::time::sleep(PAUSE).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use color_eyre::eyre::OptionExt as _;
    use googletest::prelude::*;
    use indoc::indoc;
    use jetkvm_desktop_client::pairing::{KeyPair, Name};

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

    /// Two connections, one of them with a JetKVM, and two machines that were found.
    fn machines() -> eyre::Result<Machines> {
        let folder = tempfile::tempdir()?;
        let text = indoc! {r#"
            [connections.office]
            address = "192.0.2.50"
            direct = "office"
            [connections.attic]
            direct = "attic.example.ts.net"
        "#};
        let Listed { mut targets, .. } = Config::for_test(text, folder.path())?.connections();
        // The one with a JetKVM first
        targets.reverse();
        let mut machines = Machines::default();
        machines.connect(targets);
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
        let reachable = |machines: &Machines| -> Vec<bool> {
            let Computers { saved, found, .. } = machines.listed();
            let computers = saved.iter().chain(&found);
            computers.map(|computer| computer.reachable).collect()
        };
        let lab = || machine("lab", "100.64.0.7:8080", &[]);
        expect_that!(reachable(&machines), eq(&[true, true, true, true]));

        // The first search ends, and one connection has not answered.
        machines.on_answer("office");
        machines.searches += 1;
        expect_that!(reachable(&machines), eq(&[true, false, true, true]));
        // Only one answers the next.
        machines.add(lab()?);
        machines.searches += 1;
        expect_that!(reachable(&machines), eq(&[false, false, true, false]));
        // Back in the search after that, before it is over
        machines.on_answer("attic");
        expect_that!(reachable(&machines), eq(&[false, true, true, false]));
        Ok(())
    }

    /// A computer that answers in both networks shows once, by the key and the name that it says, and is
    /// paired with in the local network first.
    #[gtest]
    fn a_computer_in_two_networks_shows_once() -> eyre::Result<()> {
        let key = Some(KeyPair::generate().public());
        let says = |machine| Machine {
            own_name: Name::new("studio").ok(),
            key,
            ..machine
        };
        let mut machines = Machines::default();
        machines.add(says(machine("lab", "100.64.0.7:8080", &["lab:8080"])?));
        machines.add(says(machine("192.0.2.30", "192.0.2.30:8080", &[])?));

        let studio = Computer {
            name: "studio".into(),
            target: "100.64.0.7:8080".into(),
            access: Access::Unknown,
            reachable: true,
        };
        expect_that!(machines.listed().found, elements_are![eq(&studio)]);
        let about = machines.about(&studio.target).ok_or_eyre("no computer")?;
        let addresses: Vec<_> = about
            .partner
            .addresses
            .iter()
            .map(ToString::to_string)
            .collect();
        expect_that!(
            addresses,
            elements_are![eq("192.0.2.30:8080"), eq("100.64.0.7:8080")]
        );

        // Another one with the same name is another computer.
        machines.add(Machine {
            own_name: Name::new("studio").ok(),
            ..machine("192.0.2.31", "192.0.2.31:8080", &[])?
        });
        expect_that!(machines.listed().found, len(eq(2)));
        Ok(())
    }

    /// A saved computer asks for a code while its key is not known, unless its JetKVM leads there without
    /// one.
    #[gtest]
    fn a_saved_computer_without_a_key_asks_for_a_code() -> eyre::Result<()> {
        let mut machines = machines()?;
        let access = |machines: &Machines| -> Vec<Access> {
            let saved = machines.listed().saved.into_iter();
            saved.map(|computer| computer.access).collect()
        };
        expect_that!(access(&machines), eq(&[Access::Open, Access::Unknown]));
        for connection in &mut machines.connections {
            connection.known.route.expect(known_key());
        }
        expect_that!(access(&machines), eq(&[Access::Known, Access::Known]));
        Ok(())
    }

    /// A code is for the computer alone, and its JetKVM never gets it.
    #[gtest]
    fn a_code_never_goes_to_a_jetkvm() -> eyre::Result<()> {
        let machines = machines()?;
        let about = machines.about("office").ok_or_eyre("no computer")?;
        let addresses: Vec<_> = about
            .partner
            .addresses
            .iter()
            .map(ToString::to_string)
            .collect();
        expect_that!(addresses, elements_are![eq("office")]);
        Ok(())
    }

    /// A computer that this viewer knows is the same one where it answers besides, and nothing new.
    #[gtest]
    fn a_known_computer_answers_elsewhere() -> eyre::Result<()> {
        let mut machines = machines()?;
        let known = known_key();
        if let Some(attic) = machines.connections.last_mut() {
            attic.known.route.expect(known);
        }
        machines.searches += 1;
        for _ in 0..2 {
            machines.add(Machine {
                key: Some(known),
                ..machine("192.0.2.30", "192.0.2.30:8080", &[])?
            });
        }
        let config = Config::for_test("", tempfile::tempdir()?.path())?;
        let attic = machines.selected("attic", &config);
        let route = attic.ok_or_eyre("no computer")?.route;
        let addresses: Vec<_> = route.addresses().map(ToString::to_string).collect();
        expect_that!(
            addresses,
            elements_are![eq("attic.example.ts.net"), eq("192.0.2.30:8080")]
        );
        let Computers { saved, found, .. } = machines.listed();
        expect_that!(saved.last().map(|attic| attic.reachable), some(eq(true)));
        expect_that!(found, len(eq(2)));
        Ok(())
    }

    /// Where a router gave the address of a known computer to another one, the list has both.
    #[gtest]
    fn an_address_can_belong_to_another_computer_later() -> eyre::Result<()> {
        let says = |key, address: &str| -> eyre::Result<Machine> {
            Ok(Machine {
                key: Some(key),
                ..machine(address, address, &[])?
            })
        };
        let known = known_key();
        let mut machines = machines()?;
        if let Some(attic) = machines.connections.last_mut() {
            attic.known.route.expect(known);
        }
        machines.searches += 1;
        let another = KeyPair::generate().public();
        machines.add(says(another, "attic.example.ts.net:8080")?);
        let Computers { saved, found, .. } = machines.listed();
        expect_that!(saved.last().map(|attic| attic.reachable), some(eq(false)));
        expect_that!(found, len(eq(3)));

        machines.add(says(known, "192.0.2.30:8080")?);
        let Computers { saved, found, .. } = machines.listed();
        expect_that!(saved.last().map(|attic| attic.reachable), some(eq(true)));
        expect_that!(found, len(eq(3)));
        Ok(())
    }

    fn known_key() -> PublicKey {
        KeyPair::generate().public()
    }
}
