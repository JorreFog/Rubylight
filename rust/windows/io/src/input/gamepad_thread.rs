//! Drive the virtual gamepads off the input thread. Blocking VHF driver
//! calls must not delay keyboard, mouse, touch or the control stream's
//! acknowledgements.
use super::gamepads::PadMemory;
use super::{Event, Gamepads};
use crate::os::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use anyhow::Result;
use butterpollo_input_policy::input::Batch;
use butterpollo_input_policy::steam_feedback::{SteamHaptic, SteamPads};
use butterpollo_input_policy::{controller_audio, haptics};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HANDLE, WAIT_FAILED},
    System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects},
};

// Linux builds this file from another crate by path, where nested modules need theirs.
#[cfg_attr(target_os = "linux", path = "gamepad_thread/losses.rs")]
mod losses;
#[cfg_attr(target_os = "linux", path = "gamepad_thread/state.rs")]
mod state;
#[cfg_attr(target_os = "linux", path = "gamepad_thread/worker.rs")]
mod worker;

#[cfg(test)]
use losses::lost_warning;
use losses::{Losses, forget_lost, open_driver, reopen_at};
use state::{AudioQueue, Polling, Queue, Stats, enqueue};
use worker::run;
#[cfg(test)]
use worker::{keep_setup, prune_recovery_memory};

/// How often feedback is polled and the back button emulated while a pad is
/// plugged in (4 ms halves worst-case VHF rumble/trigger-rumble feedback delay).
const POLL: Duration = Duration::from_millis(4);
/// Graduated retry backoff for driver handle refusals and failed opens (#138):
/// 2 s -> 5 s -> 15 s -> 60 s instead of jumping straight to a 60 s lockout.
/// From the LOST_LIMIT'th refusal without pads that worked for LOST_SPAN in
/// between, the console warns; from the STOP_LIMIT'th, it opens only at input
/// (at most once per 60 s) until a controller freshly arrives or the next
/// stream or launch begins.
const BACKOFF: [Duration; 4] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(60),
];
/// Fast poll interval while bounded PnP recovery is actively restarting the driver.
const REOPEN: Duration = Duration::from_secs(1);
const LOST_LIMIT: usize = 3;
const STOP_LIMIT: usize = 4;
pub(super) const LOST_SPAN: Duration = Duration::from_secs(60);
/// The warning for a driver that keeps refusing the pads' handle.
const DRIVER_LOST: &str = "input_gamepad_driver";
/// Events waiting for a stalled driver beyond this many are dropped.
const QUEUE_LIMIT: usize = 1024;
/// Moonlight's rumble packet, which synthesized Steam Controller rumble uses.
const RUMBLE_DATA: u16 = 0x010b;
/// How often the `gamepad timings` line is logged while pads are plugged.
const STATS_EVERY: Duration = Duration::from_secs(5);

/// What the gamepad thread hands back to the control stream.
#[derive(Debug, PartialEq)]
pub enum PadReport {
    Haptics(haptics::Frame),
    Speaker(haptics::Frame),
    /// New rumble, lights or trigger effects for a controller.
    Feedback {
        id: u16,
        kind: u16,
        data: Vec<u8>,
    },
    /// A controller arrived on a profile with motion sensors; the client's
    /// arrival capabilities say which sensors to ask for at `rate_hz`.
    Motion {
        id: u8,
        capabilities: u16,
        rate_hz: u16,
    },
}

