//! What a stream changed of the displays, on disk until it is undone, so that a host that dies
//! leaves nothing behind: the next start, or the process watching this one, puts it back.
use crate::{display::Snapshot, lock_unpoisoned};
use anyhow::{Context, Result};
use butterpollo_media_policy::topology::Position;
use rubylight_linux_desktop::{Change, Head, Mode};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

#[derive(Clone, Copy)]
pub struct RecoveryHooks {
    pub limiter: fn(&Path) -> Result<()>,
    pub audio: fn(&Path) -> Result<()>,
    pub microphone: fn(&Path) -> Result<()>,
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
struct Settings {
    name: String,
    mode: Option<(u32, u32, u32)>,
    scale: f64,
    transform: u32,
    hdr: Option<bool>,
}
impl Settings {
    fn of(head: &Head) -> Self {
        Self {
            name: head.name.clone(),
            mode: head
                .mode
                .map(|mode| (mode.width, mode.height, mode.refresh_mhz)),
            scale: head.scale,
            transform: head.transform,
            hdr: head.hdr,
        }
    }
    fn change(&self) -> Change {
        Change {
            mode: self.mode.map(|(width, height, refresh_mhz)| Mode {
                width,
                height,
                refresh_mhz,
            }),
            scale: (self.scale > 0.).then_some(self.scale),
            transform: Some(self.transform),
            hdr: self.hdr,
            ..Change::of(&self.name)
        }
    }
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Journal {
    /// The layout from before the first stream.
    layout: Option<Snapshot>,
    /// Displays' own settings, by device id.
    displays: BTreeMap<String, Settings>,
    /// Where displays moved for remote monitors belong.
    positions: BTreeMap<String, Position>,
    limiter: bool,
    audio: bool,
    microphone: bool,
}
impl Journal {
    fn is_empty(&self) -> bool {
        self.layout.is_none()
            && self.displays.is_empty()
            && self.positions.is_empty()
            && !(self.limiter || self.audio || self.microphone)
    }
}
#[derive(Default)]
struct State {
    path: Option<PathBuf>,
    /// This process' own changes.
    live: Journal,
    /// What an earlier process left and could not be undone yet.
    left: Journal,
}
static STATE: Mutex<Option<State>> = Mutex::new(None);
static HOOKS: Mutex<Option<RecoveryHooks>> = Mutex::new(None);

fn with<R>(change: impl FnOnce(&mut State) -> R) -> R {
    change(lock_unpoisoned(&STATE).get_or_insert_default())
}
fn save(state: &State) -> Result<()> {
    let Some(path) = &state.path else {
        return Ok(());
    };
    if state.live.is_empty() && state.left.is_empty() {
        return match std::fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(error).context("removing the display recovery journal")
            }
            _ => Ok(()),
        };
    }
    // What the earlier process found is older than what this one did.
    let mut merged = state.live.clone();
    merged.displays.extend(state.left.displays.clone());
    merged.positions.extend(state.left.positions.clone());
    merged.layout = state.left.layout.clone().or(merged.layout);
    merged.limiter |= state.left.limiter;
    merged.audio |= state.left.audio;
    merged.microphone |= state.left.microphone;
    butterpollo_session::state::atomic_write(path, &serde_json::to_vec_pretty(&merged)?)
        .context("writing the display recovery journal")
}
fn update(change: impl FnOnce(&mut State)) -> Result<()> {
    with(|state| {
        change(state);
        save(state)
    })
}
fn undo(left: &mut Journal, directory: &Path, hooks: Option<RecoveryHooks>) -> Result<()> {
    let mut failed = None;
    let mut keep = |what: &str, result: Result<()>| match result {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(what, error = %format!("{error:#}"), "an interrupted stream's change could not be undone yet");
            failed.get_or_insert(error);
            false
        }
    };
    if let Some(layout) = &left.layout
        && keep("layout", layout.restore())
    {
        left.layout = None;
    }
    left.displays.retain(|_, settings| {
        !keep(
            "display settings",
            rubylight_linux_desktop::apply(&[settings.change()]),
        )
    });
    if !left.positions.is_empty() {
        let result = crate::display::Topology::query()
            .and_then(|mut topology| topology.set_positions(&left.positions));
        if keep("display positions", result) {
            left.positions.clear();
        }
    }
    if let Some(hooks) = hooks {
        for (flag, what, hook) in [
            (&mut left.limiter, "frame limiter", hooks.limiter),
            (&mut left.audio, "audio", hooks.audio),
            (&mut left.microphone, "microphone", hooks.microphone),
        ] {
            if *flag && keep(what, hook(directory)) {
                *flag = false;
            }
        }
    }
    failed.map_or(Ok(()), Err)
}
/// Takes the journal and undoes what an interrupted host left behind. What could not be is
/// returned for the log, and kept for [`recover_pending`].
pub fn initialize_with(directory: &Path, hooks: RecoveryHooks) -> Result<Option<anyhow::Error>> {
    *lock_unpoisoned(&HOOKS) = Some(hooks);
    let path = directory.join("display-recovery.json");
    let mut trouble = None;
    let mut left = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            let aside = path.with_extension("corrupt.json");
            let _ = std::fs::rename(&path, aside);
            trouble = Some(
                anyhow::Error::from(error).context("the display recovery journal is unreadable"),
            );
            Journal::default()
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Journal::default(),
        Err(error) => return Err(error).context("reading the display recovery journal"),
    };
    if !left.is_empty()
        && let Err(error) = undo(&mut left, directory, Some(hooks))
    {
        trouble = Some(error);
    }
    with(|state| {
        state.path = Some(path);
        state.left = left;
        save(state)
    })?;
    Ok(trouble)
}
pub fn has_pending() -> bool {
    with(|state| !state.left.is_empty())
}
/// Tries again to undo what an earlier host left. `Ok(true)` when nothing is left any more.
pub fn recover_pending() -> Result<bool> {
    let (mut left, directory) = with(|state| {
        let directory = state.path.as_ref().and_then(|path| path.parent());
        (state.left.clone(), directory.map(Path::to_path_buf))
    });
    if left.is_empty() {
        return Ok(false);
    }
    let hooks = *lock_unpoisoned(&HOOKS);
    let result = undo(&mut left, &directory.unwrap_or_default(), hooks);
    let done = left.is_empty();
    update(|state| state.left = left)?;
    result?;
    Ok(done)
}
/// Waits for the host `pid` to end, then undoes what it left.
pub fn wait_and_recover_with(pid: u32, directory: &Path, hooks: RecoveryHooks) -> Result<()> {
    // SAFETY: the pidfd is closed below; poll gets one live descriptor.
    unsafe {
        let handle = libc::syscall(libc::SYS_pidfd_open, pid, 0) as i32;
        if handle >= 0 {
            let mut wait = libc::pollfd {
                fd: handle,
                events: libc::POLLIN,
                revents: 0,
            };
            while libc::poll(&mut wait, 1, -1) < 0
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
            }
            libc::close(handle);
        }
    }
    initialize_with(directory, hooks)?.map_or(Ok(()), Err)
}
pub fn reset() -> Result<()> {
    update(|state| {
        state.live = Journal::default();
        state.left = Journal::default();
    })
}
/// The layout to go back to while a stream arranges the displays; `None` once it is back.
pub(crate) fn layout(before: Option<Snapshot>) -> Result<()> {
    update(|state| state.live.layout = before)
}
/// The layout an earlier host could not restore: a stream goes back to that one, not to what
/// it finds.
pub(crate) fn take_left_layout() -> Option<Snapshot> {
    with(|state| state.left.layout.take())
}
pub(crate) fn display_changing(id: &str, before: &Head) -> Result<()> {
    update(|state| {
        state
            .live
            .displays
            .entry(id.to_owned())
            .or_insert_with(|| Settings::of(before));
    })
}
pub fn release(id: &str) -> Result<()> {
    update(|state| {
        state.live.displays.remove(id);
    })
}
pub fn position(id: &str, _output: &str, before: Position, _applied: Position) -> Result<()> {
    update(|state| {
        state.live.positions.insert(id.to_owned(), before);
    })
}
pub fn release_position(id: &str) -> Result<()> {
    update(|state| {
        state.live.positions.remove(id);
    })
}
/// The frame limiter has settings to give back.
pub fn external(pending: bool) -> Result<()> {
    update(|state| state.live.limiter = pending)
}
pub fn audio(pending: bool) -> Result<()> {
    update(|state| state.live.audio = pending)
}
pub fn microphone(pending: bool) -> Result<()> {
    update(|state| state.live.microphone = pending)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_interrupted_streams_flags_are_undone_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static AUDIO: AtomicUsize = AtomicUsize::new(0);
        let hooks = RecoveryHooks {
            limiter: |_| Ok(()),
            audio: |_| {
                AUDIO.fetch_add(1, Ordering::Relaxed);
                Ok(())
            },
            microphone: |_| anyhow::bail!("not yet"),
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("display-recovery.json");
        std::fs::write(&path, r#"{"audio":true,"microphone":true}"#).unwrap();
        assert!(initialize_with(dir.path(), hooks).unwrap().is_some());
        assert_eq!(AUDIO.load(Ordering::Relaxed), 1);
        assert!(has_pending());
        let kept: Journal = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(kept.microphone && !kept.audio);
        reset().unwrap();
        assert!(!path.exists());
        std::fs::write(&path, "{").unwrap();
        assert!(initialize_with(dir.path(), hooks).unwrap().is_some());
        assert!(dir.path().join("display-recovery.corrupt.json").exists());
        assert!(!has_pending());
    }
}
