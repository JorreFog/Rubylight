//! The NVIDIA image enhancements before encoding: RTX HDR (an SDR capture for
//! an HDR stream) and RTX Video enhancement (NVIDIA's video super resolution
//! at the capture's own size). They need the NVIDIA component
//! ([`crate::nvidia_component`]); without it neither is offered and every
//! picture passes through unchanged. The per-app enhancement design follows
//! Foundation Sunshine's (AlkaidLab/foundation-sunshine, GPL-3.0) DLSS NR
//! settings.
use crate::state::{Session, Shared};
use butterpollo_config::config::Config;
use butterpollo_media_policy::nvidia_enhance::Enhancement;
use butterpollo_media_policy::nvidia_enhance::{self, RTX_HDR, RTX_VIDEO, Source};
use butterpollo_win_graphics::capture::{GpuImage, Pixel};
use std::sync::{Arc, atomic::Ordering};

/// The session warning naming an enhancement that was asked for and does
/// not run.
const WARNING: &str = "nvidia_enhancement";
/// Prefix framing the single JSON payload line emitted by `--nvidia-probe` so
/// unrelated stdout noise from DXGI/Vulkan layers or overlays is ignored.
const PROBE_PREFIX: &str = "NVIDIA-PROBE ";

/// Asks the GPU and driver which enhancements they offer, once at startup.
/// NVIDIA's NGX runs in a process of its own (`--nvidia-probe`): a crash or
/// hang inside it costs the enhancements, never the host.
pub(crate) fn probe(h: &Shared) {
    let started = std::time::Instant::now();
    let (offered, errors) = probe_child(&h.directory);
    h.nvidia_enhancements.store(offered, Ordering::Release);
    for (feature, error) in &errors {
        tracing::warn!(feature, error = %error, "NVIDIA image enhancement unavailable");
    }
    tracing::info!(
        rtx_hdr = offered & RTX_HDR != 0,
        rtx_video = offered & RTX_VIDEO != 0,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "NVIDIA image enhancements checked"
    );
    *h.nvidia_enhancement_errors
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = errors;
}

/// The `--nvidia-probe` process: NGX's check, printed as one JSON line. A
/// crash in it leaves a report in `profile`'s crashes folder.
pub fn probe_main(profile: &std::path::Path) -> i32 {
    // Without crash reports the check still runs; its exit code tells a crash.
    let _ = butterpollo_win_io::crash::initialize(profile);
    let (offered, errors) = match crate::nvidia_component::component_for(profile) {
        Ok(component) => {
            butterpollo_win_graphics::nvidia_enhance::set_component(Some(component));
            butterpollo_win_graphics::nvidia_enhance::probe()
        }
        Err(error) => (
            0,
            vec![
                ("rtx_hdr", format!("{error:#}")),
                ("rtx_video", format!("{error:#}")),
            ],
        ),
    };
    let errors: serde_json::Map<String, serde_json::Value> = errors
        .into_iter()
        .map(|(feature, error)| (feature.to_owned(), error.into()))
        .collect();
    println!(
        "{PROBE_PREFIX}{}",
        serde_json::json!({"offered": offered, "errors": errors})
    );
    0
}

fn extract_probe_line(lines: impl Iterator<Item = std::io::Result<String>>) -> Option<String> {
    for line in lines.map_while(Result::ok) {
        if let Some(payload) = line.strip_prefix(PROBE_PREFIX) {
            return Some(payload.to_owned());
        }
    }
    None
}

/// Runs NVIDIA's check in its own process, as this host's user.
fn probe_child(profile: &std::path::Path) -> nvidia_enhance::Offer {
    use butterpollo_win_io::os::process::CommandExt;
    use nvidia_enhance::{PROBE_TIMEOUT_SECS, ProbeEnd, probe_failed, read_probe};
    use std::{io::BufRead, process::Stdio, time::Instant};
    let spawned = std::env::current_exe().and_then(|program| {
        std::process::Command::new(program)
            .arg("--nvidia-probe")
            .arg(profile)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .spawn()
    });
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => return probe_failed(format!("NVIDIA's check could not start: {error}")),
    };
    // The answer is one framed line; scan past any DXGI/Vulkan/overlay stdout
    // noise. Read on its own thread: the crash reporter the check starts holds
    // the pipe open after the check exits.
    let (sender, lines) = std::sync::mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            if let Some(payload) = extract_probe_line(std::io::BufReader::new(stdout).lines()) {
                let _ = sender.send(payload);
            }
        });
    }
    let deadline = Instant::now() + std::time::Duration::from_secs(PROBE_TIMEOUT_SECS);
    let ended = loop {
        match child.try_wait() {
            Ok(Some(status)) => break ProbeEnd::Code(status.code().unwrap_or(-1)),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                break ProbeEnd::TimedOut;
            }
            Err(error) => {
                return probe_failed(format!("NVIDIA's check could not be waited for: {error}"));
            }
        }
    };
    let line = lines.recv_timeout(std::time::Duration::from_secs(2)).ok();
    read_probe(line.as_deref(), ended)
}

