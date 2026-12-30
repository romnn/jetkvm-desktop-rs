//! The window that asks which machine to connect to, when the app starts without one or the user leaves
//! the one they had.
//! It also pairs with one that this viewer does not know, and forgets one that it does.
//! Beside a viewer, it shows only the machines that its menu has not.
//!
//! It shows the connections in the settings file and the machines that [`discovery`] finds, and takes
//! an address too.
//! See [ADR 28](../../../../adr/0028-machines-are-found-by-asking.md).

mod list;
mod machines;
#[cfg(test)]
pub mod preview;

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use color_eyre::eyre;
use egui::{FullOutput, Key};
use futures_util::future::join_all;
use jetkvm_desktop_client::address::{AddressError, DeviceAddress};
use jetkvm_desktop_client::discovery::{self, Machine};
use parking_lot::Mutex;
use tokio::sync::Notify;
use tokio::task::AbortHandle;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, WindowId};

use crate::app::after;
use crate::clipboard::{Asked, Fields, LocalClipboard};
use crate::computers::Computers;
use crate::config::{Config, Identity, Listed, Reader, Target};
use crate::connection::{brief, error_chain};
use crate::drawing::{Artist, Drawing, FRAME, Frame, Gate};
use crate::graphics::{Devices, Role};
use crate::native::{self, Facts};
use crate::pairing::{Before, KnownBy, KnownKey, PairedComputer, Partner};
use crate::placement::Screen;
use crate::question::{Dialog, Forgetting, Outcome, Question, Work};
use crate::side::snapshot::sentence;
use crate::side::theme::{self, Palette};
use crate::tasks::Tasks;
use crate::unfinished::Unfinished;
use crate::{UserEvent, WindowProxy};
pub use list::NOT_REACHABLE;
use list::{Pick, View};
use machines::{Machines, Selected};

const SIZE: LogicalSize<f64> = LogicalSize::new(340.0, 480.0);
const LEAST_SIZE: LogicalSize<f64> = LogicalSize::new(300.0, 340.0);

/// How long the search rests before it looks again, at first and at most.
///
/// It rests twice as long each time, as the list can stay open for days, until the user comes back to it.
const FIRST_PAUSE: Duration = Duration::from_secs(30);
const LONGEST_PAUSE: Duration = Duration::from_hours(1);

/// News of the search.
#[derive(Debug)]
pub enum Finding {
    /// A machine answered.
    Machine(Machine),
    /// Every place was looked at once more.
    Everywhere,
}

/// What comes after an event.
pub enum Next {
    Ask,
    Connect(Box<Selection>),
    /// The user closed the window.
    Close,
}

/// The machine that the user picked.
#[derive(Debug)]
pub struct Selection {
    pub target: Target,
    /// Whether it was paired for that.
    pub just_paired: bool,
}

impl Selection {
    pub fn of(target: Target) -> Self {
        Self {
            target,
            just_paired: false,
        }
    }
}

/// What the window is for.
#[derive(Debug)]
pub enum Purpose {
    /// To begin with any machine, first of all the one that the user has left, if there is one.
    Start { left: Option<Target> },
    /// To add a machine, beside the viewer of the `current` one.
    Add { current: Target },
}

impl Purpose {
    /// Returns the machine that is connected or was so last.
    fn recent(&self) -> Option<&Target> {
        match self {
            Self::Start { left } => left.as_ref(),
            Self::Add { current } => Some(current),
        }
    }
}

/// The window, what it shows, and the search that finds it.
pub struct Picker {
    purpose: Purpose,
    config: Arc<Config>,
    /// Those that the settings and the pairings have, for the menu bar.
    computers: Arc<Computers>,
    /// The search, and what the user has done with a computer.
    tasks: Tasks,
    devices: Rc<Devices>,
    clipboard: LocalClipboard,
    machines: Machines,
    view: View,
    intent: Intent,
    reader: Reader,
    window: Option<Open>,
    /// When the window has to be drawn again without anything happening before, if ever.
    redraw_at: Option<Instant>,
    proxy: WindowProxy,
    search: Option<AbortHandle>,
    /// Tells the search that the user has come back to the window.
    returned: Arc<Notify>,
}

