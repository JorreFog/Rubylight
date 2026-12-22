//! Deadline waits, event signals and what the process asks of the system while it streams.
use anyhow::{Result, ensure};
use rubylight_linux_io::dbus;
use std::{
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

/// Paced waits start with this wake lead and never exceed the maximum.
const PACED_LEAD_INITIAL_US: u32 = 60;
const PACED_LEAD_MAX_US: u32 = 1000;
/// How long before a precise deadline the thread wakes to spin: the kernel's timers are exact to
/// some 10 us once the thread's slack is off, far from Windows' millisecond.
const SPIN_LEAD: Duration = Duration::from_micros(150);

/// Deadline waits of one media worker, with the wake lateness its paced waits measured (us).
pub struct Timer(AtomicU32);
/// An event that stays set until it is reset. Each consumer owns one; publishing before a wait is
/// safe.
pub struct Signal {
    event: OwnedFd,
    state: Mutex<()>,
    signaled: AtomicBool,
    external: AtomicBool,
}

fn check(result: libc::ssize_t) -> Result<()> {
    ensure!(result >= 0, std::io::Error::last_os_error());
    Ok(())
}
impl Signal {
    pub fn new() -> Result<Self> {
        // SAFETY: eventfd takes plain values; the new descriptor is owned once.
        let event = unsafe {
            let fd = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
            check(fd as libc::ssize_t)?;
            OwnedFd::from_raw_fd(fd)
        };
        Ok(Self {
            event,
            state: Mutex::new(()),
            signaled: AtomicBool::new(false),
            external: AtomicBool::new(false),
        })
    }
    fn write(&self) -> Result<()> {
        let one = 1u64;
        // SAFETY: writes the 8 bytes of a live local.
        let result = unsafe { libc::write(self.event.as_raw_fd(), (&raw const one).cast(), 8) };
        // A full counter is a set event too.
        if result < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EAGAIN) {
            return Ok(());
        }
        check(result)
    }
    pub fn set(&self) -> Result<()> {
        let _guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if self.external.load(Ordering::Acquire) || !self.signaled.load(Ordering::Acquire) {
            self.write()?;
            self.signaled.store(true, Ordering::Release);
        }
        Ok(())
    }
    /// The eventfd, to hand to a driver or another process. From then on [`Self::is_set`] asks the
    /// kernel.
    pub fn raw(&self) -> RawFd {
        self.external.store(true, Ordering::Release);
        self.event.as_raw_fd()
    }
    /// Whether the event is set, without waiting.
    pub fn is_set(&self) -> bool {
        if !self.external.load(Ordering::Acquire) {
            return self.signaled.load(Ordering::Acquire);
        }
        poll(&[self.event.as_raw_fd()], Some(Duration::ZERO)).is_ok_and(|ready| ready.is_some())
    }
    /// Reset while holding the protected capture-image lock, before waiting.
    pub fn reset(&self) -> Result<()> {
        let _guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if self.external.load(Ordering::Acquire) || self.signaled.load(Ordering::Acquire) {
            let mut count = 0u64;
            // SAFETY: reads 8 bytes into a live local; the descriptor does not block.
            let result = unsafe { libc::read(self.event.as_raw_fd(), (&raw mut count).cast(), 8) };
            if result < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EAGAIN) {
                check(result)?;
            }
            self.signaled.store(false, Ordering::Release);
        }
        Ok(())
    }
}

/// Waits for the first readable descriptor, forever without a timeout. Interrupted waits report
/// that nothing is ready; every caller checks its deadline again.
fn poll(fds: &[RawFd], timeout: Option<Duration>) -> Result<Option<usize>> {
    let mut polled = [libc::pollfd {
        fd: -1,
        events: libc::POLLIN,
        revents: 0,
    }; 3];
    ensure!(fds.len() <= polled.len(), "too many wait signals");
    for (slot, &fd) in polled.iter_mut().zip(fds) {
        slot.fd = fd;
    }
    let time = timeout.map(|t| libc::timespec {
        tv_sec: t.as_secs().min(i32::MAX as u64) as libc::time_t,
        tv_nsec: t.subsec_nanos().into(),
    });
    // SAFETY: the array and the optional time live through the call; no signal mask.
    let ready = unsafe {
        libc::ppoll(
            polled.as_mut_ptr(),
            fds.len() as libc::nfds_t,
            time.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
            std::ptr::null(),
        )
    };
    if ready < 0 {
        let error = std::io::Error::last_os_error();
        ensure!(error.kind() == std::io::ErrorKind::Interrupted, error);
        return Ok(None);
    }
    Ok(polled[..fds.len()].iter().position(|p| p.revents != 0))
}

