use std::any::Any;
use std::sync::Arc;
use std::{future, panic};

use parking_lot::Mutex;
use tokio::runtime::Handle;
use tokio::sync::broadcast;

use crate::TaskId;

/// Options of a spawned task.
#[derive(Debug, Clone, Default)]
pub struct SpawnOptions {
    pub(crate) name: Option<String>,
    pub(crate) runtime: Option<Handle>,
}

impl SpawnOptions {
    pub fn new() -> Self {
        Self::default()
    }

    /// Name of the task for failure reports ([`TaskFailed::name`]).
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Runtime to spawn the task on. Without it the task is spawned on the current runtime.
    pub fn on(mut self, runtime: Handle) -> Self {
        self.runtime = Some(runtime);
        self
    }
}

/// A task of a context panicked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskFailed {
    pub task_id: TaskId,
    pub name: Option<String>,
    /// Panic message if it is a string
    pub reason: String,
}

const FAILURES_CAPACITY: usize = 64;

#[derive(Clone)]
pub(crate) struct TaskFailures(Arc<FailuresInner>);

struct FailuresInner {
    sender: broadcast::Sender<TaskFailed>,
    failed: Mutex<Vec<TaskFailed>>,
}

impl Default for TaskFailures {
    fn default() -> Self {
        Self(Arc::new(FailuresInner {
            sender: broadcast::channel(FAILURES_CAPACITY).0,
            failed: Default::default(),
        }))
    }
}

impl TaskFailures {
    // The failure is stored before it is broadcast: a waiter subscribes before it checks the stored ones
    pub(crate) fn report(&self, failure: TaskFailed) {
        self.0.failed.lock().push(failure.clone());
        self.0.sender.send(failure).ok();
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<TaskFailed> {
        self.0.sender.subscribe()
    }

    pub(crate) fn failed(&self) -> Vec<TaskFailed> {
        self.0.failed.lock().clone()
    }

    pub(crate) async fn first(&self) -> TaskFailed {
        let mut failures = self.subscribe();
        loop {
            if let Some(failure) = self.0.failed.lock().first() {
                return failure.clone();
            }
            match failures.recv().await {
                Ok(failure) => return failure,
                // the missed failures are stored
                Err(broadcast::error::RecvError::Lagged(_)) => {},
                Err(broadcast::error::RecvError::Closed) => future::pending().await,
            }
        }
    }
}

/// Runs the blocking `work` on the blocking threads of the current runtime and waits for it. A panic of the work
/// goes on in the waiting task.
pub(crate) async fn run_blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result,
        Err(err) => match err.try_into_panic() {
            Ok(panic) => panic::resume_unwind(panic),
            // The runtime is shutting down and has dropped the work before it started
            Err(_) => future::pending().await,
        },
    }
}

pub(crate) fn panic_reason(panic: &(dyn Any + Send)) -> String {
    if let Some(reason) = panic.downcast_ref::<&str>() {
        reason.to_string()
    } else if let Some(reason) = panic.downcast_ref::<String>() {
        reason.clone()
    } else {
        "Box<dyn Any>".to_string()
    }
}
