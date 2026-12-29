//! The app in its one event loop: the window that asks for the machine, unless one is named, then the
//! viewer, and from there the list again or the viewer of another computer.
//!
//! Between stages the old computer lets go of the input and the app waits for outstanding writes.
//! Beside a viewer, the list can open once more, to add a computer.
//! What there is once for the app belongs to [`Stages`]: this computer's clipboard, the menu bar, the
//! watcher for Caps Lock, and the receiver of dropped files.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre;
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{Instant, timeout_at};
use winit::application::ApplicationHandler;
use winit::event::{DropEvent, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::WindowId;

use crate::app::{App, Left, Resources, Windows};
use crate::clipboard::LocalClipboard;
use crate::computers::Go;
use crate::config::{Config, READING, Target, Writer};
use crate::drawing::Ended;
use crate::graphics::Devices;
use crate::machine::{Menu, MenuPick, Picked};
use crate::picker::{self, Next, Picker, Purpose, Selection};
use crate::tasks::Tasks;
use crate::unfinished::Unfinished;
use crate::{Options, UserEvent, WindowGone, WindowProxy, keymap};

/// One deadline covers the tasks of a stage and the writes that can outlive them.
const PATIENCE: Duration = Duration::from_secs(2);

/// Shows the screen of `target` until the user closes the viewer, or of the machine they pick when
/// there is none.
pub fn run(
    event_loop: EventLoop<Envelope>,
    target: Option<Target>,
    options: &Options,
    config: Config,
    runtime: &tokio::runtime::Runtime,
) -> eyre::Result<()> {
    let events = event_loop.create_proxy();
    let tell = {
        let events = events.clone();
        move |envelope| {
            if events.send_event(envelope).is_err() {
                tracing::debug!("the app has ended");
            }
        }
    };
    let devices = Devices::new(event_loop.owned_display_handle(), runtime, events.clone());
    #[cfg(target_os = "linux")]
    let (files, window_clipboard) =
        crate::wayland_drops::watch(event_loop.owned_display_handle(), runtime.handle().clone());
    let start = Start {
        options,
        events,
        runtime: runtime.handle().clone(),
        resources: Resources {
            devices: Rc::new(devices),
            clipboard: LocalClipboard::new(
                runtime.handle().clone(),
                #[cfg(target_os = "linux")]
                window_clipboard,
            ),
            writer: Writer::new(runtime.handle()),
            #[cfg(target_os = "linux")]
            screen_lock: Rc::new(crate::guard::ScreenLock::new(runtime.handle(), {
                let tell = tell.clone();
                move |confirmed| tell(Envelope::ScreenLock(confirmed))
            })),
        },
        stages: Cell::new(0),
    };
    let config = Arc::new(config);
    let stage = match target {
        Some(target) => start.viewer(Selection::of(target), config)?,
        None => Stage::List(Box::new(start.list(Purpose::Start { left: None }, config))),
    };
    let mut stages = Stages {
        stage,
        menu: Menu::new(move |pick| tell(Envelope::Menu(pick))),
        #[cfg(target_os = "linux")]
        files,
        active: Rc::default(),
        tvs: JoinSet::new(),
        start,
        failure: None,
    };
    event_loop.run_app(&mut stages)?;
    stages.failure.map_or(Ok(()), Err)
}

/// Names a stage, so that what is for one never reaches another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StageId(u64);

/// What other threads tell the app.
#[derive(Debug)]
pub enum Envelope {
    /// This is for one stage alone.
    For(StageId, UserEvent),
    /// The desktop answered a request to lock this computer.
    #[cfg(target_os = "linux")]
    ScreenLock(bool),
    /// The user picked an item of the menu bar.
    Menu(MenuPick),
    /// The thread that drew a window has let go of it.
    WindowEnded(Ended),
    Access(accesskit_winit::Event),
}

impl From<accesskit_winit::Event> for Envelope {
    fn from(event: accesskit_winit::Event) -> Self {
        Self::Access(event)
    }
}

struct Stages<'a> {
    stage: Stage,
    menu: Menu,
    /// Says which window takes dropped files.
    #[cfg(target_os = "linux")]
    files: crate::wayland_drops::Taker,
    /// The viewer that takes what the user does, for a watcher outside of winit to name it.
    active: Rc<Cell<Option<StageId>>>,
    /// The TVs that still have to hear that the stream of a computer has ended.
    tvs: JoinSet<()>,
    start: Start<'a>,
    /// Why the app ended before its time.
    failure: Option<eyre::Report>,
}

