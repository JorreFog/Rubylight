//! One game's sound on a virtual sink of its own while everything else keeps playing on the PC.
use crate::{
    audio_route::endpoints,
    pw::{self, Node, VirtualSink},
};
use anyhow::{Context, Result};
use butterpollo_config::config::Config;
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
};

/// The sink games are moved to when the user names none.
const SINK: &str = "rubylight-game";

/// Where the game's sound reaches the PC ([`AppRoute::plays_elsewhere`]).
#[derive(Debug, Default, PartialEq)]
pub struct OnThePc {
    /// Processes of the game whose sound does.
    pub pids: Vec<u32>,
    /// Whether what plays there may be voice chat only.
    pub maybe_voice: bool,
}

/// The process hasn't opened its sound yet: try again once it has ([`no_sound_yet`]).
#[derive(Debug)]
pub struct NoSoundYet;
impl std::fmt::Display for NoSoundYet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the game has not opened its sound yet")
    }
}
impl std::error::Error for NoSoundYet {}
/// Whether `error` is [`NoSoundYet`]: the route is tried again later.
pub fn no_sound_yet(error: &anyhow::Error) -> bool {
    error.is::<NoSoundYet>()
}

/// A program with a playback stream open on a device ([`players_on`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Player {
    pub pid: u32,
    /// It plays right now. PipeWire does not say whether that is silence.
    pub sounding: bool,
}
/// The programs with a playback stream open on the device `sink`, without this host. Only the
/// default device is asked about: programs play there unless the host moved them.
pub fn players_on(sink: &str) -> Result<Vec<Player>> {
    if sink.is_empty() {
        return Ok(vec![]);
    }
    let connection = pw::connect()?;
    if connection.default(pw::Default::Sink).as_deref() != Some(sink) {
        return Ok(vec![]);
    }
    let moved = shared()
        .as_ref()
        .map(|shared| shared.moved.clone())
        .unwrap_or_default();
    Ok(connection
        .nodes()
        .iter()
        .filter(|node| node.plays() && !moved.contains(&node.id))
        .filter_map(|node| {
            let pid = node.pid.filter(|pid| *pid != std::process::id())?;
            Some(Player {
                pid,
                sounding: node.running,
            })
        })
        .collect())
}

struct Shared {
    sink: String,
    /// The host's own sink; none when the user named one.
    own: Option<VirtualSink>,
    /// Every routed process, once per route.
    pids: Vec<u32>,
    /// Streams this host moved, by node, to move back.
    moved: BTreeSet<u32>,
    _watch: Option<pw::Watch>,
}
static SHARED: Mutex<Option<Shared>> = Mutex::new(None);
/// Programs the host is about to stop, left where they are.
static CLOSING: Mutex<Vec<u32>> = Mutex::new(Vec::new());
fn shared() -> std::sync::MutexGuard<'static, Option<Shared>> {
    SHARED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The streams processes `pids` play, their children's included.
fn streams(nodes: &[Node], pids: &[u32]) -> Vec<Node> {
    let mut family = BTreeSet::new();
    for pid in pids {
        family.extend(crate::process::family(*pid));
    }
    nodes
        .iter()
        .filter(|node| node.plays() && node.pid.is_some_and(|pid| family.contains(&pid)))
        .cloned()
        .collect()
}

impl Shared {
    /// Moves every stream of the routed processes that is not on the sink yet.
    fn apply(&mut self) -> Result<()> {
        let connection = pw::connect()?;
        let nodes = connection.nodes();
        let serial = nodes
            .iter()
            .find(|node| node.is_sink() && node.name == self.sink)
            .map(|node| node.serial)
            .context("the game's virtual audio device is gone")?;
        let pids: Vec<_> = {
            let closing = CLOSING.lock().unwrap_or_else(PoisonError::into_inner);
            let routed = self.pids.iter().copied();
            routed.filter(|pid| !closing.contains(pid)).collect()
        };
        for stream in streams(&nodes, &pids) {
            if !self.moved.contains(&stream.id) {
                connection.move_stream(stream.id, Some(serial))?;
                self.moved.insert(stream.id);
            }
        }
        self.moved
            .retain(|id| nodes.iter().any(|node| node.id == *id));
        Ok(())
    }
    fn release(&mut self, pid: u32) {
        if let Some(at) = self.pids.iter().position(|p| *p == pid) {
            self.pids.swap_remove(at);
        }
        if self.pids.contains(&pid) {
            return;
        }
        let Ok(connection) = pw::connect() else {
            return;
        };
        for stream in streams(&connection.nodes(), &[pid]) {
            if self.moved.remove(&stream.id) {
                let _ = connection.move_stream(stream.id, None);
            }
        }
    }
}

