//! Worker threads, timers and the main queue, set up like GPUI's Linux dispatcher.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use gpui::{
    PlatformDispatcher, Priority, PriorityQueueReceiver, PriorityQueueSender, RunnableVariant,
};

/// Lets the main thread sleep until there is something to do.
#[derive(Default)]
pub struct Bell(Mutex<bool>, Condvar);

impl Bell {
    pub fn ring(&self) {
        *self.0.lock().expect("bell") = true;
        self.1.notify_one();
    }

    /// Sleeps until the next ring or, when given, at most `limit`.
    pub fn wait(&self, limit: Option<Duration>) {
        let rung = self.0.lock().expect("bell");
        let mut rung = match limit {
            Some(limit) => {
                self.1
                    .wait_timeout_while(rung, limit, |rung| !*rung)
                    .expect("bell")
                    .0
            }
            None => self.1.wait_while(rung, |rung| !*rung).expect("bell"),
        };
        *rung = false;
    }
}

struct Timer(Reverse<(Instant, u64)>, RunnableVariant);

impl PartialEq for Timer {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for Timer {}

impl PartialOrd for Timer {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Timer {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.cmp(&other.0)
    }
}

#[derive(Default)]
struct Timers {
    heap: Mutex<(BinaryHeap<Timer>, u64)>,
    changed: Condvar,
}

pub struct Dispatcher {
    main: PriorityQueueSender<RunnableVariant>,
    background: PriorityQueueSender<RunnableVariant>,
    timers: Arc<Timers>,
    bell: Arc<Bell>,
    main_thread: ThreadId,
}

fn run_timers(timers: &Timers) {
    let mut state = timers.heap.lock().expect("timers");
    loop {
        let wait = state
            .0
            .peek()
            .map(|next| next.0.0.0.saturating_duration_since(Instant::now()));
        match wait {
            Some(Duration::ZERO) => {
                let due = state.0.pop();
                drop(state);
                if let Some(Timer(_, runnable)) = due {
                    runnable.run();
                }
                state = timers.heap.lock().expect("timers");
            }
            Some(wait) => state = timers.changed.wait_timeout(state, wait).expect("timers").0,
            None => state = timers.changed.wait(state).expect("timers"),
        }
    }
}

impl Dispatcher {
    pub fn new(bell: Arc<Bell>) -> (Arc<Self>, PriorityQueueReceiver<RunnableVariant>) {
        let (background, work) = PriorityQueueReceiver::new();
        let (main, inbox) = PriorityQueueReceiver::new();
        let count = thread::available_parallelism().map_or(2, |n| n.get().max(2));
        for i in 0..count {
            let work: PriorityQueueReceiver<RunnableVariant> = work.clone();
            let run = move || {
                for runnable in work.iter() {
                    runnable.run();
                }
            };
            thread::Builder::new()
                .name(format!("Worker-{i}"))
                .spawn(run)
                .expect("a worker");
        }
        let timers = Arc::new(Timers::default());
        let own = timers.clone();
        let run = move || run_timers(&own);
        thread::Builder::new()
            .name("Timer".to_owned())
            .spawn(run)
            .expect("the timer thread");
        let main_thread = thread::current().id();
        (
            Arc::new(Self {
                main,
                background,
                timers,
                bell,
                main_thread,
            }),
            inbox,
        )
    }
}

impl PlatformDispatcher for Dispatcher {
    fn is_main_thread(&self) -> bool {
        thread::current().id() == self.main_thread
    }

    fn dispatch(&self, runnable: RunnableVariant, priority: Priority) {
        if let Err(lost) = self.background.send(priority, runnable) {
            std::mem::forget(lost);
        }
    }

    fn dispatch_on_main_thread(&self, runnable: RunnableVariant, priority: Priority) {
        match self.main.send(priority, runnable) {
            Ok(()) => self.bell.ring(),
            // A main-thread task must not be dropped here, on another thread.
            Err(lost) => std::mem::forget(lost),
        }
    }

    fn dispatch_after(&self, duration: Duration, runnable: RunnableVariant) {
        let mut state = self.timers.heap.lock().expect("timers");
        state.1 += 1;
        let key = Reverse((Instant::now() + duration, state.1));
        state.0.push(Timer(key, runnable));
        self.timers.changed.notify_one();
    }

    fn spawn_realtime(&self, f: Box<dyn FnOnce() + Send>) {
        thread::spawn(f);
    }
}
