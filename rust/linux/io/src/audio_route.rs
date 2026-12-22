//! Where programs play while a client listens: a virtual sink of the host's own (or one the
//! user names), made the default device for the stream and undone after it.
use crate::pw::{self, Connection, Node, VirtualSink};
use anyhow::{Context, Result, bail};
use butterpollo_config::config::Config;
use butterpollo_session::session::AudioPreparation;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

#[path = "../../../windows/io/src/audio_route/hooks.rs"]
pub mod hooks;
mod microphone;
pub mod notify;
pub mod workstation;

pub use microphone::{
    MicrophoneFormats, MicrophoneRoute, SavedDefaults, SteamMicrophoneGain,
    install_steam_microphone, match_steam_microphone_format, recover_microphone, steam_microphone,
};

/// The host's own sink. Its node name; the description is what sound settings show.
pub(crate) const SPEAKERS: &str = "rubylight-speakers";
const JOURNAL: &str = "audio-recovery.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Endpoint {
    pub id: String,
    pub name: String,
    pub description: String,
    pub adapter: String,
    pub default: bool,
    pub virtual_sink: bool,
}
pub fn endpoints() -> Result<Vec<Endpoint>> {
    let connection = pw::connect()?;
    let default = connection.default(pw::Default::Sink);
    Ok(connection
        .nodes()
        .into_iter()
        .filter(Node::is_sink)
        .map(|node| endpoint(node, default.as_deref()))
        .collect())
}
fn endpoint(node: Node, default: Option<&str>) -> Endpoint {
    let name = if node.description.is_empty() {
        node.name.clone()
    } else {
        node.description.clone()
    };
    Endpoint {
        default: default == Some(&node.name),
        virtual_sink: is_virtual(&node),
        description: name.clone(),
        adapter: node.driver,
        id: node.name,
        name,
    }
}
fn is_virtual(node: &Node) -> bool {
    node.name == SPEAKERS || node.driver == "support.null-audio-sink"
}

/// What the desktop used before the stream, kept on disk until it is put back.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Journal {
    /// The device the user had chosen; none when the session manager picked.
    configured: Option<String>,
    /// The device that was playing, for the choice between it and the stream's.
    current: Option<String>,
    applied: String,
}
fn read(directory: &Path, file: &str) -> Option<Journal> {
    serde_json::from_slice(&std::fs::read(directory.join(file)).ok()?).ok()
}
fn save(directory: &Path, file: &str, journal: &Journal) -> Result<()> {
    butterpollo_session::state::atomic_write(
        &directory.join(file),
        &serde_json::to_vec_pretty(journal)?,
    )
    .context("saving the audio devices to restore")
}
fn forget(directory: &Path, file: &str) -> Result<()> {
    match std::fs::remove_file(directory.join(file)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}
/// Puts the default device back unless the user has chosen another one since.
fn restore(directory: &Path, file: &str, source: bool) -> Result<()> {
    let Some(journal) = read(directory, file) else {
        return forget(directory, file);
    };
    let connection = pw::connect()?;
    let configured = connection.default(if source {
        pw::Default::ConfiguredSource
    } else {
        pw::Default::ConfiguredSink
    });
    if configured.as_deref() == Some(&*journal.applied) {
        connection.set_default(source, journal.configured.as_deref())?;
    }
    forget(directory, file)
}

struct Active {
    directory: PathBuf,
    sink: String,
    virtual_sink: bool,
    capture_only: bool,
    host_audio: bool,
    requested_sink: String,
    /// The host's own sink, gone when this drops.
    own: Option<(Arc<Connection>, VirtualSink, usize)>,
    users: usize,
    /// Channels each live stream asked for; the sink has the most of them.
    channels: BTreeMap<u64, usize>,
}
static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);
static NEXT_ROUTE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
fn active() -> std::sync::MutexGuard<'static, Option<Active>> {
    ACTIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct Route {
    pub sink: String,
    directory: PathBuf,
    keep_default: bool,
    capture_only: bool,
    virtual_sink: bool,
    host_audio: bool,
    requested_sink: String,
    id: u64,
}
impl AudioPreparation<Route> for Arc<Route> {
    fn route(&self) -> Arc<Route> {
        self.clone()
    }
}

