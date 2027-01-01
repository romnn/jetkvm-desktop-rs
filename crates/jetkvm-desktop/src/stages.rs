//! The app in its one event loop: the question for the password of this viewer if it has one, the window that
//! asks for the machine, unless one is named, then the viewer, and from there the list again or the viewer of
//! another computer.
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
use winit::event::{DeviceEvent, DeviceId, DropEvent, StartCause, WindowEvent};
use winit::event_loop::DeviceEvents::{Never, WhenFocused};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::WindowId;

use crate::app::{App, Left, Resources, Windows};
use crate::clipboard::LocalClipboard;
use crate::computers::Go;
use crate::config::{Config, READING, Target, Writer};
use crate::drawing::Ended;
use crate::graphics::Devices;
use crate::machine::{Menu, MenuPick, Picked};
use crate::pairing::{Key, Locked, Unlocked};
use crate::picker::{self, Next, Picker, Purpose, Selection, Unlock};
use crate::recording::{self, Recorder};
use crate::tasks::Tasks;
use crate::unfinished::Unfinished;
use crate::{Options, UserEvent, WindowGone, WindowProxy, keymap};

/// One deadline covers the tasks of a stage and the writes that can outlive them, and another one the end of
/// the recording.
const PATIENCE: Duration = Duration::from_secs(2);

/// Shows the screen of the machine that the `options` name until the user closes the viewer, or of the one
/// they pick when there is none, once the `key` of this viewer is open.
pub fn run(
    event_loop: EventLoop<Envelope>,
    key: Key,
    options: &Options,
    runtime: &tokio::runtime::Runtime,
) -> eyre::Result<()> {
    let events = event_loop.create_proxy();
    let tell = {
        let events = events.clone();
        move |envelope| {
            if events.send_event(envelope).is_err() {
                tracing::debug!("the viewer has ended");
            }
        }
    };
    let recorder = options.recording().map(|options| {
        let tell = tell.clone();
        let tell = move |news| tell(Envelope::Recording(news));
        Recorder::start(options, runtime.handle(), tell)
    });
    let mut recorder = recorder.transpose()?;
    let shown = show(event_loop, key, options, runtime, tell, &mut recorder);
    // Without a viewer, nobody has ended it yet.
    shown.and(end_recording(&mut recorder))
}

/// Shows the windows until the app ends, whose sessions go to the `recorder` too.
fn show(
    event_loop: EventLoop<Envelope>,
    key: Key,
    options: &Options,
    runtime: &tokio::runtime::Runtime,
    tell: impl Fn(Envelope) + Clone + Send + Sync + 'static,
    recorder: &mut Option<Recorder>,
) -> eyre::Result<()> {
    let events = event_loop.create_proxy();
    if recorder.is_some() {
        let tell = tell.clone();
        // The file gets its index only as the app ends by itself.
        runtime.spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                tell(Envelope::Interrupted);
            }
            // The system does not end the app any more, which may hang.
            if tokio::signal::ctrl_c().await.is_ok() {
                crate::end(true);
            }
        });
    }
    let devices = Devices::new(event_loop.owned_display_handle(), runtime, events.clone());
    let start = Start {
        options,
        events,
        runtime: runtime.handle().clone(),
        resources: Resources {
            devices: Rc::new(devices),
            clipboard: LocalClipboard::new(runtime.handle().clone()),
            writer: Writer::new(runtime.handle()),
            recording: recorder.as_ref().map(Recorder::feed),
        },
        stages: Cell::new(0),
    };
    let stage = match key {
        Key::Open(unlocked) => start.first(unlocked)?,
        Key::Locked(locked) => start.locked(locked),
    };
    let mut stages = Stages {
        stage,
        menu: Menu::new(move |pick| tell(Envelope::Menu(pick))),
        #[cfg(target_os = "linux")]
        files: None,
        active: Rc::default(),
        tvs: JoinSet::new(),
        start,
        device_events: false,
        recorder,
        is_recording_lost: false,
        failure: None,
    };
    event_loop.run_app(&mut stages)?;
    stages.failure.map_or(Ok(()), Err)
}

/// Ends the recording, if there still is one.
fn end_recording(recorder: &mut Option<Recorder>) -> eyre::Result<()> {
    let recorder = recorder.take();
    recorder.map_or(Ok(()), |recorder| recorder.finish(PATIENCE))
}

/// Names a stage, so that what is for one never reaches another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StageId(u64);

