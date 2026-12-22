//! Waiting for, stopping and cancelling owned processes, and the host's own stop signal.
use super::{
    inspect::{signal, wait_fd},
    spawn::Process,
};
use anyhow::{Context, Result, bail};
use std::{
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicI32, Ordering},
    },
    time::{Duration, Instant},
};

/// A manual-reset event: readable once set.
#[derive(Clone)]
pub(crate) struct Event(Arc<OwnedFd>);
impl Event {
    pub fn new() -> Result<Self> {
        // SAFETY: eventfd returns a new descriptor or -1.
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // SAFETY: the new descriptor is owned once.
        Ok(Self(Arc::new(unsafe { OwnedFd::from_raw_fd(fd) })))
    }
    pub fn set(&self) {
        let one = 1u64;
        // SAFETY: eight live bytes are written to an open eventfd.
        unsafe { libc::write(self.0.as_raw_fd(), (&raw const one).cast(), 8) };
    }
    pub fn requested(&self) -> bool {
        wait_fd(&self.0, Duration::ZERO)
    }
    pub fn fd(&self) -> i32 {
        self.0.as_raw_fd()
    }
}

/// Which of `fds` is ready first, or none within `timeout`.
pub(crate) fn wait_any(fds: &[i32], timeout: Option<Duration>) -> Option<usize> {
    let end = timeout.map(|t| Instant::now() + t);
    loop {
        let mut polls: Vec<libc::pollfd> = fds
            .iter()
            .map(|fd| libc::pollfd {
                fd: *fd,
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        let left = end.map(|e| e.saturating_duration_since(Instant::now()));
        let ms = left.map_or(-1, |l| {
            l.as_micros().div_ceil(1000).min(i32::MAX as u128 - 1) as i32
        });
        // SAFETY: the array is live and its length is passed.
        let ready = unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as _, ms) };
        if ready > 0 {
            return polls.iter().position(|p| p.revents != 0);
        }
        if left.is_some_and(|l| l.is_zero()) {
            return None;
        }
        if ready < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return None;
        }
    }
}