/// Restores what an interrupted stream left, unless a stream is using it.
pub fn recover(directory: &Path) -> Result<()> {
    let active = active();
    if active.is_some() {
        return Ok(());
    }
    restore(directory, JOURNAL, false)?;
    hooks::mark_audio(false)
}
/// Whether playback is redirected to a virtual sink other than `physical_endpoint_id`.
pub fn redirects_to_virtual_sink(directory: &Path, physical_endpoint_id: &str) -> bool {
    active().as_ref().is_some_and(|active| {
        active.directory == directory
            && !active.capture_only
            && active.virtual_sink
            && active.sink != physical_endpoint_id
    })
}

fn desired_capture_only(config: &Config, host_audio: bool) -> bool {
    host_audio || !config.boolean("stream_audio", true)
}
fn desired_sink(config: &Config, host_audio: bool) -> &str {
    config.get(
        if host_audio {
            "audio_sink"
        } else {
            "virtual_sink"
        },
        "",
    )
}
/// The sink the user named, by node name or by the name sound settings show.
fn find<'a>(available: &'a [Endpoint], wanted: &str) -> Option<&'a Endpoint> {
    available.iter().find(|e| e.id == wanted).or_else(|| {
        available
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(wanted))
    })
}
/// Makes the host's sink with `channels`, which replaces one of another layout.
fn own_sink(connection: &Arc<Connection>, channels: usize) -> Result<VirtualSink> {
    let sink = connection.create_sink(SPEAKERS, "Rubylight Speakers", channels)?;
    // The registry names it once the session manager has it.
    let (sender, receiver) = std::sync::mpsc::channel();
    let _watch = pw::watch(Arc::new(move || {
        let _ = sender.send(());
    }));
    let until = std::time::Instant::now() + Duration::from_secs(2);
    while !connection.nodes().iter().any(|node| node.name == SPEAKERS) {
        let left = until.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() || receiver.recv_timeout(left).is_err() {
            bail!("PipeWire did not publish the virtual sink");
        }
    }
    Ok(sink)
}

