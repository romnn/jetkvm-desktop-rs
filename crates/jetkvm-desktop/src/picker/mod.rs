//! The window that asks which machine to connect to, when the app starts without one.
//! It also pairs with one that this viewer does not know, and forgets one that it does.
//!
//! It shows the connections in the settings file and the machines that [`discovery`] finds, and takes
//! an address too.
//! See [ADR 28](../../../../adr/0028-machines-are-found-by-asking.md).

mod list;
mod machines;
#[cfg(test)]
pub mod preview;

use std::sync::Arc;
use std::time::{Duration, Instant};

use color_eyre::eyre;
use egui::Key;
use futures_util::future::join_all;
use jetkvm_desktop_client::address::{AddressError, DeviceAddress};
use jetkvm_desktop_client::discovery::{self, Machine};
use tokio::task::AbortHandle;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
use winit::window::Window;

use crate::config::{Config, Listed, Target};
use crate::connection::{brief, error_chain};
use crate::graphics::{Drawing, Driver};
use crate::pairing::{Before, KnownBy, KnownKey, Partner};
use crate::question::{Dialog, Forgetting, Outcome, Question, Work};
use crate::side::canvas::{Acquired, Canvas};
use crate::side::snapshot::sentence;
use crate::side::theme::{self, Palette};
use crate::{UserEvent, graphics};
use list::{Pick, View};
use machines::{Machines, Selected};

const SIZE: LogicalSize<f64> = LogicalSize::new(340.0, 480.0);
const LEAST_SIZE: LogicalSize<f64> = LogicalSize::new(300.0, 340.0);

/// How long the search rests before it looks again.
const PAUSE: Duration = Duration::from_secs(30);

/// How long a frame that found nothing to draw on waits before it tries again.
const RETRY: Duration = Duration::from_millis(100);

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
    driver: Driver,
    machines: Machines,
    view: View,
    /// What stands in place of the list.
    asking: Option<Asking>,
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

/// A question about a computer of the list.
struct Asking {
    dialog: Dialog,
    /// The connection that the computer is paired for, unless the pairing makes a new one.
    target: Option<Box<Target>>,
}

/// The window while it is open.
struct Open {
    /// Dropped before the window that it draws on.
    canvas: Canvas,
    input: egui_winit::State,
    window: Arc<Window>,
    instance: wgpu::Instance,
    /// See [`graphics::needs_frame_callbacks`].
    needs_frame_callbacks: bool,
    /// While nothing of it shows, a frame could wait for the display without an end.
    occluded: bool,
}

impl<'a> Picker<'a> {
    pub fn new(
        config: &'a Config,
        runtime: tokio::runtime::Handle,
        driver: Driver,
        proxy: EventLoopProxy<UserEvent>,
    ) -> Self {
        let mut picker = Self {
            config,
            machines: Machines::default(),
            view: View::default(),
            asking: None,
            window: None,
            search: None,
            proxy,
            runtime,
            driver,
        };
        picker.look_again();
        picker
    }

    /// Opens the window, unless it is open.
    pub fn open(&mut self, event_loop: &ActiveEventLoop) -> eyre::Result<()> {
        if self.window.is_none() {
            self.window = Some(Open::new(event_loop, &self.runtime, &self.driver)?);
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
            Finding::Machine(machine) => self.machines.add(machine),
            Finding::Everywhere => self.machines.searches += 1,
        }
        self.redraw();
    }

    /// Shows the connections there are after one was forgotten.
    pub fn on_forgotten(&mut self) {
        self.look_again();
        self.redraw();
    }