/// The console's view: the NVIDIA component's state, what the GPU and driver
/// offer with it and why the rest is missing.
pub fn status(h: &Shared) -> serde_json::Value {
    let offered = h.nvidia_enhancements.load(Ordering::Acquire);
    let errors: serde_json::Map<String, serde_json::Value> = h
        .nvidia_enhancement_errors
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .map(|(feature, error)| ((*feature).to_owned(), error.as_str().into()))
        .collect();
    serde_json::json!({
        "component": crate::nvidia_component::summary(h),
        "rtx_hdr": offered & RTX_HDR != 0,
        "rtx_video": offered & RTX_VIDEO != 0,
        "errors": errors,
    })
}

/// What a capture delivers, for the enhancement choice.
pub(crate) fn source(pixel: Pixel) -> Source {
    match pixel {
        Pixel::Bgra8 => Source::Sdr,
        Pixel::RgbaF16 => Source::ScRgb,
        Pixel::Rgba10Pq => Source::Pq10,
    }
}

/// The peak nits RTX HDR will generate for a stream whose first picture is
/// `pixel`, before its enhancer has run: an SDR picture for an HDR stream,
/// with the component and the user's opt-in present.
pub(crate) fn generated_peak(config: &Config, stream_hdr: bool, pixel: Pixel) -> Option<u16> {
    (stream_hdr && pixel == Pixel::Bgra8 && nvidia_enhance::rtx_hdr_runs(config))
        .then(|| nvidia_enhance::peak_nits(config) as u16)
}

/// What a capture on the GPU with PCI vendor `vendor` and name `adapter` can
/// run: the enhancements the NVIDIA card offers (`offered`) on an NVIDIA
/// capture, none on another GPU, which is then described for the warning.
/// The enhancements run on the capture's own device.
fn for_capture<'a>(
    config: &Config,
    offered: u8,
    vendor: u32,
    adapter: &'a str,
) -> (u8, Option<nvidia_enhance::Elsewhere<'a>>) {
    if butterpollo_media_policy::encoder_gpu::is_nvidia(vendor) {
        return (offered, None);
    }
    let gpu = if adapter.is_empty() {
        "a graphics card that is not NVIDIA's"
    } else {
        adapter
    };
    // Desktop Duplication and AMD Direct Capture (and their old spellings)
    // capture on the display's own GPU whatever Graphics card names; so does
    // Automatic when WGC fails and it falls back to Desktop Duplication,
    // which shows as a capture on another GPU than the one Graphics card names.
    let chosen = config.get("adapter_name", "");
    // Compared in place: this runs for every picture.
    let capture = config.get("capture", "auto");
    let display_bound = ["ddx", "dxgi", "amd"]
        .iter()
        .any(|kind| capture.eq_ignore_ascii_case(kind))
        || (!chosen.is_empty() && chosen != adapter);
    (0, Some(nvidia_enhance::Elsewhere { gpu, display_bound }))
}

/// The enhancement choice for the current runtime configuration, parsed once
/// for the revision, capture device and picture format it was read at: every
/// picture re-uses it, and the first picture after a change parses again.
/// The warning is part of it, so its text is built once per change and not
/// rebuilt for the comparison on every picture.
#[derive(Clone, Debug)]
struct Parsed {
    revision: u64,
    device: usize,
    pixel: Pixel,
    stream_hdr: bool,
    /// The capture runs on an NVIDIA card.
    nvidia: bool,
    wanted: Enhancement,
    warning: Option<String>,
    /// RTX HDR's NGX values, compared against the filter's on every picture.
    parameters: [u32; 4],
    /// RTX Video's quality level, cached once per revision so `convert` and
    /// repeat-cache invalidation avoid reparsing config strings every frame.
    quality: Option<u32>,
    /// RTX Video's processing scale (50..=100 in 5% steps), cached per revision.
    scale: u32,
    /// The encoder's SDR white and linear scale while RTX HDR converts.
    luminance: (f32, f32),
}