impl Route {
    /// A route that owns no device and restores nothing when dropped. Only
    /// for tests of how long the host keeps a route (the `test-route`
    /// feature).
    #[cfg(feature = "test-route")]
    pub fn detached(directory: &Path) -> Self {
        Self {
            sink: String::new(),
            directory: directory.into(),
            keep_default: false,
            capture_only: true,
            virtual_sink: false,
            host_audio: false,
            requested_sink: String::new(),
            id: 0,
        }
    }
    /// Whether this route matches the routing mode and configured sink requested
    /// by `(config, host_audio)`.
    pub fn matches_request(&self, config: &Config, host_audio: bool) -> bool {
        self.host_audio == host_audio
            && self.capture_only == desired_capture_only(config, host_audio)
            && self.requested_sink == desired_sink(config, host_audio)
    }
    /// Whether no other live stream shares this route.
    pub fn is_sole_active(&self) -> bool {
        active().as_ref().is_some_and(|active| active.users == 1)
    }
    pub fn warning(&self, host_audio: bool) -> Option<&'static str> {
        (!host_audio && !self.capture_only && !self.virtual_sink).then_some(
            "The selected output is not a virtual device, so game audio also plays on this PC.",
        )
    }
    pub fn acquire(
        config: &Config,
        directory: &Path,
        host_audio: bool,
        channels: usize,
    ) -> Result<Self> {
        Self::acquire_with_snapshot(config, directory, host_audio, channels, None)
    }
    pub fn acquire_with_snapshot(
        config: &Config,
        directory: &Path,
        host_audio: bool,
        channels: usize,
        pre_display: Option<&PreDisplayDefaults>,
    ) -> Result<Self> {
        let capture_only = desired_capture_only(config, host_audio);
        let requested = desired_sink(config, host_audio).to_owned();
        let connection = pw::connect()?;
        let mut slot = active();
        // A restarted PipeWire took the host's sink along.
        if slot
            .as_ref()
            .is_some_and(|a| a.own.as_ref().is_some_and(|(_, sink, _)| !sink.alive()))
        {
            *slot = None;
        }
        let route = |active: &Active, id| Self {
            sink: active.sink.clone(),
            directory: directory.into(),
            keep_default: config.boolean("keep_sink_default", true),
            capture_only: active.capture_only,
            virtual_sink: active.virtual_sink,
            host_audio: active.host_audio,
            requested_sink: active.requested_sink.clone(),
            id,
        };
        let id = NEXT_ROUTE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(active) = slot.as_mut() {
            anyhow::ensure!(
                active.directory == directory && active.capture_only == capture_only,
                "another active session uses a different audio route"
            );
            active.users += 1;
            return Ok(route(active, id));
        }
        let available = endpoints()?;
        let default = connection.default(pw::Default::Sink);
        let named = if requested.is_empty() {
            None
        } else {
            find(&available, &requested).cloned()
        };
        if !requested.is_empty() && named.is_none() {
            tracing::warn!(sink = %requested, "the configured audio device is not available");
        }
        if capture_only {
            let sink = named
                .map(|e| e.id)
                .or(default)
                .context("no audio output is available")?;
            let virtual_sink = available.iter().any(|e| e.id == sink && e.virtual_sink);
            let active = slot.insert(Active {
                directory: directory.into(),
                sink,
                virtual_sink,
                capture_only,
                host_audio,
                requested_sink: requested,
                own: None,
                users: 1,
                channels: BTreeMap::new(),
            });
            return Ok(route(active, id));
        }
        let pending = read(directory, JOURNAL);
        let (sink, virtual_sink, own) = match named {
            Some(sink) => (sink.id, sink.virtual_sink, None),
            None => {
                let sink = own_sink(&connection, channels)?;
                (
                    SPEAKERS.to_owned(),
                    true,
                    Some((connection.clone(), sink, channels)),
                )
            }
        };
        // What an interrupted stream saved is still the user's choice.
        let journal = Journal {
            configured: match &pending {
                Some(before) => before.configured.clone(),
                None => connection.default(pw::Default::ConfiguredSink),
            },
            current: pending
                .and_then(|before| before.current)
                .or_else(|| pre_display.and_then(|before| before.playback[0].clone()))
                .or(default),
            applied: sink.clone(),
        };
        save(directory, JOURNAL, &journal)?;
        hooks::mark_audio(true)?;
        if let Err(error) = connection.set_default(false, Some(&sink)) {
            drop(own);
            let _ = restore(directory, JOURNAL, false);
            let _ = hooks::mark_audio(false);
            return Err(error);
        }
        let active = slot.insert(Active {
            directory: directory.into(),
            sink,
            virtual_sink,
            capture_only,
            host_audio,
            requested_sink: requested,
            own,
            users: 1,
            channels: BTreeMap::from([(id, channels)]),
        });
        Ok(route(active, id))
    }
    /// Makes the managed virtual speakers the default again when `keep_sink_default` is on and
    /// something else took their place; the new choice is what teardown restores.
    pub fn maintain_default(&self) -> Result<()> {
        if self.capture_only || !self.keep_default {
            return Ok(());
        }
        let slot = active();
        let Some(active) = slot.as_ref() else {
            return Ok(());
        };
        let connection = pw::connect()?;
        let configured = connection.default(pw::Default::ConfiguredSink);
        if configured.as_deref() == Some(&*active.sink) {
            return Ok(());
        }
        if let Some(chosen) = configured {
            let mut journal = read(&self.directory, JOURNAL).unwrap_or_default();
            journal.configured = Some(chosen.clone());
            journal.current = Some(chosen);
            journal.applied = active.sink.clone();
            save(&self.directory, JOURNAL, &journal)?;
        }
        connection.set_default(false, Some(&active.sink))
    }
    pub fn capture_sink(&self, config: &Config) -> Result<String> {
        let connection = pw::connect()?;
        let nodes = connection.nodes();
        if self.capture_only && self.requested_sink.is_empty() {
            // The PC's own output is followed wherever the user moves it.
            return connection
                .default(pw::Default::Sink)
                .context("no audio output is available");
        }
        if nodes
            .iter()
            .any(|node| node.is_sink() && node.name == self.sink)
        {
            return Ok(self.sink.clone());
        }
        if config.boolean("auto_capture_sink", true) && !self.virtual_sink {
            return connection
                .default(pw::Default::Sink)
                .context("no audio output is available");
        }
        bail!("the streaming audio device {} is gone", self.sink)
    }
    /// Gives the host's sink room for `channels` and returns the channels it now has: more when
    /// another stream on it needs them.
    pub fn set_channels(&self, channels: usize) -> Result<usize> {
        let mut slot = active();
        let Some(active) = slot.as_mut().filter(|_| !self.capture_only) else {
            return Ok(channels);
        };
        active.channels.insert(self.id, channels);
        let wanted = active.channels.values().copied().max().unwrap_or(channels);
        let Some((connection, _, has)) = &active.own else {
            let nodes = pw::connect()?.nodes();
            return Ok(nodes
                .iter()
                .find(|node| node.name == active.sink)
                .map_or(channels, |node| node.positions().len()));
        };
        if *has == wanted {
            return Ok(wanted);
        }
        let connection = connection.clone();
        // Two sinks of one name would leave the session manager a choice.
        active.own = None;
        let sink = own_sink(&connection, wanted)?;
        active.own = Some((connection.clone(), sink, wanted));
        connection.set_default(false, Some(&active.sink))?;
        Ok(wanted)
    }
}
impl Drop for Route {
    fn drop(&mut self) {
        if self.id == 0 {
            return;
        }
        let mut slot = active();
        let Some(active) = slot.as_mut() else { return };
        active.channels.remove(&self.id);
        active.users -= 1;
        if active.users > 0 {
            return;
        }
        let managed = !active.capture_only;
        if managed {
            // The default moves first, so programs go straight to it and not to a third device.
            if let Err(error) = restore(&self.directory, JOURNAL, false) {
                tracing::warn!(error = %format!("{error:#}"), "the audio device was not restored; trying again when PipeWire changes");
            } else if let Err(error) = hooks::mark_audio(false) {
                tracing::warn!(%error, "the audio recovery mark was not cleared");
            }
        }
        *slot = None;
    }
}