/// A question about a computer of the list.
struct Asking {
    dialog: Dialog,
    /// Keeps the code that the user copies for it from every computer.
    #[expect(dead_code, reason = "held, never read: the end of it is what counts")]
    code: Option<Asked>,
    /// The connection that the computer is paired for, unless the pairing makes a new one.
    target: Option<Box<Target>>,
}

/// Only the latest choice can open a computer when a reading finishes.
enum Intent {
    List(Option<Waiting>),
    Asking(Box<Asking>),
}

impl Intent {
    /// A reading that a question overtook only renews the list.
    fn take_waiting(&mut self) -> Option<Waiting> {
        match self {
            Self::List(choice) => choice.take(),
            Self::Asking(_) => None,
        }
    }

    fn ask(&mut self, dialog: Dialog, code: Option<Asked>, target: Option<Box<Target>>) {
        *self = Self::Asking(Box::new(Asking {
            dialog,
            code,
            target,
        }));
    }
}

enum Waiting {
    /// They typed this name or address.
    Typed(String),
    /// They paired this computer, for the connection of this target if there is one.
    Paired(PairedComputer, Option<Box<Target>>),
}

/// The window while it is open.
struct Open {
    access: accesskit_winit::Adapter,
    reader: bool,
    drawing: Drawing,
    fields: Fields,
    painted: Arc<Mutex<Option<Painted>>>,
    facts: Facts,
}

/// The list can close before its drawing thread presents the report.
#[derive(Debug)]
struct Report {
    text: String,
    shown: AtomicBool,
}

impl Report {
    fn is_shown(&self) -> bool {
        self.shown.load(Ordering::Relaxed)
    }

    fn unseen(&self) -> Option<String> {
        (!self.is_shown()).then(|| self.text.clone())
    }
}

/// The newest shapes and the report they contain, if any.
#[derive(Default)]
struct Painted {
    output: FullOutput,
    report: Option<Arc<Report>>,
}

impl Drop for Painted {
    fn drop(&mut self) {
        // egui requires that whoever leaves changes undone says so.
        self.output.textures_delta.clear();
    }
}

/// Draws what is [`Painted`].
struct Painter {
    context: egui::Context,
    painted: Arc<Mutex<Option<Painted>>>,
    drawn: Option<Arc<Report>>,
}

impl Artist for Painter {
    fn is_ready(&self) -> bool {
        self.painted.lock().is_some()
    }

    fn draw(&mut self) -> Frame {
        let mut painted = self.painted.lock();
        let Painted { output, report } = painted.get_or_insert_default();
        self.drawn = report.take();
        Frame {
            context: self.context.clone(),
            // The shapes stay for a frame that only the system wants, as after a change of the size.
            output: FullOutput {
                textures_delta: std::mem::take(&mut output.textures_delta),
                shapes: output.shapes.clone(),
                pixels_per_point: output.pixels_per_point,
                ..FullOutput::default()
            },
        }
    }

    fn presented(&mut self) {
        if let Some(report) = self.drawn.take() {
            report.shown.store(true, Ordering::Relaxed);
        }
    }
}

impl Picker {
    pub fn new(
        purpose: Purpose,
        config: Arc<Config>,
        tasks: Tasks,
        devices: Rc<Devices>,
        clipboard: LocalClipboard,
        proxy: WindowProxy,
    ) -> Self {
        let mut picker = Self {
            purpose,
            config,
            computers: Arc::default(),
            machines: Machines::default(),
            view: View::default(),
            intent: Intent::List(None),
            reader: Reader::default(),
            window: None,
            redraw_at: None,
            search: None,
            returned: Arc::default(),
            proxy,
            tasks,
            devices,
            clipboard,
        };
        let recent = picker.list();
        match picker.purpose {
            Purpose::Add { .. } => picker.read_again(),
            Purpose::Start { .. } => {
                // Enter leads back to the computer, also when the reading first found its saved entry.
                picker.view.chosen = recent.and_then(|identity| picker.machines.row_of(&identity));
                picker.search();
            }
        }
        picker
    }

    /// Opens the window, unless it is open, on the screen where the `last` one was.
    pub fn open(&mut self, event_loop: &ActiveEventLoop, last: Option<Screen>) -> eyre::Result<()> {
        if self.window.is_none() {
            let title = match self.purpose {
                Purpose::Start { .. } => crate::NAME,
                Purpose::Add { .. } => "Add Computer",
            };
            self.window = Some(Open::new(event_loop, &self.devices, title, last)?);
            self.redraw();
        }
        Ok(())
    }

