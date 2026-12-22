//! Per-session FEC configuration, feedback handling, and sizing.
use super::*;

/// Ordinary-frame FEC share on a wired LAN when nobody set
/// `fec_percentage`: half the 20 % default a lossy wireless or remote route
/// keeps. Recovery frames still floor at the configured share.
pub(super) const WIRED_LAN_DEFAULT_PERCENT: usize = 10;

#[derive(Default)]
pub(super) struct FeedbackPath {
    pub(super) previous_frame: Option<u32>,
    pub(super) roamed: bool,
    pub(super) roamed_at: Option<Instant>,
    pub(super) passed_boundary: bool,
    last_report: Option<u32>,
}

#[derive(Clone, Copy)]
pub(super) struct WholePayloadCache {
    revision: u64,
    ceiling: usize,
    slice: usize,
    minimum: usize,
    fresh: bool,
    settled: bool,
    limit: usize,
}

fn parse_gf16_fec_status(payload: &[u8]) -> Option<rubylight_wire::fec_status::Status> {
    use rubylight_wire::fec_status::Status;
    if payload.len() != Status::BYTES {
        return None;
    }
    let word = |offset| u16::from_be_bytes([payload[offset], payload[offset + 1]]);
    let frame = u32::from_be_bytes(payload[..4].try_into().ok()?);
    let highest_received = word(4);
    let next_contiguous = word(6);
    let missing_before_highest = word(8);
    let data = word(10);
    let parity = word(12);
    let received_data = word(14);
    let received_parity = word(16);
    let percentage = payload[18];
    let block = payload[19];
    let blocks = payload[20];
    if !(1..=4).contains(&blocks) || block >= blocks || data == 0 {
        return None;
    }
    if received_data > data || received_parity > parity {
        return None;
    }
    let total = u32::from(data) + u32::from(parity);
    let received = u32::from(received_data) + u32::from(received_parity);
    if u32::from(missing_before_highest) > total - received {
        return None;
    }
    let seq_span = u32::from(
        highest_received
            .wrapping_add(1)
            .wrapping_sub(next_contiguous),
    );
    if seq_span > total {
        return None;
    }
    Some(Status {
        frame,
        highest_received,
        next_contiguous,
        missing_before_highest,
        data,
        parity,
        received_data,
        received_parity,
        percentage,
        block,
        blocks,
    })
}

fn block_from_status(
    status: &rubylight_wire::fec_status::Status,
) -> butterpollo_media_policy::performance::Block {
    use butterpollo_media_policy::performance::Block;
    if status.received_data == status.data {
        Block::Clean
    } else if u32::from(status.received_data) + u32::from(status.received_parity)
        >= u32::from(status.data)
    {
        Block::Recovered {
            lost: status.data - status.received_data,
            data: status.data,
        }
    } else {
        Block::Unrecoverable
    }
}

fn gf16_performance_surrogate(
    status: &rubylight_wire::fec_status::Status,
) -> rubylight_wire::fec_status::Status {
    use butterpollo_media_policy::performance::Block;
    use rubylight_wire::fec_status::Status;
    match block_from_status(status) {
        Block::Unrecoverable => {
            let missing = status.missing_before_highest.min(1023);
            let received_data = 1023u16 - missing.max(1);
            Status {
                frame: status.frame,
                highest_received: 0,
                next_contiguous: 0,
                missing_before_highest: missing,
                data: 1023,
                parity: 0,
                received_data,
                received_parity: 0,
                percentage: 0,
                block: status.block,
                blocks: status.blocks,
            }
        }
        Block::Recovered { lost, .. } => {
            let lost = lost.clamp(1, 127);
            let missing = status.missing_before_highest.min(127);
            Status {
                frame: status.frame,
                highest_received: 0,
                next_contiguous: 0,
                missing_before_highest: missing,
                data: 127,
                parity: 127,
                received_data: 127 - lost,
                received_parity: lost,
                percentage: 100,
                block: status.block,
                blocks: status.blocks,
            }
        }
        Block::Clean => {
            if status.missing_before_highest == 0 {
                Status {
                    frame: status.frame,
                    highest_received: 0,
                    next_contiguous: 0,
                    missing_before_highest: 0,
                    data: 1023,
                    parity: 0,
                    received_data: 1023,
                    received_parity: 0,
                    percentage: 0,
                    block: status.block,
                    blocks: status.blocks,
                }
            } else {
                let missing = status.missing_before_highest.min(127);
                Status {
                    frame: status.frame,
                    highest_received: 0,
                    next_contiguous: 0,
                    missing_before_highest: missing,
                    data: 127,
                    parity: 127,
                    received_data: 127,
                    received_parity: 127 - missing,
                    percentage: 100,
                    block: status.block,
                    blocks: status.blocks,
                }
            }
        }
    }
}