enum Stage {
    List(Box<List>),
    View(Box<Viewer>),
    Leaving(Box<Leaving>),
    /// None, as the app ends.
    Over,
}

struct List {
    id: StageId,
    picker: Picker,
}

struct Viewer {
    id: StageId,
    app: App,
    /// The window to add a computer, while that is open.
    adding: Option<List>,
}

/// What the app keeps while a viewer or a list closes.
struct Leaving {
    id: StageId,
    /// Tells the event loop when it can start the next stage.
    ended: JoinHandle<()>,
    windows: Windows,
    /// The computer that the user has left, if there was one.
    left: Option<Target>,
    unfinished: Unfinished,
    to: watch::Sender<To>,
}

/// Where the user goes.
#[derive(Debug)]
enum To {
    /// To the list of the computers.
    List,
    /// To a computer, in the same windows where there are some.
    Computer(Box<Selection>),
    /// Out of the app.
    Out,
}

impl Stage {
    /// Returns the list, which can also be open beside a viewer.
    fn list(&mut self) -> Option<&mut List> {
        match self {
            Self::List(list) => Some(list),
            Self::View(viewer) => viewer.adding.as_mut(),
            Self::Leaving(_) | Self::Over => None,
        }
    }
}

/// What it takes to start a stage.
struct Start<'a> {
    options: &'a Options,
    events: EventLoopProxy<Envelope>,
    runtime: tokio::runtime::Handle,
    resources: Resources,
    /// How many there were so far.
    stages: Cell<u64>,
}

impl Start<'_> {
    /// Returns the name of a new stage, and what tells that one alone.
    fn stage(&self) -> (StageId, WindowProxy) {
        let id = StageId(self.stages.get());
        self.stages.set(id.0 + 1);
        let events = self.events.clone();
        let proxy = WindowProxy::new(move |event| {
            let sent = events.send_event(Envelope::For(id, event));
            sent.map_err(|_| WindowGone)
        });
        (id, proxy)
    }

    fn list(&self, purpose: Purpose, config: Arc<Config>) -> List {
        let (id, proxy) = self.stage();
        let tasks = Tasks::new(self.runtime.clone());
        let Resources {
            devices, clipboard, ..
        } = self.resources.clone();
        let picker = Picker::new(purpose, config, tasks, devices, clipboard, proxy);
        List { id, picker }
    }

    fn viewer(&self, selection: Selection, config: Arc<Config>) -> eyre::Result<Stage> {
        let Selection {
            target,
            just_paired,
        } = selection;
        let preferences = self.options.preferences(target.settings.clone(), &config)?;
        let (id, proxy) = self.stage();
        let tasks = Tasks::new(self.runtime.clone());
        let mut app = App::new(
            tasks,
            self.resources.clone(),
            proxy,
            config,
            target,
            preferences,
        );
        if just_paired {
            app.say_paired();
        }
        Ok(Stage::View(Box::new(Viewer {
            id,
            app,
            adding: None,
        })))
    }
}

