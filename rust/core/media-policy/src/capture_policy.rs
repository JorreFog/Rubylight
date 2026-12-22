//! Capture publication and idle-wait policy, independent of Windows/GPU APIs.
use std::time::{Duration, Instant};

/// Preserve short active polls and pending GPU handoffs. After 100 ms without
/// a frame, notifications can interrupt a longer wait; the 10 ms bound still
/// services helper commands, stop and device checks.
pub fn notification_wait_interval(idle: Duration, pending: bool, poll: Duration) -> Duration {
    if pending || idle < Duration::from_millis(100) {
        poll
    } else {
        poll.max(Duration::from_millis(10))
    }
}

/// Wait interval for capture backends that poll nonblocking and have no frame
/// signal (Desktop Duplication, AMD Direct): the recent-frame poll while frames
/// flow, then at most 1 ms once the source has been idle, so a new picture is
/// picked up on the next millisecond instead of being held back up to 10 ms by
/// [`notification_wait_interval`]. The 1 ms recheck still avoids the 2000 Hz
/// wakeups of an uncapped poll on a static desktop.
pub fn polling_wait_interval(idle: Duration, poll: Duration) -> Duration {
    notification_wait_interval(idle, false, poll).min(Duration::from_millis(1))
}

/// Wait interval for capture backends whose kernel event is signaled synchronously
/// on every published frame or cursor update (e.g. `idd-push`), where the event is
/// reset before reading. Sleeps up to 10 ms when nothing is pending so the capture
/// thread avoids empty 500 µs timer wakeups between frames while waking immediately
/// on the next frame arrival and still servicing stop/policy checks within 10 ms.
pub fn event_driven_wait_interval(pending: bool, poll: Duration) -> Duration {
    if pending {
        poll
    } else {
        poll.max(Duration::from_millis(10))
    }
}

/// How long a display's Windows Graphics Capture may deliver no picture while an
/// exclusive-fullscreen app is in front before Desktop Duplication takes over. Long enough
/// that a game leaving fullscreen, a mode change or a busy GPU is not mistaken for a
/// capture that cannot see the display, short enough that a frozen picture recovers on its
/// own.
pub const FULLSCREEN_STALL: Duration = Duration::from_secs(2);

/// How long an automatic stream stays on Desktop Duplication after an exclusive-fullscreen
/// app stops covering the display before returning to the configured capture backend.
pub const FULLSCREEN_EXIT: Duration = Duration::from_secs(2);

/// Whether a display stream moved to Desktop Duplication by the exclusive-fullscreen
/// fallback (`switched_to_duplication`) should return to `kind` (`"wgc"`).
///
/// On steady polling (`reopen_after_error == false`), wait [`FULLSCREEN_EXIT`] after Windows
/// reports that exclusive fullscreen ended or no longer covers the display so brief mode
/// transitions inside a fullscreen game do not flicker between backends. On capture
/// interruption recovery (`reopen_after_error == true`), return immediately once exclusive
/// fullscreen is neither active nor covering the display.
pub fn return_to_wgc_from_duplication(
    switched_to_duplication: bool,
    capture_backend: &str,
    kind: &str,
    exclusive_fullscreen: bool,
    in_front: InFront,
    exit_idle: Duration,
    reopen_after_error: bool,
) -> bool {
    if !switched_to_duplication || matches!(kind, "ddx" | "dxgi" | "dda") {
        return false;
    }
    if reopen_after_error {
        !exclusive_fullscreen && in_front != InFront::Covering
    } else {
        capture_backend == "ddx"
            && (!exclusive_fullscreen || in_front != InFront::Covering)
            && exit_idle >= FULLSCREEN_EXIT
    }
}

/// What sits in front of the streamed display, for [`duplication_for_fullscreen`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InFront {
    /// Nothing that can present: the desktop, one of Windows' own shell windows
    /// (Progman, WorkerW, Shell_TrayWnd), one of the host's own windows, or no foreground
    /// window at all (minimised, cloaked).
    Nothing,
    /// Another program's window that does not cover the whole display, or one whose
    /// bounds cannot be read.
    Partial,
    /// Another program's window that covers the whole display.
    Covering,
}

/// The Capture method values that name a backend, and are therefore the user's
/// own choice: every other value, unset or unrecognised, is Automatic.
const EXPLICIT_METHODS: [&str; 6] = ["wgc", "ddx", "dxgi", "dda", "idd-push", "amd"];

/// Whether the Capture method setting lets the host choose the backend: Automatic, which
/// an unset or unrecognised value stands in for (as the frame limiter resolves them). An
/// explicit method is the user's, including for the one-reconnect Windows Graphics
/// Capture against Desktop Duplication comparison, and is never overridden.
pub fn automatic_capture(capture: &str) -> bool {
    !EXPLICIT_METHODS.contains(&capture.trim().to_ascii_lowercase().as_str())
}

/// Whether a display's stream should move from Windows Graphics Capture to Desktop
/// Duplication. WGC reads the compositor's output, so an app in exclusive fullscreen (as
/// some games and emulators are) presents past it: the picture stops with no error while
/// the display keeps changing, and Desktop Duplication, which reads what the display
/// shows, captures it. Every one of these is required:
///
/// - the Capture method is Automatic (an explicit method stays),
/// - the open capture is WGC of the display itself, not of one app's window,
/// - it has sent no picture for [`FULLSCREEN_STALL`],
/// - another program's window covers the whole display, and
/// - Windows reports an exclusive-fullscreen app (`QUNS_RUNNING_D3D_FULL_SCREEN`).
///
/// A static desktop, a paused borderless game, a windowed app and a window target never
/// qualify, and neither does a stream whose user named a method.
pub fn duplication_for_fullscreen(
    automatic: bool,
    backend: &str,
    display: bool,
    idle: Duration,
    in_front: InFront,
    exclusive_fullscreen: bool,
) -> bool {
    automatic
        && backend == "wgc"
        && display
        && idle >= FULLSCREEN_STALL
        && in_front == InFront::Covering
        && exclusive_fullscreen
}

