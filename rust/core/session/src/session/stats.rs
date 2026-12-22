//! Live session counters, stutter and pipeline-rate snapshots, and console info JSON.
use super::*;

#[derive(Default)]
pub struct Stats {
    pub frames: AtomicU64,
    pub packets: AtomicU64,
    pub bytes: AtomicU64,
    pub idr_requests: AtomicU64,
    pub reference_invalidations: AtomicU64,
    /// Keyframes the host started itself after it failed to send a frame
    /// that FEC can repair; not counted in `idr_requests`.
    pub send_loss_recoveries: AtomicU64,
    /// Video frames the host could not send whole (a socket refused more
    /// than FEC repairs).
    pub frames_lost_on_send: AtomicU64,
    /// Keyframes too large for full FEC within Moonlight's four blocks.
    pub keyframes_past_fec: AtomicU64,
    /// Streamed video frames whose encoder output passed the byte cap their
    /// block plan relied on (`video_slice_delivery`); each turned it off.
    pub slice_delivery_overflows: AtomicU64,
    pub latency_us: AtomicU64,
    pub frames_replaced: AtomicU64,
    /// Last frame offered to the video socket, plus one; zero means none yet.
    pub video_frame: AtomicU64,
    pub performance: std::sync::Mutex<butterpollo_media_policy::performance::Performance>,
    /// The video thread's stutter totals over the windows that ended, published
    /// after each one. The send path never takes this lock; the console and the
    /// teardown read it, with the pictures recorded since in `performance`.
    pub stutter: std::sync::Mutex<butterpollo_media_policy::stutter_report::Totals>,
    /// The published reports of the last [`STUTTER_RECENT`] and the newest one
    /// before it, newest last (at most [`STUTTER_HISTORY`]), so the stream doctor
    /// can name the stage of its last 30 seconds: one small copy per five-second
    /// window or mode change, none per picture.
    pub stutter_history: std::sync::Mutex<
        std::collections::VecDeque<(Instant, butterpollo_media_policy::stutter_report::Report)>,
    >,
    /// The stages `frames` doesn't count, for the pipeline frame rates.
    pub pipeline: butterpollo_media_policy::pipeline_rates::Counters,
    /// The console's pipeline frame rates, over `pipeline_rates::CONSOLE_WINDOW`.
    pub pipeline_console: std::sync::Mutex<butterpollo_media_policy::pipeline_rates::Sampler>,
    /// Socket read to injected for ENet input passes, for the `stream timings` line.
    pub input_latency: std::sync::Mutex<butterpollo_input_policy::input_latency::InputLatency>,
    /// The control worker's longest pass and the longest input driver calls, for the same line.
    pub control_stalls: butterpollo_input_policy::input_latency::ControlStalls,
    /// Last admitted client input timestamp per kind, lock-free for `GET /api/rtsp/sessions`.
    pub last_input: LastInput,
}

/// Coarse activity category for `last_input_ms_ago` in `GET /api/rtsp/sessions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    Keyboard,
    Mouse,
    Touch,
    Controller,
}

impl InputKind {
    /// Classifies an admitted client input event into its activity bucket, returning `None`
    /// for connection metadata, periodic telemetry, or continuous IMU sensors (`Arrival`,
    /// `Battery`, `Haptics`, `SteamAttributes`, `ControllerIdentity`, `Motion`) so an idle
    /// controller sitting on a desk does not mask inactivity.
    pub fn of(input: &rubylight_wire::input::Input) -> Option<Self> {
        use rubylight_wire::input::Input;
        match input {
            Input::Keyboard { .. } | Input::Text(_) => Some(Self::Keyboard),
            Input::Relative { .. }
            | Input::Absolute { .. }
            | Input::MouseButton { .. }
            | Input::Scroll { .. }
            | Input::Touchpad { .. } => Some(Self::Mouse),
            Input::Touch { .. } | Input::Pen { .. } => Some(Self::Touch),
            Input::Controller { .. } | Input::ControllerTouch { .. } => Some(Self::Controller),
            Input::Arrival { .. }
            | Input::Motion { .. }
            | Input::Battery { .. }
            | Input::Haptics(_)
            | Input::SteamAttributes(_)
            | Input::ControllerIdentity(_) => None,
        }
    }
}

/// Lock-free per-kind timestamps of the last admitted client input, stored as
/// `elapsed_ms_since_session_start + 1` so `0` means no input of that kind has been seen yet.
/// `controller_active` tracks which controller slots (`0..16`) were last non-neutral so repeated
/// neutral arrival or idle HID snapshots do not mask inactivity, while genuine releases back to
/// neutral still record activity.
#[derive(Default)]
pub struct LastInput {
    keyboard: AtomicU64,
    mouse: AtomicU64,
    touch: AtomicU64,
    controller: AtomicU64,
    controller_active: std::sync::atomic::AtomicU16,
}

