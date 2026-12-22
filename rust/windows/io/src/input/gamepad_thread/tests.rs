//! Unit tests and gated fake pads harness for [`GamepadThread`].

use super::*;

#[cfg_attr(target_os = "linux", path = "tests/async_attach_tests.rs")]
mod async_attach_tests;
#[cfg_attr(target_os = "linux", path = "tests/audio_lifecycle.rs")]
mod audio_lifecycle;
#[cfg_attr(target_os = "linux", path = "tests/refusal_tests.rs")]
mod refusal_tests;

#[test]
fn drained_batches_reuse_both_buffers_and_discard_interrupted_input() {
    let mut queue = Queue::default();
    let mut batch = VecDeque::new();
    let mut guides = VecDeque::new();
    // The producer may fill the other buffer while a batch is in the driver.
    for round in 0..8 {
        let expected = [state(0, 1, 1, round), state(0, 1, 0, round)];
        queue.events.extend(expected.clone());
        queue.release = round == 3;
        queue.full = true;
        let (release, policy) = queue.take_into(&mut batch, &mut guides);
        assert_eq!(release, round == 3);
        assert!(policy.is_none());
        assert!(guides.is_empty());
        assert!(!queue.full);
        assert!(!queue.release);
        assert_eq!(batch.iter().cloned().collect::<Vec<_>>(), expected);
        if round > 0 {
            assert!(
                queue.events.capacity() >= 2,
                "producer lost its spare buffer"
            );
        }
        // An interrupt drops the rest of the batch, as a release request does.
        let capacity = batch.capacity();
        let mut drained = batch.drain(..);
        assert_eq!(drained.next(), Some(expected[0].clone()));
        drop(drained);
        assert!(batch.is_empty());
        assert_eq!(batch.capacity(), capacity);
    }
}

fn state(id: u16, active: u16, buttons: u32, stick: i16) -> Event {
    Event::Controller {
        id,
        active,
        buttons,
        left_trigger: 0,
        right_trigger: 0,
        sticks: [stick, 0, 0, 0],
    }
}
fn motion(id: u8, kind: u8, x: f32) -> Event {
    Event::Motion {
        id,
        kind,
        xyz: [x, 0., 0.],
    }
}

/// Holds every driver call until the test opens it.
#[derive(Default)]
pub(crate) struct Gate {
    open: Mutex<bool>,
    opened: Condvar,
    blocked: AtomicBool,
    /// Calls that reached the driver.
    entered: std::sync::atomic::AtomicUsize,
}
impl Gate {
    fn pass(&self) {
        self.entered.fetch_add(1, Ordering::SeqCst);
        let mut open = self.open.lock().unwrap();
        while !*open {
            self.blocked.store(true, Ordering::SeqCst);
            open = self.opened.wait(open).unwrap();
        }
        self.blocked.store(false, Ordering::SeqCst);
    }
    pub(crate) fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.opened.notify_all();
    }
    fn close(&self) {
        *self.open.lock().unwrap() = false;
    }
    pub(crate) fn wait_until(&self, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "the gamepad thread stopped");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    pub(crate) fn wait_entered(&self, calls: usize) {
        self.wait_until(|| self.entered.load(Ordering::SeqCst) >= calls);
    }
}