#[derive(Default)]
pub struct Intervals {
    last: Option<i64>,
    samples: [i64; 16],
    count: usize,
    next: usize,
}

/// Predict a nearby publication only after a stable source cadence is known.
/// A slow, irregular, restarted or already fresh source keeps the normal slot.
#[derive(Default)]
pub struct Freshness {
    last: Option<u64>,
    intervals: [u64; 16],
    delays: [u64; 16],
    count: usize,
    next: usize,
    median: Option<u64>,
    mean: Option<u64>,
    /// The mean interval between pictures over about a second, and how many
    /// it has seen: see `sustained_interval`.
    sustained: u64,
    sustained_count: u64,
    polling_window: Option<(u64, u64)>,
    /// The latest picture's first capture, and the intervals between the
    /// first captures of recent pictures: see `picture_interval`.
    picture: Option<u64>,
    pictures: [u64; 16],
    picture_count: usize,
    picture_next: usize,
    picture_median: Option<u64>,
    picture_mean: Option<u64>,
    /// The plain mean of `pictures` without pauses: see `recent_interval`.
    recent: Option<u64>,
    picture_late: Option<u64>,
    /// When the latest counted source picture was captured, and whether the
    /// latest observation counted as a new source picture (`new_source_picture`).
    source_picture: Option<u64>,
    new_source_picture: bool,
    /// The latest capture that changed the focus window, the first capture
    /// of its latest picture and the interval before that picture, and
    /// whether the latest capture only extends the focus window's latest
    /// picture: see `observe_focus`.
    focus_at: Option<u64>,
    focus_start: Option<u64>,
    focus_interval: Option<u64>,
    /// The first capture of the focus window's current run of pictures, each
    /// at most `FOCUS_ANIMATING` after the one before (`FOCUS_SUSTAINED`).
    focus_run: Option<u64>,
    extends: bool,
    /// Consecutive distinct-timestamp captures that fell inside `PICTURE_GAP`
    /// without extending an animating focus window. Once this reaches
    /// `STALE_PICTURE_RUN`, prior picture-interval statistics expire so
    /// switching from a capped cadence to uninterrupted sub-2-ms arrivals
    /// does not retain stale picture medians/means forever.
    same_picture_run: usize,
}
impl Freshness {
    /// A capture this soon after the previous one belongs to the same picture.
    const PICTURE_GAP: u64 = 2_000_000;
    /// Consecutive uninterrupted sub-`PICTURE_GAP` arrivals without a new
    /// picture boundary or background focus-extension after which stale
    /// picture-interval statistics expire. Above short WGC/cursor duplicate
    /// bursts (typically 1–4 rapid compositions) while expiring within ~8 ms
    /// once a source uncaps past 500 Hz.
    const STALE_PICTURE_RUN: usize = 8;
    /// The focus window animates while its pictures come at least this often
    /// and have come so for `FOCUS_SUSTAINED`; other windows' updates then
    /// extend its latest picture for twice its latest interval, and at least
    /// `FOCUS_LATE`: taken for pictures of their own from 50 ms on, a video
    /// beside a hitching game used up the credit of the frames that followed.
    const FOCUS_ANIMATING: u64 = 50_000_000;
    const FOCUS_LATE: u64 = 100_000_000;
    /// A window that repaints in short bursts (a terminal printing, a caret,
    /// a chat app) does not animate. Counted as animating from its second
    /// picture, such a window in front of the check's motion strip made the
    /// strip's updates wait for the static repeat: a 50 ms hold about every
    /// half second, 56.5 fps of 60 (rust/PERFORMANCE.md, November 20). A game
    /// or video presents without such pauses. A game that hitches is no
    /// stranger: a pause longer than `FOCUS_ANIMATING` takes eight times its
    /// length off the time the window has animated, of which at most
    /// `FOCUS_RUN` counts.
    const FOCUS_SUSTAINED: u64 = 500_000_000;
    const FOCUS_RUN: u64 = 4_000_000_000;
    /// Intervals `sustained_interval` averages over, and how many it needs.
    const SUSTAINED: u64 = 64;
    const SUSTAINED_MIN: u64 = 16;
    /// The median interval between pictures, once a few are known: a capture
    /// less than 2 ms after the previous one counts as part of its picture.
    /// WGC on a 240 Hz VRR display delivers each frame of a 120 Hz game with
    /// a second composition 0.1-1 ms later (and in some sessions another 3-4 ms
    /// later), so the capture intervals' median read 7 ms or as little as 3 ms
    /// for a game presenting every 8.3 ms. A later composition counts as a
    /// picture of its own: when many pictures have one, the median falls
    /// short of the game's interval and `late_picture_interval` still covers
    /// it. A 1000 Hz display is one long picture and has no picture interval.
    pub fn picture_interval(&self) -> Option<u64> {
        self.picture_median
    }
    /// The picture interval nearly all recent pictures arrived within: the
    /// second longest of the last 16. A game's frame times vary; a 120 Hz
    /// game's frames under VRR came 7.3 to 9.3 ms apart.
    pub fn late_picture_interval(&self) -> Option<u64> {
        self.picture_late
    }
    /// The mean interval between recent pictures. Next to `picture_interval`
    /// it tells a steady picture cadence from one alternating between two (a
    /// 240 Hz display showing a 160 fps game for one or two refreshes), where
    /// the mean of all captures cannot: a second composition of each picture
    /// halves that.
    pub fn picture_mean_interval(&self) -> Option<u64> {
        self.picture_mean
    }
    /// The mean of the recent picture intervals, a picture split in two (a
    /// third composition 2 ms or more after its start) counted once: two
    /// short neighbours that add up to the median within 1/8 are one
    /// picture, and a short one at either end of the history, whose other
    /// part may lie outside it, is left out. Any other short interval counts,
    /// so a source alternating between two cadences still shows.
    fn whole_picture_mean(&self, median: u64) -> Option<u64> {
        let len = self.pictures.len();
        let first = if self.picture_count < len {
            0
        } else {
            self.picture_next
        };
        let short = |interval: u64| interval < median - median / 4;
        let (mut sum, mut count) = (0u64, 0u64);
        // A short interval waiting for its neighbour, and whether it opened the history.
        let mut part: Option<(u64, bool)> = None;
        for i in 0..self.picture_count {
            let interval = self.pictures[(first + i) % len];
            if let Some((before, leading)) = part.take() {
                if short(interval) && (before + interval).abs_diff(median) <= median / 8 {
                    sum += before + interval;
                    count += 1;
                    continue;
                }
                if !leading {
                    sum += before;
                    count += 1;
                }
            }
            if short(interval) {
                part = Some((interval, i == 0));
            } else {
                sum += interval;
                count += 1;
            }
        }
        (count > 0).then(|| sum / count)
    }
    /// When the latest picture's first capture was presented.
    pub fn picture_start(&self) -> Option<u64> {
        self.picture
    }
    /// The median interval between recent source frames, once a few are known.
    /// The capture worker observes every frame, so this is the source cadence
    /// even when a consumer only looks at some of them.
    pub fn median_interval(&self) -> Option<u64> {
        self.median
    }
    /// The mean of the same intervals: the source's rate. A compositor that
    /// alternates between one and two refreshes per picture (4 and 8 ms on a
    /// 240 Hz display) has a median of either, but delivers about 160 frames a
    /// second either way.
    pub fn mean_interval(&self) -> Option<u64> {
        self.mean
    }
    /// The mean interval between the last 16 pictures while they came: without
    /// pauses (`FOCUS_ANIMATING`, and four times the median), one of which made
    /// a 120 fps game look slower than 60 for 16 pictures. Unlike
    /// `picture_mean_interval` it counts both parts of a split picture, which
    /// may as well be another window's update.
    pub fn recent_interval(&self) -> Option<u64> {
        self.recent
    }
    /// The same over about a second: each new picture weighs 1/64. A frame that
    /// came late and the early ones that caught up with it cancel out for good,
    /// where the last 16 look faster than the source is from when the late
    /// frame has left them until the early ones have. It survives a stall,
    /// after which a game usually goes on at the rate it had.
    pub fn sustained_interval(&self) -> Option<u64> {
        (self.sustained_count >= Self::SUSTAINED_MIN).then_some(self.sustained)
    }
    fn sustain(&mut self, interval: u64) {
        self.sustained_count = (self.sustained_count + 1).min(Self::SUSTAINED);
        let step = (interval as i64 - self.sustained as i64) / self.sustained_count as i64;
        self.sustained = self.sustained.saturating_add_signed(step);
    }
    /// Use a short polling window around one predicted publication. Once that
    /// window passes, a source that becomes static returns to the normal wait.
    pub fn poll_wait(&self, age: u64, normal: u64) -> u64 {
        let Some((early, late)) = self.polling_window else {
            return normal;
        };
        if age < early {
            normal.min(early - age)
        } else if age <= late {
            normal.min(100_000)
        } else {
            normal
        }
    }
    /// Whether the latest capture changed only pixels outside the focus window
    /// while that window kept changing (`observe_focus`), or shows the same
    /// composition again: it extends the latest picture instead of starting one.
    pub fn extends_picture(&self) -> bool {
        self.extends
    }
    /// Whether the latest observation counted as a new source picture for
    /// pipeline frame-rate reporting (`source_fps`).
    ///
    /// Like [`Self::picture_start`], this skips constant-rate repeats, updates
    /// outside an animating focus window, and a duplicate composition within
    /// `PICTURE_GAP` of the picture's start. Unlike `picture_start`, it bounds
    /// the merge window to `PICTURE_GAP` from the counted picture rather than
    /// chaining across `self.last`: a continuous >500 Hz capture (such as a
    /// 576 Hz or 1000 Hz virtual display, or uncapped Desktop Duplication)
    /// still leaves `picture_interval` as `None` for pacing, without collapsing
    /// `source_fps` to zero or random >2 ms jitter gaps.
    pub fn new_source_picture(&self) -> bool {
        self.new_source_picture
    }
    pub fn observe(&mut self, captured: u64, delay: u64) {
        self.observe_focus(captured, delay, None);
    }
    /// Observe a capture with both its focus-window classification and whether
    /// the captured desktop surface actually updated (`desktop_updated`). A
    /// pointer-only Desktop Duplication acquisition is no picture of the
    /// source: counted as one every 50 ms on a still desktop, it had the
    /// pointer wait for the next of them. `new_source_picture` still counts it
    /// there.
    pub fn observe_capture(
        &mut self,
        captured: u64,
        delay: u64,
        focus: Option<bool>,
        desktop_updated: bool,
    ) {
        if desktop_updated {
            return self.observe_focus(captured, delay, focus);
        }
        let since = |at: Option<u64>| at.map_or(u64::MAX, |at| captured.saturating_sub(at));
        self.extends = false;
        self.new_source_picture = since(self.picture) >= Self::FOCUS_ANIMATING
            && since(self.source_picture) >= Self::PICTURE_GAP;
        if self.new_source_picture {
            self.source_picture = Some(captured);
        }
    }
    /// Observe a capture and whether it changed the focus window (the
    /// foreground window): `None` when the capture cannot tell. A 60 Hz game
    /// window on the 240 Hz VRR desktop next to a window animating at the
    /// display rate (the Claude desktop app presented 245 times a second)
    /// arrived as five captures per game frame, each a picture of its own:
    /// claims at the stream rate drifted through the game's frames and took
    /// some of them twice and skipped as many. A capture that changed only
    /// other windows extends the focus window's picture while that window
    /// animates (`FOCUS_ANIMATING`, `FOCUS_SUSTAINED`), and so does one that
    /// cannot tell then (a pointer move); a still, slowly changing or bursty
    /// focus window (typing, a caret, a terminal printing) leaves every update
    /// a picture of its own, as without the distinction.
    pub fn observe_focus(&mut self, captured: u64, delay: u64, focus: Option<bool>) {
        let same_timestamp = self.last == Some(captured);
        let mut same_picture = self.record(captured, delay);
        self.extends = false;
        let animating = match (
            self.focus_at,
            self.focus_interval,
            self.focus_start,
            self.focus_run,
        ) {
            (Some(at), Some(interval), Some(start), Some(run)) => {
                interval <= Self::FOCUS_ANIMATING
                    && captured.saturating_sub(at) <= (2 * interval).max(Self::FOCUS_LATE)
                    && start.saturating_sub(run) >= Self::FOCUS_SUSTAINED
            }
            _ => false,
        };
        match focus {
            Some(true) => {
                // A focus change right after another window's update is new;
                // one soon after the focus window's last change is part of it.
                same_picture = self
                    .focus_at
                    .is_some_and(|at| captured.saturating_sub(at) < Self::PICTURE_GAP);
                if !same_picture {
                    self.focus_interval =
                        self.focus_start.map(|start| captured.saturating_sub(start));
                    if let Some(pause) = self
                        .focus_interval
                        .filter(|interval| *interval > Self::FOCUS_ANIMATING)
                    {
                        // Each pause costs the run eight times its length.
                        let run = self.focus_run.unwrap_or(captured);
                        let run = run.max(captured.saturating_sub(Self::FOCUS_RUN));
                        self.focus_run = Some((run + 8 * pause).min(captured));
                    } else if self.focus_interval.is_none() {
                        self.focus_run = Some(captured);
                    }
                    self.focus_start = Some(captured);
                }
                self.focus_at = Some(captured);
            }
            // While the focus window reports its changes, a composition
            // reporting none changed nothing but the cursor, which WGC draws
            // without a dirty region: it extends the picture too.
            Some(false) | None if self.picture.is_some() && animating => {
                same_picture = true;
                self.extends = true;
            }
            // Beside a window that does not animate, another one's change is a
            // picture of its own, however soon it comes.
            Some(false) => same_picture = same_timestamp,
            None => {}
        }
        self.extends |= same_timestamp && same_picture;
        let new_picture = !self.extends
            && (!same_picture
                || self
                    .source_picture
                    .is_none_or(|at| captured.saturating_sub(at) >= Self::PICTURE_GAP));
        self.new_source_picture = new_picture;
        if new_picture {
            self.source_picture = Some(captured);
        }
        self.published(captured, same_picture);
    }
    /// Record the interval since the previous publication, and whether the
    /// capture belongs to the previous picture. A second capture with the same
    /// timestamp is no publication of its own: beside a playing video, Windows
    /// 11 26H2 handed out each composition with a new game frame twice. Clears
    /// all history after a gap of half a second or more, and when time goes back.
    fn record(&mut self, captured: u64, delay: u64) -> bool {
        let mut same_picture = false;
        if let Some(previous) = self.last {
            let interval = captured.saturating_sub(previous);
            if captured == previous {
                same_picture = true;
            } else if captured > previous && interval <= 500_000_000 {
                self.intervals[self.next] = interval;
                self.delays[self.next] = delay;
                self.next = (self.next + 1) % self.intervals.len();
                self.count = (self.count + 1).min(self.intervals.len());
                same_picture = interval < Self::PICTURE_GAP;
            } else {
                self.count = 0;
                self.next = 0;
                self.picture = None;
                self.focus_at = None;
                self.focus_start = None;
                self.focus_interval = None;
                self.same_picture_run = 0;
                self.source_picture = None;
            }
        }
        same_picture
    }
    /// Account for one publication, once its picture is known.
    fn published(&mut self, captured: u64, same_picture: bool) {
        let same_timestamp = self.last == Some(captured);
        self.last = Some(captured);
        if !same_picture {
            self.same_picture_run = 0;
            match self.picture {
                // The composition's second capture, which has the focus change.
                Some(start) if captured == start => {}
                Some(start) if captured - start <= 500_000_000 => {
                    self.sustain(captured - start);
                    self.pictures[self.picture_next] = captured - start;
                    self.picture_next = (self.picture_next + 1) % self.pictures.len();
                    self.picture_count = (self.picture_count + 1).min(self.pictures.len());
                }
                _ => {
                    self.picture_count = 0;
                    self.picture_next = 0;
                }
            }
            self.picture = Some(captured);
            self.picture_median = None;
            self.picture_mean = None;
            self.picture_late = None;
            self.recent = None;
            if self.picture_count >= 4 {
                let mut pictures = self.pictures;
                pictures[..self.picture_count].sort_unstable();
                let median = pictures[self.picture_count / 2];
                let pause = (4 * median).max(Self::FOCUS_ANIMATING);
                let run = pictures[..self.picture_count].partition_point(|i| *i <= pause);
                self.recent = Some(pictures[..run].iter().sum::<u64>() / run as u64);
                self.picture_median = Some(median);
                self.picture_late = Some(pictures[self.picture_count * 7 / 8]);
                self.picture_mean = self.whole_picture_mean(median);
            }
        } else if self.extends {
            // A repeat says nothing about how fast captures come.
            if !same_timestamp {
                self.same_picture_run = 0;
            }
        } else {
            self.same_picture_run = self.same_picture_run.saturating_add(1);
            if self.same_picture_run >= Self::STALE_PICTURE_RUN {
                self.sustained_count = 0;
                self.picture = None;
                self.picture_count = 0;
                self.picture_next = 0;
                self.picture_median = None;
                self.picture_mean = None;
                self.picture_late = None;
                self.recent = None;
                self.focus_start = None;
                self.focus_interval = None;
                self.focus_run = None;
            }
        }
        // Polling reads the same history many times between frames. Recompute
        // its statistics only when that history changes, outside the wait loop.
        self.median = None;
        self.mean = None;
        self.polling_window = None;
        if self.count >= 4 {
            self.mean = Some(self.intervals[..self.count].iter().sum::<u64>() / self.count as u64);
            let mut intervals = self.intervals;
            intervals[..self.count].sort_unstable();
            let source = intervals[self.count / 2];
            self.median = Some(source);
            if self.count >= 8
                && source >= 3_000_000
                && intervals[0] >= source.saturating_mul(7) / 8
                && intervals[self.count - 1] <= source.saturating_mul(9) / 8
            {
                let mut delays = self.delays;
                delays[..self.count].sort_unstable();
                let expected = source.saturating_add(delays[(self.count - 1) / 10]);
                self.polling_window = Some((
                    expected.saturating_sub(1_000_000),
                    expected.saturating_add(500_000),
                ));
            }
        }
    }
}
impl Intervals {
    pub fn observe(&mut self, now: i64) -> i64 {
        if let Some(previous) = self.last {
            let period = now - previous;
            if (1..=500_000_000).contains(&period) {
                self.samples[self.next] = period;
                self.next = (self.next + 1) % self.samples.len();
                self.count = (self.count + 1).min(self.samples.len());
            }
        }
        self.last = Some(now);
        if self.count < 4 {
            return 0;
        }
        let mut sorted = self.samples;
        sorted[..self.count].sort_unstable();
        sorted[self.count / 2]
    }
}
/// Where the slot that was due at `due` counts from when it was filled at
/// `now`: `due` itself while the fill was less than a period late (the next
/// slot stays on the grid), `now` otherwise, or when filled before `due`.
pub fn grid_next(due: Instant, now: Instant, period: Duration) -> Instant {
    if now >= due && now - due < period {
        due
    } else {
        now
    }
}

