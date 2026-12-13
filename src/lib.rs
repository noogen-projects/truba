#![doc = include_str!("../README.md")]

pub use tokio;

pub use crate::ask::{Ask, AskError, AskReply, AskWait, Reply};
pub use crate::channel::{
    BroadcastChannel, Channel, DEFAULT_CAPACITY, Message, MpscChannel, Receiver, Sender, UnboundedMpscChannel,
    WatchChannel,
};
pub use crate::children::Children;
#[allow(deprecated)]
pub use crate::children::ReplySender;
pub use crate::context::{Context, DefaultActorId, DefaultContext};
pub use crate::continuous_stream::ContinuousStream;
pub use crate::send::{SendWait, TrySend};
pub use crate::system::{ActorShutdown, System};
pub use crate::task::{SpawnOptions, TaskFailed};

/// A bare loop of `tokio::select!`: it ends only by a `break` in a branch, and knows nothing of the shutdown.
#[macro_export]
macro_rules! raw_event_loop {
    ($($select: tt)*) => {
        loop {
            $crate::tokio::select! $($select)*
        }
    };
}

/// A loop of `tokio::select!` that also ends when every branch is disabled — all the channels it receives from are
/// closed. It knows nothing of the shutdown.
#[macro_export]
macro_rules! min_event_loop {
    ({ $($select: tt)* }) => {
        loop {
            $crate::tokio::select! { $($select)* else => break }
        }
    };
}

/// The event loop of an actor: `event_loop!(ctx, { <branches of tokio::select!> })`. It takes the context — the
/// actor does not keep it, so the channels of a stopped system close — and ends when:
/// - the system shuts down ([`Context::shutdown`]);
/// - every branch is disabled: all the channels the loop receives from are closed;
/// - a branch breaks.
///
/// The branches are polled in their order (`biased`), the shutdown last: the messages that are in the queues
/// already are handled before the loop ends.
///
/// If the system is gone already — its shutdown channel is closed, as after `System::close_all_channels` — the
/// branches are polled once, for what is ready at once, and the loop ends.
#[macro_export]
macro_rules! event_loop {
    ($ctx: expr, { $($select: tt)* }) => {{
        // If shutdown channel exist and close
        if $ctx.is_channel_closed::<$crate::system::SystemShutdown>().unwrap_or(false) {
            drop($ctx);

            for _ in 0..1 {
                $crate::tokio::select! {
                    biased;
                    $($select)*
                    else => break
                };
            }
        } else {
            #[allow(non_snake_case)]
            let mut crate__shutdown_in_ = $ctx.receiver::<$crate::system::SystemShutdown>();
            drop($ctx);

            $crate::min_event_loop!({
                biased;
                $($select)*
                Ok(_) = crate__shutdown_in_.changed() => {
                    if let Some($crate::system::SystemShutdown) = *crate__shutdown_in_.borrow() {
                        break
                    }
                },
            });
        }
    }};
}

#[macro_export]
macro_rules! spawn_raw_event_loop {
    ($ctx: expr, $($select: tt)*) => {
        $ctx.spawn(async move {
            $crate::raw_event_loop!($($select)*)
        })
    };
}

#[macro_export]
macro_rules! spawn_min_event_loop {
    ($ctx: expr, { $($select: tt)* }) => {
        $ctx.spawn(async move {
            $crate::min_event_loop!({ $($select)* })
        })
    };
}

/// Spawns an [`event_loop!`] as a task of the context: `spawn_event_loop!(ctx, { ... })`, on the given runtime:
/// `spawn_event_loop!(ctx, on runtime, { ... })`, or with [`SpawnOptions`]: `spawn_event_loop!(ctx, with options,
/// { ... })`.
#[macro_export]
macro_rules! spawn_event_loop {
    ($ctx: expr, on $runtime: expr, { $($select: tt)* }) => {
        $ctx.clone().spawn_on($runtime, async move {
            $crate::event_loop!(
                $ctx,
                { $($select)* }
            )
        })
    };
    ($ctx: expr, with $options: expr, { $($select: tt)* }) => {
        $ctx.clone().spawn_with($options, async move {
            $crate::event_loop!(
                $ctx,
                { $($select)* }
            )
        })
    };
    ($ctx: expr, { $($select: tt)* }) => {
        $ctx.clone().spawn(async move {
            $crate::event_loop!(
                $ctx,
                { $($select)* }
            )
        })
    };
}

/// Spawns an [`event_loop!`] as a task of the actor `actor_id` ([`Context::spawn_actor`]) that also breaks on the
/// [`ActorShutdown`] signal of the actor, so [`Context::stop_actor`] stops it: `spawn_actor_event_loop!(ctx,
/// actor_id, { ... })`. The actor id is cloned.
///
/// The receiver of the signal is taken at the call, before the task is spawned: a stop that comes right after is not
/// missed.
#[macro_export]
macro_rules! spawn_actor_event_loop {
    ($ctx: expr, $actor_id: expr, { $($select: tt)* }) => {
        $crate::spawn_actor_event_loop!($ctx, $actor_id, with $crate::task::SpawnOptions::default(), { $($select)* })
    };
    ($ctx: expr, $actor_id: expr, with $options: expr, { $($select: tt)* }) => {{
        let actor_id = $actor_id;
        #[allow(non_snake_case)]
        let mut crate__actor_shutdown_in_ = $ctx.actor_receiver::<$crate::ActorShutdown>(actor_id.clone());

        $ctx.clone().spawn_actor_with(actor_id, $options, async move {
            $crate::event_loop!(
                $ctx,
                {
                    $($select)*
                    Ok(_) = crate__actor_shutdown_in_.changed() => {
                        if crate__actor_shutdown_in_.borrow().is_some() {
                            break
                        }
                    },
                }
            )
        })
    }};
}

pub mod ask;
pub mod channel;
pub mod children;
pub mod context;
pub mod continuous_stream;
pub mod send;
pub mod system;
pub mod task;

#[derive(Debug, Copy, Clone, Hash, PartialOrd, PartialEq, Ord, Eq)]
pub struct TaskId(u64);