impl Parsed {
    /// Whether this choice answers for the picture `revision`, `device`,
    /// `pixel` and active HDR state describe.
    fn matches(&self, revision: u64, device: usize, pixel: Pixel, stream_hdr: bool) -> bool {
        self.revision == revision
            && self.device == device
            && self.pixel == pixel
            && self.stream_hdr == stream_hdr
    }
}

/// What runs for a picture, with the warning when what the stream asked for
/// cannot, from the configuration the run loop holds for it.
fn parse(
    revision: u64,
    device: usize,
    vendor: u32,
    adapter: &str,
    pixel: Pixel,
    stream_hdr: bool,
    config: &Config,
) -> Parsed {
    let source = source(pixel);
    let offered = nvidia_enhance::offered(config);
    let (runs, elsewhere) = for_capture(config, offered, vendor, adapter);
    Parsed {
        revision,
        device,
        pixel,
        stream_hdr,
        nvidia: butterpollo_media_policy::encoder_gpu::is_nvidia(vendor),
        wanted: nvidia_enhance::select(config, runs, stream_hdr, source),
        warning: nvidia_enhance::unavailable(config, offered, stream_hdr, source, elsewhere),
        parameters: nvidia_enhance::rtx_parameters(config),
        quality: nvidia_enhance::rtx_video_quality(config),
        scale: nvidia_enhance::rtx_video_scale(config),
        luminance: nvidia_enhance::rtx_luminance(config),
    }
}

/// Outcome of applying pre-encode enhancement to one captured picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ApplyOutcome {
    /// Active enhancement kind changed (`None` / `RtxVideo` / `RtxHdr`).
    pub(crate) changed: bool,
    /// The encoder must be rebuilt (for example `Bgra8 <-> RgbaF16` format
    /// transition when entering or leaving RTX HDR).
    pub(crate) requires_rebuild: bool,
    /// Filter output changed (enhancement toggled or tuning/scale/strength
    /// updated), so static-desktop repeats must encode the fresh texture.
    pub(crate) refreshed: bool,
}

/// A stream's enhancement: chooses it for each picture, keeps its NGX
/// filter, and reports when the encoder must be rebuilt because the picture
/// it receives changed kind (format, or an unshared filter output instead of
/// the capture's texture).
#[derive(Default)]
pub(crate) struct Enhancer {
    inner: active::Inner,
}

impl Enhancer {
    /// The picture to encode for `image`, and whether the encoder must be
    /// rebuilt for it. The choice and its warning are parsed only when the
    /// runtime configuration's `revision`, the capture device or the
    /// picture's format changed; the run loop raises the revision whenever
    /// it replaces the configuration. A failing enhancement is turned off
    /// for this capture with a session warning, and the original picture is
    /// encoded. A capture on a GPU that is not NVIDIA's (the display's AMD
    /// iGPU beside an NVIDIA card, issue #103) runs neither, and the warning
    /// names that GPU.
    pub(crate) fn apply(
        &mut self,
        s: &Session,
        config: &Config,
        revision: u64,
        image: Arc<GpuImage>,
    ) -> (Arc<GpuImage>, ApplyOutcome) {
        let wanted = self.resolve_choice(s, config, revision, &image);
        self.inner.apply(s, config, wanted, image)
    }

    /// Whether the chosen enhancement differs from the one currently active,
    /// checked without running GPU inference on deferred frames.
    pub(crate) fn will_change(
        &mut self,
        s: &Session,
        config: &Config,
        revision: u64,
        image: &GpuImage,
    ) -> bool {
        self.resolve_choice(s, config, revision, image) != self.inner.selected
    }

    /// Whether the chosen enhancement transition changes pixel format or HDR
    /// metadata (RTX HDR entered or left), requiring an encoder rebuild rather
    /// than a zero-rebuild GPU-fence texture swap.
    pub(crate) fn will_change_format(
        &mut self,
        s: &Session,
        config: &Config,
        revision: u64,
        image: &GpuImage,
    ) -> bool {
        let wanted = self.resolve_choice(s, config, revision, image);
        nvidia_enhance::enhancement_transition_changes_format(self.inner.selected, wanted)
    }