/// What other threads tell the app.
#[derive(Debug)]
pub enum Envelope {
    /// This is for one stage alone.
    For(StageId, UserEvent),
    /// The user picked an item of the menu bar.
    Menu(MenuPick),
    /// The thread that drew a window has let go of it.
    WindowEnded(Ended),
    Recording(recording::News),
    /// The user pressed Ctrl+C in the terminal.
    Interrupted,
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
    /// Says which window takes dropped files, once there was a viewer.
    #[cfg(target_os = "linux")]
    files: Option<crate::wayland_drops::Taker>,
    /// The viewer that takes what the user does, for a watcher outside of winit to name it.
    active: Rc<Cell<Option<StageId>>>,
    /// The TVs that still have to hear that the stream of a computer has ended.
    tvs: JoinSet<()>,
    start: Start<'a>,
    /// Whether raw device events are enabled for a held mouse.
    device_events: bool,
    recorder: &'a mut Option<Recorder>,
    /// Whether the recording broke off while there was no viewer to say so.
    is_recording_lost: bool,
    /// Why the app ended before its time, or the recording did.
    failure: Option<eyre::Report>,
}

enum Stage {
    /// The key of this viewer takes the password first, so there is no computer yet.
    Locked(Box<Door>),
    List(Box<List>),
    View(Box<Viewer>),
    Leaving(Box<Leaving>),
    /// None, as the app ends.
    Over,
}

