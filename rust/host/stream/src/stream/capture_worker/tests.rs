//! Unit tests for capture worker deferred release, WGC stall recovery, cursor policy reapplication, and single-flight startup.

use super::refused_wgc::{REFUSED_WGC_RETRY, RefusedWgc};
use super::single_flight::{InFlightList, run_with_single_flight};
use super::stall::{PHYSICAL_WGC_STALL, PhysicalWgcDiag};
use super::*;

/// A lost capture whose drop the test can see.
#[derive(Debug)]
struct Capture(Arc<AtomicBool>);
impl Drop for Capture {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[test]
fn a_lost_capture_drops_only_after_its_consumers_released_it() -> Result<()> {
    let alive = Arc::new(AtomicBool::new(true));
    let checked = std::cell::Cell::new(0u32);
    let probe = alive.clone();
    let kept = keep_until_consumers_released(
        Capture(alive.clone()),
        || {
            checked.set(checked.get() + 1);
            Ok(checked.get() > 2)
        },
        || {
            assert!(
                probe.load(Ordering::Acquire),
                "the lost capture dropped before a consumer released its frames"
            );
            Ok(())
        },
        || false,
        || {},
        Instant::now() + Duration::from_secs(5),
    )
    .expect("the capture is kept until its consumers released it");
    assert_eq!(checked.get(), 3);
    assert!(alive.load(Ordering::Acquire));
    drop(kept);
    assert!(!alive.load(Ordering::Acquire));
    Ok(())
}

/// A failed recovery keeps its capture alive until the consumer that holds
/// its lent texture releases it, then drops it.
fn failure_keeps_capture_until_release(failure: (Capture, anyhow::Error), expected: &str) {
    let (capture, error) = failure;
    assert!(error.to_string().contains(expected), "{error}");
    let alive = capture.0.clone();
    assert!(
        alive.load(Ordering::Acquire),
        "the capture dropped on the failed recovery"
    );
    let calls = std::cell::Cell::new(0u32);
    let probe = alive.clone();
    release_deferred_capture(
        || {
            calls.set(calls.get() + 1);
            assert!(
                probe.load(Ordering::Acquire),
                "the capture dropped before its consumer released it"
            );
            calls.get() > 1
        },
        Some(capture),
    );
    assert!(
        !alive.load(Ordering::Acquire),
        "the capture stayed after its consumer released it"
    );
}

#[test]
fn a_lost_capture_stays_alive_on_every_failed_recovery_path_until_consumers_release() {
    let stopped = keep_until_consumers_released(
        Capture(Arc::new(AtomicBool::new(true))),
        || Ok(false),
        || Ok(()),
        || true,
        || {},
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap_err();
    failure_keeps_capture_until_release(stopped, "capture stopped while releasing resources");

    let check_failed = keep_until_consumers_released(
        Capture(Arc::new(AtomicBool::new(true))),
        || Ok(false),
        || -> Result<()> { anyhow::bail!("capture failed") },
        || false,
        || {},
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap_err();
    failure_keeps_capture_until_release(check_failed, "capture failed");

    let released_failed = keep_until_consumers_released(
        Capture(Arc::new(AtomicBool::new(true))),
        || -> Result<bool> { anyhow::bail!("acknowledgement failed") },
        || Ok(()),
        || false,
        || {},
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap_err();
    failure_keeps_capture_until_release(released_failed, "acknowledgement failed");

    let expired = keep_until_consumers_released(
        Capture(Arc::new(AtomicBool::new(true))),
        || Ok(false),
        || Ok(()),
        || false,
        || {},
        Instant::now(),
    )
    .unwrap_err();
    failure_keeps_capture_until_release(expired, "did not release the lost capture device");
}

#[test]
fn physical_wgc_stall_reopens_then_falls_back_to_ddx_without_disrupting_active_or_window_streams() {
    let mut stall = PhysicalWgcStall::default();
    // Window capture, non-WGC backends, and sessions where >= 3 frames have flowed never trigger.
    assert_eq!(
        stall.on_empty_poll(Duration::from_secs(5), false, "wgc", true),
        (None, PhysicalWgcRecovery::None)
    );
    assert_eq!(
        stall.on_empty_poll(Duration::from_secs(5), true, "ddx", true),
        (None, PhysicalWgcRecovery::None)
    );

    // Deliver 2 frames then stall (Laptop 780M OLED CreateForMonitor behavior).
    stall.on_frame();
    stall.on_frame();
    assert_eq!(
        stall.on_empty_poll(Duration::from_millis(400), true, "wgc", true),
        (None, PhysicalWgcRecovery::None)
    );
    let (diag, recovery) = stall.on_empty_poll(Duration::from_millis(500), true, "wgc", true);
    assert_eq!(
        diag,
        Some(PhysicalWgcDiag {
            frames: 2,
            empty_polls: 2,
        })
    );
    assert_eq!(recovery, PhysicalWgcRecovery::None);

    // At 2s with <= 2 frames: first recovery attempts clean WGC reopen.
    let (diag, recovery) = stall.on_empty_poll(PHYSICAL_WGC_STALL, true, "wgc", true);
    assert!(diag.is_some());
    assert_eq!(recovery, PhysicalWgcRecovery::ReopenWgc);

    // After reopen, if still <= 2 frames for >= 2s under automatic capture: fallback to DDX.
    stall.on_open();
    stall.on_frame();
    let (_, recovery) = stall.on_empty_poll(PHYSICAL_WGC_STALL, true, "wgc", true);
    assert_eq!(recovery, PhysicalWgcRecovery::FallbackDdx);

    // Once DDX fallback has been tried (or DDX wasn't viable and WGC remained), no loop.
    stall.on_open();
    let (diag, recovery) = stall.on_empty_poll(PHYSICAL_WGC_STALL, true, "wgc", true);
    assert_eq!((diag, recovery), (None, PhysicalWgcRecovery::None));

    // Explicit `capture = wgc` (`automatic = false`) reopens once but never switches to DDX.
    let mut explicit = PhysicalWgcStall::default();
    explicit.on_frame();
    assert_eq!(
        explicit
            .on_empty_poll(PHYSICAL_WGC_STALL, true, "wgc", false)
            .1,
        PhysicalWgcRecovery::ReopenWgc
    );
    explicit.on_open();
    explicit.on_frame();
    assert_eq!(
        explicit.on_empty_poll(PHYSICAL_WGC_STALL, true, "wgc", false),
        (None, PhysicalWgcRecovery::None)
    );

    // Once 3+ frames flow, static-screen idle (hours of zero damage) never triggers recovery.
    let mut flowing = PhysicalWgcStall::default();
    flowing.on_frame();
    flowing.on_frame();
    flowing.on_frame();
    assert_eq!(
        flowing.on_empty_poll(Duration::from_secs(3600), true, "wgc", true),
        (None, PhysicalWgcRecovery::None)
    );
}

#[test]
fn apply_cursor_policy_reapplies_unchanged_revision_when_forced_after_reopen() {
    #[derive(Debug, PartialEq, Eq)]
    struct FakeCapture {
        wgc_cursor_capture: bool,
        idd_hardware_cursor: bool,
    }
    impl CursorPolicyTarget for FakeCapture {
        fn set_cursor_capture(&mut self, enabled: bool) -> Result<()> {
            self.wgc_cursor_capture = enabled;
            Ok(())
        }
        fn set_hardware_cursor(&mut self, enabled: bool) {
            self.idd_hardware_cursor = enabled;
        }
    }

    let latest = Latest::new();
    let consumer = latest.subscribe(Weak::new()).unwrap();
    let tracker = CursorPolicyTracker::default();
    tracker.update(
        &consumer,
        state::CursorPolicy {
            idd_hardware_cursor: false,
            wgc_cursor_capture: true,
        },
    );

    let mut last_rev = 0u64;
    let mut initial = FakeCapture {
        wgc_cursor_capture: false,
        idd_hardware_cursor: true,
    };
    apply_cursor_policy(&mut initial, &tracker, &mut last_rev, true);
    assert_eq!(last_rev, 1);
    assert_eq!(
        initial,
        FakeCapture {
            wgc_cursor_capture: true,
            idd_hardware_cursor: false,
        }
    );

    // Simulate reopen / in-place switch: a fresh Capture starts from static config defaults
    // while `CursorPolicyTracker` revision has not changed.
    let mut reopened = FakeCapture {
        wgc_cursor_capture: false,
        idd_hardware_cursor: true,
    };
    apply_cursor_policy(&mut reopened, &tracker, &mut last_rev, false);
    assert_eq!(
        reopened,
        FakeCapture {
            wgc_cursor_capture: false,
            idd_hardware_cursor: true,
        },
        "non-forced poll skips unchanged revision"
    );

    apply_cursor_policy(&mut reopened, &tracker, &mut last_rev, true);
    assert_eq!(
        reopened,
        FakeCapture {
            wgc_cursor_capture: true,
            idd_hardware_cursor: false,
        },
        "forced apply after reopen must re-apply unchanged revision"
    );
}

#[test]
fn every_set_claim_grid_in_capture_worker_reapplies_cursor_policy() {
    let source = include_str!("../capture_worker.rs").replace("\r\n", "\n");
    let prod = &source[..source
        .find("\n#[cfg(test)]\nmod tests")
        .expect("capture_worker.rs test module")];
    assert_eq!(
        prod.matches("let mut cursor_policy_rev = 0u64;").count(),
        1,
        "cursor_policy_rev must be declared once without inner loop shadowing"
    );
    let needle = "capture.set_claim_grid(worker_grid.clone());";
    let mut start = 0usize;
    let mut count = 0usize;
    while let Some(offset) = prod[start..].find(needle) {
        count += 1;
        let after = &prod[start + offset + needle.len()..];
        let compact: String = after
            .chars()
            .filter(|c| !c.is_whitespace())
            .take(100)
            .collect();
        assert!(
            compact.starts_with(
                "apply_cursor_policy(capture,&worker_cursor_policies,&mutcursor_policy_rev,true,);"
            ) || compact.starts_with(
                "apply_cursor_policy(capture,&worker_cursor_policies,&mutcursor_policy_rev,true);"
            ),
            "set_claim_grid site #{count} must immediately call apply_cursor_policy(..., true), found: {compact}"
        );
        start += offset + needle.len();
    }
    assert_eq!(
        count, 6,
        "expected initial open + 5 reopen/switch set_claim_grid sites"
    );
}

#[test]
fn concurrent_capture_key_opens_coalesce_to_single_start_and_recover_from_failure_and_panic() {
    let captures: Mutex<HashMap<CaptureKey, Weak<AtomicBool>>> = Mutex::new(HashMap::new());
    let in_flight: InFlightList<CaptureKey, AtomicBool> = Mutex::new(Vec::new());
    let key = || CaptureKey::new("ddx", "DISPLAY1", false, &Config::default(), "");

    // 1. Multiple concurrent callers share one single-flight open and call `on_reuse` on waiters.
    let starts = std::sync::atomic::AtomicUsize::new(0);
    let reuses = std::sync::atomic::AtomicUsize::new(0);
    let leader = match acquire_single_flight(
        &captures,
        &in_flight,
        key(),
        |s| s.load(Ordering::Acquire),
        |_| {
            reuses.fetch_add(1, Ordering::Relaxed);
        },
    )
    .unwrap()
    {
        SingleFlight::Leader(leader) => leader,
        SingleFlight::Ready(_) => panic!("expected first caller to lead"),
    };

    let results = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..3 {
            handles.push(scope.spawn(|| {
                run_with_single_flight(
                    &captures,
                    &in_flight,
                    key(),
                    |s| s.load(Ordering::Acquire),
                    |_| {
                        reuses.fetch_add(1, Ordering::Relaxed);
                    },
                    || {
                        starts.fetch_add(1, Ordering::Relaxed);
                        Ok(Arc::new(AtomicBool::new(true)))
                    },
                )
                .unwrap()
            }));
        }
        while Arc::strong_count(&leader.starting) < 5 {
            std::thread::yield_now();
        }
        starts.fetch_add(1, Ordering::Relaxed);
        let created = Arc::new(AtomicBool::new(true));
        let chosen = leader.complete(
            &captures,
            created,
            |s| s.load(Ordering::Acquire),
            |_| {
                reuses.fetch_add(1, Ordering::Relaxed);
            },
        );
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .chain(std::iter::once(chosen))
            .collect::<Vec<_>>()
    });
    assert_eq!(starts.load(Ordering::Relaxed), 1);
    assert_eq!(reuses.load(Ordering::Relaxed), 3);
    assert!(results.windows(2).all(|w| Arc::ptr_eq(&w[0], &w[1])));
    assert!(in_flight.lock().unwrap().is_empty());

    // 2. Startup error removes the in-flight entry, fails waiters, and lets a later call retry.
    let err_key = || CaptureKey::new("wgc", "DISPLAY2", false, &Config::default(), "");
    let err_leader = match acquire_single_flight(
        &captures,
        &in_flight,
        err_key(),
        |s| s.load(Ordering::Acquire),
        |_| {},
    )
    .unwrap()
    {
        SingleFlight::Leader(leader) => leader,
        SingleFlight::Ready(_) => panic!("expected first caller to lead"),
    };
    let waiter_err = std::thread::scope(|scope| {
        let handle = scope.spawn(|| {
            run_with_single_flight(
                &captures,
                &in_flight,
                err_key(),
                |s| s.load(Ordering::Acquire),
                |_| {},
                || Ok(Arc::new(AtomicBool::new(true))),
            )
        });
        while Arc::strong_count(&err_leader.starting) < 3 {
            std::thread::yield_now();
        }
        err_leader.fail(&anyhow::anyhow!("open failed"));
        handle.join().unwrap().unwrap_err()
    });
    assert!(waiter_err.to_string().contains("open failed"));
    assert!(in_flight.lock().unwrap().is_empty());
    let recovered = run_with_single_flight(
        &captures,
        &in_flight,
        err_key(),
        |s| s.load(Ordering::Acquire),
        |_| {},
        || Ok(Arc::new(AtomicBool::new(true))),
    )
    .unwrap();
    assert!(recovered.load(Ordering::Acquire));

    // 3. Aborted/panicking leader unblocks waiters via Drop and allows immediate retry.
    let panic_key = || CaptureKey::new("wgc", "DISPLAY3", false, &Config::default(), "");
    let abort_leader = match acquire_single_flight(
        &captures,
        &in_flight,
        panic_key(),
        |s| s.load(Ordering::Acquire),
        |_| {},
    )
    .unwrap()
    {
        SingleFlight::Leader(leader) => leader,
        SingleFlight::Ready(_) => panic!("expected first caller to lead"),
    };
    let abort_err = std::thread::scope(|scope| {
        let handle = scope.spawn(|| {
            run_with_single_flight(
                &captures,
                &in_flight,
                panic_key(),
                |s| s.load(Ordering::Acquire),
                |_| {},
                || Ok(Arc::new(AtomicBool::new(true))),
            )
        });
        while Arc::strong_count(&abort_leader.starting) < 3 {
            std::thread::yield_now();
        }
        drop(abort_leader);
        handle.join().unwrap().unwrap_err()
    });
    assert!(abort_err.to_string().contains("aborted"));
    assert!(in_flight.lock().unwrap().is_empty());
    let after_abort = run_with_single_flight(
        &captures,
        &in_flight,
        panic_key(),
        |s| s.load(Ordering::Acquire),
        |_| {},
        || Ok(Arc::new(AtomicBool::new(true))),
    )
    .unwrap();
    assert!(after_abort.load(Ordering::Acquire));
}

/// #247: Windows refused Windows Graphics Capture while a display change took
/// longer than opening waits, and the stream stayed on Desktop Duplication.
#[test]
fn a_refused_wgc_is_asked_once_more_after_the_display_settled() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let retry = REFUSED_WGC_RETRY.as_millis() as u64;
    for kind in ["wgc", "idd-push"] {
        let mut refused = RefusedWgc::default();
        assert!(!refused.retry_now(at(0), kind, "ddx", false, true));
        assert!(!refused.retry_now(at(retry - 1), kind, "ddx", false, true));
        assert!(refused.retry_now(at(retry), kind, "ddx", false, true));
        // Refused again: this PC keeps Desktop Duplication, with no further reopen.
        for later in 1..100 {
            assert!(!refused.retry_now(at(retry * (1 + later)), kind, "ddx", false, true));
        }
        // It opened after all, and a later display change is refused: one more.
        let later = retry * 200;
        assert!(!refused.retry_now(at(later), kind, "wgc", false, true));
        assert!(!refused.retry_now(at(later + 100), kind, "ddx", false, true));
        assert!(refused.retry_now(at(later + 100 + retry), kind, "ddx", false, true));
    }
}

#[test]
fn a_chosen_desktop_duplication_is_never_reopened_on_wgc() {
    let start = Instant::now();
    let later = start + REFUSED_WGC_RETRY * 10;
    // The setting, then the fullscreen or stall fallback, then another backend.
    for (kind, backend, chose) in [
        ("ddx", "ddx", false),
        ("dxgi", "ddx", false),
        ("wgc", "ddx", true),
        ("wgc", "wgc", false),
        ("amd", "amd", false),
    ] {
        let mut refused = RefusedWgc::default();
        assert!(!refused.retry_now(start, kind, backend, chose, true));
        assert!(
            !refused.retry_now(later, kind, backend, chose, true),
            "{kind} {backend}"
        );
    }
}

#[test]
fn a_hidden_desktop_postpones_the_attempt() {
    let start = Instant::now();
    let shown = start + REFUSED_WGC_RETRY * 4;
    let mut refused = RefusedWgc::default();
    assert!(!refused.retry_now(start, "wgc", "ddx", false, true));
    // A UAC prompt, or the primary display standing in for the stream's.
    assert!(!refused.retry_now(shown, "wgc", "ddx", false, false));
    assert!(!refused.retry_now(shown, "wgc", "ddx", false, true));
    assert!(refused.retry_now(shown + REFUSED_WGC_RETRY, "wgc", "ddx", false, true));
}
