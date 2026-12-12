//! Stopping one actor while the others go on, and running it again.

use std::time::Duration;

use tokio::sync::oneshot;
use truba::{Ask, DefaultContext as Context, Message, MpscChannel, Reply};

enum Request {
    Name(oneshot::Sender<String>),
}

impl Message for Request {
    type Channel = MpscChannel<Self>;
}

fn run(ctx: Context, actor_id: impl Into<String>, generation: u32) {
    let actor_id = actor_id.into();
    let mut requests = ctx.actor_receiver::<Request>(&actor_id);

    // A task of the actor: `stop_actor` signals it, waits for it and removes the channels of the actor
    truba::spawn_actor_event_loop!(ctx, actor_id.clone(), {
        Some(Request::Name(reply)) = requests.recv() => {
            reply.reply(format!("{actor_id} #{generation}"));
        },
    });
}

async fn name(ctx: &Context, actor_id: &str) -> String {
    let reply = ctx.actor_sender::<Request>(actor_id).ask(Request::Name);
    reply
        .timeout(Duration::from_millis(100))
        .await
        .unwrap_or_else(|err| format!("no reply of {actor_id}: {err}"))
}

#[tokio::main]
async fn main() {
    let ctx = Context::new();
    let first_id = String::from("first");
    let second_id = String::from("second");

    run(ctx.clone(), &first_id, 1);
    run(ctx.clone(), &second_id, 1);
    println!("{}, {}", name(&ctx, &first_id).await, name(&ctx, &second_id).await);

    // Only the first one stops; nothing of it is left in the system
    ctx.stop_actor(&first_id).await;
    println!("first is there: {}", ctx.has_actor(&first_id));
    println!("{}", name(&ctx, &second_id).await);

    // Run again, it gets new channels
    run(ctx.clone(), &first_id, 2);
    println!("{}", name(&ctx, &first_id).await);

    ctx.shutdown().await;
}
