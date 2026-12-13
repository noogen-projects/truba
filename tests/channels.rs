use truba::{BroadcastChannel, DefaultContext as Context, Message, MpscChannel, WatchChannel};

#[derive(Debug, Clone, PartialEq)]
struct Queued(u32);

impl Message for Queued {
    type Channel = MpscChannel<Self>;
}

#[derive(Debug, Clone, PartialEq)]
struct Watched(u32);

impl Message for Watched {
    type Channel = WatchChannel<Self>;
}

#[derive(Debug, Clone, PartialEq)]
struct Broadcast(u32);

impl Message for Broadcast {
    type Channel = BroadcastChannel<Self>;
}

#[tokio::test]
async fn single_receiver_is_given_once_while_it_is_alive() {
    let ctx = Context::new();
    let mut receiver = ctx.try_receiver::<Queued>().expect("the first one");
    assert!(ctx.try_receiver::<Queued>().is_none());

    // The one that is given is the one the senders write to
    ctx.sender::<Queued>().send(Queued(1)).await.unwrap();
    assert_eq!(receiver.recv().await, Some(Queued(1)));

    // Dropped, the channel is made anew: a sender held from before is of the closed one
    let held = ctx.sender::<Queued>();
    drop(receiver);
    let mut receiver = ctx.try_receiver::<Queued>().expect("a new one after the drop");
    assert!(held.send(Queued(2)).await.is_err());
    ctx.sender::<Queued>().send(Queued(3)).await.unwrap();
    assert_eq!(receiver.recv().await, Some(Queued(3)));
}

#[tokio::test]
async fn single_receiver_of_an_actor_is_its_own() {
    let ctx = Context::new();
    let first = ctx.try_actor_receiver::<Queued>("first");

    assert!(first.is_some());
    assert!(ctx.try_actor_receiver::<Queued>("first").is_none());
    // Another actor and the common channel have their own
    assert!(ctx.try_actor_receiver::<Queued>("second").is_some());
    assert!(ctx.try_receiver::<Queued>().is_some());

    // An actor run again after its receiver is dropped gets a new one
    drop(first);
    let mut receiver = ctx.actor_receiver::<Queued>("first");
    ctx.actor_sender::<Queued>("first").send(Queued(1)).await.unwrap();
    assert_eq!(receiver.recv().await, Some(Queued(1)));
}

#[tokio::test]
async fn single_sender_of_a_watch_is_given_once_while_it_is_alive() {
    let ctx = Context::new();
    let sender = ctx.try_sender::<Watched>().expect("the first one");
    assert!(ctx.try_sender::<Watched>().is_none());
    assert!(ctx.try_actor_sender::<Watched>("actor").is_some());

    let mut receiver = ctx.receiver::<Watched>();
    sender.send_replace(Some(Watched(1)));
    assert!(receiver.changed().await.is_ok());
    assert_eq!(*receiver.borrow(), Some(Watched(1)));

    drop(sender);
    assert!(ctx.try_sender::<Watched>().is_some());
}

#[tokio::test]
async fn ends_that_are_not_single_are_given_again() {
    let ctx = Context::new();
    // Many receivers of a broadcast, many senders of an mpsc, many receivers of a watch
    let mut first = ctx.try_receiver::<Broadcast>().unwrap();
    let mut second = ctx.try_receiver::<Broadcast>().unwrap();
    ctx.sender::<Broadcast>().send(Broadcast(1)).unwrap();
    assert_eq!(first.recv().await.unwrap(), Broadcast(1));
    assert_eq!(second.recv().await.unwrap(), Broadcast(1));

    let _receiver = ctx.receiver::<Queued>();
    assert!(ctx.try_sender::<Queued>().is_some() && ctx.try_sender::<Queued>().is_some());
    assert!(ctx.try_receiver::<Watched>().is_some() && ctx.try_receiver::<Watched>().is_some());
}

// Loud in debug builds, the dead end as before in release ones
#[cfg(debug_assertions)]
mod taken_twice {
    use super::*;

    #[tokio::test]
    #[should_panic(expected = "the receiver of the `channels::Queued` channel is taken already")]
    async fn receiver() {
        let ctx = Context::new();
        let _first = ctx.receiver::<Queued>();
        let _second = ctx.receiver::<Queued>();
    }

    #[tokio::test]
    #[should_panic(expected = "the receiver of the `channels::Queued` channel is taken already")]
    async fn actor_receiver() {
        let ctx = Context::new();
        let _first = ctx.actor_receiver::<Queued>("actor");
        let _second = ctx.actor_receiver::<Queued>("actor");
    }

    // A held sender of the shutdown signal would make `shutdown` signal nobody
    #[tokio::test]
    #[should_panic(expected = "the sender of the `channels::Watched` channel is taken already")]
    async fn watch_sender() {
        let ctx = Context::new();
        let _first = ctx.sender::<Watched>();
        let _second = ctx.sender::<Watched>();
    }
}

#[derive(Debug)]
struct Small(#[allow(dead_code)] u32);

impl Message for Small {
    type Channel = MpscChannel<Self>;

    const CAPACITY: usize = 2;
}

#[tokio::test]
async fn capacity_of_the_channel_is_of_its_message() {
    let ctx = Context::new();

    // The common channel and the one of an actor
    for sender in [ctx.sender::<Small>(), ctx.actor_sender::<Small>("actor")] {
        assert_eq!(sender.max_capacity(), 2);
        sender.try_send(Small(1)).unwrap();
        sender.try_send(Small(2)).unwrap();
        assert!(sender.try_send(Small(3)).is_err());
    }

    // By default
    assert_eq!(ctx.sender::<Queued>().max_capacity(), truba::DEFAULT_CAPACITY);
    assert_eq!(ctx.actor_sender::<Queued>("actor").max_capacity(), 1024);
}