    /// Whether RTX HDR makes the HDR picture of `image`, also when it only starts with it.
    pub(crate) fn makes_hdr(
        &mut self,
        s: &Session,
        config: &Config,
        revision: u64,
        image: &GpuImage,
    ) -> bool {
        self.resolve_choice(s, config, revision, image) == Enhancement::RtxHdr
    }

    /// Whether RTX HDR can make this capture's pictures: only on an NVIDIA card, and not once it
    /// failed on this capture. The stream's display goes to SDR for it only then.
    pub(crate) fn rtx_hdr_usable(&self) -> bool {
        self.inner.failed != Some(Enhancement::RtxHdr)
            && self
                .inner
                .parsed
                .as_ref()
                .is_none_or(|parsed| parsed.nvidia)
    }

    fn resolve_choice(
        &mut self,
        s: &Session,
        config: &Config,
        revision: u64,
        image: &GpuImage,
    ) -> Enhancement {
        let device = image.gpu.key();
        // Check negotiated HDR for non-WebRTC streams so toggling RTX HDR back ON
        // mid-stream after an SDR fallback can re-select RtxHdr and restore HDR.
        let stream_hdr = s.hdr_active()
            || (s.config.hdr
                && s.launch.transport != butterpollo_session::session::Transport::WebRtc);
        if self
            .inner
            .parsed
            .as_ref()
            .is_some_and(|parsed| parsed.revision != revision)
            && !std::mem::take(&mut self.inner.tuned_revision_pending)
        {
            // External runtime_revision bump (e.g., user config change replacing
            // runtime_config with base_config): re-apply driver profile on next tune.
            self.inner.last_tune = None;
            self.inner.profile_due = None;
        }
        if !self
            .inner
            .parsed
            .as_ref()
            .is_some_and(|parsed| parsed.matches(revision, device, image.pixel, stream_hdr))
        {
            let parsed = parse(
                revision,
                device,
                image.gpu.vendor,
                &image.gpu.display.adapter,
                image.pixel,
                stream_hdr,
                config,
            );
            // Told once per change: with the same text the warning is already
            // current, and with none there is nothing to clear.
            match &parsed.warning {
                Some(reason) => s.launch.warnings.set(WARNING, reason),
                None => s.launch.warnings.clear(WARNING),
            }
            self.inner.parsed = Some(parsed);
        }
        let wanted = self
            .inner
            .parsed
            .as_ref()
            .map_or(Enhancement::None, |parsed| parsed.wanted);
        if self.inner.device == device && self.inner.failed == Some(wanted) {
            Enhancement::None
        } else {
            wanted
        }
    }

    /// The encoder's SDR white and linear scale while RTX HDR converts the
    /// picture, as parsed with the choice; `None` leaves the encoder's own
    /// values.
    pub(crate) fn luminance(&self) -> Option<(f32, f32)> {
        (self.inner.selected == Enhancement::RtxHdr)
            .then(|| self.inner.parsed.as_ref().map(|parsed| parsed.luminance))
            .flatten()
    }

    /// The peak of the HDR signal RTX HDR generates, when it runs: the stream
    /// describes that peak, not the SDR panel's.
    pub(crate) fn hdr_peak(&self, config: &Config) -> Option<u16> {
        (self.inner.selected == Enhancement::RtxHdr)
            .then(|| nvidia_enhance::peak_nits(config) as u16)
    }

    /// RTX HDR's values from the NVIDIA driver profile of the game in front,
    /// where the app or device did not choose them (polled every 250 ms
    /// while RTX HDR runs). Returns the stream's new runtime configuration.
    pub(crate) fn tune(&mut self, h: &Shared, image: &GpuImage, base: &Config) -> Option<Config> {
        self.inner.tune(h, image, base)
    }

    /// Drops the filters: the capture is recreated, possibly on a new device.
    pub(crate) fn reset(&mut self) {
        self.inner = active::Inner::default();
    }
}

mod active {
    use super::*;
    use anyhow::Context as _;
    use butterpollo_win_graphics::{
        capture::Display, foreground::Tracker, rtx_profiles::Profiles, rtx_video, truehdr,
    };
    use std::{
        collections::BTreeMap,
        sync::{Weak, mpsc},
        time::{Duration, Instant},
    };

    #[derive(Clone, Default)]
    pub(super) struct TuneSample {
        pub(super) visible: Option<String>,
        pub(super) profile: BTreeMap<String, i64>,
    }

