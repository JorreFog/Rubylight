//! Phase lock with a client: frames are captured at the client's exact refresh
//! period and at a phase that gets them there just before its display latch.
//!
//! The client sends a [`Report`] about every 500 ms (control message 0x5530).
//! [`PhaseSync`] keeps the [`PhaseLock`] from `rubylight-protocol` and lets it
//! go when the reports stop, so a client that stops reporting falls back to the
//! host's own stream period.
use rubylight_protocol::phase_lock::{PhaseLock, Report};
use std::time::{Duration, Instant};

pub use rubylight_protocol::phase_lock::REPORT_MESSAGE_TYPE;

#[derive(Default)]
pub struct PhaseSync {
    lock: PhaseLock,
    last_report: Option<Instant>,
    logged_at: Option<Instant>,
    /// Source pictures per stream frame while frames move a picture at a time
    /// ([`Self::set_source`]).
    pictures: Option<i64>,
    /// Candidate value of `pictures` currently accumulating consecutive votes.
    pictures_candidate: Option<Option<i64>>,
    /// Frames in a row whose source agreed with `pictures_candidate`.
    votes: u32,
    /// The source presents at the stream rate or slower ([`Self::set_source`],
    /// [`Self::set_grid_source`]), so a frame the lock holds can only age.
    at_rate: bool,
    /// Frames in a row whose source disagreed with `at_rate`.
    at_rate_votes: u32,
    /// The last [`Self::standing_aside`] state reported, for logging a change once.
    aside_reported: bool,
    /// [`Self::interval`] stood aside on its last call.
    aside: bool,
    /// When `true`, incoming reports are ignored and no phase-locked interval is
    /// emitted so toggling `phase_lock` off mid-stream never accumulates `trim_ns`.
    disabled: bool,
    /// Resends since the client's last report, and when the latest went out
    /// ([`Self::resent`]).
    resends: u32,
    resent_at: Option<Instant>,
}

impl PhaseSync {
    /// Without a report for this long, the client is no longer locked.
    pub const TIMEOUT: Duration = Duration::from_secs(3);
    /// How far back the frames of a report go.
    const REPORT_SPAN: Duration = Duration::from_millis(500);
    /// How often the applied interval is logged.
    const LOG_PERIOD: Duration = Duration::from_secs(10);
    /// Frames in a row a changed source takes to change how frames move.
    const SOURCE_FRAMES: u32 = 30;
    /// Frames in a row a source that left the stream rate takes to bring the lock back, so a
    /// game or desktop near the threshold does not restart the lock again and again.
    const LEAVE_RATE_FRAMES: u32 = 4 * Self::SOURCE_FRAMES;

    /// Whether phase lock is currently enabled for this stream.
    pub fn enabled(&self) -> bool {
        !self.disabled
    }

    /// Enables or disables phase lock mid-stream. Any transition resets the
    /// filter so reports arriving while disabled never accumulate `trim_ns`
    /// and re-enabling starts clean from the next client report.
    pub fn set_enabled(&mut self, enabled: bool) {
        let disabled = !enabled;
        if self.disabled != disabled {
            self.disabled = disabled;
            self.reset();
        }
    }

    /// True when `payload` is a client's explicit release sentinel (`Report::RELEASE`), sent when
    /// switching back to active VRR/ARR so the host restores non-phase-locked pacing immediately
    /// instead of waiting for [`Self::TIMEOUT`].
    pub fn is_release(payload: &[u8]) -> bool {
        Report::is_release(payload)
    }

    /// Releases the active phase lock immediately while keeping the observed source step mode.
    pub fn release(&mut self) {
        self.lock.reset_filter();
        self.last_report = None;
        self.logged_at = None;
        self.aside = false;
    }

    /// An unchanged picture was sent again at `now`, at a time of its own
    /// (`StillRefresh`) and not at one the lock gave. The client reports only
    /// while pictures keep coming, so the lock does not run out on a still one.
    pub fn resent(&mut self, now: Instant) {
        self.resends = self.resends.saturating_add(1);
        self.resent_at = Some(now);
        self.expire(now);
        if let Some(at) = &mut self.last_report {
            *at = now;
        }
    }