/// Snapshot of milliseconds since the client last sent each input kind, or `None` when none
/// has been received during the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LastInputMsAgo {
    pub keyboard: Option<u64>,
    pub mouse: Option<u64>,
    pub touch: Option<u64>,
    pub controller: Option<u64>,
}

impl LastInput {
    fn slot(&self, kind: InputKind) -> &AtomicU64 {
        match kind {
            InputKind::Keyboard => &self.keyboard,
            InputKind::Mouse => &self.mouse,
            InputKind::Touch => &self.touch,
            InputKind::Controller => &self.controller,
        }
    }

    pub fn record(&self, kind: InputKind, started: Instant, at: Instant) {
        let elapsed_ms = at
            .saturating_duration_since(started)
            .as_millis()
            .min(u128::from(u64::MAX - 1)) as u64;
        self.slot(kind).fetch_max(elapsed_ms + 1, Ordering::Relaxed);
    }

    /// Clears the tracked non-neutral bit for `controller_id` without advancing any timestamp
    /// (called on host-synthesized disconnect/release or fresh controller arrival).
    pub fn clear_controller_active(&self, controller_id: u16) {
        if let Some(bit) = 1u16.checked_shl(u32::from(controller_id)) {
            self.controller_active.fetch_and(!bit, Ordering::Relaxed);
        }
    }

    /// Records an admitted client input event if it represents real user activity.
    /// Repeated unchanged neutral controller snapshots (such as controller-arrival reports or
    /// idle Steam Controller HID polls) are suppressed while genuine transitions back to neutral
    /// still count as controller activity.
    pub fn record_input(
        &self,
        input: &rubylight_wire::input::Input,
        started: Instant,
        at: Instant,
    ) {
        if let rubylight_wire::input::Input::Arrival { id, .. } = input {
            // A fresh controller arriving in `id` starts neutral; clear any stale active bit
            // from an earlier pad disconnected while holding a button so its first neutral
            // snapshot does not falsely advance `last_input_ms_ago.controller`.
            self.clear_controller_active(u16::from(*id));
            return;
        }
        if let rubylight_wire::input::Input::Controller {
            id,
            buttons,
            left_trigger,
            right_trigger,
            sticks,
            ..
        } = input
        {
            let non_neutral =
                *buttons != 0 || *left_trigger != 0 || *right_trigger != 0 || *sticks != [0; 4];
            let bit = 1u16.checked_shl(u32::from(*id)).unwrap_or(0);
            if non_neutral {
                if bit != 0 {
                    self.controller_active.fetch_or(bit, Ordering::Relaxed);
                }
                self.record(InputKind::Controller, started, at);
            } else if bit != 0 {
                let prev = self.controller_active.fetch_and(!bit, Ordering::Relaxed);
                if prev & bit != 0 {
                    self.record(InputKind::Controller, started, at);
                }
            }
            return;
        }
        if let Some(kind) = InputKind::of(input) {
            self.record(kind, started, at);
        }
    }