/// A driver whose calls wait at a gate, recording what reached it.
struct Fake {
    gate: Arc<Gate>,
    log: Arc<Mutex<Vec<String>>>,
    plugged: bool,
    feedback: Vec<(u16, u16, Vec<u8>)>,
}
impl Pads for Fake {
    fn apply(&mut self, event: &Event) -> Result<()> {
        self.gate.pass();
        self.plugged = true;
        self.log.lock().unwrap().push(format!("{event:?}"));
        Ok(())
    }
    fn refresh(&mut self) -> Result<()> {
        Ok(())
    }
    fn feedback(&mut self) -> Vec<(u16, u16, Vec<u8>)> {
        self.gate.pass();
        std::mem::take(&mut self.feedback)
    }
    fn audio(&mut self, id: u16, kind: u16, payload: &[u8]) {
        self.log
            .lock()
            .unwrap()
            .push(format!("audio {id} {kind:#06x} {payload:?}"));
    }
    fn motion_supported(&self, _: u16) -> bool {
        true
    }
    fn plugged(&self) -> bool {
        self.plugged
    }
    fn release_all(&mut self) -> Result<()> {
        self.gate.pass();
        self.log.lock().unwrap().push("released".into());
        Ok(())
    }
}
impl Drop for Fake {
    fn drop(&mut self) {
        self.log.lock().unwrap().push("unplugged".into());
    }
}
/// Pads whose driver calls wait at the gate, which starts closed.
pub(crate) fn fake() -> (GamepadThread, Arc<Gate>, Arc<Mutex<Vec<String>>>) {
    let gate = Arc::new(Gate::default());
    let log = Arc::new(Mutex::new(Vec::new()));
    let pads = GamepadThread::spawn_reported(
        {
            let (gate, log) = (gate.clone(), log.clone());
            move || {
                Ok(Fake {
                    gate: gate.clone(),
                    log: log.clone(),
                    plugged: false,
                    feedback: vec![(0, 1, vec![1, 2, 3, 4, 0, 0, 0, 0])],
                })
            }
        },
        Default::default(),
    )
    .unwrap();
    (pads, gate, log)
}
fn logged(events: &[Event]) -> Vec<String> {
    events.iter().map(|event| format!("{event:?}")).collect()
}

fn audio_count(log: &Mutex<Vec<String>>) -> usize {
    log.lock()
        .unwrap()
        .iter()
        .filter(|entry| entry.starts_with("audio "))
        .count()
}

