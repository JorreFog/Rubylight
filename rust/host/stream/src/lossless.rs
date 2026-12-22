//! Lossless Scaling for a stream, as in Vibepollo: once the game runs, a
//! temporary "Vibeshine" game profile limited to the game's programs is
//! added to Lossless Scaling's settings, Lossless Scaling is restarted, and
//! its hotkey starts scaling the game. When the app stops, Lossless Scaling
//! is closed and the profile removed.
use anyhow::{Context, Result, bail};
use butterpollo_media_policy::lossless::{Options, Profile};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use xmltree::{Element, EmitterConfig, XMLNode};

/// The profile's title; Vibepollo's, so either host removes the other's.
const TITLE: &str = "Vibeshine";

fn parse(text: &str) -> Result<Element> {
    Ok(Element::parse(
        text.trim_start_matches('\u{feff}').as_bytes(),
    )?)
}
fn write(root: &Element) -> Result<String> {
    let mut bytes = vec![];
    root.write_with_config(
        &mut bytes,
        EmitterConfig::new()
            .perform_indent(true)
            .indent_string("  "),
    )?;
    Ok(String::from_utf8(bytes)?)
}
fn text_of(element: &Element, name: &str) -> String {
    element
        .get_child(name)
        .and_then(|child| child.get_text())
        .map(|t| t.trim().to_owned())
        .unwrap_or_default()
}
fn set(element: &mut Element, name: &str, value: impl ToString) {
    let value = value.to_string();
    if let Some(child) = element.get_mut_child(name) {
        child.children = vec![XMLNode::Text(value)];
    } else {
        let mut child = Element::new(name);
        child.children.push(XMLNode::Text(value));
        element.children.push(XMLNode::Element(child));
    }
}
fn profiles(root: &mut Element) -> Result<&mut Element> {
    root.get_mut_child("GameProfiles")
        .context("Lossless Scaling settings have no game profiles")
}
fn remove_ours(profiles: &mut Element) -> bool {
    let before = profiles.children.len();
    profiles.children.retain(|node| match node {
        XMLNode::Element(profile) => {
            !(profile.name == "Profile" && text_of(profile, "Title") == TITLE)
        }
        _ => true,
    });
    profiles.children.len() != before
}
fn number(value: f64) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}
/// Settings with our profile for the programs in `filter` (lower-case file
/// names joined with `;`), copied from the default profile.
pub fn with_profile(settings: &str, profile: &Profile, filter: &str) -> Result<String> {
    let mut root = parse(settings)?;
    let list = profiles(&mut root)?;
    remove_ours(list);
    let template = {
        let profiles: Vec<&Element> = list
            .children
            .iter()
            .filter_map(XMLNode::as_element)
            .filter(|p| p.name == "Profile")
            .collect();
        profiles
            .iter()
            .find(|p| text_of(p, "Path").is_empty())
            .or(profiles.first())
            .map(|p| (*p).clone())
            .unwrap_or_else(|| Element::new("Profile"))
    };
    let mut ours = template;
    set(&mut ours, "Title", TITLE);
    set(&mut ours, "Path", filter);
    set(&mut ours, "Filter", filter);
    set(&mut ours, "AutoScale", profile.auto_scale);
    set(&mut ours, "AutoScaleDelay", 0);
    set(&mut ours, "SyncMode", "OFF");
    if let Some(capture) = profile.capture_api {
        set(&mut ours, "CaptureApi", capture);
    }
    if let Some(queue) = profile.queue_target {
        set(&mut ours, "QueueTarget", queue.max(0));
    }
    if let Some(hdr) = profile.hdr {
        set(&mut ours, "HdrSupport", hdr);
    }
    set(&mut ours, "FrameGeneration", profile.frame_generation);
    if let Some(mode) = profile.lsfg3_mode {
        set(&mut ours, "LSFG3Mode1", mode);
    }
    let size = if profile.performance_mode {
        "PERFORMANCE"
    } else {
        "BALANCED"
    };
    set(&mut ours, "LSFGSize", size);
    if profile.scaling_type == "LS1" {
        set(&mut ours, "LS1Type", size);
    }
    set(&mut ours, "MaxFrameLatency", 1);
    set(&mut ours, "LSFGFlowScale", profile.flow_scale);
    if let Some(target) = profile.target_fps {
        set(&mut ours, "LSFG3Target", number(target));
    }
    set(&mut ours, "ScaleFactor", number(profile.scale_factor));
    set(&mut ours, "ScalingType", profile.scaling_type);
    if (profile.scale_factor - 1.).abs() > 0.01 {
        set(&mut ours, "ScalingMode", "Custom");
        set(&mut ours, "ResizeBeforeScaling", true);
    }
    if let Some(sharpness) = profile.sharpness {
        set(&mut ours, "Sharpness", sharpness);
    }
    if let Some(sharpness) = profile.ls1_sharpness {
        set(&mut ours, "LS1Sharpness", sharpness);
    }
    if let Some(kind) = &profile.anime4k_type {
        set(&mut ours, "Anime4kType", kind);
    }
    if let Some(vrs) = profile.anime4k_vrs {
        set(&mut ours, "VRS", vrs);
    }
    list.children.push(XMLNode::Element(ours));
    write(&root)
}
/// Settings without our profile, or `None` when there is none.
pub fn without_profile(settings: &str) -> Result<Option<String>> {
    let mut root = parse(settings)?;
    if !remove_ours(profiles(&mut root)?) {
        return Ok(None);
    }
    write(&root).map(Some)
}
/// The hotkey Lossless Scaling scales with.
pub fn hotkey(settings: &str) -> Option<(Vec<u16>, u16)> {
    let root = parse(settings).ok()?;
    butterpollo_media_policy::lossless::hotkey(
        &text_of(&root, "Hotkey"),
        &text_of(&root, "HotkeyModifierKeys"),
    )
}
/// The game's program names: the programs in `folder` (up to 256), or the
/// programs that are running.
fn filter(folder: Option<&Path>, running: &[String]) -> String {
    const MAX_FILTER_ENTRIES: usize = 50_000;
    let mut names: BTreeSet<String> = running.iter().map(|n| n.to_ascii_lowercase()).collect();
    if let Some(folder) = folder {
        let mut pending = vec![(folder.to_owned(), 0)];
        let mut visited = 0usize;
        'walk: while let Some((dir, depth)) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                visited += 1;
                if visited > MAX_FILTER_ENTRIES {
                    break 'walk;
                }
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_symlink() {
                    continue;
                }
                let path = entry.path();
                if kind.is_dir() && depth < 6 {
                    pending.push((path, depth + 1));
                } else if kind.is_file()
                    && path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
                    && let Some(name) = path.file_name()
                {
                    names.insert(name.to_string_lossy().to_ascii_lowercase());
                }
                if names.len() >= 256 {
                    break 'walk;
                }
            }
        }
    }
    names.into_iter().collect::<Vec<_>>().join(";")
}