impl<P, A> Session<P, A> {
    pub(super) fn parse_fec_status_bytes(
        &self,
        payload: &[u8],
    ) -> Option<(
        rubylight_wire::fec_status::Status,
        Option<[u8; rubylight_wire::fec_status::Status::BYTES]>,
    )> {
        if let Ok(status) = rubylight_wire::fec_status::Status::parse(payload) {
            return Some((status, None));
        }
        if !self.config.fec_gf16 {
            return None;
        }
        let status = parse_gf16_fec_status(payload)?;
        let surrogate = gf16_performance_surrogate(&status).encode();
        Some((status, Some(surrogate)))
    }

    pub fn record_fec_status(&self, payload: &[u8]) {
        let last_sent = self
            .stats
            .video_frame
            .load(Ordering::Acquire)
            .checked_sub(1)
            .map(|v| v as u32);
        let Some((status, surrogate)) = self.parse_fec_status_bytes(payload) else {
            let _ = self
                .stats
                .performance
                .lock()
                .unwrap()
                .record_fec_status(payload, last_sent);
            return;
        };
        // The performance window deliberately accepts recent out-of-order
        // blocks. Fence the old path before any controller sees such a block.
        let path = self.fec_report_sync.lock().unwrap();
        if path
            .previous_frame
            .is_some_and(|last| (status.frame.wrapping_sub(last) as i32) <= 0)
        {
            return;
        }
        let perf_payload = surrogate.as_ref().map_or(payload, |s| s.as_slice());
        let perf_block = self
            .stats
            .performance
            .lock()
            .unwrap()
            .record_fec_status(perf_payload, last_sent);
        if let Some(perf_block) = perf_block {
            let block = if surrogate.is_some() {
                block_from_status(&status)
            } else {
                perf_block
            };
            // Preserve block telemetry but never count a host-abandoned frame
            // as network evidence (including repaired blocks and audio loss).
            let frame = status.frame;
            let now = Instant::now();
            let period = self.stream_mode().period();
            let path_epoch = self.path_epoch.load(Ordering::Acquire);
            let failed = matches!(
                block,
                butterpollo_media_policy::performance::Block::Unrecoverable
            );
            let (keyframe, network_loss, outcome) = {
                let mut loss = self.keyframe_loss.lock().unwrap();
                if loss.is_abandoned(frame) {
                    return;
                }
                let keyframe = loss.is_keyframe(frame);
                let network_loss = failed && loss.network_loss(frame, now);
                let outcome = failed.then(|| {
                    let latched = loss.unrecoverable(frame, last_sent.unwrap(), period, now);
                    (latched, loss.take_ignored())
                });
                (keyframe, network_loss, outcome)
            };
            let status_received =
                u32::from(status.received_data) + u32::from(status.received_parity);
            let lost = u32::from(status.missing_before_highest);
            let sent_since = self.take_audio_redundancy_sent_packets();
            let received = sent_since.saturating_sub(lost).max(status_received);
            {
                let mut redundancy = self.audio_redundancy.lock().unwrap();
                let active = redundancy.report(now, received, lost);
                self.audio_redundancy_active
                    .store(active, Ordering::Release);
            }
            self.link_status_parsed(&status, network_loss, keyframe, now);
            if let Some((latched, ignored)) = outcome {
                self.report_keyframe_loss_for_epoch(latched, ignored, path_epoch);
                if self.host_fec_on.load(Ordering::Acquire) {
                    let sent = self.stats.packets.load(Ordering::Relaxed);
                    let step = self.host_fec.lock().unwrap().as_mut().and_then(|fec| {
                        let step = fec.on_unrecoverable(frame, now, sent)?;
                        Some((step, fec.boosted()))
                    });
                    if let Some(((old, new), boosted)) = step {
                        self.apply_host_fec_step(old, new, boosted);
                    }
                }
            }
            {
                let mut pacing = self.automatic_pacing.lock().unwrap();
                if self.path_epoch.load(Ordering::Acquire) == path_epoch {
                    pacing.on_block_kind(frame, last_sent.unwrap(), period, block, keyframe);
                }
            }
        }
    }
    /// Starts the stream's FEC at the configured percentage (`fec_percentage`,
    /// 0-80 for conventional codecs — the share `stream_policy` budgets and
    /// clamps a hand-edited file to — or up to 255 for PyroWave). Returns it.
    pub fn configure_fec(&self, configured: usize) -> usize {
        let cap = if self.config.codec == 3 { 255 } else { 80 };
        let percent = configured.min(cap);
        self.fec_ceiling.store(percent as u32, Ordering::Release);
        self.fec_percent.store(percent as u32, Ordering::Release);
        percent
    }
    /// Starts the stream's FEC as the client chose it with `rlFecPercentage`:
    /// the host's own (`configured`, as [`Self::configure_fec`]),
    /// a fixed share capped at `maximum` (`FEC_MAX_PERCENTAGE`), or statistical
    /// FEC up to `maximum` that keeps `configured` until the client's reports
    /// arrive. PyroWave keeps its own protection. Returns the first percentage.
    pub fn configure_fec_choice(
        &self,
        choice: butterpollo_media_policy::extensions::FecChoice,
        configured: usize,
        maximum: u8,
    ) -> usize {
        self.configure_fec_choice_with_floor(choice, configured, configured, maximum)
    }
    /// [`Self::configure_fec_choice`] where ordinary frames start at `base`
    /// but recovery frames keep flooring at `recovery_floor` (the configured
    /// share) through [`Self::fec_ceiling`]: a wired-LAN default session
    /// sends the smaller ordinary share while its keyframes and the frame
    /// after an invalidation keep the configured protection. A client's
    /// fixed share is never changed by either value.
    pub fn configure_fec_choice_with_floor(
        &self,
        choice: butterpollo_media_policy::extensions::FecChoice,
        base: usize,
        recovery_floor: usize,
        maximum: u8,
    ) -> usize {
        use butterpollo_media_policy::extensions::FecChoice;
        let _sync = self.fec_report_sync.lock().unwrap();
        let mut client = self.client_fec.lock().unwrap();
        *client = None;
        self.client_fec_on.store(false, Ordering::Release);
        *self.host_fec.lock().unwrap() = None;
        self.host_fec_on.store(false, Ordering::Release);
        self.fec_split_on.store(false, Ordering::Release);
        *self.last_fec_report_at.lock().unwrap() = None;
        self.fec_revision.fetch_add(1, Ordering::Release);
        if self.config.codec == 3 {
            drop(client);
            *self.whole_payload_fec.lock().unwrap() = None;
            drop(_sync);
            return self.configure_fec(recovery_floor);
        }
        if choice == FecChoice::Host {
            drop(client);
            *self.whole_payload_fec.lock().unwrap() = None;
            // The host's own share, with the recovery floor kept apart:
            // ordinary frames take `base`, recovery frames at least the
            // configured share ([`Self::frame_fec_percent`]).
            let percent = base.min(80);
            self.fec_ceiling
                .store(recovery_floor.min(80) as u32, Ordering::Release);
            self.fec_percent.store(percent as u32, Ordering::Release);
            return percent;
        }
        // PyroWave returned above; a conventional codec's fallback share stops
        // at the budgeted 80, as [`Self::configure_fec`] caps it.
        let fallback = base.min(80) as u8;
        let mut whole_init = None;
        let percent = match choice {
            FecChoice::Fixed(percent) => percent.min(maximum),
            _ => {
                let now = Instant::now();
                *client = Some(
                    butterpollo_media_policy::statistical_fec::StatisticalFec::new(
                        maximum,
                        fallback,
                        self.config.min_fec,
                        now,
                    ),
                );
                whole_init = Some(
                    butterpollo_media_policy::statistical_fec::StatisticalFec::new(
                        maximum,
                        fallback,
                        self.config.min_fec,
                        now,
                    ),
                );
                self.client_fec_on.store(true, Ordering::Release);
                self.fec_revision.fetch_add(1, Ordering::Release);
                fallback
            }
        };
        drop(client);
        *self.whole_payload_fec.lock().unwrap() = whole_init;
        // A fixed client share is its own recovery floor, as before; a
        // statistical stream keeps the configured floor apart from its
        // ordinary-frame fallback (`base`).
        let ceiling = match choice {
            FecChoice::Fixed(_) => usize::from(percent),
            _ => recovery_floor.min(80),
        };
        self.fec_ceiling.store(ceiling as u32, Ordering::Release);
        self.fec_percent
            .store(u32::from(percent), Ordering::Release);
        self.fec_split.store(u32::from(percent), Ordering::Release);
        self.fec_split_on.store(true, Ordering::Release);
        usize::from(percent)
    }
    /// [`Self::configure_fec_choice`] with the link-aware wired-LAN default:
    /// when `wired_lan_default` holds (a wired LAN route and no explicit
    /// `fec_percentage` anywhere — the host layer decides both), ordinary
    /// frames start at [`WIRED_LAN_DEFAULT_PERCENT`] instead of the
    /// configured share, while recovery frames keep flooring at the
    /// configured share. Every other stream is exactly
    /// [`Self::configure_fec_choice`]: wireless and remote routes keep the
    /// configured share (20 % by default, statistical FEC under
    /// `rlFecPercentage=auto` still rising to its 50 % cap), and an
    /// explicitly configured share is never lowered.
    pub fn configure_fec_choice_link_aware(
        &self,
        choice: butterpollo_media_policy::extensions::FecChoice,
        configured: usize,
        maximum: u8,
        wired_lan_default: bool,
    ) -> usize {
        let base = if wired_lan_default && self.config.codec != 3 {
            configured.min(80).min(WIRED_LAN_DEFAULT_PERCENT)
        } else {
            configured
        };
        self.configure_fec_choice_with_floor(choice, base, configured, maximum)
    }
    /// Takes a 0x5539 FEC report: the report and whether statistical FEC
    /// used it (only under `rlFecPercentage=auto`), or why it was refused.
    pub fn record_fec_report(
        &self,
        payload: &[u8],
    ) -> std::result::Result<(butterpollo_media_policy::statistical_fec::FecReport, bool), String>
    {
        self.record_fec_report_at(payload, Instant::now())
    }
    pub(super) fn record_fec_report_at(
        &self,
        payload: &[u8],
        now: Instant,
    ) -> std::result::Result<(butterpollo_media_policy::statistical_fec::FecReport, bool), String>
    {
        let result = self.take_fec_report(payload, now);
        self.stats
            .performance
            .lock()
            .unwrap()
            .record_fec_loss_report(result.is_ok());
        result
    }
    fn take_fec_report(
        &self,
        payload: &[u8],
        now: Instant,
    ) -> std::result::Result<(butterpollo_media_policy::statistical_fec::FecReport, bool), String>
    {
        let report = butterpollo_media_policy::statistical_fec::FecReport::decode(payload)
            .ok_or_else(|| format!("malformed ({} bytes)", payload.len()))?;
        let mut path = self.fec_report_sync.lock().unwrap();
        if path.roamed {
            if path
                .last_report
                .is_some_and(|seq| (report.seq.wrapping_sub(seq) as i32) <= 0)
            {
                return Err("stale FEC report".into());
            }
            path.last_report = Some(report.seq);
            let interval = Duration::from_millis(u64::from(report.interval_ms));
            let since_roam = path
                .roamed_at
                .map_or(Duration::ZERO, |at| now.saturating_duration_since(at));
            // 0x5539 has no frame numbers or send time:
            // - A report arriving before one full interval after the roam can
            //   have closed before the roam, so never use it as a post-roam
            //   boundary.
            // - Once a full interval has elapsed since the roam, the first
            //   arriving report can still span the roam due to transit delay;
            //   discard it as the boundary and accept strictly subsequent
            //   reports (or once well past any transit delay).
            if since_roam < interval {
                return Ok((report, false));
            }
            if !path.passed_boundary && since_roam < interval.saturating_mul(2) {
                path.passed_boundary = true;
                return Ok((report, false));
            }
            path.roamed = false;
        }
        let (first, pending) = {
            let mut client = self.client_fec.lock().unwrap();
            let Some(fec) = client.as_mut() else {
                return Ok((report, false));
            };
            let first = !fec.reported();
            (first, fec.observe(now, &report).map_err(|e| e.to_string())?)
        };
        let whole_pending = self
            .whole_payload_fec
            .lock()
            .unwrap()
            .as_mut()
            .and_then(|whole| whole.observe(now, &report).ok().flatten());
        // The tables are built without the lock every frame takes: frames keep
        // the previous estimate until they are in. Build once when both
        // controllers want the same loss.
        let estimate =
            pending.map(butterpollo_media_policy::statistical_fec::PendingEstimate::build);
        let whole_estimate = match whole_pending {
            Some(wp) if Some(wp) == pending => estimate.clone(),
            Some(wp) => Some(wp.build()),
            None => None,
        };
        {
            let mut client = self.client_fec.lock().unwrap();
            let Some(fec) = client.as_mut() else {
                // The stream left statistical FEC meanwhile.
                return Ok((report, true));
            };
            if let Some(estimate) = estimate {
                fec.install(estimate);
            }
            let percent = fec.percent(now, self.typical_fec_shards());
            self.fec_percent.store(percent as u32, Ordering::Release);
        }
        if let Some(estimate) = whole_estimate
            && let Some(whole) = self.whole_payload_fec.lock().unwrap().as_mut()
        {
            whole.install(estimate);
        }
        *self.last_fec_report_at.lock().unwrap() = Some(now);
        self.fec_revision.fetch_add(1, Ordering::Release);
        path.last_report = Some(report.seq);
        self.follow_fec_report(first);
        Ok((report, true))
    }
    /// Data shards of an average frame at the current bitrate: statistical
    /// FEC's percentage for frames sent in parts and for pacing estimates.
    fn typical_fec_shards(&self) -> usize {
        self.fec_shards(self.typical_frame_bytes())
    }
    /// Bytes of an average frame at the current bitrate.
    pub(super) fn typical_frame_bytes(&self) -> usize {
        let period = self.stream_mode().period();
        (u128::from(self.bitrate.load(Ordering::Relaxed)) * 125 * period.as_nanos())
            .div_ceil(1_000_000_000) as usize
    }