/// Defer a copy only when a newer composition can precede the same encode slot.
/// The deadline preserves a lone update if the source becomes static.
pub fn publication_deadline(
    period: i64,
    now: i64,
    composition: i64,
    last_publish: i64,
) -> Option<i64> {
    if period <= 0 || composition <= 0 || composition.saturating_mul(5) > period.saturating_mul(3) {
        return None;
    }
    let next = if now < 0 {
        0
    } else {
        (now / period + 1).saturating_mul(period)
    };
    let previous = next - period;
    if now - previous < 6_000_000 && last_publish <= previous - period {
        return None;
    }
    if now.saturating_add(composition).saturating_add(200_000) > next {
        return None;
    }
    let deadline = next - 250_000;
    (deadline > now).then_some(deadline)
}
/// The focus window's bounds `window` in the pixels of the captured display
/// `display`, both [left, top, right, bottom] in desktop coordinates: `None`
/// when the window does not cover any of the display.
pub fn focus_on_display(window: [i32; 4], display: [i32; 4]) -> Option<[i32; 4]> {
    let left = window[0].max(display[0]);
    let top = window[1].max(display[1]);
    let right = window[2].min(display[2]);
    let bottom = window[3].min(display[3]);
    (left < right && top < bottom).then(|| {
        [
            left - display[0],
            top - display[1],
            right - display[0],
            bottom - display[1],
        ]
    })
}
/// The focus (foreground) window on the captured display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FocusWindow {
    /// Which window it is: another one has frames of its own to learn.
    pub id: usize,
    /// [left, top, right, bottom] in the display's pixels (`focus_on_display`).
    pub bounds: [i32; 4],
}
/// Tells the focus window's own frames from changes of something else on the
/// display, for `Freshness::observe_focus`, by the rectangles Windows reports
/// for each composition.
///
/// A change beside the window is never its frame. A change inside it can still
/// be another window's: a video, a chat or an overlay on top of a full-screen
/// game. A game presents its whole picture, a window on top changes only its own
/// part, so a composition is judged by the share of the focus window it changed
/// against the share that window's own frames change (`usual`). It is another
/// window's only while all of this holds, and the focus window's otherwise:
///
/// - it changed at most 3/8 of the usual share,
/// - usual frames have come without a pause for `Freshness::FOCUS_SUSTAINED`,
/// - such small changes came between them, so they come in addition to the
///   window's frames and not instead of them (`BESIDE`),
/// - no change lay between a small one and a usual one lately (`MIXED`), as with
///   a game that redraws now less and now more of its window.
///
/// The usual share is learned rather than taken as the whole window: a
/// letterboxed game or a video player leaves the bars alone, a title bar does not
/// change, and Windows may leave out what a window on top covers.
///
/// A capture without rectangles (WGC before Windows 11 24H2, the virtual display
/// driver) stays unlabelled. The game's present events (`present_timing`) cannot
/// stand in for them: they tell when the game asked for a frame to be shown, not
/// when its GPU finished it, a refresh or more later. "No present since the last
/// capture" would then be said of many captures that do have a new frame.
#[derive(Debug, Default)]
pub struct FocusFrames {
    /// The window the rest was learned from, and its size.
    window: Option<(usize, i32, i32)>,
    /// The largest share its frames changed in the current run, in 1/`WHOLE`.
    usual: u32,
    /// The first and the latest usual frame of the current run.
    run: Option<(Instant, Instant)>,
    /// Usual frames that followed a small change, up to `BESIDE`.
    beside: u32,
    /// Whether a small change came since the latest usual frame.
    small: bool,
    /// The latest change between a small and a usual one.
    mixed: Option<Instant>,
    /// The share the latest composition changed, for the trace.
    share: u32,
}
impl FocusFrames {
    /// A share of the whole window.
    pub const WHOLE: u32 = 1024;
    /// How often a small change must have come before a usual frame.
    const BESIDE: u32 = 3;
    /// How long a change between small and usual keeps every change the window's.
    const MIXED: Duration = Duration::from_secs(1);
    /// More rectangles than this inside the window count as its own frame,
    /// without working out what they cover.
    const RECTANGLES: usize = 16;
    /// The pause that ends a run of usual frames, as `Freshness` judges a pause,
    /// but at most half a second: what a window's frames change is soon learned
    /// again, and may be different after a pause.
    fn pause(run: Duration) -> Duration {
        (run / 8).clamp(
            Duration::from_nanos(Freshness::FOCUS_ANIMATING),
            Duration::from_millis(500),
        )
    }
    /// Whether the composition seen at `now` with the changed rectangles `dirty`
    /// has a new frame of the focus window. `None` without a focus window on the
    /// display or without rectangles: the composition cannot tell.
    pub fn observe(
        &mut self,
        now: Instant,
        dirty: &[[i32; 4]],
        focus: Option<FocusWindow>,
    ) -> Option<bool> {
        let focus = focus?;
        if dirty.is_empty() {
            return None;
        }
        let size = |low: usize, high: usize| focus.bounds[high] - focus.bounds[low];
        let window = Some((focus.id, size(0, 2), size(1, 3)));
        if self.window != window {
            *self = Self {
                window,
                ..Default::default()
            };
        }
        let Some(share) = changed_share(dirty, focus.bounds) else {
            return Some(true);
        };
        self.share = share;
        if share == 0 {
            return Some(false);
        }
        if self
            .run
            .is_some_and(|(first, last)| now - last > Self::pause(last - first))
        {
            self.run = None;
            self.usual = 0;
        }
        if share * 8 <= self.usual * 3 {
            self.small = true;
            let steady = self.run.is_some_and(|(first, last)| {
                last - first >= Duration::from_nanos(Freshness::FOCUS_SUSTAINED)
            });
            let apart = self.mixed.is_none_or(|at| now - at >= Self::MIXED);
            return Some(!(steady && apart && self.beside >= Self::BESIDE));
        }
        if share * 2 <= self.usual {
            self.mixed = Some(now);
            return Some(true);
        }
        match self.run {
            Some((first, _)) if share < self.usual * 2 => {
                self.run = Some((first, now));
                self.usual = self.usual.max(share);
                self.beside = (self.beside + u32::from(self.small)).min(Self::BESIDE);
            }
            // The window's first frame, or one next to which all before it were small.
            _ => {
                self.run = Some((now, now));
                self.usual = share;
                self.beside = 0;
            }
        }
        self.small = false;
        Some(true)
    }
    /// `observe` for a capture that hands over the pointer on its own (Desktop
    /// Duplication): a desktop update without rectangles is no pointer move there,
    /// but a change Windows did not name, and counts as the focus window's.
    pub fn observe_update(
        &mut self,
        now: Instant,
        dirty: &[[i32; 4]],
        focus: Option<FocusWindow>,
    ) -> Option<bool> {
        if dirty.is_empty() {
            return focus.map(|_| true);
        }
        self.observe(now, dirty, focus)
    }
    /// The share of the focus window the latest composition changed and the
    /// share its own frames usually change, in 1/`WHOLE`, for the trace.
    pub fn shares(&self) -> (u32, u32) {
        (self.share, self.usual)
    }
}
/// How much of `window` the rectangles `dirty` cover together, in
/// 1/`FocusFrames::WHOLE`, and at least 1 when they touch it. `None` when more
/// than `FocusFrames::RECTANGLES` of them do.
fn changed_share(dirty: &[[i32; 4]], window: [i32; 4]) -> Option<u32> {
    let mut inside = [[0; 4]; FocusFrames::RECTANGLES];
    let mut count = 0;
    for rect in dirty {
        let rect = [
            rect[0].max(window[0]),
            rect[1].max(window[1]),
            rect[2].min(window[2]),
            rect[3].min(window[3]),
        ];
        if rect == window {
            return Some(FocusFrames::WHOLE);
        }
        if rect[0] < rect[2] && rect[1] < rect[3] {
            *inside.get_mut(count)? = rect;
            count += 1;
        }
    }
    let inside = &inside[..count];
    // In bands between the rectangles' upper and lower edges, so that what two
    // of them share counts once.
    let mut area = 0i64;
    let mut top = window[1];
    while top < window[3] {
        let edges = inside.iter().flat_map(|rect| [rect[1], rect[3]]);
        let bottom = edges.filter(|y| *y > top).min().unwrap_or(window[3]);
        let band = || inside.iter().filter(|r| r[1] <= top && top < r[3]);
        let mut left = window[0];
        while let Some(start) = band().filter(|r| r[2] > left).map(|r| r[0].max(left)).min() {
            let reached = band().filter(|r| r[0] <= start).map(|r| r[2]).max();
            let right = reached.unwrap_or(window[2]);
            area += i64::from(right - start) * i64::from(bottom - top);
            left = right;
        }
        top = bottom;
    }
    let whole = i64::from(window[2] - window[0]) * i64::from(window[3] - window[1]);
    let share = area * i64::from(FocusFrames::WHOLE) / whole.max(1);
    Some((share as u32).max(u32::from(count > 0)))
}
/// The focus label of compositions published as one picture (a capture
/// drops older ones for the newest): a change of the focus window in any of
/// them is a change of the picture.
pub fn merge_focus(earlier: Option<bool>, later: Option<bool>) -> Option<bool> {
    match (earlier, later) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), _) | (_, Some(false)) => Some(false),
        _ => None,
    }
}
/// A cursor publication can replace a new desktop in the capture slot
/// before this stream sees it. Only a known desktop already submitted by
/// this consumer is safe to treat as unchanged (idd-push and duplication).
pub fn desktop_changed(desktop_updated: bool, origin: u64, submitted_origin: u64) -> bool {
    desktop_updated || origin == 0 || origin != submitted_origin
}

