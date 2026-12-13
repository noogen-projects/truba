use std::any::type_name;
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::hash::Hash;
use std::marker::PhantomData;

use typemap_ors::{Key, SendMap};

use crate::{Channel, Context, Message, TaskId, WatchChannel};

struct ChannelKey<M>(PhantomData<M>);

impl<M: Message> Key for ChannelKey<M> {
    type Value = M::Channel;
}

struct Channels(SendMap);

impl Default for Channels {
    fn default() -> Self {
        Self(SendMap::custom())
    }
}

// A single end of a channel that is handed out again while the first one is alive is a bug of the caller: the new
// end is dead. Loud in debug builds; release builds keep handing the dead end out, as before
fn channel_end_is_taken<M>(end: &str) {
    if cfg!(debug_assertions) {
        panic!(
            "the {end} of the `{}` channel is taken already and is alive: another one gets no messages across; \
             take it once, or use the `try_` method",
            type_name::<M>()
        );
    }
}

impl Channels {
    // The channel of the message, made anew if there is none or it is closed: its taken end is dropped
    fn get_or_insert_channel<M: Message>(&mut self, constructor: impl FnOnce() -> M::Channel) -> &M::Channel {
        if self.0.get::<ChannelKey<M>>().is_none_or(|channel| channel.is_closed()) {
            self.0.insert::<ChannelKey<M>>(constructor());
        }
        self.0
            .get::<ChannelKey<M>>()
            .expect("always present, just checked or added")
    }

    fn try_sender<M: Message>(
        &mut self,
        constructor: impl FnOnce() -> M::Channel,
    ) -> Option<<M::Channel as Channel>::Sender> {
        self.get_or_insert_channel::<M>(constructor).try_sender()
    }

    fn try_receiver<M: Message>(
        &mut self,
        constructor: impl FnOnce() -> M::Channel,
    ) -> Option<<M::Channel as Channel>::Receiver> {
        self.get_or_insert_channel::<M>(constructor).try_receiver()
    }

    fn sender<M: Message>(&mut self, constructor: impl FnOnce() -> M::Channel) -> <M::Channel as Channel>::Sender {
        let channel = self.get_or_insert_channel::<M>(constructor);
        channel.try_sender().unwrap_or_else(|| {
            channel_end_is_taken::<M>("sender");
            channel.sender()
        })
    }

    fn receiver<M: Message>(&mut self, constructor: impl FnOnce() -> M::Channel) -> <M::Channel as Channel>::Receiver {
        let channel = self.get_or_insert_channel::<M>(constructor);
        channel.try_receiver().unwrap_or_else(|| {
            channel_end_is_taken::<M>("receiver");
            channel.receiver()
        })
    }

    fn get<M: Message>(&self) -> Option<&M::Channel> {
        self.0.get::<ChannelKey<M>>()
    }

    fn remove<M: Message>(&mut self) -> Option<M::Channel> {
        self.0.remove::<ChannelKey<M>>()
    }