    /// Brings the window to the front, whose field takes what the user types.
    pub fn focus(&self) {
        if let Some(open) = &self.window {
            open.drawing.window.set_minimized(false);
            open.drawing.window.focus_window();
        }
    }

    /// Returns the screen that shows the window.
    pub fn screen(&self) -> Option<Screen> {
        Screen::of(&self.window.as_ref()?.drawing.window)
    }

    /// Whether the window has this `id`.
    pub fn is(&self, id: WindowId) -> bool {
        self.window
            .as_ref()
            .is_some_and(|open| open.drawing.id() == id)
    }

    /// Forgets the window, whose thread has ended.
    pub fn lose_window(&mut self) {
        self.window = None;
    }

    /// Returns what the settings say.
    pub fn config(&self) -> &Arc<Config> {
        &self.config
    }

    /// Takes the window off the screen, and returns what ends the search and whatever else was begun here.
    pub fn leave(self) -> (Unfinished, Tasks) {
        let unfinished = Unfinished {
            previous: self.view.report.as_deref().and_then(Report::unseen),
            ..Unfinished::default()
        };
        (unfinished, self.tasks)
    }

    /// Returns the computers for the menu bar.
    pub fn computers(&self) -> &Arc<Computers> {
        &self.computers
    }

    /// Returns when the window has to be drawn again without anything happening before, if ever.
    pub fn redraw_at(&self) -> Option<Instant> {
        self.redraw_at
    }

    /// Has the window drawn once all that has happened by now is taken in.
    pub fn redraw(&mut self) {
        self.redraw_at = Some(Instant::now());
    }

    pub fn on_finding(&mut self, finding: Finding) {
        match finding {
            Finding::Machine(machine) => self.machines.add(machine),
            Finding::Everywhere => self.machines.searches += 1,
        }
        self.redraw();
    }

    /// Reads the settings and the paired computers again, for [`Self::on_read`].
    pub fn read_again(&mut self) {
        self.reader
            .begin(&self.config, &mut self.tasks, &self.proxy);
    }

    /// Shows the connections there are now, and goes on with what waited for them.
    pub fn on_read(&mut self, number: u64, config: Result<Arc<Config>, String>) -> Next {
        if !self.reader.is_last(number) {
            return Next::Ask;
        }
        self.redraw();
        let waiting = self.intent.take_waiting();
        match config {
            Ok(config) => {
                self.config = config;
                self.list();
            }
            Err(reason) => {
                self.view.problem = Some(reason);
                if self.search.is_none() {
                    self.search();
                }
                return Next::Ask;
            }
        }
        self.search();
        let found = match waiting {
            None => return Next::Ask,
            Some(Waiting::Typed(text)) => self.config.find(&text).map(Selection::of),
            Some(Waiting::Paired(computer, target)) => {
                let target =
                    target.and_then(|target| self.config.recognize(&target, &computer.key));
                let target = target.map_or_else(|| self.config.just_paired(&computer), Ok);
                target.map(|target| Selection {
                    target,
                    just_paired: true,
                })
            }
        };
        match found {
            Ok(selection) => return Next::Connect(Box::new(selection)),
            Err(err) => {
                // Beside the field, what is wrong with the address says it all.
                let reason = match err.downcast_ref::<AddressError>() {
                    Some(err) => err.to_string(),
                    None => error_chain(err.as_ref()),
                };
                self.view.problem = Some(sentence(&reason));
            }
        }
        Next::Ask
    }

    /// Lists the connections in memory and returns the identity of the last computer.
    ///
    /// A question that stands keeps its own computer.
    fn list(&mut self) -> Option<Identity> {
        let listed = self.config.connections();
        let recent = self.purpose.recent();
        let recent = recent.and_then(|recent| self.config.renew(recent));
        let identity = recent.as_ref().map(|target| target.identity.clone());
        let recent = recent.filter(|recent| listed.entry(&recent.identity).is_none());
        let Listed {
            targets,
            paired,
            problem,
        } = listed;
        self.computers = Arc::new(Computers::of(&targets, None));
        self.machines.problem = problem.map(|err| {
            // What a parser found is several lines, which belong in the log.
            tracing::error!("the paired computers are missing: {err:#}");
            sentence(&brief(err))
        });
        self.machines.connect(targets, &paired, recent);
        identity
    }

