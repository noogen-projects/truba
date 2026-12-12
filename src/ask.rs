//! Request-reply to an actor: the message carries the sender of the reply.
//!
//! ```
//! use tokio::sync::oneshot;
//! use truba::{Ask, DefaultContext, Message, MpscChannel, Reply};
//!
//! enum Request {
//!     Double(u32, oneshot::Sender<u32>),
//! }
//!
//! impl Message for Request {
//!     type Channel = MpscChannel<Self>;
//! }
//!
//! # #[tokio::main]
//! # async fn main() {
//! let ctx = DefaultContext::new();
//! let mut requests = ctx.receiver::<Request>();
//! ctx.spawn(async move {
//!     while let Some(Request::Double(value, reply_sender)) = requests.recv().await {
//!         reply_sender.reply(value * 2);
//!     }
//! });
//!
//! let doubled = ctx.sender::<Request>().ask(|reply_sender| Request::Double(21, reply_sender)).await;
//! assert_eq!(doubled.unwrap(), 42);
//! # }
//! ```

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use thiserror::Error;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::children::ReplySender;

/// Sends a message without waiting: on failure the reason comes back with the message.
///
/// The async counterpart, which waits for room in a bounded channel, is [`ReplySender`].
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

/// Why a request has got no reply.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AskError {
    /// The request is not sent: the channel is full or closed.
    #[error("request is not sent: {0}")]
    NotSent(String),

    /// The actor has dropped the sender of the reply without replying.
    #[error("request is dropped without reply")]
    Dropped,

    /// No reply within the time of [`AskReply::timeout`].
    #[error("request is not replied in time")]
    Timeout,
}

/// Request-reply to an actor through the sender of its channel.
pub trait Ask<M> {
    /// Builds the message around the sender of the reply and sends it at once, at the call; the
    /// returned [`AskReply`] waits for the reply. So the order of the requests to several actors
    /// is the order of the calls, and their replies can be awaited together.
    ///
    /// A bounded channel that is full refuses the request ([`AskError::NotSent`]); [`AskWait`]
    /// waits for room instead.
    fn ask<R>(&self, make: impl FnOnce(oneshot::Sender<R>) -> M) -> AskReply<R>;
}

impl<M, S: TrySend<M>> Ask<M> for S {
    fn ask<R>(&self, make: impl FnOnce(oneshot::Sender<R>) -> M) -> AskReply<R> {
        let (sender, receiver) = oneshot::channel();
        AskReply(match self.try_send(make(sender)) {
            Ok(()) => Ok(receiver),
            Err(err) => Err(AskError::NotSent(err.to_string())),
        })
    }
}

/// Request-reply that waits for room in a bounded channel.
pub trait AskWait<M> {
    /// As [`Ask::ask`], but the message is sent when the returned future is polled, and a full
    /// channel is waited for rather than a reason to fail.
    fn ask_wait<R: Send>(
        &self,
        make: impl FnOnce(oneshot::Sender<R>) -> M + Send,
    ) -> impl Future<Output = Result<R, AskError>> + Send;
}

impl<M: Send + 'static, S: ReplySender<M> + Sync> AskWait<M> for S {
    async fn ask_wait<R: Send>(&self, make: impl FnOnce(oneshot::Sender<R>) -> M + Send) -> Result<R, AskError> {
        let (sender, receiver) = oneshot::channel();
        self.send_reply(make(sender))
            .await
            .map_err(|_| AskError::NotSent("channel closed".into()))?;
        AskReply::from(receiver).await
    }
}

/// The reply to [`Ask::ask`]: a future of it. A request that was not sent fails when awaited.
#[must_use = "the reply should be awaited"]
pub struct AskReply<R>(Result<oneshot::Receiver<R>, AskError>);

impl<R> AskReply<R> {
    /// Waits for the reply for `duration` at most: an actor may hang in a handler.
    pub async fn timeout(self, duration: Duration) -> Result<R, AskError> {
        tokio::time::timeout(duration, self)
            .await
            .unwrap_or(Err(AskError::Timeout))
    }
}

/// The reply to a request sent otherwise than with [`Ask`].
impl<R> From<oneshot::Receiver<R>> for AskReply<R> {
    fn from(receiver: oneshot::Receiver<R>) -> Self {
        Self(Ok(receiver))
    }
}