    pub fn ms_ago(&self, started: Instant, now: Instant) -> LastInputMsAgo {
        let now_ms = now
            .saturating_duration_since(started)
            .as_millis()
            .min(u128::from(u64::MAX - 1)) as u64;
        let age = |slot: &AtomicU64| {
            let stored = slot.load(Ordering::Relaxed);
            (stored != 0).then(|| now_ms.saturating_sub(stored - 1))
        };
        LastInputMsAgo {
            keyboard: age(&self.keyboard),
            mouse: age(&self.mouse),
            touch: age(&self.touch),
            controller: age(&self.controller),
        }
    }
}
/// The most published stutter reports kept for [`Stats::stutter_recent`]. They are
/// kept by age; this bounds a burst of mode changes, which publish between the
/// five-second windows too.
pub const STUTTER_HISTORY: usize = 32;
/// The span of `stutter_recent` in the console's session info, the stream doctor's window.
pub const STUTTER_RECENT: Duration = Duration::from_secs(30);
/// Adds the report published `at` and forgets those the window no longer
/// needs: every report since [`STUTTER_RECENT`] ago stays, with the newest
/// one before it, up to [`STUTTER_HISTORY`].
fn keep_stutter(
    history: &mut std::collections::VecDeque<(
        Instant,
        butterpollo_media_policy::stutter_report::Report,
    )>,
    at: Instant,
    report: butterpollo_media_policy::stutter_report::Report,
) {
    history.push_back((at, report));
    while history.len() > STUTTER_HISTORY
        || history
            .get(1)
            .is_some_and(|(then, _)| at.saturating_duration_since(*then) >= STUTTER_RECENT)
    {
        history.pop_front();
    }
}
impl Stats {
    /// The video thread publishes its stutter totals after each window, so a
    /// reader never does the medians while holding the lock the send path
    /// records under.
    pub fn publish_stutter(&self, totals: &butterpollo_media_policy::stutter_report::Totals) {
        *self.stutter.lock().unwrap() = totals.clone();
        let report = totals.report();
        keep_stutter(
            &mut self.stutter_history.lock().unwrap(),
            Instant::now(),
            report,
        );
    }
    /// The stutter report of about the last `window`: the stream so far less
    /// the newest published report at least `window` old. A stream younger
    /// than that has its whole report; after a burst of mode changes filled the
    /// history, the oldest report kept stands in.
    pub fn stutter_recent(
        &self,
        period: Duration,
        window: Duration,
        now: Instant,
    ) -> butterpollo_media_policy::stutter_report::Report {
        self.stutter_since(&self.stutter_window().report(period), window, now)
    }
    /// `report`, the stream's report so far, less what it held `window` ago.
    pub fn stutter_since(
        &self,
        report: &butterpollo_media_policy::stutter_report::Report,
        window: Duration,
        now: Instant,
    ) -> butterpollo_media_policy::stutter_report::Report {
        let history = self.stutter_history.lock().unwrap();
        match history
            .iter()
            .rev()
            .find(|(at, _)| now.saturating_duration_since(*at) >= window)
        {
            Some((_, earlier)) => report.since(earlier),
            None if history.len() == STUTTER_HISTORY => report.since(&history[0].1),
            None => report.clone(),
        }
    }
    /// The stream's stutter report so far: the totals the video thread last
    /// published, plus the pictures it has not counted yet, copied under a
    /// canonical two-lock boundary (`stutter` before `performance`) so
    /// [`publish_stutter`](Self::publish_stutter) cannot advance `totals`
    /// between reading `uncounted_stutter()` and cloning `totals`. The medians
    /// and the JSON run after both locks are released, as
    /// [`Performance::window`](butterpollo_media_policy::performance::Performance::window)
    /// sorts after the same lock.
    pub fn stutter_window(&self) -> butterpollo_media_policy::performance::StutterWindow {
        let stutter = self.stutter.lock().unwrap();
        let totals = stutter.clone();
        let pictures = self
            .performance
            .lock()
            .unwrap()
            .uncounted_stutter()
            .collect();
        drop(stutter);
        butterpollo_media_policy::performance::StutterWindow::new(totals, pictures)
    }

    /// Reads live atomic counters into a [`rubylight_native_api::mcp_ipc::TelemetrySnapshot`]
    /// without acquiring any encode, send, or stats mutex.
    pub fn mcp_snapshot(
        &self,
        codec: &str,
        bitrate_kbps: u32,
        chroma_444: bool,
        hdr: bool,
    ) -> rubylight_native_api::mcp_ipc::TelemetrySnapshot {
        let started = Instant::now();
        let frames = self.frames.load(Ordering::Relaxed);
        let packets = self.packets.load(Ordering::Relaxed);
        let bytes = self.bytes.load(Ordering::Relaxed);
        let idr_requests = self.idr_requests.load(Ordering::Relaxed);
        let frames_lost_on_send = self.frames_lost_on_send.load(Ordering::Relaxed);
        let frames_replaced = self.frames_replaced.load(Ordering::Relaxed);
        let encode_ms = self.latency_us.load(Ordering::Relaxed) as f64 / 1_000.0;
        let pipeline = self.pipeline.counts(frames);
        let attempted = pipeline.output.saturating_add(frames_lost_on_send);
        let packet_loss_pct = if attempted == 0 {
            0.0
        } else {
            (frames_lost_on_send as f64 * 100.0) / (attempted as f64)
        };
        let elapsed_us = started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
        rubylight_native_api::mcp_ipc::TelemetrySnapshot {
            frames,
            packets,
            bytes,
            idr_requests,
            frames_lost_on_send,
            frames_replaced,
            fps: 0.0,
            capture_ms: 0.0,
            encode_ms,
            network_ms: 0.0,
            decode_ms: 0.0,
            present_ms: 0.0,
            pacing_variance_ms: 0.0,
            jitter_buffer_ms: 0.0,
            packet_loss_pct,
            bitrate_kbps,
            codec: codec.to_owned(),
            chroma_444,
            hdr,
            mcp_idle_overhead_us: elapsed_us,
        }
    }
}
impl<P, A> Session<P, A> {
    /// Records the timestamp of an admitted client input event without taking any lock.
    pub fn note_input(&self, input: &rubylight_wire::input::Input, at: Instant) {
        self.stats.last_input.record_input(input, self.started, at);
    }

