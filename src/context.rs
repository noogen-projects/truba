use std::borrow::Borrow;
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::hash::Hash;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::time::Duration;

use futures::{FutureExt, future};
use parking_lot::{Mutex, MutexGuard};
use tokio::runtime::Handle;
use tokio::sync::broadcast;
use tokio::task::{self, AbortHandle, JoinError, JoinHandle};

use crate::system::ActorShutdown;
use crate::task::{SpawnOptions, TaskFailed, TaskFailures, panic_reason, run_blocking};
use crate::{Channel, Message, System, TaskId, WatchChannel};

#[derive(Clone, Default)]
pub struct TaskHandles {
    handles: Arc<Mutex<HashMap<TaskId, JoinHandle<()>>>>,
}

impl TaskHandles {
    pub fn add(&self, id: TaskId, handle: JoinHandle<()>) {
        self.handles.lock().insert(id, handle);
    }

    pub fn remove(&self, id: &TaskId) -> Option<JoinHandle<()>> {
        self.handles.lock().remove(id)
    }

    /// Handle to abort the task, if it is not finished yet.
    pub fn abort_handle(&self, id: &TaskId) -> Option<AbortHandle> {
        self.handles.lock().get(id).map(JoinHandle::abort_handle)
    }

    // Spawns under the lock: a task finished before its handle is added would leave the handle forever
    fn spawn(&self, id: TaskId, spawn: impl FnOnce() -> JoinHandle<()>) {
        let mut handles = self.handles.lock();
        handles.insert(id, spawn());
    }

    pub fn is_empty(&self) -> bool {
        self.handles.lock().is_empty()
    }

    pub fn len(&self) -> usize {
        self.handles.lock().len()
    }

    /// Waits for the task. A task does not wait for itself: joining the current task returns at once.
    pub async fn join(&self, id: &TaskId) -> Result<(), JoinError> {
        match self.remove(id) {
            Some(handle) if is_current(&handle) => {
                self.add(*id, handle);
                Ok(())
            },
            Some(handle) => handle.await,
            None => Ok(()),
        }
    }

    /// Waits for all the tasks except the current one: a task of the context does not wait for itself.
    pub async fn join_all(&self) {
        let handles: Vec<_> = self
            .handles
            .lock()
            .drain()
            .map(|(_, handle)| handle)
            .filter(|handle| !is_current(handle))
            .collect();
        future::join_all(handles).await;
    }
}

fn is_current(handle: &JoinHandle<()>) -> bool {
    task::try_id() == Some(handle.id())
}

// Removes the task handle when the task completes or is aborted. The handle of a panicked task stays until it is
// joined: joining returns the panic
struct RemoveHandle {
    handles: TaskHandles,
    id: TaskId,
    keep: bool,
}

impl Drop for RemoveHandle {
    fn drop(&mut self) {
        if !self.keep {
            self.handles.remove(&self.id);
        }
    }
}

/// The running tasks of the actors, by their ids. A task takes itself out when it finishes, however it does — it
/// completes, panics or is aborted — so whatever is here is still running.
struct ActorTasks<ActorId> {
    tasks: Arc<Mutex<HashMap<ActorId, Vec<TaskId>>>>,
}

// Not derived: the derives would require `ActorId: Clone`
impl<ActorId> Clone for ActorTasks<ActorId> {
    fn clone(&self) -> Self {
        Self {
            tasks: self.tasks.clone(),
        }
    }
}

// Not derived: the derives would require `ActorId: Default`
impl<ActorId> Default for ActorTasks<ActorId> {
    fn default() -> Self {
        Self {
            tasks: Default::default(),
        }
    }
}

impl<ActorId: Eq + Hash> ActorTasks<ActorId> {
    fn add(&self, actor_id: ActorId, task_id: TaskId) {
        self.tasks.lock().entry(actor_id).or_default().push(task_id);
    }

    fn remove(&self, actor_id: &ActorId, task_id: TaskId) {
        let mut tasks = self.tasks.lock();
        if let Some(actor_tasks) = tasks.get_mut(actor_id) {
            actor_tasks.retain(|id| *id != task_id);
            if actor_tasks.is_empty() {
                tasks.remove(actor_id);
            }
        }
    }

    fn running(&self, actor_id: &ActorId) -> Vec<TaskId> {
        self.tasks.lock().get(actor_id).cloned().unwrap_or_default()
    }

