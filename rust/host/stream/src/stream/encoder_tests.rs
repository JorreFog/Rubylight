//! Unit tests for encoder device removal, stall recreation backoff, and recovery harness.

mod polling_and_demotion;

use super::*;
use butterpollo_win_graphics::encoder::Encoded;
use std::{collections::VecDeque, path::PathBuf};

#[derive(Default)]
pub(super) struct MockEncoder {
    pub(super) queued: VecDeque<Encoded>,
    pub(super) limit: Option<usize>,
    pub(super) keep_backlog: bool,
    pub(super) fault_directory: Option<PathBuf>,
    pub(super) removed: Option<DeviceLost>,
    pub(super) poll_failure: bool,
    pub(super) input_pending: bool,
    /// What the encoder arms for its output, and whether its poll returns at once.
    pub(super) event: Option<butterpollo_win_graphics::timing::Signal>,
    pub(super) immediate: bool,
    pub(super) compute_fell_back: bool,
}
pub(super) fn frame(idr: bool) -> Encoded {
    Encoded {
        framing: None,
        bytes: vec![0, 0, 0, 1, 0x26, 1, 0x80],
        unit: butterpollo_win_graphics::encoder::Unit::Whole,
        idr,
        after_invalidation: false,
        ltr_marked: false,
        frame_cap_bytes: None,
        reencoded: false,
        frame_cap_target: None,
        latency: None,
        ready_at: None,
        presentation: None,
    }
}
impl EncoderOutput for MockEncoder {
    fn poll(&mut self) -> Result<Vec<Encoded>> {
        anyhow::ensure!(!self.poll_failure, "encoder output unavailable");
        if let Some(directory) = &self.fault_directory {
            crate::soak_fault::check_at(directory, "DXGI_ERROR_DEVICE_REMOVED")?;
        }
        let output: Vec<_> = self.queued.pop_front().into_iter().collect();
        if self.keep_backlog && !output.is_empty() {
            self.queued.push_back(frame(false));
        }
        Ok(output)
    }
    fn pending(&self) -> bool {
        !self.queued.is_empty()
    }
    fn backlog(&self) -> usize {
        self.queued.len()
    }
    fn backlog_limit(&self) -> usize {
        self.limit.unwrap_or(encoder_backlog::DEFAULT_LIMIT)
    }
    fn log_stall(&self) {}
    fn input_pending(&self) -> bool {
        self.input_pending
    }
    fn device_removed(&self) -> Option<DeviceLost> {
        self.removed
    }
    fn output_event(&self) -> Option<&butterpollo_win_graphics::timing::Signal> {
        self.event.as_ref()
    }
    fn poll_blocks(&self) -> bool {
        !self.immediate
    }
    fn compute_fell_back(&self) -> bool {
        self.compute_fell_back
    }
}

