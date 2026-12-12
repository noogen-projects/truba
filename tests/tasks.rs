use std::future;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;
use truba::{Children, DefaultContext as Context, Message, MpscChannel, SpawnOptions};

const LIMIT: Duration = Duration::from_secs(5);

// Waits until the context has no task handles
async fn wait_no_handles(ctx: &Context) {
    timeout(LIMIT, async {
        while !ctx.handles().is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("Task handles are not removed");
}

#[tokio::test]
async fn panicked_task_is_reported_and_its_handle_is_removed() {
    let ctx = Context::new();
    let mut failures = ctx.task_failures();

    let id = ctx.spawn_named("worker", async { panic!("boom") });

    let failure = timeout(LIMIT, ctx.task_failed())
        .await
        .expect("Failure is not reported");
    assert_eq!(failure.task_id, id);
    assert_eq!(failure.name.as_deref(), Some("worker"));
    assert_eq!(failure.reason, "boom");
    assert_eq!(failures.recv().await.unwrap(), failure);

    // the panic is propagated as usual
    assert!(ctx.join(&id).await.unwrap_err().is_panic());
    wait_no_handles(&ctx).await;

    // a failure that has already happened is returned at once
    assert_eq!(ctx.task_failed().await, failure);
    assert_eq!(ctx.failed(), vec![failure]);
}

#[tokio::test]
async fn formatted_panic_reason_is_reported() {
    let ctx = Context::new();
    let value = 42;
    ctx.spawn(async move { panic!("value {value}") });

    let failure = timeout(LIMIT, ctx.task_failed())
        .await
        .expect("Failure is not reported");
    assert_eq!(failure.name, None);
    assert_eq!(failure.reason, "value 42");
}

#[tokio::test]
async fn finished_and_aborted_tasks_leave_no_handles() {
    let ctx = Context::new();
    ctx.spawn(async {});
    let pending = ctx.spawn(future::pending());

    assert!(ctx.abort(&pending));
    wait_no_handles(&ctx).await;
    assert!(!ctx.abort(&pending), "Aborted task is finished");
    assert!(ctx.failed().is_empty(), "Abort is not a failure");
}

#[tokio::test]
async fn task_is_spawned_on_the_given_runtime() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("truba-other-runtime")
        .build()
        .unwrap();
    let ctx = Context::new();

    let (sender, receiver) = oneshot::channel();
    ctx.spawn_on(runtime.handle().clone(), async move {
        sender.send(std::thread::current().name().map(str::to_string)).ok();
    });
    let thread = timeout(LIMIT, receiver).await.unwrap().unwrap();
    assert_eq!(thread.as_deref(), Some("truba-other-runtime"));

    let (sender, receiver) = oneshot::channel();
    ctx.spawn_with(
        SpawnOptions::new().name("named").on(runtime.handle().clone()),
        async move {
            sender.send(std::thread::current().name().map(str::to_string)).ok();
        },
    );
    let thread = timeout(LIMIT, receiver).await.unwrap().unwrap();
    assert_eq!(thread.as_deref(), Some("truba-other-runtime"));

    runtime.shutdown_background();
}

struct Value(u32);

impl Message for Value {
    type Channel = MpscChannel<Self>;
}

#[tokio::test]
async fn event_loop_is_spawned_on_the_given_runtime() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("truba-loop-runtime")
        .build()
        .unwrap();
    let ctx = Context::new();
    let (replies, mut replies_in) = mpsc::channel(1);

    {
        let ctx = ctx.clone();
        let mut values_in = ctx.receiver::<Value>();
        truba::spawn_event_loop!(ctx, on runtime.handle().clone(), {
            Some(Value(value)) = values_in.recv() => {
                replies.send((value, std::thread::current().name().map(str::to_string))).await.ok();
            },
        });
    }

    ctx.sender::<Value>().send(Value(7)).await.ok().unwrap();
    let (value, thread) = timeout(LIMIT, replies_in.recv()).await.unwrap().unwrap();
    assert_eq!(value, 7);
    assert_eq!(thread.as_deref(), Some("truba-loop-runtime"));

    timeout(LIMIT, ctx.shutdown()).await.expect("Event loop is not stopped");
    runtime.shutdown_background();
}

#[tokio::test]
async fn shutdown_from_a_task_of_the_context_does_not_wait_for_itself() {
    let ctx = Context::new();
    let other = ctx.spawn(future::pending());
    let (done, done_in) = oneshot::channel();

    let id = {
        let ctx = ctx.clone();
        ctx.clone().spawn(async move {
            ctx.abort(&other);
            ctx.shutdown().await;
            done.send(()).ok();
        })
    };

    timeout(LIMIT, done_in)
        .await
        .expect("Shutdown waits for itself")
        .unwrap();
    ctx.join(&id).await.unwrap();
}

#[tokio::test]
async fn task_does_not_join_itself() {
    let ctx = Context::new();
    let (id_sender, id_receiver) = oneshot::channel();
    let (done, done_in) = oneshot::channel();

    {
        let ctx = ctx.clone();
        let id = ctx.clone().spawn(async move {
            let id = id_receiver.await.unwrap();
            ctx.join(&id).await.unwrap();
            done.send(()).ok();
        });
        id_sender.send(id).unwrap();
    }

    timeout(LIMIT, done_in).await.expect("Task waits for itself").unwrap();
}

#[derive(Debug, PartialEq, Eq)]
enum ActorMessage {
    Computed(u32),
}

#[tokio::test]
async fn child_reply_is_sent_to_the_actor() {
    let ctx = Context::new();
    let mut children = Children::new(&ctx);
    let (sender, mut receiver) = mpsc::channel(1);

    let id = children.spawn_report(async { 2 + 2 }, sender, ActorMessage::Computed);

    assert_eq!(
        timeout(LIMIT, receiver.recv()).await.unwrap(),
        Some(ActorMessage::Computed(4))
    );
    ctx.join(&id).await.unwrap();
    assert!(!children.is_running(&id));
    assert!(children.is_empty());
}

#[tokio::test]
async fn children_are_aborted_with_their_set() {
    let ctx = Context::new();
    let mut children = Children::new(&ctx);

    // the sender is dropped when the child is aborted
    let (first_guard, first_dropped) = oneshot::channel::<()>();
    let (second_guard, second_dropped) = oneshot::channel::<()>();
    let first = children.spawn(async move {
        let _guard = first_guard;
        future::pending::<()>().await;
    });
    children.spawn(async move {
        let _guard = second_guard;
        future::pending::<()>().await;
    });
    assert_eq!(children.len(), 2);

    assert!(children.abort(&first));
    assert!(!children.abort(&first), "Child is aborted already");
    assert!(timeout(LIMIT, first_dropped).await.unwrap().is_err());
    assert_eq!(children.len(), 1);

    drop(children);
    assert!(timeout(LIMIT, second_dropped).await.unwrap().is_err());
    wait_no_handles(&ctx).await;
}

// The names before 0.1.9 still work
#[allow(deprecated)]
#[tokio::test]
async fn former_names_of_the_report_api() {
    use truba::ReplySender;

    let ctx = Context::new();
    let (sender, mut receiver) = tokio::sync::mpsc::channel(2);

    sender.send_reply(1).await.unwrap();
    let mut children = Children::new(&ctx);
    children.spawn_reply(async { 2 }, sender, |value| value);

    assert_eq!(receiver.recv().await, Some(1));
    assert_eq!(receiver.recv().await, Some(2));
}
