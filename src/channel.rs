pub use self::broadcast::BroadcastChannel;
pub use self::mpsc::{MpscChannel, UnboundedMpscChannel};
pub use self::watch::WatchChannel;

pub mod broadcast;
pub mod mpsc;
pub mod watch;

pub trait Channel: Send {
    type Sender;
    type Receiver;

    fn create() -> Self;

    fn actor_create(_actor_id: impl Into<String>) -> Self
    where
        Self: Sized,
    {
        Self::create()
    }

    /// The sender of the channel. A channel with a single sender ([`WatchChannel`]) hands the real one out once:
    /// while it is alive, another call gives a sender nobody listens to. [`Self::try_sender`] tells that instead.
    fn sender(&self) -> Self::Sender;

    /// The receiver of the channel. A channel with a single receiver ([`MpscChannel`], [`UnboundedMpscChannel`])
    /// hands the real one out once: while it is alive, another call gives a receiver nothing comes to.
    /// [`Self::try_receiver`] tells that instead.
    fn receiver(&self) -> Self::Receiver;

    /// The sender, or `None` if the channel has a single one and it is taken already.
    fn try_sender(&self) -> Option<Self::Sender> {
        Some(self.sender())
    }

    /// The receiver, or `None` if the channel has a single one and it is taken already.
    fn try_receiver(&self) -> Option<Self::Receiver> {
        Some(self.receiver())
    }

    fn is_closed(&self) -> bool;
}

pub trait Message: 'static {
    type Channel: Channel;

    fn create_channel() -> Self::Channel {
        Self::Channel::create()
    }

    fn create_actor_channel(actor_id: impl Into<String>) -> Self::Channel {
        Self::Channel::actor_create(actor_id)
    }
}

pub type Sender<T> = <<T as Message>::Channel as Channel>::Sender;
pub type Receiver<T> = <<T as Message>::Channel as Channel>::Receiver;
