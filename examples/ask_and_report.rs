//! Two ways a result gets back, and how they meet.
//!
//! - `ask` — a request to an actor: the asker waits for the reply, which comes straight to it.
//! - `spawn_report` — a long work of an actor itself: the actor does not wait, a child task does the work and reports
//!   the result as an ordinary message to the queue of the actor.
//!
//! Here the actor is asked for something that takes long. It hands the work to a child, keeps handling other
//! requests, and replies when the report comes: the sender of the reply travels from the request to the report.

use std::time::Duration;

use tokio::sync::oneshot;
use truba::{Ask, Children, DefaultContext as Context, Message, MpscChannel, Reply};

enum CalcRequest {
    /// Takes long: the work goes to a child task.
    Square(u64, oneshot::Sender<u64>),

    /// Answered at once, also while a `Square` is at work.
    Count(oneshot::Sender<usize>),

    /// The report of a child task: the result with the reply sender of the request it is for.
    Squared(u64, oneshot::Sender<u64>),
}

impl Message for CalcRequest {
    type Channel = MpscChannel<Self>;
}

struct Calculator {
    done: usize,
}

impl Calculator {
    fn run(ctx: Context) {
        let mut requests = ctx.receiver::<CalcRequest>();
        // The actor reports to its own queue
        let report_sender = ctx.sender::<CalcRequest>();
        let mut children = Children::new(&ctx);
        let mut actor = Calculator { done: 0 };

        truba::spawn_event_loop!(ctx, {
            Some(request) = requests.recv() => match request {
                CalcRequest::Square(value, reply) => {
                    children.spawn_report(square(value), report_sender.clone(), move |squared| CalcRequest::Squared(squared, reply));
                },
                CalcRequest::Count(reply) => {
                    reply.reply(actor.done);
                },
                CalcRequest::Squared(squared, reply) => {
                    actor.done += 1;
                    // `false`: the asker has not waited for the reply
                    if !reply.reply(squared) {
                        println!("nobody waits for {squared}");
                    }
                },
            },
        });
    }
}

async fn square(value: u64) -> u64 {
    tokio::time::sleep(Duration::from_millis(100)).await;
    value * value
}

#[tokio::main]
async fn main() {
    let ctx = Context::new();
    Calculator::run(ctx.clone());
    let calculator = ctx.sender::<CalcRequest>();

    // Both requests are sent at the calls, and the works go on together
    let nine = calculator.ask(|reply| CalcRequest::Square(3, reply));
    let sixteen = calculator.ask(|reply| CalcRequest::Square(4, reply));

    // The actor is not busy with them: it answers this one at once
    let count = calculator.ask(CalcRequest::Count).await;
    println!("done so far: {count:?}");

    println!("3² = {:?}, 4² = {:?}", nine.await, sixteen.await);
    println!("done: {:?}", calculator.ask(CalcRequest::Count).await);

    // A reply that is not waited for long enough
    let late = calculator.ask(|reply| CalcRequest::Square(5, reply));
    println!("5² in 10 ms: {:?}", late.timeout(Duration::from_millis(10)).await);
    tokio::time::sleep(Duration::from_millis(150)).await;

    ctx.shutdown().await;
}