impl Process {
    /// Whether this process runs as root.
    pub fn elevated(&self) -> Result<bool> {
        use std::os::unix::fs::MetadataExt;
        Ok(std::fs::metadata(format!("/proc/{}", self.pid))?.uid() == 0)
    }
    /// A copy of one of the child's descriptors, which must be a real one.
    pub fn duplicate_resource(&self, handle: usize) -> Result<OwnedFd> {
        let number = i32::try_from(handle).context("invalid child resource handle")?;
        // SAFETY: plain system calls on numbers; each descriptor returned is owned once.
        unsafe {
            let process = libc::syscall(libc::SYS_pidfd_open, self.pid, 0) as i32;
            if process < 0 {
                return Err(std::io::Error::last_os_error()).context("open the child process");
            }
            let process = OwnedFd::from_raw_fd(process);
            let copy = libc::syscall(libc::SYS_pidfd_getfd, process.as_raw_fd(), number, 0) as i32;
            if copy < 0 {
                return Err(std::io::Error::last_os_error()).context("copy the child's descriptor");
            }
            Ok(OwnedFd::from_raw_fd(copy))
        }
    }
    /// Windows hosts put handles into a running child; Linux has no such call.
    pub fn duplicate_into_raw(&self, _handle: usize) -> Result<u64> {
        anyhow::bail!("a running process cannot be given a descriptor on Linux")
    }
    pub fn exit_code(&self) -> Result<Option<u32>> {
        self.reap()
    }
    pub fn active_processes(&self) -> Result<u32> {
        Ok(self.job.members().len() as u32)
    }
    pub fn process_ids(&self) -> Result<Vec<u32>> {
        Ok(self.job.members())
    }
    pub fn wait(&self, timeout: Duration) -> Result<u32> {
        if !wait_fd(&self.handle, timeout) {
            bail!("process timed out after {} ms", timeout.as_millis());
        }
        self.code_after_exit()
    }
    /// Wait without polling; cancellation terminates everything this command started before the
    /// owner can run its undo commands.
    pub fn wait_cancellable(
        &self,
        timeout: Duration,
        cancel: &CommandCancellation,
    ) -> Result<Option<u32>> {
        match wait_any(&[cancel.0.fd(), self.handle.as_raw_fd()], Some(timeout)) {
            Some(0) => {
                self.stop()?;
                Ok(None)
            }
            Some(_) => self.code_after_exit().map(Some),
            None => bail!("process timed out after {} ms", timeout.as_millis()),
        }
    }
    /// Linux has no way to ask whether a program pumps its window's messages.
    pub fn wait_input_idle(&self, _timeout: Duration) -> bool {
        false
    }
    /// Let what the command started and left running outlive this `Process`.
    pub fn leave_children_running(&self) -> Result<()> {
        self.leave.store(true, Ordering::Release);
        Ok(())
    }
    /// Wait up to `timeout` for a command that may leave programs running: one that ended by
    /// itself leaves them; otherwise the error, and dropping `self` ends them all.
    pub fn wait_leaving_children(&self, timeout: Duration) -> Result<u32> {
        let code = self.wait(timeout)?;
        self.leave_children_running_or_warn();
        Ok(code)
    }
    pub fn leave_children_running_or_warn(&self) {
        if let Err(error) = self.leave_children_running() {
            tracing::warn!(%error, "could not leave the command's programs running");
        }
    }
    /// End everything the command started, without waiting for it to be gone.
    pub fn terminate(&self) -> Result<()> {
        self.job.kill();
        let _ = signal(&self.handle, libc::SIGKILL);
        Ok(())
    }
    pub fn stop(&self) -> Result<()> {
        self.terminate()?;
        if !wait_fd(&self.handle, Duration::from_secs(5)) {
            bail!("process did not exit after termination");
        }
        self.reap()?;
        self.wait_empty(Duration::from_secs(5));
        Ok(())
    }
    fn wait_empty(&self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        while !self.job.members().is_empty() {
            if Instant::now() >= end {
                return false;
            }
            let _ = self.reap();
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }
    /// Ask every process of the command to end (`SIGTERM`), then end what is left.
    pub fn stop_graceful(&self, timeout: Duration) -> Result<()> {
        self.job.signal(libc::SIGTERM);
        let end = Instant::now() + timeout;
        wait_fd(&self.handle, timeout);
        self.reap()?;
        if self.wait_empty(end.saturating_duration_since(Instant::now())) {
            return Ok(());
        }
        self.stop()
    }
    /// Whether a process of the command whose program is `image` still runs.
    pub fn running_image(&self, image: &str) -> Result<bool> {
        Ok(!self.image_ids(image).is_empty())
    }
    fn image_ids(&self, image: &str) -> Vec<u32> {
        let wanted = |path: &str| {
            path.eq_ignore_ascii_case(image)
                || path
                    .rsplit('/')
                    .next()
                    .is_some_and(|name| name.eq_ignore_ascii_case(image))
        };
        self.job
            .members()
            .into_iter()
            .filter(|pid| super::image_path(*pid).is_some_and(|path| wanted(&path)))
            .collect()
    }
    /// Ask the command's `image` processes to end and wait up to `timeout`. Nothing is forced,
    /// and the other processes are not asked.
    pub fn close_image(&self, image: &str, timeout: Duration) -> Result<bool> {
        for pid in self.image_ids(image) {
            if let Ok(handle) = super::inspect::pidfd(pid) {
                let _ = signal(&handle, libc::SIGTERM);
            }
        }
        let end = Instant::now() + timeout;
        while self.running_image(image)? {
            if Instant::now() >= end {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(true)
    }
    pub fn shutdown_host(&self) -> Result<HostShutdown> {
        signal(&self.handle, libc::SIGTERM)?;
        match self.wait(Duration::from_secs(30)) {
            Ok(code) => Ok(HostShutdown::Graceful(code)),
            Err(_) => {
                self.stop()?;
                Ok(HostShutdown::Forced)
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum HostShutdown {
    Graceful(u32),
    Forced,
}

/// A shared, manual-reset event for cancelling owned application commands.
pub struct CommandCancellation(Event);
impl CommandCancellation {
    pub fn new() -> Result<Self> {
        Ok(Self(Event::new()?))
    }
    pub fn cancel(&self) -> Result<()> {
        self.0.set();
        Ok(())
    }
    pub fn requested(&self) -> bool {
        self.0.requested()
    }
}

static STOP: OnceLock<Event> = OnceLock::new();
static STOP_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_terminate(_: libc::c_int) {
    let one = 1u64;
    // SAFETY: write is async-signal-safe; the eventfd lives in a static and never closes.
    unsafe { libc::write(STOP_FD.load(Ordering::Relaxed), (&raw const one).cast(), 8) };
}

/// Ask this host to stop as its supervisor would (`SIGTERM`).
pub fn request_stop() {
    if let Some(event) = STOP.get() {
        event.set();
    }
}

/// The host's stop request. systemd (or whoever started the host) asks with `SIGTERM`, so a
/// Linux host always has a supervisor that can ask.
pub struct StopSignal(Event);
impl StopSignal {
    pub fn new(_source: Option<&str>) -> Result<Self> {
        if let Some(event) = STOP.get() {
            return Ok(Self(event.clone()));
        }
        let made = Event::new()?;
        let event = STOP.get_or_init(|| made);
        STOP_FD.store(event.fd(), Ordering::Release);
        // SAFETY: the action is fully initialized and its handler is async-signal-safe.
        let installed = unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_terminate as *const () as usize;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut())
        };
        anyhow::ensure!(
            installed == 0,
            "installing the SIGTERM handler: {}",
            std::io::Error::last_os_error()
        );
        Ok(Self(event.clone()))
    }
    pub fn requested(&self) -> bool {
        self.0.requested()
    }
    /// Whether a supervisor can ask for the stop.
    pub fn supervised(&self) -> bool {
        true
    }
    /// Block until the stop is asked for.
    pub fn wait(&self) {
        wait_any(&[self.0.fd()], None);
    }
}
