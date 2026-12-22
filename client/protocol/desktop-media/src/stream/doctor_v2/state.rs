//! The Stream Doctor's state for one stream, apart from the stream: when the open card reads the
//! host's doctor, the host's last answer, what the stream may change now, where each pick on the
//! card goes, and the resolution step-down's undo, which lasts this stream only.

use super::*;

/// How often the open card reads the host's doctor.
pub const POLL_EVERY: Duration = Duration::from_secs(1);

/// How often the Control Center's first page reads it for the PC's problems.
pub const PROBLEMS_EVERY: Duration = Duration::from_millis(stream_problems::READ_EVERY_MS);

/// When to read the host's doctor: while its card or the Control Center's first page is open on a
/// host that offers it, one read at a time, [`POLL_EVERY`] or [`PROBLEMS_EVERY`] apart.
#[derive(Default)]
pub struct Poll {
    asked: Option<Instant>,
    in_flight: bool,
}

impl Poll {
    /// Starts a read through `fetch` when one is due at `now`, and says whether it did. The card
    /// calls this only while it is drawn; `offered` is whether the host offers the doctor.
    pub fn read(&mut self, offered: bool, now: Instant, fetch: impl FnOnce()) -> bool {
        self.read_every(POLL_EVERY, offered, now, fetch)
    }

    /// [`Self::read`] for a page that asks only `every` so often.
    pub fn read_every(
        &mut self,
        every: Duration,
        offered: bool,
        now: Instant,
        fetch: impl FnOnce(),
    ) -> bool {
        let recent = self
            .asked
            .is_some_and(|at| now.saturating_duration_since(at) < every);
        if !offered || self.in_flight || recent {
            return false;
        }
        self.asked = Some(now);
        self.in_flight = true;
        fetch();
        true
    }

    /// The read came back, answered or not.
    pub fn answered(&mut self) {
        self.in_flight = false;
    }
}

/// A pick on the card.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pick {
    Apply(Remedy),
    UndoBitrate,
    UndoWifiKeepAwake,
    UndoResolution,
}

/// What a pick asks of the stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// `POST /stream/doctor/apply`: apply a host remedy (`BitrateStepdown` or `WifiKeepAwake`).
    HostApply(RemedyId),
    /// `POST /stream/doctor/apply`: undo the host's trial with this id.
    HostUndo(RemedyId, String),
    /// The classic trial's step.
    Trial(TrialOffer),
    /// The stream size's mode change, to this mode.
    Mode(Reconfigure),
}

/// The card's state for one stream.
#[derive(Default)]
pub struct DoctorV2 {
    pub poll: Poll,
    /// The host's last answer, kept between reads.
    pub snapshot: Option<DoctorSnapshot>,
    /// When it came.
    pub(super) heard: Option<Instant>,
    /// The host's step-down or its undo is on its way.
    pub applying: bool,
    /// The mode before the doctor's first resolution step-down, and the mode it last asked for.
    pub(super) resized: Option<(Reconfigure, Reconfigure)>,
    /// The last read's failure, logged once.
    pub(super) read_error: Option<String>,
    /// Cached SteamOS VRR overlay hint so open Doctor cards re-probe config at most every [`POLL_EVERY`].
    pub(super) vrr_overlay_warning: Option<(bool, std::time::Instant, Option<String>)>,
}

impl DoctorV2 {
    /// The host answered with `snapshot` at `now`.
    pub fn hear(&mut self, snapshot: DoctorSnapshot, now: Instant) {
        self.snapshot = Some(snapshot);
        self.heard = Some(now);
    }

    /// The problems of the host's last answer that this device shows, none once it is old.
    pub fn problems(&self, uses: Uses, now: Instant) -> Vec<HostProblem> {
        let fresh = self.heard.is_some_and(|at| {
            now.saturating_duration_since(at) < Duration::from_millis(stream_problems::FRESH_MS)
        });
        match &self.snapshot {
            Some(snapshot) if fresh => stream_problems::shown(&snapshot.problems, uses),
            _ => Vec::new(),
        }
    }

