use std::{
    collections::BinaryHeap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use gpui::{
    PlatformDispatcher, Priority, PriorityQueueReceiver, PriorityQueueSender, RunnableVariant,
    profiler,
};
use parking_lot::{Condvar, Mutex};
use winit::event_loop::EventLoopProxy;

const MIN_THREADS: usize = 2;

/// Sent through the winit event loop to wake the main thread so it drains
/// queued main-thread runnables.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WakeUp;

/// Wakes the winit event loop, coalescing wakeups until the main thread
/// drains the queue again.
pub(crate) struct MainThreadWaker {
    proxy: Mutex<EventLoopProxy<WakeUp>>,
    pending: AtomicBool,
}

impl MainThreadWaker {
    pub(crate) fn new(proxy: EventLoopProxy<WakeUp>) -> Self {
        Self {
            proxy: Mutex::new(proxy),
            pending: AtomicBool::new(false),
        }
    }

    pub(crate) fn wake(&self) {
        if !self.pending.swap(true, Ordering::AcqRel) {
            // Fails only once the event loop has exited, when there is
            // nothing left to wake.
            self.proxy.lock().send_event(WakeUp).ok();
        }
    }

    /// Called by the main thread right before draining, so wakeups sent
    /// while draining schedule another pass.
    pub(crate) fn clear(&self) {
        self.pending.store(false, Ordering::Release);
    }
}

/// The [`PlatformDispatcher`] used by the winit platform.
///
/// Background work runs on a worker pool and timers on a dedicated thread.
/// Main-thread runnables are queued and the winit event loop is woken through
/// an [`EventLoopProxy`]; the platform drains them from its event handler.
pub struct WinitDispatcher {
    main_sender: PriorityQueueSender<RunnableVariant>,
    background_sender: PriorityQueueSender<RunnableVariant>,
    timers: Arc<TimerQueue>,
    waker: Arc<MainThreadWaker>,
    main_thread_id: thread::ThreadId,
}

impl Drop for WinitDispatcher {
    fn drop(&mut self) {
        self.timers.state.lock().stopped = true;
        self.timers.condvar.notify_all();
    }
}

impl WinitDispatcher {
    pub(crate) fn new(
        waker: Arc<MainThreadWaker>,
    ) -> (Self, PriorityQueueReceiver<RunnableVariant>) {
        let (main_sender, main_receiver) = PriorityQueueReceiver::new();
        let (background_sender, background_receiver) = PriorityQueueReceiver::new();

        let thread_count =
            thread::available_parallelism().map_or(MIN_THREADS, |i| i.get().max(MIN_THREADS));
        for i in 0..thread_count {
            let receiver: PriorityQueueReceiver<RunnableVariant> = background_receiver.clone();
            thread::Builder::new()
                .name(format!("Worker-{i}"))
                .spawn(move || {
                    for runnable in receiver.iter() {
                        run_runnable(runnable);
                    }
                })
                .expect("failed to spawn background worker thread");
        }
        drop(background_receiver);

        let timers = Arc::new(TimerQueue::default());
        {
            let timers = timers.clone();
            thread::Builder::new()
                .name("Timer".to_owned())
                .spawn(move || timers.run())
                .expect("failed to spawn timer thread");
        }

        (
            Self {
                main_sender,
                background_sender,
                timers,
                waker,
                main_thread_id: thread::current().id(),
            },
            main_receiver,
        )
    }
}

pub(crate) fn run_runnable(runnable: RunnableVariant) {
    let location = runnable.metadata().location;
    let spawned = runnable.metadata().spawned;
    profiler::update_running_task(spawned, location);
    runnable.run();
    profiler::save_task_timing();
}

impl PlatformDispatcher for WinitDispatcher {
    fn is_main_thread(&self) -> bool {
        thread::current().id() == self.main_thread_id
    }

    fn dispatch(&self, runnable: RunnableVariant, priority: Priority) {
        self.background_sender
            .send(priority, runnable)
            .unwrap_or_else(|_| panic!("background worker threads have shut down"));
    }

    fn dispatch_on_main_thread(&self, runnable: RunnableVariant, priority: Priority) {
        match self.main_sender.send(priority, runnable) {
            Ok(()) => self.waker.wake(),
            // The runnable may wrap a `!Send` future, so it must not be
            // dropped off the main thread. A failed send means the receiver
            // is gone and the app is shutting down, so leaking is harmless.
            Err(runnable) => std::mem::forget(runnable),
        }
    }

    fn dispatch_after(&self, duration: Duration, runnable: RunnableVariant) {
        self.timers.push(Instant::now() + duration, runnable);
    }

    fn spawn_dedicated_thread(
        &self,
        name: String,
        _priority: gpui::ThreadPriority,
        f: Box<dyn FnOnce() + Send>,
    ) -> anyhow::Result<()> {
        thread::Builder::new().name(name).spawn(f)?;
        Ok(())
    }
}

#[derive(Default)]
struct TimerQueue {
    state: Mutex<TimerQueueState>,
    condvar: Condvar,
}

#[derive(Default)]
struct TimerQueueState {
    stopped: bool,
    heap: BinaryHeap<TimerEntry>,
    next_seq: u64,
}

struct TimerEntry {
    due: Instant,
    seq: u64,
    runnable: RunnableVariant,
}

impl PartialEq for TimerEntry {
    fn eq(&self, other: &Self) -> bool {
        self.due == other.due && self.seq == other.seq
    }
}

impl Eq for TimerEntry {}

impl PartialOrd for TimerEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TimerEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Reversed so the earliest deadline (then the earliest insertion) is
        // at the top of the max-heap.
        other
            .due
            .cmp(&self.due)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

impl TimerQueue {
    fn push(&self, due: Instant, runnable: RunnableVariant) {
        let mut state = self.state.lock();
        let seq = state.next_seq;
        state.next_seq += 1;
        state.heap.push(TimerEntry { due, seq, runnable });
        self.condvar.notify_one();
    }

    fn run(&self) {
        let mut state = self.state.lock();
        while !state.stopped {
            let Some(entry) = state.heap.peek() else {
                self.condvar.wait(&mut state);
                continue;
            };
            let due = entry.due;
            if due > Instant::now() {
                self.condvar.wait_until(&mut state, due);
                continue;
            }
            let Some(entry) = state.heap.pop() else {
                continue;
            };
            drop(state);
            run_runnable(entry.runnable);
            state = self.state.lock();
        }
    }
}