    fn search(&mut self) {
        let search = search(
            self.machines.addresses(),
            Arc::clone(&self.returned),
            self.proxy.clone(),
        );
        let search = self.tasks.spawn(search);
        if let Some(before) = self.search.replace(search) {
            before.abort();
        }
    }

    pub fn on_access(&mut self, event: accesskit_winit::WindowEvent) {
        use accesskit_winit::WindowEvent;
        if let Some(open) = &mut self.window {
            match event {
                WindowEvent::InitialTreeRequested => {
                    open.reader = true;
                    open.fields.input.egui_ctx().enable_accesskit();
                }
                WindowEvent::AccessibilityDeactivated => {
                    open.reader = false;
                    open.fields.input.egui_ctx().disable_accesskit();
                }
                WindowEvent::ActionRequested(request) => open
                    .fields
                    .input
                    .egui_input_mut()
                    .events
                    .push(egui::Event::AccessKitActionRequest(request)),
            }
            self.redraw();
        }
    }

    /// Takes an event of the window; returns whether the user closed it.
    pub fn on_window_event(&mut self, event: &WindowEvent) -> Next {
        let Some(open) = &mut self.window else {
            return Next::Ask;
        };
        open.access.process_event(&open.drawing.window, event);
        open.facts.take(event);
        let mut redraws = false;
        match event {
            WindowEvent::CloseRequested => return Next::Close,
            WindowEvent::RedrawRequested => redraws = open.drawing.on_redraw(),
            WindowEvent::Resized(_) | WindowEvent::Occluded(_) => {
                // Only a fresh layout can wake the drawing thread after the window returns.
                if open.facts.drawable_size().is_none() {
                    open.drawing.gate.put_size(None);
                } else {
                    redraws = true;
                }
            }
            // A search that is under way goes on.
            WindowEvent::Focused(true) => self.returned.notify_waiters(),
            _ => {}
        }
        // egui answers every redraw with a request for the next.
        if !matches!(event, WindowEvent::RedrawRequested) {
            let window = &open.drawing.window;
            redraws |= open
                .fields
                .on_event(&self.clipboard, window, event, &self.proxy);
        }
        if redraws {
            self.redraw();
        }
        Next::Ask
    }

    /// Draws the window if that is due, and returns what the user did there.
    pub fn draw_if_due(&mut self) -> Next {
        if self
            .redraw_at
            .take_if(|due| *due <= Instant::now())
            .is_none()
        {
            return Next::Ask;
        }
        let Some(open) = self
            .window
            .as_mut()
            .filter(|open| open.reader || open.facts.drawable_size().is_some())
        else {
            return Next::Ask;
        };
        let window = &open.drawing.window;
        let input = open.fields.take(window);
        let context = open.fields.input.egui_ctx().clone();
        let mut picked = None;
        let mut outcome = None;
        let mut computers = self.machines.listed();
        if let Purpose::Add { .. } = self.purpose {
            computers = computers.without_known();
        }
        // egui may run it more than once for a frame.
        let mut output = context.run_ui(input, |ui| match &mut self.intent {
            Intent::Asking(asked) => {
                let palette = Palette::of(ui.ctx().theme());
                ui.painter().rect_filled(ui.max_rect(), 0, palette.surface);
                let begin = |task| {
                    let keyring = self.config.keyring().clone();
                    Work::begin(task, keyring, &mut self.tasks, self.proxy.clone())
                };
                outcome = asked
                    .dialog
                    .show(ui.ctx(), &palette, begin)
                    .or(outcome.take());
            }
            Intent::List(_) => {
                picked = self.view.show(ui, &computers).or(picked.take());
            }
        });
        self.clipboard.copy_field(&mut output.platform_output);
        let mut platform = std::mem::take(&mut output.platform_output);
        if let Some(tree) = platform.accesskit_update.take() {
            open.access.update_if_active(|| tree);
        }
        open.fields.input.handle_platform_output(window, platform);
        let viewports = std::mem::take(&mut output.viewport_output);
        let delays = viewports.values().map(|viewport| viewport.repaint_delay);
        // The thread draws at the pace of the display, and nothing more often than that is worth it here.
        let size = open.facts.drawable_size();
        self.redraw_at = size.and_then(|_| after(delays.min().unwrap_or(Duration::MAX).max(FRAME)));
        {
            let mut painted = open.painted.lock();
            let frame = painted.get_or_insert_default();
            frame.output.append(output);
            frame.report = match self.intent {
                Intent::List(_) => self.view.report.clone(),
                Intent::Asking(_) => None,
            };
        }
        open.drawing.gate.put_size(size);

        let closes = context.input(|input| {
            // The menu bar of a Mac has no item for this key.
            let command_w = input.modifiers.mac_cmd && input.key_pressed(Key::W);
            // A question takes Escape for itself.
            let escape =
                input.key_pressed(Key::Escape) && !matches!(self.intent, Intent::Asking(_));
            command_w || escape && matches!(self.purpose, Purpose::Add { .. })
        });
        if closes {
            return Next::Close;
        }
        if let Some(outcome) = outcome {
            return self.decide(outcome);
        }
        picked.map_or(Next::Ask, |pick| self.follow(pick))
    }

