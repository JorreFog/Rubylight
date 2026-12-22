//! The hand-over from a capture's thread: always the newest picture, never a queue.
use super::GpuImage;
use crate::timing::Signal;
use anyhow::{Error, Result};
use std::{
    os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::Instant,
};

#[derive(Default)]
struct Latest {
    image: Option<GpuImage>,
    error: Option<Error>,
    started: bool,
}
/// What the capture's thread and its owner share.
pub(super) struct Slot {
    latest: Mutex<Latest>,
    signal: Signal,
    stop: AtomicBool,
    wake: OwnedFd,
    opening: Instant,
}
impl Slot {
    pub fn put(&self, mut image: GpuImage) {
        let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        // A pointer that moved must not hide that the picture before it was new.
        if let Some(replaced) = latest.image.take() {
            image.desktop_updated |= replaced.desktop_updated;
        }
        latest.image = Some(image);
        let first = !std::mem::replace(&mut latest.started, true);
        drop(latest);
        let _ = self.signal.set();
        if first {
            let after_ms = self.opening.elapsed().as_secs_f64() * 1000.;
            tracing::info!(after_ms, "first picture captured");
        }
    }
    pub fn fail(&self, error: Error) {
        let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        latest.error.get_or_insert(error);
        drop(latest);
        let _ = self.signal.set();
    }
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
    fn wake(&self) {
        let one = 1u64.to_ne_bytes();
        // SAFETY: eight bytes from a live local.
        unsafe { libc::write(self.wake.as_raw_fd(), one.as_ptr().cast(), 8) };
    }
    /// Sleeps until `fd` can be read or the owner wants something. True when `fd` can be read.
    pub fn wait(&self, fd: BorrowedFd<'_>) -> bool {
        let mut fds = [fd.as_raw_fd(), self.wake.as_raw_fd()].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN | libc::POLLPRI,
            revents: 0,
        });
        // SAFETY: two live entries.
        unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if fds[1].revents != 0 {
            let mut count = [0u8; 8];
            // SAFETY: eight bytes into a live local.
            unsafe { libc::read(self.wake.as_raw_fd(), count.as_mut_ptr().cast(), 8) };
        }
        fds[0].revents != 0
    }
}

/// A capture on its own thread.
pub(super) struct Runner {
    slot: Arc<Slot>,
    thread: Option<JoinHandle<()>>,
}
impl Runner {
    /// Starts `run` and waits for its word that the capture is open.
    pub fn start<T: Send + 'static>(
        name: &str,
        run: impl FnOnce(&Slot, mpsc::SyncSender<Result<T>>) + Send + 'static,
    ) -> Result<(Self, T)> {
        // SAFETY: a new descriptor, owned here alone.
        let wake = unsafe {
            let fd = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
            anyhow::ensure!(fd >= 0, std::io::Error::last_os_error());
            OwnedFd::from_raw_fd(fd)
        };
        let slot = Arc::new(Slot {
            latest: Mutex::default(),
            signal: Signal::new()?,
            stop: AtomicBool::new(false),
            wake,
            opening: Instant::now(),
        });
        let (ready, opened) = mpsc::sync_channel(1);
        let shared = slot.clone();
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let _priority = super::Priority::input();
                run(&shared, ready);
            })?;
        let runner = Self {
            slot,
            thread: Some(thread),
        };
        let opened = opened
            .recv()
            .map_err(|_| anyhow::anyhow!("the capture ended while it opened"))??;
        Ok((runner, opened))
    }
    pub fn take(&self) -> Result<Option<GpuImage>> {
        let mut latest = self
            .slot
            .latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match latest.error.take() {
            Some(error) => Err(error),
            None => Ok(latest.image.take()),
        }
    }
    pub fn signal(&self) -> &Signal {
        &self.slot.signal
    }
    /// Lets the thread look at what it was told.
    pub fn wake(&self) {
        self.slot.wake();
    }
}
impl Drop for Runner {
    fn drop(&mut self) {
        self.slot.stop.store(true, Ordering::Release);
        self.slot.wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