impl Stages<'_> {
    /// Goes where the user wants to go.
    fn go(&mut self, event_loop: &ActiveEventLoop, go: Go) {
        match (go, &mut self.stage) {
            (Go::Quit, _) => self.quit(),
            (_, Stage::Leaving(_) | Stage::Over) | (Go::ToList, Stage::List(_)) => {}
            (Go::To(identity), Stage::View(viewer)) => {
                if !viewer.app.computers().is_current(&identity)
                    && let Some(target) = viewer.app.config().connections().entry(&identity)
                {
                    let selection = Selection::of(target.clone());
                    self.leave(To::Computer(Box::new(selection)));
                }
            }
            (Go::To(identity), Stage::List(list)) => {
                let next = list.picker.go_to(&identity);
                self.go_on(next);
            }
            (Go::Add, _) => self.add(event_loop),
            (Go::ToList, Stage::View(_)) => self.leave(To::List),
        }
    }

    /// Goes on with what came of the window that asks for the machine.
    fn go_on(&mut self, next: Next) {
        match (next, &mut self.stage) {
            (Next::Ask, _) => {}
            (Next::Close, Stage::View(viewer)) => viewer.adding = None,
            (Next::Close, _) => self.quit(),
            (Next::Connect(selection), Stage::View(viewer))
                if viewer
                    .app
                    .computers()
                    .is_current(&selection.target.identity) =>
            {
                viewer.adding = None;
            }
            (Next::Connect(selection), _) => self.leave(To::Computer(selection)),
        }
    }

    /// Leaves the app, also where the user is on the way to a computer.
    fn quit(&mut self) {
        if let Stage::Leaving(leaving) = &mut self.stage {
            leaving.windows.hide();
            leaving.to.send_replace(To::Out);
        } else {
            self.leave(To::Out);
        }
    }

    /// Takes the viewer or the list out of the app, and goes on to where `to` says once it has ended.
    fn leave(&mut self, to: To) {
        let (id, config, left, tasks) = match std::mem::replace(&mut self.stage, Stage::Over) {
            Stage::View(viewer) => {
                #[cfg(target_os = "macos")]
                self.menu.leave_viewer();
                let Viewer { id, app, .. } = *viewer;
                let config = Arc::clone(app.config());
                let (left, tasks) = app.leave();
                (id, config, left, tasks)
            }
            Stage::List(list) => {
                let List { id, picker } = *list;
                let config = Arc::clone(picker.config());
                let (unfinished, tasks) = picker.leave();
                let left = Left {
                    unfinished,
                    ..Left::default()
                };
                (id, config, left, tasks)
            }
            stage @ (Stage::Leaving(_) | Stage::Over) => {
                self.stage = stage;
                return;
            }
        };
        self.active.set(None);
        let Left {
            target,
            mut windows,
            tv,
            unfinished,
            shaders,
        } = left;
        match to {
            To::Computer(_) => windows.hand_over(),
            To::List | To::Out => windows.hide(),
        }
        let runtime = &self.start.runtime;
        if let Some(tv) = tv {
            while self.tvs.try_join_next().is_some() {}
            // Its end waits for the TV.
            // ast-grep-ignore: no-explicit-drop
            self.tvs.spawn_blocking_on(move || drop(tv), runtime);
        }
        let events = self.start.events.clone();
        let writer = self.start.resources.writer.clone();
        let (to, destination) = watch::channel(to);
        let ended = runtime.spawn(async move {
            let left = depart(tasks, writer, config, shaders, destination).await;
            let left = Envelope::For(id, left);
            if events.send_event(left).is_err() {
                tracing::debug!("the app has ended before the stage");
            }
        });
        self.stage = Stage::Leaving(Box::new(Leaving {
            id,
            ended,
            windows,
            left: target,
            unfinished,
            to,
        }));
    }

    /// Goes on from what has ended, with the settings as they are by now.
    fn arrive(
        &mut self,
        event_loop: &ActiveEventLoop,
        config: Arc<Config>,
        problem: Option<String>,
    ) {
        let Stage::Leaving(leaving) = std::mem::replace(&mut self.stage, Stage::Over) else {
            return;
        };
        let Leaving {
            windows,
            left,
            unfinished,
            to,
            ..
        } = *leaving;
        let unfinished = unfinished.message();
        if let Some(message) = &unfinished {
            tracing::warn!("{message}");
        }
        let problem = match to.send_replace(To::Out) {
            To::Computer(_) if problem.is_some() => problem,
            To::Computer(mut selection) => {
                if let Some(target) = config.renew(&selection.target) {
                    selection.target = target;
                    let viewer = self.start.viewer(*selection, config);
                    self.begin(event_loop, viewer, windows);
                    if let (Some(message), Stage::View(viewer)) = (unfinished, &mut self.stage) {
                        viewer.app.report(message);
                    }
                    return;
                }
                Some(picker::gone(&selection.target.route.name))
            }
            To::List => problem,
            To::Out => {
                self.finish();
                crate::end(false)
            }
        };
        let mut list = self.start.list(Purpose::Start { left }, config);
        list.picker.report(problem, unfinished);
        self.begin(event_loop, Ok(Stage::List(Box::new(list))), windows);
    }

    /// Lets the TVs and the system hear what they have to before the app ends.
    fn finish(&mut self) {
        let Self { start, tvs, .. } = self;
        start.runtime.block_on(async {
            #[cfg(target_os = "linux")]
            start.resources.screen_lock.settle().await;
            start.resources.clipboard.close().await;
            while tvs.join_next().await.is_some() {}
        });
    }

    /// Begins `stage`, which takes over the `last` windows if it is a viewer.
    fn begin(&mut self, event_loop: &ActiveEventLoop, stage: eyre::Result<Stage>, last: Windows) {
        let opened = stage.and_then(|stage| {
            self.stage = stage;
            self.open(event_loop, last)
        });
        self.end_after_failure(event_loop, opened);
    }

    /// Opens the window of the stage, unless it is open.
    fn open(&mut self, event_loop: &ActiveEventLoop, last: Windows) -> eyre::Result<()> {
        match &mut self.stage {
            Stage::List(stage) => {
                #[cfg(target_os = "linux")]
                self.files.clear();
                stage.picker.open(event_loop)?;
            }
            Stage::View(viewer) => {
                viewer.app.open(event_loop, last)?;
                #[cfg(target_os = "linux")]
                viewer.app.take_files(&self.files);
            }
            Stage::Leaving(_) | Stage::Over => {}
        }
        Ok(())
    }

    /// Opens the window to add a computer, or brings it to the front.
    fn add(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(list) = self.stage.list() {
            return list.picker.focus();
        }
        if let Stage::View(viewer) = &mut self.stage {
            let current = viewer.app.target().clone();
            let config = Arc::clone(viewer.app.config());
            let mut list = self.start.list(Purpose::Add { current }, config);
            match list.picker.open(event_loop) {
                Ok(()) => viewer.adding = Some(list),
                // The viewer goes on.
                Err(err) => tracing::error!("the window to add a computer did not open: {err:#}"),
            }
        }
    }

    /// Ends the app if what it did failed, which `run` returns then.
    fn end_after_failure(&mut self, event_loop: &ActiveEventLoop, done: eyre::Result<()>) {
        if let Err(err) = done {
            self.failure = Some(err);
            event_loop.exit();
        }
    }

    fn on_menu(&mut self, event_loop: &ActiveEventLoop, pick: MenuPick) {
        let picked = self.menu.picked(pick);
        match (picked, &mut self.stage) {
            (Some(Picked::Go(go)), _) => self.go(event_loop, go),
            (Some(Picked::Offer(offer)), Stage::View(viewer)) => viewer.app.ask(event_loop, offer),
            (Some(Picked::Press(press)), Stage::View(viewer)) => viewer.app.press(press),
            (Some(Picked::Audio(change)), Stage::View(viewer)) => {
                viewer.app.change_audio(event_loop, change);
            }
            (Some(Picked::SideWindow), Stage::View(viewer)) => viewer.app.show_side(event_loop),
            _ => {}
        }
    }

    #[cfg(target_os = "linux")]
    fn on_screen_lock(&mut self, confirmed: bool) {
        use crate::notices::Message;

        self.start.resources.screen_lock.finish(confirmed);
        match &mut self.stage {
            Stage::View(viewer) => viewer.app.lock_finished(confirmed),
            Stage::List(list) if !confirmed => list.picker.warn(&Message::LOCK_UNCONFIRMED),
            Stage::Leaving(leaving) if !confirmed => {
                Message::LOCK_UNCONFIRMED.append_to(&mut leaving.unfinished.previous);
            }
            _ => {}
        }
    }

    /// Takes an `event` for the stage with this `id`.
    fn on_event(&mut self, event_loop: &ActiveEventLoop, id: StageId, event: UserEvent) {
        let list = self.stage.list().filter(|list| list.id == id);
        if let Some(List { picker, .. }) = list {
            match event {
                UserEvent::Search(finding) => picker.on_finding(finding),
                UserEvent::Redraw => picker.redraw(),
                UserEvent::Forgotten => picker.read_again(),
                UserEvent::Read(number, config) => {
                    let next = picker.on_read(number, config);
                    self.go_on(next);
                }
                event => tracing::debug!(?event, "an event that the list has no use for"),
            }
            return;
        }
        match (&mut self.stage, event) {
            (Stage::View(viewer), event) if viewer.id == id => {
                if let Some(go) = viewer.app.user_event(event_loop, event) {
                    self.go(event_loop, go);
                }
            }
            (Stage::Leaving(leaving), UserEvent::Left(config, problem)) if leaving.id == id => {
                self.arrive(event_loop, config, problem);
            }
            (Stage::Leaving(leaving), event) if leaving.id == id => leaving.unfinished.take(event),
            _ => tracing::trace!("an event for a stage that is over"),
        }
    }

    /// Carries on after the thread of a window has `ended`, which it also does by itself.
    fn on_window_ended(&mut self, event_loop: &ActiveEventLoop, ended: Ended) {
        let id = ended.window.id();
        if let Some(list) = self.stage.list().filter(|list| list.picker.is(id)) {
            list.picker.lose_window();
            // One that lost its surface gets it back with a new window.
            let opened = match ended.failure {
                Some(err) => Err(err),
                None => list.picker.open(event_loop),
            };
            match (&mut self.stage, opened) {
                (_, Ok(())) => {}
                (Stage::View(viewer), Err(_)) => viewer.adding = None,
                (_, Err(err)) => self.end_after_failure(event_loop, Err(err)),
            }
            return;
        }
        match &mut self.stage {
            Stage::View(viewer) => viewer.app.lose_side(event_loop, &ended),
            Stage::Leaving(leaving) => leaving.windows.lose(&ended),
            Stage::List(_) | Stage::Over => {}
        }
    }
}

