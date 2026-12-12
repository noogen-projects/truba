use std::future::Future;

use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{broadcast, mpsc};

/// Sends a message without waiting: on failure the reason comes back with the message.
///
/// The async counterpart, which waits for room in a bounded channel, is [`SendWait`].
pub trait TrySend<M> {
    fn try_send(&self, message: M) -> Result<(), TrySendError<M>>;
}

impl<M> TrySend<M> for mpsc::Sender<M> {
    fn try_send(&self, message: M) -> Result<(), TrySendError<M>> {
        mpsc::Sender::try_send(self, message)
    }
}

impl<M> TrySend<M> for mpsc::UnboundedSender<M> {
    fn try_send(&self, message: M) -> Result<(), TrySendError<M>> {
        self.send(message).map_err(Into::into)
    }
}

impl<M> TrySend<M> for broadcast::Sender<M> {
    fn try_send(&self, message: M) -> Result<(), TrySendError<M>> {
        self.send(message).map(drop).map_err(|err| TrySendError::Closed(err.0))
    }
}

/// Sends a message, waiting for room in a bounded channel: `Err` gives the message back if the receiver is gone.
///
/// The counterpart that does not wait is [`TrySend`].
pub trait SendWait<M>: Send + 'static {
    fn send_wait(&self, message: M) -> impl Future<Output = Result<(), M>> + Send;
}

impl<M: Send + 'static> SendWait<M> for mpsc::Sender<M> {
    async fn send_wait(&self, message: M) -> Result<(), M> {
        self.send(message).await.map_err(|err| err.0)
    }
}

impl<M: Send + 'static> SendWait<M> for mpsc::UnboundedSender<M> {
    async fn send_wait(&self, message: M) -> Result<(), M> {
        self.send(message).map_err(|err| err.0)
    }
}

impl<M: Send + 'static> SendWait<M> for broadcast::Sender<M> {
    async fn send_wait(&self, message: M) -> Result<(), M> {
        self.send(message).map(drop).map_err(|err| err.0)
    }
}