    /// Returns the cached SteamOS VRR overlay warning for `vrr_active`, probing at most once per
    /// [`POLL_EVERY`] so open Doctor draws do not read config files on every frame.
    pub fn cached_vrr_overlay_warning(
        &mut self,
        vrr_active: bool,
        now: std::time::Instant,
        probe: impl FnOnce(bool) -> Option<String>,
    ) -> Option<String> {
        if !vrr_active {
            self.vrr_overlay_warning = None;
            return None;
        }
        if let Some((active, at, cached)) = &self.vrr_overlay_warning
            && *active == vrr_active
            && now.saturating_duration_since(*at) < POLL_EVERY
        {
            return cached.clone();
        }
        let value = probe(vrr_active);
        self.vrr_overlay_warning = Some((vrr_active, now, value.clone()));
        value
    }

    /// The host's bitrate trial Undo returns from, while it may be undone.
    pub fn host_trial(&self) -> Option<&str> {
        let trials = &self.snapshot.as_ref()?.active_trials;
        trials
            .iter()
            .find(|trial| trial.remedy == RemedyId::BitrateStepdown && trial.can_undo)
            .map(|trial| trial.trial_id.as_str())
    }

    /// The host's Wi-Fi keep-awake trial Undo returns from, while it may be undone.
    pub fn host_keepawake_trial(&self) -> Option<&str> {
        let trials = &self.snapshot.as_ref()?.active_trials;
        trials
            .iter()
            .find(|trial| trial.remedy == RemedyId::WifiKeepAwake && trial.can_undo)
            .map(|trial| trial.trial_id.as_str())
    }