    /// Takes the tasks of the actor out: they are no longer its tasks.
    fn take(&self, actor_id: &ActorId) -> Vec<TaskId> {
        self.tasks.lock().remove(actor_id).unwrap_or_default()
    }
}

// Takes the task out of the tasks of its actor when the task finishes or is dropped without having run
struct RemoveActorTask<ActorId: Eq + Hash> {
    tasks: ActorTasks<ActorId>,
    actor_id: ActorId,
    task_id: TaskId,
}

impl<ActorId: Eq + Hash> Drop for RemoveActorTask<ActorId> {
    fn drop(&mut self) {
        self.tasks.remove(&self.actor_id, self.task_id);
    }
}

pub type DefaultActorId = String;
pub type DefaultContext = Context<DefaultActorId>;

pub struct Context<ActorId = DefaultActorId> {
    system: Arc<Mutex<System<ActorId>>>,
    handles: TaskHandles,
    failures: TaskFailures,
    /// The tasks spawned as tasks of the actors ([`Self::spawn_actor`])
    actor_tasks: ActorTasks<ActorId>,
}

// Not derived: the derive would require `ActorId: Clone`
impl<ActorId> Clone for Context<ActorId> {
    fn clone(&self) -> Self {
        Self {
            system: self.system.clone(),
            handles: self.handles.clone(),
            failures: self.failures.clone(),
            actor_tasks: self.actor_tasks.clone(),
        }
    }
}

impl<ActorId> Default for Context<ActorId> {
    fn default() -> Self {
        Self {
            system: Default::default(),
            handles: Default::default(),
            failures: Default::default(),
            actor_tasks: Default::default(),
        }
    }
}