    /// Applies a report payload. Returns the report, or `None` when disabled, released, or malformed.
    ///
    /// A report that is more than an eighth resends keeps the lock but teaches it nothing:
    /// their phase is that of the picture they repeat. Learned from, half a minute of a
    /// blinking caret left the next pictures that moved anywhere in the refresh for seconds.
    pub fn on_payload(&mut self, now: Instant, payload: &[u8]) -> Option<Report> {
        if self.disabled {
            return None;
        }
        if Report::is_release(payload) {
            self.release();
            return None;
        }
        let report = Report::decode(payload)?;
        self.expire(now);
        self.last_report = Some(now);
        let resends = std::mem::take(&mut self.resends);
        let recent = self
            .resent_at
            .is_some_and(|at| now.saturating_duration_since(at) < Self::REPORT_SPAN);
        if !recent || resends.saturating_mul(8) <= u32::from(report.frames) {
            self.lock.on_report(&report);
        }
        Some(report)
    }

    /// True while reports keep arriving.
    pub fn locked(&mut self, now: Instant) -> bool {
        self.expire(now);
        self.lock.locked()
    }

    fn duration_ns(duration: Duration) -> i64 {
        i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX)
    }

    /// Classifies whether an observed source cadence is at or below the stream rate
    /// (`mean * 64 >= nominal * 63`). Returns `None` when no valid picture cadence is known.
    fn classify_at_rate(
        picture: Option<Duration>,
        mean: Option<Duration>,
        nominal: Duration,
    ) -> Option<bool> {
        let nominal = Self::duration_ns(nominal);
        let picture = Self::duration_ns(picture?);
        let mean = Self::duration_ns(mean?);
        (picture > 0 && nominal > 0).then(|| mean.saturating_mul(64) >= nominal.saturating_mul(63))
    }

    fn vote_at_rate(&mut self, at_rate: bool) {
        if at_rate == self.at_rate {
            self.at_rate_votes = 0;
        } else {
            self.at_rate_votes += 1;
            let needed = if at_rate {
                Self::SOURCE_FRAMES
            } else {
                Self::LEAVE_RATE_FRAMES
            };
            if self.at_rate_votes >= needed {
                self.at_rate = at_rate;
                self.at_rate_votes = 0;
            }
        }
    }

    /// Resolves the observed source picture interval and mean for Fixed Grid Phase Lock.
    ///
    /// Prefers `Freshness`'s picture-level median and mean (`picture_interval`, `picture_mean`),
    /// which collapse duplicate WGC compositions less than 2 ms apart into one picture. When both
    /// are `None` solely because a continuous >500 Hz source delivers every capture within the
    /// 2 ms picture gap, falls back to the raw capture `source_interval` and `source_rate` so
    /// ultra-high-rate uncapped content can exit stand-aside cleanly.
    pub fn grid_source_cadence(
        picture_interval: Option<Duration>,
        picture_mean: Option<Duration>,
        source_interval: Option<Duration>,
        source_rate: Option<Duration>,
    ) -> (Option<Duration>, Option<Duration>) {
        if picture_interval.is_some() || picture_mean.is_some() {
            return (picture_interval, picture_mean);
        }
        const PICTURE_GAP: Duration = Duration::from_millis(2);
        match (source_interval, source_rate) {
            (Some(interval), Some(rate))
                if !interval.is_zero()
                    && !rate.is_zero()
                    && interval < PICTURE_GAP
                    && rate < PICTURE_GAP =>
            {
                (Some(interval), Some(rate))
            }
            _ => (None, None),
        }
    }

    /// The source's median (`picture`) and mean (`mean`) interval between pictures while the
    /// host claims frames as the source presents them (arrival pacing). Call once per frame,
    /// before [`Self::interval`]. For Fixed Grid pacing, call [`Self::set_grid_source`] instead
    /// so discrete `2x`/`3x` picture stepping stays disabled while source-rate stand-aside
    /// remains active.
    ///
    /// The arrival pacer claims a frame at least 3/4 of a stream interval (`nominal`) after
    /// the last, so with 2 or 3 pictures per stream frame (a 120 fps game at 60 fps) the host
    /// never takes the picture before the one it takes: frames move a picture later or not at
    /// all ([`PhaseLock::set_step`]). Anything else, such as 144 fps content at 60 fps, moves
    /// by any amount. A changed source takes [`Self::SOURCE_FRAMES`] frames in a row to
    /// change that, so a median between two picture intervals does not flip it.
    pub fn set_source(
        &mut self,
        picture: Option<Duration>,
        mean: Option<Duration>,
        nominal: Duration,
    ) {
        let nominal_ns = Self::duration_ns(nominal);
        let fits = match (picture.map(Self::duration_ns), mean.map(Self::duration_ns)) {
            (Some(picture), Some(mean))
                if picture > 0 && (mean - picture).abs() <= picture / 16 =>
            {
                let pictures = nominal_ns.saturating_add(picture / 2) / picture;
                ((2..=3).contains(&pictures)
                    && (pictures * picture - nominal_ns).abs() <= nominal_ns / 32)
                    .then_some(pictures)
            }
            _ => None,
        };
        if fits == self.pictures {
            self.pictures_candidate = None;
            self.votes = 0;
        } else if self.pictures_candidate == Some(fits) {
            self.votes += 1;
            if self.votes >= Self::SOURCE_FRAMES {
                self.pictures = fits;
                self.pictures_candidate = None;
                self.votes = 0;
            }
        } else {
            self.pictures_candidate = Some(fits);
            self.votes = 1;
        }
        match self.pictures {
            Some(pictures) => self
                .lock
                .set_step_with_max(nominal_ns / pictures, pictures - 1),
            None => self.lock.set_step(0),
        }
        // A mean within 1/64 of a stream interval or longer: no more pictures than frames, so
        // the host has no newer picture to wait for, as with a game capped at the stream rate
        // (its mean reads the cap to a few ppm) or slower. Not the median: the capture reads a
        // capped game's median fast (8.0 ms at 120 fps, or 13.9 ms for 60 fps on a 144 Hz
        // desktop, which delivers its pictures 13.9 and 20.8 ms apart), and reads a 125-137 fps
        // game at 120 fps, whose spare pictures let the lock take a newer one, as slow as that.
        let at_rate = Self::classify_at_rate(picture, mean, nominal).unwrap_or(false);
        self.vote_at_rate(at_rate);
    }

    /// Updates source-rate awareness for Fixed Grid pacing.
    ///
    /// Fixed Grid captures on its own schedule rather than claiming on arrival, so discrete
    /// `2x`/`3x` picture stepping stays disabled (`step_ns = 0`) and faster or uncapped
    /// sources retain smooth continuous Phase Lock steering and clock-drift trim. When a
    /// steady source presents at or below the stream rate (`mean * 64 >= nominal * 63`),
    /// Phase Lock stands aside after [`Self::SOURCE_FRAMES`] consecutive frames (and needs
    /// [`Self::LEAVE_RATE_FRAMES`] consecutive faster frames to steer again), letting Fixed
    /// Grid align cleanly to frame readiness without fighting the game's frame limiter.
    ///
    /// Unknown cadence (`None`, e.g. after a static desktop idle gap) holds the current
    /// stand-aside state steady and clears partial transition votes so static menus never
    /// flap Phase Lock on or off. Call on fresh desktop frames before [`Self::interval`].
    pub fn set_grid_source(
        &mut self,
        picture: Option<Duration>,
        mean: Option<Duration>,
        nominal: Duration,
    ) {
        self.pictures = None;
        self.pictures_candidate = None;
        self.votes = 0;
        self.lock.set_step(0);
        match Self::classify_at_rate(picture, mean, nominal) {
            Some(at_rate) => self.vote_at_rate(at_rate),
            None => self.at_rate_votes = 0,
        }
    }

    /// Active discrete source-picture interval when Phase Lock is operating in discrete-step
    /// mode (`2x` or `3x` source pictures per stream frame), or `None` in continuous mode.
    pub fn step_interval(&self) -> Option<Duration> {
        let step_ns = self.lock.step_ns();
        (step_ns > 0).then(|| Duration::from_nanos(step_ns as u64))
    }

    /// True while the lock stands aside for a source at the stream rate or slower
    /// ([`Self::interval`]): such a frame can only age when held, so the lock
    /// always stands aside for it.
    pub fn standing_aside(&self) -> bool {
        self.at_rate && self.lock.locked()
    }

    /// The new [`Self::standing_aside`] state when it changed since the last call, for logging.
    /// `None` without a lock: one that comes back after a still picture as it was did not change.
    pub fn aside_changed(&mut self) -> Option<bool> {
        let aside = self.lock.locked().then_some(self.at_rate)?;
        (std::mem::replace(&mut self.aside_reported, aside) != aside).then_some(aside)
    }

    /// Interval from the frame captured now to the next one while locked: a whole number
    /// of client refreshes with the phase correction. `None` without a lock, so a client
    /// that never reports (stock Moonlight, older Rubylight) keeps the host's pacing
    /// untouched, and `None` when the stream rate is not a whole number of client
    /// refreshes (120 fps to a 60 Hz phone, 90 fps to 120 Hz), so the rate the user chose
    /// stays. Call once per frame.
    ///
    /// `None` as well while a source presents at the stream rate or slower (under arrival
    /// pacing via [`Self::set_source`] or fixed grid via [`Self::set_grid_source`]): the host
    /// cannot take such a frame earlier, only hold it, and the client's refresh drifts against
    /// the game's clock, so the hold grew until the game skipped a frame. A Shield TV streaming
    /// a game capped at 60 fps held frames up to 12 ms, and the game's present to the TV's
    /// render took 76-79 ms at the median while it held against 68 ms while it didn't, with half
    /// the display gaps (0.03-0.18% of frames against 0.07-0.33%). Without Phase Lock holding
    /// it, such a frame waits at the client instead, for the same refresh at best.
    ///
    /// The lock keeps taking reports while it stands aside, and its correction follows a
    /// phase error it no longer steers (to its clamp, a 1% rate error, within seconds): when
    /// it steers again it starts over, locking on the next report.
    pub fn interval(&mut self, now: Instant, nominal: Duration) -> Option<Duration> {
        if self.disabled {
            return None;
        }
        self.expire(now);
        let aside = self.standing_aside();
        if std::mem::replace(&mut self.aside, aside) && !aside {
            self.lock.reset_filter();
        }
        if aside {
            return None;
        }
        let client_ns = self.lock.period_ns().filter(|&period| period > 0)?;
        let nominal_ns = i64::try_from(nominal.as_nanos()).unwrap_or(i64::MAX);
        // Client refreshes per stream frame: 2 for 60 fps on a 120 Hz phone. Keep the match
        // within 0.2% (2000 ppm) so fractional broadcast rates (59.94/60, 119.88/120,
        // 239.76/240, 359.64/360, 479.52/480: 0.1%) still lock with 2x margin, while an explicit
        // 1-fps-below-refresh cap (59 on 60/59.94 up through 359 on 359.64/360 and 479 on
        // 479.52/480) is not overridden back up to the panel's refresh rate.
        let refreshes = nominal_ns.saturating_add(client_ns / 2) / client_ns;
        let locked_ns = refreshes.saturating_mul(client_ns);
        if refreshes < 1 || (locked_ns - nominal_ns).abs() > nominal_ns / 500 {
            return None;
        }
        let expected_fps = 1_000_000_000_i64.saturating_add(locked_ns / 2) / locked_ns;
        if expected_fps >= 2 {
            let cap_below_ns = 1_000_000_000_i64 / (expected_fps - 1);
            if (nominal_ns - cap_below_ns).abs() < (nominal_ns - locked_ns).abs() {
                return None;
            }
        }
        let interval = self.lock.next_interval_ns(nominal_ns) + (refreshes - 1) * client_ns;
        // Never less than half or more than twice the nominal period.
        let interval = interval.clamp(nominal_ns / 2, nominal_ns.saturating_mul(2));
        Some(Duration::from_nanos(interval.max(1) as u64))
    }

    /// Lets the lock go at once, as when the stream's rate changes; the client's
    /// next reports lock it again.
    pub fn reset(&mut self) {
        self.lock.reset();
        self.last_report = None;
        self.logged_at = None;
        self.pictures = None;
        self.pictures_candidate = None;
        self.votes = 0;
        self.at_rate = false;
        self.at_rate_votes = 0;
        self.aside_reported = false;
        self.aside = false;
    }

    /// True while the client's reports keep arriving, locked or about to lock again.
    pub fn reporting(&mut self, now: Instant) -> bool {
        self.expire(now);
        self.last_report.is_some()
    }

    /// True about once every ten seconds while locked, for logging the applied interval.
    pub fn log_due(&mut self, now: Instant) -> bool {
        self.expire(now);
        if !self.lock.locked() || self.logged_at.is_some_and(|at| now < at + Self::LOG_PERIOD) {
            return false;
        }
        self.logged_at = Some(now);
        true
    }

    fn expire(&mut self, now: Instant) {
        if self
            .last_report
            .is_some_and(|at| now.saturating_duration_since(at) >= Self::TIMEOUT)
        {
            self.lock.reset_filter();
            self.last_report = None;
            self.logged_at = None;
            self.aside = false;
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod grid_source_tests {
    use super::*;

    const SIXTY_NS: u64 = 16_666_667;
    const CAPPED_59_997_NS: u64 = 16_667_500;

    fn report(period_ns: u32, lead_ns: i32) -> [u8; 16] {
        Report {
            frames: 30,
            period_ns,
            lead_ns,
            spread_ns: 200_000,
        }
        .encode()
    }

    #[test]
    fn fixed_grid_59_997_fps_capped_source_stands_aside_after_hysteresis() {
        let now = Instant::now();
        let sixty = Duration::from_nanos(SIXTY_NS);
        let capped = Duration::from_nanos(CAPPED_59_997_NS);
        let early = (SIXTY_NS / 2) as i32;

        let mut sync = PhaseSync::default();
        sync.on_payload(now, &report(SIXTY_NS as u32, early));

        for frame in 1..PhaseSync::SOURCE_FRAMES {
            sync.set_grid_source(Some(capped), Some(capped), sixty);
            assert!(
                !sync.standing_aside(),
                "must hold hysteresis on frame {frame}"
            );
            assert!(
                sync.interval(now, sixty).unwrap() > sixty,
                "must keep steering until SOURCE_FRAMES on frame {frame}"
            );
        }

        sync.set_grid_source(Some(capped), Some(capped), sixty);
        assert!(sync.standing_aside());
        assert_eq!(sync.interval(now, sixty), None);
        assert_eq!(sync.aside_changed(), Some(true));
        assert_eq!(sync.aside_changed(), None);

        // Slower games (50 fps, 30 fps) and 60 fps on a 144 Hz desktop (fast median,
        // 60 fps mean) also stand aside cleanly on Fixed Grid.
        for (picture_ns, mean_ns) in [
            (20_000_000, 20_000_000),
            (33_333_333, 33_333_333),
            (13_888_889, SIXTY_NS),
        ] {
            let mut other = PhaseSync::default();
            other.on_payload(now, &report(SIXTY_NS as u32, early));
            for _ in 0..PhaseSync::SOURCE_FRAMES {
                other.set_grid_source(
                    Some(Duration::from_nanos(picture_ns)),
                    Some(Duration::from_nanos(mean_ns)),
                    sixty,
                );
            }
            assert!(other.standing_aside(), "({picture_ns}, {mean_ns})");
            assert_eq!(other.interval(now, sixty), None);
        }
    }

    #[test]
    fn fixed_grid_uncapped_and_2x_3x_sources_stay_locked_in_continuous_mode() {
        let now = Instant::now();
        let sixty = Duration::from_nanos(SIXTY_NS);

        // 120 fps (2x), 144 fps, 180 fps (3x), and 240 fps (4x) on 60 Hz Fixed Grid must all
        // stay locked with continuous steering (`step_interval() == None`), smoothly pulling
        // earlier when below margin instead of jumping a full source picture later.
        for source_ns in [8_333_333u64, 6_944_444, 5_555_556, 4_166_667] {
            let source = Duration::from_nanos(source_ns);
            let mut sync = PhaseSync::default();
            for _ in 0..200 {
                sync.set_grid_source(Some(source), Some(source), sixty);
            }
            assert!(!sync.standing_aside(), "source_ns={source_ns}");
            assert_eq!(sync.step_interval(), None, "source_ns={source_ns}");
            sync.on_payload(now, &report(SIXTY_NS as u32, 0));
            let interval = sync
                .interval(now, sixty)
                .expect("faster source on Fixed Grid must remain locked");
            assert!(
                interval < sixty - Duration::from_nanos(250_000)
                    && sixty - interval <= Duration::from_nanos(300_000),
                "source_ns={source_ns} must steer continuously earlier with active trim (MAX_STEP_NS + trim): {interval:?}"
            );
        }

        // 120 fps (2x) game on 60 Hz Fixed Grid streaming to a 120 Hz client (`period = 8.33 ms`):
        // continuous mode keeps steering instead of hitting `phase_step == 0` dead-zone.
        let mut phone_120 = PhaseSync::default();
        let pic_120 = Duration::from_nanos(8_333_333);
        for _ in 0..60 {
            phone_120.set_grid_source(Some(pic_120), Some(pic_120), sixty);
        }
        phone_120.on_payload(now, &report(8_333_333, 0));
        let interval = phone_120
            .interval(now, sixty)
            .expect("120 fps source on 60 fps Fixed Grid to 120 Hz client must stay locked");
        assert!(
            interval < sixty,
            "120 Hz client must steer earlier instead of idling on phase_step == 0: {interval:?}"
        );
        assert_eq!(phone_120.step_interval(), None);
    }

    #[test]
    fn fixed_grid_transitions_across_uncapped_capped_uncapped_and_static_without_flapping() {
        let mut now = Instant::now();
        let sixty = Duration::from_nanos(SIXTY_NS);
        let uncapped = Duration::from_nanos(5_555_556); // 180 fps
        let capped = Duration::from_nanos(CAPPED_59_997_NS);
        let margin = PhaseLock::DEFAULT_MARGIN_NS as i32;
        let early = (SIXTY_NS / 2) as i32;

        let mut sync = PhaseSync::default();
        sync.on_payload(now, &report(SIXTY_NS as u32, margin));

        // 1) Uncapped 180 fps: actively locked.
        for _ in 0..60 {
            sync.set_grid_source(Some(uncapped), Some(uncapped), sixty);
            assert!(sync.interval(now, sixty).is_some());
        }
        assert!(!sync.standing_aside());
        assert_eq!(sync.aside_changed(), None);

        // 2) Brief 10-frame dip to 59.997 fps does not trigger stand-aside.
        for _ in 0..10 {
            sync.set_grid_source(Some(capped), Some(capped), sixty);
            assert!(sync.interval(now, sixty).is_some());
        }
        sync.set_grid_source(Some(uncapped), Some(uncapped), sixty);
        assert!(!sync.standing_aside());

        // 3) Sustained 59.997 fps -> stands aside after exactly SOURCE_FRAMES.
        for _ in 1..PhaseSync::SOURCE_FRAMES {
            sync.set_grid_source(Some(capped), Some(capped), sixty);
            assert!(sync.interval(now, sixty).is_some());
        }
        sync.set_grid_source(Some(capped), Some(capped), sixty);
        assert!(sync.standing_aside());
        assert_eq!(sync.interval(now, sixty), None);
        assert_eq!(sync.aside_changed(), Some(true));

        // 4) Static desktop / pause menu while standing aside: both omitted repeat ticks and
        // unknown `(None, None)` updates (e.g. 1 Hz cursor blink after >500 ms idle) hold
        // stand-aside steady with zero flapping while drifted reports keep arriving.
        for i in 0..300u32 {
            if i % 30 == 0 {
                now += Duration::from_millis(500);
                sync.on_payload(now, &report(SIXTY_NS as u32, early));
            }
            if i % 60 == 0 {
                sync.set_grid_source(None, None, sixty);
            }
            assert!(sync.standing_aside(), "static tick {i} must not flap");
            assert_eq!(sync.interval(now, sixty), None);
            assert_eq!(sync.aside_changed(), None);
        }

        // 5) Brief 40-frame burst of 180 fps followed by capped frames does not exit stand-aside.
        for _ in 0..40 {
            sync.set_grid_source(Some(uncapped), Some(uncapped), sixty);
            assert_eq!(sync.interval(now, sixty), None);
        }
        sync.set_grid_source(Some(capped), Some(capped), sixty);
        assert!(sync.standing_aside());
        assert_eq!(sync.aside_changed(), None);

        // 6) Sustained 180 fps for LEAVE_RATE_FRAMES exits stand-aside and resets filter cleanly.
        for _ in 1..PhaseSync::LEAVE_RATE_FRAMES {
            sync.set_grid_source(Some(uncapped), Some(uncapped), sixty);
            assert_eq!(sync.interval(now, sixty), None);
        }
        assert_eq!(sync.aside_changed(), None);
        sync.set_grid_source(Some(uncapped), Some(uncapped), sixty);
        assert_eq!(
            sync.interval(now, sixty),
            None,
            "transition frame resets filter before relocking on the next report"
        );
        assert_eq!(sync.aside_changed(), None);
        assert!(sync.reporting(now));
        sync.on_payload(now, &report(SIXTY_NS as u32, margin));
        assert_eq!(sync.aside_changed(), Some(false));
        assert_eq!(
            sync.interval(now, sixty),
            Some(sixty),
            "re-locked filter must start with zero carried-over trim"
        );

        // 7) Static desktop while locked after uncapped gameplay holds lock steady (zero flapping).
        for i in 0..300u32 {
            if i % 30 == 0 {
                now += Duration::from_millis(500);
                sync.on_payload(now, &report(SIXTY_NS as u32, margin));
            }
            if i % 60 == 0 {
                sync.set_grid_source(None, None, sixty);
            }
            assert!(!sync.standing_aside(), "locked static tick {i}");
            assert_eq!(sync.interval(now, sixty), Some(sixty));
            assert_eq!(sync.aside_changed(), None);
        }

        // 8) Continuous >500 Hz capture (`picture = None, mean = None`, raw capture < 2 ms)
        // resolves via `grid_source_cadence` so ultra-high-rate uncapped sources still exit
        // stand-aside, whereas slower raw capture intervals (e.g. WGC duplicate compositions)
        // stay `None`.
        let sub_2ms = Duration::from_micros(1_667);
        assert_eq!(
            PhaseSync::grid_source_cadence(None, None, Some(sub_2ms), Some(sub_2ms)),
            (Some(sub_2ms), Some(sub_2ms))
        );
        assert_eq!(
            PhaseSync::grid_source_cadence(
                None,
                None,
                Some(Duration::from_micros(8_333)),
                Some(Duration::from_micros(8_333))
            ),
            (None, None)
        );
        assert_eq!(
            PhaseSync::grid_source_cadence(None, None, Some(Duration::ZERO), Some(sub_2ms)),
            (None, None)
        );
        for _ in 0..PhaseSync::SOURCE_FRAMES {
            sync.set_grid_source(Some(capped), Some(capped), sixty);
        }
        assert!(sync.standing_aside());
        assert_eq!(sync.interval(now, sixty), None);
        let (pic, mean) = PhaseSync::grid_source_cadence(None, None, Some(sub_2ms), Some(sub_2ms));
        for _ in 0..PhaseSync::LEAVE_RATE_FRAMES {
            sync.set_grid_source(pic, mean, sixty);
        }
        assert!(!sync.standing_aside());
    }
}
