//! Active display lease lifecycle: [`StreamPreparation`], [`Ready`], [`CaptureTarget`],
//! pause/resume transitions, settings updates, and virtual display [`retime`].
use super::Prepared;
use super::apply::{applied_mode, retry_refused_layout};
use super::mode_report::ModeReport;
use super::monitor_override::MonitorOverride;
use super::policy::{
    frame_policy, joined_report, profile_choice, resumed_profile, stream_mode, take_profile,
};
use super::scale::holds_layout_while_paused;
use crate::state::{Launch, Shared};
use anyhow::{Context, Result};
use butterpollo_config::config::Config;
use butterpollo_media_policy::{
    display_policy::HostDisplay,
    display_session_machine::{display_serves, display_shows_game, mode_resumes},
    framegen::{Policy, Rate},
    rtsp::Negotiated,
};
use butterpollo_session::session::{Preparation, Warnings};
use butterpollo_win_display::{
    display::{self, Guard, Retained},
    display_arrangement, hdr_profile,
};
use butterpollo_win_io::limiter;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

/// Only pending and connected streams own limiter changes. The retained game
/// display must not keep a global frame cap active after transport disconnects.
pub struct StreamPreparation {
    pub display: Arc<Ready>,
    _limiter: limiter::Lease,
}

impl Preparation<StreamPreparation> for StreamPreparation {
    fn prepared(&self) -> &Self {
        self
    }
    fn into_prepared(self: Box<Self>) -> Self {
        *self
    }
}

impl StreamPreparation {
    /// The stream shows Rubylight's virtual display, its own or a running game's.
    pub fn on_virtual_display(&self) -> bool {
        let prepared = self.display._state.lock().unwrap();
        prepared.virtual_mode || prepared.joined
    }

    pub fn report_limiter(
        &self,
        warnings: &butterpollo_session::session::Warnings,
        config: &butterpollo_config::config::Config,
    ) {
        let explicit = butterpollo_media_policy::framegen::limiter_mode(config)
            == butterpollo_media_policy::framegen::LimiterMode::Always;
        let framegen = self.display.framegen.lock().unwrap().clone();
        crate::runtime::with_limiter_warning_lock(|| {
            if let Some(message) = self._limiter.warning(&framegen, explicit) {
                warnings.set("display_limiter", message);
            } else {
                warnings.clear("display_limiter");
            }
        });
    }
}

impl Drop for StreamPreparation {
    fn drop(&mut self) {
        {
            // Capture the choice at the last transport's disconnect, before
            // a paused lease can observe unrelated local Win+P changes. The
            // state lock also serializes this boundary with resume's reapply.
            let mut prepared = self.display._state.lock().unwrap();
            let prev_active = self.display.active.fetch_sub(1, Ordering::AcqRel);
            let detach = prepared.machine.detach_stream();
            debug_assert_eq!(prev_active == 1, detach.capture_chosen_preferences);
            debug_assert_eq!(prev_active.saturating_sub(1), detach.phase.active_streams());
            if detach.capture_chosen_preferences {
                prepared.keep_chosen_preferences();
                let mut membership = self.display.override_membership.lock().unwrap();
                membership.generation = next_override_generation(membership.generation);
                if let Some(attached) = membership.attached.take() {
                    attached.detach_owner();
                }
            }
        }
        if let Some(retained) = &self.display.retained {
            retained.stream_stopped();
        }
    }
}

fn next_override_generation(current: u64) -> u64 {
    let next = current.wrapping_add(1);
    if next == 0 { 1 } else { next }
}

/// Tracks whether this `Ready` participates as an active owner of its bound
/// [`MonitorOverride`] so shared scopes clear only when the last active owner leaves.
struct OverrideMembership {
    is_owner: bool,
    attached: Option<Arc<MonitorOverride>>,
    /// Monotonic non-zero token bumped on detach, resume, and rebind so an in-flight
    /// monitor switch from an earlier session cannot cross a disconnect/resume boundary.
    generation: u64,
}