impl<ActorId> Context<ActorId> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_system(system: System<ActorId>) -> Self {
        Self {
            system: Arc::new(Mutex::new(system)),
            handles: Default::default(),
            failures: Default::default(),
            actor_tasks: Default::default(),
        }
    }

    /// Spawns the task on the current runtime.
    pub fn spawn<T>(&self, future: T) -> TaskId
    where
        T: Future<Output = ()> + Send + 'static,
    {
        self.spawn_with(SpawnOptions::default(), future)
    }

    /// Spawns the task with the name for failure reports ([`TaskFailed::name`]).
    pub fn spawn_named<T>(&self, name: impl Into<String>, future: T) -> TaskId
    where
        T: Future<Output = ()> + Send + 'static,
    {
        self.spawn_with(SpawnOptions::new().name(name), future)
    }

    /// Spawns the task on the given runtime.
    pub fn spawn_on<T>(&self, runtime: impl Into<Handle>, future: T) -> TaskId
    where
        T: Future<Output = ()> + Send + 'static,
    {
        self.spawn_with(SpawnOptions::new().on(runtime.into()), future)
    }

    /// Spawns the task with the options. A panic of the task is reported ([`Self::task_failures`]) and then
    /// propagated as usual: joining the task returns the panic error.
    pub fn spawn_with<T>(&self, options: SpawnOptions, future: T) -> TaskId
    where
        T: Future<Output = ()> + Send + 'static,
    {
        let task_id = self.system().next_task_id();
        self.spawn_task(task_id, options, future);
        task_id
    }

    /// Spawns the blocking `work` — a long computation, synchronous I/O — as a task of the context, off the async
    /// threads (`tokio::task::spawn_blocking`): it is joined, waited for by [`Self::shutdown`] and its panic is
    /// reported as of any other task.
    ///
    /// A blocking work cannot be stopped once it runs: aborting the task only stops waiting for it.
    pub fn spawn_blocking(&self, work: impl FnOnce() + Send + 'static) -> TaskId {
        self.spawn_blocking_with(SpawnOptions::default(), work)
    }

    /// As [`Self::spawn_blocking`], with the options: the work runs on the blocking threads of the runtime of the
    /// options.
    pub fn spawn_blocking_with(&self, options: SpawnOptions, work: impl FnOnce() + Send + 'static) -> TaskId {
        self.spawn_with(options, run_blocking(work))
    }

    fn spawn_task<T>(&self, task_id: TaskId, options: SpawnOptions, future: T)
    where
        T: Future<Output = ()> + Send + 'static,
    {
        let SpawnOptions { name, runtime } = options;
        let remove = RemoveHandle {
            handles: self.handles.clone(),
            id: task_id,
            keep: false,
        };
        let failures = self.failures.clone();

        let task = async move {
            if let Err(panic) = AssertUnwindSafe(future).catch_unwind().await {
                let mut remove = remove;
                remove.keep = true;
                failures.report(TaskFailed {
                    task_id,
                    name,
                    reason: panic_reason(&*panic),
                });
                panic::resume_unwind(panic);
            }
        };

        self.handles.spawn(task_id, || match &runtime {
            Some(runtime) => runtime.spawn(task),
            None => tokio::spawn(task),
        });
    }

    /// Aborts the task. `false` - the task is already finished.
    pub fn abort(&self, id: &TaskId) -> bool {
        match self.handles.abort_handle(id) {
            Some(handle) => {
                handle.abort();
                true
            },
            None => false,
        }
    }

    /// Panics of the context tasks since the subscription; earlier ones are in [`Self::failed`].
    pub fn task_failures(&self) -> broadcast::Receiver<TaskFailed> {
        self.failures.subscribe()
    }

    /// Panics of the context tasks so far.
    pub fn failed(&self) -> Vec<TaskFailed> {
        self.failures.failed()
    }

    /// Waits for the first panic of a context task, or returns it if it has already happened. Cancel safe.
    pub async fn task_failed(&self) -> TaskFailed {
        self.failures.first().await
    }

    pub fn extract_channel<M: Message>(&self) -> Option<M::Channel> {
        self.system().extract_channel::<M>()
    }

    pub fn get_sender<M: Message>(&self) -> Option<<M::Channel as Channel>::Sender> {
        self.system().get_channel::<M>().map(|channel| channel.sender())
    }

    pub fn sender_of_custom_channel<M: Message>(
        &self,
        constructor: impl FnOnce() -> M::Channel,
    ) -> <M::Channel as Channel>::Sender {
        self.system().sender_of_custom_channel::<M>(constructor)
    }

    pub fn receiver_of_custom_channel<M: Message>(
        &self,
        constructor: impl FnOnce() -> M::Channel,
    ) -> <M::Channel as Channel>::Receiver {
        self.system().receiver_of_custom_channel::<M>(constructor)
    }

    pub fn sender<M: Message>(&self) -> <M::Channel as Channel>::Sender {
        self.system().sender::<M>()
    }

    /// The receiver of the channel of the message. A channel with a single receiver (mpsc) gives it once: taking
    /// it again while the first one is alive is a bug — the new one would get nothing — and panics in debug builds.
    /// When the first one is dropped, the channel is made anew. [`Self::try_receiver`] gives `None` instead.
    pub fn receiver<M: Message>(&self) -> <M::Channel as Channel>::Receiver {
        self.system().receiver::<M>()
    }

    /// As [`Self::sender`], but `None` if the channel has a single sender (watch) and it is taken already.
    pub fn try_sender<M: Message>(&self) -> Option<<M::Channel as Channel>::Sender> {
        self.system().try_sender::<M>()
    }

    /// As [`Self::receiver`], but `None` if the channel has a single receiver (mpsc) and it is taken already.
    pub fn try_receiver<M: Message>(&self) -> Option<<M::Channel as Channel>::Receiver> {
        self.system().try_receiver::<M>()
    }

    pub fn is_channel_closed<M: Message>(&self) -> Option<bool> {
        self.system().get_channel::<M>().map(|channel| channel.is_closed())
    }

    pub fn system(&self) -> MutexGuard<'_, System<ActorId>> {
        self.system.lock()
    }

    pub async fn shutdown(&self) {
        self.system().shutdown();
        self.join_all().await
    }

    pub async fn join_all(&self) {
        self.handles.join_all().await
    }

    pub async fn join(&self, id: &TaskId) -> Result<(), JoinError> {
        self.handles.join(id).await
    }

    pub fn handles(&self) -> &TaskHandles {
        &self.handles
    }
}

impl<ActorId: Eq + Hash + Clone + Send + 'static> Context<ActorId> {
    /// Spawns the task as one of the actor: [`Self::stop_actor`] waits for it.
    pub fn spawn_actor<T>(&self, actor_id: impl Into<ActorId>, future: T) -> TaskId
    where
        T: Future<Output = ()> + Send + 'static,
    {
        self.spawn_actor_with(actor_id, SpawnOptions::default(), future)
    }

    pub fn spawn_actor_with<T>(&self, actor_id: impl Into<ActorId>, options: SpawnOptions, future: T) -> TaskId
    where
        T: Future<Output = ()> + Send + 'static,
    {
        let actor_id = actor_id.into();
        let task_id = self.system().next_task_id();

        // Recorded before the task is spawned, and taken out by the task itself when it is over
        self.actor_tasks.add(actor_id.clone(), task_id);
        let remove = RemoveActorTask {
            tasks: self.actor_tasks.clone(),
            actor_id,
            task_id,
        };
        self.spawn_task(task_id, options, async move {
            let _remove = remove;
            future.await
        });
        task_id
    }
}