    /// Clears a controller slot's tracked active state on host-synthesized disconnect/release
    /// without advancing `last_input_ms_ago`.
    pub fn clear_controller_active(&self, controller_id: u16) {
        self.stats.last_input.clear_controller_active(controller_id);
    }

    /// Milliseconds since each kind of client input was last admitted, or `None` if never seen.
    pub fn last_input_ms_ago(&self) -> LastInputMsAgo {
        self.stats.last_input.ms_ago(self.started, Instant::now())
    }

    /// Notes a new picture whose last packet was just handed to the socket: for a client
    /// that asked for host timing (0x5536) and for the host-side record. `rtp_timestamp` is
    /// the picture's RTP timestamp on the wire and `epoch` the media clock's start.
    pub fn record_sent(
        &self,
        wire_frame: u32,
        rtp_timestamp: u32,
        stamps: &butterpollo_media_policy::performance::Stamps,
        epoch: Instant,
    ) {
        #[cfg(target_os = "linux")]
        {
            self.client_refresh.sent(stamps.last_sent);
            self.limit_phase.lock().unwrap().sent(stamps.claimed);
        }
        self.host_timings.record(wire_frame, stamps, epoch);
        if let Some(sink) = &*self.timing_record.read().unwrap() {
            sink.record(butterpollo_media_policy::timing_record::Row::new(
                wire_frame,
                rtp_timestamp,
                stamps,
                epoch,
            ));
        }
    }
    /// The running counts behind the pipeline frame rates.
    pub fn pipeline_counts(&self) -> butterpollo_media_policy::pipeline_rates::Counts {
        self.stats
            .pipeline
            .counts(self.stats.frames.load(Ordering::Relaxed))
    }