/// Without this the kernel may delay each wait by 50 us to batch wakeups. Real-time threads have
/// no slack anyway.
fn exact_timers() {
    thread_local! {
        static DONE: () = {
            // SAFETY: changes one setting of the calling thread.
            unsafe { libc::prctl(libc::PR_SET_TIMERSLACK, 1 as libc::c_ulong, 0, 0, 0) };
        };
    }
    DONE.with(|()| ());
}

impl Timer {
    pub fn new() -> Result<Self> {
        Ok(Self(AtomicU32::new(PACED_LEAD_INITIAL_US)))
    }
    pub fn until(&self, deadline: Instant) {
        if self.wait_until(deadline, &[]).is_err() {
            // A failed kernel wait must not turn a busy media worker into a spin loop.
            std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        }
    }
    /// A deadline wait that never returns early and spins for the last moment.
    pub fn until_precise(&self, deadline: Instant) {
        if let Some(wake) = deadline.checked_sub(SPIN_LEAD)
            && Instant::now() < wake
        {
            self.until(wake);
        }
        while Instant::now() < deadline {
            std::hint::spin_loop();
        }
    }
    /// Packet pacing without spinning: wakes early by the lateness this timer has measured, so
    /// that wakes land on the deadline on average. The pacer's own deadline keeps the average
    /// rate exact, and an early send earns no extra credit.
    pub fn until_paced(&self, deadline: Instant) {
        let _ = self.wait_paced(deadline, None);
    }
    pub fn until_paced_or_signal(&self, deadline: Instant, signal: &Signal) -> Result<bool> {
        self.wait_paced(deadline, Some(signal))
    }
    fn wait_paced(&self, deadline: Instant, signal: Option<&Signal>) -> Result<bool> {
        let now = Instant::now();
        let lead_us = self.0.load(Ordering::Relaxed);
        let lead = Duration::from_micros(u64::from(lead_us));
        let Some(target) = deadline.checked_sub(lead) else {
            return Ok(false);
        };
        if target <= now {
            return Ok(false);
        }
        if let Some(signal) = signal {
            if self.until_or_signal(target, signal)? {
                return Ok(true);
            }
        } else {
            self.until(target);
        }
        let late = Instant::now()
            .saturating_duration_since(target)
            .as_micros()
            .min(u128::from(u32::MAX)) as u32;
        self.0.store(paced_lead(lead_us, late), Ordering::Relaxed);
        Ok(false)
    }
    /// Like [`Self::until_precise`]; a signal ends the wait at any time.
    pub fn until_or_signal_precise(&self, deadline: Instant, signal: &Signal) -> Result<bool> {
        if let Some(wake) = deadline.checked_sub(SPIN_LEAD)
            && Instant::now() < wake
            && self.until_or_signal(wake, signal)?
        {
            return Ok(true);
        }
        while Instant::now() < deadline {
            if signal.is_set() {
                return Ok(true);
            }
            std::hint::spin_loop();
        }
        Ok(signal.is_set())
    }
    /// Waits for `signal` or the deadline; true when the signal ended the wait.
    pub fn until_or_signal(&self, deadline: Instant, signal: &Signal) -> Result<bool> {
        self.wait_until(deadline, &[signal])
    }
    /// Waits for `signal`, `extra` (such as an encoder's output event) or the deadline; true when
    /// either event ended the wait.
    pub fn until_or_signals(
        &self,
        deadline: Instant,
        signal: &Signal,
        extra: Option<&Signal>,
    ) -> Result<bool> {
        match extra {
            Some(extra) => self.wait_until(deadline, &[signal, extra]),
            None => self.wait_until(deadline, &[signal]),
        }
    }
    /// A deadline wait that `event`, when there is one, ends early.
    pub fn until_or_event(&self, deadline: Instant, event: Option<&Signal>) -> Result<bool> {
        match event {
            Some(event) => self.wait_until(deadline, &[event]),
            None => {
                self.until(deadline);
                Ok(false)
            }
        }
    }
    fn wait_until(&self, deadline: Instant, signals: &[&Signal]) -> Result<bool> {
        exact_timers();
        let mut fds = [-1; 3];
        ensure!(signals.len() <= fds.len(), "too many wait signals");
        for (fd, signal) in fds.iter_mut().zip(signals) {
            *fd = signal.event.as_raw_fd();
        }
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            if poll(&fds[..signals.len()], Some(left))?.is_some() {
                return Ok(true);
            }
        }
    }
}
/// A wait of the calling thread, exact to some 10 us.
pub fn wait(duration: Duration) {
    exact_timers();
    std::thread::sleep(duration);
}
/// One-eighth exponential average of measured lateness. A single long stall moves the lead by at
/// most 1/8 of the cap.
fn paced_lead(lead: u32, late_us: u32) -> u32 {
    let late = late_us.min(PACED_LEAD_MAX_US);
    ((lead * 7 + late) / 8).min(PACED_LEAD_MAX_US)
}