struct Door {
    id: StageId,
    unlock: Unlock,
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
            Self::Locked(_) | Self::Leaving(_) | Self::Over => None,
        }
    }

    /// Returns the question for the password of this viewer, while its window has this `id`.
    fn door(&mut self, id: WindowId) -> Option<&mut Unlock> {
        match self {
            Self::Locked(door) => Some(&mut door.unlock).filter(|unlock| unlock.is(id)),
            _ => None,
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

    fn locked(&self, locked: Locked) -> Stage {
        let (id, proxy) = self.stage();
        let Resources {
            devices, clipboard, ..
        } = self.resources.clone();
        let unlock = Unlock::new(locked, devices, clipboard, self.runtime.clone(), proxy);
        Stage::Locked(Box::new(Door { id, unlock }))
    }

    /// Returns the viewer of the machine that the command line names, or else the list.
    fn first(&self, unlocked: Unlocked) -> eyre::Result<Stage> {
        let config = self.options.config(unlocked)?;
        let target = self.options.target(&config)?;
        let config = Arc::new(config);
        if let Some(target) = target {
            return self.viewer(Selection::of(target), config);
        }
        let list = self.list(Purpose::Start { left: None }, config);
        Ok(Stage::List(Box::new(list)))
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
            (Go::Quit, _) => self.quit(event_loop),
            (_, Stage::Locked(_) | Stage::Leaving(_) | Stage::Over)
            | (Go::ToList, Stage::List(_)) => {}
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
                self.go_on(event_loop, next);
            }
            (Go::Add, _) => self.add(event_loop),
            (Go::ToList, Stage::View(_)) => self.leave(To::List),
        }
    }

    /// Goes on with what came of the window that asks for the machine.
    fn go_on(&mut self, event_loop: &ActiveEventLoop, next: Next) {
        match (next, &mut self.stage) {
            (Next::Ask, _) => {}
            (Next::Close, Stage::View(viewer)) => viewer.adding = None,
            (Next::Close, _) => self.quit(event_loop),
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
    fn quit(&mut self, event_loop: &ActiveEventLoop) {
        match &mut self.stage {
            Stage::Leaving(leaving) => {
                leaving.windows.hide();
                leaving.to.send_replace(To::Out);
            }
            // Nothing was begun that has to end first.
            Stage::Locked(_) => {
                self.stage = Stage::Over;
                event_loop.exit();
            }
            Stage::List(_) | Stage::View(_) | Stage::Over => self.leave(To::Out),
        }
    }

    /// Goes on with the key open, to the list in the window of the question or to the viewer.
    fn enter(&mut self, event_loop: &ActiveEventLoop, unlocked: Unlocked) {
        let Stage::Locked(door) = std::mem::replace(&mut self.stage, Stage::Over) else {
            return;
        };
        let mut stage = self.start.first(unlocked);
        if let Ok(Stage::List(list)) = &mut stage {
            list.picker.take_window(door.unlock.into_window());
        }
        self.begin(event_loop, stage, Windows::default());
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
            stage @ (Stage::Locked(_) | Stage::Leaving(_) | Stage::Over) => {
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
                tracing::debug!("the viewer has ended before the stage");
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
                crate::end(self.failure.is_some())
            }
        };
        let mut list = self.start.list(Purpose::Start { left }, config);
        list.picker.report(problem, unfinished);
        self.begin(event_loop, Ok(Stage::List(Box::new(list))), windows);
    }

    /// Lets the TVs and the system hear what they have to before the app ends, and ends the recording.
    fn finish(&mut self) {
        if let Err(err) = end_recording(self.recorder) {
            self.failure.get_or_insert(err);
        }
        let Self { start, tvs, .. } = self;
        start.runtime.block_on(async {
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
        if self.is_recording_lost
            && let Stage::View(viewer) = &mut self.stage
        {
            self.is_recording_lost = false;
            viewer.app.report_lost_recording();
        }
        self.end_after_failure(event_loop, opened);
    }

    /// Opens the window of the stage, unless it is open.
    fn open(&mut self, event_loop: &ActiveEventLoop, last: Windows) -> eyre::Result<()> {
        match &mut self.stage {
            Stage::Locked(door) => door.unlock.open(event_loop)?,
            Stage::List(stage) => {
                #[cfg(target_os = "linux")]
                if let Some(files) = &self.files {
                    files.clear();
                }
                stage.picker.open(event_loop)?;
            }
            Stage::View(viewer) => {
                viewer.app.open(event_loop, last)?;
                #[cfg(target_os = "linux")]
                viewer.app.take_files(self.files.get_or_insert_with(|| {
                    crate::wayland_drops::watch(event_loop, self.start.runtime.clone())
                }));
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
            (Some(Picked::Tvs), Stage::View(viewer)) => viewer.app.show_tvs(event_loop),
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
                    self.go_on(event_loop, next);
                }
                event => tracing::debug!(?event, "an event that the list has no use for"),
            }
            return;
        }
        match (&mut self.stage, event) {
            (Stage::Locked(door), event) if door.id == id => match event {
                UserEvent::Redraw => door.unlock.redraw(),
                UserEvent::Unlocked(Ok(unlocked)) => self.enter(event_loop, unlocked),
                UserEvent::Unlocked(Err(why)) => door.unlock.refuse(&why),
                event => tracing::debug!(?event, "an event that the question has no use for"),
            },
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
        if let Some(unlock) = self.stage.door(id) {
            unlock.lose_window();
            // One that lost its surface gets it back with a new window.
            let opened = match ended.failure {
                Some(err) => Err(err),
                None => unlock.open(event_loop),
            };
            return self.end_after_failure(event_loop, opened);
        }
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
            Stage::Locked(_) | Stage::List(_) | Stage::Over => {}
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
            Envelope::Menu(pick) => self.on_menu(event_loop, pick),
            Envelope::WindowEnded(ended) => self.on_window_ended(event_loop, ended),
            Envelope::Interrupted => self.quit(event_loop),
            Envelope::Recording(news) => {
                let broke_off = matches!(news, recording::News::BrokeOff);
                if broke_off {
                    self.start.resources.recording = None;
                }
                if let Stage::View(viewer) = &mut self.stage {
                    viewer.app.on_recording(&news);
                } else {
                    self.is_recording_lost |= broke_off;
                }
            }
            Envelope::Access(event) => {
                let id = event.window_id;
                if let Some(unlock) = self.stage.door(id) {
                    unlock.on_access(event.window_event);
                } else if let Some(list) = self.stage.list().filter(|list| list.picker.is(id)) {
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

    fn device_event(&mut self, _: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        if let Stage::View(viewer) = &mut self.stage
            && let DeviceEvent::MouseMotion { delta } = event
        {
            viewer.app.hold.motion(delta);
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if let Some(unlock) = self.stage.door(id) {
            if unlock.on_window_event(&event) {
                self.quit(event_loop);
            }
            return;
        }
        let list = self.stage.list().filter(|list| list.picker.is(id));
        if let Some(List { picker, .. }) = list {
            let next = picker.on_window_event(&event);
            self.go_on(event_loop, next);
        } else if let Stage::View(viewer) = &mut self.stage {
            if let Some(go) = viewer.app.window_event(event_loop, id, event) {
                self.go(event_loop, go);
            }
        } else if let Stage::Leaving(leaving) = &mut self.stage
            && leaving
                .windows
                .on_event(id, &event, &mut leaving.unfinished)
        {
            self.quit(event_loop);
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if let Stage::View(viewer) = &mut self.stage
            && let Some(go) = viewer.app.on_idle(event_loop)
        {
            self.go(event_loop, go);
        }
        let held = matches!(&self.stage, Stage::View(viewer) if viewer.app.hold.held);
        if std::mem::replace(&mut self.device_events, held) != held {
            event_loop.listen_device_events(if held { WhenFocused } else { Never });
        }
        if let Some(list) = self.stage.list() {
            let next = list.picker.draw_if_due();
            self.go_on(event_loop, next);
        }
        if let Stage::Locked(door) = &mut self.stage
            && door.unlock.draw_if_due()
        {
            self.quit(event_loop);
        }
        let list = self.stage.list().and_then(|list| list.picker.redraw_at());
        let stage = match &self.stage {
            Stage::Locked(door) => door.unlock.redraw_at(),
            Stage::View(viewer) => viewer.app.wake_at(),
            Stage::List(_) | Stage::Leaving(_) | Stage::Over => None,
        };
        let wake_at = stage.into_iter().chain(list).min();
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
            Stage::Locked(_) | Stage::Leaving(_) | Stage::Over => {}
        }
    }

    /// The target of a viewer lets go of every key and button, also where the system ends the app.
    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        self.quit(event_loop);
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