    /// The console's pipeline frame rates; `None` until a window is complete.
    pub fn console_pipeline_rates(
        &self,
    ) -> Option<butterpollo_media_policy::pipeline_rates::PipelineRates> {
        let counts = self.pipeline_counts();
        self.stats
            .pipeline_console
            .lock()
            .unwrap()
            .sample(
                Instant::now(),
                counts,
                butterpollo_media_policy::pipeline_rates::CONSOLE_WINDOW,
            )
            .as_ref()
            .map(butterpollo_media_policy::pipeline_rates::PipelineRates::from)
    }
    /// Everything wrong with this stream now: its own warnings and those of the capture it
    /// shows, which another stream of the same display may share.
    pub fn warnings(&self) -> Vec<Warning> {
        let mut warnings = self.launch.warnings.snapshot();
        warnings.extend(self.capture_warnings.read().unwrap().snapshot());
        warnings
    }
    pub fn info(&self) -> serde_json::Value {
        let warnings = self.warnings();
        // The size and rate the stream runs at: the negotiated ones until the
        // client switches modes (0x5532). The rate is the one encoded, which
        // `limit_framerate` takes from the launch request; the stream
        // request's own rate is `requested_fps`.
        // Read both applied and requested modes together from `reconfigure` so
        // console snapshots stay consistent even if `reconfigure` is updated
        // directly (and avoid an extra lock on this cold path).
        let (mode, requested) = {
            let reconfigure = self.reconfigure.lock().unwrap();
            (reconfigure.applied(), reconfigure.current())
        };
        let fps = mode.fps_millihz.saturating_add(500) / 1000;
        let (width, height) = (mode.width, mode.height);
        // The size the display keeps: the client's request, which a host
        // `max_stream_resolution` cap leaves alone while it shrinks `width` and
        // `height`.
        let requested_fps =
            if mode == butterpollo_media_policy::reconfigure::Mode::applied(&self.config) {
                self.config.fps
            } else {
                fps
            };
        // Taken under the send path's lock and sorted after it is released. The
        // stutter report adds the window the video thread has not advanced yet,
        // from the totals it published and the pictures recorded since, so the
        // console reads this stream to its latest picture.
        let performance = {
            let performance = self.stats.performance.lock().unwrap();
            performance.window(Instant::now())
        };
        let performance = performance.snapshot();
        let stutter = self.stats.stutter_window().report(mode.period());
        // The last 30 seconds, as Nightjar's stream doctor reads them (`native::doctor`).
        let stutter_recent = self
            .stats
            .stutter_since(&stutter, STUTTER_RECENT, Instant::now())
            .snapshot();
        let stutter = stutter.snapshot();
        let mut session = serde_json::json!({"warnings":warnings,"encoder":*self.encoder.read().unwrap(),"uuid":self.launch.client.uuid,"device_name":self.launch.client.name,"width":width,"height":height,"display_width":requested.width,"display_height":requested.height,"fps":fps,"requested_fps":requested_fps,"video_format":self.config.codec,"hdr":self.hdr_active(),"vrr":self.config.vrr_low_latency,"encoder_bitrate_kbps":self.bitrate.load(Ordering::Relaxed),"link_rate":self.link_rate_snapshot(),"congestion":self.congestion_snapshot(),"packet_pacing":self.automatic_pacing.lock().unwrap().snapshot(),"fec_percent":self.fec_percent(),"pyrowave_minimum_kbps":(self.config.codec == 3).then(|| butterpollo_media_policy::link_rate::pyrowave_floor_kbps(&self.config)),"pyrowave_recommended_kbps":(self.config.codec == 3).then(|| butterpollo_media_policy::link_rate::pyrowave_recommended_kbps(&self.config)),"audio_channels":self.config.audio_channels,"state":if self.stopping(){"STOPPING"}else{"RUNNING"},"frames_sent":self.stats.frames.load(Ordering::Relaxed),"frames_replaced":self.stats.frames_replaced.load(Ordering::Relaxed),"packets_sent":self.stats.packets.load(Ordering::Relaxed),"bytes_sent":self.stats.bytes.load(Ordering::Relaxed),"idr_requests":self.stats.idr_requests.load(Ordering::Relaxed),"reference_invalidations":self.stats.reference_invalidations.load(Ordering::Relaxed),"send_loss_recoveries":self.stats.send_loss_recoveries.load(Ordering::Relaxed),"frames_lost_on_send":self.stats.frames_lost_on_send.load(Ordering::Relaxed),"keyframes_past_fec":self.stats.keyframes_past_fec.load(Ordering::Relaxed),"slice_delivery_overflows":self.stats.slice_delivery_overflows.load(Ordering::Relaxed),"encode_latency_ms":self.stats.latency_us.load(Ordering::Relaxed) as f64/1000.,"performance":performance,"stutter":stutter,"stutter_recent":stutter_recent,"pipeline_rates":self.console_pipeline_rates(),"uptime_seconds":self.started.elapsed().as_secs_f64(),"role":self.launch.role,"guest":self.launch.guest()});
        // Beside the macro: one more key passes `json!`'s recursion limit.
        session["chroma"] = self.config.chroma().into();
        session["bit_depth"] = self.config.bit_depth().into();
        session["last_input_ms_ago"] = serde_json::to_value(self.last_input_ms_ago()).unwrap();
        session
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use butterpollo_media_policy::stutter_report::{Picture, Stage, Totals};

    #[test]
    fn the_recent_report_leaves_out_what_came_before_the_window() {
        let stats = Stats::default();
        let period = Duration::from_millis(8);
        let usual = Picture::new(2_000, 1_000, 4_000, 500, 500);
        let mut totals = Totals::default();
        totals.add(&vec![usual; 30], period);
        let mut stalled = vec![usual; 30];
        stalled[3] = Picture::new(2_000, 1_000, 30_000, 500, 500);
        totals.add(&stalled, period);
        stats.publish_stutter(&totals);
        let window = Duration::from_secs(30);
        let young = stats.stutter_recent(period, window, Instant::now());
        assert_eq!(
            young.dominant(),
            Some(Stage::Encode),
            "a young stream has its whole report"
        );
        // The stall's window was published 35 seconds ago; a quiet one since.
        let stalled_at = stats.stutter_history.lock().unwrap()[0].0;
        totals.add(&vec![usual; 30], period);
        *stats.stutter.lock().unwrap() = totals.clone();
        let later = stats.stutter_recent(period, window, stalled_at + Duration::from_secs(35));
        assert_eq!((later.pictures(), later.late_pictures()), (30, 0));
        assert_eq!(later.dominant(), None, "the stall is older than the window");
        for _ in 0..STUTTER_HISTORY + 2 {
            stats.publish_stutter(&totals);
        }
        assert_eq!(stats.stutter_history.lock().unwrap().len(), STUTTER_HISTORY);
    }

    #[test]
    fn mode_changes_inside_the_window_keep_the_report_from_before_it() {
        let stats = Stats::default();
        let period = Duration::from_millis(8);
        let usual = Picture::new(2_000, 1_000, 4_000, 500, 500);
        let mut stalled = vec![usual; 30];
        stalled[3] = Picture::new(2_000, 1_000, 30_000, 500, 500);
        let mut totals = Totals::default();
        let start = Instant::now();
        let publish = |totals: &Totals, seconds: u64| {
            let at = start + Duration::from_secs(seconds);
            keep_stutter(
                &mut stats.stutter_history.lock().unwrap(),
                at,
                totals.report(),
            );
        };
        // A stall 60 seconds into a long stream, then quiet five-second windows
        // and two mode changes inside the last 30 seconds.
        totals.add(&stalled, period);
        publish(&totals, 60);
        for seconds in [65, 70, 75, 80, 85, 90, 92, 94, 95, 100, 105] {
            totals.add(&vec![usual; 30], period);
            publish(&totals, seconds);
        }
        let now = start + Duration::from_secs(106);
        let recent = stats.stutter_since(&totals.report(), STUTTER_RECENT, now);
        assert_eq!(
            recent.late_pictures(),
            0,
            "the stall is older than the window"
        );
        assert!(recent.pictures() > 0 && recent.pictures() < totals.report().pictures());
        assert!(stats.stutter_history.lock().unwrap().len() < STUTTER_HISTORY);
    }

    #[test]
    fn stutter_window_never_double_counts_across_publish_stutter() {
        use butterpollo_media_policy::performance::Stamps;
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicU64, Ordering},
        };