impl<ActorId: Eq + Hash> Context<ActorId> {
    /// The tasks of the actor that are running.
    pub fn actor_tasks(&self, actor_id: &ActorId) -> Vec<TaskId> {
        self.actor_tasks.running(actor_id)
    }

    /// Removes all the channels of the actor and the record of its tasks, without stopping them: the senders and
    /// receivers that are held go on working, a new one is of a new channel. `false` - there is no such actor.
    pub fn remove_actor(&self, actor_id: &ActorId) -> bool {
        let had_tasks = !self.actor_tasks.take(actor_id).is_empty();
        self.system().remove_actor(actor_id) || had_tasks
    }

    /// Whether the actor has channels or running tasks.
    pub fn has_actor(&self, actor_id: &ActorId) -> bool {
        self.system().has_actor(actor_id) || !self.actor_tasks(actor_id).is_empty()
    }

    // The tasks are taken out: the stop that signals is the one that waits for them
    fn signal_actor_shutdown(&self, actor_id: &ActorId) -> Vec<TaskId>
    where
        ActorId: Clone,
    {
        self.system()
            .actor_sender_of_custom_channel::<ActorShutdown>(actor_id.clone(), WatchChannel::create)
            .send_replace(Some(ActorShutdown));
        self.actor_tasks.take(actor_id)
    }

    /// Stops the actor: signals [`ActorShutdown`] to it, waits for its tasks ([`Self::spawn_actor`]) and removes it
    /// from the system. An actor run with [`spawn_actor_event_loop!`](crate::spawn_actor_event_loop) breaks its loop
    /// on the signal; the other tasks of the actor have to watch `ctx.actor_receiver::<ActorShutdown>(actor_id)`
    /// themselves, or they are waited for until they finish - see [`Self::stop_actor_within`].
    ///
    /// The other actors and the system go on. The actor can be run again after: it gets new channels.
    pub async fn stop_actor(&self, actor_id: &ActorId)
    where
        ActorId: Clone,
    {
        for task_id in self.signal_actor_shutdown(actor_id) {
            self.join(&task_id).await.ok();
        }
        self.remove_actor(actor_id);
    }

    /// As [`Self::stop_actor`], but the tasks of the actor that have not finished in `timeout` are aborted.
    /// `false` - some were.
    pub async fn stop_actor_within(&self, actor_id: &ActorId, timeout: Duration) -> bool
    where
        ActorId: Clone,
    {
        let task_ids = self.signal_actor_shutdown(actor_id);
        let join = async {
            for task_id in &task_ids {
                self.join(task_id).await.ok();
            }
        };
        let stopped = tokio::time::timeout(timeout, join).await.is_ok();
        if !stopped {
            for task_id in &task_ids {
                self.abort(task_id);
            }
            for task_id in &task_ids {
                self.join(task_id).await.ok();
            }
        }
        self.remove_actor(actor_id);
        stopped
    }

    pub fn extract_actor_channel<M: Message>(&self, actor_id: &ActorId) -> Option<M::Channel> {
        self.system().extract_actor_channel::<M>(actor_id)
    }

    pub fn get_actor_sender<M: Message>(&self, actor_id: &ActorId) -> Option<<M::Channel as Channel>::Sender> {
        self.system()
            .get_actor_channel::<M>(actor_id)
            .map(|channel| channel.sender())
    }

    pub fn actor_sender_of_custom_channel<M: Message>(
        &self,
        actor_id: ActorId,
        constructor: impl FnOnce() -> M::Channel,
    ) -> <M::Channel as Channel>::Sender {
        self.system().actor_sender_of_custom_channel::<M>(actor_id, constructor)
    }

    pub fn actor_receiver_of_custom_channel<M: Message>(
        &self,
        actor_id: ActorId,
        constructor: impl FnOnce() -> M::Channel,
    ) -> <M::Channel as Channel>::Receiver {
        self.system()
            .actor_receiver_of_custom_channel::<M>(actor_id, constructor)
    }
}