/// Whether `idd-push` may opt into `rubylight-vdisplay` hardware cursor separation based on
/// static config (`client_cursor` enabled).
pub fn idd_hardware_cursor(config: &butterpollo_config::config::Config) -> bool {
    config.boolean("client_cursor", true)
}

/// Whether an active `idd-push` stream should keep VDD hardware cursor separation armed.
///
/// Always `true` whenever the driver advertises `CAP_HARDWARE_CURSOR` (matching Desktop
/// Duplication `ddx`): streams that keep the OS cursor in video (Trackpad, WebOS, Void Link,
/// ungrabbed Desktop) composite `image.cursor` directly in the GPU/CPU encoder with HDR
/// white-level scaling instead of dynamically disarming the driver mid-stream (`#222`,
/// `nightjar#262`, `nightjar#278`, `#216`).
#[must_use]
pub const fn idd_hardware_cursor_for_stream(
    _config_client_cursor: bool,
    _client_cursor_active: bool,
    _frame_warp_active: bool,
) -> bool {
    true
}
#[cfg(test)]
mod tests;

#[cfg(test)]
mod stale_picture_tests {
    use super::*;
    use crate::phase_sync::PhaseSync;
    use rubylight_protocol::phase_lock::{PhaseLock, Report};

    const SIXTY_NS: u64 = 16_666_667;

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
    fn short_sub_gap_duplicate_bursts_preserve_picture_cadence() {
        let mut cadence = Freshness::default();
        let mut at = 1_000_000_000u64;
        for frame in 0..30u64 {
            at += SIXTY_NS;
            cadence.observe(at, 100_000);
            // Inject short bursts of 2–4 rapid duplicate/sub-frame compositions
            // (0.3 ms apart) after establishing 60 Hz history.
            if frame >= 15 {
                let burst = 2 + (frame % 3); // 2, 3, or 4 sub-2-ms arrivals
                for k in 1..=burst {
                    cadence.observe(at + k * 300_000, 100_000);
                }
            }
            if frame >= 6 {
                assert_eq!(cadence.picture_start(), Some(at), "frame {frame}");
                assert_eq!(cadence.picture_interval(), Some(SIXTY_NS), "frame {frame}");
                assert_eq!(
                    cadence.picture_mean_interval(),
                    Some(SIXTY_NS),
                    "frame {frame}"
                );
            }
        }
    }