    fn clear(&mut self) {
        self.0.clear()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SystemShutdown;

impl Message for SystemShutdown {
    type Channel = WatchChannel<Self>;
}

/// The signal for one actor to stop, in its actor channel: sent by `Context::stop_actor`.
#[derive(Debug, Clone, Copy)]
pub struct ActorShutdown;

impl Message for ActorShutdown {
    type Channel = WatchChannel<Self>;
}

pub struct System<ActorId> {
    next_task_id: TaskId,
    channels: Channels,
    actor_channels: HashMap<ActorId, Channels>,
}

impl<ActorId> Default for System<ActorId> {
    fn default() -> Self {
        Self {
            next_task_id: TaskId(1),
            channels: Default::default(),
            actor_channels: Default::default(),
        }
    }
}

impl<ActorId: Eq + Hash> System<ActorId> {
    /// Removes all the channels of the actor. `false` - the system has none.
    pub fn remove_actor(&mut self, actor_id: &ActorId) -> bool {
        self.actor_channels.remove(actor_id).is_some()
    }

    /// Whether the system keeps channels of the actor.
    pub fn has_actor(&self, actor_id: &ActorId) -> bool {
        self.actor_channels.contains_key(actor_id)
    }

    pub fn get_actor_channel<M: Message>(&self, actor_id: &ActorId) -> Option<&M::Channel> {
        self.actor_channels.get(actor_id)?.get::<M>()
    }

    pub fn extract_actor_channel<M: Message>(&mut self, actor_id: &ActorId) -> Option<M::Channel> {
        self.actor_channels.get_mut(actor_id)?.remove::<M>()
    }

    pub fn actor_sender_of_custom_channel<M: Message>(
        &mut self,
        actor_id: ActorId,
        constructor: impl FnOnce() -> M::Channel,
    ) -> <M::Channel as Channel>::Sender {
        self.actor_channels
            .entry(actor_id)
            .or_default()
            .sender::<M>(constructor)
    }

    pub fn actor_receiver_of_custom_channel<M: Message>(
        &mut self,
        actor_id: ActorId,
        constructor: impl FnOnce() -> M::Channel,
    ) -> <M::Channel as Channel>::Receiver {
        self.actor_channels
            .entry(actor_id)
            .or_default()
            .receiver::<M>(constructor)
    }

    pub fn try_actor_sender_of_custom_channel<M: Message>(
        &mut self,
        actor_id: ActorId,
        constructor: impl FnOnce() -> M::Channel,
    ) -> Option<<M::Channel as Channel>::Sender> {
        self.actor_channels
            .entry(actor_id)
            .or_default()
            .try_sender::<M>(constructor)
    }

    pub fn try_actor_receiver_of_custom_channel<M: Message>(
        &mut self,
        actor_id: ActorId,
        constructor: impl FnOnce() -> M::Channel,
    ) -> Option<<M::Channel as Channel>::Receiver> {
        self.actor_channels
            .entry(actor_id)
            .or_default()
            .try_receiver::<M>(constructor)
    }
}

impl<ActorId: Eq + Hash + fmt::Display> System<ActorId> {
    pub fn actor_sender<M: Message>(&mut self, actor_id: ActorId) -> <M::Channel as Channel>::Sender {
        let string_actor_id = actor_id.to_string();
        self.actor_sender_of_custom_channel::<M>(actor_id, || M::create_actor_channel(string_actor_id))
    }

    pub fn actor_receiver<M: Message>(&mut self, actor_id: ActorId) -> <M::Channel as Channel>::Receiver {
        let string_actor_id = actor_id.to_string();
        self.actor_receiver_of_custom_channel::<M>(actor_id, || M::create_actor_channel(string_actor_id))
    }

    /// As [`Self::actor_sender`], but `None` if the channel has a single sender and it is taken already.
    pub fn try_actor_sender<M: Message>(&mut self, actor_id: ActorId) -> Option<<M::Channel as Channel>::Sender> {
        let string_actor_id = actor_id.to_string();
        self.try_actor_sender_of_custom_channel::<M>(actor_id, || M::create_actor_channel(string_actor_id))
    }

    /// As [`Self::actor_receiver`], but `None` if the channel has a single receiver and it is taken already.
    pub fn try_actor_receiver<M: Message>(&mut self, actor_id: ActorId) -> Option<<M::Channel as Channel>::Receiver> {
        let string_actor_id = actor_id.to_string();
        self.try_actor_receiver_of_custom_channel::<M>(actor_id, || M::create_actor_channel(string_actor_id))
    }
}

impl<ActorId> System<ActorId> {
    pub fn get_channel<M: Message>(&self) -> Option<&M::Channel> {
        self.channels.get::<M>()
    }

    pub fn extract_channel<M: Message>(&mut self) -> Option<M::Channel> {
        self.channels.remove::<M>()
    }

    pub fn sender_of_custom_channel<M: Message>(
        &mut self,
        constructor: impl FnOnce() -> M::Channel,
    ) -> <M::Channel as Channel>::Sender {
        self.channels.sender::<M>(constructor)
    }

    pub fn receiver_of_custom_channel<M: Message>(
        &mut self,
        constructor: impl FnOnce() -> M::Channel,
    ) -> <M::Channel as Channel>::Receiver {
        self.channels.receiver::<M>(constructor)
    }

    pub fn try_sender_of_custom_channel<M: Message>(
        &mut self,
        constructor: impl FnOnce() -> M::Channel,
    ) -> Option<<M::Channel as Channel>::Sender> {
        self.channels.try_sender::<M>(constructor)
    }

    pub fn try_receiver_of_custom_channel<M: Message>(
        &mut self,
        constructor: impl FnOnce() -> M::Channel,
    ) -> Option<<M::Channel as Channel>::Receiver> {
        self.channels.try_receiver::<M>(constructor)
    }

    pub fn sender<M: Message>(&mut self) -> <M::Channel as Channel>::Sender {
        self.sender_of_custom_channel::<M>(|| M::create_channel())
    }

    pub fn receiver<M: Message>(&mut self) -> <M::Channel as Channel>::Receiver {
        self.receiver_of_custom_channel::<M>(|| M::create_channel())
    }

    /// As [`Self::sender`], but `None` if the channel has a single sender and it is taken already.
    pub fn try_sender<M: Message>(&mut self) -> Option<<M::Channel as Channel>::Sender> {
        self.try_sender_of_custom_channel::<M>(|| M::create_channel())
    }

    /// As [`Self::receiver`], but `None` if the channel has a single receiver and it is taken already.
    pub fn try_receiver<M: Message>(&mut self) -> Option<<M::Channel as Channel>::Receiver> {
        self.try_receiver_of_custom_channel::<M>(|| M::create_channel())
    }

    pub fn close_all_channels(&mut self) {
        self.channels.clear();
    }

    pub fn next_task_id(&mut self) -> TaskId {
        let task_id = self.next_task_id;
        self.next_task_id = TaskId(task_id.0 + 1);
        task_id
    }

    pub fn into_context(self) -> Context<ActorId> {
        self.into()
    }

    pub fn recv_shutdown(&mut self) -> impl Future<Output = bool> {
        let mut receiver = self.receiver::<SystemShutdown>();
        async move {
            if receiver.changed().await.is_ok() {
                receiver.borrow().is_some()
            } else {
                false
            }
        }
    }

    pub fn shutdown(&mut self) {
        self.sender::<SystemShutdown>().send_replace(Some(SystemShutdown));
    }
}