    /// Goes on with what the user picked.
    fn follow(&mut self, pick: Pick) -> Next {
        match pick {
            Pick::Typed(text) => {
                self.intent = Intent::List(Some(Waiting::Typed(text)));
                self.read_again();
            }
            Pick::Connect(row) => match self.machines.selected(row) {
                Some(Selected::JetKvm(address)) => {
                    return connect(self.config.jetkvm_at(address));
                }
                Some(Selected::Saved {
                    mut target,
                    elsewhere,
                    ..
                }) => {
                    for address in elsewhere {
                        target.route.also_at(address);
                    }
                    return connect(*target);
                }
                Some(Selected::Computer { .. }) | None => {}
            },
            Pick::Pair(row) => {
                if let Some(selected) = self.machines.selected(row) {
                    let (name, addresses, target) = match selected {
                        Selected::Computer { name, addresses } => (name, addresses, None),
                        Selected::Saved {
                            target, elsewhere, ..
                        } => {
                            let mut addresses = target.route.to_computer().addresses.clone();
                            addresses.extend(elsewhere);
                            (target.route.name.clone(), addresses, Some(target))
                        }
                        Selected::JetKvm(_) => return Next::Ask,
                    };
                    let partner = Partner {
                        addresses,
                        before: Before::Nothing,
                    };
                    let dialog = Dialog::new(name, Question::pair(partner, None));
                    let code = Some(self.clipboard.ask());
                    self.intent.ask(dialog, code, target);
                }
            }
            Pick::Forget(row) => {
                if let Some(Selected::Saved {
                    target, is_paired, ..
                }) = self.machines.selected(row)
                    && let Some(KnownKey { key, by }) = target.route.to_computer().whom.key()
                {
                    // What a code made known goes first, whatever the settings say too.
                    let question = match by {
                        KnownBy::Settings { file } if !is_paired => {
                            Question::Declared { file: file.clone() }
                        }
                        _ => Question::Forget {
                            key: *key,
                            state: Forgetting::Asked,
                        },
                    };
                    let dialog = Dialog::new(target.route.name.clone(), question);
                    self.intent.ask(dialog, None, None);
                }
            }
        }
        self.redraw();
        Next::Ask
    }

    /// Goes on to the computer that is saved with this `identity`, as the menu has it.
    pub fn go_to(&self, identity: &Identity) -> Next {
        let listed = self.machines.saved(identity).cloned();
        listed.map_or(Next::Ask, connect)
    }

    /// Shows what interrupted the switch and what the last computer left to say.
    pub fn report(&mut self, problem: Option<String>, unfinished: Option<String>) {
        self.view.problem = problem;
        self.set_report(unfinished);
    }

    fn set_report(&mut self, text: Option<String>) {
        self.view.report = text.map(|text| {
            Arc::new(Report {
                text,
                shown: AtomicBool::new(false),
            })
        });
    }

    /// Goes on with what came of the dialog.
    fn decide(&mut self, outcome: Outcome) -> Next {
        let asked = std::mem::replace(&mut self.intent, Intent::List(None));
        self.redraw();
        let (Intent::Asking(asked), Outcome::Paired(computer)) = (asked, outcome) else {
            return Next::Ask;
        };
        self.intent = Intent::List(Some(Waiting::Paired(computer, asked.target)));
        self.read_again();
        Next::Ask
    }
}