/// A virtual Steam Controller: the reports the test queues are what Steam
/// wrote to it since the last poll.
struct SteamFake {
    reports: Arc<Mutex<Vec<SteamHaptic>>>,
    plugged: bool,
}
impl Pads for SteamFake {
    fn apply(&mut self, _: &Event) -> Result<()> {
        self.plugged = true;
        Ok(())
    }
    fn refresh(&mut self) -> Result<()> {
        Ok(())
    }
    fn feedback(&mut self) -> Vec<(u16, u16, Vec<u8>)> {
        vec![]
    }
    fn steam_haptics(&mut self) -> Vec<SteamHaptic> {
        std::mem::take(&mut self.reports.lock().unwrap())
    }
    /// Controller 0's pad, once plugged, is the Steam Controller.
    fn steam_pads(&self) -> u16 {
        u16::from(self.plugged)
    }
    fn motion_supported(&self, _: u16) -> bool {
        false
    }
    fn plugged(&self) -> bool {
        self.plugged
    }
    fn release_all(&mut self) -> Result<()> {
        Ok(())
    }
}
fn steam_fake() -> (GamepadThread, Arc<Mutex<Vec<SteamHaptic>>>) {
    let reports = Arc::new(Mutex::new(Vec::new()));
    let pads = GamepadThread::spawn_reported(
        {
            let reports = reports.clone();
            move || {
                Ok(SteamFake {
                    reports: reports.clone(),
                    plugged: false,
                })
            }
        },
        Default::default(),
    )
    .unwrap();
    (pads, reports)
}
/// Steam's 0x82 tone on both pads at full gain, held 10 s unless stopped.
fn steam_tone(reports: &Mutex<Vec<SteamHaptic>>) {
    let tone = SteamHaptic::new(0, &[0x82, 2, 3, 0]).unwrap();
    reports.lock().unwrap().push(tone);
}
const ON: [u8; 4] = [0xff; 4];
const OFF: [u8; 4] = [0; 4];
/// Controller 0's rumble reports, collected until `last` comes or a
/// second passes.
fn rumbles_until(pads: &GamepadThread, last: Option<[u8; 4]>) -> Vec<Vec<u8>> {
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut rumbles = Vec::new();
    while Instant::now() < deadline {
        for report in pads.reports() {
            if let PadReport::Feedback {
                id: 0,
                kind: RUMBLE_DATA,
                data,
            } = report
            {
                rumbles.push(data);
            }
        }
        if last.is_some_and(|last| rumbles.last().is_some_and(|data| *data == last)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    rumbles
}
/// No rumble for 100 ms, a dozen feedback polls.
fn quiet(pads: &GamepadThread) -> bool {
    let deadline = Instant::now() + Duration::from_millis(100);
    while Instant::now() < deadline {
        if pads.reports().any(|report| {
            matches!(
                report,
                PadReport::Feedback {
                    kind: RUMBLE_DATA,
                    ..
                }
            )
        }) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    true
}

#[test]
fn steam_rumble_stops_when_its_controller_leaves() {
    let (pads, reports) = steam_fake();
    pads.send(state(0, 1, 0, 0));
    steam_tone(&reports);
    assert_eq!(rumbles_until(&pads, Some(ON)), [ON]);
    pads.send(state(0, 0, 0, 0));
    assert_eq!(rumbles_until(&pads, Some(OFF)), [OFF]);
    // Its held tone does not come back.
    assert!(quiet(&pads));
}

#[test]
fn steam_rumble_follows_the_clients_haptics_setting() {
    let (pads, reports) = steam_fake();
    let mut injector = super::super::Injector::new(r"\\.\DISPLAY99", "vhf").unwrap();
    let pads = Arc::new(pads);
    injector.gamepads = Some(pads.clone());
    pads.send(state(0, 1, 0, 0));
    steam_tone(&reports);
    assert_eq!(rumbles_until(&pads, Some(ON)), [ON]);
    injector.apply(&Event::Haptics(false)).unwrap();
    assert_eq!(rumbles_until(&pads, Some(OFF)), [OFF]);
    // Reports while haptics are off are dropped, not held for later.
    steam_tone(&reports);
    assert!(quiet(&pads));
    injector.apply(&Event::Haptics(true)).unwrap();
    assert!(quiet(&pads));
    steam_tone(&reports);
    assert_eq!(rumbles_until(&pads, Some(ON)), [ON]);
}

#[test]
fn steam_rumble_does_not_outlive_a_parked_session() {
    let (pads, reports) = steam_fake();
    pads.send(state(0, 1, 0, 0));
    steam_tone(&reports);
    assert_eq!(rumbles_until(&pads, Some(ON)), [ON]);
    // The session ends with the motors running. Its reconnect starts
    // from stopped motors, so the same tone reaches the new client.
    pads.park();
    // The thread takes the release before it polls again.
    Gate::default().wait_until(|| !pads.shared.queue.lock().unwrap().release);
    pads.activate();
    pads.send(state(0, 1, 0, 0));
    steam_tone(&reports);
    let rumbles = rumbles_until(&pads, Some(ON));
    assert_eq!(rumbles.last(), Some(&ON.to_vec()), "{rumbles:?}");
}

#[test]
fn gamepad_timings_cover_one_window_then_start_again() {
    let mut stats = Stats::default();
    let start = Instant::now();
    for micros in 1..=100 {
        stats.batch(start, micros, start + Duration::from_micros(micros as u64));
    }
    stats.poll(3, start);
    stats.poll(1, start);
    assert!(stats.take_due(start + Duration::from_secs(4)).is_none());
    let window = stats
        .take_due(start + STATS_EVERY + Duration::from_millis(1))
        .unwrap();
    assert_eq!(window.waits.len(), 100);
    assert_eq!(window.waits[49], Duration::from_micros(50));
    assert_eq!(window.depth_max, 100);
    assert_eq!(
        (window.polls, window.drained, window.drained_max),
        (2, 4, 3)
    );
    // The next window starts with the next record, not the last one.
    assert!(stats.since.is_none() && stats.waits.is_empty());
    assert!(stats.take_due(start + STATS_EVERY * 3).is_none());
}

#[test]
fn idle_gamepad_timings_log_at_debug_only() {
    use std::io::Write;
    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);
    impl Write for Buf {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let capture = |level: tracing::Level, stats: Stats| -> String {
        let buf = Buf::default();
        let writer = buf.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(level)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, || stats.log());
        String::from_utf8(buf.0.lock().unwrap().clone()).unwrap()
    };

    let start = Instant::now();
    let mut idle = Stats::default();
    idle.poll(0, start);
    assert!(!idle.has_activity());
    assert!(capture(tracing::Level::INFO, idle).is_empty());

    let mut idle_debug = Stats::default();
    idle_debug.poll(0, start);
    let logged = capture(tracing::Level::DEBUG, idle_debug);
    assert!(logged.contains("gamepad timings") && logged.contains("feedback_polls=1"));

    let mut batch_active = Stats::default();
    batch_active.batch(start, 1, start + Duration::from_micros(10));
    assert!(batch_active.has_activity());
    let logged = capture(tracing::Level::INFO, batch_active);
    assert!(logged.contains("gamepad timings") && logged.contains("batches=1"));

    let mut feedback_active = Stats::default();
    feedback_active.poll(2, start);
    assert!(feedback_active.has_activity());
    let logged = capture(tracing::Level::INFO, feedback_active);
    assert!(logged.contains("gamepad timings") && logged.contains("feedback_drained=2"));
}

#[test]
fn a_batchs_wait_counts_from_its_oldest_event() {
    let (pads, gate, _log) = fake();
    // The first state waits at the gate; the second queues behind it and
    // the third folds into the second, keeping its queue time.
    pads.send(state(0, 1, 1, 0));
    gate.wait_entered(1);
    pads.send(state(0, 1, 0, 1));
    let queued = pads.shared.queue.lock().unwrap().oldest.unwrap();
    pads.send(state(0, 1, 0, 2));
    assert_eq!(pads.shared.queue.lock().unwrap().oldest, Some(queued));
    gate.open();
    gate.wait_until(|| pads.shared.queue.lock().unwrap().oldest.is_none());
    pads.release_all();
    assert!(pads.shared.queue.lock().unwrap().oldest.is_none());
}

/// A pad whose driver signals an event when its feedback request
/// completes, as ViGEmBus's notification does.
struct Signalled {
    event: Arc<OwnedHandle>,
    ready: Arc<AtomicBool>,
    plugged: bool,
}
impl Pads for Signalled {
    fn apply(&mut self, _: &Event) -> Result<()> {
        self.plugged = true;
        Ok(())
    }
    fn refresh(&mut self) -> Result<()> {
        Ok(())
    }
    fn feedback(&mut self) -> Vec<(u16, u16, Vec<u8>)> {
        // Taking the report re-arms the request.
        if self.ready.swap(false, Ordering::SeqCst) {
            vec![(0, 4, vec![0xff; 8])]
        } else {
            vec![]
        }
    }
    fn wait_handles(&self, handles: &mut Vec<HANDLE>) {
        handles.push(HANDLE(self.event.as_raw_handle()));
    }
    fn feedback_ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }
    fn motion_supported(&self, _: u16) -> bool {
        false
    }
    fn plugged(&self) -> bool {
        self.plugged
    }
    fn release_all(&mut self) -> Result<()> {
        Ok(())
    }
}

#[test]
fn a_drivers_feedback_event_is_forwarded_without_waiting_for_the_poll() {
    // SAFETY: CreateEventW returned a new manual-reset event, owned here.
    let event = Arc::new(unsafe {
        OwnedHandle::from_raw_handle(CreateEventW(None, true, false, None).unwrap().0)
    });
    let ready = Arc::new(AtomicBool::new(false));
    // No poll comes within the test: only the event can bring the report.
    let pads = GamepadThread::spawn_polled(
        {
            let (event, ready) = (event.clone(), ready.clone());
            move || {
                Ok(Signalled {
                    event: event.clone(),
                    ready: ready.clone(),
                    plugged: false,
                })
            }
        },
        Default::default(),
        Polling {
            every: Duration::from_secs(3600),
            backoff: BACKOFF,
            reopen: REOPEN,
        },
    )
    .unwrap();
    pads.send(state(0, 1, 0, 0));
    // The first tick runs with the first state; wait until it has.
    Gate::default().wait_until(|| pads.shared.queue.lock().unwrap().events.is_empty());
    std::thread::sleep(Duration::from_millis(20));
    for _ in 0..3 {
        ready.store(true, Ordering::SeqCst);
        // SAFETY: the event is alive in `event`.
        unsafe { SetEvent(HANDLE(event.as_raw_handle())).unwrap() };
        let deadline = Instant::now() + Duration::from_secs(5);
        let report = loop {
            if let Some(report) = pads.reports().next() {
                break report;
            }
            assert!(Instant::now() < deadline, "feedback waited for the poll");
            std::thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(
            report,
            PadReport::Feedback {
                id: 0,
                kind: 4,
                data: vec![0xff; 8]
            }
        );
        // SAFETY: as above; the driver resets it as the next request starts.
        unsafe {
            windows::Win32::System::Threading::ResetEvent(HANDLE(event.as_raw_handle())).unwrap()
        };
    }
}

#[test]
fn set_policy_does_not_block_while_driver_open_stalls() {
    use butterpollo_input_policy::input_policy::Policy;
    let gate = Arc::new(Gate::default());
    let log = Arc::new(Mutex::new(Vec::new()));
    let policy = || Policy::resolve(&Default::default()).unwrap();
    let pads = GamepadThread::spawn_with_open_policy(
        0,
        policy(),
        {
            let (gate, log) = (gate.clone(), log.clone());
            move |_policy| {
                gate.pass();
                Ok(Fake {
                    gate: gate.clone(),
                    log: log.clone(),
                    plugged: false,
                    feedback: Vec::new(),
                })
            }
        },
        Default::default(),
    )
    .unwrap();
    // Trigger the worker to enter `open` and stall on the closed gate.
    pads.send(state(0, 1, 1, 0));
    gate.wait_entered(1);
    let (done_tx, done_rx) = mpsc::channel();
    let pads = Arc::new(pads);
    let updater = Arc::clone(&pads);
    let join = std::thread::spawn(move || {
        updater.set_policy(policy());
        let _ = done_tx.send(());
    });
    assert!(
        done_rx.recv_timeout(Duration::from_secs(2)).is_ok(),
        "set_policy stalled while driver open was blocked"
    );
    join.join().unwrap();
    gate.open();
    pads.stop_within(Duration::from_secs(5)).unwrap();
}

#[test]
fn guide_override_opens_driver_on_demand_and_releases_cleanly() {
    struct GuideFake {
        calls: Arc<Mutex<Vec<bool>>>,
    }
    impl Pads for GuideFake {
        fn apply(&mut self, _: &Event) -> Result<()> {
            Ok(())
        }
        fn refresh(&mut self) -> Result<()> {
            Ok(())
        }
        fn feedback(&mut self) -> Vec<(u16, u16, Vec<u8>)> {
            Vec::new()
        }
        fn motion_supported(&self, _: u16) -> bool {
            false
        }
        fn plugged(&self) -> bool {
            false
        }
        fn release_all(&mut self) -> Result<()> {
            Ok(())
        }
        fn set_guide_override(&mut self, pressed: bool) -> Result<()> {
            self.calls.lock().unwrap().push(pressed);
            Ok(())
        }
    }
    let calls = Arc::new(Mutex::new(Vec::new()));
    let gate = Arc::new(Gate::default());
    let pads = GamepadThread::spawn_reported(
        {
            let (calls, gate) = (Arc::clone(&calls), Arc::clone(&gate));
            move || {
                gate.pass();
                Ok(GuideFake {
                    calls: calls.clone(),
                })
            }
        },
        Default::default(),
    )
    .unwrap();
    // Queue a quick press+release tap before the driver finishes opening: both transitions
    // must be delivered in order without coalescing away the press.
    pads.set_guide_override(true);
    pads.set_guide_override(false);
    gate.open();
    let deadline = Instant::now() + Duration::from_secs(2);
    while calls.lock().unwrap().len() < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(*calls.lock().unwrap(), vec![true, false]);
    pads.stop_within(Duration::from_secs(5)).unwrap();
}

#[test]
fn unmapped_back_grip_warning_skips_redundant_warning_locks_within_cooldown() {
    let warnings = Arc::new(butterpollo_session::session::Warnings::default());
    let (pads, gate, _log) = fake();
    pads.set_warnings(warnings.clone());
    // Force an unmapped grip mask without requiring policy resolution.
    let paddle_bit = 1u32 << 20;
    pads.unmapped_grips.store(paddle_bit, Ordering::Release);

    pads.send(state(0, 1, paddle_bit, 0));
    assert!(!pads.back_grip_warning_due());
    assert_eq!(warnings.snapshot().len(), 1);

    // Clear the recorded warnings directly on `Warnings`; while within cooldown,
    // repeated packets must not re-acquire `warnings` to re-emit the hint.
    warnings.clear("input_back_grips");
    for _ in 0..10 {
        pads.send(state(0, 1, paddle_bit, 0));
    }
    assert!(warnings.snapshot().is_empty());

    // Switching the sink via `set_warnings` resets the cooldown for the new stream.
    let next_warnings = Arc::new(butterpollo_session::session::Warnings::default());
    pads.set_warnings(next_warnings.clone());
    assert!(pads.back_grip_warning_due());
    pads.send(state(0, 1, paddle_bit, 0));
    assert_eq!(next_warnings.snapshot().len(), 1);
    gate.open();
    pads.stop_within(Duration::from_secs(5)).unwrap();
}

#[test]
fn slow_feedback_poll_anchors_next_deadline_after_completion() {
    struct SlowFeedback {
        plugged: bool,
        poll_starts: Arc<Mutex<Vec<Instant>>>,
        stall: Duration,
    }
    impl Pads for SlowFeedback {
        fn apply(&mut self, _: &Event) -> Result<()> {
            self.plugged = true;
            Ok(())
        }
        fn refresh(&mut self) -> Result<()> {
            Ok(())
        }
        fn feedback(&mut self) -> Vec<(u16, u16, Vec<u8>)> {
            let mut starts = self.poll_starts.lock().unwrap();
            let first = starts.is_empty();
            starts.push(Instant::now());
            drop(starts);
            if first {
                std::thread::sleep(self.stall);
            }
            Vec::new()
        }
        fn motion_supported(&self, _: u16) -> bool {
            false
        }
        fn plugged(&self) -> bool {
            self.plugged
        }
        fn release_all(&mut self) -> Result<()> {
            Ok(())
        }
    }

    let poll_starts = Arc::new(Mutex::new(Vec::new()));
    let stall = Duration::from_millis(60);
    let every = Duration::from_millis(40);
    let pads = GamepadThread::spawn_polled(
        {
            let poll_starts = Arc::clone(&poll_starts);
            move || {
                Ok(SlowFeedback {
                    plugged: false,
                    poll_starts: Arc::clone(&poll_starts),
                    stall,
                })
            }
        },
        Default::default(),
        Polling {
            every,
            backoff: BACKOFF,
            reopen: REOPEN,
        },
    )
    .unwrap();
    pads.send(state(0, 1, 0, 0));
    Gate::default().wait_until(|| poll_starts.lock().unwrap().len() >= 2);
    let starts = poll_starts.lock().unwrap().clone();
    pads.stop_within(Duration::from_secs(5)).unwrap();
    // Poll 2 must wait a full `every` interval after Poll 1 completed (`stall` + `every`),
    // rather than firing back-to-back right after `stall`.
    let gap = starts[1].saturating_duration_since(starts[0]);
    assert!(
        gap >= stall + Duration::from_millis(25),
        "second feedback poll fired back-to-back after slow poll (gap={gap:?}, stall={stall:?}, every={every:?})"
    );
}

#[test]
fn warnings_updates_propagate_to_open_pads_when_version_advances() {
    struct WarningSpy {
        synced: Arc<Mutex<Vec<usize>>>,
        plugged: bool,
    }
    impl Pads for WarningSpy {
        fn warnings(&mut self, warnings: Arc<butterpollo_session::session::Warnings>) {
            self.synced
                .lock()
                .unwrap()
                .push(Arc::as_ptr(&warnings) as usize);
        }
        fn apply(&mut self, _: &Event) -> Result<()> {
            self.plugged = true;
            Ok(())
        }
        fn refresh(&mut self) -> Result<()> {
            Ok(())
        }
        fn feedback(&mut self) -> Vec<(u16, u16, Vec<u8>)> {
            Vec::new()
        }
        fn motion_supported(&self, _: u16) -> bool {
            false
        }
        fn plugged(&self) -> bool {
            self.plugged
        }
        fn release_all(&mut self) -> Result<()> {
            Ok(())
        }
    }

    let initial = Arc::new(butterpollo_session::session::Warnings::default());
    let updated = Arc::new(butterpollo_session::session::Warnings::default());
    let synced = Arc::new(Mutex::new(Vec::new()));
    let pads = GamepadThread::spawn_reported(
        {
            let synced = Arc::clone(&synced);
            move || {
                Ok(WarningSpy {
                    synced: Arc::clone(&synced),
                    plugged: false,
                })
            }
        },
        Arc::clone(&initial),
    )
    .unwrap();
    pads.send(state(0, 1, 0, 1));
    pads.send(state(0, 1, 0, 2));
    Gate::default().wait_until(|| !synced.lock().unwrap().is_empty());
    // Steady-state events with unchanged warnings do not repeatedly resync.
    pads.send(state(0, 1, 1, 3));
    pads.set_warnings(Arc::clone(&updated));
    pads.send(state(0, 1, 0, 4));
    let expected = Arc::as_ptr(&updated) as usize;
    Gate::default().wait_until(|| synced.lock().unwrap().last() == Some(&expected));
    let seen = synced.lock().unwrap().clone();
    pads.stop_within(Duration::from_secs(5)).unwrap();
    assert_eq!(seen, vec![Arc::as_ptr(&initial) as usize, expected]);
}

#[test]
fn send_batch_drains_caller_vec_in_place_preserving_capacity() {
    let (pads, gate, log) = fake();
    gate.open();
    let mut batch = Vec::with_capacity(8);
    let initial_cap = batch.capacity();
    let initial_ptr = batch.as_ptr();
    let expected = [state(0, 1, 1, 10), state(0, 1, 2, 20)];
    batch.extend(expected.clone());
    pads.send_batch(&mut batch);
    assert!(batch.is_empty());
    assert_eq!(batch.capacity(), initial_cap);
    assert_eq!(batch.as_ptr(), initial_ptr);

    gate.wait_until(|| log.lock().unwrap().len() >= expected.len());
    let applied = log.lock().unwrap().clone();
    pads.stop_within(Duration::from_secs(5)).unwrap();
    assert_eq!(applied, logged(&expected));
}
