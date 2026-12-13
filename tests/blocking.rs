use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::timeout;
use truba::{Children, DefaultContext as Context, SpawnOptions};

// The tests run on a single async thread: a work that blocked it would stop everything else

#[tokio::test]
async fn blocking_work_does_not_hold_the_async_thread() {
    let ctx = Context::new();
    let (go, wait) = std_mpsc::channel::<()>();
    let (events, mut seen) = mpsc::unbounded_channel();

    let done = events.clone();
    let blocking = ctx.spawn_blocking(move || {
        wait.recv().ok();
        done.send("blocking").ok();
    });
    // Runs while the blocking work waits, and lets it go
    ctx.spawn(async move {
        events.send("async").ok();
        go.send(()).ok();
    });

    timeout(Duration::from_secs(1), ctx.join(&blocking))
        .await
        .expect("the blocking work is joined")
        .unwrap();
    assert_eq!(seen.recv().await, Some("async"));
    assert_eq!(seen.recv().await, Some("blocking"));
    assert!(ctx.handles().abort_handle(&blocking).is_none());
}

#[tokio::test]
async fn shutdown_waits_for_the_blocking_work() {
    let ctx = Context::new();
    let (done, mut seen) = mpsc::unbounded_channel();
    ctx.spawn_blocking(move || {
        std::thread::sleep(Duration::from_millis(50));
        done.send(()).ok();
    });

    ctx.shutdown().await;
    assert!(seen.try_recv().is_ok());
}

#[tokio::test]
async fn panic_of_the_blocking_work_is_reported() {
    let ctx = Context::new();
    let task = ctx.spawn_blocking_with(SpawnOptions::new().name("worker"), || panic!("the work fails"));

    let failure = timeout(Duration::from_secs(1), ctx.task_failed()).await.unwrap();
    assert_eq!(failure.task_id, task);
    assert_eq!(failure.name.as_deref(), Some("worker"));
    assert_eq!(failure.reason, "the work fails");
    assert!(ctx.join(&task).await.is_err());
}

#[tokio::test]
async fn blocking_child_reports_to_the_actor() {
    let ctx = Context::new();
    let mut children = Children::new(&ctx);
    let (sender, mut reports) = mpsc::channel(1);

    children.spawn_blocking_report(|| 6 * 7, sender, |product| ("computed", product));
    assert_eq!(
        timeout(Duration::from_secs(1), reports.recv()).await.unwrap(),
        Some(("computed", 42))
    );
}

#[tokio::test]
async fn aborted_blocking_child_runs_to_its_end_and_reports_nothing() {
    let ctx = Context::new();
    let mut children = Children::new(&ctx);
    let (sender, mut reports) = mpsc::channel(1);
    let (go, wait) = std_mpsc::channel::<()>();
    let (finished, mut work_done) = mpsc::unbounded_channel();

    let child = children.spawn_blocking_report(
        move || {
            wait.recv().ok();
            finished.send(()).ok();
            1
        },
        sender,
        |value| value,
    );
    // Let the work start, then stop the actor
    tokio::task::yield_now().await;
    drop(children);
    ctx.join(&child).await.ok();

    // The work cannot be stopped: it goes on, and its result is dropped
    go.send(()).ok();
    assert_eq!(
        timeout(Duration::from_secs(1), work_done.recv()).await.unwrap(),
        Some(())
    );
    assert_eq!(reports.recv().await, None);
}
