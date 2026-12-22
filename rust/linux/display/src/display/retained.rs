//! A virtual display that outlives a streaming session: a remote monitor's.
use super::{Guard, Monitor, VirtualOptions};
use crate::lock_unpoisoned;
use anyhow::Result;
use butterpollo_media_policy::framegen::Rate;
use std::{
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

struct Shared {
    guard: Mutex<Option<Guard>>,
    stop: Mutex<bool>,
    stopped: Condvar,
    active: AtomicUsize,
}
pub struct Retained {
    pub output: String,
    pub mode: (u32, u32, u32, bool),
    shared: Arc<Shared>,
    worker: Option<std::thread::JoinHandle<()>>,
}
/// How often the display is checked for.
const CHECK: Duration = Duration::from_secs(1);

impl Retained {
    pub fn stream_started(&self) {
        self.shared.active.fetch_add(1, Ordering::AcqRel);
    }
    pub fn stream_stopped(&self) {
        let less = |users: usize| Some(users.saturating_sub(1));
        let _ = self
            .shared
            .active
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, less);
    }
    /// The output to capture, with a number that changes when it is another display.
    pub fn capture_target(&self) -> (String, u64) {
        lock_unpoisoned(&self.shared.guard).as_ref().map_or_else(
            || (self.output.clone(), 0),
            |guard| (guard.output.clone(), guard.generation()),
        )
    }
    /// [`Guard::switch_hdr`] for this lease's display. False without one.
    pub fn switch_hdr(&self, requested: Option<bool>) -> Result<bool> {
        lock_unpoisoned(&self.shared.guard)
            .as_mut()
            .map_or(Ok(false), |guard| guard.switch_hdr(requested))
    }
    pub fn current_output(&self) -> String {
        self.capture_target().0
    }
    pub fn owns_monitor(&self, monitor: &Monitor) -> bool {
        lock_unpoisoned(&self.shared.guard)
            .as_ref()
            .is_some_and(|guard| guard.owns(monitor))
    }
    fn of(output: String, mode: (u32, u32, u32, bool), guard: Option<Guard>) -> Self {
        Self {
            output,
            mode,
            shared: Arc::new(Shared {
                guard: Mutex::new(guard),
                stop: Mutex::new(false),
                stopped: Condvar::new(),
                active: AtomicUsize::new(0),
            }),
            worker: None,
        }
    }
    /// A lease with no display behind it, for the host's tests.
    pub fn inert(output: &str) -> Self {
        Self::of(output.to_owned(), (0, 0, 0, false), None)
    }
    pub fn create(id: &str, width: u32, height: u32, fps: u32, hdr: bool) -> Result<Self> {
        Self::create_rate(id, width, height, Rate(fps.saturating_mul(1000)), hdr)
    }
    pub fn create_rate(id: &str, width: u32, height: u32, rate: Rate, hdr: bool) -> Result<Self> {
        Self::create_options(
            id,
            width,
            height,
            rate,
            hdr,
            &VirtualOptions::default(),
            None,
        )
    }
    pub fn create_options(
        id: &str,
        width: u32,
        height: u32,
        rate: Rate,
        hdr: bool,
        options: &VirtualOptions,
        on_recovery: Option<Box<dyn Fn() -> Result<()> + Send>>,
    ) -> Result<Self> {
        let guard = Guard::new_virtual_options(
            "",
            true,
            id,
            width,
            height,
            rate,
            Some(hdr),
            None,
            None,
            options,
        )?;
        let output = guard.output.clone();
        let mut retained = Self::of(output, (width, height, rate.0, hdr), Some(guard));
        let shared = retained.shared.clone();
        let worker = std::thread::Builder::new()
            .name("remote-monitor".into())
            .spawn(move || {
                let mut stop = lock_unpoisoned(&shared.stop);
                while !*stop {
                    stop = shared
                        .stopped
                        .wait_timeout(stop, CHECK)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                    if *stop {
                        break;
                    }
                    let fed = lock_unpoisoned(&shared.guard)
                        .as_mut()
                        .map_or(Ok(false), Guard::feed);
                    let laid_out = match fed {
                        Ok(false) => Ok(()),
                        Ok(true) => on_recovery.as_ref().map_or(Ok(()), |recover| recover()),
                        Err(error) => Err(error),
                    };
                    if let Err(error) = laid_out {
                        tracing::warn!(error = %format!("{error:#}"), "the remote monitor's display could not be renewed");
                    }
                }
            })?;
        retained.worker = Some(worker);
        Ok(retained)
    }
}
impl Drop for Retained {
    fn drop(&mut self) {
        *lock_unpoisoned(&self.shared.stop) = true;
        self.shared.stopped.notify_all();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        drop(lock_unpoisoned(&self.shared.guard).take());
    }
}