const OBSERVATION: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(250);
const MAX_JOURNAL_BYTES: usize = 64 * 1024;
const MAX_SETTINGS_BYTES: usize = 16 * 1024 * 1024;

/// Serializes startup crash recovery, session profile writes, and teardown cleanup across
/// `Settings.xml` and `.rubylight-lossless.journal.json`. Tracks the count of live applied
/// sessions so startup recovery never tears down an active session.
/// Always acquired before `Session::applied` when both are locked.
static JOURNAL_LOCK: Mutex<usize> = Mutex::new(0);

#[derive(Clone, Debug)]
struct Sample {
    process: butterpollo_session::steam::Process,
    path: String,
    cpu_time: u64,
    working_set: u64,
    windowed: bool,
}
impl Sample {
    fn identity(&self) -> (u32, u64) {
        (self.process.pid, self.process.started)
    }
}
struct Candidate {
    sample: Sample,
    start_cpu: u64,
    peak_working_set: u64,
    first_seen: Duration,
    last_seen: Duration,
}
fn normalized(path: &str) -> String {
    path.replace('/', "\\").to_lowercase()
}
fn in_folder(path: &str, folder: Option<&str>) -> bool {
    let Some(folder) = folder.filter(|folder| !folder.is_empty()) else {
        return false;
    };
    let folder = normalized(folder);
    let folder = folder.trim_end_matches('\\');
    let path = normalized(path);
    path == folder
        || path
            .strip_prefix(folder)
            .is_some_and(|tail| tail.starts_with('\\'))
}
fn name_ignored(name: &str) -> bool {
    const IGNORED: [&str; 4] = [
        "losslessscaling.exe",
        "lossless scaling.exe",
        "playnite.desktopapp.exe",
        "playnite.fullscreenapp.exe",
    ];
    IGNORED
        .iter()
        .any(|ignored| name.eq_ignore_ascii_case(ignored))
}