    /// Lists the connections there are now, and looks for them.
    ///
    /// A question that stands keeps its own computer.
    fn look_again(&mut self) {
        let Listed {
            targets,
            paired,
            problem,
        } = self.config.connections();
        self.machines.problem = problem.map(|err| {
            // What a parser found is several lines, which belong in the log.
            tracing::error!("the paired computers are missing: {err:#}");
            sentence(&brief(&err))
        });
        let search = search(targets.clone(), self.proxy.clone());
        self.machines.connect(targets, &paired);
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
                match open.instance.create_surface(Arc::clone(&open.window)) {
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
        let mut output = context.run_ui(input, |ui| match &mut self.asking {
            Some(Asking { dialog, .. }) => {
                let palette = Palette::of(ui.ctx().theme());
                ui.painter().rect_filled(ui.max_rect(), 0, palette.surface);
                let begin = |task| {
                    let keyring = self.config.keyring().clone();
                    Work::begin(task, keyring, &self.runtime, self.proxy.clone().into())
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
        picked.map_or(Next::Ask, |pick| self.follow(pick))
    }

    /// Goes on with what the user picked.
    fn follow(&mut self, pick: Pick) -> Next {
        match pick {
            Pick::Typed(text) => match self.config.find(&text) {
                Ok(target) => return Next::Connect(Box::new(target)),
                Err(err) => {
                    // Beside the field, what is wrong with the address says it all.
                    let reason = match err.downcast_ref::<AddressError>() {
                        Some(err) => err.to_string(),
                        None => error_chain(err.as_ref()),
                    };
                    self.view.problem = Some(sentence(&reason));
                }
            },
            Pick::Connect(row) => match self.machines.selected(row) {
                Some(Selected::JetKvm(address)) => {
                    return Next::Connect(Box::new(self.config.jetkvm_at(address)));
                }
                Some(Selected::Saved { target, .. }) if self.is_known(&target) => {
                    return Next::Connect(target);
                }
                // Another viewer has forgotten it meanwhile.
                Some(Selected::Saved { .. }) => self.look_again(),
                Some(Selected::Computer { .. }) | None => {}
            },
            Pick::Pair(row) => {
                self.asking = self.machines.selected(row).and_then(|selected| {
                    let (name, addresses, target) = match selected {
                        Selected::Computer { name, addresses } => (name, addresses, None),
                        Selected::Saved { target, .. } => {
                            let addresses = target.route.to_computer().addresses.clone();
                            (target.route.name.clone(), addresses, Some(target))
                        }
                        Selected::JetKvm(_) => return None,
                    };
                    let partner = Partner {
                        addresses,
                        before: Before::Nothing,
                    };
                    let dialog = Dialog::new(name, Question::pair(partner, None));
                    Some(Asking { dialog, target })
                });
            }
            Pick::Forget(row) => {
                if let Some(Selected::Saved { target, is_paired }) = self.machines.selected(row)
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
                    self.asking = Some(Asking {
                        dialog: Dialog::new(target.route.name.clone(), question),
                        target: None,
                    });
                }
            }
        }
        self.redraw();
        Next::Ask
    }

    /// Whether this viewer still knows the computer of a row, where only a code made it known.
    fn is_known(&self, target: &Target) -> bool {
        match target.route.to_computer().whom.key() {
            Some(KnownKey {
                key,
                by: KnownBy::Code,
            }) => self.config.keyring().is_paired(key).unwrap_or(false),
            _ => true,
        }
    }

    /// Goes on with what came of the dialog.
    fn decide(&mut self, outcome: Outcome) -> Next {
        let asked = self.asking.take();
        self.redraw();
        let Outcome::Paired(computer) = outcome else {
            return Next::Ask;
        };
        let target = match asked.and_then(|asked| asked.target) {
            Some(mut target) => {
                target.route.expect(computer.key);
                Ok(target)
            }
            None => self.config.just_paired(&computer).map(Box::new),
        };
        match target {
            Ok(target) => Next::Paired(target),
            // The list has them now, to choose from.
            Err(err) => {
                self.look_again();
                self.view.problem = Some(sentence(&err.to_string()));
                Next::Ask
            }
        }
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
        driver: &Driver,
    ) -> eyre::Result<Self> {
        let attributes = Window::default_attributes()
            .with_title(crate::NAME)
            .with_inner_size(SIZE)
            .with_min_inner_size(LEAST_SIZE);
        driver.open(
            event_loop,
            runtime,
            attributes,
            wgpu::PowerPreference::LowPower,
            |drawing| Self::create(drawing, runtime),
        )
    }

    fn create(drawing: Drawing, runtime: &tokio::runtime::Handle) -> eyre::Result<Self> {
        let Drawing {
            window,
            instance,
            surface,
            adapter,
        } = drawing;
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
            instance,
            occluded: false,
        })
    }
}

/// Looks for machines again and again, and tells the window what it finds.
async fn search(connections: Vec<Target>, proxy: EventLoopProxy<UserEvent>) {
    let tell = |finding| {
        if proxy.send_event(UserEvent::Search(finding)).is_err() {
            tracing::debug!("a machine was found after the app ended");
        }
    };
    let saved = connections.iter().flat_map(|known| known.route.addresses());
    let saved: Vec<_> = saved.collect();
    let ask = async |address: &DeviceAddress| {
        if let Some(machine) = discovery::identify(address).await {
            tell(Finding::Machine(machine));
        }
    };
    loop {
        tokio::join!(
            join_all(saved.iter().copied().map(ask)),
            discovery::look_around(|machine| tell(Finding::Machine(machine))),
        );
        tell(Finding::Everywhere);
        tokio::time::sleep(PAUSE).await;
    }
}