/// Returns what to say where the computer called `name` is not what is saved any more.
pub fn gone(name: &str) -> String {
    format!("{name} is no longer saved.")
}

fn connect(target: Target) -> Next {
    Next::Connect(Box::new(Selection::of(target)))
}

impl Open {
    fn new(
        event_loop: &ActiveEventLoop,
        devices: &Devices,
        title: &str,
        last: Option<Screen>,
    ) -> eyre::Result<Self> {
        let mut attributes = Window::default_attributes()
            .with_title(title)
            .with_inner_size(SIZE)
            .with_min_inner_size(LEAST_SIZE);
        if let Some(screen) = Screen::next(event_loop, last) {
            attributes = attributes.with_position(screen.middle(SIZE));
        }
        let (window, access) = devices.egui_window(event_loop, attributes)?;
        let context = egui::Context::default();
        theme::dress(&context);
        let facts = Facts::new(window.inner_size());
        let input = native::egui_input(context.clone(), &window, facts, window.theme());
        let painted = Arc::default();
        let artist = Painter {
            context,
            painted: Arc::clone(&painted),
            drawn: None,
        };
        let gate = Arc::new(Gate::new(facts.drawable_size()));
        Ok(Self {
            access,
            reader: false,
            drawing: devices.draw(Role::List, window, gate, artist)?,
            fields: Fields::new(input),
            painted,
            facts,
        })
    }
}

/// Looks for machines again and again, also at the addresses of the `known` ones, and tells the window what it
/// finds.
async fn search(known: Vec<DeviceAddress>, returned: Arc<Notify>, window: WindowProxy) {
    let tell = |finding| window.tell(UserEvent::Search(finding));
    let ask = async |address: &DeviceAddress| {
        if let Some(machine) = discovery::identify(address).await {
            tell(Finding::Machine(machine));
        }
    };
    let mut pause = FIRST_PAUSE;
    loop {
        tokio::join!(
            join_all(known.iter().map(ask)),
            discovery::look_around(|machine| tell(Finding::Machine(machine))),
        );
        tell(Finding::Everywhere);
        pause = tokio::select! {
            () = tokio::time::sleep(pause) => (2 * pause).min(LONGEST_PAUSE),
            () = returned.notified() => FIRST_PAUSE,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use jetkvm_desktop_client::pairing::{KeyPair, Name};

    #[gtest]
    fn a_late_reading_cannot_answer_pair_or_forget() -> eyre::Result<()> {
        let computer = PairedComputer {
            name: Name::new("desk")?,
            key: KeyPair::generate().public(),
            addresses: vec!["192.0.2.1".parse()?],
        };
        let partner = Partner {
            addresses: vec!["192.0.2.2".parse()?],
            before: Before::Nothing,
        };
        let forget = Question::Forget {
            key: KeyPair::generate().public(),
            state: Forgetting::Asked,
        };
        for question in [Question::pair(partner, None), forget] {
            for choice in [
                Waiting::Typed("desk".into()),
                Waiting::Paired(computer.clone(), None),
            ] {
                let mut intent = Intent::List(Some(choice));
                intent.ask(Dialog::new("other".into(), question.clone()), None, None);
                expect_that!(intent.take_waiting().is_none(), eq(true));
                expect_that!(matches!(intent, Intent::Asking(_)), eq(true));
            }
        }
        Ok(())
    }

    #[gtest]
    fn only_a_presented_list_consumes_the_report() {
        let report = Arc::new(Report {
            text: "One file failed.".into(),
            shown: AtomicBool::new(false),
        });
        let mut painter = Painter {
            context: egui::Context::default(),
            painted: Arc::new(Mutex::new(Some(Painted::default()))),
            drawn: None,
        };
        // A question can be on the way to the screen as the list replaces it.
        painter.draw();
        painter.painted.lock().get_or_insert_default().report = Some(Arc::clone(&report));
        painter.presented();
        painter.draw();
        expect_that!(report.unseen(), some(eq("One file failed.")));
        painter.presented();
        expect_that!(report.unseen(), none());
    }
}