fn prefilter_process(
    process: &butterpollo_session::steam::Process,
    baseline: &HashSet<(u32, u64)>,
    current: Option<&Sample>,
) -> bool {
    if current.is_none() {
        !baseline.contains(&(process.pid, process.started))
    } else {
        !name_ignored(&process.name)
    }
}

#[cfg(test)]
fn cached_image_path<F: FnOnce(u32) -> Option<String>>(
    cache: &mut HashMap<(u32, u64), String>,
    identity: (u32, u64),
    fetch: F,
) -> Option<String> {
    if let Some(path) = cache.get(&identity) {
        return Some(path.clone());
    }
    let path = fetch(identity.0)?;
    cache.insert(identity, path.clone());
    Some(path)
}

fn cached_image_path_entry<F: FnOnce(u32) -> Option<String>>(
    cache: &mut HashMap<(u32, u64), Option<String>>,
    identity: (u32, u64),
    fetch: F,
) -> Option<String> {
    if let Some(cached) = cache.get(&identity) {
        return cached.clone();
    }
    // Negative-cache `None` so protected/anti-cheat PIDs are not re-probed on every tick.
    let path = fetch(identity.0);
    cache.insert(identity, path.clone());
    path
}

fn eligible(
    sample: &Sample,
    baseline: &HashSet<(u32, u64)>,
    current: Option<&Sample>,
    folder: Option<&str>,
) -> bool {
    if current.is_none() {
        return !baseline.contains(&sample.identity());
    }
    sample.windowed
        && !name_ignored(&sample.process.name)
        && (in_folder(&sample.path, folder)
            || current.is_some_and(|game| normalized(&sample.path) == normalized(&game.path)))
}
fn observe(candidates: &mut BTreeMap<(u32, u64), Candidate>, samples: Vec<Sample>, now: Duration) {
    let alive: HashSet<_> = samples.iter().map(Sample::identity).collect();
    // An exited launcher must not beat its replacement; creation times also distinguish PID reuse.
    candidates.retain(|identity, _| alive.contains(identity));
    for sample in samples {
        let candidate = candidates
            .entry(sample.identity())
            .or_insert_with(|| Candidate {
                start_cpu: sample.cpu_time,
                peak_working_set: 0,
                first_seen: now,
                last_seen: now,
                sample: sample.clone(),
            });
        if candidate.start_cpu == 0 {
            candidate.start_cpu = sample.cpu_time;
        }
        candidate.peak_working_set = candidate.peak_working_set.max(sample.working_set);
        candidate.last_seen = now;
        candidate.sample = sample;
    }
}
fn select_game<'a>(
    candidates: &'a BTreeMap<(u32, u64), Candidate>,
    root_pid: u32,
    folder: Option<&str>,
    executable: Option<&str>,
    windows: Option<&str>,
    cpu_count: u32,
) -> Option<&'a Sample> {
    let scores: Vec<_> = candidates
        .values()
        .filter_map(|candidate| {
            if candidate.start_cpu == 0
                || candidate.sample.cpu_time < candidate.start_cpu
                || candidate.last_seen <= candidate.first_seen
                || candidate.sample.path.is_empty()
            {
                return None;
            }
            let elapsed = (candidate.last_seen - candidate.first_seen)
                .as_secs_f64()
                .max(0.1);
            let cpu = (candidate.sample.cpu_time - candidate.start_cpu) as f64
                / 10_000_000.
                / (elapsed * f64::from(cpu_count));
            let memory = candidate.peak_working_set as f64 / (1024. * 1024.);
            Some((&candidate.sample, cpu, memory))
        })
        .collect();
    let max_cpu = scores.iter().map(|(_, cpu, _)| *cpu).fold(0., f64::max);
    let max_memory = scores
        .iter()
        .map(|(_, _, memory)| *memory)
        .fold(0., f64::max);
    let cpu_weight = if max_cpu < 0.08 { 0.5 } else { 0.7 };
    let mut best = None;
    let mut best_score = -1.;
    for (sample, cpu, memory) in scores {
        let cpu_norm = if max_cpu > 0. { cpu / max_cpu } else { 0. };
        let memory_norm = if max_memory > 0. {
            memory / max_memory
        } else {
            0.
        };
        let preferred = in_folder(&sample.path, folder);
        let mut score = cpu_weight * cpu_norm + (1. - cpu_weight) * memory_norm;
        if preferred {
            score += 0.2;
        }
        if executable.is_some_and(|exe| normalized(exe) == normalized(&sample.path)) {
            score += 0.25;
        }
        if sample.process.pid == root_pid {
            score += if preferred { 0.05 } else { -0.05 };
        }
        score += cpu.min(1.) * 0.15;
        if windows.is_some_and(|path| !path.is_empty()) {
            if in_folder(&sample.path, windows) {
                score -= 0.2;
                if cpu < 0.02 && memory < 48. {
                    score -= 0.05;
                }
            }
        } else if cpu < 0.015 && memory < 32. {
            score -= 0.05;
        }
        if score > best_score {
            best_score = score;
            best = Some(sample);
        }
    }
    best
}
fn retarget<'a>(current: Option<&Sample>, selected: Option<&'a Sample>) -> Option<&'a Sample> {
    selected.filter(|next| current.is_none_or(|game| game.identity() != next.identity()))
}
/// Lossless Scaling for one running app.
#[derive(Clone)]
struct Applied {
    settings: PathBuf,
    program: PathBuf,
    session: u32,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct SettingsJournal {
    program: PathBuf,
    session: u32,
}
pub struct Session {
    stop: Arc<AtomicBool>,
    applied: Arc<Mutex<Option<Applied>>>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Session {
    /// `folder` names the game's folder once it is known (it may change).
    pub fn start(
        options: Options,
        configured_program: String,
        baseline: Vec<butterpollo_session::steam::Process>,
        root_pid: u32,
        folder: Box<dyn Fn() -> Option<String> + Send>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let applied = Arc::new(Mutex::new(None));
        let worker = {
            let (stop, applied) = (stop.clone(), applied.clone());
            std::thread::Builder::new()
                .name("lossless-scaling".into())
                .spawn(move || {
                    if let Err(error) = run(&options, &configured_program, &baseline, root_pid, folder.as_ref(), &stop, &applied) {
                        tracing::warn!(error = %format!("{error:#}"), "Lossless Scaling was not started");
                    }
                })
                .ok()
        };
        Self {
            stop,
            applied,
            worker,
        }
    }
    /// Close Lossless Scaling and remove the profile.
    pub fn stop(mut self) {
        self.finish();
    }

    fn finish(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let Some(applied) = self
            .applied
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        else {
            return;
        };
        match cleanup_applied(&applied) {
            Ok(_) => tracing::info!("closed Lossless Scaling and removed the stream's profile"),
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "the Lossless Scaling profile could not be removed")
            }
        }
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.finish();
    }
}
fn lossless_processes(program: &Path, session: u32) -> std::collections::BTreeMap<u32, u64> {
    let Ok(program) = std::fs::canonicalize(program) else {
        return BTreeMap::new();
    };
    butterpollo_win_io::process::processes()
        .unwrap_or_default()
        .into_iter()
        .filter(|p| {
            butterpollo_win_io::lossless::PROCESSES
                .iter()
                .any(|n| p.name.eq_ignore_ascii_case(n))
        })
        .filter(|p| {
            butterpollo_win_io::process::process_session(p.pid).ok() == Some(session)
                && butterpollo_win_io::process::image_path(p.pid)
                    .and_then(|path| std::fs::canonicalize(path).ok())
                    .is_some_and(|path| path.as_os_str().eq_ignore_ascii_case(program.as_os_str()))
        })
        .map(|p| (p.pid, p.started))
        .collect()
}
fn close_lossless(program: &Path, session: u32) {
    butterpollo_win_io::process::stop_processes(
        &lossless_processes(program, session),
        Duration::from_secs(4),
    );
}
fn wait(stop: &AtomicBool, duration: Duration) -> bool {
    let until = Instant::now() + duration;
    while Instant::now() < until {
        if stop.load(Ordering::Acquire) {
            return false;
        }
        std::thread::sleep(
            until
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(100)),
        );
    }
    !stop.load(Ordering::Acquire)
}
trait MonitorOps {
    fn processes(&self) -> Result<Vec<butterpollo_session::steam::Process>>;
    fn image_path(&self, pid: u32) -> Option<String>;
    fn has_window(&self, pid: u32) -> bool;
    fn usage(&self, pid: u32) -> Option<(u64, u64, u64)>;
    fn is_alive(&self, pid: u32, started: u64) -> bool;
    fn wait(&self, stop: &AtomicBool, duration: Duration) -> bool;
    fn apply(&mut self, game: &Sample, folder: Option<&str>) -> Result<()>;
}