/// Waits for the work of one stage, then reads the list for whichever destination still needs it.
async fn depart(
    tasks: Tasks,
    writer: Writer,
    config: Arc<Config>,
    shaders: Option<std::thread::JoinHandle<()>>,
    mut destination: watch::Receiver<To>,
) -> UserEvent {
    let cleanup = async {
        let deadline = Instant::now() + PATIENCE;
        let work = async {
            tasks.end().await;
            writer.settled().await;
        };
        if timeout_at(deadline, work).await.is_err() {
            tracing::warn!("something still runs for the computer that was left");
        }
        // This includes changes begun by a window that has since closed.
        config.settle_by(deadline).await
    };
    // With OpenGL, dropping the surface while a pipeline is being built can panic in wgpu.
    let graphics = async {
        if let Some(thread) = shaders
            && !matches!(
                tokio::task::spawn_blocking(move || thread.join()).await,
                Ok(Ok(()))
            )
        {
            tracing::warn!("creating the video pipelines ahead ended by a panic");
        }
    };
    let (settled, ()) = tokio::join!(cleanup, graphics);
    if matches!(*destination.borrow_and_update(), To::Out) {
        return UserEvent::Left(config, None);
    }
    if let Err(reason) = settled {
        return UserEvent::Left(config, Some(reason));
    }
    tokio::select! {
        biased;
        _ = destination.changed() => UserEvent::Left(config, None),
        read = config.read_by(Instant::now() + READING) => match read {
            Ok(next) => UserEvent::Left(next, None),
            Err(problem) => UserEvent::Left(config, Some(problem)),
        }
    }
}