/// The user's output, for playing along on the PC while its sound goes to a stream.
pub fn pre_stream_physical_endpoint(directory: &Path) -> Option<Endpoint> {
    let available = endpoints().ok()?;
    let saved = read(directory, JOURNAL).and_then(|j| j.configured.or(j.current));
    let real = |e: &&Endpoint| !e.virtual_sink;
    available
        .iter()
        .filter(real)
        .find(|e| Some(&e.id) == saved.as_ref())
        .or_else(|| available.iter().filter(real).find(|e| e.default))
        .or_else(|| available.iter().find(real))
        .cloned()
}

/// The defaults before the displays change, which can take a monitor's speakers away.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreDisplayDefaults {
    pub playback: [Option<String>; 3],
    pub capture: [Option<String>; 3],
}
pub fn snapshot_before_display(directory: &Path) -> Option<PreDisplayDefaults> {
    if active().is_some() || directory.join(JOURNAL).exists() {
        return None;
    }
    let connection = pw::connect().ok()?;
    let three = |name: Option<String>| [name.clone(), name.clone(), name];
    Some(PreDisplayDefaults {
        playback: three(connection.default(pw::Default::Sink)),
        capture: three(connection.default(pw::Default::Source)),
    })
}

/// Connects to PipeWire ahead of the first launch. The host's sink needs no driver.
pub fn warm_steam_speakers(_config: &Config, _directory: &Path) {
    if let Err(error) = pw::connect() {
        tracing::warn!(error = %format!("{error:#}"), "audio is unavailable");
    }
}

/// Retries restores that failed, whenever PipeWire's devices change.
pub struct PendingRestoreWatch {
    stop: std::sync::mpsc::Sender<bool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl PendingRestoreWatch {
    pub fn start(directory: PathBuf) -> Self {
        let (stop, wake) = std::sync::mpsc::channel();
        let changed = stop.clone();
        let thread = std::thread::Builder::new()
            .name("audio-restore".into())
            .spawn(move || {
                let _watch = pw::watch(Arc::new(move || {
                    let _ = changed.send(false);
                }));
                while let Ok(false) = wake.recv() {
                    // A burst of changes is one look.
                    while let Ok(stopping) = wake.recv_timeout(Duration::from_millis(200)) {
                        if stopping {
                            return;
                        }
                    }
                    if active().is_none() && directory.join(JOURNAL).exists() {
                        let _ = recover(&directory);
                    }
                    if !microphone::in_use() && directory.join(microphone::JOURNAL).exists() {
                        let _ = recover_microphone(&directory);
                    }
                }
            })
            .ok();
        Self { stop, thread }
    }
}
impl Drop for PendingRestoreWatch {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