    /// The host's trial can no longer be undone: something else changed the bitrate since.
    pub fn replaced(&self) -> bool {
        self.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot
                .active_trials
                .iter()
                .any(|trial| trial.remedy == RemedyId::BitrateStepdown && !trial.can_undo)
        })
    }

    /// The mode Undo returns to while the stream still asks for the size the doctor chose
    /// (`mode`, at its current rate); none once the player chose another size.
    pub fn resize_undo(&self, mode: Reconfigure) -> Option<Reconfigure> {
        let (before, asked) = self.resized?;
        ((mode.width, mode.height) == (asked.width, asked.height)).then_some(Reconfigure {
            fps_millihz: mode.fps_millihz,
            ..before
        })
    }

    /// A resolution step-down went out from `before` to `asked`. A second one keeps the first's
    /// `before`: Undo returns to the size the player had.
    pub fn resized(&mut self, before: Reconfigure, asked: Reconfigure) {
        let before = self.resized.map_or(before, |(first, _)| first);
        self.resized = Some((before, asked));
    }

    pub fn resize_undone(&mut self) {
        self.resized = None;
    }

    /// What the stream can change now. A host with the doctor decides the bitrate step-down
    /// (its remedy is configurable), never while this device's own controllers own the bitrate,
    /// another request runs or the classic trial is in force; elsewhere the classic trial's offer
    /// (`trial`) decides.
    pub fn abilities(
        &self,
        trial: TrialOffer,
        automatic: bool,
        busy: bool,
        stream_kbps: u32,
        resize: bool,
    ) -> Abilities {
        let snapshot = self.snapshot.as_ref();
        let host = snapshot.and_then(|s| {
            s.eligible_remedies
                .iter()
                .find(|remedy| remedy.id == RemedyId::BitrateStepdown)
        });
        let bitrate = !self.applying
            && match host {
                Some(remedy) => {
                    remedy.configurable && !automatic && !busy && trial != TrialOffer::Undo
                }
                None => trial == TrialOffer::Try && self.host_trial().is_none(),
            };
        let keepawake_host = snapshot.and_then(|s| {
            s.eligible_remedies
                .iter()
                .find(|remedy| remedy.id == RemedyId::WifiKeepAwake)
        });
        let wifi_keepawake = !self.applying
            && keepawake_host.is_some_and(|remedy| remedy.configurable)
            && self.host_keepawake_trial().is_none();
        let live = snapshot
            .and_then(|s| s.encoder.as_ref())
            .map_or(0, |encoder| encoder.live_bitrate_kbps);
        Abilities {
            bitrate,
            live_kbps: if live > 0 { live } else { stream_kbps },
            resize: resize && !self.applying,
            wifi_keepawake,
        }
    }

    /// The step `pick` takes, with the stream's mode (`mode`) and the classic trial's offer
    /// (`trial`); none when it no longer applies.
    pub fn step(&self, pick: Pick, mode: Reconfigure, trial: TrialOffer) -> Option<Step> {
        match pick {
            Pick::Apply(Remedy::BitrateStepdown { on_host: true, .. }) => {
                Some(Step::HostApply(RemedyId::BitrateStepdown))
            }
            Pick::Apply(Remedy::BitrateStepdown { .. }) => {
                (trial == TrialOffer::Try).then_some(Step::Trial(TrialOffer::Try))
            }
            Pick::Apply(Remedy::WifiKeepAwake) => Some(Step::HostApply(RemedyId::WifiKeepAwake)),
            Pick::Apply(Remedy::ResolutionStepdown { width, height, .. }) => {
                Some(Step::Mode(Reconfigure {
                    width: u16::try_from(width).ok()?,
                    height: u16::try_from(height).ok()?,
                    fps_millihz: mode.fps_millihz,
                }))
            }
            Pick::UndoBitrate => match self.host_trial() {
                Some(id) => Some(Step::HostUndo(RemedyId::BitrateStepdown, id.to_owned())),
                None => (trial == TrialOffer::Undo).then_some(Step::Trial(TrialOffer::Undo)),
            },
            Pick::UndoWifiKeepAwake => self
                .host_keepawake_trial()
                .map(|id| Step::HostUndo(RemedyId::WifiKeepAwake, id.to_owned())),
            Pick::UndoResolution => self.resize_undo(mode).map(Step::Mode),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vrr_overlay_warning_cache_throttles_probes_within_poll_interval() {
        let mut doctor = DoctorV2::default();
        let t0 = Instant::now();
        let probes = std::cell::Cell::new(0u32);
        let probe = |active: bool| {
            probes.set(probes.get() + 1);
            active.then(|| "overlay off".to_owned())
        };
        assert_eq!(doctor.cached_vrr_overlay_warning(false, t0, probe), None);
        assert_eq!(probes.get(), 0, "inactive VRR never probes");

        assert_eq!(
            doctor
                .cached_vrr_overlay_warning(true, t0, probe)
                .as_deref(),
            Some("overlay off")
        );
        assert_eq!(probes.get(), 1);

        // Rapid draws inside POLL_EVERY reuse the cached warning without probing again.
        assert_eq!(
            doctor
                .cached_vrr_overlay_warning(true, t0 + POLL_EVERY / 2, probe)
                .as_deref(),
            Some("overlay off")
        );
        assert_eq!(probes.get(), 1);

        // Once POLL_EVERY elapses, the next look refreshes.
        assert_eq!(
            doctor
                .cached_vrr_overlay_warning(true, t0 + POLL_EVERY, probe)
                .as_deref(),
            Some("overlay off")
        );
        assert_eq!(probes.get(), 2);

        // Turning VRR off clears the cache so re-enabling probes immediately.
        assert_eq!(
            doctor.cached_vrr_overlay_warning(false, t0 + POLL_EVERY, probe),
            None
        );
        assert!(
            doctor
                .cached_vrr_overlay_warning(true, t0 + POLL_EVERY, probe)
                .is_some()
        );
        assert_eq!(probes.get(), 3);
    }
}