/// The pads the thread drives: VHF, or a stand-in in tests.
pub(super) trait Pads {
    fn warnings(&mut self, _warnings: Arc<butterpollo_session::session::Warnings>) {}
    fn set_policy(
        &mut self,
        _policy: butterpollo_input_policy::input_policy::Policy,
    ) -> Result<()> {
        Ok(())
    }
    fn apply(&mut self, event: &Event) -> Result<()>;
    fn refresh(&mut self) -> Result<()>;
    /// Controllers whose client should be asked for motion again, with their
    /// arrival capabilities.
    fn motion_requests(&mut self) -> Vec<(u8, u16)> {
        Vec::new()
    }
    fn feedback(&mut self) -> Vec<(u16, u16, Vec<u8>)>;
    /// Feedback reports read from the driver since the last call, coalesced
    /// or not.
    fn feedback_drained(&mut self) -> usize {
        0
    }
    /// Events a driver signals when feedback is waiting (ViGEmBus's
    /// notification requests): the thread waits on them beside its queue
    /// and polls at once instead of at the next tick.
    fn wait_handles(&self, _handles: &mut Vec<HANDLE>) {}
    /// Whether one of [`Pads::wait_handles`]' requests has completed and
    /// waits for the next feedback poll.
    fn feedback_ready(&self) -> bool {
        false
    }
    fn haptics(&mut self) -> Vec<haptics::Frame> {
        vec![]
    }
    fn speaker(&mut self) -> Vec<haptics::Frame> {
        vec![]
    }
    /// Whether a virtual DualSense has queued speaker or haptics PCM frames
    /// ready to forward outside the 8 ms feedback poll cadence.
    fn audio_out_ready(&self) -> bool {
        false
    }
    /// Haptic reports Steam wrote to a virtual Steam Controller whose client
    /// has no real pads, for synthesized rumble.
    fn steam_haptics(&mut self) -> Vec<SteamHaptic> {
        vec![]
    }
    fn audio(&mut self, _id: u16, _kind: u16, _payload: &[u8]) {}
    /// Controllers with an attached USB microphone endpoint, excluding VHF fallback.
    fn audio_ready(&self) -> u16 {
        0
    }
    /// Controllers whose pad is a Steam Controller, a bit each: its back grips are its own.
    fn steam_pads(&self) -> u16 {
        0
    }
    /// VHF Xbox slots at controller arrival, for launch preparation.
    fn vhf_xbox_pads(&self) -> u16 {
        0
    }
    fn motion_supported(&self, id: u16) -> bool;
    /// Effective motion capabilities to request on `Arrival` for controller `id`.
    fn motion_capabilities(&self, _id: u16, arrival_capabilities: u16) -> u16 {
        arrival_capabilities
    }
    /// Target motion sensor reporting rate (Hz) for controller `id` (`250 Hz` for `vhf_steam`
    /// and virtual Steam Deck, `200 Hz` otherwise).
    fn motion_rate_hz(&self, _id: u16) -> u16 {
        super::gamepads::DEFAULT_MOTION_RATE_HZ
    }
    /// Whether any pad is plugged in, and so feedback needs polling.
    fn plugged(&self) -> bool;
    /// Registers a wake callback invoked when background pad attachment finishes.
    fn set_wake(&mut self, _wake: Arc<dyn Fn() + Send + Sync>) {}
    /// Whether any completed background pad attachment is ready to finish.
    fn attach_ready(&self) -> bool {
        false
    }
    fn release_all(&mut self) -> Result<()>;
    /// Presses or releases the virtual controller Guide button (`0x0400`) on behalf of
    /// `guide_button_hotkey`, plugging slot 0 on demand if no controller is active yet.
    fn set_guide_override(&mut self, _pressed: bool) -> Result<()> {
        Ok(())
    }
    /// Whether the driver refused these pads' handle: the thread closes them
    /// and opens the driver again (#138).
    fn lost(&self) -> bool {
        false
    }
    /// Whether the driver's device is still present, for the log line when
    /// it refused the handle.
    fn driver_present(&self) -> bool {
        true
    }
    /// Starts bounded PnP recovery once a refused handle is closed (#138).
    fn recover_driver() -> bool {
        false
    }
    /// Whether bounded PnP recovery is running or settling.
    fn recovering_driver() -> bool {
        false
    }
    /// What the pads opened after these must keep.
    fn memory(&self) -> PadMemory {
        PadMemory::default()
    }
    /// Takes over what the pads before these kept.
    fn remember(&mut self, _memory: PadMemory) {}
}
impl Pads for Gamepads {
    fn warnings(&mut self, warnings: Arc<butterpollo_session::session::Warnings>) {
        self.set_warnings(warnings);
    }
    fn set_policy(&mut self, policy: butterpollo_input_policy::input_policy::Policy) -> Result<()> {
        Gamepads::set_policy(self, policy)
    }
    fn apply(&mut self, event: &Event) -> Result<()> {
        let applied = Gamepads::apply(self, event);
        self.note(applied)
    }
    fn refresh(&mut self) -> Result<()> {
        let refreshed = Gamepads::refresh(self);
        self.note(refreshed)
    }
    fn motion_requests(&mut self) -> Vec<(u8, u16)> {
        Gamepads::motion_requests(self)
    }
    fn feedback(&mut self) -> Vec<(u16, u16, Vec<u8>)> {
        Gamepads::feedback(self)
    }
    fn feedback_drained(&mut self) -> usize {
        self.take_feedback_drained()
    }
    fn wait_handles(&self, handles: &mut Vec<HANDLE>) {
        Gamepads::wait_handles(self, handles);
    }
    fn feedback_ready(&self) -> bool {
        Gamepads::feedback_ready(self)
    }
    fn haptics(&mut self) -> Vec<haptics::Frame> {
        Gamepads::haptics(self)
    }
    fn speaker(&mut self) -> Vec<haptics::Frame> {
        Gamepads::speaker(self)
    }
    fn audio_out_ready(&self) -> bool {
        Gamepads::audio_out_ready(self)
    }
    fn steam_haptics(&mut self) -> Vec<SteamHaptic> {
        self.take_steam_haptics()
    }
    fn audio(&mut self, id: u16, kind: u16, payload: &[u8]) {
        Gamepads::audio(self, id, kind, payload);
    }
    fn audio_ready(&self) -> u16 {
        Gamepads::audio_ready(self)
    }
    fn steam_pads(&self) -> u16 {
        Gamepads::steam_pads(self)
    }
    fn vhf_xbox_pads(&self) -> u16 {
        Gamepads::vhf_xbox_pads(self)
    }
    fn motion_supported(&self, id: u16) -> bool {
        Gamepads::motion_supported(self, id)
    }
    fn motion_capabilities(&self, id: u16, arrival_capabilities: u16) -> u16 {
        Gamepads::motion_capabilities(self, id, arrival_capabilities)
    }
    fn motion_rate_hz(&self, id: u16) -> u16 {
        Gamepads::motion_rate_hz(self, id)
    }
    fn plugged(&self) -> bool {
        !self.active.is_empty()
            || !self.decks.is_empty()
            || !self.dualsenses.is_empty()
            || !self.switch2s.is_empty()
    }
    fn set_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        Gamepads::set_wake(self, wake);
    }
    fn attach_ready(&self) -> bool {
        Gamepads::attach_ready(self)
    }
    fn release_all(&mut self) -> Result<()> {
        let released = Gamepads::release_all(self);
        self.note(released)
    }
    fn set_guide_override(&mut self, pressed: bool) -> Result<()> {
        let res = Gamepads::set_guide_override(self, pressed);
        self.note(res)
    }
    fn lost(&self) -> bool {
        Gamepads::lost(self)
    }
    fn driver_present(&self) -> bool {
        Gamepads::driver_present(self)
    }
    fn recover_driver() -> bool {
        super::gamepad_backend::recover_driver()
    }
    fn recovering_driver() -> bool {
        super::gamepad_backend::recovery_in_progress()
    }
    fn memory(&self) -> PadMemory {
        Gamepads::memory(self)
    }
    fn remember(&mut self, memory: PadMemory) {
        Gamepads::remember(self, memory);
    }
}