/// A game may keep its display across transport disconnects. The heartbeat
/// owns the resources, not the Ready Arc, so final teardown cannot form a cycle.
pub struct Ready {
    // Retain the leases until after the worker has joined. Streaming readers
    // use the published target, never the lock held over native display I/O.
    pub(super) _state: Arc<Mutex<Prepared>>,
    target: CaptureTarget,
    pub(super) mode: (u32, u32, u32, bool, bool),
    /// Effective refresh rate in millihertz (initialized from `mode.2` and updated by `retime`
    /// so subsequent `/resume` calls match a retimed display without retiming again).
    effective_rate: std::sync::atomic::AtomicU32,
    /// Stream refresh rate (millihertz) that `framegen` / the RTSS limiter was resolved for.
    /// Checked in [`Self::matches`] so a reconnect whose `/resume` rate differed from the
    /// retained display's `effective_rate` never skips reconciling the limiter.
    framegen_rate: std::sync::atomic::AtomicU32,
    /// Per-display generation token for asynchronous live FPS retiming.
    live_retime_gen: AtomicU64,
    /// The latest of the HDR changes [`Self::switch_hdr_live`] was asked for.
    live_hdr_gen: AtomicU64,
    /// The HDR state asked of the display last, which a resume compares.
    display_hdr: Mutex<Option<bool>>,
    virtual_mode: bool,
    headless_fallback: bool,
    client_display: Option<HostDisplay>,
    virtual_layout: Option<String>,
    pub(super) exclusive_layout: bool,
    /// What the device or its app chose for the time after the stream
    /// (`stream::after_stream_overrides`), over the host's settings.
    after_stream: Mutex<std::collections::BTreeMap<String, String>>,
    /// The identity of the virtual display it streams, and whether that is a
    /// running game's it joined ([`super::record_game_display`]).
    pub(super) identity: Option<String>,
    pub(super) joined: bool,
    /// One game window's stream (`Ready::window`): never kept for a
    /// reconnect, whose launch prepares and checks the window again.
    game_window: bool,
    /// Whether this `Ready` owns an active slot on its bound [`MonitorOverride`]
    /// (`is_owner = true` for primary/shared owners, `false` for joined non-owners/guests).
    override_membership: Mutex<OverrideMembership>,
    /// The launch's policy, or the stream request's once `retime` raised it.
    pub(super) framegen: Mutex<Policy>,
    mode_report: ModeReport,
    /// The size a stream turned to, for the heartbeat to give its display.
    turned: Arc<Mutex<Option<(u32, u32)>>>,
    stop: Arc<AtomicBool>,
    pub(super) active: Arc<AtomicUsize>,
    retained: Option<Arc<Retained>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Ready {
    pub fn prepare((prepared, limiter): (Prepared, limiter::Lease)) -> Result<StreamPreparation> {
        let target = CaptureTarget::new(prepared.capture_target());
        let mode = prepared.mode;
        let display_hdr = prepared.display_hdr;
        let virtual_mode = prepared.virtual_mode;
        let headless_fallback = prepared.headless_fallback;
        let client_display = prepared.client_display;
        let virtual_layout = prepared.virtual_layout.clone();
        let exclusive_layout = prepared
            ._arrangement
            .as_ref()
            .is_some_and(display_arrangement::Lease::exclusive);
        let framegen = prepared.framegen.clone();
        let mode_report = prepared.mode_report.clone();
        let retained = prepared._retained.clone();
        let identity = prepared.identity.clone();
        let joined = prepared.joined;
        let state = Arc::new(Mutex::new(prepared));
        let stop = Arc::new(AtomicBool::new(false));
        let worker_state = state.clone();
        let worker_target = target.clone();
        let worker_stop = stop.clone();
        let turned = Arc::new(Mutex::new(None));
        let worker_turned = turned.clone();
        let active = Arc::new(AtomicUsize::new(1));
        let worker_active = active.clone();
        let worker = std::thread::Builder::new()
            .name("game-display-lease".into())
            .spawn(move || {
                let mut heartbeat =
                    butterpollo_media_policy::display_policy::HeartbeatThrottle::default();
                while !worker_stop.load(Ordering::Acquire) {
                    let taken = worker_turned.lock().unwrap().take();
                    let active = worker_active.load(Ordering::Acquire) != 0;
                    let needs_work = {
                        let prepared = worker_state.lock().unwrap();
                        prepared.needs_heartbeat(active) || taken.is_some()
                    };
                    if needs_work {
                        butterpollo_win_io::input::keep_on_input_desktop();
                    }
                    let mut prepared = worker_state.lock().unwrap();
                    let result = if needs_work {
                        prepared.feed(active)
                    } else {
                        Ok(())
                    };
                    if let Some(to) = taken {
                        let followed = prepared.follow_shape(to);
                        prepared.mode_report.followed(&followed);
                    }
                    let has_armed_work = prepared.needs_heartbeat(active);
                    let base_tick = if !has_armed_work && result.is_ok() {
                        Duration::from_secs(1)
                    } else if active || result.is_err() || prepared.machine.recovery.pending {
                        Duration::from_millis(100)
                    } else {
                        Duration::from_millis(250)
                    };
                    let current = prepared.capture_target();
                    worker_target.publish(current);
                    drop(prepared);
                    match &result {
                        Ok(()) => {
                            if heartbeat.note_ok() {
                                tracing::info!("game display heartbeat recovered");
                            }
                        }
                        Err(error) => {
                            if heartbeat.note_error(&error.to_string()) {
                                tracing::warn!(%error, "game display heartbeat failed");
                            }
                        }
                    }
                    let tick = heartbeat.next_tick(base_tick, Duration::from_secs(1));
                    std::thread::park_timeout(tick);
                }
            })?;
        if let Some(retained) = &retained {
            retained.stream_started();
        }
        let initial_override = target.override_state();
        initial_override.attach_owner(false);
        let override_membership = Mutex::new(OverrideMembership {
            is_owner: true,
            attached: Some(initial_override),
            generation: 1,
        });
        let display = Arc::new(Self {
            _state: state,
            target,
            mode,
            effective_rate: std::sync::atomic::AtomicU32::new(mode.2),
            framegen_rate: std::sync::atomic::AtomicU32::new(mode.2),
            live_retime_gen: AtomicU64::new(0),
            live_hdr_gen: AtomicU64::new(0),
            display_hdr: Mutex::new(display_hdr),
            virtual_mode,
            headless_fallback,
            client_display,
            virtual_layout,
            exclusive_layout,
            after_stream: Mutex::default(),
            identity,
            joined,
            game_window: false,
            override_membership,
            framegen: Mutex::new(framegen),
            mode_report,
            turned,
            stop,
            active,
            retained,
            worker: Some(worker),
        });
        Ok(StreamPreparation {
            display,
            _limiter: limiter,
        })
    }

    /// A stream of one game window, a Nucleus Co-op player's: no display is
    /// prepared, changed or kept, and no frame limit is set.
    pub fn window(
        h: &Shared,
        stream: &Negotiated,
        config: &Config,
        first: String,
        mut follow: Box<dyn FnMut() -> Result<String> + Send>,
        warnings: Arc<Warnings>,
    ) -> Result<StreamPreparation> {
        let mut framegen =
            Policy::resolve(config, Rate(stream.fps_millihz()), false, "none", false)?;
        framegen.capture = "wgc".into();
        framegen.enabled = false;
        let limiter = limiter::Lease::acquire(&h.directory, config, &framegen)?;
        let target = CaptureTarget::new((first.clone(), 0));
        let mode_report =
            ModeReport::new(warnings.clone(), (None, None, None), stream.fps_millihz());
        let display_hdr = butterpollo_media_policy::display_policy::requested_display_hdr(
            config, stream.hdr, false,
        );
        let prepared = Prepared::bare(
            h,
            first.clone(),
            framegen.clone(),
            stream_mode(stream),
            display_hdr,
            mode_report.clone(),
        );
        let stop = Arc::new(AtomicBool::new(false));
        let worker = std::thread::Builder::new()
            .name("game-window".into())
            .spawn({
                let (target, stop) = (target.clone(), stop.clone());
                move || {
                    let mut last = first;
                    while !stop.load(Ordering::Acquire) {
                        match follow() {
                            Ok(next) => {
                                if next != last {
                                    tracing::info!(from = %last, to = %next, "the stream's game window was replaced");
                                    target.publish((next.clone(), 0));
                                    last = next;
                                }
                                warnings.clear("capture_window");
                            }
                            Err(error) => warnings.set(
                                "capture_window",
                                format!("{error:#}; the stream waits for it to return"),
                            ),
                        }
                        std::thread::park_timeout(Duration::from_millis(100));
                    }
                }
            })?;
        let mode = stream_mode(stream);
        let initial_override = target.override_state();
        initial_override.attach_owner(false);
        let override_membership = Mutex::new(OverrideMembership {
            is_owner: true,
            attached: Some(initial_override),
            generation: 1,
        });
        let display = Arc::new(Self {
            _state: Arc::new(Mutex::new(prepared)),
            target,
            mode,
            effective_rate: std::sync::atomic::AtomicU32::new(mode.2),
            framegen_rate: std::sync::atomic::AtomicU32::new(mode.2),
            live_retime_gen: AtomicU64::new(0),
            live_hdr_gen: AtomicU64::new(0),
            display_hdr: Mutex::new(display_hdr),
            virtual_mode: false,
            headless_fallback: false,
            client_display: None,
            virtual_layout: None,
            exclusive_layout: false,
            after_stream: Mutex::default(),
            identity: None,
            joined: false,
            game_window: true,
            override_membership,
            framegen: Mutex::new(framegen),
            mode_report,
            turned: Arc::new(Mutex::new(None)),
            stop,
            active: Arc::new(AtomicUsize::new(1)),
            retained: None,
            worker: Some(worker),
        });
        Ok(StreamPreparation {
            display,
            _limiter: limiter,
        })
    }

    pub fn resume(
        self: Arc<Self>,
        directory: &std::path::Path,
        config: &Config,
        warnings: Arc<Warnings>,
    ) -> Result<StreamPreparation> {
        let framegen = self.framegen.lock().unwrap().clone();
        let limiter = limiter::Lease::acquire(directory, config, &framegen)?;
        retry_refused_layout(|| {
            butterpollo_win_io::input::on_input_desktop(|| -> Result<()> {
                let mut prepared = self._state.lock().unwrap();
                let has_arrangement = prepared._arrangement.is_some();
                let warm = prepared.try_warm_resume();
                resume_or_fallback(
                    warm,
                    |applied| {
                        if has_arrangement {
                            self.mode_report.publish(Ok(applied));
                        }
                    },
                    || {
                        let fed = prepared.display.as_mut().map_or(Ok(false), Guard::resume);
                        prepared.finish_feed_with(fed, false)?;
                        if prepared._arrangement.is_some() {
                            prepared.lay_out_again()?;
                            if let Some(display) = &prepared.display {
                                display.apply_virtual_mode("after resume layout");
                            }
                            self.mode_report.publish(applied_mode(&prepared.output));
                        }
                        prepared.put_scale_back()
                    },
                )?;
                let prev_active = self.active.fetch_add(1, Ordering::AcqRel);
                prepared.machine.attach_stream();
                if prev_active == 0 {
                    let mut membership = self.override_membership.lock().unwrap();
                    membership.generation = next_override_generation(membership.generation);
                    if membership.is_owner && membership.attached.is_none() {
                        let current = self.target.override_state();
                        current.attach_owner(true);
                        membership.attached = Some(current);
                    }
                }
                self.target.publish(prepared.capture_target());
                Ok(())
            })
        })?;
        self.mode_report.attach(warnings);
        if let Some(retained) = &self.retained {
            retained.stream_started();
        }
        if let Some(worker) = &self.worker {
            worker.thread().unpark();
        }
        Ok(StreamPreparation {
            display: self,
            _limiter: limiter,
        })
    }

    pub fn note_hdr_fallback(&self) {
        self.mode_report.hdr_fell_back();
    }

    pub fn clear_hdr_fallback(&self) {
        self.mode_report.hdr_restored();
    }

    /// Re-query the display's active mode after preparation commands have run (#229).
    /// Zero overhead when the display already matched the requested resolution; when
    /// `display_resolution` was warned (e.g. a multiseat RDP display or QRes script),
    /// polls briefly for the resize to settle and republishes the updated mode.
    pub fn recheck_mode_after_prep(&self) {
        if self.game_window {
            return;
        }
        let Some(requested) = self.mode_report.needs_resolution_recheck() else {
            return;
        };
        let output = self.output();
        let actual = poll_mode_for_resolution(
            requested,
            10,
            Duration::from_millis(25),
            || butterpollo_win_io::input::on_input_desktop(|| applied_mode(&output)),
            std::thread::sleep,
        );
        if let Ok((w, h, _, _)) = &actual
            && (*w, *h) == requested
        {
            tracing::info!(
                output = %output,
                width = w,
                height = h,
                "display resolution now matches after preparation commands"
            );
        }
        self.mode_report.publish(actual);
    }

    /// Like [`Self::follow_settings`], but preserves a retained display's exact
    /// fractional `effective_rate` (e.g. `59.940` Hz) when `/resume` only carries
    /// the rounded integer rate (`60` fps), so `resume()` does not briefly
    /// reacquire RTSS at `60.000` before RTSP `ANNOUNCE` confirms `59.940`.
    pub fn follow_resume_settings(
        &self,
        app: Option<&butterpollo_session::state::App>,
        launch: &Launch,
        stream: &Negotiated,
        config: &Config,
    ) -> Result<()> {
        let effective = self.effective_rate.load(Ordering::Acquire);
        if keeps_fractional_launch_rate(effective, stream) {
            let mut preserved = stream.clone();
            preserved.rate_millihz = effective;
            return self.follow_settings(app, launch, &preserved, config);
        }
        self.follow_settings(app, launch, stream, config)
    }

    pub fn follow_settings(
        &self,
        app: Option<&butterpollo_session::state::App>,
        launch: &Launch,
        stream: &Negotiated,
        config: &Config,
    ) -> Result<()> {
        let virtual_mode = self._state.lock().unwrap().virtual_mode;
        let (framegen, _) = frame_policy(app, launch, stream, config, virtual_mode)?;
        let choice = profile_choice(launch);
        let mut prepared = self._state.lock().unwrap();
        prepared.framegen = framegen.clone();
        *self.framegen.lock().unwrap() = framegen;
        self.framegen_rate
            .store(stream.fps_millihz(), Ordering::Release);
        prepared.machine.hold_layout_while_paused = holds_layout_while_paused(
            config,
            prepared
                ._arrangement
                .as_ref()
                .is_some_and(display_arrangement::Lease::exclusive),
        );
        let applies = prepared.mode.3 && !prepared.joined;
        let Some(profile) = resumed_profile(
            applies,
            prepared.profile_choice.as_deref(),
            choice.as_deref(),
        ) else {
            return Ok(());
        };
        tracing::info!(output = %prepared.output, profile = ?profile, "the device's HDR profile changed while its stream was paused; the resume applies it");
        prepared.recovery_profile = profile.clone();
        let state: &mut Prepared = &mut prepared;
        let applied = butterpollo_win_io::input::on_input_desktop(|| {
            take_profile(
                &mut state._profile,
                profile.as_deref(),
                |held, profile| match held {
                    Some(lease) => lease.switch(&state.output, profile).map(|()| None),
                    None => hdr_profile::Lease::acquire(&state.output, profile).map(Some),
                },
            )
        });
        applied.context("the HDR profile could not be applied on resume")?;
        prepared.profile_choice = choice;
        Ok(())
    }

    pub fn kept_for_reconnect(&self) -> bool {
        !self.game_window
    }

    fn matches_display_hdr(&self, stream: &Negotiated, config: &Config) -> bool {
        *self.display_hdr.lock().unwrap()
            == butterpollo_media_policy::display_policy::requested_display_hdr(
                config,
                stream.hdr,
                self.virtual_mode,
            )
    }

    pub fn matches(&self, stream: &Negotiated, config: &Config) -> bool {
        let mode = (
            self.mode.0,
            self.mode.1,
            self.effective_rate.load(Ordering::Acquire),
            self.mode.3,
            self.mode.4,
        );
        mode == stream_mode(stream)
            && self.framegen_rate.load(Ordering::Acquire) == stream.fps_millihz()
            && self.matches_display_hdr(stream, config)
    }

    pub fn resumes(&self, stream: &Negotiated, config: &Config) -> bool {
        mode_resumes(self.mode, stream_mode(stream)) && self.matches_display_hdr(stream, config)
    }

    pub fn serves(&self, requested: Option<HostDisplay>, layout: &str) -> bool {
        display_serves(
            self.client_display,
            self.virtual_layout.as_deref(),
            requested,
            layout,
        )
    }

    pub fn shows(&self, game: Option<&str>) -> bool {
        display_shows_game(self.identity.as_deref(), game)
    }

    pub fn display_identity(&self) -> Option<&str> {
        self.identity.as_deref()
    }

    pub fn is_joined(&self) -> bool {
        self.joined
    }

    pub fn is_headless_fallback(&self) -> bool {
        self.headless_fallback
    }

    pub fn output(&self) -> String {
        self.target.current().0
    }

    pub fn exclusive_layout(&self) -> bool {
        self.exclusive_layout
    }

    /// Keep what the launch's device or app chose for the time after the stream.
    pub(crate) fn set_after_stream(&self, chosen: std::collections::BTreeMap<String, String>) {
        *self.after_stream.lock().unwrap() = chosen;
    }

    /// How long this display is kept without a stream (None: until its app closes), with the
    /// device's or app's own choice over `host`. `suspended` is a game Quick Suspend paused.
    pub(crate) fn kept_for(&self, host: &Config, suspended: bool) -> Option<Duration> {
        let chosen = self.after_stream.lock().unwrap();
        let config = if chosen.is_empty() {
            std::borrow::Cow::Borrowed(host)
        } else {
            let mut config = host.clone();
            config.values.extend(
                chosen
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone())),
            );
            std::borrow::Cow::Owned(config)
        };
        if suspended {
            crate::quick_suspend::paused_display_timeout(&config)
        } else {
            config.display_disconnect_delay(self.exclusive_layout)
        }
    }

    pub fn capture_target(&self) -> (String, u64) {
        self.target.current()
    }

    pub fn capture_target_with_override(&self) -> ((String, u64), bool) {
        self.target.current_with_override()
    }

    pub fn is_game_window(&self) -> bool {
        self.game_window
    }

    pub fn active_streams(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    pub fn display_target(&self) -> (String, u64) {
        self.target.display_target()
    }

    pub fn prepared_display_target(&self) -> (String, u64) {
        self.target.prepared_display_target()
    }

    pub fn set_monitor_override(&self, display: Option<String>) -> bool {
        self.target.set_monitor_override(display)
    }

    /// Returns the current non-zero ownership generation when this `Ready` is actively
    /// attached as an owner of its bound [`MonitorOverride`].
    pub fn monitor_override_generation(&self) -> Option<u64> {
        let membership = self.override_membership.lock().unwrap();
        membership
            .attached
            .is_some()
            .then_some(membership.generation)
    }

    /// Atomically executes a live monitor switch transaction for `expected_generation`:
    /// serializes against all concurrent switches targeting the same shared [`MonitorOverride`],
    /// verifies ownership and `still_active()` under the membership lock, updates the override,
    /// reads the resulting [`Self::output`], and invokes `publish(output, changed)` before
    /// releasing the per-target transaction lock.
    ///
    /// Returns `None` if this owner disconnected, stopped, or was resumed by a newer session so
    /// an in-flight switch cannot cross a disconnect/resume boundary or publish stale outputs
    /// out of order.
    pub fn commit_monitor_override_if_owned<R>(
        &self,
        expected_generation: u64,
        display: Option<String>,
        mut still_active: impl FnMut() -> bool,
        publish: impl FnOnce(String, bool) -> R,
    ) -> Option<R> {
        if expected_generation == 0 {
            return None;
        }
        let attached = {
            let membership = self.override_membership.lock().unwrap();
            if membership.generation != expected_generation {
                return None;
            }
            membership.attached.clone()?
        };
        let tx_lock = switch_transaction_lock(&attached);
        let _tx = tx_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (changed, output) = {
            let membership = self.override_membership.lock().unwrap();
            if membership.generation != expected_generation || !still_active() {
                return None;
            }
            let current = membership.attached.as_ref()?;
            if !Arc::ptr_eq(current, &attached) {
                return None;
            }
            let changed = current.set_if_owned(display)?;
            let output = self.output();
            (changed, output)
        };
        if !still_active() {
            return None;
        }
        Some(publish(output, changed))
    }

    /// Serializes a full live monitor switch transaction for `s` targeting `selected`:
    /// validates ownership, updates the shared [`MonitorOverride`], reads the resolved
    /// [`Self::output`], and publishes the new target to `s` and all bound followers before
    /// releasing the per-target transaction lock.
    ///
    /// Returns `Some((resolved_output, changed))` on success, or `None` if `s` stopped or lost
    /// display ownership.
    pub fn apply_monitor_switch(
        &self,
        h: &Shared,
        s: &Arc<crate::state::Session>,
        selected: &str,
    ) -> Option<(String, bool)> {
        let expected_gen = s.monitor_switch_generation.load(Ordering::Acquire);
        let prepared_display = self.prepared_display_target().0;
        let next_override = butterpollo_media_policy::monitor_switch::override_for_selection(
            selected,
            &prepared_display,
        );
        self.commit_monitor_override_if_owned(
            expected_gen,
            next_override,
            || !s.stopping() && s.monitor_switch_generation.load(Ordering::Acquire) == expected_gen,
            |output, changed| {
                Self::publish_monitor_switch_outputs(h, s, &output, selected);
                (output, changed)
            },
        )
    }

    /// Publishes a resolved monitor switch output and cursor target to `s` and any active
    /// follower sessions sharing its switch scope (or legacy guest sessions following the
    /// owner's game).
    pub fn publish_monitor_switch_outputs(
        h: &Shared,
        s: &Arc<crate::state::Session>,
        target_output: &str,
        cursor_display: &str,
    ) {
        *s.output
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = target_output.to_owned();
        s.client_cursor.follow_output(cursor_display);
        let scope = s
            .switch_scope
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let legacy_guest_fallback = scope.is_none() && owns_guest_game(h, s);
        let followers: Vec<Arc<crate::state::Session>> = if scope.is_some() || legacy_guest_fallback
        {
            h.sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .active
                .values()
                .filter(|other| {
                    other.launch.id != s.launch.id
                        && !other.stopping()
                        && match &scope {
                            Some(scope) => {
                                other
                                    .switch_scope
                                    .read()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .as_deref()
                                    == Some(scope)
                            }
                            None => other.launch.guest().is_some(),
                        }
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        for follower in followers {
            *follower
                .output
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = target_output.to_owned();
            follower.client_cursor.follow_output(cursor_display);
        }
    }

    pub fn clear_monitor_override_if(&self, expected: &str) -> bool {
        self.target.clear_monitor_override_if(expected)
    }

    pub fn bind_monitor_override(
        &self,
        shared: Arc<MonitorOverride>,
        is_owner: bool,
    ) -> Option<u64> {
        let mut membership = self.override_membership.lock().unwrap();
        if membership
            .attached
            .as_ref()
            .is_some_and(|prev| Arc::ptr_eq(prev, &shared))
        {
            membership.is_owner = is_owner;
            if !is_owner && let Some(prev) = membership.attached.take() {
                membership.generation = next_override_generation(membership.generation);
                prev.detach_owner();
            }
            return membership
                .attached
                .is_some()
                .then_some(membership.generation);
        }
        if let Some(prev) = membership.attached.take() {
            prev.detach_owner();
        }
        self.target.bind_monitor_override(shared.clone());
        membership.is_owner = is_owner;
        membership.generation = next_override_generation(membership.generation);
        if is_owner && self.active.load(Ordering::Acquire) > 0 {
            shared.attach_owner(false);
            membership.attached = Some(shared);
        }
        membership
            .attached
            .is_some()
            .then_some(membership.generation)
    }

    pub fn has_monitor_override(&self) -> bool {
        self.target.has_monitor_override()
    }

    pub fn target_revision(&self) -> u64 {
        self.target.revision()
    }

    pub(crate) fn target_revision_watch(
        &self,
    ) -> (Arc<AtomicU64>, u64, std::sync::Weak<MonitorOverride>) {
        self.target.revision_watch()
    }

    pub fn show_app_window(&self, window: Option<String>) -> bool {
        self.target.show_window(window)
    }

    pub fn capture(&self) -> String {
        self.framegen.lock().unwrap().capture.clone()
    }

    pub fn framegen(&self) -> Policy {
        self.framegen.lock().unwrap().clone()
    }

    pub fn next_live_retime_gen(&self) -> u64 {
        self.live_retime_gen.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn live_retime_gen(&self) -> u64 {
        self.live_retime_gen.load(Ordering::Acquire)
    }

    /// Retime this stream's exclusively owned virtual display in place during a
    /// live FPS change, going through the virtual display lease so missing
    /// driver modes are offered, `VirtualDisplay` mode state stays synchronized,
    /// actual current dimensions are preserved, and shared leases are never lowered.
    pub fn retime_virtual_live(
        &self,
        rate: Rate,
        stream_rate: u32,
        requested_hdr: Option<bool>,
    ) -> Option<u32> {
        if self.has_monitor_override() || self.active.load(Ordering::Acquire) > 1 {
            return None;
        }
        let prepared = self._state.lock().unwrap();
        if prepared.joined || !prepared.virtual_mode {
            return None;
        }
        let guard = prepared.display.as_ref()?;
        if !guard.is_virtual() {
            return None;
        }
        let (width, height) = guard
            .virtual_current_mode()
            .map_or(prepared.recovery_dimensions, |(w, h, _)| (w, h));
        let applied = guard.retime_virtual_rate(rate);
        prepared.mode_report.retime(
            (Some((width, height)), Some(rate.0), requested_hdr),
            stream_rate,
        );
        prepared.mode_report.publish(applied_mode(&prepared.output));
        if applied.is_some() {
            self.effective_rate.store(stream_rate, Ordering::Release);
        }
        applied
    }

    /// What this stream asks its display for when its settings change from `before` to `after`
    /// ([`butterpollo_media_policy::display_policy::rtx_hdr_display_change`]).
    pub fn rtx_hdr_change(
        &self,
        before: &Config,
        after: &Config,
        stream_hdr: bool,
    ) -> Option<Option<bool>> {
        if self.joined || self.game_window {
            return None;
        }
        butterpollo_media_policy::display_policy::rtx_hdr_display_change(
            before,
            after,
            stream_hdr,
            self.virtual_mode || self.retained.is_some(),
        )
    }

    pub fn next_live_hdr_gen(&self) -> u64 {
        self.live_hdr_gen.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Changes the HDR state of this stream's own display while it streams, and says on its card
    /// how that went. `generation` is from [`Self::next_live_hdr_gen`]: a later change wins. Also
    /// while the stream shows another monitor of the PC, which keeps its state: the stream comes
    /// back to its own display, and needs it in the new one then.
    /// None when there was one; false when the display kept its state.
    pub fn switch_hdr_live(
        &self,
        generation: u64,
        requested: Option<bool>,
    ) -> Result<Option<bool>> {
        let mut prepared = self._state.lock().unwrap();
        if self.live_hdr_gen.load(Ordering::Acquire) != generation {
            return Ok(None);
        }
        let switched = match (&mut prepared.display, &self.retained) {
            (Some(guard), _) => guard.switch_hdr(requested),
            (None, Some(retained)) => retained.switch_hdr(requested),
            (None, None) => Ok(false),
        };
        self.note_hdr_switch(
            requested,
            matches!(switched, Ok(true)),
            applied_mode(&prepared.output),
        );
        switched.map(Some)
    }

    /// `requested` is what the display shows from now on when it `switched`: a resume expects it.
    pub(super) fn note_hdr_switch(
        &self,
        requested: Option<bool>,
        switched: bool,
        actual: Result<super::AppliedMode>,
    ) {
        if switched {
            *self.display_hdr.lock().unwrap() = requested;
        }
        self.mode_report.request_hdr(requested);
        self.mode_report.publish(actual);
    }
}

/// Expected vs observed live state of a paused virtual display on resume.
struct WarmResumeMatch {
    layout_matches: bool,
    expected_mode: (u32, u32, u32),
    actual_mode: (u32, u32, u32),
    expected_hdr: Option<bool>,
    actual_hdr: bool,
    expected_scale: Option<u32>,
    actual_scale: Option<u32>,
}

impl WarmResumeMatch {
    fn is_warm_noop(&self) -> bool {
        if !self.layout_matches {
            return false;
        }
        if !display::timing_matches(self.expected_mode, self.actual_mode) {
            return false;
        }
        if let Some(expected_hdr) = self.expected_hdr
            && self.actual_hdr != expected_hdr
        {
            return false;
        }
        self.expected_scale
            .is_none_or(|expected_scale| self.actual_scale == Some(expected_scale))
    }
}

fn resume_or_fallback(
    warm: Option<super::AppliedMode>,
    on_warm: impl FnOnce(super::AppliedMode),
    fallback: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    if let Some(applied) = warm {
        on_warm(applied);
        Ok(true)
    } else {
        fallback()?;
        Ok(false)
    }
}

impl Prepared {
    /// Checks in a single `Topology::query()` + `monitors()` pass whether a paused
    /// virtual display is already active in the exact target layout, mode, HDR, and
    /// DPI scale. If so, renews only the driver lease and skips redundant layout,
    /// mode, and DPI mutations.
    fn try_warm_resume(&mut self) -> Option<super::AppliedMode> {
        if self._retained.is_some()
            || self.machine.recovery.pending
            || self
                .machine
                .departure_unsettled(display_arrangement::departures())
        {
            return None;
        }
        let guard = self.display.as_ref()?;
        if !guard.is_virtual() {
            return None;
        }
        let topology = display::Topology::query().ok()?;
        let monitors = topology.monitors();
        let (monitor, expected_mode, expected_hdr) = guard.virtual_warm_state(&monitors)?;
        let layout_matches = if let Some(arrangement) = &self._arrangement {
            let current_nodes = topology.nodes_of_monitors(&monitors).ok()?;
            let mut retained = self.remote_monitors();
            retained.extend(self.machine.layout_watch.kept().iter().cloned());
            arrangement.matches_current(&current_nodes, &monitors, &self.output, &retained)
        } else {
            true
        };
        let devmode = display::mode(&monitor.display_name).ok()?;
        let refresh = topology.refresh(&monitor.device_id).ok()?;
        let actual_mode = (devmode.dmPelsWidth, devmode.dmPelsHeight, refresh.0);
        let actual_hdr = monitor.hdr_enabled;
        let expected_scale_cfg = self.scale_baseline.map_or(self.recovery_scale, i64::from);
        let (expected_scale, actual_scale) = if expected_scale_cfg == 0 {
            (None, None)
        } else {
            let want = display::scale_percent(
                expected_scale_cfg,
                self.recovery_dimensions.0,
                self.recovery_dimensions.1,
            )
            .ok()?;
            let actual = display::dpi_scale(monitor).ok();
            (Some(want), actual)
        };
        let check = WarmResumeMatch {
            layout_matches,
            expected_mode,
            actual_mode,
            expected_hdr,
            actual_hdr,
            expected_scale,
            actual_scale,
        };
        if !check.is_warm_noop() {
            return None;
        }
        if let Err(error) = self.display.as_mut()?.renew_virtual() {
            tracing::debug!(
                output = %self.output,
                error = %format!("{error:#}"),
                "warm resume renewal failed; falling back to full display resume"
            );
            return None;
        }
        tracing::info!(
            output = %self.output,
            width = actual_mode.0,
            height = actual_mode.1,
            refresh_millihz = actual_mode.2,
            hdr = actual_hdr,
            "resumed virtual display via warm no-op fast path"
        );
        Some((actual_mode.0, actual_mode.1, actual_mode.2, actual_hdr))
    }
}

#[cfg(test)]
mod warm_resume_tests {
    use super::*;

    fn matched() -> WarmResumeMatch {
        WarmResumeMatch {
            layout_matches: true,
            expected_mode: (2560, 1440, 120_000),
            actual_mode: (2560, 1440, 119_880),
            expected_hdr: Some(true),
            actual_hdr: true,
            expected_scale: Some(150),
            actual_scale: Some(150),
        }
    }

    #[test]
    fn warm_resume_matches_exact_state_including_rational_refresh_and_skips_fallback() {
        assert!(matched().is_warm_noop());

        let mut published = None;
        let mut fallback_called = false;
        let used_fast = resume_or_fallback(
            Some((2560, 1440, 119_880, true)),
            |applied| published = Some(applied),
            || {
                fallback_called = true;
                Ok(())
            },
        )
        .unwrap();
        assert!(used_fast);
        assert_eq!(published, Some((2560, 1440, 119_880, true)));
        assert!(!fallback_called);
    }

    #[test]
    fn warm_resume_falls_back_on_any_layout_mode_hdr_or_scale_mismatch() {
        let mut layout_bad = matched();
        layout_bad.layout_matches = false;
        assert!(!layout_bad.is_warm_noop());

        let mut res_bad = matched();
        res_bad.actual_mode = (1920, 1080, 120_000);
        assert!(!res_bad.is_warm_noop());

        let mut rate_bad = matched();
        rate_bad.actual_mode = (2560, 1440, 60_000);
        assert!(!rate_bad.is_warm_noop());

        let mut hdr_bad = matched();
        hdr_bad.actual_hdr = false;
        assert!(!hdr_bad.is_warm_noop());

        let mut scale_bad = matched();
        scale_bad.actual_scale = Some(125);
        assert!(!scale_bad.is_warm_noop());

        let mut scale_missing = matched();
        scale_missing.actual_scale = None;
        assert!(!scale_missing.is_warm_noop());

        // When no HDR or DPI scale is enforced, either live value still passes.
        let mut unpinned = matched();
        unpinned.expected_hdr = None;
        unpinned.actual_hdr = false;
        unpinned.expected_scale = None;
        unpinned.actual_scale = None;
        assert!(unpinned.is_warm_noop());

        let mut published = None;
        let mut fallback_called = false;
        let used_fast = resume_or_fallback(
            None,
            |applied| published = Some(applied),
            || {
                fallback_called = true;
                Ok(())
            },
        )
        .unwrap();
        assert!(!used_fast);
        assert!(published.is_none());
        assert!(fallback_called);
    }
}

/// Poll `query` up to `retries` additional times (spaced by `step`) until the
/// display's `(width, height)` matches `requested` (#229).
pub(super) fn poll_mode_for_resolution(
    requested: (u32, u32),
    retries: usize,
    step: Duration,
    mut query: impl FnMut() -> Result<super::AppliedMode>,
    mut sleep: impl FnMut(Duration),
) -> Result<super::AppliedMode> {
    let mut last = query();
    for _ in 0..retries {
        if matches!(&last, Ok((w, h, _, _)) if (*w, *h) == requested) {
            break;
        }
        sleep(step);
        last = query();
    }
    last
}

impl Ready {
    pub fn follow_shape(&self, size: (u32, u32)) {
        *self.turned.lock().unwrap() = Some(size);
        if let Some(worker) = &self.worker {
            worker.thread().unpark();
        }
    }

    pub fn log_display_diagnostics(&self, stage: &str) {
        let mut prepared = self._state.lock().unwrap();
        prepared.log_display_diagnostics(stage);
    }

    pub fn display_swap_chain(&self) -> Option<bool> {
        let mut prepared = self._state.lock().unwrap();
        let monitor = prepared.display.as_mut()?.monitor_status()?;
        Some(monitor.swap_chain)
    }

    pub fn drain_display_log(&self) {
        let mut prepared = self._state.lock().unwrap();
        if let Some(display) = prepared.display.as_mut() {
            display.drain_display_log();
        }
    }
}

/// Only copies and publication hold this lock. Lease renewal, topology queries
/// and restoration must finish before publishing a new capture identity.
#[derive(Clone)]
pub(super) struct CaptureTarget {
    display: Arc<Mutex<(String, u64)>>,
    window: Arc<Mutex<Option<String>>>,
    monitor_override: Arc<Mutex<Arc<MonitorOverride>>>,
    revision: Arc<AtomicU64>,
}

impl CaptureTarget {
    pub(super) fn new(target: (String, u64)) -> Self {
        Self {
            display: Arc::new(Mutex::new(target)),
            window: Arc::new(Mutex::new(None)),
            monitor_override: Arc::new(Mutex::new(Arc::new(MonitorOverride::default()))),
            revision: Arc::new(AtomicU64::new(1)),
        }
    }
    fn override_state(&self) -> Arc<MonitorOverride> {
        self.monitor_override.lock().unwrap().clone()
    }
    pub(super) fn bind_monitor_override(&self, shared: Arc<MonitorOverride>) {
        let mut slot = self.monitor_override.lock().unwrap();
        if !Arc::ptr_eq(&slot, &shared) {
            *slot = shared;
            self.revision.fetch_add(1, Ordering::AcqRel);
        }
    }
    pub(super) fn current(&self) -> (String, u64) {
        self.current_with_override().0
    }
    pub(super) fn current_with_override(&self) -> ((String, u64), bool) {
        if let Some(overridden) = self.override_state().current() {
            return (overridden, true);
        }
        let target = match &*self.window.lock().unwrap() {
            Some(window) => (window.clone(), 0),
            None => self.display.lock().unwrap().clone(),
        };
        (target, false)
    }
    pub(super) fn display_target(&self) -> (String, u64) {
        if let Some(overridden) = self.override_state().current() {
            return overridden;
        }
        self.display.lock().unwrap().clone()
    }
    pub(super) fn prepared_display_target(&self) -> (String, u64) {
        self.display.lock().unwrap().clone()
    }
    pub(super) fn publish(&self, target: (String, u64)) {
        let mut display = self.display.lock().unwrap();
        if *display != target {
            *display = target;
            self.revision.fetch_add(1, Ordering::AcqRel);
        }
    }
    pub(super) fn show_window(&self, window: Option<String>) -> bool {
        let mut shown = self.window.lock().unwrap();
        let changed = *shown != window;
        if changed {
            *shown = window;
            self.revision.fetch_add(1, Ordering::AcqRel);
        }
        changed
    }
    pub(super) fn set_monitor_override(&self, display: Option<String>) -> bool {
        self.override_state().set(display)
    }
    pub(super) fn clear_monitor_override_if(&self, expected: &str) -> bool {
        self.override_state().clear_if(expected)
    }
    pub(super) fn has_monitor_override(&self) -> bool {
        self.override_state().is_set()
    }
    pub(super) fn revision(&self) -> u64 {
        self.revision
            .load(Ordering::Acquire)
            .wrapping_add(self.override_state().revision())
    }
    pub(super) fn revision_watch(&self) -> (Arc<AtomicU64>, u64, std::sync::Weak<MonitorOverride>) {
        let ov = self.monitor_override.lock().unwrap().clone();
        let rev = self.revision.load(Ordering::Acquire);
        (self.revision.clone(), rev, Arc::downgrade(&ov))
    }
}

impl Drop for Ready {
    fn drop(&mut self) {
        if let Some(attached) = self
            .override_membership
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .attached
            .take()
        {
            attached.detach_owner();
        }
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
        self.retained.take();
    }
}

enum Raise {
    NotOwned,
    Refused(Rate),
    Raised(u32),
}

/// Whether RTSP only sent the rounded integer `maxFPS` corresponding to an
/// exact fractional launch rate (e.g. 59.94 -> 60 or 119.88 -> 120), in which
/// case `retime` keeps the already-prepared display and RTSS limiter instead
/// of overwriting them with the rounded integer rate.
pub(super) fn keeps_fractional_launch_rate(launch_rate: u32, stream: &Negotiated) -> bool {
    let stream_rate = stream.fps_millihz();
    launch_rate != stream_rate
        && stream_rate == stream.fps.saturating_mul(1000)
        && stream.fps == launch_rate.saturating_add(500) / 1000
}

/// Whether RTSP only refined an integer `/launch?mode=WxHxFPS` rate to its exact
/// fractional NTSC/client rate via `clientRefreshRateX100` (e.g. 60 -> 59.94,
/// 120 -> 119.88, 144 -> 143.98). A physical display already prepared for that
/// integer rate must not be torn down and re-prepared twice during launch.
pub(super) fn refines_integer_launch_rate(launch_rate: u32, stream: &Negotiated) -> bool {
    let stream_rate = stream.fps_millihz();
    launch_rate != stream_rate
        && launch_rate.is_multiple_of(1000)
        && stream_rate.saturating_add(500) / 1000 == launch_rate / 1000
}

/// Whether `retime` may lower an exclusively owned virtual display's refresh
/// from `current_display_mhz` to `target_display_mhz` during integer-to-fractional
/// RTSP refinement (e.g. `120_000 -> 119_880`, `60_000 -> 59_940`, `240_000 -> 239_760`).
/// Preserves faster retained displays, fixed 480 Hz / VRR modes, and explicit
/// per-device display overrides.
pub(super) fn should_retime_virtual_downward(
    launch_rate: u32,
    stream: &Negotiated,
    device_mode_override: bool,
    current_display_mhz: u32,
    target_display_mhz: u32,
) -> bool {
    !device_mode_override
        && refines_integer_launch_rate(launch_rate, stream)
        && target_display_mhz < current_display_mhz
        && current_display_mhz.is_multiple_of(1000)
        && target_display_mhz.saturating_add(500) / 1000 == current_display_mhz / 1000
}

pub fn retime(
    preparation: StreamPreparation,
    h: &Shared,
    launch: &Launch,
    stream: &Negotiated,
    config: &Config,
) -> Result<std::result::Result<StreamPreparation, StreamPreparation>> {
    let display = preparation.display.clone();
    let launch_rate = display.effective_rate.load(Ordering::Acquire);
    if !display.resumes(stream, config) {
        // Inside the macro `display` is one of its own functions.
        let (mode, hdr) = (display.mode, *display.display_hdr.lock().unwrap());
        tracing::info!(
            client = %launch.client.name,
            prepared = ?mode,
            stream = ?stream_mode(stream),
            hdr,
            "the stream asks for another size, HDR or VRR than its display has; it gets a new display"
        );
        return Ok(Err(preparation));
    }
    if keeps_fractional_launch_rate(launch_rate, stream)
        && display.framegen_rate.load(Ordering::Acquire) == launch_rate
    {
        return Ok(Ok(preparation));
    }
    let (virtual_mode, joined) = {
        let prepared = display._state.lock().unwrap();
        (prepared.virtual_mode, prepared.joined)
    };
    let app = crate::stream::launch_app(h, launch);
    let (framegen, device_mode) =
        frame_policy(app.as_ref(), launch, stream, config, virtual_mode || joined)?;
    let raised = butterpollo_win_io::input::on_input_desktop(|| -> Result<Raise> {
        let mut prepared = display._state.lock().unwrap();
        if !prepared.joined
            && (!prepared.virtual_mode
                || prepared
                    .display
                    .as_ref()
                    .is_none_or(|guard| !guard.is_virtual()))
        {
            return Ok(Raise::NotOwned);
        }
        let (display_width, display_height) = prepared
            .display
            .as_ref()
            .and_then(Guard::virtual_current_mode)
            .map_or(prepared.recovery_dimensions, |(w, h, _)| (w, h));
        let request = butterpollo_media_policy::display_policy::display_request_rate(
            config,
            display_width,
            display_height,
            framegen.display_rate,
            stream.hdr,
            prepared.virtual_mode || prepared.joined,
        )?;
        let rate = if device_mode.is_some() {
            framegen.display_rate
        } else {
            Rate(request.refresh.unwrap_or(framegen.display_rate.0))
        };
        let (applied, requested) = if prepared.joined {
            let applied = applied_mode(&prepared.output).map_or(rate.0, |actual| actual.2);
            (applied, joined_report(rate, request.hdr))
        } else {
            let Some(guard) = &prepared.display else {
                return Ok(Raise::NotOwned);
            };
            let allow_downward = !display.has_monitor_override()
                && display.active.load(Ordering::Acquire) <= 1
                && guard.virtual_current_mode().is_some_and(|(_, _, current)| {
                    should_retime_virtual_downward(
                        launch_rate,
                        stream,
                        device_mode.is_some(),
                        current,
                        rate.0,
                    )
                });
            let result = if allow_downward {
                guard.retime_virtual_rate(rate)
            } else {
                guard.raise_virtual_rate(rate)
            };
            let Some(applied) = result else {
                prepared.mode_report.retime(
                    (
                        Some((display_width, display_height)),
                        Some(rate.0),
                        request.hdr,
                    ),
                    stream.fps_millihz(),
                );
                prepared.mode_report.publish(applied_mode(&prepared.output));
                if refines_integer_launch_rate(launch_rate, stream) {
                    prepared.framegen = framegen.clone();
                }
                return Ok(Raise::Refused(rate));
            };
            let reported_rate = if allow_downward { rate.0 } else { applied };
            (
                applied,
                (
                    Some((display_width, display_height)),
                    Some(reported_rate),
                    request.hdr,
                ),
            )
        };
        prepared.framegen = framegen.clone();
        prepared.mode_report.retime(requested, stream.fps_millihz());
        prepared.mode_report.publish(applied_mode(&prepared.output));
        Ok(Raise::Raised(applied))
    })?;
    let refresh = match raised {
        Raise::Raised(refresh) => {
            display
                .effective_rate
                .store(stream.fps_millihz(), Ordering::Release);
            refresh
        }
        Raise::NotOwned if refines_integer_launch_rate(launch_rate, stream) => {
            // Stock Moonlight launches with integer `mode=WxHx60` and refines to
            // `clientRefreshRateX100:5994` in ANNOUNCE; keep the prepared physical
            // display instead of tearing down and re-applying modes mid-launch.
            {
                let mut prepared = display._state.lock().unwrap();
                prepared.framegen = framegen.clone();
            }
            display
                .effective_rate
                .store(stream.fps_millihz(), Ordering::Release);
            launch_rate
        }
        Raise::NotOwned => {
            tracing::info!(
                client = %launch.client.name,
                launch_millihz = launch_rate,
                stream_millihz = stream.fps_millihz(),
                "the stream asks for another rate than its display, which is no virtual display of the stream's own; it is prepared again"
            );
            return Ok(Err(preparation));
        }
        Raise::Refused(rate) if refines_integer_launch_rate(launch_rate, stream) => {
            // Keep the virtual display at its launch refresh when Windows refuses
            // the fractional refinement, but still align the frame limiter to the
            // negotiated stream rate so RTSS does not stay stuck at integer 60/120.
            tracing::warn!(
                client = %launch.client.name,
                launch_millihz = launch_rate,
                stream_millihz = stream.fps_millihz(),
                wanted = %rate,
                "the virtual display could not be retimed to the stream's fractional rate; keeping its current refresh while the frame limiter follows the negotiated rate"
            );
            display
                .effective_rate
                .store(stream.fps_millihz(), Ordering::Release);
            applied_mode(&display.output()).map_or(launch_rate, |m| m.2)
        }
        Raise::Refused(rate) => {
            tracing::warn!(
                client = %launch.client.name,
                launch_millihz = launch_rate,
                stream_millihz = stream.fps_millihz(),
                wanted = %rate,
                "the virtual display could not be raised to the stream's rate; keeping it, so the stream runs at its refresh"
            );
            return Ok(Ok(preparation));
        }
    };
    tracing::info!(
        client = %launch.client.name,
        launch_millihz = launch_rate,
        stream_millihz = stream.fps_millihz(),
        display_millihz = refresh,
        limiter_rate = %framegen.rate,
        limiter_enabled = framegen.enabled,
        "the stream asks for another rate than its launch; the display and the frame limiter follow it"
    );
    *display.framegen.lock().unwrap() = framegen.clone();
    display
        .framegen_rate
        .store(stream.fps_millihz(), Ordering::Release);
    {
        let mut prepared = display._state.lock().unwrap();
        display.active.fetch_add(1, Ordering::AcqRel);
        prepared.machine.attach_stream();
    }
    if let Some(retained) = &display.retained {
        retained.stream_started();
    }
    drop(preparation);
    match limiter::Lease::acquire(&h.directory, config, &framegen) {
        Ok(limiter) => Ok(Ok(StreamPreparation {
            display,
            _limiter: limiter,
        })),
        Err(error) => {
            {
                let mut prepared = display._state.lock().unwrap();
                display.active.fetch_sub(1, Ordering::AcqRel);
                let detach = prepared.machine.detach_stream();
                if detach.capture_chosen_preferences {
                    let mut membership = display.override_membership.lock().unwrap();
                    membership.generation = next_override_generation(membership.generation);
                    if let Some(attached) = membership.attached.take() {
                        attached.detach_owner();
                    }
                }
            }
            if let Some(retained) = &display.retained {
                retained.stream_stopped();
            }
            Err(error)
        }
    }
}

/// Per-shared-target transaction lock so concurrent monitor switches targeting the same
/// [`MonitorOverride`] (including multiple owners sharing a display target) serialize their
/// override mutation, output read, and session/follower publication as one atomic unit.
fn switch_transaction_lock(target: &Arc<MonitorOverride>) -> Arc<Mutex<()>> {
    use std::collections::HashMap;
    use std::sync::{OnceLock, Weak};

    type LockTable = Mutex<HashMap<usize, Weak<Mutex<()>>>>;
    static LOCKS: OnceLock<LockTable> = OnceLock::new();
    let key = Arc::as_ptr(target) as usize;
    let mut map = LOCKS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    map.retain(|_, lock| lock.strong_count() > 0);
    if let Some(existing) = map.get(&key).and_then(Weak::upgrade) {
        return existing;
    }
    let created = Arc::new(Mutex::new(()));
    map.insert(key, Arc::downgrade(&created));
    created
}

fn owns_guest_game(h: &Shared, s: &crate::state::Session) -> bool {
    if butterpollo_session::state::device_uuid(&s.launch.client.uuid) != s.launch.client.uuid {
        return false;
    }
    let current = h
        .current_app
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match current.as_ref() {
        Some(app) => {
            !app.background
                && butterpollo_session::state::device_uuid(&app.owner) == s.launch.client.uuid
        }
        None => true,
    }
}

#[cfg(test)]
mod monitor_switch_tests {
    use super::*;
    use crate::state::Session;
    use butterpollo_session::session::Role;
    use std::sync::mpsc;

    #[test]
    fn concurrent_monitor_switches_serialize_override_read_and_publish_across_shared_target() {
        let f = crate::state::test_support::Fixture::new();
        let shared = Arc::new(MonitorOverride::default());
        let prep_a =
            super::super::test_support::active_output(&f.host, &Config::default(), r"\\.\DISPLAY1");
        let prep_b =
            super::super::test_support::active_output(&f.host, &Config::default(), r"\\.\DISPLAY1");
        let ready_a = prep_a.display.clone();
        let ready_b = prep_b.display.clone();
        let gen_a = ready_a.bind_monitor_override(shared.clone(), true).unwrap();
        let gen_b = ready_b.bind_monitor_override(shared.clone(), true).unwrap();

        let published = Arc::new(Mutex::new(Vec::<String>::new()));
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let ready_a_thread = ready_a.clone();
        let pub_a = published.clone();
        let thread_a = std::thread::spawn(move || {
            ready_a_thread.commit_monitor_override_if_owned(
                gen_a,
                Some(r"\\.\DISPLAY2".into()),
                || true,
                |output, changed| {
                    assert!(changed);
                    assert_eq!(output, r"\\.\DISPLAY2");
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    pub_a.lock().unwrap().push(output);
                },
            )
        });

        // Wait until switch A has updated the shared override and entered its publish callback.
        entered_rx.recv().unwrap();

        // Start switch B concurrently on the second owner Ready sharing the same MonitorOverride.
        // Because the transaction lock spans override + output read + publish, B must block until
        // A finishes publishing DISPLAY2, preventing A-then-B from publishing B-then-A.
        let ready_b_thread = ready_b.clone();
        let pub_b = published.clone();
        let (b_done_tx, b_done_rx) = mpsc::channel();
        let thread_b = std::thread::spawn(move || {
            let res = ready_b_thread.commit_monitor_override_if_owned(
                gen_b,
                Some(r"\\.\DISPLAY3".into()),
                || true,
                |output, changed| {
                    assert!(changed);
                    assert_eq!(output, r"\\.\DISPLAY3");
                    pub_b.lock().unwrap().push(output);
                },
            );
            let _ = b_done_tx.send(());
            res
        });

        assert!(
            b_done_rx.recv_timeout(Duration::from_millis(40)).is_err(),
            "concurrent switch B must wait until switch A finishes publishing"
        );
        assert_eq!(
            ready_a.output(),
            r"\\.\DISPLAY2",
            "override must stay on DISPLAY2 while switch A holds the transaction"
        );

        release_tx.send(()).unwrap();
        assert!(thread_a.join().unwrap().is_some());
        assert!(thread_b.join().unwrap().is_some());

        let order = published.lock().unwrap().clone();
        assert_eq!(
            order,
            vec![r"\\.\DISPLAY2".to_owned(), r"\\.\DISPLAY3".to_owned()]
        );
        assert_eq!(ready_a.output(), r"\\.\DISPLAY3");
        assert_eq!(ready_b.output(), r"\\.\DISPLAY3");
    }

    #[test]
    fn apply_monitor_switch_keeps_owner_and_follower_outputs_in_sync_under_concurrency() {
        let f = crate::state::test_support::Fixture::new();
        let owner_client = f.client(u32::MAX);
        let mut guest_client = owner_client.clone();
        guest_client.uuid = "guest-device".into();
        let owner = f.session(owner_client, Role::Stream);

        let mut guest_launch = f.launch(guest_client, Role::Stream);
        guest_launch.options.insert(
            butterpollo_session::multiclient::LAUNCH_OPTION.into(),
            "1".into(),
        );
        let guest = Session::new(guest_launch.clone(), Default::default());
        f.host
            .sessions
            .lock()
            .unwrap()
            .active
            .insert(guest_launch.id.clone(), guest.clone());

        let shared = Arc::new(MonitorOverride::default());
        let prep =
            super::super::test_support::active_output(&f.host, &Config::default(), r"\\.\DISPLAY1");
        let ready = prep.display.clone();
        let owner_gen = ready.bind_monitor_override(shared, true).unwrap();
        owner
            .monitor_switch_generation
            .store(owner_gen, Ordering::Release);
        *owner.output.write().unwrap() = r"\\.\DISPLAY1".into();
        *guest.output.write().unwrap() = r"\\.\DISPLAY1".into();

        let targets = [r"\\.\DISPLAY1", r"\\.\DISPLAY2", r"\\.\DISPLAY3"];
        let mut handles = Vec::new();
        for worker in 0..4usize {
            let h = f.host.clone();
            let s = owner.clone();
            let r = ready.clone();
            handles.push(std::thread::spawn(move || {
                for step in 0..25usize {
                    let target = targets[(worker + step) % targets.len()];
                    assert!(r.apply_monitor_switch(&h, &s, target).is_some());
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }

        let live = ready.output();
        assert_eq!(*owner.output.read().unwrap(), live);
        assert_eq!(*guest.output.read().unwrap(), live);
    }
}