/// Keeps the screen from blanking and locking while it is captured, and other programs'
/// notifications from covering the picture; Plasma keeps those in its history. The desktop also drops the
/// request when the host's connection ends, so a crash leaves nothing behind.
pub struct DisplayAwake {
    cookie: Option<u32>,
    quiet: Option<u32>,
    /// The guard stays on the thread that made it, as upstream's.
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}
fn screen_saver<T: serde::Serialize + zbus::zvariant::DynamicType>(
    method: &str,
    body: &T,
) -> Result<zbus::Message> {
    const NAME: &str = "org.freedesktop.ScreenSaver";
    Ok(dbus::session()?.call_method(
        Some(NAME),
        "/org/freedesktop/ScreenSaver",
        Some(NAME),
        method,
        body,
    )?)
}
fn notifications<T: serde::Serialize + zbus::zvariant::DynamicType>(
    method: &str,
    body: &T,
) -> Result<zbus::Message> {
    const NAME: &str = "org.freedesktop.Notifications";
    Ok(dbus::session()?.call_method(
        Some(NAME),
        "/org/freedesktop/Notifications",
        Some(NAME),
        method,
        body,
    )?)
}
impl DisplayAwake {
    pub fn enter() -> Result<Self> {
        // Not worth failing a stream for: a compositor without a screen saver has none to stop.
        let cookie = screen_saver("Inhibit", &("Rubylight", "The desktop is being streamed"))
            .and_then(|reply| Ok(reply.body().deserialize::<u32>()?));
        if let Err(error) = &cookie {
            tracing::debug!(%error, "the desktop offers no way to keep the screen on");
        }
        let hints = std::collections::HashMap::<&str, zbus::zvariant::Value<'_>>::new();
        let quiet = notifications(
            "Inhibit",
            &("rubylight", "The desktop is being streamed", hints),
        )
        .and_then(|reply| Ok(reply.body().deserialize::<u32>()?));
        if let Err(error) = &quiet {
            tracing::debug!(%error, "the desktop offers no way to hold notifications back");
        }
        Ok(Self {
            cookie: cookie.ok(),
            quiet: quiet.ok(),
            _thread: std::marker::PhantomData,
        })
    }
}
impl Drop for DisplayAwake {
    fn drop(&mut self) {
        if let Some(cookie) = self.cookie
            && let Err(error) = screen_saver("UnInhibit", &(cookie,))
        {
            tracing::debug!(%error, "letting the screen blank again failed");
        }
        if let Some(cookie) = self.quiet
            && let Err(error) = notifications("UnInhibit", &(cookie,))
        {
            tracing::debug!(%error, "letting notifications through again failed");
        }
    }
}

/// The host's own CPU priority while any session is active. Counted, so that overlapping sessions
/// do not end it early. Media threads ask for real-time scheduling themselves.
pub struct ProcessPriorityScope(());
struct ProcessPriority {
    count: usize,
    previous: Option<i32>,
}
static PROCESS_PRIORITY: Mutex<ProcessPriority> = Mutex::new(ProcessPriority {
    count: 0,
    previous: None,
});
/// As much as rtkit and most desktops' limits allow without asking.
const NICE: i32 = -10;
fn nice() -> i32 {
    // SAFETY: plain values, of this process.
    unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) }
}
fn set_nice(value: i32) -> bool {
    // SAFETY: plain values, of the calling thread; threads made from it follow.
    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, value) == 0 }
}
impl ProcessPriorityScope {
    pub fn enter() -> Self {
        let mut state = PROCESS_PRIORITY
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state.count == 0 {
            let previous = nice();
            if previous > NICE && set_nice(NICE) {
                state.previous = Some(previous);
            }
        }
        state.count += 1;
        Self(())
    }
    /// How many active scopes currently hold elevated process scheduling.
    pub fn active() -> usize {
        PROCESS_PRIORITY
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .count
    }
}
impl Drop for ProcessPriorityScope {
    fn drop(&mut self) {
        let mut state = PROCESS_PRIORITY
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.count -= 1;
        if state.count == 0
            && let Some(previous) = state.previous.take()
        {
            set_nice(previous);
        }
    }
}