impl ApplicationHandler<Envelope> for Stages<'_> {
    fn new_events(&mut self, _event_loop: &ActiveEventLoop, cause: StartCause) {
        if matches!(cause, StartCause::Init) {
            self.menu.install();
            let (events, active) = (self.start.events.clone(), Rc::clone(&self.active));
            keymap::watch_caps_lock(move || {
                if let Some(id) = active.get()
                    && events
                        .send_event(Envelope::For(id, UserEvent::CapsLock))
                        .is_err()
                {
                    tracing::debug!("caps lock after the event loop ended");
                }
            });
        }
        if let Stage::View(viewer) = &mut self.stage {
            viewer.app.new_events();
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let opened = self.open(event_loop, Windows::default());
        self.end_after_failure(event_loop, opened);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, envelope: Envelope) {
        match envelope {
            Envelope::For(id, event) => self.on_event(event_loop, id, event),
            #[cfg(target_os = "linux")]
            Envelope::ScreenLock(confirmed) => self.on_screen_lock(confirmed),
            Envelope::Menu(pick) => self.on_menu(event_loop, pick),
            Envelope::WindowEnded(ended) => self.on_window_ended(event_loop, ended),
            Envelope::Access(event) => {
                let id = event.window_id;
                if let Some(list) = self.stage.list().filter(|list| list.picker.is(id)) {
                    list.picker.on_access(event.window_event);
                } else if let Stage::View(viewer) = &mut self.stage {
                    viewer.app.on_access(event);
                } else if let Stage::Leaving(leaving) = &mut self.stage {
                    leaving.windows.on_access(event);
                }
            }
        }
    }

    fn file_drop(&mut self, _: &ActiveEventLoop, id: WindowId, event: DropEvent) {
        match &mut self.stage {
            Stage::View(viewer) if viewer.app.is_viewer(id) => viewer.app.on_drop(event),
            Stage::Leaving(leaving) if leaving.windows.is_viewer(id) => {
                leaving.unfinished.on_drop(event);
            }
            _ => {}
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let list = self.stage.list().filter(|list| list.picker.is(id));
        if let Some(List { picker, .. }) = list {
            let next = picker.on_window_event(&event);
            self.go_on(next);
        } else if let Stage::View(viewer) = &mut self.stage {
            if let Some(go) = viewer.app.window_event(event_loop, id, event) {
                self.go(event_loop, go);
            }
        } else if let Stage::Leaving(leaving) = &mut self.stage
            && leaving
                .windows
                .on_event(id, &event, &mut leaving.unfinished)
        {
            self.quit();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if let Stage::View(viewer) = &mut self.stage
            && let Some(go) = viewer.app.on_idle(event_loop)
        {
            self.go(event_loop, go);
        }
        if let Some(list) = self.stage.list() {
            let next = list.picker.draw_if_due();
            self.go_on(next);
        }
        let list = self.stage.list().and_then(|list| list.picker.redraw_at());
        let viewer = match &self.stage {
            Stage::View(viewer) => viewer.app.wake_at(),
            Stage::List(_) | Stage::Leaving(_) | Stage::Over => None,
        };
        let wake_at = viewer.into_iter().chain(list).min();
        event_loop.set_control_flow(wake_at.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
        match &self.stage {
            Stage::List(list) => self.menu.show_list(list.picker.computers()),
            Stage::View(viewer) => {
                let app = &viewer.app;
                self.active.set(app.is_active().then_some(viewer.id));
                self.menu.show_viewer(
                    app.computers(),
                    app.machine(),
                    app.has_side(),
                    app.microphone_control(),
                    app.shortcuts(),
                );
                #[cfg(target_os = "macos")]
                self.menu.show_status(app);
            }
            Stage::Leaving(_) | Stage::Over => {}
        }
    }

    /// The target of a viewer lets go of every key and button, also where the system ends the app.
    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.quit();
        if let Stage::Leaving(leaving) = &mut self.stage {
            self.start.runtime.block_on(&mut leaving.ended).ok();
            self.finish();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    #[tokio::test(start_paused = true)]
    async fn a_stalled_pairing_has_only_the_cleanup_deadline() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let config = Arc::new(Config::for_test("", folder.path())?);
        let _writing = config.keyring().begin_change();
        let runtime = tokio::runtime::Handle::current();
        let writer = Writer::new(&runtime);
        let (_to, destination) = watch::channel(To::List);
        let start = Instant::now();
        let result = depart(Tasks::new(runtime), writer, config, None, destination).await;
        assert_that!(matches!(result, UserEvent::Left(_, Some(_))), eq(true));
        assert_that!(start.elapsed(), eq(PATIENCE));
        Ok(())
    }

    /// Quit wins while even a write from a closed window still holds up departure.
    #[tokio::test(start_paused = true)]
    async fn quitting_during_cleanup_skips_the_read() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let config = Arc::new(Config::for_test("", folder.path())?);
        let _writing = config.keyring().begin_change();
        let runtime = tokio::runtime::Handle::current();
        let writer = Writer::new(&runtime);
        let (to, destination) = watch::channel(To::List);
        let leaving = depart(Tasks::new(runtime), writer, config, None, destination);
        tokio::pin!(leaving);
        assert_that!(futures_util::poll!(&mut leaving).is_pending(), eq(true));
        to.send_replace(To::Out);
        tokio::time::advance(PATIENCE).await;
        let result = futures_util::poll!(leaving);
        assert_that!(
            matches!(result, std::task::Poll::Ready(UserEvent::Left(_, None))),
            eq(true)
        );
        Ok(())
    }
}