    #[derive(Clone, Default)]
    struct TuneSnapshot {
        seq: u64,
        sample: TuneSample,
    }

    /// Offloads the 250 ms foreground-app + NVAPI driver-profile poll off the
    /// real-time video encode thread, publishing updates via a `watch` channel.
    pub(super) struct TunePoller {
        requests: Option<mpsc::SyncSender<(Shared, Display)>>,
        snapshots: tokio::sync::watch::Receiver<TuneSnapshot>,
        seen_seq: u64,
    }

    impl TunePoller {
        pub(super) fn new() -> Self {
            let mut foreground: Option<Tracker> = None;
            let mut profiles: Option<Profiles> = None;
            Self::with_poll(move |h, display| {
                let app = h.try_current_app()?;
                let (running, owned) = (
                    app.is_some(),
                    app.as_ref()
                        .and_then(|app| app.child.as_ref())
                        .and_then(|child| child.process_ids().ok())
                        .unwrap_or_default(),
                );
                drop(app);
                let visible = running
                    .then(|| {
                        foreground
                            .get_or_insert_with(Tracker::default)
                            .poll(&owned, display)
                    })
                    .flatten();
                let profile = profiles
                    .get_or_insert_with(Profiles::new)
                    .poll(visible.as_deref())
                    .clone();
                Some(TuneSample { visible, profile })
            })
        }

        pub(super) fn with_poll(
            mut poll: impl FnMut(&Shared, &Display) -> Option<TuneSample> + Send + 'static,
        ) -> Self {
            let (requests, receiver) = mpsc::sync_channel::<(Shared, Display)>(1);
            let (tx, snapshots) = tokio::sync::watch::channel(TuneSnapshot::default());
            let started = std::thread::Builder::new()
                .name("rtx-hdr-tune".into())
                .spawn(move || {
                    let mut seq = 0u64;
                    while let Ok((h, display)) = receiver.recv() {
                        if let Some(sample) = poll(&h, &display) {
                            seq = seq.wrapping_add(1).max(1);
                            let _ = tx.send(TuneSnapshot { seq, sample });
                        }
                    }
                })
                .is_ok();
            Self {
                requests: started.then_some(requests),
                snapshots,
                seen_seq: 0,
            }
        }

        pub(super) fn trigger(&self, h: &Shared, display: &Display) {
            if let Some(requests) = &self.requests {
                let _ = requests.try_send((h.clone(), display.clone()));
            }
        }

        pub(super) fn latest(&mut self, force: bool) -> Option<TuneSample> {
            let changed = self.snapshots.has_changed().unwrap_or(false);
            if !changed && !force {
                return None;
            }
            let snapshot = self.snapshots.borrow_and_update().clone();
            if snapshot.seq == 0 || (!force && snapshot.seq == self.seen_seq) {
                return None;
            }
            self.seen_seq = snapshot.seq;
            Some(snapshot.sample)
        }
    }

    pub(super) fn can_reuse_cached(
        same_source: bool,
        cached_origin: u64,
        image_origin: u64,
        desktop_updated: bool,
    ) -> bool {
        same_source || (!desktop_updated && cached_origin != 0 && cached_origin == image_origin)
    }

    fn reuse_cached_enhanced(
        enhanced: &Arc<GpuImage>,
        image: &Arc<GpuImage>,
        wanted: Enhancement,
        same_source: bool,
    ) -> Arc<GpuImage> {
        if same_source && image.desktop_updated {
            return enhanced.clone();
        }
        // A static-desktop cursor-only update shares the enhanced desktop
        // texture without re-running NGX inference, while refreshing timestamps,
        // focus, cursor state, and `desktop_updated`.
        let mut reused = (**enhanced).clone();
        reused.inherit(image);
        if wanted == Enhancement::RtxHdr {
            reused.clear_cursor_sdr_white();
        }
        Arc::new(reused)
    }

