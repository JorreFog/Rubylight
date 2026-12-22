//! The frame limiter. RTSS, which caps games from outside on Windows, has no counterpart: a
//! game takes a cap only from something inside it. That is a Vulkan layer of our own
//! (`rust/linux/limiter`), and a file that it and the host have mapped, so the cap follows the stream
//! from one frame to the next. Without a stream the file sets no cap.
//!
//! MangoHud did this before. It builds its limiter anew when its settings change, while the game's
//! thread waits in the old one, and games crashed from that.
use anyhow::{Context, Result};
use butterpollo_config::config::Config;
use butterpollo_media_policy::framegen::{Policy, Rate};
use serde_json::{Value as Json, json};
use std::{
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
};

#[path = "../../../windows/io/src/limiter/hooks.rs"]
// The RTSS journal alone calls the hook.
#[allow(dead_code)]
pub mod hooks;

#[path = "../../limiter/src/file.rs"]
mod shared;

const FILE: &str = "frame-limit";
const LAYER: &str = "vulkan/implicit_layer.d/VkLayer_rubylight_limiter.json";
const MISSING: &str = "The frame limiter's Vulkan layer is not installed. Reinstall Rubylight, or limit the game itself.";

/// Written in place and never made shorter: games have this file mapped.
fn write(file: &Path, rate: Option<Rate>) -> Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(file)
        .and_then(|open| open.write_all_at(&shared::contents(rate.map_or(0, |rate| rate.0)), 0))
        .with_context(|| format!("could not write {}", file.display()))
}

