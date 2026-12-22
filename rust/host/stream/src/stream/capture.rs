//! Latest-frame ownership and notifications shared by capture consumers.
use anyhow::{Result, bail};
use butterpollo_win_graphics::device_loss::DeviceLost;
use butterpollo_win_graphics::timing::{Signal, Timer};
use std::{
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Instant,
};

/// Diagnostic identities outlive replacement of the latest frame without
/// keeping the frame or its GPU resources alive. Only TRACE publications add
/// records; expired records are pruned by the next traced publication.
struct PublicationTrace<T> {
    next_id: u64,
    live: Vec<(Weak<T>, u64)>,
}
impl<T> PublicationTrace<T> {
    fn new() -> Self {
        Self {
            next_id: 0,
            live: Vec::new(),
        }
    }
    fn observe(&mut self, image: &Arc<T>) -> u64 {
        self.live.retain(|(image, _)| image.strong_count() > 0);
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.live.push((Arc::downgrade(image), self.next_id));
        self.next_id
    }
    fn id(&self, image: &Arc<T>) -> Option<u64> {
        self.live
            .iter()
            .rev()
            .find(|(recorded, _)| recorded.as_ptr() == Arc::as_ptr(image))
            .map(|(_, id)| *id)
    }
}

struct State<T> {
    image: Option<Arc<T>>,
    /// Whether `image` came from a cursor-only capture (`desktop_updated == false`).
    cursor_only: bool,
    error: Option<String>,
    captured: Option<Instant>,
    cadence: butterpollo_media_policy::capture_policy::Freshness,
    generation: u64,
    trace: PublicationTrace<T>,
    recovery: super::device_recovery::DeviceRecovery,
}
impl<T> State<T> {
    fn check(&self) -> Result<()> {
        if let Some(error) = &self.error {
            bail!("capture stopped: {error}");
        }
        if self.recovery.active() {
            self.recovery.check(Instant::now())?;
        }
        Ok(())
    }
}
/// Each stream acknowledges a reset only after releasing its encoder, images
/// and filters. Dropping the subscription removes a departing stream's lease.
pub(super) struct Consumer {
    signal: Signal,
    released: AtomicU64,
    session: Weak<crate::state::Session>,
    recovery_pending: AtomicBool,
}
impl Consumer {
    pub(super) fn wake_on_recovery<P, A>(
        self: &Arc<Self>,
        session: &butterpollo_session::session::Session<P, A>,
    ) {
        let wake = Arc::downgrade(self);
        let menu = wake.clone();
        *session.recovery_wake.lock().unwrap() = Some(Box::new(move || {
            if let Some(wake) = wake.upgrade() {
                wake.recovery_pending.store(true, Ordering::Release);
                let _ = wake.set();
            }
        }));
        // A couch menu change re-encodes a still picture the same way.
        session.couch_menu.set_wake(move || {
            if let Some(wake) = menu.upgrade() {
                wake.recovery_pending.store(true, Ordering::Release);
                let _ = wake.set();
            }
        });
    }
    fn prepare_wait(&self) -> Result<bool> {
        self.signal.reset()?;
        // A recovery request before the reset must still bypass the wait.
        Ok(!self.recovery_pending.swap(false, Ordering::AcqRel))
    }
}
impl std::ops::Deref for Consumer {
    type Target = Signal;
    fn deref(&self) -> &Signal {
        &self.signal
    }
}
/// The pacing fields the encode thread reads each frame, copied under one
/// lock: the source's frame and picture rates, when its latest picture was
/// first captured, and whether that capture only extends the focus window's
/// picture.
pub(super) struct PacingSnapshot {
    /// When the source's latest picture was first captured, and the picture
    /// interval nearly all recent pictures arrived within
    /// (`Freshness::picture_start`, `Freshness::late_picture_interval`).
    pub(super) picture_start: Option<Instant>,
    pub(super) late_picture_interval: Option<std::time::Duration>,
    /// Whether the latest capture only extends the focus window's picture
    /// (`Freshness::extends_picture`), read without the image identity
    /// check `extends_capture` adds.
    pub(super) extends_picture: bool,
    /// The source's recent interval between pictures, counting captures less
    /// than 2 ms apart as one picture.
    pub(super) picture_interval: Option<std::time::Duration>,
    /// The mean interval between the source's recent pictures, which a source
    /// alternating between two picture cadences hides from their median.
    pub(super) picture_mean: Option<std::time::Duration>,
    /// The source's mean frame interval: its rate, which a source alternating
    /// between two cadences hides from the median. By its pictures, or by its
    /// captures where they come too fast to tell pictures apart.
    pub(super) source_rate: Option<std::time::Duration>,
    /// The source's mean frame interval over about a second
    /// (`Freshness::sustained_interval`).
    pub(super) sustained_rate: Option<std::time::Duration>,
    /// The source's recent frame interval, as observed by the capture worker.
    pub(super) source_interval: Option<std::time::Duration>,
}
pub(super) struct Latest<T> {
    state: Mutex<State<T>>,
    changed: Mutex<Vec<Weak<Consumer>>>,
    origin: Instant,
    trace_source_id: u64,
    recovering: AtomicBool,
    /// Running counts of publications and of the source pictures among them
    /// (see `Freshness::new_source_picture`), for the pipeline frame rates.
    captures: AtomicU64,
    pictures: AtomicU64,
    #[cfg(test)]
    notifications: AtomicU64,
}
impl<T> Latest<T> {
    pub(super) fn new() -> Self {
        static NEXT_SOURCE_ID: AtomicU64 = AtomicU64::new(1);
        Self {
            state: Mutex::new(State {
                image: None,
                cursor_only: false,
                error: None,
                captured: None,
                cadence: Default::default(),
                generation: 0,
                trace: PublicationTrace::new(),
                recovery: Default::default(),
            }),
            changed: Mutex::new(Vec::new()),
            origin: Instant::now(),
            trace_source_id: NEXT_SOURCE_ID.fetch_add(1, Ordering::Relaxed),
            recovering: AtomicBool::new(false),
            captures: AtomicU64::new(0),
            pictures: AtomicU64::new(0),
            #[cfg(test)]
            notifications: AtomicU64::new(0),
        }
    }
    /// This slot's identity and its running picture and capture counts, for
    /// `pipeline_rates::Follow`.
    pub(super) fn frame_counts(&self) -> (usize, u64, u64) {
        (
            self.trace_source_id as usize,
            self.pictures.load(Ordering::Relaxed),
            self.captures.load(Ordering::Relaxed),
        )
    }
    pub(super) fn subscribe(&self, session: Weak<crate::state::Session>) -> Result<Arc<Consumer>> {
        let state = self.state.lock().unwrap();
        let signal = Arc::new(Consumer {
            signal: Signal::new()?,
            // A new subscriber owns nothing from an earlier generation.
            released: AtomicU64::new(state.generation),
            session,
            recovery_pending: AtomicBool::new(false),
        });
        let mut waiters = self.changed.lock().unwrap();
        waiters.retain(|waiter| waiter.strong_count() > 0);
        waiters.push(Arc::downgrade(&signal));
        Ok(signal)
    }
    fn notify(&self) -> Result<()> {
        #[cfg(test)]
        self.notifications.fetch_add(1, Ordering::Relaxed);
        let mut waiters = self.changed.lock().unwrap();
        waiters.retain(|waiter| waiter.strong_count() > 0);
        for waiter in waiters.iter().filter_map(Weak::upgrade) {
            waiter.set()?;
        }
        Ok(())
    }
    pub(super) fn begin_recovery(&self) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        state.check()?;
        state.generation = state.generation.wrapping_add(1);
        let image = state.image.take();
        state.cursor_only = false;
        state.captured = None;
        state.cadence = Default::default();
        let result = self.notify();
        // GPU resource release can wait inside the driver. Consumers must be
        // able to observe the reset and release their own resources meanwhile.
        drop(state);
        drop(image);
        result
    }
    pub(super) fn device_lost(
        self: &Arc<Self>,
        loss: DeviceLost,
        warnings: &Arc<butterpollo_session::session::Warnings>,
        now: Instant,
    ) -> Result<()>
    where
        T: Send + Sync + 'static,
    {
        let mut state = self.state.lock().unwrap();
        state.check()?;
        if state.recovery.lost(loss, now) {
            warnings.set("gpu_recovery", format!("{loss}. Rebuilding capture and encoder; the picture may freeze for up to 30 seconds. If the adapter remains unavailable (Code 31), reboot Windows before reconnecting."));
            // Vendor teardown can block inside a DLL. End the clients independently
            // of that worker; Windows cannot safely cancel an in-process driver call.
            let latest = Arc::downgrade(self);
            let warnings = warnings.clone();
            let started = state.recovery.started();
            std::thread::Builder::new()
                .name("gpu-recovery".into())
                .spawn(move || {
                    loop {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                        let Some(latest) = latest.upgrade() else {
                            break;
                        };
                        let state = latest.state.lock().unwrap();
                        if state.recovery.started() != started || state.error.is_some() {
                            break;
                        }
                        let result = state.recovery.check(Instant::now());
                        drop(state);
                        if let Err(error) = result {
                            warnings.set("gpu_recovery", format!("{error:#}"));
                            let _ = latest.fail(format!("{error:#}"));
                            break;
                        }
                    }
                })?;
        }
        self.recovering.store(true, Ordering::Release);
        let image = state.image.take();
        state.cursor_only = false;
        let result = self.notify();
        drop(state);
        drop(image);
        result
    }
    pub(super) fn take_device_restart(&self) -> Result<bool> {
        let mut state = self.state.lock().unwrap();
        state.check()?;
        Ok(std::mem::take(&mut state.recovery.restart))
    }
    pub(super) fn device_recovered(&self, warnings: &butterpollo_session::session::Warnings) {
        if !self.recovering.load(Ordering::Acquire) {
            return;
        }
        let mut state = self.state.lock().unwrap();
        if state.error.is_none()
            && state.recovery.check(Instant::now()).is_ok()
            && state.recovery.recovered()
        {
            self.recovering.store(false, Ordering::Release);
            warnings.clear("gpu_recovery");
            warnings.event("gpu_reset", "The graphics device was reset; capture and encoding have resumed with a keyframe. Check the graphics driver if this repeats.", butterpollo_session::session::EVENT_PERIOD);
            tracing::info!("GPU recovery completed; encoded output resumed");
        }
    }
    fn needs_release_locked(state: &State<T>, consumer: &Consumer) -> bool {
        state.image.is_none() && consumer.released.load(Ordering::Acquire) != state.generation
    }
    /// Call only after releasing every resource belonging to this capture.
    #[cfg(test)]
    pub(super) fn needs_release(&self, consumer: &Consumer) -> bool {
        let state = self.state.lock().unwrap();
        Self::needs_release_locked(&state, consumer)
    }
    /// Checks recovery/error state and whether `consumer` must release this capture's
    /// generation under one acquisition of the state lock. The error check runs first,
    /// exactly as separate `check()` and `needs_release()` calls did.
    pub(super) fn check_and_release_needed(&self, consumer: &Consumer) -> Result<bool> {
        let state = self.state.lock().unwrap();
        state.check()?;
        Ok(Self::needs_release_locked(&state, consumer))
    }
    pub(super) fn release_generation(&self, consumer: &Consumer) {
        let state = self.state.lock().unwrap();
        consumer.released.store(state.generation, Ordering::Release);
    }
    pub(super) fn consumers_released(&self) -> bool {
        let state = self.state.lock().unwrap();
        self.changed
            .lock()
            .unwrap()
            .iter()
            .filter_map(Weak::upgrade)
            .all(|consumer| consumer.released.load(Ordering::Acquire) == state.generation)
    }
    #[cfg(test)]
    pub(super) fn publish_captured(&self, image: Arc<T>, captured: Instant) -> Result<()> {
        self.publish_focus(image, captured, None)
    }
    #[cfg(test)]
    pub(super) fn publish_focus(
        &self,
        image: Arc<T>,
        captured: Instant,
        focus: Option<bool>,
    ) -> Result<()> {
        self.publish(image, captured, focus, true).map(|_| ())
    }
    /// Publish a capture and whether it changed the focus window, also telling cadence tracking whether
    /// the captured desktop pixels updated (`desktop_updated == false` for DDX
    /// pointer-only updates).
    pub(super) fn publish_capture(
        &self,
        image: Arc<T>,
        captured: Instant,
        focus: Option<bool>,
        desktop_updated: bool,
    ) -> Result<()> {
        self.publish(image, captured, focus, desktop_updated)
            .map(|_| ())
    }
    fn publish(
        &self,
        image: Arc<T>,
        captured: Instant,
        focus: Option<bool>,
        desktop_updated: bool,
    ) -> Result<bool> {
        let now = Instant::now();
        let nanos =
            |duration: std::time::Duration| duration.as_nanos().min(u128::from(u64::MAX)) as u64;
        let mut state = self.state.lock().unwrap();
        state.check()?;
        if state.recovery.restart {
            return Ok(false);
        }
        state.recovery.captured = true;
        let (captured_ns, delay_ns) = (
            nanos(captured.saturating_duration_since(self.origin)),
            nanos(now.saturating_duration_since(captured)),
        );
        state
            .cadence
            .observe_capture(captured_ns, delay_ns, focus, desktop_updated);
        self.captures.fetch_add(1, Ordering::Relaxed);
        if state.cadence.new_source_picture() {
            self.pictures.fetch_add(1, Ordering::Relaxed);
        }
        if tracing::enabled!(target: "pacing", tracing::Level::TRACE) {
            let capture_id = state.trace.observe(&image);
            tracing::trace!(
                target: "pacing",
                capture_id,
                generation = state.generation,
                captured_ns,
                published_ns = nanos(now.saturating_duration_since(self.origin)),
                age_ns = delay_ns,
                source_id = self.trace_source_id,
                // Whether the capture changed the foreground window, and
                // whether it only extends that window's picture
                // (`Freshness::observe_focus`).
                focus = focus.map_or("unknown", |changed| if changed { "focus" } else { "other" }),
                extends = state.cadence.extends_picture(),
                "publish"
            );
        }
        state.captured = Some(captured);
        let cursor_only = !desktop_updated;
        // A newer cursor-only update replacing an already-pending, unclaimed
        // cursor-only slot refreshes that snapshot without another wakeup: the
        // pending slot's own publication already signalled every waiting
        // consumer, and a consumer that claimed it holds an `Arc` (strong count
        // > 1) so its replacement notifies again. The newest snapshot is still
        // installed and counted here (including position, visibility, shape and
        // separation transitions); only the redundant wakeup is coalesced, and
        // recovery/error paths never take this branch.
        let coalesced = cursor_only
            && state.cursor_only
            && state
                .image
                .as_ref()
                .is_some_and(|previous| Arc::strong_count(previous) == 1);
        state.cursor_only = cursor_only;
        let previous = state.image.replace(image);
        drop(state);
        if coalesced {
            drop(previous);
            return Ok(true);
        }
        // Releasing an old GPU image can block inside the driver. Wake consumers of the
        // new image first, while both images still have their own resource ownership.
        let notified = self.notify();
        drop(previous);
        notified?;
        Ok(true)
    }
    /// Match a claimed frame and the latest publication in one diagnostic snapshot.
    /// Do not clone images here: a diagnostic clone could become the last GPU owner
    /// and delay admission while releasing it. Untraced frames have identity zero.
    pub(super) fn trace_selection(&self, image: &Arc<T>) -> (u64, bool, u64) {
        let state = self.state.lock().unwrap();
        let selected = state.trace.id(image).unwrap_or(0);
        let current = state.image.as_ref();
        (
            selected,
            current.is_some_and(|current| Arc::ptr_eq(current, image)),
            current
                .and_then(|current| state.trace.id(current))
                .unwrap_or(0),
        )
    }
    pub(super) fn trace_source_id(&self) -> u64 {
        self.trace_source_id
    }
    fn snapshot_locked(state: &State<T>, origin: Instant) -> PacingSnapshot {
        PacingSnapshot {
            picture_start: state
                .cadence
                .picture_start()
                .map(|nanos| origin + std::time::Duration::from_nanos(nanos)),
            late_picture_interval: state
                .cadence
                .late_picture_interval()
                .map(std::time::Duration::from_nanos),
            extends_picture: state.cadence.extends_picture(),
            picture_interval: state
                .cadence
                .picture_interval()
                .map(std::time::Duration::from_nanos),
            picture_mean: state
                .cadence
                .picture_mean_interval()
                .map(std::time::Duration::from_nanos),
            source_rate: state
                .cadence
                .recent_interval()
                .or(state.cadence.mean_interval())
                .map(std::time::Duration::from_nanos),
            sustained_rate: state
                .cadence
                .sustained_interval()
                .map(std::time::Duration::from_nanos),
            source_interval: state
                .cadence
                .median_interval()
                .map(std::time::Duration::from_nanos),
        }
    }
    /// Whether `image` only extends the focus window's picture
    /// (`Freshness::extends_picture`), read with the capture it belongs to:
    /// `None` once a later capture replaced it.
    #[cfg(test)]
    pub(super) fn extends_capture(&self, image: &Arc<T>) -> Option<bool> {
        let state = self.state.lock().unwrap();
        state
            .image
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, image))
            .then(|| state.cadence.extends_picture())
    }
    /// Reads both [`Self::extends_capture`] for `image` and the cadence
    /// [`PacingSnapshot`] under a single lock acquisition on the video loop.
    #[cfg(test)]
    pub(super) fn pacing_snapshot_for(&self, image: &Arc<T>) -> (Option<bool>, PacingSnapshot) {
        let state = self.state.lock().unwrap();
        let extends = state
            .image
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, image))
            .then(|| state.cadence.extends_picture());
        let snapshot = Self::snapshot_locked(&state, self.origin);
        (extends, snapshot)
    }
    /// Reads the current capture and its matching cadence [`PacingSnapshot`]
    /// under a single lock acquisition so a publication between reading the
    /// image and reading its snapshot can never pair an older image with a
    /// newer capture's metadata.
    pub(super) fn current_with_pacing(&self) -> Result<Option<(Arc<T>, PacingSnapshot)>> {
        let state = self.state.lock().unwrap();
        state.check()?;
        Ok(state
            .image
            .clone()
            .map(|image| (image, Self::snapshot_locked(&state, self.origin))))
    }
    /// The pacing fields the encode thread reads each frame, in one read of
    /// the state: taking them through separate locks let a publication land
    /// between two of them, and each lock was work on the encode thread's
    /// every frame.
    #[cfg(test)]
    pub(super) fn pacing_snapshot(&self) -> PacingSnapshot {
        let state = self.state.lock().unwrap();
        Self::snapshot_locked(&state, self.origin)
    }
    pub(super) fn fail(&self, error: String) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        for consumer in self
            .changed
            .lock()
            .unwrap()
            .iter()
            .filter_map(Weak::upgrade)
        {
            if let Some(session) = consumer.session.upgrade() {
                session
                    .launch
                    .warnings
                    .set("stream_failure", format!("Stream ended: {error}"));
                session.fail(format!("the capture failed: {error}"));
            }
        }
        let image = state.image.take();
        state.cursor_only = false;
        state.error = Some(error);
        let result = self.notify();
        drop(state);
        drop(image);
        result
    }
    pub(super) fn current(&self) -> Result<Option<Arc<T>>> {
        let state = self.state.lock().unwrap();
        state.check()?;
        Ok(state.image.clone())
    }
    pub(super) fn check(&self) -> Result<()> {
        self.state.lock().unwrap().check()
    }
    fn wait_if(
        &self,
        timer: &Timer,
        wake: &Consumer,
        deadline: Instant,
        precise: bool,
        extra: Option<&Signal>,
        predicate: impl FnOnce(&State<T>) -> bool,
    ) -> Result<()> {
        let state = self.state.lock().unwrap();
        state.check()?;
        if predicate(&state) && wake.prepare_wait()? {
            drop(state);
            if precise {
                timer.until_or_signal_precise(deadline, wake)?;
            } else {
                timer.until_or_signals(deadline, wake, extra)?;
            }
        }
        Ok(())
    }
    pub(super) fn wait_for_frame(
        &self,
        timer: &Timer,
        wake: &Consumer,
        deadline: Instant,
    ) -> Result<Option<Arc<T>>> {
        self.wait_for_frame_or(timer, wake, deadline, None)
    }
    /// As [`Self::wait_for_frame`], with an extra signal (such as the encoder's
    /// output event) also ending the wait: the caller can collect finished
    /// encoder output and re-wait instead of holding it until the next frame.
    pub(super) fn wait_for_frame_or(
        &self,
        timer: &Timer,
        wake: &Consumer,
        deadline: Instant,
        extra: Option<&Signal>,
    ) -> Result<Option<Arc<T>>> {
        self.wait_if(timer, wake, deadline, false, extra, |state| {
            // A reset must release the encoder immediately, not wait another
            // frame period while the capture worker waits for its release.
            state.image.is_none() && wake.released.load(Ordering::Acquire) == state.generation
        })?;
        self.current()
    }
    /// Wait while `image` is still the newest picture; `extra`, such as the
    /// encoder's output event, also ends the wait.
    pub(super) fn wait_if_current_or(
        &self,
        timer: &Timer,
        wake: &Consumer,
        image: &Arc<T>,
        deadline: Instant,
        extra: Option<&Signal>,
    ) -> Result<()> {
        self.wait_if(timer, wake, deadline, false, extra, |state| {
            state
                .image
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, image))
        })
    }
    /// Wait for a frame claim with a high-resolution timer, remaining
    /// interruptible by capture and recovery for the entire wait.
    pub(super) fn wait_if_current_precise(
        &self,
        timer: &Timer,
        wake: &Consumer,
        image: &Arc<T>,
        deadline: Instant,
    ) -> Result<()> {
        self.wait_if(timer, wake, deadline, true, None, |state| {
            state
                .image
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, image))
        })
    }
}

