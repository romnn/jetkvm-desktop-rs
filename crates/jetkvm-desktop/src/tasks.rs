//! What runs beside the thread of the windows for one viewer or one list.

use tokio::runtime::Handle;
use tokio::task::{AbortHandle, JoinSet};

/// The tasks of one viewer or one list, which end with it.
pub struct Tasks {
    runtime: Handle,
    running: JoinSet<()>,
    /// Those that end by themselves with what they are for, and have something to do until then.
    finishing: JoinSet<()>,
}

impl Tasks {
    pub fn new(runtime: Handle) -> Self {
        Self {
            runtime,
            running: JoinSet::new(),
            finishing: JoinSet::new(),
        }
    }

    pub fn spawn(&mut self, task: impl Future<Output = ()> + Send + 'static) -> AbortHandle {
        self.forget_ended();
        self.running.spawn_on(task, &self.runtime)
    }

    /// Runs `work` that may block, and that is done to its end.
    pub fn spawn_blocking(&mut self, work: impl FnOnce() + Send + 'static) -> AbortHandle {
        self.forget_ended();
        self.running.spawn_blocking_on(work, &self.runtime)
    }

    /// Runs a `task` that [`Self::end`] lets go on until it ends by itself.
    pub fn spawn_to_its_end(&mut self, task: impl Future<Output = ()> + Send + 'static) {
        self.finishing.spawn_on(task, &self.runtime);
    }

    fn forget_ended(&mut self) {
        while self.running.try_join_next().is_some() {}
    }

    /// Cancels ordinary work and lets the session and its devices finish closing.
    pub async fn end(mut self) {
        let finished = async { while self.finishing.join_next().await.is_some() {} };
        tokio::join!(self.running.shutdown(), finished);
    }
}