        let stats = Arc::new(Stats::default());
        let period = Duration::from_millis(8);
        let start = Instant::now();
        let make_stamps = |at: Instant| Stamps {
            presented: at,
            detected: at,
            acquired: at + Duration::from_micros(1_000),
            published: at + Duration::from_micros(1_020),
            claimed: at + Duration::from_micros(1_025),
            submitted: at + Duration::from_micros(1_325),
            ready: at + Duration::from_micros(1_325),
            encoded: at + Duration::from_micros(5_325),
            packetized: at + Duration::from_micros(5_335),
            prepared: at + Duration::from_micros(5_375),
            first_sent: at + Duration::from_micros(5_425),
            last_sent: at + Duration::from_micros(5_925),
            streamed: None,
        };

        let recorded = Arc::new(AtomicU64::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let writer_stats = stats.clone();
        let writer_recorded = recorded.clone();
        let writer_done = done.clone();
        let writer = std::thread::spawn(move || {
            let mut totals = Totals::default();
            for batch in 0..200u64 {
                {
                    let mut perf = writer_stats.performance.lock().unwrap();
                    for frame in 0..12u64 {
                        let at = start + Duration::from_millis(batch * 20 + frame);
                        perf.record_stages(&make_stamps(at), 0);
                        writer_recorded.fetch_add(1, Ordering::Release);
                    }
                }
                let pictures = writer_stats.performance.lock().unwrap().advance_stutter();
                if let Some(pictures) = pictures {
                    totals.add(&pictures, period);
                    writer_stats.publish_stutter(&totals);
                }
            }
            writer_done.store(true, Ordering::Release);
        });

        let mut max_seen = 0u64;
        while !done.load(Ordering::Acquire) {
            let seen = stats.stutter_window().report(period).pictures();
            let upper_after = recorded.load(Ordering::Acquire);
            assert!(
                seen <= upper_after,
                "stutter_window double-counted pictures: seen={seen}, upper_after={upper_after}"
            );
            max_seen = max_seen.max(seen);
            std::thread::yield_now();
        }
        writer.join().unwrap();
        let final_pictures = stats.stutter_window().report(period).pictures();
        assert_eq!(final_pictures, recorded.load(Ordering::Acquire));
        assert!(max_seen <= final_pictures);
    }

    #[test]
    fn mcp_snapshot_reads_atomics_without_taking_stats_locks() {
        let stats = Stats::default();
        stats.frames.store(120, Ordering::Relaxed);
        stats.packets.store(960, Ordering::Relaxed);
        stats.bytes.store(2_400_000, Ordering::Relaxed);
        stats.idr_requests.store(4, Ordering::Relaxed);
        stats.frames_lost_on_send.store(3, Ordering::Relaxed);
        stats.frames_replaced.store(7, Ordering::Relaxed);
        stats.latency_us.store(3_250, Ordering::Relaxed);
        stats.pipeline.captured(118, 125);
        stats.pipeline.submitted(false);

        // Hold every mutex on Stats while taking the snapshot to prove it is lock-free.
        let _perf = stats.performance.lock().unwrap();
        let _stutter = stats.stutter.lock().unwrap();
        let _history = stats.stutter_history.lock().unwrap();
        let _pipeline_console = stats.pipeline_console.lock().unwrap();
        let _input_latency = stats.input_latency.lock().unwrap();

        let snap = stats.mcp_snapshot("hevc", 45_000, true, false);
        assert_eq!(snap.frames, 120);
        assert_eq!(snap.packets, 960);
        assert_eq!(snap.bytes, 2_400_000);
        assert_eq!(snap.idr_requests, 4);
        assert_eq!(snap.frames_lost_on_send, 3);
        assert_eq!(snap.frames_replaced, 7);
        assert!((snap.encode_ms - 3.25).abs() < 1e-6);
        let expected_loss = (3.0 * 100.0) / 123.0;
        assert!((snap.packet_loss_pct - expected_loss).abs() < 1e-6);
        assert_eq!(snap.bitrate_kbps, 45_000);
        assert_eq!(snap.codec, "hevc");
        assert!(snap.chroma_444);
        assert!(!snap.hdr);
    }

