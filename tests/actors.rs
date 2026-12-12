use std::time::Duration;

use tokio::sync::oneshot;
use tokio::time::timeout;
use truba::{ActorShutdown, Ask, AskError, DefaultContext as Context, Message, MpscChannel, Reply};

enum Request {
    Echo(u32, oneshot::Sender<u32>),
}

impl Message for Request {
    type Channel = MpscChannel<Self>;
}

fn run_echo(ctx: Context, actor_id: &str, add: u32) -> truba::TaskId {
    let mut requests = ctx.actor_receiver::<Request>(actor_id);
    truba::spawn_actor_event_loop!(ctx, actor_id.to_owned(), {
        Some(Request::Echo(value, reply)) = requests.recv() => {
            reply.reply(value + add);
        },
    })
}

async fn echo(ctx: &Context, actor_id: &str, value: u32) -> Result<u32, AskError> {
    ctx.actor_sender::<Request>(actor_id)
        .ask(|reply| Request::Echo(value, reply))
        .timeout(Duration::from_secs(1))
        .await
}

#[tokio::test]
async fn one_actor_is_stopped_and_the_others_go_on() {
    let ctx = Context::new();
    let first_id = String::from("first");
    let second_id = String::from("second");

    run_echo(ctx.clone(), &first_id, 0);
    run_echo(ctx.clone(), &second_id, 100);
    assert_eq!(echo(&ctx, &first_id, 1).await, Ok(1));
    assert_eq!(ctx.actor_tasks(&first_id).len(), 1);

    let held = ctx.actor_sender::<Request>(&first_id);
    timeout(Duration::from_secs(1), ctx.stop_actor(&first_id))
        .await
        .expect("the actor stops on the signal");

    // Nothing of it is left in the system, and a sender held from before is of a closed channel
    assert!(!ctx.has_actor(&first_id));
    assert!(ctx.actor_tasks(&first_id).is_empty());
    assert!(matches!(
        held.ask(|reply| Request::Echo(1, reply)).await,
        Err(AskError::NotSent(_))
    ));

    // The other actor has not noticed
    assert_eq!(echo(&ctx, &second_id, 1).await, Ok(101));

    // Run again, the actor gets new channels and a new signal
    run_echo(ctx.clone(), &first_id, 10);
    assert_eq!(echo(&ctx, &first_id, 1).await, Ok(11));
    ctx.stop_actor(&first_id).await;
    assert!(!ctx.has_actor(&first_id));

    timeout(Duration::from_secs(1), ctx.shutdown())
        .await
        .expect("the system stops the rest");
}

#[tokio::test]
async fn stop_right_after_the_run_is_not_missed() {
    let ctx = Context::new();
    let task = run_echo(ctx.clone(), "actor", 0);

    // The actor task may not have been polled yet
    timeout(Duration::from_secs(1), ctx.stop_actor(&"actor".to_owned()))
        .await
        .expect("the signal is not missed");
    assert!(ctx.handles().abort_handle(&task).is_none());
}

#[tokio::test]
async fn actor_that_does_not_stop_in_time_is_aborted() {
    let ctx = Context::new();
    let actor_id = "stubborn".to_owned();

    // A task of the actor that does not watch the signal
    let task = ctx.spawn_actor("stubborn", std::future::pending());
    // And one that does
    let mut shutdown = ctx.actor_receiver::<ActorShutdown>("stubborn");
    ctx.spawn_actor("stubborn", async move {
        shutdown.wait_for(Option::is_some).await.ok();
    });
    assert_eq!(ctx.actor_tasks(&actor_id).len(), 2);

    assert!(!ctx.stop_actor_within(&actor_id, Duration::from_millis(50)).await);
    assert!(ctx.handles().abort_handle(&task).is_none());
    assert!(!ctx.has_actor(&actor_id));

    // In time
    let mut shutdown = ctx.actor_receiver::<ActorShutdown>("stubborn");
    ctx.spawn_actor("stubborn", async move {
        shutdown.wait_for(Option::is_some).await.ok();
    });
    assert!(ctx.stop_actor_within(&actor_id, Duration::from_secs(1)).await);
}

#[tokio::test]
async fn removed_actor_leaves_no_channels() {
    let ctx = Context::new();
    let actor_id = "gone".to_owned();
    assert!(!ctx.remove_actor(&actor_id));

    let sender = ctx.actor_sender::<Request>("gone");
    let mut receiver = ctx.actor_receiver::<Request>("gone");
    assert!(ctx.has_actor(&actor_id));
    assert!(ctx.remove_actor(&actor_id));
    assert!(!ctx.has_actor(&actor_id));

    // What is held goes on working; a new sender is of a new channel
    let (reply, _) = oneshot::channel();
    sender.send(Request::Echo(1, reply)).await.ok().unwrap();
    assert!(receiver.recv().await.is_some());
    let (reply, _) = oneshot::channel();
    ctx.actor_sender::<Request>("gone")
        .send(Request::Echo(2, reply))
        .await
        .ok()
        .unwrap();
    assert!(receiver.try_recv().is_err());
}

// Whatever is recorded for an actor is running: a task takes itself out however it is over
#[tokio::test]
async fn finished_task_is_no_longer_a_task_of_its_actor() {
    let ctx = Context::new();
    let actor_id = "worker".to_owned();

    let completed = ctx.spawn_actor("worker", async {});
    let panicked = ctx.spawn_actor("worker", async { panic!("the task fails") });
    let aborted = ctx.spawn_actor("worker", std::future::pending());
    let running = ctx.spawn_actor("worker", std::future::pending());

    ctx.join(&completed).await.unwrap();
    assert!(ctx.join(&panicked).await.is_err());
    assert!(ctx.abort(&aborted));
    ctx.join(&aborted).await.ok();

    assert_eq!(ctx.actor_tasks(&actor_id), [running]);
    assert!(ctx.has_actor(&actor_id));

    // The last task over, nothing is left of the actor: it had no channels
    ctx.abort(&running);
    ctx.join(&running).await.ok();
    assert!(ctx.actor_tasks(&actor_id).is_empty());
    assert!(!ctx.has_actor(&actor_id));
}