    /// Re-evaluate the installed estimate immediately at a mode boundary.
    pub(super) fn refresh_typical_fec(&self) {
        if !self.statistical_fec() {
            return;
        }
        let client = self.client_fec.lock().unwrap();
        if let Some(fec) = client.as_ref() {
            let percent = fec.percent(Instant::now(), self.typical_fec_shards());
            self.fec_percent.store(percent as u32, Ordering::Release);
            self.follow_fec_report(true);
        }
    }
    /// Data shards of a video frame of `payload_bytes`, as the packetizer splits it.
    fn fec_shards(&self, payload_bytes: usize) -> usize {
        let header =
            butterpollo_media_policy::pyrowave::frame_header_bytes(self.config.capture_timing);
        (payload_bytes + header).div_ceil(self.config.packet_size.saturating_sub(16).max(1))
    }
    /// The FEC percentage for a whole video frame of `payload_bytes` about to
    /// be packetized: under `rlFecPercentage=auto` the statistical choice for
    /// its size, and for a recovery frame at least the configured percentage
    /// as [`Self::frame_fec_percent`] gives it; otherwise
    /// [`Self::frame_fec_percent`].
    pub fn video_fec_percent(&self, recovery: bool, payload_bytes: usize) -> usize {
        if self.client_fec_on.load(Ordering::Acquire) {
            let statistical = self
                .client_fec
                .lock()
                .unwrap()
                .as_ref()
                .map(|fec| fec.percent(Instant::now(), self.fec_shards(payload_bytes)));
            if let Some(percent) = statistical {
                return if recovery {
                    percent.max(self.fec_ceiling())
                } else {
                    percent
                };
            }
        }
        self.frame_fec_percent(recovery)
    }
    /// Whether the client sizes FEC per frame from its own reports
    /// (`rlFecPercentage=auto`) rather than taking a fixed percentage.
    pub fn statistical_fec(&self) -> bool {
        self.client_fec_on.load(Ordering::Acquire)
    }
    /// Configured/capped FEC percentage kept as the floor for recovery frames.
    pub fn fec_ceiling(&self) -> usize {
        self.fec_ceiling.load(Ordering::Acquire) as usize
    }
    /// Under `rlFecPercentage=auto`, the largest recovery frame whose own
    /// [`Self::video_fec_percent`] still applies in full within Moonlight's
    /// four blocks (with no parity, the four-block packet limit), as
    /// [`butterpollo_media_policy::packet::VideoPacketizer::fec_whole_payload_limit`] finds it for
    /// a fixed percentage. The statistical choice depends on the frame's size,
    /// so every size is tried, from the largest down. `None` without
    /// statistical FEC.
    pub fn statistical_fec_whole_payload(&self, now: Instant) -> Option<usize> {
        if !self.client_fec_on.load(Ordering::Acquire) {
            return None;
        }
        let slice = self.config.packet_size.saturating_sub(16).max(1);
        let minimum = self.config.min_fec;
        let ceiling = self.fec_ceiling();
        let rev = self.fec_revision.load(Ordering::Acquire);
        let last_at = *self.last_fec_report_at.lock().unwrap();
        let fresh = last_at.is_some_and(|at| {
            now.saturating_duration_since(at)
                <= butterpollo_media_policy::statistical_fec::FEEDBACK_TIMEOUT
        });
        let settled = last_at.is_some_and(|at| {
            now.saturating_duration_since(at) >= butterpollo_media_policy::statistical_fec::WINDOW
        });
        if let Some(cached) = *self.whole_payload_cache.lock().unwrap()
            && cached.revision == rev
            && cached.ceiling == ceiling
            && cached.slice == slice
            && cached.minimum == minimum
            && cached.fresh == fresh
            && cached.settled == settled
        {
            return Some(cached.limit);
        }
        let whole = self.whole_payload_fec.lock().unwrap();
        let fec = whole.as_ref()?;
        let rev = self.fec_revision.load(Ordering::Acquire);
        // If loss is unset, zero, or timed out, percent(now, shards) is constant across
        // shard counts, so read it once and release the lock before searching.
        let loss = fec.loss();
        let shards = if !fresh || loss.is_none_or(|l| l <= 0.0) {
            let percent = fec.percent(now, 1).max(ceiling);
            drop(whole);
            let upper = ((4 * 255) * 100 / (100 + percent)).clamp(1, 4 * 255);
            (1..=upper)
                .rev()
                .find(|&shards| {
                    butterpollo_media_policy::packet::conventional_fec(shards, percent, minimum).1
                        >= percent
                })
                .unwrap_or(1)
        } else {
            let min_pct = fec.floor().max(ceiling);
            let upper = ((4 * 255) * 100 / (100 + min_pct)).clamp(1, 4 * 255);
            let shards = (1..=upper)
                .rev()
                .find(|&shards| {
                    let percent = fec.percent(now, shards).max(ceiling);
                    butterpollo_media_policy::packet::conventional_fec(shards, percent, minimum).1
                        >= percent
                })
                .unwrap_or(1);
            drop(whole);
            shards
        };
        let header =
            butterpollo_media_policy::pyrowave::frame_header_bytes(self.config.capture_timing);
        let limit = (shards * slice).saturating_sub(header);
        *self.whole_payload_cache.lock().unwrap() = Some(WholePayloadCache {
            revision: rev,
            ceiling,
            slice,
            minimum,
            fresh,
            settled,
            limit,
        });
        Some(limit)
    }
    /// The FEC percentage to budget a recovery frame's parity with before it
    /// is encoded: [`Self::video_fec_percent`] for an average frame.
    pub fn recovery_fec_percent(&self) -> usize {
        if self.client_fec_on.load(Ordering::Acquire) {
            return self.video_fec_percent(true, self.typical_frame_bytes());
        }
        self.frame_fec_percent(true)
    }
    /// The FEC percentage for the next video frame.
    pub fn fec_percent(&self) -> usize {
        self.fec_percent.load(Ordering::Acquire) as usize
    }
    /// The FEC percentage for a video frame about to be packetized. A
    /// keyframe or the frame after a reference invalidation (`recovery`)
    /// gets at least the configured percentage.
    pub fn frame_fec_percent(&self, recovery: bool) -> usize {
        let current = self.fec_percent();
        if recovery {
            current.max(self.fec_ceiling())
        } else {
            current
        }
    }
    fn take_audio_redundancy_sent_packets(&self) -> u32 {
        let current = self.stats.packets.load(Ordering::Relaxed);
        let prev = self
            .audio_redundancy_sent_packets
            .swap(current, Ordering::Relaxed);
        current.saturating_sub(prev).min(u64::from(u32::MAX)) as u32
    }
    /// Advances loss-gated audio redundancy with clean sent packets since the last tick/report,
    /// so `RELEASE_AFTER` disengages on a clean link even when zero `0x5502` reports arrive.
    pub fn tick_audio_redundancy(&self, now: Instant) -> bool {
        if !self.config.audio_redundancy {
            return false;
        }
        let sent_since = self.take_audio_redundancy_sent_packets();
        let mut redundancy = self.audio_redundancy.lock().unwrap();
        let active = redundancy.tick(now, sent_since);
        self.audio_redundancy_active
            .store(active, Ordering::Release);
        active
    }
    /// Enables host-driven loss-adaptive video FEC for stock Moonlight clients
    /// (`FecChoice::Host`, `ML_FF_FEC_STATUS`, conventional codecs, non-zero base FEC)
    /// when host bitrate adaptation is on. Stays at the configured base on clean links.
    pub fn configure_host_adaptive_fec(&self, enabled: bool) {
        // The baseline a boost decays back to is the ordinary-frame share
        // (`fec_percent` at setup), which on a wired-LAN default stream is
        // below the recovery floor `fec_ceiling` keeps for keyframes;
        // everywhere else the two are the configured share, as before.
        let base = self.fec_percent();
        let allow = enabled
            && self.config.codec <= 2
            && !self.client_fec_on.load(Ordering::Acquire)
            && !self.fec_split_on.load(Ordering::Acquire)
            && base > 0
            && base < 50
            && (self.config.moonlight_features
                & butterpollo_media_policy::rtsp::FEC_STATUS_FEATURE
                != 0);
        let mut guard = self.host_fec.lock().unwrap();
        if allow {
            *guard =
                Some(butterpollo_media_policy::statistical_fec::HostAdaptiveFec::new(base, 50));
            self.host_fec_on.store(true, Ordering::Release);
        } else {
            *guard = None;
            self.host_fec_on.store(false, Ordering::Release);
        }
    }
    fn apply_host_fec_step(&self, old: usize, new: usize, boosted: bool) {
        self.fec_percent.store(new as u32, Ordering::Release);
        self.fec_split.store(new as u32, Ordering::Release);
        self.fec_split_on.store(boosted, Ordering::Release);
        self.fec_revision.fetch_add(1, Ordering::Release);
        tracing::info!(
            client = %self.launch.client.name,
            old_percent = old,
            new_percent = new,
            wire_split = boosted,
            "adaptive host fec"
        );
    }
    /// Updates statistical FEC, host-adaptive FEC, and loss-gated audio redundancy;
    /// call regularly. Returns the `(old, new)` percentage to log, at most once a second.
    pub fn tick_fec(&self, now: Instant) -> Option<(usize, usize)> {
        self.tick_audio_redundancy(now);
        if self.host_fec_on.load(Ordering::Acquire) {
            let sent = self.stats.packets.load(Ordering::Relaxed);
            let step = self.host_fec.lock().unwrap().as_mut().and_then(|fec| {
                let step = fec.tick(now, sent)?;
                Some((step, fec.boosted()))
            });
            if let Some(((old, new), boosted)) = step {
                self.apply_host_fec_step(old, new, boosted);
                return Some((old, new));
            }
        }
        if !self.client_fec_on.load(Ordering::Acquire) {
            return None;
        }
        let log = {
            let mut client = self.client_fec.lock().unwrap();
            let fec = client.as_mut()?;
            // Reports that stopped hand the stream back to the host's percentage.
            let percent = fec.percent(now, self.typical_fec_shards());
            self.fec_percent.store(percent as u32, Ordering::Release);
            fec.log_due(now, percent)
        };
        let timed_out = self.last_fec_report_at.lock().unwrap().is_some_and(|at| {
            now.saturating_duration_since(at)
                > butterpollo_media_policy::statistical_fec::FEEDBACK_TIMEOUT
        });
        self.follow_fec_report(timed_out);
        log
    }
}