struct WinMonitor<'a> {
    options: &'a Options,
    program: &'a Path,
    settings: &'a Path,
    stop: &'a AtomicBool,
    applied: &'a Mutex<Option<Applied>>,
}

impl MonitorOps for WinMonitor<'_> {
    fn processes(&self) -> Result<Vec<butterpollo_session::steam::Process>> {
        butterpollo_win_io::process::processes()
    }
    fn image_path(&self, pid: u32) -> Option<String> {
        butterpollo_win_io::process::image_path(pid)
    }
    fn has_window(&self, pid: u32) -> bool {
        !butterpollo_win_io::lossless::windows_of(pid).is_empty()
    }
    fn usage(&self, pid: u32) -> Option<(u64, u64, u64)> {
        butterpollo_win_io::process::usage(pid)
            .map(|usage| (usage.started, usage.cpu_time, usage.working_set))
    }
    fn is_alive(&self, pid: u32, started: u64) -> bool {
        butterpollo_win_io::process::creation_time(pid) == started
    }
    fn wait(&self, stop: &AtomicBool, duration: Duration) -> bool {
        wait(stop, duration)
    }
    fn apply(&mut self, game: &Sample, folder: Option<&str>) -> Result<()> {
        apply_game(
            self.options,
            self.program,
            self.settings,
            game,
            folder,
            self.stop,
            self.applied,
        )
    }
}

