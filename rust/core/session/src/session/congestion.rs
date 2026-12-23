//! Client bitrate takeover and packet-level congestion control.
use super::*;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, Weak};

type ClientBitrateRevMap =
    HashMap<usize, (Weak<butterpollo_input_policy::couch_menu::Shared>, u64)>;

fn client_bitrate_revs() -> &'static Mutex<ClientBitrateRevMap> {
    static REVS: OnceLock<Mutex<ClientBitrateRevMap>> = OnceLock::new();
    REVS.get_or_init(|| Mutex::new(HashMap::new()))
}

impl<P, A> Session<P, A> {
    /// Check the batch's actual destination after sending. A queued picture
    /// can go to the old peer after the ledger's timestamp fence. Only a
    /// roaming stream with live feedback needs the address lock.
    pub fn transport_ledger_for(
        &self,
        peer: SocketAddr,
    ) -> Option<&butterpollo_media_policy::congestion::SendLedger> {
        if !self.transport_sent.live()
            || (self.roams() != 0 && self.roam.lock().unwrap().video_peer != Some(peer))
        {
            return None;
        }
        Some(&self.transport_sent)
    }

    /// A bitrate the client set in the terms of its launch (0x553C,
    /// `stream_policy::runtime_encoder_kbps`): the host's controllers stand
    /// back for the stream.
    pub fn set_client_bitrate(&self, kbps: u32) {
        self.take_client_bitrate(kbps, launch_fec_share(&self.config));
    }
    /// [`Self::set_client_bitrate`] for a bitrate that is the encoder's own
    /// (the HTTP bitrate route): no share of the launch's is inside it.
    pub fn set_client_encoder_bitrate(&self, kbps: u32) {
        self.take_client_bitrate(kbps, 0);
    }
    /// The client's bitrate and the launch's FEC share inside it, read as
    /// one pair, as [`Self::encoder_bitrate`] reads them.
    pub fn client_bitrate(&self) -> (u32, u32) {
        loop {
            let launch = self.fec_split_launch.load(Ordering::Acquire);
            let bitrate = self.bitrate.load(Ordering::Acquire);
            if self.fec_split_launch.load(Ordering::Acquire) == launch {
                return (bitrate, launch);
            }
        }
    }
    /// Stream Doctor's bitrate step-down and its undo: `kbps` with
    /// `launch_share` of the launch's FEC inside it, so the encoder's rate
    /// moves by the same fraction and an undo gives back exactly what it had.
    /// Only while the bitrate is still `expected`, checked under the locks
    /// every client and controller write takes: false, with nothing changed,
    /// when something moved it meanwhile.
    pub fn set_client_bitrate_from(&self, expected: u32, kbps: u32, launch_share: u32) -> bool {
        self.take_client_bitrate_if(Some(expected), kbps, launch_share)
    }
    /// `launch_share` is the FEC share of the launch's that is inside `kbps`.
    fn take_client_bitrate(&self, kbps: u32, launch_share: u32) {
        self.take_client_bitrate_if(None, kbps, launch_share);
    }
    /// Monotonic per-session revision incremented on every accepted client
    /// bitrate write (`set_client_bitrate`, `set_client_encoder_bitrate`,
    /// `set_client_bitrate_from`), allowing diagnostic bandwidth-cap
    /// restoration to detect same-value client takeovers even when congestion
    /// control is inactive.
    pub fn client_bitrate_rev(&self) -> u64 {
        let key = Arc::as_ptr(&self.couch_menu) as usize;
        let revs = client_bitrate_revs()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        revs.get(&key)
            .filter(|(weak, _)| weak.strong_count() > 0)
            .map(|(_, rev)| *rev)
            .unwrap_or(0)
    }

    fn bump_client_bitrate_rev(&self) -> u64 {
        let key = Arc::as_ptr(&self.couch_menu) as usize;
        let mut revs = client_bitrate_revs()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        revs.retain(|_, (weak, _)| weak.strong_count() > 0);
        let entry = revs
            .entry(key)
            .or_insert_with(|| (Arc::downgrade(&self.couch_menu), 0));
        entry.1 = entry.1.saturating_add(1);
        entry.1
    }

