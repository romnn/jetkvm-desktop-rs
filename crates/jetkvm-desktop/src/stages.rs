//! The app in its one event loop: the window that asks for the machine, unless one is named, and then
//! the viewer.

use color_eyre::eyre::{self, WrapErr as _};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use winit::application::ApplicationHandler;
use winit::event::{StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::WindowId;

use crate::app::App;
use crate::config::{Config, Target};
use crate::picker::{Next, Picker};
use crate::{Options, QUIT_PATIENCE, UserEvent, graphics};

/// Shows the screen of `target` until the user closes the viewer, or of the machine they pick when
/// there is none.
pub fn run(
    event_loop: EventLoop<UserEvent>,
    target: Option<Target>,
    options: &Options,
    config: &Config,
    runtime: &tokio::runtime::Runtime,
) -> eyre::Result<()> {
    let start = Start {
        options,
        config,
        proxy: event_loop.create_proxy(),
        runtime: runtime.handle().clone(),
        instance: graphics::instance(event_loop.owned_display_handle(), runtime),
    };
    let stage = if let Some(target) = target {
        Stage::View(Box::new(start.viewer(target)?))
    } else {
        Stage::Pick(Box::new(Picker::new(
            config,
            start.runtime.clone(),
            start.instance.clone(),
            start.proxy.clone(),
        )))
    };
    let mut stages = Stages {
        stage,
        start,
        failure: None,
    };
    event_loop.run_app(&mut stages)?;
    let mut leads_to_list = false;
    if let Stage::View(viewer) = stages.stage {
        leads_to_list = viewer.app.leads_to_list();
        viewer.close(runtime);
    }
    if let Some(failure) = stages.failure {
        return Err(failure);
    }
    if leads_to_list {
        crate::start_with_list().wrap_err("the list of computers did not open")?;
    }
    Ok(())
}

struct Stages<'a> {
    stage: Stage<'a>,
    start: Start<'a>,
    /// Why the app ended before its time.
    failure: Option<eyre::Report>,
}

enum Stage<'a> {
    Pick(Box<Picker<'a>>),
    View(Box<Viewer>),
}

/// What it takes to start a viewer.
struct Start<'a> {
    options: &'a Options,
    config: &'a Config,
    proxy: EventLoopProxy<UserEvent>,
    runtime: tokio::runtime::Handle,
    /// The one instance of the graphics driver, for every window but the side window with OpenGL.
    /// On Wayland, NVIDIA's crashes when one instance goes while another begins.
    instance: wgpu::Instance,
}

struct Viewer {
    app: App,
    /// Saves the settings that the user changes, until the app is gone.
    saving: JoinHandle<()>,
}

impl Start<'_> {
    fn viewer(&self, target: Target) -> eyre::Result<Viewer> {
        let Target {
            route,
            settings,
            place,
        } = target;
        let preferences = self.options.preferences(settings, self.config)?;
        let (changes, to_save) = mpsc::unbounded_channel();
        Ok(Viewer {
            app: App::new(
                self.runtime.clone(),
                self.instance.clone(),
                self.proxy.clone(),
                route,
                preferences,
                changes,
            ),
            saving: self
                .runtime
                .spawn(place.save_all(to_save, self.proxy.clone().into())),
        })
    }
}

impl Viewer {
    fn close(self, runtime: &tokio::runtime::Runtime) {
        let Self { mut app, saving } = self;
        // Closing releases every key and button the target holds, which stopping the runtime
        // first would cut short.
        for session in app.take_sessions() {
            session.close();
            runtime.block_on(session.closed());
        }
        // Without the app nothing changes any more, so the saving ends with the last change.
        drop(app);
        let saved = runtime.block_on(async { tokio::time::timeout(QUIT_PATIENCE, saving).await });
        if saved.is_err() {
            tracing::warn!("the last change of the settings was not saved in time");
        }
    }
}

impl Stages<'_> {
    /// Goes on with what came of an event in the window that asks for the machine.
    fn go_on(&mut self, event_loop: &ActiveEventLoop, next: eyre::Result<Next>) {
        let viewer = match next {
            Ok(Next::Ask) => return,
            Ok(Next::Quit) => return event_loop.exit(),
            Ok(Next::Connect(target)) => self.start.viewer(*target),
            Ok(Next::Paired(target)) => self.start.viewer(*target).map(|mut viewer| {
                viewer.app.say_paired();
                viewer
            }),
            Err(err) => Err(err),
        };
        match viewer {
            Ok(mut viewer) => {
                // The loop has started already, so the viewer hears of it here.
                viewer.app.new_events(StartCause::Init);
                // The picker goes before the viewer opens: with OpenGL, both draw through one
                // context, which wgpu locks for each apart, and it panics when the picker's surface
                // goes while the viewer's shaders compile on their thread.
                self.stage = Stage::View(Box::new(viewer));
                self.resumed(event_loop);
            }
            Err(err) => self.end_after_failure(event_loop, Err(err)),
        }
    }

    /// Ends the app if what it `opened` failed, which `run` returns then.
    fn end_after_failure(&mut self, event_loop: &ActiveEventLoop, opened: eyre::Result<()>) {
        if let Err(err) = opened {
            self.failure = Some(err);
            event_loop.exit();
        }
    }
}

impl ApplicationHandler<UserEvent> for Stages<'_> {
    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        match &mut self.stage {
            Stage::Pick(picker) => {
                if matches!(cause, StartCause::ResumeTimeReached { .. }) {
                    event_loop.set_control_flow(ControlFlow::Wait);
                    picker.redraw();
                }
            }
            Stage::View(viewer) => viewer.app.new_events(cause),
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        match &mut self.stage {
            Stage::Pick(picker) => {
                let opened = picker.open(event_loop).map(|()| Next::Ask);
                self.go_on(event_loop, opened);
            }
            Stage::View(viewer) => {
                let opened = viewer.app.open(event_loop);
                self.end_after_failure(event_loop, opened);
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match (&mut self.stage, event) {
            (Stage::Pick(picker), UserEvent::Search(finding)) => picker.on_finding(finding),
            (Stage::Pick(picker), UserEvent::PairingEnded) => picker.redraw(),
            (Stage::Pick(picker), UserEvent::Forgotten) => picker.on_forgotten(),
            (Stage::View(viewer), event) => viewer.app.user_event(event_loop, event),
            (Stage::Pick(_), event) => tracing::debug!(?event, "an event before the viewer"),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        match &mut self.stage {
            Stage::Pick(picker) => {
                let next = picker.on_window_event(event_loop, &event);
                self.go_on(event_loop, Ok(next));
            }
            Stage::View(viewer) => viewer.app.window_event(event_loop, id, event),
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if let Stage::View(viewer) = &mut self.stage {
            viewer.app.about_to_wait(event_loop);
        }
    }

    /// The windows go while the event loop still has its connection to the display.
    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        match &mut self.stage {
            Stage::Pick(picker) => picker.close(),
            Stage::View(viewer) => viewer.app.exiting(),
        }
    }
}