    #[test]
    fn background_focus_extension_does_not_expire_focus_picture_cadence() {
        let ms = 1_000_000u64;
        let mut cadence = Freshness::default();
        // Establish an animating 60 Hz focus window for >500 ms.
        for frame in 0..40u64 {
            cadence.observe_focus((1000 + 16 * frame) * ms, 100_000, Some(true));
        }
        let anchor = cadence.picture_start();
        assert_eq!(cadence.picture_interval(), Some(16 * ms));
        // Even 12 rapid background updates (1 ms apart) while extending the focus
        // picture must not expire the focus window's 60 Hz picture statistics.
        for offset in 1..=12u64 {
            cadence.observe_focus((1000 + 16 * 39 + offset) * ms, 100_000, Some(false));
            assert!(cadence.extends_picture());
            assert_eq!(cadence.picture_start(), anchor);
            assert_eq!(cadence.picture_interval(), Some(16 * ms));
            assert_eq!(cadence.picture_mean_interval(), Some(16 * ms));
        }
    }

    #[test]
    fn fixed_grid_phase_lock_exits_stand_aside_when_capped_60hz_uncaps_to_1ms_arrivals() {
        let sixty = Duration::from_nanos(SIXTY_NS);
        let margin = PhaseLock::DEFAULT_MARGIN_NS as i32;
        let early = (SIXTY_NS / 2) as i32;

        for focus in [None, Some(true)] {
            let mut now = Instant::now();
            let mut cadence = Freshness::default();
            let mut sync = PhaseSync::default();
            sync.on_payload(now, &report(SIXTY_NS as u32, early));

            // 1) 60 Hz capped gameplay establishes 60 Hz picture statistics and puts
            // Fixed Grid Phase Lock into stand-aside.
            let mut ts = 1_000_000_000u64;
            for frame in 0..45u64 {
                ts += SIXTY_NS;
                cadence.observe_focus(ts, 100_000, focus);
                let (picture, mean) = PhaseSync::grid_source_cadence(
                    cadence.picture_interval().map(Duration::from_nanos),
                    cadence.picture_mean_interval().map(Duration::from_nanos),
                    cadence.median_interval().map(Duration::from_nanos),
                    cadence.mean_interval().map(Duration::from_nanos),
                );
                sync.set_grid_source(picture, mean, sixty);
                if frame % 30 == 0 {
                    now += Duration::from_millis(500);
                    sync.on_payload(now, &report(SIXTY_NS as u32, early));
                }
                let _ = sync.interval(now, sixty);
            }
            assert_eq!(cadence.picture_interval(), Some(SIXTY_NS));
            assert_eq!(cadence.picture_mean_interval(), Some(SIXTY_NS));
            assert!(
                sync.standing_aside(),
                "focus={focus:?}: 60 Hz capped source must stand aside"
            );
            assert_eq!(sync.interval(now, sixty), None);

            // 2) Source uncaps to uninterrupted 1 ms (1000 Hz) arrivals. Feed 16
            // captures per 60 Hz stream frame, just like an uncapped source sampled
            // on a 60 Hz Fixed Grid.
            let mut exited_stand_aside = false;
            for stream_frame in 0..140u32 {
                for _ in 0..16u64 {
                    ts += 1_000_000;
                    cadence.observe_focus(ts, 100_000, focus);
                }
                // After the first 16 uncapped 1 ms captures, stale 60 Hz picture stats
                // must have expired and raw capture cadence must fall back to 1 ms.
                assert_eq!(
                    cadence.picture_interval(),
                    None,
                    "focus={focus:?} stream_frame={stream_frame}"
                );
                assert_eq!(
                    cadence.picture_mean_interval(),
                    None,
                    "focus={focus:?} stream_frame={stream_frame}"
                );
                let (picture, mean) = PhaseSync::grid_source_cadence(
                    cadence.picture_interval().map(Duration::from_nanos),
                    cadence.picture_mean_interval().map(Duration::from_nanos),
                    cadence.median_interval().map(Duration::from_nanos),
                    cadence.mean_interval().map(Duration::from_nanos),
                );
                assert_eq!(
                    (picture, mean),
                    (
                        Some(Duration::from_millis(1)),
                        Some(Duration::from_millis(1))
                    ),
                    "focus={focus:?} stream_frame={stream_frame}"
                );
                sync.set_grid_source(picture, mean, sixty);
                if stream_frame % 30 == 0 {
                    now += Duration::from_millis(500);
                    sync.on_payload(now, &report(SIXTY_NS as u32, margin));
                }
                let _ = sync.interval(now, sixty);
                if !sync.standing_aside() {
                    exited_stand_aside = true;
                }
            }
            assert!(
                exited_stand_aside && !sync.standing_aside(),
                "focus={focus:?}: Phase Lock must exit stand-aside after uncapping to 1 ms arrivals"
            );
            // Next client report relocks cleanly at nominal 60 Hz without carried-over drift.
            now += Duration::from_millis(500);
            sync.on_payload(now, &report(SIXTY_NS as u32, margin));
            assert_eq!(sync.interval(now, sixty), Some(sixty));

            // 3) Re-capping back to 60 Hz re-learns clean 60 Hz picture intervals
            // (no huge stale gap from pre-uncap) and re-enters stand-aside cleanly.
            for frame in 0..45u64 {
                ts += SIXTY_NS;
                cadence.observe_focus(ts, 100_000, focus);
                let (picture, mean) = PhaseSync::grid_source_cadence(
                    cadence.picture_interval().map(Duration::from_nanos),
                    cadence.picture_mean_interval().map(Duration::from_nanos),
                    cadence.median_interval().map(Duration::from_nanos),
                    cadence.mean_interval().map(Duration::from_nanos),
                );
                sync.set_grid_source(picture, mean, sixty);
                if frame % 30 == 0 {
                    now += Duration::from_millis(500);
                    sync.on_payload(now, &report(SIXTY_NS as u32, early));
                }
                let _ = sync.interval(now, sixty);
            }
            assert_eq!(cadence.picture_interval(), Some(SIXTY_NS));
            assert!(
                sync.standing_aside(),
                "focus={focus:?}: re-capping to 60 Hz must re-enter stand-aside"
            );
        }
    }
}
