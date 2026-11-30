use std::collections::HashMap;
use std::future::Future;

use tokio::sync::{broadcast, mpsc};
use tokio::task::AbortHandle;

use crate::task::SpawnOptions;
use crate::{Context, DefaultActorId, TaskId};

/// Sender of a reply message from a child task to its actor.
pub trait ReplySender<M>: Send + 'static {
    /// Sends the message; `Err` returns it back if the receiver is gone.
    fn send_reply(&self, message: M) -> impl Future<Output = Result<(), M>> + Send;
}

impl<M: Send + 'static> ReplySender<M> for mpsc::Sender<M> {
    async fn send_reply(&self, message: M) -> Result<(), M> {
        self.send(message).await.map_err(|err| err.0)
    }
}

impl<M: Send + 'static> ReplySender<M> for mpsc::UnboundedSender<M> {
    async fn send_reply(&self, message: M) -> Result<(), M> {
        self.send(message).map_err(|err| err.0)
    }
}

impl<M: Send + 'static> ReplySender<M> for broadcast::Sender<M> {
    async fn send_reply(&self, message: M) -> Result<(), M> {
        self.send(message).map(drop).map_err(|err| err.0)
    }
}

/// Child tasks of an actor: they are aborted when the set is dropped (the actor stopped) or by [`Self::abort`].
///
/// Long operations of an actor run as children and report their results as messages to the actor
/// ([`Self::spawn_reply`]), so that the actor keeps handling other messages meanwhile.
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

    /// Runs `future` and sends its result, wrapped by `wrap`, to `sender`. If the receiver is gone, the result is
    /// dropped.
    pub fn spawn_reply<T, M>(
        &mut self,
        future: impl Future<Output = T> + Send + 'static,
        sender: impl ReplySender<M>,
        wrap: impl FnOnce(T) -> M + Send + 'static,
    ) -> TaskId
    where
        M: Send + 'static,
    {
        self.spawn_reply_with(SpawnOptions::default(), future, sender, wrap)
    }

    pub fn spawn_reply_with<T, M>(
        &mut self,
        options: SpawnOptions,
        future: impl Future<Output = T> + Send + 'static,
        sender: impl ReplySender<M>,
        wrap: impl FnOnce(T) -> M + Send + 'static,
    ) -> TaskId
    where
        M: Send + 'static,
    {
        self.spawn_with(options, async move {
            let message = wrap(future.await);
            sender.send_reply(message).await.ok();
        })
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