impl<R> Future for AskReply<R> {
    type Output = Result<R, AskError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match &mut self.0 {
            Ok(receiver) => Pin::new(receiver).poll(cx).map_err(|_| AskError::Dropped),
            Err(err) => Poll::Ready(Err(err.clone())),
        }
    }
}

/// The actor side of a request: replying through the sender the message carries.
pub trait Reply<R> {
    /// Sends the reply. `false` — the asker is gone (it has dropped the [`AskReply`] or timed out),
    /// and the reply is dropped.
    fn reply(self, reply: R) -> bool;
}

impl<R> Reply<R> for oneshot::Sender<R> {
    fn reply(self, reply: R) -> bool {
        self.send(reply).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    enum Request {
        Double(u32, oneshot::Sender<u32>),
        Ignore(#[allow(dead_code)] oneshot::Sender<u32>),
    }

    #[tokio::test]
    async fn ask_sends_at_once_and_waits_for_the_reply() {
        let (sender, mut receiver) = mpsc::channel(2);
        let first = sender.ask(|reply_sender| Request::Double(2, reply_sender));
        let second = sender.ask(Request::Ignore);

        // Both requests are in the queue already, though nobody waits for the replies yet
        for _ in 0..2 {
            match receiver.try_recv().expect("request is sent at once") {
                Request::Double(value, reply_sender) => assert!(reply_sender.reply(value * 2)),
                Request::Ignore(reply_sender) => drop(reply_sender),
            }
        }
        assert_eq!(first.await, Ok(4));
        assert_eq!(second.await, Err(AskError::Dropped));

        drop(receiver);
        assert!(matches!(
            sender.ask(|reply_sender| Request::Double(1, reply_sender)).await,
            Err(AskError::NotSent(_))
        ));
    }

    #[tokio::test]
    async fn full_channel_refuses_ask_and_is_waited_by_ask_wait() {
        let (sender, mut receiver) = mpsc::channel(1);
        let queued = sender.ask(|reply_sender| Request::Double(1, reply_sender));
        assert!(matches!(
            sender.ask(|reply_sender| Request::Double(2, reply_sender)).await,
            Err(AskError::NotSent(_))
        ));

        let actor = tokio::spawn(async move {
            while let Some(request) = receiver.recv().await {
                if let Request::Double(value, reply) = request {
                    reply.reply(value * 2);
                }
            }
        });
        // Waits for the room the actor makes
        assert_eq!(
            sender.ask_wait(|reply_sender| Request::Double(3, reply_sender)).await,
            Ok(6)
        );
        assert_eq!(queued.await, Ok(2));

        drop(sender);
        actor.await.unwrap();
    }

    #[tokio::test]
    async fn ask_wait_to_a_closed_channel_is_not_sent() {
        let (sender, receiver) = mpsc::unbounded_channel();
        drop(receiver);
        assert!(matches!(
            sender.ask_wait(|reply_sender| Request::Double(1, reply_sender)).await,
            Err(AskError::NotSent(_))
        ));
    }

    #[tokio::test]
    async fn reply_is_waited_for_the_timeout_at_most() {
        let (sender, mut receiver) = mpsc::unbounded_channel();

        let reply = sender.ask(|reply_sender| Request::Double(1, reply_sender));
        let Some(Request::Double(_, reply_sender)) = receiver.recv().await else {
            panic!("request is sent");
        };
        assert_eq!(reply.timeout(Duration::from_millis(20)).await, Err(AskError::Timeout));
        // The asker is gone: the actor learns it when it replies
        assert!(!reply_sender.reply(2));

        // In time
        let reply = sender.ask(|reply_sender| Request::Double(2, reply_sender));
        let Some(Request::Double(value, reply_sender)) = receiver.recv().await else {
            panic!("request is sent");
        };
        assert!(reply_sender.reply(value * 2));
        assert_eq!(reply.timeout(Duration::from_secs(1)).await, Ok(4));
    }

    #[tokio::test]
    async fn reply_of_a_request_sent_otherwise() {
        let (sender, receiver) = oneshot::channel();
        assert!(sender.reply(7));
        assert_eq!(AskReply::from(receiver).await, Ok(7));
    }
}
