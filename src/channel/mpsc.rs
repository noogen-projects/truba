use std::mem;
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::mpsc;

use crate::Channel;
use crate::channel::DEFAULT_CAPACITY;

pub struct MpscChannel<T> {
    sender: Arc<Mutex<mpsc::Sender<T>>>,
    receiver: Arc<Mutex<Option<mpsc::Receiver<T>>>>,
}

impl<T> MpscChannel<T> {
    pub fn new(buffer: usize) -> Self {
        let (sender, receiver) = mpsc::channel(buffer);
        Self {
            sender: Arc::new(Mutex::new(sender)),
            receiver: Arc::new(Mutex::new(Some(receiver))),
        }
    }

    #[allow(clippy::mem_replace_option_with_some)]
    pub fn into_inner(self) -> (mpsc::Sender<T>, Option<mpsc::Receiver<T>>) {
        let (sender, receiver) = mpsc::channel(1);
        (
            mem::replace(&mut *self.sender.lock(), sender),
            mem::replace(&mut *self.receiver.lock(), Some(receiver)),
        )
    }
}

impl<T: Send> Channel for MpscChannel<T> {
    type Sender = mpsc::Sender<T>;
    type Receiver = mpsc::Receiver<T>;

    fn create() -> Self {
        Self::new(DEFAULT_CAPACITY)
    }

    fn with_capacity(capacity: usize) -> Self {
        Self::new(capacity)
    }

    fn actor_with_capacity(_actor_id: impl Into<String>, capacity: usize) -> Self {
        Self::new(capacity)
    }

    fn sender(&self) -> Self::Sender {
        self.sender.lock().clone()
    }

    fn receiver(&self) -> Self::Receiver {
        self.try_receiver().unwrap_or_else(|| mpsc::channel(1).1)
    }

    fn try_receiver(&self) -> Option<Self::Receiver> {
        self.receiver.lock().take()
    }

    fn is_closed(&self) -> bool {
        self.sender.lock().is_closed()
    }
}

pub struct UnboundedMpscChannel<T> {
    sender: Arc<Mutex<mpsc::UnboundedSender<T>>>,
    receiver: Arc<Mutex<Option<mpsc::UnboundedReceiver<T>>>>,
}

impl<T: Send> Default for UnboundedMpscChannel<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Send> UnboundedMpscChannel<T> {
    pub fn new() -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();
        Self {
            sender: Arc::new(Mutex::new(sender)),
            receiver: Arc::new(Mutex::new(Some(receiver))),
        }
    }

    #[allow(clippy::mem_replace_option_with_some)]
    pub fn into_inner(self) -> (mpsc::UnboundedSender<T>, Option<mpsc::UnboundedReceiver<T>>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (
            mem::replace(&mut *self.sender.lock(), sender),
            mem::replace(&mut *self.receiver.lock(), Some(receiver)),
        )
    }
}

impl<T: Send> Channel for UnboundedMpscChannel<T> {
    type Sender = mpsc::UnboundedSender<T>;
    type Receiver = mpsc::UnboundedReceiver<T>;

    fn create() -> Self {
        Self::new()
    }

    fn sender(&self) -> Self::Sender {
        self.sender.lock().clone()
    }

    fn receiver(&self) -> Self::Receiver {
        self.try_receiver().unwrap_or_else(|| mpsc::unbounded_channel().1)
    }

    fn try_receiver(&self) -> Option<Self::Receiver> {
        self.receiver.lock().take()
    }

    fn is_closed(&self) -> bool {
        self.sender.lock().is_closed()
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::error::SendError;

    use crate::{DefaultContext, Message, UnboundedMpscChannel};

    #[tokio::test]
    async fn extract_unbounded_channel() {
        struct Value(&'static str);

        impl Message for Value {
            type Channel = UnboundedMpscChannel<Self>;
        }

        let ctx = DefaultContext::new();

        assert!(ctx.extract_channel::<Value>().is_none());

        let sender = ctx.sender::<Value>();
        let mut receiver = ctx.receiver::<Value>();

        sender.send(Value("inside")).ok().unwrap();
        assert_eq!(receiver.recv().await.unwrap().0, "inside");

        let (extracted_sender, _) = ctx.extract_channel::<Value>().unwrap().into_inner();

        extracted_sender.send(Value("extracted")).ok().unwrap();
        assert_eq!(receiver.recv().await.unwrap().0, "extracted");

        drop(sender);
        drop(extracted_sender);
        assert!(receiver.recv().await.is_none());

        let sender = ctx.sender::<Value>();
        drop(sender);

        let (sender, receiver) = ctx.extract_channel::<Value>().unwrap().into_inner();
        let mut receiver = receiver.unwrap();

        sender.send(Value("extracted")).ok().unwrap();
        assert_eq!(receiver.recv().await.unwrap().0, "extracted");

        drop(sender);
        assert!(receiver.recv().await.is_none());

        let mut receiver = ctx.receiver::<Value>();
        let (sender, _) = ctx.extract_channel::<Value>().unwrap().into_inner();

        sender.send(Value("extracted")).ok().unwrap();
        assert_eq!(receiver.recv().await.unwrap().0, "extracted");

        drop(sender);
        assert!(receiver.recv().await.is_none());

        let mut receiver = ctx.receiver::<Value>();
        let (sender, _) = ctx.extract_channel::<Value>().unwrap().into_inner();

        sender.send(Value("extracted")).ok().unwrap();
        assert_eq!(receiver.recv().await.unwrap().0, "extracted");

        drop(receiver);
        assert!(matches!(sender.send(Value("closed")), Err(SendError(Value("closed")))));
    }
}