/// Held by each stream; the first one enters and the last one leaves.
pub struct StreamingScope(());
struct Streams {
    count: usize,
    priority: Option<ProcessPriorityScope>,
    first: Option<Box<dyn Send>>,
}
static STREAMS: Mutex<Streams> = Mutex::new(Streams {
    count: 0,
    priority: None,
    first: None,
});
impl StreamingScope {
    pub fn enter() -> Self {
        Self::enter_with(|| None)
    }
    /// `on_first` runs when the first active stream enters, and its guard is dropped when the last
    /// one leaves (used for Wi-Fi scan mode).
    pub fn enter_with(on_first: impl FnOnce() -> Option<Box<dyn Send>>) -> Self {
        let mut streams = STREAMS.lock().unwrap_or_else(PoisonError::into_inner);
        if streams.count == 0 {
            streams.first = on_first();
            streams.priority = Some(ProcessPriorityScope::enter());
        }
        streams.count += 1;
        Self(())
    }
    /// How many streams hold a scope now.
    pub fn active() -> usize {
        STREAMS.lock().unwrap_or_else(PoisonError::into_inner).count
    }
}
impl Drop for StreamingScope {
    fn drop(&mut self) {
        let mut streams = STREAMS.lock().unwrap_or_else(PoisonError::into_inner);
        streams.count -= 1;
        if streams.count == 0 {
            streams.priority = None;
            drop(streams.first.take());
        }
    }
}

/// `CLOCK_MONOTONIC` counts nanoseconds.
pub fn qpc_frequency() -> u64 {
    1_000_000_000
}
/// The monotonic clock in milliseconds, which the test receiver reads as `clock_ms()`.
pub fn qpc_ms() -> f64 {
    rubylight_linux_wlcapture::monotonic_ns() as f64 / 1e6
}
/// Linux throttles no process for having no window.
pub fn disable_power_throttling() {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn a_signal_ends_a_wait_and_stays_set_until_reset() -> Result<()> {
        let (timer, signal) = (Timer::new()?, Arc::new(Signal::new()?));
        let far = || Instant::now() + Duration::from_secs(20);
        signal.set()?;
        signal.set()?;
        assert!(timer.until_or_signal(far(), &signal)? && timer.until_or_signal(far(), &signal)?);
        signal.reset()?;
        assert!(!signal.is_set());
        assert!(!timer.until_or_signal(Instant::now() + Duration::from_millis(5), &signal)?);
        let other = signal.clone();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            other.set()
        });
        let start = Instant::now();
        assert!(timer.until_or_signals(far(), &Signal::new()?, Some(&signal))?);
        assert!(start.elapsed() < Duration::from_secs(5));
        thread.join().unwrap()
    }
    #[test]
    fn what_a_driver_does_with_the_descriptor_counts() -> Result<()> {
        let signal = Signal::new()?;
        let fd = signal.raw();
        let one = 1u64;
        // SAFETY: the signal keeps the descriptor open; 8 bytes of a live local.
        unsafe { libc::write(fd, (&raw const one).cast(), 8) };
        assert!(signal.is_set());
        signal.reset()?;
        assert!(!signal.is_set());
        signal.set()?;
        assert!(signal.is_set());
        Ok(())
    }
    #[test]
    fn the_state_and_the_descriptor_agree_after_a_race() -> Result<()> {
        let signal = Signal::new()?;
        for _ in 0..64 {
            std::thread::scope(|s| {
                s.spawn(|| (0..200).for_each(|_| signal.set().unwrap()));
                s.spawn(|| (0..200).for_each(|_| signal.reset().unwrap()));
            });
            let kernel = poll(&[signal.event.as_raw_fd()], Some(Duration::ZERO))?.is_some();
            assert_eq!(signal.is_set(), kernel);
        }
        Ok(())
    }
    #[test]
    fn no_wait_ends_early() -> Result<()> {
        let timer = Timer::new()?;
        for us in [50, 300, 2_000] {
            let deadline = Instant::now() + Duration::from_micros(us);
            timer.until(deadline);
            assert!(Instant::now() >= deadline);
            let deadline = Instant::now() + Duration::from_micros(us);
            timer.until_precise(deadline);
            assert!(Instant::now() >= deadline);
        }
        assert_eq!(paced_lead(80, 80), 80);
        assert!(paced_lead(0, u32::MAX) <= PACED_LEAD_MAX_US / 8);
        Ok(())
    }
    #[test]
    fn the_first_stream_enters_and_the_last_one_leaves() {
        struct Guard(Arc<AtomicBool>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let left = Arc::new(AtomicBool::new(false));
        let guard = Guard(left.clone());
        let first = StreamingScope::enter_with(|| Some(Box::new(guard)));
        let second = StreamingScope::enter_with(|| panic!("not the first"));
        drop(first);
        assert!(!left.load(Ordering::SeqCst) && StreamingScope::active() >= 1);
        drop(second);
        assert!(left.load(Ordering::SeqCst));
    }
}