fn run(
    options: &Options,
    configured_program: &str,
    baseline: &[butterpollo_session::steam::Process],
    root_pid: u32,
    folder: &(dyn Fn() -> Option<String> + Send),
    stop: &AtomicBool,
    applied: &Mutex<Option<Applied>>,
) -> Result<()> {
    let program = butterpollo_win_io::lossless::program(configured_program)
        .context("Lossless Scaling was not found; set its path in Settings")?;
    let settings = butterpollo_win_io::lossless::settings_path().context("no signed-in user")?;
    if let Err(error) = recover_from_journal(&settings) {
        tracing::warn!(error = %format!("{error:#}"), "failed to recover previous Lossless Scaling profile");
    }
    let known: HashSet<(u32, u64)> = baseline.iter().map(|p| (p.pid, p.started)).collect();
    let (cpu_count, windows) = butterpollo_win_io::lossless::scoring_environment();
    let mut ops = WinMonitor {
        options,
        program: &program,
        settings: &settings,
        stop,
        applied,
    };
    monitor_with(
        &known,
        root_pid,
        folder,
        stop,
        windows.as_deref(),
        cpu_count,
        OBSERVATION,
        POLL,
        Duration::from_secs(options.launch_delay),
        &mut ops,
    )
}

#[allow(clippy::too_many_arguments)]
fn monitor_with(
    known: &HashSet<(u32, u64)>,
    root_pid: u32,
    folder: &(dyn Fn() -> Option<String> + Send),
    stop: &AtomicBool,
    windows: Option<&str>,
    cpu_count: u32,
    observation: Duration,
    poll: Duration,
    launch_delay: Duration,
    ops: &mut impl MonitorOps,
) -> Result<()> {
    let mut current: Option<Sample> = None;
    let mut paths: HashMap<(u32, u64), Option<String>> = HashMap::new();
    loop {
        let folder = folder().filter(|f| !f.trim().is_empty()).or_else(|| {
            current
                .as_ref()
                .and_then(|game| Path::new(&game.path).parent())
                .map(|path| path.to_string_lossy().into_owned())
        });
        let started = Instant::now();
        let mut candidates = BTreeMap::new();
        while started.elapsed() < observation {
            if stop.load(Ordering::Acquire) {
                return Ok(());
            }
            let processes = ops.processes()?;
            let live: HashSet<(u32, u64)> = processes.iter().map(|p| (p.pid, p.started)).collect();
            paths.retain(|identity, _| live.contains(identity));
            let samples = processes
                .into_iter()
                .filter(|p| prefilter_process(p, known, current.as_ref()))
                .filter_map(|process| {
                    let identity = (process.pid, process.started);
                    let path =
                        cached_image_path_entry(&mut paths, identity, |pid| ops.image_path(pid))?;
                    let mut sample = Sample {
                        windowed: true,
                        process,
                        path,
                        cpu_time: 0,
                        working_set: 0,
                    };
                    if !eligible(&sample, known, current.as_ref(), folder.as_deref()) {
                        return None;
                    }
                    if current.is_some() {
                        sample.windowed = ops.has_window(sample.process.pid);
                        if !sample.windowed {
                            return None;
                        }
                    }
                    let (usage_started, cpu_time, working_set) = ops.usage(sample.process.pid)?;
                    if usage_started != sample.process.started {
                        return None;
                    }
                    sample.cpu_time = cpu_time;
                    sample.working_set = working_set;
                    Some(sample)
                })
                .collect();
            observe(&mut candidates, samples, started.elapsed());
            if !ops.wait(stop, poll) {
                return Ok(());
            }
        }
        let selected = select_game(
            &candidates,
            current.as_ref().map_or(root_pid, |game| game.process.pid),
            folder.as_deref(),
            current.as_ref().map(|game| game.path.as_str()),
            windows,
            cpu_count,
        )
        .or_else(|| {
            // The focus selector can still use a window when no CPU samples were usable.
            current
                .as_ref()
                .and_then(|_| candidates.values().next().map(|c| &c.sample))
        });
        let Some(game) = retarget(current.as_ref(), selected).cloned() else {
            continue;
        };
        if current.is_none() && !ops.wait(stop, launch_delay) {
            return Ok(());
        }
        if !ops.is_alive(game.process.pid, game.process.started) {
            continue;
        }
        tracing::info!(game = %game.process.name, pid = game.process.pid, "targeting Lossless Scaling at the game");
        ops.apply(&game, folder.as_deref())?;
        current = Some(game);
    }
}
/// Verifies that no existing component in `path` is a reparse point (junction or
/// symlink) before the host (often running elevated) reads or writes it.
fn refuse_reparse_points(path: &Path) -> Result<()> {
    #[cfg(any(windows, target_os = "linux"))]
    {
        use butterpollo_win_io::os::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

        let mut current = std::path::PathBuf::new();
        for component in path.components() {
            current.push(component);
            if matches!(
                component,
                std::path::Component::Prefix(_) | std::path::Component::RootDir
            ) {
                continue;
            }
            match std::fs::symlink_metadata(&current) {
                Ok(meta) => {
                    anyhow::ensure!(
                        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                        "refusing reparse point in {}",
                        current.display()
                    );
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error).with_context(|| format!("checking {}", current.display()));
                }
            }
        }
    }
    Ok(())
}

