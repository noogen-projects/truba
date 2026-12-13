//! An actor whose work is blocking — a long computation, synchronous I/O — and needs its state.
//!
//! The work must not run in the event loop: it would hold an async thread and stop the actor from handling anything
//! else. So the actor hands its state to a blocking child, which gives it back with the result as a report. While
//! the state is away, the actor is busy: the requests that need the state wait in its own queue, in their order,
//! and the ones that do not are answered at once.

use std::collections::VecDeque;
use std::thread;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use truba::{Ask, Children, DefaultContext as Context, Message, MpscChannel, Reply};

/// The state the blocking work needs: not to be touched by two works at once.
struct Machine {
    runs: u32,
}

impl Machine {
    fn run(&mut self, input: u32) -> u32 {
        thread::sleep(Duration::from_millis(100));
        self.runs += 1;
        input * 2
    }
}

enum Request {
    Run(u32, oneshot::Sender<u32>),
    /// Answered at once, also while the machine is at work.
    Waiting(oneshot::Sender<usize>),
    /// The report of a work: the machine comes back with the result and the reply sender of its request.
    Done(Machine, u32, oneshot::Sender<u32>),
}

impl Message for Request {
    type Channel = MpscChannel<Self>;
}

struct Actor {
    /// `None` while a work has it.
    machine: Option<Machine>,
    waiting: VecDeque<(u32, oneshot::Sender<u32>)>,
    children: Children,
    report_sender: mpsc::Sender<Request>,
}

impl Actor {
    fn run(ctx: Context) {
        let mut requests = ctx.receiver::<Request>();
        let mut actor = Actor {
            machine: Some(Machine { runs: 0 }),
            waiting: VecDeque::new(),
            children: Children::new(&ctx),
            report_sender: ctx.sender::<Request>(),
        };

        truba::spawn_event_loop!(ctx, {
            Some(request) = requests.recv() => match request {
                Request::Run(input, reply_sender) => {
                    actor.waiting.push_back((input, reply_sender));
                    actor.start_next();
                },
                Request::Waiting(reply_sender) => {
                    reply_sender.reply(actor.waiting.len());
                },
                Request::Done(machine, output, reply_sender) => {
                    println!("run #{} is done", machine.runs);
                    actor.machine = Some(machine);
                    reply_sender.reply(output);
                    actor.start_next();
                },
            },
        });
    }

    /// Starts the next waiting work, if the machine is here.
    fn start_next(&mut self) {
        let Some(mut machine) = self.machine.take() else {
            return;
        };

        let Some((input, reply_sender)) = self.waiting.pop_front() else {
            self.machine = Some(machine);
            return;
        };

        self.children.spawn_blocking_report(
            move || {
                let output = machine.run(input);
                (machine, output)
            },
            self.report_sender.clone(),
            move |(machine, output)| Request::Done(machine, output, reply_sender),
        );
    }
}

#[tokio::main]
async fn main() {
    let ctx = Context::new();
    Actor::run(ctx.clone());
    let actor = ctx.sender::<Request>();

    // Three works are asked for at once; they run one after another
    let replies: Vec<_> = (1..=3)
        .map(|input| actor.ask(|reply_sender| Request::Run(input, reply_sender)))
        .collect();

    // The actor is not blocked by them
    println!("waiting: {:?}", actor.ask(Request::Waiting).await);

    for reply in replies {
        println!("output: {:?}", reply.await);
    }

    ctx.shutdown().await;
}