    #[test]
    fn last_input_classifies_user_activity_and_ignores_telemetry_lock_free() {
        use rubylight_wire::input::{Contact, Input};

        assert_eq!(
            InputKind::of(&Input::Keyboard {
                key: 0x41,
                modifiers: 0,
                flags: 0,
                down: true,
            }),
            Some(InputKind::Keyboard)
        );
        assert_eq!(
            InputKind::of(&Input::Text("hi".into())),
            Some(InputKind::Keyboard)
        );
        assert_eq!(
            InputKind::of(&Input::Relative { x: 1, y: -1 }),
            Some(InputKind::Mouse)
        );
        assert_eq!(
            InputKind::of(&Input::Absolute {
                x: 10,
                y: 20,
                width: 1920,
                height: 1080,
            }),
            Some(InputKind::Mouse)
        );
        assert_eq!(
            InputKind::of(&Input::MouseButton {
                button: 1,
                down: true,
            }),
            Some(InputKind::Mouse)
        );
        assert_eq!(
            InputKind::of(&Input::Scroll {
                amount: 120,
                horizontal: false,
            }),
            Some(InputKind::Mouse)
        );
        assert_eq!(
            InputKind::of(&Input::Touchpad {
                frame: true,
                buttons: 0,
                width_mm: 100,
                height_mm: 60,
                contacts: [Contact {
                    event: 0,
                    id: 0,
                    x: 0.0,
                    y: 0.0,
                }; rubylight_wire::input::MAX_CONTACTS],
                contacts_len: 0,
            }),
            Some(InputKind::Mouse)
        );
        assert_eq!(
            InputKind::of(&Input::Touch {
                event: 1,
                id: 1,
                x: 0.5,
                y: 0.5,
                pressure: 1.0,
                major: 0.0,
                minor: 0.0,
                rotation: 0,
            }),
            Some(InputKind::Touch)
        );
        assert_eq!(
            InputKind::of(&Input::Pen {
                event: 1,
                tool: 1,
                buttons: 0,
                x: 0.5,
                y: 0.5,
                pressure: 1.0,
                rotation: 0,
                tilt: 0,
                roll: u16::MAX,
            }),
            Some(InputKind::Touch)
        );
        assert_eq!(
            InputKind::of(&Input::Controller {
                id: 0,
                active: 1,
                buttons: 0x1000,
                left_trigger: 0,
                right_trigger: 0,
                sticks: [0; 4],
            }),
            Some(InputKind::Controller)
        );
        assert_eq!(
            InputKind::of(&Input::ControllerTouch {
                id: 0,
                event: 1,
                touchpad: 0,
                pointer: 1,
                x: 0.5,
                y: 0.5,
                pressure: 1.0,
            }),
            Some(InputKind::Controller)
        );
        for non_activity in [
            Input::Arrival {
                id: 0,
                kind: 1,
                capabilities: 0,
                buttons: 0,
            },
            Input::Motion {
                id: 0,
                kind: 1,
                xyz: [0.0, -9.81, 0.0],
            },
            Input::Battery {
                id: 0,
                state: 1,
                percent: 90,
            },
            Input::Haptics(true),
        ] {
            assert_eq!(InputKind::of(&non_activity), None);
        }

        let stats = Stats::default();
        let started = Instant::now();
        // Hold every mutex on Stats to prove last_input recording and reads are lock-free.
        let _perf = stats.performance.lock().unwrap();
        let _stutter = stats.stutter.lock().unwrap();
        let _history = stats.stutter_history.lock().unwrap();
        let _pipeline_console = stats.pipeline_console.lock().unwrap();
        let _input_latency = stats.input_latency.lock().unwrap();

        assert_eq!(
            stats.last_input.ms_ago(started, started),
            LastInputMsAgo {
                keyboard: None,
                mouse: None,
                touch: None,
                controller: None,
            }
        );
        // Input at millisecond 0 is distinguished from never-received (None).
        stats
            .last_input
            .record(InputKind::Keyboard, started, started);
        stats.last_input.record(
            InputKind::Mouse,
            started,
            started + Duration::from_millis(860),
        );
        stats.last_input.record(
            InputKind::Controller,
            started,
            started + Duration::from_millis(1115),
        );
        // An older timestamp must not move the recorded instant backwards.
        stats.last_input.record(
            InputKind::Controller,
            started,
            started + Duration::from_millis(500),
        );

        let snap = stats
            .last_input
            .ms_ago(started, started + Duration::from_millis(1200));
        assert_eq!(
            snap,
            LastInputMsAgo {
                keyboard: Some(1200),
                mouse: Some(340),
                touch: None,
                controller: Some(85),
            }
        );
        let json = serde_json::to_value(snap).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "keyboard": 1200,
                "mouse": 340,
                "touch": null,
                "controller": 85
            })
        );
        // A reader sampling `now` slightly before a concurrent writer's stamp saturates at 0.
        assert_eq!(
            stats
                .last_input
                .ms_ago(started, started + Duration::from_millis(1000))
                .controller,
            Some(0)
        );
    }

    #[test]
    fn repeated_neutral_controller_snapshots_do_not_mask_inactivity() {
        use rubylight_wire::input::Input;

        let stats = Stats::default();
        let started = Instant::now();
        let neutral = |id: u16| Input::Controller {
            id,
            active: 0b11,
            buttons: 0,
            left_trigger: 0,
            right_trigger: 0,
            sticks: [0; 4],
        };
        let pressed = |id: u16| Input::Controller {
            id,
            active: 0b11,
            buttons: 0x1000,
            left_trigger: 0,
            right_trigger: 0,
            sticks: [0; 4],
        };

        // Arrival + repeated neutral reports leave controller activity unset (None).
        stats.last_input.record_input(
            &Input::Arrival {
                id: 0,
                kind: 1,
                capabilities: 0,
                buttons: 0,
            },
            started,
            started + Duration::from_millis(50),
        );
        stats
            .last_input
            .record_input(&neutral(0), started, started + Duration::from_millis(100));
        stats
            .last_input
            .record_input(&neutral(0), started, started + Duration::from_millis(500));
        assert_eq!(
            stats
                .last_input
                .ms_ago(started, started + Duration::from_millis(600))
                .controller,
            None
        );

        // A real press records activity; a neutral report on another already-idle slot does not.
        stats
            .last_input
            .record_input(&pressed(0), started, started + Duration::from_millis(700));
        stats
            .last_input
            .record_input(&neutral(1), started, started + Duration::from_millis(800));
        assert_eq!(
            stats
                .last_input
                .ms_ago(started, started + Duration::from_millis(900))
                .controller,
            Some(200)
        );

        // Releasing slot 0 back to neutral is genuine user input and advances the timestamp.
        stats
            .last_input
            .record_input(&neutral(0), started, started + Duration::from_millis(1000));
        assert_eq!(
            stats
                .last_input
                .ms_ago(started, started + Duration::from_millis(1050))
                .controller,
            Some(50)
        );

        // Subsequent idle neutral polls on slot 0 do not keep resetting inactivity.
        stats
            .last_input
            .record_input(&neutral(0), started, started + Duration::from_millis(1500));
        stats
            .last_input
            .record_input(&neutral(0), started, started + Duration::from_millis(2000));
        assert_eq!(
            stats
                .last_input
                .ms_ago(started, started + Duration::from_millis(2100))
                .controller,
            Some(1100)
        );

        // Slot reuse after disconnecting while held: clearing on disconnect or fresh arrival
        // must not advance the timestamp, and the new idle pad's neutral snapshot stays ignored.
        stats
            .last_input
            .record_input(&pressed(0), started, started + Duration::from_millis(2200));
        stats.last_input.clear_controller_active(0);
        stats
            .last_input
            .record_input(&neutral(0), started, started + Duration::from_millis(2500));
        assert_eq!(
            stats
                .last_input
                .ms_ago(started, started + Duration::from_millis(2600))
                .controller,
            Some(400)
        );
        // Same via Moonlight arrival without an explicit clear_controller_active call.
        stats
            .last_input
            .record_input(&pressed(0), started, started + Duration::from_millis(2700));
        stats.last_input.record_input(
            &Input::Arrival {
                id: 0,
                kind: 1,
                capabilities: 0,
                buttons: 0,
            },
            started,
            started + Duration::from_millis(2800),
        );
        stats
            .last_input
            .record_input(&neutral(0), started, started + Duration::from_millis(2900));
        assert_eq!(
            stats
                .last_input
                .ms_ago(started, started + Duration::from_millis(3000))
                .controller,
            Some(300)
        );
    }
}