    #[derive(Default)]
    pub(super) struct Inner {
        pub(super) selected: Enhancement,
        rtx_hdr: Option<truehdr::Filter>,
        rtx_video: Option<rtx_video::Filter>,
        /// An enhancement that failed on this capture: not retried each frame.
        pub(super) failed: Option<Enhancement>,
        /// The capture device the filters were made on.
        pub(super) device: usize,
        /// The choice and warning parsed for the runtime configuration's
        /// revision, this device and the picture's format: re-parsed only
        /// when one of them changed.
        pub(super) parsed: Option<super::Parsed>,
        /// The last source picture, the content identity it carried, and its
        /// enhanced copy: a repeated picture is encoded again without a second
        /// conversion, and the stream's freshness check sees the same picture.
        /// A constant-rate repeat names its content (`GpuImage::origin`), so
        /// the copy made for the fresh picture serves its repeats.
        last: Option<(Weak<GpuImage>, u64, Arc<GpuImage>)>,
        pub(super) poller: Option<TunePoller>,
        pub(super) profile_due: Option<Instant>,
        /// Last foreground app + NVIDIA driver profile applied by [`Self::tune`]:
        /// unchanged polls return `None` with no `Config` clone or revision bump.
        pub(super) last_tune: Option<(Option<String>, BTreeMap<String, i64>)>,
        /// Set when [`Self::tune`] returned `Some(Config)` so the resulting
        /// `runtime_revision` bump is recognized as self-inflicted.
        pub(super) tuned_revision_pending: bool,
    }

    impl Inner {
        pub(super) fn apply(
            &mut self,
            s: &Session,
            config: &Config,
            wanted: Enhancement,
            image: Arc<GpuImage>,
        ) -> (Arc<GpuImage>, ApplyOutcome) {
            let device = image.gpu.key();
            if device != self.device {
                *self = Self {
                    selected: self.selected,
                    poller: self.poller.take(),
                    parsed: self.parsed.clone(),
                    device,
                    ..Self::default()
                };
            }
            let wanted = if self.failed == Some(wanted) {
                Enhancement::None
            } else {
                wanted
            };
            let previous = self.selected;
            let changed = wanted != previous;
            let mut requires_rebuild =
                nvidia_enhance::enhancement_transition_changes_format(previous, wanted);
            let mut refreshed = changed;
            if changed {
                let source = nvidia_enhance::enhancement_source(config, wanted);
                if requires_rebuild {
                    tracing::info!(
                        client = %s.launch.client.name,
                        from = ?previous,
                        to = ?wanted,
                        source,
                        "image enhancement changed; rebuilding the encoder"
                    );
                } else {
                    tracing::info!(
                        client = %s.launch.client.name,
                        from = ?previous,
                        to = ?wanted,
                        source,
                        "image enhancement changed; swapping surface via GPU fence"
                    );
                }
                self.selected = wanted;
                self.last = None;
                if wanted != Enhancement::RtxHdr {
                    self.rtx_hdr = None;
                }
                if wanted != Enhancement::RtxVideo {
                    self.rtx_video = None;
                }
            }
            if wanted == Enhancement::None {
                return (
                    image,
                    ApplyOutcome {
                        changed,
                        requires_rebuild,
                        refreshed,
                    },
                );
            }
            // RTX HDR's contrast, saturation, middle gray or peak changed while a still picture
            // repeats: the cached copy was made with the old values, so it is made again rather
            // than shown until the next picture is captured. The values were parsed with the
            // choice, whose revision covers every settings change.
            if wanted == Enhancement::RtxHdr
                && self.parsed.as_ref().is_some_and(|parsed| {
                    self.rtx_hdr
                        .as_ref()
                        .is_some_and(|filter| filter.parameters() != parsed.parameters)
                })
            {
                self.last = None;
                refreshed = true;
            }
            if wanted == Enhancement::RtxVideo
                && self.parsed.as_ref().is_some_and(|parsed| {
                    self.rtx_video.as_ref().is_some_and(|filter| {
                        Some(filter.quality()) != parsed.quality
                            || filter.scale_percent() != parsed.scale
                    })
                })
            {
                self.last = None;
                refreshed = true;
            }
            if let Some((source, origin, enhanced)) = &self.last {
                let same_source = std::ptr::eq(source.as_ptr(), Arc::as_ptr(&image));
                if can_reuse_cached(same_source, *origin, image.origin, image.desktop_updated) {
                    return (
                        reuse_cached_enhanced(enhanced, &image, wanted, same_source),
                        ApplyOutcome {
                            changed,
                            requires_rebuild,
                            refreshed,
                        },
                    );
                }
            }
            match self.convert(config, wanted, &image) {
                Ok(enhanced) => {
                    if enhanced.pixel != image.pixel {
                        requires_rebuild |= changed;
                    }
                    let enhanced = Arc::new(enhanced);
                    self.last = Some((Arc::downgrade(&image), image.origin, enhanced.clone()));
                    (
                        enhanced,
                        ApplyOutcome {
                            changed,
                            requires_rebuild,
                            refreshed,
                        },
                    )
                }
                Err(error) => {
                    let name = match wanted {
                        Enhancement::RtxHdr => "RTX HDR",
                        _ => "RTX Video enhancement",
                    };
                    tracing::warn!(client = %s.launch.client.name, error = %format!("{error:#}"), "{name} failed; streaming the picture without it");
                    s.launch.warnings.set(
                        "nvidia_enhancement_failed",
                        format!("{name} failed ({error:#}) and is off until the capture restarts; the stream continues without it. Update the NVIDIA driver, or turn {name} off for this app."),
                    );
                    self.failed = Some(wanted);
                    self.selected = Enhancement::None;
                    self.rtx_hdr = None;
                    self.rtx_video = None;
                    self.last = None;
                    let fallback_rebuild = nvidia_enhance::enhancement_transition_changes_format(
                        previous,
                        Enhancement::None,
                    ) || wanted == Enhancement::RtxHdr;
                    (
                        image,
                        ApplyOutcome {
                            changed: previous != Enhancement::None,
                            requires_rebuild: fallback_rebuild,
                            refreshed: true,
                        },
                    )
                }
            }
        }

