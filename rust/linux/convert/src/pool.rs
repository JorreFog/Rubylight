//! A few threads that share the bands of a picture. They sleep between pictures.
use std::{
    panic::AssertUnwindSafe,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread::JoinHandle,
};

/// The closure of the current [`Pool::run`], which outlives every use: `run` waits for them.
#[derive(Clone, Copy)]
struct Task(*const (dyn Fn(usize) + Sync));
// SAFETY: the closure is `Sync`, and `run` keeps it alive while a thread may call it.
unsafe impl Send for Task {}

#[derive(Default)]
struct State {
    task: Option<Task>,
    next: usize,
    parts: usize,
    /// Parts taken and not finished
    active: usize,
    failed: bool,
    stop: bool,
}
#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    work: Condvar,
    done: Condvar,
}
impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
    /// Does parts until none is left. Returns the lock, held.
    fn work<'a>(&'a self, mut state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        while let Some(task) = state.task.filter(|_| state.next < state.parts) {
            let part = state.next;
            state.next += 1;
            state.active += 1;
            drop(state);
            // SAFETY: `run` returns, and the closure dies, only once no part is active.
            let result = std::panic::catch_unwind(AssertUnwindSafe(|| unsafe { (*task.0)(part) }));
            state = self.lock();
            state.active -= 1;
            state.failed |= result.is_err();
            if state.active == 0 && state.next >= state.parts {
                self.done.notify_all();
            }
        }
        state
    }
}

pub(crate) struct Pool {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}
impl Pool {
    pub fn new(threads: usize) -> Self {
        let shared = Arc::new(Shared::default());
        let threads = (1..threads)
            .filter_map(|at| {
                let shared = shared.clone();
                // With fewer threads than asked for the others do more.
                std::thread::Builder::new()
                    .name(format!("convert-{at}"))
                    .spawn(move || {
                        let mut state = shared.lock();
                        while !state.stop {
                            state = shared.work(state);
                            if !state.stop {
                                state = shared
                                    .work
                                    .wait(state)
                                    .unwrap_or_else(PoisonError::into_inner);
                            }
                        }
                    })
                    .ok()
            })
            .collect();
        Self { shared, threads }
    }
    pub fn threads(&self) -> usize {
        self.threads.len() + 1
    }
    /// Calls `task` with 0..`parts` on all threads and this one, and waits for all of it.
    pub fn run(&self, parts: usize, task: &(dyn Fn(usize) + Sync)) {
        if self.threads.is_empty() || parts < 2 {
            (0..parts).for_each(task);
            return;
        }
        // SAFETY: only the lifetime changes, and the task is taken back before this returns.
        let task = unsafe {
            std::mem::transmute::<*const (dyn Fn(usize) + Sync + '_), *const (dyn Fn(usize) + Sync)>(
                task,
            )
        };
        let mut state = self.shared.lock();
        *state = State {
            task: Some(Task(task)),
            parts,
            ..State::default()
        };
        self.shared.work.notify_all();
        state = self.shared.work(state);
        while state.active > 0 {
            state = self
                .shared
                .done
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state.task = None;
        let failed = state.failed;
        drop(state);
        assert!(!failed, "converting a part of the picture panicked");
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        self.shared.lock().stop = true;
        self.shared.work.notify_all();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}