#[cfg(test)]
mod cursor_state_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn combined_check_and_release_needed_matches_separate_checks_and_keeps_errors_first()
    -> Result<()> {
        let latest = Latest::<u8>::new();
        let consumer = latest.subscribe(Weak::new())?;
        latest.publish_captured(Arc::new(1), Instant::now())?;
        assert!(!latest.check_and_release_needed(&consumer)?);
        assert!(!latest.needs_release(&consumer));

        latest.begin_recovery()?;
        assert!(latest.check_and_release_needed(&consumer)?);
        assert!(latest.needs_release(&consumer));
        latest.release_generation(&consumer);
        assert!(!latest.check_and_release_needed(&consumer)?);
        assert!(!latest.needs_release(&consumer));
        assert!(latest.consumers_released());

        // An error still fails the combined check before a pending release would be reported,
        // exactly like `check()?` followed by `needs_release()`.
        latest.begin_recovery()?;
        assert!(latest.check_and_release_needed(&consumer)?);
        latest.fail("capture stopped".into())?;
        let error = latest
            .check_and_release_needed(&consumer)
            .expect_err("combined check must surface the capture error");
        assert!(error.to_string().contains("capture stopped"));
        Ok(())
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct CursorImage {
        position: [i32; 2],
        visible: bool,
        shape: u32,
    }

    #[test]
    fn coalesced_pending_cursor_refresh_preserves_newest_position_visibility_shape_and_wakeup()
    -> Result<()> {
        let latest = Latest::new();
        let consumer = latest.subscribe(Weak::new())?;
        latest.publish_capture(
            Arc::new(CursorImage {
                position: [0, 0],
                visible: true,
                shape: 0,
            }),
            Instant::now(),
            None,
            true,
        )?;
        let desktop_notifications = latest.notifications.load(Ordering::Relaxed);
        assert_eq!(desktop_notifications, 1);

        // The first cursor-only update replaces desktop pixels and notifies.
        latest.publish_capture(
            Arc::new(CursorImage {
                position: [10, 20],
                visible: true,
                shape: 1,
            }),
            Instant::now(),
            None,
            false,
        )?;
        let pending_notifications = latest.notifications.load(Ordering::Relaxed);
        assert_eq!(pending_notifications, desktop_notifications + 1);

        // A burst of cursor-only updates overwrites the unclaimed pending slot. Each newest
        // snapshot (position, visibility, shape) is installed without another wakeup.
        latest.publish_capture(
            Arc::new(CursorImage {
                position: [30, 40],
                visible: true,
                shape: 2,
            }),
            Instant::now(),
            None,
            false,
        )?;
        latest.publish_capture(
            Arc::new(CursorImage {
                position: [30, 40],
                visible: false,
                shape: 2,
            }),
            Instant::now(),
            None,
            false,
        )?;
        latest.publish_capture(
            Arc::new(CursorImage {
                position: [50, 60],
                visible: true,
                shape: 3,
            }),
            Instant::now(),
            None,
            false,
        )?;
        assert_eq!(
            latest.notifications.load(Ordering::Relaxed),
            pending_notifications,
            "coalesced pending cursor refreshes must not notify again"
        );
        let newest = latest.current()?.expect("newest cursor image");
        assert_eq!(
            *newest,
            CursorImage {
                position: [50, 60],
                visible: true,
                shape: 3,
            }
        );
        let (_, _, captures) = latest.frame_counts();
        assert_eq!(captures, 5, "every publication still counts as a capture");

        // The wakeup from the first pending update remains set, so the consumer wakes and reads
        // the newest snapshot rather than being stranded.
        let timer = Timer::new()?;
        assert!(timer.until_or_signal(Instant::now() + Duration::from_millis(50), &consumer)?);
        Ok(())
    }

    #[test]
    fn pending_cursor_coalescing_stops_for_claimed_slots_and_desktop_or_recovery_transitions()
    -> Result<()> {
        let latest = Latest::new();
        let _consumer = latest.subscribe(Weak::new())?;
        let notified = || latest.notifications.load(Ordering::Relaxed);
        let cursor = |position: [i32; 2], visible: bool, shape: u32| {
            Arc::new(CursorImage {
                position,
                visible,
                shape,
            })
        };

        latest.publish_capture(cursor([0, 0], true, 0), Instant::now(), None, true)?;
        let baseline = notified();
        latest.publish_capture(cursor([1, 1], true, 1), Instant::now(), None, false)?;
        assert_eq!(notified(), baseline + 1);

        // A claimed pending image still has an owner, so replacing it must notify.
        let claimed = latest.current()?.expect("claimed cursor image");
        latest.publish_capture(cursor([2, 2], true, 1), Instant::now(), None, false)?;
        assert_eq!(notified(), baseline + 2);
        drop(claimed);

        // The newest pending cursor-only image is unclaimed again and coalesces.
        latest.publish_capture(cursor([3, 3], true, 2), Instant::now(), None, false)?;
        assert_eq!(notified(), baseline + 2);

        // Real desktop pixels update and clear the cursor-only pending state.
        latest.publish_capture(cursor([3, 3], true, 2), Instant::now(), None, true)?;
        assert_eq!(notified(), baseline + 3);
        latest.publish_capture(cursor([4, 4], true, 3), Instant::now(), None, false)?;
        assert_eq!(notified(), baseline + 4);

        // Recovery always notifies and clears the pending state; the first cursor-only update
        // after recovery notifies, then unclaimed cursor-only refreshes coalesce again.
        latest.begin_recovery()?;
        assert_eq!(notified(), baseline + 5);
        latest.publish_capture(cursor([5, 5], true, 4), Instant::now(), None, false)?;
        assert_eq!(notified(), baseline + 6);
        latest.publish_capture(cursor([6, 6], true, 5), Instant::now(), None, false)?;
        assert_eq!(notified(), baseline + 6);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