/// Whether the Vulkan loader finds the layer: in one of the folders it looks in.
fn installed() -> bool {
    let var = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    let home = var("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".local/share")));
    let system = var("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    home.into_iter()
        .chain(std::env::split_paths(&system))
        .any(|folder| folder.join(LAYER).is_file())
}

struct State {
    file: Option<PathBuf>,
    /// The cap [`steer`] wrote in place of `rate`.
    steered: Option<Rate>,
    leases: usize,
    rate: Option<Rate>,
}
static STATE: Mutex<State> = Mutex::new(State {
    file: None,
    steered: None,
    leases: 0,
    rate: None,
});
fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

impl State {
    fn set(&mut self, rate: Option<Rate>) -> Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        write(file, rate)?;
        self.steered = None;
        if self.rate != rate {
            tracing::info!(limit_mhz = rate.map_or(0, |rate| rate.0), file = %file.display(), "game frame limit");
        }
        self.rate = rate;
        Ok(())
    }
}

pub fn take_stale_nvidia(_directory: &Path) -> Option<String> {
    None
}
/// Takes off a cap that a host which ended without doing so left behind.
pub fn recover(directory: &Path) -> Result<()> {
    let file = directory.join(FILE);
    if file.exists() {
        write(&file, None)?;
    }
    Ok(())
}
/// Lets games find this host's file which it does not start itself: those of a Steam that runs
/// already. The host that started last has them.
pub fn publish(directory: &Path) -> Result<()> {
    let link = shared::link().context("no home folder")?;
    publish_at(directory, &link)
}
fn publish_at(directory: &Path, link: &Path) -> Result<()> {
    let file = std::path::absolute(directory.join(FILE))?;
    write(&file, None)?;
    if std::fs::read_link(link).is_ok_and(|now| now == file) {
        return Ok(());
    }
    let folder = link.parent().context("no folder for the link")?;
    std::fs::create_dir_all(folder)?;
    // Replaced in one step: a game may look for it at any time.
    let new = folder.join(format!("frame-limit.{}", std::process::id()));
    let _ = std::fs::remove_file(&new);
    std::os::unix::fs::symlink(&file, &new)?;
    std::fs::rename(&new, link).with_context(|| format!("could not write {}", link.display()))
}
/// Whether the configured limiter can apply a cap now.
pub fn provider_usable(_config: &Config) -> bool {
    installed()
}
pub fn warn_automatic_cap_needs_rtss_once(_config: &Config) {}
/// Only a cap the user asked for is missed.
pub fn current_warning(policy: &Policy, explicit: bool) -> Option<String> {
    (explicit && policy.enabled && !installed()).then(|| MISSING.to_owned())
}
/// Holds the cap; the last one to go takes it off.
pub struct Lease;
impl Lease {
    pub fn warning(&self, policy: &Policy, explicit: bool) -> Option<String> {
        current_warning(policy, explicit)
    }
    pub fn acquire(directory: &Path, config: &Config, policy: &Policy) -> Result<Self> {
        let mut state = state();
        state.leases += 1;
        let lease = Self;
        if policy.enabled && provider_usable(config) {
            state.file = Some(directory.join(FILE));
            if let Err(error) = state.set(Some(policy.rate)) {
                tracing::warn!(error = %format!("{error:#}"), "the frame limit could not be set");
            }
        }
        drop(state);
        Ok(lease)
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        let mut state = state();
        state.leases = state.leases.saturating_sub(1);
        if state.leases == 0
            && let Err(error) = state.set(None)
        {
            tracing::warn!(error = %format!("{error:#}"), "the frame limit could not be taken off");
        }
    }
}
/// Moves a running cap to the policy's rate.
pub fn retarget_rate(_config: &Config, policy: &Policy, on_done: impl FnOnce() + Send + 'static) {
    {
        let mut state = state();
        if state.leases > 0
            && let Err(error) = state.set(policy.enabled.then_some(policy.rate))
        {
            tracing::warn!(error = %format!("{error:#}"), "the frame limit could not be changed");
        }
    }
    on_done();
}
/// Moves a running cap by a hair, to shift when the game's pictures come. The policy's rate stays
/// the one reported and returned to.
pub fn steer(rate: Rate) {
    let mut state = state();
    let Some(current) = state.steered.or(state.rate) else {
        return;
    };
    if state.leases == 0 || current == rate {
        return;
    }
    let Some(file) = &state.file else {
        return;
    };
    match write(file, Some(rate)) {
        Ok(()) => {
            tracing::debug!(limit_mhz = rate.0, "game frame limit steered to the latch");
            state.steered = Some(rate);
        }
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "the frame limit could not be steered");
        }
    }
}
pub fn active_rate() -> Option<Rate> {
    state().rate
}
/// What a game is started with to take the cap. Nothing where the app sets this itself.
pub fn game_environment<'a>(
    mut own: impl Iterator<Item = &'a String>,
) -> Vec<(&'static str, String)> {
    let state = state();
    match &state.file {
        Some(file)
            if state.rate.is_some() && !own.any(|key| key.starts_with("RUBYLIGHT_LIMITER")) =>
        {
            vec![
                ("RUBYLIGHT_LIMITER", "1".to_owned()),
                (
                    "RUBYLIGHT_LIMITER_FILE",
                    file.to_string_lossy().into_owned(),
                ),
            ]
        }
        _ => Vec::new(),
    }
}
pub fn status(config: &Config) -> Json {
    let on = butterpollo_media_policy::framegen::limiter_mode(config)
        != butterpollo_media_policy::framegen::LimiterMode::Off;
    let installed = provider_usable(config);
    json!({"status":true,"enabled":on,"configured_provider":if on {"auto"} else {"none"},
        "active_provider":"none","rtss_available":false,"configured_path":"","path_configured":false,
        "resolved_path":"","path_exists":false,"hooks_found":false,"rtss_version":null,
        "profile_found":false,"can_bootstrap_profile":false,"process_running":false,
        "message":if installed {"Rubylight limits Vulkan games while a device streams."} else {MISSING}})
}
pub fn follow_display(_display: Option<Rate>) {}
pub fn following() -> bool {
    false
}
pub fn queue_clamping() -> bool {
    false
}
pub fn pending_sign_in() -> bool {
    false
}
pub fn display_read_due(window_due: bool, following: bool) -> bool {
    window_due || following
}
pub fn follow_queue_clamp(_rendered_fps_milli: u32, _gpu_busy_percent: Option<u8>) {}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInApply {
    Idle,
    Finished,
}
pub fn try_apply_pending_sign_in() -> SignInApply {
    SignInApply::Idle
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn games_find_the_file_of_the_host_that_started_last() {
        let folder = tempfile::tempdir().unwrap();
        let link = folder.path().join("state/rubylight/frame-limit");
        for host in ["first", "second", "second"] {
            let directory = folder.path().join(host);
            std::fs::create_dir_all(&directory).unwrap();
            publish_at(&directory, &link).unwrap();
            write(&directory.join(FILE), Some(Rate(119_730))).unwrap();
            assert_eq!(std::fs::read(&link).unwrap(), shared::contents(119_730));
        }
        // Nothing but the link is left in its folder.
        assert_eq!(
            std::fs::read_dir(link.parent().unwrap()).unwrap().count(),
            1
        );
    }

    /// One test: the cap is the process's.
    #[test]
    fn the_cap_follows_the_stream_and_ends_with_it() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join(FILE);
        let config = Config::parse("").unwrap();
        let mut policy = Policy::resolve(&config, Rate(119_730), true, "none", false).unwrap();
        *state() = State {
            file: Some(file.clone()),
            leases: 1,
            rate: None,
            steered: None,
        };
        let lease = Lease;
        retarget_rate(&config, &policy, || {});
        let holds = |millihertz| {
            assert_eq!(
                std::fs::read(&file).unwrap(),
                shared::contents(millihertz),
                "{millihertz}"
            );
        };
        holds(119_730);
        assert_eq!(active_rate(), Some(Rate(119_730)));
        assert_eq!(game_environment(std::iter::empty()).len(), 2);
        // Steered, and back at the policy's rate with the next change.
        steer(Rate(119_733));
        holds(119_733);
        assert_eq!(active_rate(), Some(Rate(119_730)));
        let own = "RUBYLIGHT_LIMITER_FILE".to_owned();
        assert!(game_environment(std::iter::once(&own)).is_empty());
        policy.rate = Rate(59_865);
        retarget_rate(&config, &policy, || {});
        holds(59_865);
        drop(lease);
        holds(0);
        assert_eq!(active_rate(), None);
        assert!(game_environment(std::iter::empty()).is_empty());
    }
}