/// The game's process played on a virtual sink while this lives.
pub struct AppRoute {
    exe: String,
    pid: u32,
    pub sink: String,
}
impl AppRoute {
    /// Play process `pid` on the configured `virtual_sink`, else on a sink of the host's.
    pub fn acquire(config: &Config, _directory: &Path, pid: u32) -> Result<Self> {
        let connection = pw::connect()?;
        if streams(&connection.nodes(), &[pid]).is_empty() {
            return Err(NoSoundYet.into());
        }
        let mut slot = shared();
        if slot
            .as_ref()
            .is_some_and(|s| s.own.as_ref().is_some_and(|sink| !sink.alive()))
        {
            *slot = None;
        }
        if slot.is_none() {
            let wanted = config.get("virtual_sink", "");
            let named = endpoints()?.into_iter().find(|e| {
                !wanted.is_empty() && (e.id == wanted || e.name.eq_ignore_ascii_case(wanted))
            });
            let (sink, own) = match named {
                Some(endpoint) => (endpoint.id, None),
                None => {
                    let own = connection.create_sink(SINK, "Rubylight Game Audio", 8)?;
                    (SINK.to_owned(), Some(own))
                }
            };
            // A game opens further streams as it goes from its launcher to its menu. PipeWire's
            // own thread reports them and must not wait for the lock.
            let watch = pw::watch(Arc::new(|| {
                let _ = std::thread::Builder::new()
                    .name("game-audio".into())
                    .spawn(|| {
                        if let Some(shared) = shared().as_mut() {
                            let _ = shared.apply();
                        }
                    });
            }));
            *slot = Some(Shared {
                sink,
                own,
                pids: vec![],
                moved: BTreeSet::new(),
                _watch: Some(watch),
            });
        }
        let active = slot.as_mut().expect("set above");
        active.pids.push(pid);
        let route = Self {
            exe: crate::process::image_path(pid)
                .unwrap_or_default()
                .to_lowercase(),
            pid,
            sink: active.sink.clone(),
        };
        let applied = active.apply();
        drop(slot);
        applied?;
        Ok(route)
    }
    /// The routed program's path, in lower case.
    pub fn program(&self) -> &str {
        &self.exe
    }
    /// The device the user chose for the game: PipeWire keeps none apart from the default.
    pub fn users_device(&self) -> Option<&str> {
        None
    }
    /// Which of the game's processes left `unrouted`, or of these routes', play where the PC
    /// plays the game and not on the routes' sink.
    pub fn plays_elsewhere(routes: &[&AppRoute], unrouted: &[u32]) -> Result<OnThePc> {
        let nodes = pw::connect()?.nodes();
        let moved = shared()
            .as_ref()
            .map(|shared| shared.moved.clone())
            .unwrap_or_default();
        let pids: Vec<u32> = routes
            .iter()
            .map(|route| route.pid)
            .chain(unrouted.iter().copied())
            .collect();
        let mut elsewhere: Vec<u32> = streams(&nodes, &pids)
            .into_iter()
            .filter(|stream| stream.running && !moved.contains(&stream.id))
            .filter_map(|stream| stream.pid)
            .collect();
        elsewhere.sort_unstable();
        elsewhere.dedup();
        Ok(OnThePc {
            pids: elsewhere,
            maybe_voice: false,
        })
    }
}
impl Drop for AppRoute {
    fn drop(&mut self) {
        let mut slot = shared();
        let Some(shared) = slot.as_mut() else { return };
        shared.release(self.pid);
        if shared.pids.is_empty() {
            let old = slot.take();
            drop(slot);
            drop(old);
        }
    }
}

/// Streams go back to the default device by themselves when the host's sink goes with it, so an
/// interrupted stream leaves nothing.
pub fn recover(_directory: &Path) -> Result<()> {
    Ok(())
}
/// The host is about to stop processes `pids`: they are not routed until this drops.
pub fn put_back(_directory: &Path, pids: impl FnOnce() -> Result<Vec<u32>>) -> Result<Closing> {
    let pids = pids()?;
    CLOSING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .extend(&pids);
    Ok(Closing { pids })
}
/// Programs the host stops: routed again once this drops.
pub struct Closing {
    pids: Vec<u32>,
}
impl Drop for Closing {
    fn drop(&mut self) {
        CLOSING
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|pid| !self.pids.contains(pid));
    }
}