/// Runs a Lossless Scaling file operation as the signed-in Windows user so
/// user-controlled AppData folders are never read, replaced, or deleted with
/// SYSTEM privileges; unit tests run against temp directories as themselves.
fn as_user<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    if cfg!(test) {
        return work();
    }
    butterpollo_win_io::user_folder::as_user(work).map_err(|error| anyhow::anyhow!("{error}"))?
}

/// Pins the parent folder of `path` open without sharing deletion so it cannot
/// be renamed or swapped to a junction between `refuse_reparse_points` and the
/// file operation.
fn hold_parent(path: &Path) -> Result<Option<butterpollo_win_io::process::Hold>> {
    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(None);
    };
    match butterpollo_win_io::process::Hold::new([parent]) {
        Ok(hold) => Ok(Some(hold)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("opening {}", parent.display())),
    }
}

fn read_bounded(path: &Path, max_bytes: usize) -> Result<Option<Vec<u8>>> {
    use std::io::Read;

    let file = {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use butterpollo_win_io::os::fs::OpenOptionsExt;
            const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        match options.open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
        }
    };
    #[cfg(windows)]
    {
        use butterpollo_win_io::os::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        let meta = file
            .metadata()
            .with_context(|| format!("checking {}", path.display()))?;
        anyhow::ensure!(
            meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "refusing reparse point in {}",
            path.display()
        );
    }
    let mut bytes = Vec::new();
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("reading {}", path.display()))?;
    anyhow::ensure!(
        bytes.len() <= max_bytes,
        "{} exceeds {} byte limit",
        path.display(),
        max_bytes
    );
    Ok(Some(bytes))
}

