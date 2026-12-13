use std::collections::HashMap;
use std::future::Future;

use tokio::task::AbortHandle;

use crate::send::SendWait;
use crate::task::{SpawnOptions, run_blocking};
use crate::{Context, DefaultActorId, TaskId};

/// The former name of [`SendWait`].
#[deprecated(since = "0.1.9", note = "use `SendWait` and its `send_wait`")]
pub trait ReplySender<M>: SendWait<M> {
    fn send_reply(&self, message: M) -> impl Future<Output = Result<(), M>> + Send {
        self.send_wait(message)
    }
}

#[allow(deprecated)]
impl<M, S: SendWait<M>> ReplySender<M> for S {}

/// Child tasks of an actor: they are aborted when the set is dropped (the actor stopped) or by [`Self::abort`].
///
/// Long operations of an actor run as children and report their results as messages to the actor
/// ([`Self::spawn_report`]), so that the actor keeps handling other messages meanwhile.
pub struct Children<ActorId = DefaultActorId> {
    ctx: Context<ActorId>,
    tasks: HashMap<TaskId, AbortHandle>,
}

impl<ActorId> Children<ActorId> {
    pub fn new(ctx: &Context<ActorId>) -> Self {
        Self {
            ctx: ctx.clone(),
            tasks: HashMap::new(),
        }
    }

    pub fn spawn<T>(&mut self, future: T) -> TaskId
    where
        T: Future<Output = ()> + Send + 'static,
    {
        self.spawn_with(SpawnOptions::default(), future)
    }

    pub fn spawn_with<T>(&mut self, options: SpawnOptions, future: T) -> TaskId
    where
        T: Future<Output = ()> + Send + 'static,
    {
        self.tasks.retain(|_, task| !task.is_finished());
        let id = self.ctx.spawn_with(options, future);
        // a task that is already finished has no handle
        if let Some(task) = self.ctx.handles().abort_handle(&id) {
            self.tasks.insert(id, task);
        }
        id
    }

    /// Runs `future` and reports its result, wrapped by `wrap`, as a message to `sender` — usually the channel of
    /// the actor itself. If the receiver is gone, the result is dropped.
    pub fn spawn_report<T, M>(
        &mut self,
        future: impl Future<Output = T> + Send + 'static,
        sender: impl SendWait<M>,
        wrap: impl FnOnce(T) -> M + Send + 'static,
    ) -> TaskId
    where
        M: Send + 'static,
    {
        self.spawn_report_with(SpawnOptions::default(), future, sender, wrap)
    }

    pub fn spawn_report_with<T, M>(
        &mut self,
        options: SpawnOptions,
        future: impl Future<Output = T> + Send + 'static,
        sender: impl SendWait<M>,
        wrap: impl FnOnce(T) -> M + Send + 'static,
    ) -> TaskId
    where
        M: Send + 'static,
    {
        self.spawn_with(options, async move {
            let message = wrap(future.await);
            sender.send_wait(message).await.ok();
        })
    }

    /// As [`Self::spawn_report`] for a blocking `work` — a long computation, synchronous I/O: it runs off the async
    /// threads, so the event loop of the actor goes on, and its result comes as a message.
    ///
    /// A blocking work cannot be stopped once it runs: when the child is aborted — the actor has stopped — the work
    /// runs to its end and the result is dropped.
    pub fn spawn_blocking_report<T, M>(
        &mut self,
        work: impl FnOnce() -> T + Send + 'static,
        sender: impl SendWait<M>,
        wrap: impl FnOnce(T) -> M + Send + 'static,
    ) -> TaskId
    where
        T: Send + 'static,
        M: Send + 'static,
    {
        self.spawn_blocking_report_with(SpawnOptions::default(), work, sender, wrap)
    }

    pub fn spawn_blocking_report_with<T, M>(
        &mut self,
        options: SpawnOptions,
        work: impl FnOnce() -> T + Send + 'static,
        sender: impl SendWait<M>,
        wrap: impl FnOnce(T) -> M + Send + 'static,
    ) -> TaskId
    where
        T: Send + 'static,
        M: Send + 'static,
    {
        self.spawn_report_with(options, run_blocking(work), sender, wrap)
    }

    /// The former name of [`Self::spawn_report`].
    #[deprecated(since = "0.1.9", note = "use `spawn_report`")]
    pub fn spawn_reply<T, M>(
        &mut self,
        future: impl Future<Output = T> + Send + 'static,
        sender: impl SendWait<M>,
        wrap: impl FnOnce(T) -> M + Send + 'static,
    ) -> TaskId
    where
        M: Send + 'static,
    {
        self.spawn_report(future, sender, wrap)
    }

    /// The former name of [`Self::spawn_report_with`].
    #[deprecated(since = "0.1.9", note = "use `spawn_report_with`")]
    pub fn spawn_reply_with<T, M>(
        &mut self,
        options: SpawnOptions,
        future: impl Future<Output = T> + Send + 'static,
        sender: impl SendWait<M>,
        wrap: impl FnOnce(T) -> M + Send + 'static,
    ) -> TaskId
    where
        M: Send + 'static,
    {
        self.spawn_report_with(options, future, sender, wrap)
    }

    /// Aborts the child. `false` - it is not a running child of this set.
    pub fn abort(&mut self, id: &TaskId) -> bool {
        match self.tasks.remove(id) {
            Some(task) if !task.is_finished() => {
                task.abort();
                true
            },
            _ => false,
        }
    }

    pub fn abort_all(&mut self) {
        for (_, task) in self.tasks.drain() {
            task.abort();
        }
    }

    /// Whether the child is still running.
    pub fn is_running(&self, id: &TaskId) -> bool {
        self.tasks.get(id).is_some_and(|task| !task.is_finished())
    }

    /// Number of running children.
    pub fn len(&self) -> usize {
        self.tasks.values().filter(|task| !task.is_finished()).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<ActorId> Drop for Children<ActorId> {
    fn drop(&mut self) {
        self.abort_all();
    }
}