    fn take_client_bitrate_if(&self, expected: Option<u32>, kbps: u32, launch_share: u32) -> bool {
        {
            // The link controller's own writes take this lock too, so none
            // lands after the client's value.
            let mut link = self.link_rate.lock().unwrap();
            let mut congestion = self.congestion.lock().unwrap();
            if expected.is_some_and(|expected| self.bitrate.load(Ordering::Acquire) != expected) {
                return false;
            }
            self.client_bitrate_owned.store(true, Ordering::Release);
            let _ = self.bump_client_bitrate_rev();
            link.takeover();
            self.link_sent.set_live(false);
            congestion.takeover();
            drop(congestion);
            self.transport_sent.disable();
            self.congestion_pacing_bps.store(0, Ordering::Release);
            // The encoder reads these without the lock. In this order a frame in between
            // gets too little: never a cut's bitrate unsplit, nor (with its second look at
            // the share) a bitrate with a share put back that is not inside it.
            self.fec_split_full.store(0, Ordering::Release);
            if launch_share == 0 {
                self.fec_split_launch.store(0, Ordering::Release);
            }
            self.bitrate.store(kbps, Ordering::Release);
            self.fec_split_launch.store(launch_share, Ordering::Release);
        }
        self.launch.warnings.clear(LINK_WARNING);
        self.link_notices.note_full(kbps);
        true
    }
    /// Applies a temporary diagnostic bandwidth cap (`dev_fault_inject`) without
    /// permanently taking over or destroying the host's link-rate / congestion
    /// controllers, returning a full [`crate::mcp_bridge::BitrateFaultSnapshot`]
    /// so [`Self::restore_dev_bandwidth_cap`] can put back exact bitrate, FEC
    /// share, pacing, and controller ownership cleanly.
    pub fn apply_dev_bandwidth_cap(
        &self,
        cap_kbps: u32,
    ) -> crate::mcp_bridge::BitrateFaultSnapshot {
        let _link = self.link_rate.lock().unwrap();
        let congestion = self.congestion.lock().unwrap();
        let snapshot = crate::mcp_bridge::BitrateFaultSnapshot {
            bitrate_kbps: self.bitrate.load(Ordering::Acquire),
            applied_cap_kbps: cap_kbps,
            fec_split_launch: self.fec_split_launch.load(Ordering::Acquire),
            fec_split_full: self.fec_split_full.load(Ordering::Acquire),
            client_bitrate_owned: self.client_bitrate_owned.load(Ordering::Acquire),
            client_bitrate_rev: self.client_bitrate_rev(),
            link_sent_live: self.link_sent.live(),
            congestion_active: congestion.active(),
            congestion_pacing_bps: self.congestion_pacing_bps.load(Ordering::Acquire),
        };
        self.client_bitrate_owned.store(true, Ordering::Release);
        self.link_sent.set_live(false);
        self.congestion_pacing_bps.store(0, Ordering::Release);
        // Safe encoder-read order: clear full/launch FEC shares before writing cap_kbps.
        self.fec_split_full.store(0, Ordering::Release);
        self.fec_split_launch.store(0, Ordering::Release);
        self.bitrate.store(cap_kbps, Ordering::Release);
        snapshot
    }
    /// Updates an already-active diagnostic bandwidth cap while preserving the
    /// original pre-fault snapshot when nothing else modified the session's
    /// bitrate meanwhile; otherwise captures a fresh pre-fault snapshot first.
    pub fn update_dev_bandwidth_cap(
        &self,
        snapshot: &mut crate::mcp_bridge::BitrateFaultSnapshot,
        cap_kbps: u32,
    ) {
        let _link = self.link_rate.lock().unwrap();
        let congestion = self.congestion.lock().unwrap();
        let current_rev = self.client_bitrate_rev();
        let still_ours = current_rev == snapshot.client_bitrate_rev
            && self.bitrate.load(Ordering::Acquire) == snapshot.applied_cap_kbps
            && self.fec_split_launch.load(Ordering::Acquire) == 0
            && self.fec_split_full.load(Ordering::Acquire) == 0
            && (!snapshot.congestion_active || congestion.active());
        if !still_ours {
            *snapshot = crate::mcp_bridge::BitrateFaultSnapshot {
                bitrate_kbps: self.bitrate.load(Ordering::Acquire),
                applied_cap_kbps: cap_kbps,
                fec_split_launch: self.fec_split_launch.load(Ordering::Acquire),
                fec_split_full: self.fec_split_full.load(Ordering::Acquire),
                client_bitrate_owned: self.client_bitrate_owned.load(Ordering::Acquire),
                client_bitrate_rev: current_rev,
                link_sent_live: self.link_sent.live(),
                congestion_active: congestion.active(),
                congestion_pacing_bps: self.congestion_pacing_bps.load(Ordering::Acquire),
            };
        } else {
            snapshot.applied_cap_kbps = cap_kbps;
        }
        self.client_bitrate_owned.store(true, Ordering::Release);
        self.link_sent.set_live(false);
        self.congestion_pacing_bps.store(0, Ordering::Release);
        self.fec_split_full.store(0, Ordering::Release);
        self.fec_split_launch.store(0, Ordering::Release);
        self.bitrate.store(cap_kbps, Ordering::Release);
    }
    /// Restores the full pre-fault bitrate, FEC share, pacing, and controller
    /// ownership recorded by [`Self::apply_dev_bandwidth_cap`].
    ///
    /// Returns `false` (leaving session state untouched) if an intervening
    /// legitimate client bitrate change (detected via monotonic
    /// `client_bitrate_rev`, even when the written value matches
    /// `applied_cap_kbps` and congestion control is inactive) or controller
    /// takeover moved the stream off our diagnostic cap.
    pub fn restore_dev_bandwidth_cap(
        &self,
        snapshot: crate::mcp_bridge::BitrateFaultSnapshot,
    ) -> bool {
        let _link = self.link_rate.lock().unwrap();
        let congestion = self.congestion.lock().unwrap();
        if self.client_bitrate_rev() != snapshot.client_bitrate_rev
            || self.bitrate.load(Ordering::Acquire) != snapshot.applied_cap_kbps
            || self.fec_split_launch.load(Ordering::Acquire) != 0
            || self.fec_split_full.load(Ordering::Acquire) != 0
            || (snapshot.congestion_active && !congestion.active())
        {
            return false;
        }
        // Safe encoder-read order: clear fec_split_full, install bitrate & launch share,
        // then restore fec_split_full and controller ownership.
        self.fec_split_full.store(0, Ordering::Release);
        if snapshot.fec_split_launch == 0 {
            self.fec_split_launch.store(0, Ordering::Release);
        }
        self.bitrate.store(snapshot.bitrate_kbps, Ordering::Release);
        self.fec_split_launch
            .store(snapshot.fec_split_launch, Ordering::Release);
        self.fec_split_full
            .store(snapshot.fec_split_full, Ordering::Release);
        self.congestion_pacing_bps
            .store(snapshot.congestion_pacing_bps, Ordering::Release);
        self.client_bitrate_owned
            .store(snapshot.client_bitrate_owned, Ordering::Release);
        self.link_sent.set_live(snapshot.link_sent_live);
        true
    }
    /// Applies a WebRTC BWE target bitrate (kbps) unless a client owns the bitrate.
    /// Takes the bitrate locks so a concurrent client takeover never loses to a stale BWE write.
    /// Returns `Some((previous_kbps, applied_kbps))` when the bitrate changed.
    pub fn apply_webrtc_bwe_bitrate(&self, target_kbps: u32) -> Option<(u32, u32)> {
        let _link = self.link_rate.lock().unwrap();
        if self.client_bitrate_owned.load(Ordering::Acquire) {
            return None;
        }
        let ceiling = self.config.bitrate_kbps;
        let capped = if ceiling > 0 {
            target_kbps.min(ceiling)
        } else {
            target_kbps
        };
        let previous = self.bitrate.swap(capped, Ordering::AcqRel);
        (previous != capped).then_some((previous, capped))
    }
    pub fn adaptive_pacing_bps(&self, configured_bps: u64) -> u64 {
        // The bottleneck's rate, when congestion control found one.
        match self.congestion_pacing_bps.load(Ordering::Acquire) {
            0 => configured_bps,
            congestion => configured_bps.min(congestion),
        }
    }
    /// Starts packet-level congestion control for the stream: `enabled` is the
    /// host's congestion mode (`Control` armed on the client's feedback, or on
    /// from the start under `delay`; never under an explicit `off`), `maximum_kbps`
    /// the user's `max_bitrate`, `shadow` the A/B's measure-only mode. Armed is
    /// not active in effect: until the first valid 0x5547 report arrives,
    /// [`Self::tick_congestion`] applies no limit and no pace.
    pub fn configure_congestion(&self, enabled: bool, maximum_kbps: u32, shadow: bool) {
        self.rebuild_congestion(&self.config, enabled, maximum_kbps, shadow);
    }
    /// A controller for a stream whose mode or bitrate changed: a limit it set goes back to
    /// the bitrate from before it, what it learned is forgotten, a client takeover stays.
    pub fn rebuild_congestion(
        &self,
        stream: &Negotiated,
        enabled: bool,
        maximum_kbps: u32,
        shadow: bool,
    ) {
        let link = self.link_rate.lock().unwrap();
        let mut congestion = self.congestion.lock().unwrap();
        if let Some(kbps) = congestion.take_restore() {
            self.store_limited(self.bitrate.load(Ordering::Acquire), kbps, link.restore);
        }
        *congestion = congestion.rebuild(stream, enabled, maximum_kbps, shadow);
        if !congestion.active() {
            self.transport_sent.disable();
        }
        self.congestion_pacing_bps.store(0, Ordering::Release);
    }
    /// Whether congestion control is configured for this stream (0x5547 is
    /// offered to it). Armed is not yet acting: it applies nothing until a
    /// valid report arrives ([`butterpollo_media_policy::congestion::Control::feedback_seen`]).
    pub fn congestion_active(&self) -> bool {
        self.congestion.lock().unwrap().active()
    }
    /// A 0x5547 report from the client. The first valid one turns the sender's ledger on, so a
    /// client that never reports (or reports only malformed ones) costs the sender nothing;
    /// later ones are joined with it. Returns whether the report was valid.
    pub fn record_transport_feedback(&self, payload: &[u8]) -> bool {
        self.record_transport_feedback_at(payload, Instant::now())
    }
    pub(super) fn record_transport_feedback_at(&self, payload: &[u8], now: Instant) -> bool {
        let mut congestion = self.congestion.lock().unwrap();
        if !congestion.active() {
            return false;
        }
        // Validate before turning the ledger on: a malformed or stale report
        // must not start recording (in shadow mode either).
        let Some(report) = butterpollo_media_policy::congestion::TransportFeedback::decode(payload)
        else {
            return false;
        };
        if !congestion.accepts(&report) {
            return false;
        }
        if !self.transport_sent.live() {
            self.transport_sent.enable(self.config.encryption & 2 != 0);
        }
        if self.eased() {
            return true;
        }
        congestion.on_report_parsed(
            &self.transport_sent,
            self.transport_sent.micros(now),
            &report,
            payload.len(),
        )
    }
    pub fn congestion_snapshot(&self) -> serde_json::Value {
        let congestion = self.congestion.lock().unwrap();
        congestion.snapshot(self.transport_sent.micros(Instant::now()))
    }
    /// Queueing delay p50/p95 (ms) and samples since the last call, for `stream timings`.
    pub fn take_congestion_window(&self) -> (Option<f64>, Option<f64>, u64) {
        self.congestion.lock().unwrap().take_window_delay()
    }
    /// Call from the feedback tick, after `tick_link_rate`: runs congestion control and
    /// applies its bitrate and pace. Returns the change to log and `(old, new)` kbps when the
    /// encoder bitrate changed.
    pub fn tick_congestion(
        &self,
        now: Instant,
        rtt: Duration,
    ) -> (
        Option<butterpollo_media_policy::congestion::Change>,
        Option<(u32, u32)>,
    ) {
        let mut link = self.link_rate.lock().unwrap();
        let mut congestion = self.congestion.lock().unwrap();
        if !congestion.active() || self.client_bitrate_owned.load(Ordering::Acquire) || self.eased()
        {
            return (None, None);
        }
        let now_us = self.transport_sent.micros(now);
        let fec = self.fec_percent();
        let period = self.stream_mode().period();
        let pace = congestion.tick(now_us, rtt, fec, period);
        self.congestion_pacing_bps
            .store(pace.unwrap_or(0), Ordering::Release);
        let current = self.bitrate.load(Ordering::Acquire);
        let mut applied = congestion.combine(current);
        if congestion
            .link_wanted
            .is_some_and(|wanted| applied < wanted)
            && let Some(previous) = link.rate.cap_probe(now, fec, period)
        {
            congestion.link_wanted = Some(previous);
            applied = congestion.combine(current);
        }
        self.store_limited(current, applied, link.restore.or(congestion.limited_from()));
        let change = congestion.take_change();
        let shadow = congestion.shadow();
        let link_state = link.rate.state();
        let link_limited = link.limited
            || congestion.link_wanted.is_some()
            || matches!(
                link_state,
                butterpollo_media_policy::link_rate::State::Limited
                    | butterpollo_media_policy::link_rate::State::Floor
            );
        let congestion_limited = !shadow && congestion.wanted().is_some();
        let ceiling_kbps = congestion.ceiling_kbps().max(applied);
        let notice = if shadow {
            None
        } else {
            use butterpollo_media_policy::congestion::ChangeKind;
            use butterpollo_media_policy::link_notice::{LinkNotice, LinkReason, LinkState};
            let limited_state = if link_state == butterpollo_media_policy::link_rate::State::Floor {
                LinkState::Floor
            } else {
                LinkState::Limited
            };
            match change.map(|c| c.kind) {
                Some(ChangeKind::Restored | ChangeKind::Stale) => {
                    if !link_limited && !congestion_limited {
                        congestion.set_noticed_kbps(None);
                        Some(None)
                    } else {
                        let kbps = applied.max(1);
                        congestion.set_noticed_kbps(Some(kbps));
                        Some(Some(LinkNotice {
                            state: limited_state,
                            reason: LinkReason::Network,
                            ceiling_kbps,
                            current_kbps: kbps,
                        }))
                    }
                }
                Some(ChangeKind::Overuse | ChangeKind::Loss) => {
                    let kbps = applied.max(1);
                    congestion.set_noticed_kbps(Some(kbps));
                    Some(Some(LinkNotice {
                        state: limited_state,
                        reason: LinkReason::Network,
                        ceiling_kbps,
                        current_kbps: kbps,
                    }))
                }
                None if congestion_limited && congestion.notice_step_due(applied.max(1)) => {
                    let kbps = applied.max(1);
                    congestion.set_noticed_kbps(Some(kbps));
                    Some(Some(LinkNotice {
                        state: limited_state,
                        reason: LinkReason::Network,
                        ceiling_kbps,
                        current_kbps: kbps,
                    }))
                }
                None => None,
            }
        };
        drop(congestion);
        drop(link);
        match notice {
            Some(None) => self.link_notices.note_full(applied),
            Some(Some(notice)) => self.link_notices.note(notice),
            None => {}
        }
        (change, (applied != current).then_some((current, applied)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_session(bitrate_kbps: u32, fec_pct: u8) -> Arc<Session> {
        let launch = Launch {
            id: "dev-cap-test".into(),
            client: crate::state::Client {
                name: "Test".into(),
                cert: String::new(),
                uuid: "client-1".into(),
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
        };
        let negotiated = Negotiated {
            bitrate_kbps,
            configured_bitrate_kbps: bitrate_kbps,
            launch_fec: fec_pct,
            ..Default::default()
        };
        Session::new(launch, negotiated)
    }

    #[test]
    fn dev_bandwidth_cap_restores_bitrate_fec_share_and_controller_ownership() {
        let s = test_session(20_000, 20);
        s.configure_link_rate(true, 0);
        s.configure_congestion(true, 0, false);
        s.fec_split_on.store(true, Ordering::Release);
        s.fec_split.store(20, Ordering::Release);
        s.congestion_pacing_bps.store(25_000_000, Ordering::Release);

        let before_pair = s.client_bitrate();
        assert_eq!(before_pair.0, 20_000);
        assert!(before_pair.1 > 0, "launch FEC share should be populated");
        let before_encoder = s.encoder_bitrate(false);
        assert!(!s.client_bitrate_owned.load(Ordering::Acquire));
        assert!(s.link_sent.live());
        assert!(s.congestion_active());

        // Apply temporary diagnostic cap: pauses controllers without destroying them.
        let mut snap = s.apply_dev_bandwidth_cap(5_000);
        assert_eq!(s.bitrate.load(Ordering::Acquire), 5_000);
        assert_eq!(s.client_bitrate(), (5_000, 0));
        assert!(s.client_bitrate_owned.load(Ordering::Acquire));
        assert!(!s.link_sent.live());
        assert!(
            s.congestion_active(),
            "congestion controller must stay intact (no permanent takeover)"
        );
        // WebRTC BWE respects the active cap pause.
        assert_eq!(s.apply_webrtc_bwe_bitrate(15_000), None);

        // Updating the cap preserves the original pre-fault snapshot.
        s.update_dev_bandwidth_cap(&mut snap, 3_000);
        assert_eq!(s.bitrate.load(Ordering::Acquire), 3_000);
        assert_eq!(snap.bitrate_kbps, 20_000);
        assert_eq!(snap.fec_split_launch, before_pair.1);
        assert_eq!(snap.applied_cap_kbps, 3_000);

        // Restoring puts back exact bitrate, FEC share, pacing, and controller ownership.
        assert!(s.restore_dev_bandwidth_cap(snap));
        assert_eq!(s.client_bitrate(), before_pair);
        assert_eq!(s.encoder_bitrate(false), before_encoder);
        assert!(!s.client_bitrate_owned.load(Ordering::Acquire));
        assert!(s.link_sent.live());
        assert!(s.congestion_active());
        assert_eq!(s.congestion_pacing_bps.load(Ordering::Acquire), 25_000_000);
        // WebRTC BWE works again now that original controller ownership is restored.
        assert_eq!(s.apply_webrtc_bwe_bitrate(18_000), Some((20_000, 18_000)));
    }

    #[test]
    fn dev_bandwidth_cap_restore_does_not_clobber_intervening_client_bitrate_change() {
        let s = test_session(20_000, 20);
        s.configure_link_rate(true, 0);
        s.configure_congestion(true, 0, false);

        let snap = s.apply_dev_bandwidth_cap(5_000);
        assert_eq!(s.bitrate.load(Ordering::Acquire), 5_000);

        // Client legitimately sets its own bitrate while the fault cap is active.
        s.set_client_bitrate(12_000);
        let client_pair = s.client_bitrate();
        assert_eq!(client_pair.0, 12_000);
        assert!(!s.congestion_active());

        // Clearing/expiring the fault MUST NOT clobber the client's 12_000 kbps or ownership.
        assert!(!s.restore_dev_bandwidth_cap(snap));
        assert_eq!(s.client_bitrate(), client_pair);
        assert!(s.client_bitrate_owned.load(Ordering::Acquire));
        assert!(!s.link_sent.live());
        assert!(!s.congestion_active());

        // Even if the client set the exact same kbps via encoder bitrate (taking over congestion),
        // restore must detect the takeover and refuse to clobber ownership.
        let s2 = test_session(20_000, 20);
        s2.configure_congestion(true, 0, false);
        let snap2 = s2.apply_dev_bandwidth_cap(5_000);
        s2.set_client_encoder_bitrate(5_000);
        assert!(!s2.restore_dev_bandwidth_cap(snap2));
        assert!(s2.client_bitrate_owned.load(Ordering::Acquire));
    }

    #[test]
    fn dev_bandwidth_cap_restore_detects_same_value_client_takeover_when_congestion_disabled() {
        // Congestion control and link-rate adaptation are BOTH disabled on this session.
        let s = test_session(20_000, 20);
        s.configure_link_rate(false, 0);
        s.configure_congestion(false, 0, false);
        assert!(!s.congestion_active());
        assert!(!s.client_bitrate_owned.load(Ordering::Acquire));
        assert_eq!(s.client_bitrate_rev(), 0);

        let snap = s.apply_dev_bandwidth_cap(5_000);
        assert_eq!(snap.client_bitrate_rev, 0);
        assert_eq!(s.bitrate.load(Ordering::Acquire), 5_000);

        // Client writes the EXACT SAME bitrate (5_000 kbps) via encoder bitrate while
        // congestion control is disabled. Monotonic `client_bitrate_rev` MUST increment.
        s.set_client_encoder_bitrate(5_000);
        assert_eq!(s.client_bitrate_rev(), 1);
        assert!(s.client_bitrate_owned.load(Ordering::Acquire));

        // Clearing/expiring the dev fault MUST refuse restoration and preserve the
        // client's chosen 5_000 kbps and ownership rather than restoring 20_000 kbps.
        assert!(!s.restore_dev_bandwidth_cap(snap));
        assert_eq!(s.bitrate.load(Ordering::Acquire), 5_000);
        assert!(s.client_bitrate_owned.load(Ordering::Acquire));

        // Updating a dev cap after a same-value client takeover with congestion disabled
        // must re-snapshot the client's 5_000 kbps baseline and ownership.
        let s2 = test_session(20_000, 20);
        s2.configure_congestion(false, 0, false);
        let mut snap2 = s2.apply_dev_bandwidth_cap(5_000);
        assert!(s2.set_client_bitrate_from(5_000, 5_000, 0));
        assert_eq!(s2.client_bitrate_rev(), 1);
        s2.update_dev_bandwidth_cap(&mut snap2, 3_000);
        assert_eq!(snap2.bitrate_kbps, 5_000);
        assert!(snap2.client_bitrate_owned);
        assert_eq!(snap2.client_bitrate_rev, 1);
        assert!(s2.restore_dev_bandwidth_cap(snap2));
        assert_eq!(s2.bitrate.load(Ordering::Acquire), 5_000);
        assert!(s2.client_bitrate_owned.load(Ordering::Acquire));

        // Cross-session isolation: client bitrate writes on another session must NOT
        // prevent restoring this session's diagnostic cap.
        let other = test_session(18_000, 20);
        other.configure_congestion(false, 0, false);
        let other_snap = other.apply_dev_bandwidth_cap(4_000);
        s.set_client_encoder_bitrate(9_000);
        assert_eq!(other.client_bitrate_rev(), 0);
        assert!(other.restore_dev_bandwidth_cap(other_snap));
        assert_eq!(other.bitrate.load(Ordering::Acquire), 18_000);
        assert!(!other.client_bitrate_owned.load(Ordering::Acquire));
    }
}
