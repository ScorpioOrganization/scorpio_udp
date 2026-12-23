//! Runs the wait for events of the C interface in every order that its threads can have.
//!
//! `inbox.rs` is the file of `scorpio_udp_ffi` itself. Only the locks, the eventfd and the driver come from here. If a
//! wake-up can get lost, Loom finds that all threads sleep and stops with an error.

#[path = "../../crates/scorpio_udp_ffi/src/inbox.rs"]
mod inbox;
mod signal;
mod sync;

use std::collections::VecDeque;
use std::future::poll_fn;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::task::{Poll, Waker};
use std::time::Instant;

use inbox::{Answer, Health, Inbox, Source};
use loom::sync::Mutex;
use loom::thread;
use signal::Signal;

/// The events of an endpoint, as `Events` of `scorpio_udp` has them.
#[derive(Default)]
struct Queue {
    events: VecDeque<u8>,
    ended: bool,
    waker: Option<Waker>,
}

#[derive(Clone)]
struct Events(Arc<Mutex<Queue>>);

impl Events {
    fn change(&self, f: impl FnOnce(&mut Queue)) {
        let waker = {
            let mut queue = self.0.lock().unwrap();
            f(&mut queue);
            queue.waker.take()
        };
        // Not under the lock, like the driver.
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    fn push(&self, event: u8) {
        self.change(|queue| queue.events.push_back(event));
    }

    fn end(&self) {
        self.change(|queue| queue.ended = true);
    }
}

impl Source for Events {
    type Event = u8;

    async fn next(&mut self) -> Option<u8> {
        poll_fn(|context| {
            let mut queue = self.0.lock().unwrap();
            match queue.events.pop_front() {
                None if !queue.ended => {
                    queue.waker = Some(context.waker().clone());
                    Poll::Pending
                }
                event => Poll::Ready(event),
            }
        })
        .await
    }
}

fn endpoint() -> (Events, Arc<Health>, Arc<Inbox<Events>>) {
    let events = Events(Arc::new(Mutex::new(Queue::default())));
    let health = Arc::new(Health::new(Arc::new(Signal::new())));
    let inbox = Arc::new(Inbox::new(events.clone(), health.clone()));
    (events, health, inbox)
}

/// Waits in the call until the end.
fn until_the_end(inbox: &Inbox<Events>) -> Vec<u8> {
    let mut got = Vec::new();
    loop {
        match inbox.next(None) {
            Answer::Event(event) => got.push(event),
            Answer::Ended => return got,
            Answer::Empty => panic!("it did not wait"),
            Answer::Broken => panic!("nothing broke"),
        }
    }
}

fn a_waiting_call_gets_everything() {
    let (events, _, inbox) = endpoint();
    let driver = thread::spawn(move || {
        events.push(1);
        events.push(2);
        events.end();
    });
    assert_eq!(until_the_end(&inbox), [1, 2]);
    driver.join().unwrap();
}

/// Each event goes to one of them, and both hear of the end.
fn two_threads_wait() {
    let (events, _, inbox) = endpoint();
    let other = thread::spawn({
        let inbox = inbox.clone();
        move || until_the_end(&inbox)
    });
    let driver = thread::spawn(move || {
        events.push(1);
        events.end();
    });
    let mut got = until_the_end(&inbox);
    got.extend(other.join().unwrap());
    assert_eq!(got, [1]);
    driver.join().unwrap();
}

/// A program that sleeps in `epoll` and then takes events until there is none.
fn a_program_that_watches_the_descriptor() {
    let (events, _, inbox) = endpoint();
    let driver = thread::spawn(move || {
        events.push(1);
        events.push(2);
        events.end();
    });
    let mut got = Vec::new();
    'program: loop {
        inbox.signal().wait(None);
        loop {
            match inbox.next(Some(Instant::now())) {
                Answer::Event(event) => got.push(event),
                Answer::Empty => break,
                Answer::Ended => break 'program,
                Answer::Broken => panic!("nothing broke"),
            }
        }
    }
    assert_eq!(got, [1, 2]);
    driver.join().unwrap();
}

/// After a panic nobody sleeps on, whatever comes at the same time.
fn two_threads_wait_when_it_breaks() {
    let (events, health, inbox) = endpoint();
    let until_broken = |inbox: &Inbox<Events>| while !matches!(inbox.next(None), Answer::Broken) {};
    let other = thread::spawn({
        let inbox = inbox.clone();
        move || until_broken(&inbox)
    });
    let driver = thread::spawn(move || {
        events.push(1);
        health.set_broken();
    });
    until_broken(&inbox);
    other.join().unwrap();
    driver.join().unwrap();
}

/// `preemptions`: how often a thread may be stopped at any place, in one run. Without it every order is tried, which
/// takes too long in some of the tests.
fn try_orders(name: &str, preemptions: Option<usize>, test: fn()) {
    let (start, count) = (Instant::now(), Arc::new(AtomicU64::new(0)));
    let mut model = loom::model::Builder::new();
    model.preemption_bound = preemptions;
    model.check({
        let count = count.clone();
        move || {
            count.fetch_add(1, Relaxed);
            test();
        }
    });
    let which = preemptions.map_or("all".into(), |n| format!("up to {n} preemptions"));
    println!("{name}: {} orders ({which}), {:.1} s", count.load(Relaxed), start.elapsed().as_secs_f32());
}

fn main() {
    try_orders("a waiting call gets everything", None, a_waiting_call_gets_everything);
    try_orders("a program that watches the descriptor", None, a_program_that_watches_the_descriptor);
    try_orders("two threads wait", Some(4), two_threads_wait);
    try_orders("two threads wait when it breaks", Some(4), two_threads_wait_when_it_breaks);
}
