pub use self::broadcast::BroadcastChannel;
pub use self::mpsc::{MpscChannel, UnboundedMpscChannel};
pub use self::watch::WatchChannel;

pub mod broadcast;
pub mod mpsc;
pub mod watch;

/// The capacity of a bounded channel, unless its message says otherwise ([`Message::CAPACITY`]).
pub const DEFAULT_CAPACITY: usize = 1024;

pub trait Channel: Send {
    type Sender;
    type Receiver;

    fn create() -> Self;

    /// The channel of the actor `actor_id`. A channel that has a use for the id — to name itself in its metrics or
    /// logs — overrides this; the others are created as usual.
    fn actor_create(_actor_id: impl Into<String>) -> Self
    where
        Self: Sized,
    {
        Self::create()
    }

    /// The channel with room for `capacity` messages ([`Message::CAPACITY`]). A channel without a capacity — an
    /// unbounded or a watch one — is created as usual.
    fn with_capacity(_capacity: usize) -> Self
    where
        Self: Sized,
    {
        Self::create()
    }

    /// The channel of the actor `actor_id` with room for `capacity` messages. By default it is
    /// [`Self::actor_create`], so a channel that overrides that one stays as it is.
    fn actor_with_capacity(actor_id: impl Into<String>, _capacity: usize) -> Self
    where
        Self: Sized,
    {
        Self::actor_create(actor_id)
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

    /// How many messages the channel holds, if it is a bounded one: a full mpsc channel makes its
    /// senders wait (`send`, `ask_wait`) or refuses the message (`try_send`, `ask`).
    const CAPACITY: usize = DEFAULT_CAPACITY;

    fn create_channel() -> Self::Channel {
        Self::Channel::with_capacity(Self::CAPACITY)
    }

    fn create_actor_channel(actor_id: impl Into<String>) -> Self::Channel {
        Self::Channel::actor_with_capacity(actor_id, Self::CAPACITY)
    }
}

pub type Sender<T> = <<T as Message>::Channel as Channel>::Sender;
pub type Receiver<T> = <<T as Message>::Channel as Channel>::Receiver;