struct Stream {
    directory: PathBuf,
    recovery: EncoderRecovery,
    encoder: Option<MockEncoder>,
    session: Arc<Session>,
    packetizer: VideoPacketizer,
    sent: Vec<(Instant, bool, Vec<Vec<u8>>)>,
    waits: Vec<Duration>,
}
impl Stream {
    fn new() -> Result<Self> {
        let directory =
            std::env::temp_dir().join(format!("butterpollo-stall-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory)?;
        let launch = Launch {
            id: "stall".into(),
            client: butterpollo_session::state::Client {
                name: "fixture".into(),
                cert: String::new(),
                uuid: "client".into(),
                perm: u32::MAX,
                enabled: true,
                extra: Default::default(),
            },
            peer: "127.0.0.1".parse()?,
            app_id: 1,
            background: None,
            key: [0; 16],
            key_id: 1,
            ping: "ping".into(),
            connect_data: 1,
            role: Role::Stream,
            created: Instant::now(),
            rtsp_encrypted: false,
            rtsp_counter: Default::default(),
            rtsp_received: Default::default(),
            preparation: Default::default(),
            limiter_policy: Default::default(),
            vrr_requested: false,
            host_audio: false,
            requested_rate: 0,
            options: Default::default(),
            audio_preparation: Default::default(),
            preparing: Default::default(),
            transport: Default::default(),
            roaming_offered: Default::default(),
            multilink_offered: Default::default(),
            claimed_until: None,
            nucleus: None,
            held: None,
            warnings: Default::default(),
        };
        Ok(Self {
            recovery: EncoderRecovery {
                stall: crate::soak_fault::EncoderStall::new(Some(directory.clone())),
                ..Default::default()
            },
            directory,
            encoder: Some(MockEncoder::default()),
            session: Session::new(
                launch,
                butterpollo_media_policy::rtsp::Negotiated::default(),
            ),
            packetizer: VideoPacketizer {
                sequence: 0,
                iv_counter: 0,
                frame: 1,
                packet_size: 1024,
                fec_percent: 0,
                min_fec: 0,
                key: None,
            },
            sent: vec![],
            waits: vec![],
        })
    }
    fn inject(&self, duration: Option<u64>) -> Result<()> {
        match duration {
            Some(ms) => std::fs::write(self.directory.join("encoder stall"), ms.to_string())?,
            None => std::fs::write(self.directory.join("encoder stall.persistent"), [])?,
        }
        Ok(())
    }
    fn step(&mut self, now: Instant) -> Result<()> {
        let result = self.drive(now);
        if let Err(error) = &result {
            self.session.fail_with(error);
        }
        result
    }
    fn drive(&mut self, now: Instant) -> Result<()> {
        let output = if self
            .encoder
            .as_ref()
            .is_some_and(|e| self.recovery.backlog(e) >= e.backlog_limit())
        {
            let timer = self.recovery.full_backlog;
            let Some(output) = self.recovery.poll_full(
                &mut self.encoder,
                &self.session.launch.warnings,
                || now,
            )?
            else {
                self.waits.push(timer.unwrap().elapsed(now));
                return Ok(());
            };
            output
        } else {
            self.recovery.full_backlog = None;
            if self.encoder.is_none() {
                self.encoder = Some(MockEncoder::default());
                self.recovery.recreated(&self.session);
            }
            let encoder = self.encoder.as_mut().unwrap();
            encoder
                .queued
                .push_back(frame(self.session.idr.swap(false, Ordering::AcqRel)));
            self.recovery.output(encoder.poll()?, || now)?
        };
        for frame in output {
            let packets = self.packetizer.encode_recovery(
                &frame.bytes,
                frame.idr,
                frame.after_invalidation,
                0,
                0,
            )?;
            self.sent.push((now, frame.idr, packets));
        }
        Ok(())
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.directory).unwrap();
    }
}

#[test]
fn device_removal_releases_capture_and_encoder_then_resumes_with_a_keyframe() -> Result<()> {
    let mut stream = Stream::new()?;
    let now = Instant::now();
    stream.step(now)?;
    let latest = Arc::new(capture::Latest::<u8>::new());
    let warnings = Arc::new(butterpollo_session::session::Warnings::default());
    *stream.session.capture_warnings.write().unwrap() = warnings.clone();
    let consumer = latest.subscribe(Arc::downgrade(&stream.session))?;
    latest.publish_captured(Arc::new(1), now)?;
    let previous = latest.current()?.unwrap();
    let weak = Arc::downgrade(&previous);
    stream.encoder.as_mut().unwrap().fault_directory = Some(stream.directory.clone());
    std::fs::write(stream.directory.join("DXGI_ERROR_DEVICE_REMOVED"), [])?;
    assert!(
        stream
            .recovery
            .collect(&mut stream.encoder, &warnings, || now)?
            .is_empty()
    );
    let loss = stream.recovery.device_loss.take().unwrap();
    latest.device_lost(loss, &warnings, now)?;
    assert!(
        stream.session.info()["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "gpu_recovery")
    );
    assert!(latest.current()?.is_none());
    assert!(latest.take_device_restart()?);
    latest.begin_recovery()?;
    assert!(!latest.consumers_released());
    stream.encoder = None;
    drop(previous);
    latest.release_generation(&consumer);
    assert!(weak.upgrade().is_none());
    assert!(latest.consumers_released());
    latest.publish_captured(Arc::new(2), now)?;
    stream.step(now + RECOVERY_RETRY)?;
    latest.device_recovered(&warnings);
    assert!(stream.sent.last().unwrap().1);
    assert!(!stream.session.failed());
    assert!(
        warnings
            .snapshot()
            .iter()
            .all(|warning| warning.code != "gpu_recovery")
    );
    crate::soak_fault::check_at(&stream.directory, "DXGI_ERROR_DEVICE_REMOVED")?;
    Ok(())
}

#[test]
fn persistent_removal_ends_clients_even_when_the_gpu_worker_does_not_return() -> Result<()> {
    let mut stream = Stream::new()?;
    let now = Instant::now();
    let request = stream
        .directory
        .join("DXGI_ERROR_DEVICE_REMOVED.persistent");
    std::fs::write(&request, [])?;
    stream.encoder.as_mut().unwrap().fault_directory = Some(stream.directory.clone());
    for _ in 0..2 {
        stream
            .recovery
            .collect(&mut stream.encoder, &Default::default(), || now)?;
        assert_eq!(
            stream.recovery.device_loss,
            Some(DeviceLost(0x887a0005_u32 as i32))
        );
    }
    assert!(request.exists());
    let latest = Arc::new(capture::Latest::<u8>::new());
    let warnings = Arc::new(butterpollo_session::session::Warnings::default());
    let _consumer = latest.subscribe(Arc::downgrade(&stream.session))?;
    let other = Stream::new()?;
    let _other_consumer = latest.subscribe(Arc::downgrade(&other.session))?;
    latest.device_lost(
        stream.recovery.device_loss.take().unwrap(),
        &warnings,
        now - device_recovery::TIMEOUT,
    )?;
    let deadline = Instant::now() + Duration::from_secs(2);
    while (!stream.session.failed() || !other.session.failed()) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(stream.session.failed());
    assert!(stream.session.stopping());
    assert!(other.session.failed());
    assert!(latest.check().unwrap_err().to_string().contains("Code 31"));
    assert!(
        warnings
            .snapshot()
            .iter()
            .any(|warning| warning.message.contains("stream has ended"))
    );
    Ok(())
}

#[test]
fn an_amf_repeat_stall_checks_removal_before_recreating_only_the_encoder() -> Result<()> {
    let now = Instant::now();
    let loss = DeviceLost(0x887a0006_u32 as i32);
    let mut recovery = EncoderRecovery {
        full_backlog: Some(encoder_backlog::StallTimer::new(now)),
        ..Default::default()
    };
    let mut encoder = Some(MockEncoder {
        removed: Some(loss),
        ..Default::default()
    });
    assert!(
        recovery
            .poll_full(&mut encoder, &Default::default(), || now
                + Duration::from_secs(1))?
            .is_none()
    );
    assert_eq!(recovery.device_loss, Some(loss));
    assert!(
        encoder.is_some(),
        "notify capture before entering vendor teardown"
    );
    assert!(!recovery.pending(encoder.as_ref().unwrap()));
    Ok(())
}

#[test]
fn slow_gpu_conversions_do_not_trigger_encoder_rebuilds_or_compute_demotion() -> Result<()> {
    let mut recovery = EncoderRecovery::default();
    let mut encoder = Some(MockEncoder::default());
    let warnings = butterpollo_session::session::Warnings::default();
    let start = Instant::now();
    // Two waits in the demotion window, as in #267. The same encoder
    // produces each picture as soon as the conversion completes.
    for offset in [0_u64, 13_000] {
        let at = |ms: u64| start + Duration::from_millis(offset + ms);
        encoder.as_mut().unwrap().input_pending = true;
        for ms in [0, 250, 490] {
            let result = recovery.poll_full(&mut encoder, &warnings, || at(ms))?;
            assert!(result.unwrap().is_empty());
        }
        encoder.as_mut().unwrap().input_pending = false;
        assert!(
            recovery
                .poll_full(&mut encoder, &warnings, || at(491))?
                .unwrap()
                .is_empty()
        );
        encoder.as_mut().unwrap().queued.push_back(frame(false));
        let output = recovery
            .poll_full(&mut encoder, &warnings, || at(499))?
            .unwrap();
        assert_eq!(output.len(), 1);
        assert!(recovery.full_backlog.is_none());
    }
    assert_eq!(recovery.failure_epoch, 0);
    assert_eq!(recovery.recreations, 0);
    assert!(warnings.snapshot().is_empty());
    Ok(())
}

#[test]
fn device_loss_interrupts_a_conversion_wait() -> Result<()> {
    let start = Instant::now();
    let mut recovery = EncoderRecovery::default();
    let mut encoder = Some(MockEncoder {
        input_pending: true,
        ..Default::default()
    });
    let warnings = butterpollo_session::session::Warnings::default();
    for ms in [0, 250] {
        recovery.poll_full(&mut encoder, &warnings, || {
            start + Duration::from_millis(ms)
        })?;
    }
    let loss = DeviceLost(0x887a0005_u32 as i32);
    encoder.as_mut().unwrap().removed = Some(loss);
    let result = recovery.poll_full(&mut encoder, &warnings, || {
        start + Duration::from_millis(255)
    })?;
    assert!(result.is_none());
    assert_eq!(recovery.device_loss, Some(loss));
    assert!(encoder.is_some());
    assert_eq!(recovery.recreations, 0);
    Ok(())
}

#[test]
fn a_300_ms_stall_recreates_requests_a_keyframe_and_resumes_sending() -> Result<()> {
    let mut stream = Stream::new()?;
    let start = Instant::now();
    stream.step(start)?;
    stream.inject(Some(300))?;
    for ms in (10..=500).step_by(10) {
        stream.step(start + Duration::from_millis(ms))?;
        if ms < 310 {
            assert_eq!(stream.sent.len(), 1, "no output may escape the fault");
        }
    }
    assert_eq!(stream.waits, [Duration::from_millis(250)]);
    assert_eq!(stream.session.stats.idr_requests.load(Ordering::Relaxed), 1);
    assert!(!stream.session.stopping());
    assert!(stream.recovery.failing.is_none());
    assert!(stream.sent.len() > 3);
    assert_eq!(stream.sent[1].0, start + Duration::from_millis(310));
    assert!(
        stream.sent[1].1,
        "the first recovered picture must be a keyframe"
    );
    assert!(
        stream
            .sent
            .iter()
            .all(|(_, _, packets)| !packets.is_empty())
    );
    assert_eq!(stream.packetizer.frame as usize, stream.sent.len() + 1);
    Ok(())
}

#[test]
fn a_learned_one_frame_limit_still_recovers_a_stall_and_sends_a_keyframe() -> Result<()> {
    let mut stream = Stream::new()?;
    stream.encoder.as_mut().unwrap().limit = Some(1);
    let start = Instant::now();
    stream.step(start)?;
    stream.inject(Some(300))?;
    stream.step(start + Duration::from_millis(10))?;
    // The fault holds exactly one output. A fixed two-frame admission check
    // would submit again instead of starting the full-encoder recovery timer.
    stream.step(start + Duration::from_millis(20))?;
    assert_eq!(stream.recovery.backlog(stream.encoder.as_ref().unwrap()), 1);
    assert_eq!(
        stream.recovery.full_backlog,
        Some(encoder_backlog::StallTimer::new(
            start + Duration::from_millis(20)
        ))
    );
    for ms in (30..=500).step_by(10) {
        stream.step(start + Duration::from_millis(ms))?;
    }
    assert_eq!(stream.waits, [Duration::from_millis(250)]);
    assert!(stream.sent.len() > 2);
    assert!(stream.sent[1].1, "recreation must recover with a keyframe");
    assert!(stream.recovery.failing.is_none());
    assert!(!stream.session.stopping());
    Ok(())
}

#[test]
fn a_persistent_stall_backs_off_and_fails_the_session_at_the_recovery_budget() -> Result<()> {
    let mut stream = Stream::new()?;
    let start = Instant::now();
    stream.step(start)?;
    stream.inject(None)?;
    let mut ended = None;
    for ms in (10..=21_000).step_by(10) {
        let now = start + Duration::from_millis(ms);
        if let Err(error) = stream.step(now) {
            assert_eq!(
                error.to_string(),
                "the encoder did not produce a frame during recovery"
            );
            ended = Some(now);
            break;
        }
        assert!(!stream.session.stopping());
    }
    let since = stream.recovery.failing.unwrap();
    assert_eq!(ended.unwrap().duration_since(since), ENCODER_RECOVERY);
    assert_eq!(
        &stream.waits[..4],
        &[250, 500, 1000, 2000].map(Duration::from_millis)
    );
    assert!(
        stream.waits[4..]
            .iter()
            .all(|wait| *wait == Duration::from_millis(2000))
    );
    assert_eq!(stream.sent.len(), 1);
    assert!(stream.session.failed());
    // The client hears it was the encoder (Moonlight's ML_ERROR_FRAME_CONVERSION).
    assert_eq!(stream.session.termination_reason(), 0x800E_9403);
    Ok(())
}

#[test]
fn a_short_stall_resumes_from_polling_without_recreation() -> Result<()> {
    let mut stream = Stream::new()?;
    stream.encoder.as_mut().unwrap().limit = Some(1);
    let start = Instant::now();
    stream.inject(Some(100))?;
    stream.step(start)?;
    assert!(stream.recovery.pending(stream.encoder.as_ref().unwrap()));
    // Admission finds the encoder full. A capture or repeat wait then
    // collects its output before the next full-queue poll.
    let full_at = start + Duration::from_millis(10);
    stream.step(full_at)?;
    let before =
        stream
            .recovery
            .collect(&mut stream.encoder, &stream.session.launch.warnings, || {
                start + Duration::from_millis(99)
            })?;
    assert!(before.is_empty());
    assert_eq!(
        stream.recovery.full_backlog,
        Some(encoder_backlog::StallTimer::new(full_at))
    );
    let after =
        stream
            .recovery
            .collect(&mut stream.encoder, &stream.session.launch.warnings, || {
                start + Duration::from_millis(100)
            })?;
    assert_eq!(after.len(), 1);
    assert!(stream.recovery.full_backlog.is_none());
    assert!(after[0].idr);
    assert_eq!(stream.recovery.backlog(stream.encoder.as_ref().unwrap()), 0);
    assert!(stream.waits.is_empty());
    assert!(!stream.session.stopping());
    Ok(())
}

#[test]
fn a_later_stall_starts_again_at_250_ms() -> Result<()> {
    let mut stream = Stream::new()?;
    let start = Instant::now();
    for round in 0..2 {
        stream.inject(Some(300))?;
        for ms in (0..=500).step_by(10) {
            stream.step(start + Duration::from_millis(round * 1000 + ms))?;
        }
        assert!(stream.recovery.failing.is_none());
    }
    assert_eq!(stream.waits, [Duration::from_millis(250); 2]);
    assert_eq!(stream.session.stats.idr_requests.load(Ordering::Relaxed), 2);
    Ok(())
}

#[test]
fn output_resets_the_stall_even_if_the_encoder_backlog_stays_full() -> Result<()> {
    let start = Instant::now();
    let mut recovery = EncoderRecovery {
        failing: Some(start),
        failure_epoch: 0,
        full_backlog: Some(encoder_backlog::StallTimer::new(start)),
        recreations: 3,
        device_loss: None,
        compute_fell_back: false,
        progress: None,
        queries: None,
        stall: crate::soak_fault::EncoderStall::new(None),
    };
    let mut encoder = Some(MockEncoder {
        queued: [frame(true), frame(false)].into(),
        keep_backlog: true,
        ..Default::default()
    });
    let output = recovery
        .poll_full(&mut encoder, &Default::default(), || {
            start + Duration::from_millis(100)
        })?
        .unwrap();
    assert_eq!(output.len(), 1);
    assert_eq!(
        recovery.backlog(encoder.as_ref().unwrap()),
        encoder_backlog::DEFAULT_LIMIT
    );
    assert!(recovery.failing.is_none());
    assert!(recovery.full_backlog.is_none());
    recovery.poll_full(&mut encoder, &Default::default(), || {
        start + ENCODER_RECOVERY
    })?;
    assert_eq!(recovery.recreations, 0);
    Ok(())
}

#[test]
fn a_stall_deadline_at_the_budget_still_ends_a_silent_encoder() -> Result<()> {
    let mut stream = Stream::new()?;
    let start = Instant::now();
    stream.inject(None)?;
    for ms in (0..=300).step_by(10) {
        stream.step(start + Duration::from_millis(ms))?;
    }
    let end = stream.recovery.failing.unwrap() + ENCODER_RECOVERY;
    let error = stream.step(end).unwrap_err();
    assert_eq!(
        error.to_string(),
        "the encoder did not produce a frame during recovery"
    );
    assert!(stream.session.failed());
    Ok(())
}

#[test]
fn output_ready_after_a_late_wake_does_not_restart_a_healthy_encoder() -> Result<()> {
    let start = Instant::now();
    for failing in [None, Some(start)] {
        let mut recovery = EncoderRecovery {
            failing,
            full_backlog: Some(encoder_backlog::StallTimer::new(start)),
            stall: crate::soak_fault::EncoderStall::new(None),
            ..Default::default()
        };
        let mut encoder = Some(MockEncoder {
            queued: [frame(false)].into(),
            ..Default::default()
        });
        let warnings = butterpollo_session::session::Warnings::default();
        // Cover both the first stall threshold and an existing recovery's
        // terminal budget: ready output proves progress in either case.
        let delayed = if failing.is_some() {
            ENCODER_RECOVERY
        } else {
            Duration::from_millis(250)
        };
        let output = recovery
            .poll_full(&mut encoder, &warnings, || start + delayed)?
            .expect("completed output must be kept");
        assert_eq!(output.len(), 1);
        assert!(encoder.is_some());
        assert!(recovery.full_backlog.is_none());
        assert!(recovery.failing.is_none());
        assert_eq!(recovery.recreations, 0);
        assert!(warnings.snapshot().is_empty());
    }
    Ok(())
}

#[test]
fn a_failed_poll_at_the_stall_deadline_schedules_one_recreation() -> Result<()> {
    let start = Instant::now();
    let mut recovery = EncoderRecovery {
        full_backlog: Some(encoder_backlog::StallTimer::new(start)),
        ..Default::default()
    };
    let mut encoder = Some(MockEncoder {
        poll_failure: true,
        ..Default::default()
    });
    let warnings = butterpollo_session::session::Warnings::default();
    let now = start + Duration::from_millis(250);
    assert!(
        recovery
            .poll_full(&mut encoder, &warnings, || now)?
            .is_none()
    );
    assert!(encoder.is_none());
    assert_eq!(recovery.failing, Some(now));
    assert!(recovery.full_backlog.is_none());
    assert_eq!(recovery.recreations, 0);
    assert_eq!(warnings.snapshot().len(), 1);
    Ok(())
}