#[cfg(test)]
mod whole_payload_fec_tests {
    use super::*;
    use butterpollo_media_policy::extensions::FecChoice;
    use butterpollo_media_policy::statistical_fec::{FecReport, StatisticalFec};

    fn test_launch(id: &str) -> Launch {
        Launch {
            id: id.into(),
            client: crate::state::Client {
                name: "fixture".into(),
                cert: String::new(),
                uuid: "client".into(),
                perm: u32::MAX,
                enabled: true,
                extra: Default::default(),
            },
            peer: "127.0.0.1".parse().unwrap(),
            app_id: 1,
            background: None,
            key: [0; 16],
            key_id: 1,
            ping: "ping".into(),
            connect_data: 1,
            role: Role::Stream,
            created: Instant::now(),
            rtsp_encrypted: true,
            rtsp_counter: Arc::new(AtomicU32::new(1)),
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
        }
    }

    #[test]
    fn whole_payload_fec_only_installs_its_own_observed_estimate() {
        let start = Instant::now();
        let session = Session::new(test_launch("whole-fec-iso"), Negotiated::default());
        session.configure_fec_choice(FecChoice::Auto, 20, 50);

        // Advance `whole_payload_fec` to seq = 0 with zero loss so a second
        // report with seq = 0 is rejected as stale by `whole_payload_fec`
        // while `client_fec` accepts it with 5% loss.
        let r0_clean = FecReport {
            seq: 0,
            interval_ms: 1000,
            data_shards: 100,
            parity_shards: 0,
            missing_shards: 0,
            ..Default::default()
        };
        {
            let mut whole = StatisticalFec::new(50, 20, 0, start);
            whole.report(start, &r0_clean).unwrap();
            assert_eq!(whole.loss(), Some(0.0));
            *session.whole_payload_fec.lock().unwrap() = Some(whole);
        }

        let r0_lossy = FecReport {
            seq: 0,
            interval_ms: 1000,
            data_shards: 90,
            parity_shards: 10,
            missing_shards: 5,
            ..Default::default()
        };
        session
            .record_fec_report_at(&r0_lossy.encode(), start)
            .unwrap();
        assert_eq!(
            session.client_fec.lock().unwrap().as_ref().unwrap().loss(),
            Some(0.05)
        );
        assert_eq!(
            session
                .whole_payload_fec
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .loss(),
            Some(0.0),
            "whole_payload_fec must not install client_fec's estimate when its own observe() returned none"
        );

        // A report accepted by `whole_payload_fec` updates it from its own observe().
        let r1_lossy = FecReport { seq: 1, ..r0_lossy };
        session
            .record_fec_report_at(&r1_lossy.encode(), start + Duration::from_secs(1))
            .unwrap();
        assert_eq!(
            session
                .whole_payload_fec
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .loss(),
            Some(0.05)
        );
    }
}
