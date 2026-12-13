# truba

The minimal tokio runtime based actors for Rust.

```toml
[dependencies]
truba = "0.1"
```

```rust no_run
use truba::{Context, Message, MpscChannel};

struct Value(u32);

impl Message for Value {
    type Channel = MpscChannel<Self>;
}

struct MyActor {
    value: u32,
}

impl MyActor {
    fn run(ctx: Context, value: u32) {
        let mut value_in = ctx.receiver::<Value>();
        let mut actor = MyActor { value };

        truba::spawn_event_loop!(ctx, {
            Some(msg) = value_in.recv() => {
                actor.handle_value(msg);
            },
        });
    }

    fn handle_value(&mut self, Value(value): Value) {
        self.value = value;
        println!("receive value {value}");
    }
}

#[tokio::main]
async fn main() {
    let ctx = Context::new();
    MyActor::run(ctx.clone(), 42);

    let sender = ctx.sender::<Value>();
    sender.send(Value(11)).await.ok();
    sender.send(Value(22)).await.ok();

    ctx.shutdown().await;
}
```

## Request-reply

A message can carry the sender of its reply; `ask` builds such a message, sends it at once and gives
a future of the reply:

```rust
use std::time::Duration;

use tokio::sync::oneshot;
use truba::{Ask, DefaultContext, Message, MpscChannel, Reply};

enum Request {
    Double(u32, oneshot::Sender<u32>),
}

impl Message for Request {
    type Channel = MpscChannel<Self>;
}

#[tokio::main]
async fn main() {
    let ctx = DefaultContext::new();
    let mut requests = ctx.receiver::<Request>();

    ctx.spawn(async move {
        while let Some(Request::Double(value, reply)) = requests.recv().await {
            reply.reply(value * 2);
        }
    });

    let reply = ctx.sender::<Request>().ask(|reply| Request::Double(21, reply));
    assert_eq!(reply.timeout(Duration::from_secs(1)).await, Ok(42));
}
```

- `ask` sends at the call, not at the first poll: the order of the requests to several actors is the
  order of the calls, and the replies can be awaited together. A full bounded channel refuses the
  request (`AskError::NotSent`).
- `ask_wait` (`AskWait`) waits for room in a bounded channel instead.
- `AskReply::timeout` gives `AskError::Timeout` if the actor does not reply in time;
  `AskError::Dropped` — the actor has dropped the reply sender.
- `Reply::reply` on the actor side tells whether the asker is still there.

## Ask or report

Two mechanisms bring a result back, and they are for opposite cases:

| | `ask` | `Children::spawn_report` |
| --- | --- | --- |
| Who needs the result | another task: it asks the actor | the actor itself: it has started a long work |
| Does it wait | yes, for the reply (`AskReply`) | no: it keeps handling its messages |
| How the result comes | straight to the asker, through a `oneshot` | as an ordinary message to the queue of the actor |
| The other side | the actor calls `Reply::reply` | a child task, aborted when the actor stops |

Use `ask` to get an answer from an actor. Use `spawn_report` inside an actor for a work that must not
block its event loop — awaiting it in a handler would stop the actor from handling anything else.

They meet when an actor is asked for something that takes long: the handler hands the work to a child
and moves the reply sender into the report, and the actor replies when the report comes.

```rust ignore
CalcRequest::Square(value, reply) => {
    children.spawn_report(square(value), report_sender.clone(), move |squared| CalcRequest::Squared(squared, reply));
},
CalcRequest::Squared(squared, reply) => {
    reply.reply(squared);
},
```

The whole of it is in [examples/ask_and_report.rs](examples/ask_and_report.rs).

Sending to a channel has the same two forms: `TrySend::try_send` does not wait and fails on a full
channel, `SendWait::send_wait` waits for room.

## Stopping one actor

`Context::shutdown` stops everything. To stop one actor — and run it again later — give its tasks to
the context by its id:

```rust ignore
let mut requests = ctx.actor_receiver::<Request>(actor_id);
truba::spawn_actor_event_loop!(ctx, actor_id, {
    Some(request) = requests.recv() => { /* ... */ },
});

ctx.stop_actor(&actor_id).await;
```

- `spawn_actor_event_loop!` runs the loop as a task of the actor (`Context::spawn_actor`) that also
  breaks on the `ActorShutdown` signal of that actor.
- `stop_actor` sends the signal, waits for the tasks of the actor and removes all its channels; the
  other actors go on. `stop_actor_within` aborts the tasks that have not finished in time. A task
  spawned with `spawn_actor` without the macro watches
  `ctx.actor_receiver::<ActorShutdown>(actor_id)` itself.
- `remove_actor` only removes the channels and the task record of the actor.
- After the stop, a sender held from before is of a closed channel; a new one, taken from the
  context, is of the new channel of the actor run again.

See [examples/stop_actor.rs](examples/stop_actor.rs).

## Blocking work

A handler runs in the event loop of its actor, on an async thread. A long computation or synchronous
I/O there holds the thread and stops the actor from handling anything else, so it goes to the
blocking threads of the runtime:

- `Context::spawn_blocking(work)` — a blocking work as a task of the context: joined, waited for by
  `shutdown`, its panic reported, as any other task;
- `Children::spawn_blocking_report(work, sender, wrap)` — a blocking work of an actor, whose result
  comes back as a message to its queue, as with `spawn_report`.

A blocking work cannot be stopped once it runs: aborting its task — or stopping its actor — only stops
waiting for it, the work runs to its end and its result is dropped.

If the work needs the state of the actor, the actor hands the state over and gets it back with the
report; meanwhile the requests that need it wait in the actor, in their order. See
[examples/blocking_actor.rs](examples/blocking_actor.rs).

## Channels

A message type names its channel, and the context keeps one channel of every message type — and one
more for every actor that is addressed by its id:

```rust ignore
impl Message for Request {
    type Channel = MpscChannel<Self>;

    // 1024 unless said otherwise
    const CAPACITY: usize = 16;
}

ctx.sender::<Request>();                  // the common channel of `Request`
ctx.actor_sender::<Request>("worker-1");  // the channel of `Request` of the actor `worker-1`
```

- `MpscChannel` — a bounded queue with one receiver; `UnboundedMpscChannel` — the same without a
  bound; `BroadcastChannel` — every receiver gets every message; `WatchChannel` — the latest value,
  one sender.
- `Message::CAPACITY` is the capacity of the bounded ones. A full `MpscChannel` makes `send` and
  `ask_wait` wait, and `try_send` and `ask` fail.
- The actor id of a context is any `Eq + Hash` type (`Context<ActorId>`, `String` by default). The
  `actor_sender`/`actor_receiver` methods need it to be `Display` as well: the channel is created
  with the id as a string (`Channel::actor_create`), for channels that name themselves by it. An id
  that is not `Display` takes its channels with `actor_sender_of_custom_channel` and
  `actor_receiver_of_custom_channel`.

## Single ends of a channel

An mpsc channel has one receiver, a watch channel one sender. The context hands such an end out once:

- taking it again while the first one is alive is a bug — the second one would be of a channel nobody
  uses, and its actor would silently get nothing. `receiver`/`sender` (and the `actor_` ones) panic
  on it in debug builds; release builds give the dead end, as before;
- `try_receiver`/`try_sender` (and `try_actor_receiver`/`try_actor_sender`) give `None` instead;
- when the end is dropped — its actor has stopped — the channel is closed, and the next call makes a
  new one. The senders held from before are of the closed channel: take a new one from the context.

This and more examples you can find in the [examples](examples/) directory.