fn read_settings(path: &Path) -> Result<String> {
    as_user(|| {
        let _hold = hold_parent(path)?;
        refuse_reparse_points(path)?;
        let bytes = read_bounded(path, MAX_SETTINGS_BYTES)?
            .ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::NotFound, "settings file missing")
            })
            .with_context(|| format!("reading {}", path.display()))?;
        String::from_utf8(bytes).with_context(|| format!("reading {}", path.display()))
    })
}

fn write_settings(path: &Path, contents: &[u8]) -> Result<()> {
    as_user(|| {
        let _hold = hold_parent(path)?;
        refuse_reparse_points(path)?;
        butterpollo_session::state::atomic_write(path, contents)
    })
}

fn journal_path(settings: &Path) -> PathBuf {
    settings.with_file_name(".rubylight-lossless.journal.json")
}

fn is_lossless_program(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            butterpollo_win_io::lossless::PROCESSES
                .iter()
                .any(|known| name.eq_ignore_ascii_case(known))
        })
}

fn read_journal(settings: &Path) -> Result<Option<Vec<u8>>> {
    let journal = journal_path(settings);
    as_user(|| {
        let _hold = hold_parent(&journal)?;
        refuse_reparse_points(&journal)?;
        read_bounded(&journal, MAX_JOURNAL_BYTES)
    })
}

fn write_journal(settings: &Path, entry: &SettingsJournal) -> Result<()> {
    let journal = journal_path(settings);
    let bytes = serde_json::to_vec(entry)?;
    as_user(|| {
        let _hold = hold_parent(&journal)?;
        refuse_reparse_points(&journal)?;
        butterpollo_session::state::atomic_write(&journal, &bytes)
    })
}

fn remove_journal(settings: &Path) -> Result<()> {
    let journal = journal_path(settings);
    as_user(|| {
        let _hold = hold_parent(&journal)?;
        refuse_reparse_points(&journal)?;
        match std::fs::remove_file(&journal) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).with_context(|| format!("removing {}", journal.display())),
        }
    })
}

fn restore_settings_file(settings: &Path) -> Result<()> {
    let text = read_settings(settings)?;
    if let Some(restored) = without_profile(&text)? {
        write_settings(settings, restored.as_bytes())?;
    }
    Ok(())
}

fn cleanup_applied(applied: &Applied) -> Result<()> {
    cleanup_applied_with(applied, &JOURNAL_LOCK, close_lossless)
}

fn cleanup_applied_with(
    applied: &Applied,
    journal_lock: &Mutex<usize>,
    close: impl FnOnce(&Path, u32),
) -> Result<()> {
    let mut active = journal_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *active = active.saturating_sub(1);
    close(&applied.program, applied.session);
    restore_settings_file(&applied.settings)?;
    remove_journal(&applied.settings)
}

fn recover_from_journal(settings: &Path) -> Result<()> {
    let current_session = butterpollo_win_io::process::current_session().ok();
    recover_from_journal_with(settings, current_session, close_lossless)
}

fn recover_from_journal_with(
    settings: &Path,
    current_session: Option<u32>,
    close: impl FnOnce(&Path, u32),
) -> Result<()> {
    recover_from_journal_with_lock(settings, current_session, close, &JOURNAL_LOCK)
}

fn recover_from_journal_with_lock(
    settings: &Path,
    current_session: Option<u32>,
    close: impl FnOnce(&Path, u32),
    journal_lock: &Mutex<usize>,
) -> Result<()> {
    let active = journal_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if *active > 0 {
        return Ok(());
    }
    let Some(bytes) = read_journal(settings)? else {
        return Ok(());
    };
    if let Ok(entry) = serde_json::from_slice::<SettingsJournal>(&bytes)
        && is_lossless_program(&entry.program)
        && current_session.is_some_and(|session| entry.session == session)
    {
        close(&entry.program, entry.session);
    }
    restore_settings_file(settings)?;
    remove_journal(settings)
}

fn recover_on_startup_once() -> bool {
    let Some(settings) = butterpollo_win_io::lossless::settings_path() else {
        return false;
    };
    if let Err(error) = recover_from_journal(&settings) {
        tracing::warn!(
            error = %format!("{error:#}"),
            "could not recover orphaned Lossless Scaling profile on startup"
        );
    }
    true
}

/// Removes an orphaned `Settings.xml` profile recorded by a crashed Lossless Scaling session.
pub fn recover_on_startup() {
    let _ = recover_on_startup_once();
}