        fn convert(
            &mut self,
            config: &Config,
            wanted: Enhancement,
            image: &GpuImage,
        ) -> anyhow::Result<GpuImage> {
            match wanted {
                Enhancement::RtxHdr => {
                    let parameters = self
                        .parsed
                        .as_ref()
                        .map_or_else(|| nvidia_enhance::rtx_parameters(config), |p| p.parameters);
                    let filter = match &mut self.rtx_hdr {
                        Some(filter) => filter,
                        none => none.insert(truehdr::Filter::new_gpu(image, parameters)?),
                    };
                    filter.set_parameters(parameters);
                    filter.apply_gpu(image)
                }
                Enhancement::RtxVideo => {
                    let quality = self
                        .parsed
                        .as_ref()
                        .map_or_else(|| nvidia_enhance::rtx_video_quality(config), |p| p.quality)
                        .context("RTX Video enhancement has no strength")?;
                    let scale = self
                        .parsed
                        .as_ref()
                        .map_or_else(|| nvidia_enhance::rtx_video_scale(config), |p| p.scale);
                    let filter = match &mut self.rtx_video {
                        Some(filter) => filter,
                        none => none.insert(rtx_video::Filter::new_gpu_with_scale(
                            image, quality, scale,
                        )?),
                    };
                    filter.set_quality(quality);
                    filter.set_scale_percent(scale);
                    filter.apply_gpu(image)
                }
                Enhancement::None => anyhow::bail!("no enhancement"),
            }
        }

        pub(super) fn tune(
            &mut self,
            h: &Shared,
            image: &GpuImage,
            base: &Config,
        ) -> Option<Config> {
            self.tune_display(h, &image.gpu.display, base)
        }

        pub(super) fn tune_display(
            &mut self,
            h: &Shared,
            display: &Display,
            base: &Config,
        ) -> Option<Config> {
            if self.selected != Enhancement::RtxHdr {
                self.profile_due = None;
                self.last_tune = None;
                self.poller = None;
                return None;
            }
            let now = Instant::now();
            let poller = self.poller.get_or_insert_with(TunePoller::new);
            if self.profile_due.is_none_or(|due| now >= due) {
                self.profile_due = Some(now + Duration::from_millis(250));
                poller.trigger(h, display);
            }
            let sample = poller.latest(self.last_tune.is_none())?;
            resolve_tune(
                &mut self.last_tune,
                &mut self.tuned_revision_pending,
                sample.visible,
                &sample.profile,
                base,
            )
        }
    }

    pub(super) fn resolve_tune(
        last_tune: &mut Option<(Option<String>, std::collections::BTreeMap<String, i64>)>,
        tuned_revision_pending: &mut bool,
        visible: Option<String>,
        profile: &std::collections::BTreeMap<String, i64>,
        base: &Config,
    ) -> Option<Config> {
        if let Some((last_app, last_profile)) = last_tune.as_ref()
            && *last_app == visible
            && last_profile == profile
        {
            return None;
        }
        let foreground_matches = visible.is_some();
        *last_tune = Some((visible, profile.clone()));
        *tuned_revision_pending = true;
        Some(nvidia_enhance::resolve(base, foreground_matches, profile))
    }
}

#[cfg(test)]
mod tests;