struct Shared {
    warnings: Mutex<Arc<butterpollo_session::session::Warnings>>,
    /// Monotonic counter incremented under `warnings` on `set_warnings` so the
    /// worker only locks and clones `warnings` when it actually changed.
    warnings_version: AtomicU64,
    queue: Mutex<Queue>,
    /// Mirrors `queue.release` under `queue` so the worker can check for a pending
    /// release between events without contending on the queue mutex.
    release_pending: AtomicBool,
    /// Signalled with `wake` for the gamepad thread, which waits on it and
    /// the drivers' feedback events together; `wake` stays for
    /// [`GamepadThread::wait_ready`].
    wake_event: OwnedHandle,
    feedback_waker: Mutex<Option<Arc<std::net::UdpSocket>>>,
    /// Set whenever the worker pushes feedback, motion, haptics or speaker frames
    /// for [`GamepadThread::reports`], so idle 1 kHz passes cost one atomic load
    /// instead of three mutex locks.
    feedback_pending: AtomicBool,
    haptics: Mutex<haptics::Queue>,
    speaker: Mutex<haptics::Queue>,
    audio_input: Mutex<AudioQueue>,
    /// Set whenever `audio_input` has pending status or PCM to deliver so the
    /// worker wakes immediately and drains it outside the 8 ms feedback poll gate.
    audio_input_pending: AtomicBool,
    wake: Condvar,
    stop: AtomicBool,
    parked: AtomicBool,
    /// The client's Haptics setting, which Steam Controller rumble follows.
    haptics_on: AtomicBool,
    ready: AtomicU16,
    /// Published before `ready` on each successful arrival, including reuse of a parked slot.
    prepared_vhf_xbox: AtomicU16,
    audio_ready: AtomicU16,
    /// [`Pads::steam_pads`] as the thread last saw it, for the back grip hint.
    steam_pads: AtomicU16,
    /// A stream or launch began: the driver's refusals count from none again,
    /// and one opened only seldom is opened at the next input (#138).
    fresh: AtomicBool,
}
impl Shared {
    /// Wake the gamepad thread and anyone waiting for its pads.
    fn wake(&self) {
        self.wake.notify_all();
        // SAFETY: `wake_event` is an event handle Shared owns.
        if let Err(error) = unsafe { SetEvent(HANDLE(self.wake_event.as_raw_handle())) } {
            tracing::error!(%error, "could not wake the virtual controllers' thread");
        }
    }
}