/// Runs startup orphaned-profile recovery, waiting for an interactive user
/// sign-in when the host boots as SYSTEM at the login screen.
pub async fn recover_on_startup_task(h: crate::state::Shared) {
    loop {
        if h.stop.load(Ordering::Acquire) {
            return;
        }
        let done = tokio::task::spawn_blocking(recover_on_startup_once)
            .await
            .unwrap_or(true);
        if done || !butterpollo_win_io::process::is_system() {
            return;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

fn apply_settings_and_journal(
    options: &Options,
    program: &Path,
    settings: &Path,
    session: u32,
    filter_text: &str,
    applied: &Mutex<Option<Applied>>,
) -> Result<String> {
    apply_settings_and_journal_with(
        options,
        program,
        settings,
        session,
        filter_text,
        applied,
        write_settings,
    )
}

fn apply_settings_and_journal_with(
    options: &Options,
    program: &Path,
    settings: &Path,
    session: u32,
    filter_text: &str,
    applied: &Mutex<Option<Applied>>,
    write_fn: impl FnOnce(&Path, &[u8]) -> Result<()>,
) -> Result<String> {
    apply_settings_and_journal_with_lock(
        options,
        program,
        settings,
        session,
        filter_text,
        applied,
        write_fn,
        &JOURNAL_LOCK,
    )
}

#[allow(clippy::too_many_arguments)]
fn apply_settings_and_journal_with_lock(
    options: &Options,
    program: &Path,
    settings: &Path,
    session: u32,
    filter_text: &str,
    applied: &Mutex<Option<Applied>>,
    write_fn: impl FnOnce(&Path, &[u8]) -> Result<()>,
    journal_lock: &Mutex<usize>,
) -> Result<String> {
    let mut active = journal_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let text = read_settings(settings)?;
    let updated = with_profile(&text, &options.profile, filter_text)?;
    let had_applied = applied
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_some();
    write_journal(
        settings,
        &SettingsJournal {
            program: program.to_owned(),
            session,
        },
    )
    .context("could not persist Lossless Scaling crash journal")?;
    if let Err(error) = write_fn(settings, updated.as_bytes()) {
        if !had_applied {
            let _ = remove_journal(settings);
        }
        return Err(error);
    }
    *applied
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Applied {
        settings: settings.to_owned(),
        program: program.to_owned(),
        session,
    });
    if !had_applied {
        *active += 1;
    }
    Ok(updated)
}

fn apply_game(
    options: &Options,
    program: &Path,
    settings: &Path,
    game: &Sample,
    folder: Option<&str>,
    stop: &AtomicBool,
    applied: &Mutex<Option<Applied>>,
) -> Result<()> {
    let session = butterpollo_win_io::process::current_session()?;
    close_lossless(program, session);
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let filter_text = filter(
        folder
            .map(Path::new)
            .or_else(|| Path::new(&game.path).parent()),
        std::slice::from_ref(&game.process.name),
    );
    let updated =
        apply_settings_and_journal(options, program, settings, session, &filter_text, applied)?;
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    butterpollo_win_io::process::Process::spawn_detached(
        program,
        &[],
        butterpollo_win_io::process::Target::User { elevated: false },
    )?;
    let started = Instant::now();
    let lossless = loop {
        if let Some(pid) = lossless_processes(program, session).keys().next().copied()
            && !butterpollo_win_io::lossless::windows_of(pid).is_empty()
        {
            break Some(pid);
        }
        if started.elapsed() > Duration::from_secs(10) || !wait(stop, Duration::from_millis(200)) {
            break None;
        }
    };
    if options.legacy_auto_detect || stop.load(Ordering::Acquire) {
        // Lossless Scaling scales the game by itself (AutoScale).
        return Ok(());
    }
    if let Some(pid) = lossless {
        butterpollo_win_io::lossless::minimize(pid);
    }
    let Some((modifiers, key)) = hotkey(&updated) else {
        bail!("Lossless Scaling has no usable hotkey");
    };
    for attempt in 1..=3 {
        let focused = butterpollo_win_io::lossless::focus(game.process.pid);
        if !wait(stop, Duration::from_millis(250)) {
            break;
        }
        let sent = butterpollo_win_io::lossless::press(&modifiers, key);
        tracing::debug!(attempt, focused, sent, "sent the Lossless Scaling hotkey");
        if focused && sent {
            break;
        }
        if !wait(stop, Duration::from_millis(500)) {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