// `Display`: the channel of an actor is created with the id as a string ([`Channel::actor_create`]), for the
// channels that name themselves by it. An id that is not `Display` takes its channels with the `_of_custom_channel`
// methods above
impl<ActorId: Eq + Hash + fmt::Display> Context<ActorId> {
    /// The sender of the channel of the message that is the actor's own. The id is `Display`, since the channel is
    /// created with it ([`Channel::actor_create`]); for an id that is not, there is
    /// [`Self::actor_sender_of_custom_channel`].
    pub fn actor_sender<M: Message>(&self, actor_id: impl Into<ActorId>) -> <M::Channel as Channel>::Sender {
        self.system().actor_sender::<M>(actor_id.into())
    }

    pub fn actor_receiver<M: Message>(&self, actor_id: impl Into<ActorId>) -> <M::Channel as Channel>::Receiver {
        self.system().actor_receiver::<M>(actor_id.into())
    }

    /// As [`Self::actor_sender`], but `None` if the channel has a single sender and it is taken already.
    pub fn try_actor_sender<M: Message>(
        &self,
        actor_id: impl Into<ActorId>,
    ) -> Option<<M::Channel as Channel>::Sender> {
        self.system().try_actor_sender::<M>(actor_id.into())
    }

    /// As [`Self::actor_receiver`], but `None` if the channel has a single receiver and it is taken already.
    pub fn try_actor_receiver<M: Message>(
        &self,
        actor_id: impl Into<ActorId>,
    ) -> Option<<M::Channel as Channel>::Receiver> {
        self.system().try_actor_receiver::<M>(actor_id.into())
    }

    pub fn is_actor_channel_closed<M: Message>(&self, actor_id: impl Borrow<ActorId>) -> Option<bool> {
        self.system()
            .get_actor_channel::<M>(actor_id.borrow())
            .map(|channel| channel.is_closed())
    }
}

impl<ActorId> From<System<ActorId>> for Context<ActorId> {
    fn from(system: System<ActorId>) -> Self {
        Self::from_system(system)
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::error::SendError;

    use crate::{Context, Message, MpscChannel};

    struct Value(&'static str);

    impl Message for Value {
        type Channel = MpscChannel<Self>;
    }

    #[tokio::test]
    async fn actor_channels() {
        let ctx = Context::<i32>::new();

        let sender = ctx.sender::<Value>();
        let mut receiver = ctx.receiver::<Value>();

        sender.send(Value("common")).await.ok().unwrap();
        assert_eq!(receiver.recv().await.unwrap().0, "common");

        let actor_sender = ctx.actor_sender::<Value>(1);
        let mut actor_receiver = ctx.actor_receiver::<Value>(1);

        sender.send(Value("common")).await.ok().unwrap();
        actor_sender.send(Value("actor")).await.ok().unwrap();

        assert_eq!(receiver.recv().await.unwrap().0, "common");
        assert_eq!(actor_receiver.recv().await.unwrap().0, "actor");

        let (extracted_actor_sender, _) = ctx.extract_actor_channel::<Value>(&1).unwrap().into_inner();

        extracted_actor_sender
            .send(Value("extracted actor"))
            .await
            .ok()
            .unwrap();

        assert!(receiver.try_recv().is_err());
        assert_eq!(actor_receiver.recv().await.unwrap().0, "extracted actor");

        drop(actor_receiver);

        assert!(matches!(
            actor_sender.send(Value("actor closed")).await,
            Err(SendError(Value("actor closed")))
        ));
        assert!(matches!(
            extracted_actor_sender.send(Value("actor closed")).await,
            Err(SendError(Value("actor closed")))
        ));

        sender.send(Value("common")).await.ok().unwrap();
        assert_eq!(receiver.recv().await.unwrap().0, "common");
    }

    #[tokio::test]
    async fn close_actor_channel_by_drop() {
        let ctx = Context::<i32>::new();
        let actor_sender = ctx.actor_sender::<Value>(1);
        let mut actor_receiver = ctx.actor_receiver::<Value>(1);

        actor_sender.send(Value("test")).await.ok().unwrap();
        assert_eq!(actor_receiver.recv().await.unwrap().0, "test");

        assert!(!ctx.is_actor_channel_closed::<Value>(1_i32).unwrap_or(true));
        drop(actor_receiver);
        assert!(ctx.is_actor_channel_closed::<Value>(1_i32).unwrap_or(true));
    }
}