/// One client's virtual gamepads, driven on their own thread. The input
/// thread only queues events and collects reports. Dropping it waits for
/// the thread, which unplugs the pads and frees their slots first, so a
/// later session never sees a stale pad; one [`GamepadThread::stop_within`]
/// gave up on is left running instead.
pub struct GamepadThread {
    shared: Arc<Shared>,
    reports: Mutex<mpsc::Receiver<PadReport>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    /// [`GamepadThread::stop_within`] timed out: the thread is stuck in the
    /// driver and nothing waits for it again.
    abandoned: AtomicBool,
    /// The back grips no setting maps; pressing one the controller's pad lacks shows a hint.
    unmapped_grips: AtomicU32,
    /// Latest policy for opening or reopening the driver when no pads are open yet.
    open_policy: Option<Arc<Mutex<butterpollo_input_policy::input_policy::Policy>>>,
    /// The `gamepad` profile and the controllers' identities, for the grips each pad has
    /// ([`butterpollo_input_policy::input_policy::pad_back_grips`]).
    profile: u16,
    identities: Mutex<std::collections::BTreeMap<u16, (u16, u16)>>,
    /// Monotonic baseline for lock-free back-grip warning cooldown checks.
    created_at: Instant,
    /// Milliseconds since `created_at` (plus 1; `0` = never warned) of the last
    /// `input_back_grips` warning posted to the current `Warnings` sink.
    back_grip_warned_ms: AtomicU64,
}
impl GamepadThread {
    /// The driver is opened with the first controller event, on the thread.
    pub fn new(
        profile: u16,
        policy: butterpollo_input_policy::input_policy::Policy,
        warnings: Arc<butterpollo_session::session::Warnings>,
    ) -> std::io::Result<Self> {
        let pad_warnings = warnings.clone();
        Self::spawn_with_open_policy(
            profile,
            policy,
            move |policy| Gamepads::open_options(profile, policy, pad_warnings.clone()),
            warnings,
        )
    }
    fn spawn_with_open_policy<P: Pads + 'static>(
        profile: u16,
        policy: butterpollo_input_policy::input_policy::Policy,
        mut open: impl FnMut(butterpollo_input_policy::input_policy::Policy) -> Result<P>
        + Send
        + 'static,
        warnings: Arc<butterpollo_session::session::Warnings>,
    ) -> std::io::Result<Self> {
        let unmapped_grips = policy.unmapped_back_grips();
        let polling = Polling {
            every: POLL,
            backoff: BACKOFF,
            reopen: REOPEN,
        };
        let open_policy = Arc::new(Mutex::new(policy));
        let worker_policy = Arc::clone(&open_policy);
        let mut thread = Self::spawn_polled(
            move || {
                // Drop the mutex guard before opening the driver so `set_policy` never stalls behind driver I/O.
                let policy = worker_policy.lock().unwrap().clone();
                open(policy)
            },
            warnings,
            polling,
        )?;
        thread
            .unmapped_grips
            .store(unmapped_grips, Ordering::Release);
        thread.open_policy = Some(open_policy);
        thread.profile = profile;
        Ok(thread)
    }
    /// Test pads, polled as the VHF pads are by default.
    #[cfg(test)]
    pub(super) fn spawn_reported<P: Pads + 'static>(
        open: impl FnMut() -> Result<P> + Send + 'static,
        warnings: Arc<butterpollo_session::session::Warnings>,
    ) -> std::io::Result<Self> {
        Self::spawn_polled(
            open,
            warnings,
            Polling {
                every: POLL,
                backoff: BACKOFF,
                reopen: REOPEN,
            },
        )
    }
    /// The thread with feedback polled as `poll` says; tests stretch it.
    fn spawn_polled<P: Pads + 'static>(
        open: impl FnMut() -> Result<P> + Send + 'static,
        warnings: Arc<butterpollo_session::session::Warnings>,
        poll: Polling,
    ) -> std::io::Result<Self> {
        // SAFETY: CreateEventW returned a new auto-reset event, which only
        // this OwnedHandle owns.
        let wake_event = unsafe {
            OwnedHandle::from_raw_handle(
                CreateEventW(None, false, false, None)
                    .map_err(std::io::Error::other)?
                    .0,
            )
        };
        let shared = Arc::new(Shared {
            warnings: Mutex::new(warnings),
            warnings_version: AtomicU64::new(1),
            queue: Mutex::default(),
            release_pending: AtomicBool::new(false),
            wake_event,
            feedback_waker: Mutex::default(),
            feedback_pending: AtomicBool::new(false),
            haptics: Mutex::default(),
            speaker: Mutex::default(),
            audio_input: Mutex::default(),
            audio_input_pending: AtomicBool::new(false),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
            parked: AtomicBool::new(false),
            haptics_on: AtomicBool::new(true),
            ready: AtomicU16::new(0),
            prepared_vhf_xbox: AtomicU16::new(0),
            audio_ready: AtomicU16::new(0),
            steam_pads: AtomicU16::new(0),
            fresh: AtomicBool::new(false),
        });
        let (sender, reports) = mpsc::channel();
        let thread = std::thread::Builder::new().name("gamepads".into()).spawn({
            let shared = shared.clone();
            move || run(&shared, open, &sender, poll)
        })?;
        Ok(Self {
            shared,
            reports: Mutex::new(reports),
            thread: Mutex::new(Some(thread)),
            abandoned: AtomicBool::new(false),
            unmapped_grips: AtomicU32::new(0),
            open_policy: None,
            profile: 0,
            identities: Mutex::default(),
            created_at: Instant::now(),
            back_grip_warned_ms: AtomicU64::new(0),
        })
    }
    /// The back grips controller `id`'s pad has itself: every one on a Steam Controller,
    /// whether `gamepad` or Automatic chose it.
    fn pad_back_grips(&self, id: u16) -> u32 {
        use butterpollo_input_policy::input_policy::{VHF_STEAM_CONTROLLER, pad_back_grips};
        let steam = id < 16 && self.shared.steam_pads.load(Ordering::Acquire) & (1 << id) != 0;
        pad_back_grips(
            if steam {
                VHF_STEAM_CONTROLLER
            } else {
                self.profile
            },
            self.identities.lock().unwrap().get(&id).copied(),
        )
    }
    /// Queue an event for the pads; never waits for the driver.
    pub fn set_warnings(&self, warnings: Arc<butterpollo_session::session::Warnings>) {
        let mut guard = self.shared.warnings.lock().unwrap();
        *guard = warnings;
        self.back_grip_warned_ms.store(0, Ordering::Release);
        self.shared.warnings_version.fetch_add(1, Ordering::Release);
    }
    /// Updates a retained thread's policy without tearing down its virtual pads.
    pub fn set_policy(&self, policy: butterpollo_input_policy::input_policy::Policy) {
        self.unmapped_grips
            .store(policy.unmapped_back_grips(), Ordering::Release);
        if let Some(open_policy) = &self.open_policy {
            *open_policy.lock().unwrap() = policy.clone();
        }
        self.shared.queue.lock().unwrap().policy = Some(policy);
        self.shared.wake();
    }
    /// Whether the worker thread has already exited.
    pub fn is_stopped(&self) -> bool {
        self.thread
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(JoinHandle::is_finished)
    }
    fn back_grip_warning_due(&self) -> bool {
        let last = self.back_grip_warned_ms.load(Ordering::Acquire);
        if last == 0 {
            return true;
        }
        let now_ms = (self.created_at.elapsed().as_millis() as u64).saturating_add(1);
        let period_ms = butterpollo_session::session::EVENT_PERIOD.as_millis() as u64;
        now_ms.saturating_sub(last) >= period_ms
    }

    fn mark_back_grip_warned(&self) {
        let now_ms = (self.created_at.elapsed().as_millis() as u64).saturating_add(1);
        self.back_grip_warned_ms.store(now_ms, Ordering::Release);
    }

    fn record_event_metadata(&self, event: &Event, unmapped_grips: u32) {
        if let Event::Arrival { id, .. } = event
            && *id < 16
        {
            self.shared.ready.fetch_and(!(1 << *id), Ordering::Release);
        }
        if let Event::ControllerIdentity(identity) = event {
            self.identities.lock().unwrap().insert(
                u16::from(identity.controller),
                (identity.vendor, identity.product),
            );
        }
        if let Event::Controller { id, buttons, .. } = event
            && buttons & unmapped_grips != 0
            && self.back_grip_warning_due()
            && buttons & unmapped_grips & !self.pad_back_grips(*id) != 0
        {
            self.mark_back_grip_warned();
            self.shared.warnings.lock().unwrap().event(
                "input_back_grips",
                butterpollo_input_policy::input_policy::BACK_GRIP_HINT,
                butterpollo_session::session::EVENT_PERIOD,
            );
        }
    }
    pub fn send(&self, event: Event) {
        let unmapped_grips = self.unmapped_grips.load(Ordering::Acquire);
        self.record_event_metadata(&event, unmapped_grips);
        let mut queue = self.shared.queue.lock().unwrap();
        if queue.oldest.is_none() {
            queue.oldest = Some(Instant::now());
        }
        if !enqueue(&mut queue.events, event) && !std::mem::replace(&mut queue.full, true) {
            self.shared.warnings.lock().unwrap().event("input_gamepad_queue", "Virtual gamepad driver is not keeping up; controller input was dropped. Check the virtual gamepad driver or choose another supported profile.", butterpollo_session::session::EVENT_PERIOD);
        }
        drop(queue);
        self.shared.wake();
    }
    /// Enqueues a pass's gamepad/motion/arrival events under a single queue lock
    /// and wakes the gamepad worker once, draining `events` in place so callers
    /// can reuse its backing allocation across passes.
    pub fn send_batch(&self, events: &mut Vec<Event>) {
        if events.is_empty() {
            return;
        }
        let unmapped_grips = self.unmapped_grips.load(Ordering::Acquire);
        for event in events.iter() {
            self.record_event_metadata(event, unmapped_grips);
        }
        let mut queue = self.shared.queue.lock().unwrap();
        if queue.oldest.is_none() {
            queue.oldest = Some(Instant::now());
        }
        for event in events.drain(..) {
            if !enqueue(&mut queue.events, event) && !std::mem::replace(&mut queue.full, true) {
                self.shared.warnings.lock().unwrap().event("input_gamepad_queue", "Virtual gamepad driver is not keeping up; controller input was dropped. Check the virtual gamepad driver or choose another supported profile.", butterpollo_session::session::EVENT_PERIOD);
            }
        }
        drop(queue);
        self.shared.wake();
    }
    /// Feedback and motion requests the thread has produced since the last call.
    pub fn reports(&self) -> impl Iterator<Item = PadReport> + '_ {
        if !self.shared.feedback_pending.load(Ordering::Acquire) {
            return Vec::new()
                .into_iter()
                .chain(Vec::new().into_iter().map(PadReport::Haptics))
                .chain(Vec::new().into_iter().map(PadReport::Speaker));
        }
        self.shared.feedback_pending.swap(false, Ordering::SeqCst);
        let now = Instant::now();
        let pcm: Vec<_> = self.shared.haptics.lock().unwrap().drain(now).collect();
        let reports: Vec<_> = self.reports.lock().unwrap().try_iter().collect();
        let speaker: Vec<_> = self.shared.speaker.lock().unwrap().drain(now).collect();
        reports
            .into_iter()
            .chain(pcm.into_iter().map(PadReport::Haptics))
            .chain(speaker.into_iter().map(PadReport::Speaker))
    }
    pub(super) fn set_feedback_waker(&self, waker: Arc<std::net::UdpSocket>) {
        *self.shared.feedback_waker.lock().unwrap() = Some(waker);
    }
    pub(super) fn set_guide_override(&self, pressed: bool) {
        const MAX_GUIDE_QUEUE: usize = 32;
        let mut queue = self.shared.queue.lock().unwrap();
        if queue.guide_overrides.len() >= MAX_GUIDE_QUEUE {
            queue.guide_overrides.pop_front();
        }
        queue.guide_overrides.push_back(pressed);
        drop(queue);
        self.shared.wake();
    }
    pub(super) fn release_all(&self) {
        let mut queue = self.shared.queue.lock().unwrap();
        queue.events.clear();
        queue.oldest = None;
        queue.release = true;
        queue.guide_overrides.clear();
        self.shared.release_pending.store(true, Ordering::Release);
        self.shared.haptics.lock().unwrap().retain_controllers(0);
        self.shared.speaker.lock().unwrap().retain_controllers(0);
        self.shared.audio_input.lock().unwrap().release_pcm();
        drop(queue);
        self.shared.wake();
    }
    /// Follow the client's Haptics setting: turning it off stops Steam
    /// Controller rumble and drops its pending pulses at the next poll.
    pub(super) fn set_haptics(&self, enabled: bool) {
        self.shared.haptics_on.store(enabled, Ordering::Release);
        drop(self.shared.queue.lock());
        self.shared.wake();
    }
    /// Release controls immediately while keeping the device identity for reconnect.
    pub fn audio(&self, id: u16, kind: u16, payload: &[u8]) {
        let mut queue = self.shared.audio_input.lock().unwrap();
        if !self.shared.parked.load(Ordering::Acquire) {
            queue.push(id, kind, payload, Instant::now());
            self.shared
                .audio_input_pending
                .store(true, Ordering::Release);
            drop(queue);
            self.shared.wake();
        }
    }
    pub fn controller_audio_ready(&self, id: u16) -> bool {
        id < 16
            && !self.shared.parked.load(Ordering::Acquire)
            && !self.shared.stop.load(Ordering::Acquire)
            && self.shared.audio_ready.load(Ordering::Acquire) & (1 << id) != 0
    }
    pub fn park(&self) {
        self.shared.parked.store(true, Ordering::Release);
        {
            let mut audio = self.shared.audio_input.lock().unwrap();
            audio.clear();
            self.shared
                .audio_input_pending
                .store(false, Ordering::Release);
        }
        *self.shared.feedback_waker.lock().unwrap() = None;
        self.release_all();
        self.reports.lock().unwrap().try_iter().for_each(drop);
        self.shared.feedback_pending.store(false, Ordering::Release);
    }
    pub fn activate(&self) {
        self.reports.lock().unwrap().try_iter().for_each(drop);
        self.shared.haptics.lock().unwrap().retain_controllers(0);
        self.shared.speaker.lock().unwrap().retain_controllers(0);
        self.shared.feedback_pending.store(false, Ordering::Release);
        {
            let mut audio = self.shared.audio_input.lock().unwrap();
            audio.clear();
            self.shared
                .audio_input_pending
                .store(false, Ordering::Release);
        }
        // A new client starts with haptics on, as its injector does.
        self.shared.haptics_on.store(true, Ordering::Release);
        self.shared.fresh.store(true, Ordering::Release);
        self.shared.parked.store(false, Ordering::Release);
    }
    /// Only the blocking HTTPS launch worker waits here, never the control loop.
    pub fn wait_ready(&self, mask: u16, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        let mut queue = self.shared.queue.lock().unwrap();
        while self.shared.ready.load(Ordering::Acquire) & mask != mask {
            let now = Instant::now();
            if now >= end || self.shared.stop.load(Ordering::Acquire) {
                return false;
            }
            queue = self.shared.wake.wait_timeout(queue, end - now).unwrap().0;
        }
        true
    }
    /// After [`Self::wait_ready`], how many of this launch's controllers got VHF Xbox pads.
    pub fn prepared_vhf_xbox(&self, mask: u16) -> u32 {
        let ready = self.shared.ready.load(Ordering::Acquire) & mask;
        (ready & self.shared.prepared_vhf_xbox.load(Ordering::Acquire)).count_ones()
    }
    /// How many of its pads are plugged in.
    pub fn plugged_pads(&self) -> u32 {
        self.shared.ready.load(Ordering::Acquire).count_ones()
    }
    /// Tell the thread to end, without waiting: several stopped at once
    /// unplug at once.
    pub fn request_stop(&self) {
        self.shared.stop.store(true, Ordering::Release);
        // Taking the lock orders the flag before a wait that checked it.
        drop(self.shared.queue.lock());
        self.shared.wake();
    }
    pub fn stop(&self) -> Option<JoinHandle<()>> {
        self.request_stop();
        self.thread.lock().unwrap().take()
    }
    /// Stop the thread and wait up to `timeout` for it to end, which unplugs
    /// its pads. A thread stuck in the driver is an error; once it timed out
    /// it is never waited for again: a later call fails at once while it
    /// still runs, and is Ok once it ended. Dropping it then doesn't wait.
    pub fn stop_within(&self, timeout: Duration) -> Result<()> {
        self.request_stop();
        let deadline = match self.abandoned.load(Ordering::Acquire) {
            true => Instant::now(),
            false => Instant::now() + timeout,
        };
        loop {
            // The handle stays put while it runs, so callers at the same
            // time all wait for it and all see how it ends.
            let mut slot = self.thread.lock().unwrap();
            let Some(thread) = slot.as_ref() else {
                return Ok(());
            };
            if thread.is_finished() {
                let thread = slot.take().expect("checked above");
                drop(slot);
                if thread.join().is_err() {
                    // Unwinding dropped the pads too.
                    tracing::warn!("the virtual controllers' thread panicked");
                }
                return Ok(());
            }
            if Instant::now() >= deadline {
                self.abandoned.store(true, Ordering::Release);
                anyhow::bail!(
                    "the virtual controllers did not unplug: the virtual gamepad driver isn't responding, so restart Rubylight and start again"
                );
            }
            drop(slot);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
impl Drop for GamepadThread {
    fn drop(&mut self) {
        if let Some(thread) = self.stop() {
            if self.abandoned.load(Ordering::Acquire) && !thread.is_finished() {
                tracing::warn!(
                    "the virtual controllers' thread is stuck in the driver; left running"
                );
                return;
            }
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
#[cfg_attr(target_os = "linux", path = "gamepad_thread/recovery_tests.rs")]
mod recovery_tests;
#[cfg(test)]
#[cfg_attr(target_os = "linux", path = "gamepad_thread/tests.rs")]
pub(crate) mod tests;
