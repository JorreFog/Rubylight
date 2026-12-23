//! Stream sessions: launches, live sessions and their statistics, and the
//! user-facing warnings a session raises.
use butterpollo_media_policy::rtsp::Negotiated;
use serde::Serialize;
use std::{
    net::{IpAddr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

mod congestion;
pub mod dvr_tap;
mod fec;
mod frame_warp;
mod hdr;
mod launch;
mod link;
mod pacing;
mod registry;
mod stats;
mod warnings;
pub use frame_warp::{FrameWarpState, Outgoing as FrameWarpOutgoing, Params as FrameWarpParams};
pub use launch::{
    AudioPreparation, CLAIM_LIMIT, GUEST_ROOM_OPTION, GUEST_ROOM_OUTPUT_OPTION, LAUNCH_WAIT,
    Launch, Preparation, RTSP_LEASE, Seat, Transport,
};
pub use link::LINK_WARNING;
pub use registry::Sessions;
pub use stats::Stats;
pub use warnings::{EVENT_PERIOD, Warning, Warnings};

#[derive(Clone, Copy, Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Stream,
    RemoteMonitor,
    InputOnly,
}

impl From<Role> for butterpollo_input_policy::controller_audio::AudioRole {
    fn from(role: Role) -> Self {
        match role {
            Role::Stream => Self::Stream,
            Role::RemoteMonitor => Self::RemoteMonitor,
            Role::InputOnly => Self::InputOnly,
        }
    }
}

/// The longest failure text a client is sent, in bytes.
pub const FAILURE_TEXT_MAX: usize = 1024;

/// `reason` as a client can be sent it in `/serverinfo` XML: control
/// characters (from driver or FFI strings) other than tab and line breaks
/// dropped, at most [`FAILURE_TEXT_MAX`] bytes, cut at a character boundary.
pub fn failure_text(reason: &str) -> String {
    let mut text = String::new();
    for c in reason
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\t' | '\r' | '\n'))
    {
        if text.len() + c.len_utf8() > FAILURE_TEXT_MAX {
            break;
        }
        text.push(c);
    }
    text
}

/// An error that ended the stream because the encoder failed: as the error itself
/// or as context on the cause, it reads as its message, and
/// [`Session::fail_with`] sends the client the encoder's termination code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderFailure(pub &'static str);

impl std::fmt::Display for EncoderFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for EncoderFailure {}

#[cfg(test)]
mod tests;
/// The encoder's share of a video `budget` that also carries `fec` percent
/// parity: budget × 100 / (100 + fec), at least 1 Kbps of a non-zero budget.
/// Points a statistical FEC share must fall before the encoder's split
/// follows it between fences.
const FEC_SPLIT_HYSTERESIS: u32 = 5;
/// The host's FEC share inside the bitrate a stream launched with: what
/// `stream_policy::apply` took off the bitrate the client's user set.
fn launch_fec_share(stream: &Negotiated) -> u32 {
    if stream.configured_bitrate_kbps == 0 || stream.codec == 3 {
        0
    } else {
        u32::from(stream.launch_fec.min(80))
    }
}
fn fec_split_kbps(budget: u32, fec: u32) -> u32 {
    if budget == 0 {
        return 0;
    }
    (u64::from(budget) * 100 / (100 + u64::from(fec))).max(1) as u32
}
/// The stream's output display name alongside a monotonic revision counter so
/// 1000 Hz control-loop input passes can skip `RwLock::read` while the display
/// is unchanged. Every write through [`Self::write`] automatically bumps
/// `revision` after releasing the write guard when the string is mutably accessed.
pub struct OutputSlot {
    value: std::sync::RwLock<String>,
    revision: AtomicU64,
}

impl OutputSlot {
    fn new() -> Self {
        Self {
            value: std::sync::RwLock::new(String::new()),
            // Starts above a new peer's zero so its first pass reads the output.
            revision: AtomicU64::new(1),
        }
    }

    pub fn read(&self) -> std::sync::LockResult<std::sync::RwLockReadGuard<'_, String>> {
        self.value.read()
    }

    pub fn write(&self) -> std::sync::LockResult<OutputWriteGuard<'_>> {
        match self.value.write() {
            Ok(guard) => Ok(OutputWriteGuard {
                guard: Some(guard),
                revision: &self.revision,
                dirty: false,
            }),
            Err(poisoned) => Err(std::sync::PoisonError::new(OutputWriteGuard {
                guard: Some(poisoned.into_inner()),
                revision: &self.revision,
                dirty: false,
            })),
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }
}

/// Write guard for [`OutputSlot`] that bumps the revision counter after
/// releasing the inner write lock whenever the display name was mutably accessed.
pub struct OutputWriteGuard<'a> {
    guard: Option<std::sync::RwLockWriteGuard<'a, String>>,
    revision: &'a AtomicU64,
    dirty: bool,
}

impl std::ops::Deref for OutputWriteGuard<'_> {
    type Target = String;

    fn deref(&self) -> &Self::Target {
        self.guard.as_deref().expect("output guard live")
    }
}

impl std::ops::DerefMut for OutputWriteGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.dirty = true;
        self.guard.as_deref_mut().expect("output guard live")
    }
}

impl Drop for OutputWriteGuard<'_> {
    fn drop(&mut self) {
        drop(self.guard.take());
        if self.dirty {
            self.revision.fetch_add(1, Ordering::Release);
        }
    }
}

pub struct Session<P = (), A = ()> {
    pub encoder: std::sync::RwLock<String>,
    pub capture_warnings: std::sync::RwLock<Arc<Warnings>>,
    pub launch: Launch<P, A>,
    pub config: Negotiated,
    pub stop: AtomicBool,
    /// Reopening a window must never reset the encrypted game packet counter.
    pub(crate) game_video_claimed: AtomicBool,
    /// Set before `stop` when the stream ends on an error, so the client is
    /// told it failed rather than that the host closed it.
    pub failed: AtomicBool,
    /// Set with `failed` when the error was the encoder's ([`EncoderFailure`]).
    pub encoder_failed: AtomicBool,
    /// The host's words for the failure, from the first `fail`: what the
    /// client reads as `RustHostLastFailure`.
    failure: std::sync::Mutex<Option<String>>,
    /// Set by the stream worker once the capture's first frame passed the checks a WebRTC HDR
    /// stream needs (the display is in HDR). The transport holds back its "streaming" status
    /// until then, so a refused stream is never announced first.
    pub source_checked: AtomicBool,
    pub idr: AtomicBool,
    pub invalidation: std::sync::Mutex<Option<(u64, u64)>>,
    /// Lock-free mirror of `invalidation.is_some()`, set under the mutex when
    /// pushed and cleared under the mutex when drained.
    pub invalidation_pending: AtomicBool,
    /// The client's long-term reference confirmations (0x0350) and recent loss; the encode
    /// thread takes them when it plans a repair ([`butterpollo_media_policy::ltr::AckedRefs`]).
    pub ltr_acks: std::sync::Mutex<butterpollo_media_policy::ltr::AckedRefs>,
    pub recovery_wake: std::sync::Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    pub bitrate: AtomicU32,
    /// Set once a client takes bitrate ownership (`take_client_bitrate_if`); host bitrate
    /// controllers (including WebRTC BWE) stand back for the rest of the stream.
    client_bitrate_owned: AtomicBool,
    /// Lowers the encoder bitrate when the link cannot carry the stream; see
    /// [`butterpollo_media_policy::link_rate`]. Off for a client that sets the bitrate.
    pub link_rate: std::sync::Mutex<butterpollo_media_policy::link_control::LinkControl>,
    /// What the video sender sent, for `link_rate`; one store per frame.
    pub link_sent: butterpollo_media_policy::link_control::SentLog,
    /// Packet-level congestion control from the client's arrival feedback (0x5547); see
    /// [`butterpollo_media_policy::congestion`]. Take after `link_rate`.
    pub congestion: std::sync::Mutex<butterpollo_media_policy::congestion::Control>,
    /// What the video sender sent, by packet id, for `congestion`: one store per packet, and
    /// only once the client's first report came.
    pub transport_sent: butterpollo_media_policy::congestion::SendLedger,
    /// The pace `congestion` set, bps; 0 for none.
    congestion_pacing_bps: AtomicU64,
    /// The route policy paced the last frame faster than the Wi-Fi rate, so
    /// a latch that slows it may be the whole fix (see `LinkRate::on_latch`).
    pace_was_fast: AtomicBool,
    /// Last fast rate before a provisional latch, or the actual adaptive rate
    /// on a remembered route. Zero until sent and after a roam.
    last_pace_bps: AtomicU64,
    pub automatic_pacing:
        std::sync::Mutex<butterpollo_media_policy::adaptive_pacing::AdaptivePacing>,
    /// Whether `automatic_pacing` is enabled, set with it at stream start or on loss handoff.
    automatic_pacing_on: AtomicBool,
    /// When this PC's adapter last refused part of a picture: recovery pictures go easy on it.
    pub send_refusal: butterpollo_media_policy::network_pacing::SendRefusal,
    /// Whether the active `automatic_pacing` controller has produced at least one rate.
    automatic_pacing_seeded: AtomicBool,
    /// Whether sustained client-reported loss on a wired stream hands pacing over
    /// to `automatic_pacing`.
    adaptive_pacing_on_loss: AtomicBool,
    /// Monotonic epoch bumped in `new_network_path` so pre-roam loss callbacks
    /// cannot install stale post-loss pacing or warnings onto the replacement path.
    path_epoch: AtomicU64,
    /// Slower pacing once the client's link has dropped a keyframe.
    pub keyframe_loss: std::sync::Mutex<butterpollo_media_policy::keyframe_loss::KeyframeLoss>,
    /// FEC percentage for the next video frame; the video sender reads it per frame.
    pub fec_percent: AtomicU32,
    /// Configured/capped FEC percentage kept as the floor for recovery frames.
    fec_ceiling: AtomicU32,
    /// Statistical FEC from the client's 0x5539 reports, for a client that
    /// launched with `rlFecPercentage=auto`.
    pub client_fec:
        std::sync::Mutex<Option<butterpollo_media_policy::statistical_fec::StatisticalFec>>,
    /// Dedicated mirror of `client_fec` for whole-payload sizing so searches never block `client_fec`.
    whole_payload_fec:
        std::sync::Mutex<Option<butterpollo_media_policy::statistical_fec::StatisticalFec>>,
    /// Serializes feedback with FEC reconfiguration and the path boundary.
    fec_report_sync: std::sync::Mutex<fec::FeedbackPath>,
    /// Whether `client_fec` is set: frames skip its lock otherwise.
    client_fec_on: AtomicBool,
    /// Host-driven loss-adaptive video FEC for stock Moonlight clients (`FecChoice::Host`
    /// with `ML_FF_FEC_STATUS`), boosting parity under sustained burst loss within the wire budget.
    pub host_fec:
        std::sync::Mutex<Option<butterpollo_media_policy::statistical_fec::HostAdaptiveFec>>,
    /// Whether `host_fec` is active: fast-path lock skip when off.
    host_fec_on: AtomicBool,
    /// True when the peer is on an unmeasured remote/WAN path without a client link hint.
    remote_unknown_link: AtomicBool,
    /// Bumped whenever `client_fec` changes so whole-payload sizing caches outside the lock.
    fec_revision: AtomicU64,
    last_fec_report_at: std::sync::Mutex<Option<Instant>>,
    whole_payload_cache: std::sync::Mutex<Option<fec::WholePayloadCache>>,
    /// Whether the encoder's bitrate leaves room for the client-chosen FEC
    /// share in `fec_split`, latched at the last fence; see [`Self::encoder_bitrate`].
    fec_split_on: AtomicBool,
    fec_split: AtomicU32,
    /// The host's FEC share that is inside `bitrate`, which the split puts
    /// back before it takes the client's: the launch's
    /// ([`launch_fec_share`]) from the start and after a bitrate in the
    /// launch's unit, 0 after one that is the encoder's own. Written with
    /// `bitrate` and read with it ([`Self::encoder_bitrate`]).
    fec_split_launch: AtomicU32,
    /// The bitrate from before a cut by the link-rate or congestion
    /// controller, 0 while none is in force. They size a cut as the encoder's
    /// own rate, the FEC share in use counted as parity
    /// (`WireBudget::encoder_kbps`): the share comes off this bitrate, not off
    /// the cut.
    fec_split_full: AtomicU32,
    /// Capture timing locked to the client's display, from its 0x5530 reports.
    pub phase_sync: std::sync::Mutex<butterpollo_media_policy::phase_sync::PhaseSync>,
    /// Measures the client's display refresh from the same reports. Linux only.
    pub client_refresh: butterpollo_media_policy::client_refresh::ClientRefresh,
    /// Steers the game's frame limit to the client's latch. Linux only.
    pub limit_phase: std::sync::Mutex<butterpollo_media_policy::limit_phase::LimitPhase>,
    /// The stream's current mode and the client's 0x5532 requests to change it.
    pub reconfigure: std::sync::Mutex<butterpollo_media_policy::reconfigure::Reconfiguration>,
    /// Packed lock-free mirror of `reconfigure.applied()` (`(w<<48)|(h<<32)|fps_millihz`;
    /// `0` if width/height exceed `u16::MAX`, in which case `stream_mode()` falls back to the lock).
    applied_mode: AtomicU64,
    /// Pre-derived 32-byte ChaCha20-Poly1305 session key (`None` for AES-128-GCM) so
    /// per-frame packetization never re-runs HKDF-SHA256.
    chacha20_key: Option<[u8; 32]>,
    /// Bitrate and rate changes for a client that launched with `rlRateChange=1` (0x553C):
    /// their switches and answers, sent by the control loop. Take after `reconfigure`.
    pub rate_changes: butterpollo_media_policy::rate_change::RateChanges,
    pub stats: Stats,
    /// The stream doctor's session-only remedies (`native::doctor`), which end with the stream.
    pub doctor: std::sync::Mutex<crate::native::doctor::Trials>,
    pub started: Instant,
    pub output: OutputSlot,
    /// Live monitor-switch scope shared by streams on the same virtual display or
    /// owner/guest group; written during video setup so monitor switches update
    /// every follower's output and client cursor.
    pub switch_scope: std::sync::RwLock<Option<String>>,
    /// Whether this stream owns monitor-switching authority for its display target
    /// (`false` until display setup registers an owned target, and `false` for
    /// guests, joined non-owner streams, and game-window captures), keeping keyboard
    /// shortcut interception aligned with target registration.
    pub monitor_switch_eligible: AtomicBool,
    /// Ownership generation issued by `Ready::bind_monitor_override` when this session
    /// acquired monitor-switching authority (`0` when unregistered or torn down), so
    /// an in-flight switch cannot cross a disconnect/resume boundary on a retained display.
    pub monitor_switch_generation: AtomicU64,
    /// Whether the stream is currently sending HDR; starts at `config.hdr`,
    /// drops to `false` if a GameStream display leaves HDR, and returns to
    /// `true` once display HDR becomes active again so the encoder, `0x010e`
    /// HDR control packet, and status JSON stay consistent.
    pub hdr_active: AtomicBool,
    /// The display's HDR metadata, once the encoder has it. Clients are told
    /// the HDR state only then, so they hear it once with the real values.
    pub hdr_metadata: std::sync::RwLock<Option<butterpollo_media_policy::hdr::Metadata>>,
    /// Bumped after every `hdr_metadata` write, with release: the control
    /// loop reads it to skip the lock while the metadata stands. Starts above
    /// a new peer's zero, so its first pass reads the metadata.
    pub hdr_revision: AtomicU64,
    /// Source HDR metadata and diagnostic client display luminance (0x5531).
    pub hdr_source: std::sync::Mutex<butterpollo_media_policy::display_caps::HdrSource>,
    /// Per-picture present-to-sent reports for a client that asked (0x5536).
    pub host_timings: butterpollo_media_policy::host_timing::HostTimings,
    /// Tells a client that asked (0x5538) when the host holds the bitrate down for the
    /// network; fed by `tick_link_rate`, sent by the control loop.
    pub link_notices: butterpollo_media_policy::link_notice::LinkNotices,
    /// Pipeline frame rates for a client that asked (0x553D), sent by the control loop.
    pub pipeline_rates: butterpollo_media_policy::pipeline_rates::Reporter,
    /// Keyboard follows focus for a client that asked (0x553B): fed by the focus watcher,
    /// sent by the control loop.
    pub text_input: butterpollo_input_policy::text_input::TextInputs,
    /// The layout id the device's newest keyboard layout report (0x553E) resolved to, on
    /// arrival; None when it named none the host knows, or sent none.
    pub keyboard_layout: std::sync::Mutex<Option<u32>>,
    /// The cursor a client that asked (0x5540) draws itself: noted by the video stream,
    /// which then leaves the pointer out, and sent by the control loop.
    pub client_cursor: butterpollo_input_policy::client_cursor::ClientCursor,
    /// Frame Warp for a client that asked (0x5543): fed by the control thread's input,
    /// the video thread's captures and the packetizer's frame numbers, sent by the control
    /// loop.
    pub frame_warp: FrameWarpState,
    /// Zero of the video stream's RTP clock, set when its sender starts; clock sync
    /// replies (0x5537) are on this clock.
    pub media_epoch: std::sync::RwLock<Option<Instant>>,
    /// The host-side timing record (`BUTTERPOLLO_TIMING_RECORD`), when it is on.
    pub timing_record:
        std::sync::RwLock<Option<Arc<butterpollo_media_policy::timing_record::Sink>>>,
    /// The requested `encoder_focus` ([`butterpollo_media_policy::encoder_focus::Requested::wire`]). The stream
    /// stores the configured value at start; the encoder reads it per frame.
    pub encoder_focus: AtomicU8,
    /// What the encoder runs, written by the encoder thread on change.
    pub encoder_focus_state: std::sync::Mutex<butterpollo_media_policy::encoder_focus::FocusState>,
    /// Where the client is after a roam (`crate::roaming`); see [`Self::roamed`].
    roam: std::sync::Mutex<Roam>,
    /// Roams so far, for senders that keep state about the client's path.
    roams: AtomicU32,
    /// Night mode and headphone surround: the live choice and why either
    /// doesn't apply. Written through `audio_dsp::{state, apply}`.
    pub audio: butterpollo_media_policy::audio_dsp::Controls,
    /// The sent audio's copy for haptics from game audio, filled only while a
    /// controller wants it (`audio_haptics`). Shared so a control peer that
    /// wanted it can stop the copy when it goes.
    pub audio_haptics: Arc<butterpollo_input_policy::audio_haptics::Tap>,
    /// The host-drawn couch menu: open flag, revision and panel, shared by the
    /// control loop, the menu worker, the video loop and the native API.
    pub couch_menu: Arc<butterpollo_input_policy::couch_menu::Shared>,
    /// Stream DVR's copy of the encoded stream; off unless the host armed it for this stream.
    pub dvr: dvr_tap::DvrTap,
    /// Loss-gated audio redundancy controller (for clients announcing `x-rl-audio.redundancy:1`).
    pub audio_redundancy:
        std::sync::Mutex<butterpollo_media_policy::audio_passthrough::AudioRedundancy>,
    /// Atomic mirror of `audio_redundancy.active()` read lock-free on the audio thread.
    pub audio_redundancy_active: AtomicBool,
    /// Last `stats.packets` count accounted for by `audio_redundancy`.
    pub(super) audio_redundancy_sent_packets: AtomicU64,
    /// Opt-in Wi-Fi radio keep-awake gap-fill interval in ms (0 = off, 2..=10 = active),
    /// initialized from RTSP ANNOUNCE and live-toggleable by Stream Doctor.
    wifi_keepawake_ms: AtomicU16,
    /// Wakes the active video/PyroWave transport thread immediately when `wifi_keepawake_ms`
    /// transitions from 0 to active mid-stream.
    keepawake_wake: std::sync::Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// The client's second network path, while one is open (`crate::multilink`).
    second_path: std::sync::RwLock<Option<Arc<dyn crate::multilink::MediaCopy>>>,
    /// Whether `second_path` holds one, so a send without it costs one atomic read.
    second_path_open: AtomicBool,
    /// The encoder's rate is lowered for a moment; see [`Self::set_eased`].
    eased: AtomicBool,
}
/// The client's address after its roams.
struct Roam {
    client: IpAddr,
    at: Option<Instant>,
    /// Destination confirmed by the latest video ping. Cleared on every
    /// roam, including a port change behind the same NAT.
    video_peer: Option<SocketAddr>,
}
fn pack_stream_mode(mode: butterpollo_media_policy::reconfigure::Mode) -> u64 {
    match (u16::try_from(mode.width), u16::try_from(mode.height)) {
        (Ok(w), Ok(h)) if w > 0 && h > 0 => {
            (u64::from(w) << 48) | (u64::from(h) << 32) | u64::from(mode.fps_millihz)
        }
        _ => 0,
    }
}
fn unpack_stream_mode(packed: u64) -> Option<butterpollo_media_policy::reconfigure::Mode> {
    if packed == 0 {
        return None;
    }
    Some(butterpollo_media_policy::reconfigure::Mode {
        width: ((packed >> 48) & 0xffff) as u32,
        height: ((packed >> 32) & 0xffff) as u32,
        fps_millihz: (packed & 0xffff_ffff) as u32,
    })
}
impl<P, A> Session<P, A> {
    pub fn new(launch: Launch<P, A>, config: Negotiated) -> Arc<Self> {
        let launch_peer = launch.peer.to_canonical();
        let bitrate = config.bitrate_kbps;
        let launch_share = launch_fec_share(&config);
        let started = Instant::now();
        let picture = (
            u16::try_from(config.width).unwrap_or(u16::MAX),
            u16::try_from(config.height).unwrap_or(u16::MAX),
        );
        let reconfigure = butterpollo_media_policy::reconfigure::Reconfiguration::of(&config);
        let applied_mode = pack_stream_mode(reconfigure.applied());
        let chacha20_key = config.uses_chacha20().then(|| {
            *butterpollo_crypto::aead_media::derive_chacha20_session_key(&launch.key, launch.key_id)
        });
        let hdr = config.hdr;
        let audio_kbps =
            butterpollo_media_policy::audio_passthrough::negotiated_audio_kbps(&config);
        let audio_redundancy = butterpollo_media_policy::audio_passthrough::AudioRedundancy::new(
            butterpollo_media_policy::audio_passthrough::AudioRedundancyMode::Auto,
            config.audio_redundancy,
            audio_kbps,
            bitrate,
        );
        let audio_redundancy_active = audio_redundancy.active();
        let wifi_keepawake_ms = rubylight_protocol::wifi_keepawake::clamp_interval_ms(u32::from(
            config.wifi_keepawake_ms,
        ));
        Arc::new(Self {
            encoder: Default::default(),
            capture_warnings: Default::default(),
            launch,
            config,
            stop: AtomicBool::new(false),
            game_video_claimed: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            encoder_failed: AtomicBool::new(false),
            failure: std::sync::Mutex::new(None),
            source_checked: AtomicBool::new(false),
            idr: AtomicBool::new(true),
            invalidation: Default::default(),
            invalidation_pending: AtomicBool::new(false),
            ltr_acks: Default::default(),
            recovery_wake: Default::default(),
            bitrate: AtomicU32::new(bitrate),
            client_bitrate_owned: AtomicBool::new(false),
            link_rate: Default::default(),
            link_sent: butterpollo_media_policy::link_control::SentLog::new(started),
            congestion: Default::default(),
            transport_sent: butterpollo_media_policy::congestion::SendLedger::new(started),
            congestion_pacing_bps: AtomicU64::new(0),
            pace_was_fast: AtomicBool::new(false),
            last_pace_bps: AtomicU64::new(0),
            automatic_pacing: Default::default(),
            automatic_pacing_on: AtomicBool::new(false),
            automatic_pacing_seeded: AtomicBool::new(false),
            send_refusal: Default::default(),
            adaptive_pacing_on_loss: AtomicBool::new(false),
            path_epoch: AtomicU64::new(0),
            keyframe_loss: Default::default(),
            fec_percent: AtomicU32::new(20),
            fec_ceiling: AtomicU32::new(20),
            client_fec: Default::default(),
            whole_payload_fec: Default::default(),
            fec_report_sync: Default::default(),
            client_fec_on: AtomicBool::new(false),
            host_fec: Default::default(),
            host_fec_on: AtomicBool::new(false),
            remote_unknown_link: AtomicBool::new(false),
            fec_revision: AtomicU64::new(1),
            last_fec_report_at: Default::default(),
            whole_payload_cache: Default::default(),
            fec_split_on: AtomicBool::new(false),
            fec_split: AtomicU32::new(0),
            fec_split_launch: AtomicU32::new(launch_share),
            fec_split_full: AtomicU32::new(0),
            phase_sync: Default::default(),
            client_refresh: Default::default(),
            limit_phase: Default::default(),
            reconfigure: std::sync::Mutex::new(reconfigure),
            applied_mode: AtomicU64::new(applied_mode),
            chacha20_key,
            rate_changes: Default::default(),
            stats: Stats::default(),
            doctor: Default::default(),
            started,
            output: OutputSlot::new(),
            switch_scope: std::sync::RwLock::new(None),
            monitor_switch_eligible: AtomicBool::new(false),
            monitor_switch_generation: AtomicU64::new(0),
            hdr_active: AtomicBool::new(hdr),
            hdr_metadata: Default::default(),
            hdr_revision: AtomicU64::new(1),
            hdr_source: Default::default(),
            host_timings: Default::default(),
            link_notices: Default::default(),
            pipeline_rates: Default::default(),
            text_input: Default::default(),
            keyboard_layout: Default::default(),
            client_cursor: Default::default(),
            frame_warp: FrameWarpState::new(picture, started),
            media_epoch: Default::default(),
            timing_record: Default::default(),
            encoder_focus: AtomicU8::new(
                butterpollo_media_policy::encoder_focus::Requested::Off.wire(),
            ),
            encoder_focus_state: Default::default(),
            roam: std::sync::Mutex::new(Roam {
                client: launch_peer,
                at: None,
                video_peer: None,
            }),
            roams: AtomicU32::new(0),
            audio: Default::default(),
            audio_haptics: Default::default(),
            // The control peer stores what the stream allows when it
            // connects; WebRTC sessions have none.
            couch_menu: Arc::new(butterpollo_input_policy::couch_menu::Shared::refusing(
                "couch menu: this stream's control connection has not started",
            )),
            dvr: Default::default(),
            audio_redundancy: std::sync::Mutex::new(audio_redundancy),
            audio_redundancy_active: AtomicBool::new(audio_redundancy_active),
            audio_redundancy_sent_packets: AtomicU64::new(0),
            wifi_keepawake_ms: AtomicU16::new(wifi_keepawake_ms),
            keepawake_wake: std::sync::Mutex::new(None),
            second_path: std::sync::RwLock::new(None),
            second_path_open: AtomicBool::new(false),
            eased: AtomicBool::new(false),
        })
    }
    /// Derived 32-byte ChaCha20-Poly1305 session key when the client negotiated
    /// `x-rl-cipher.choice:2`; `None` keeps stock AES-128-GCM.
    pub fn chacha20_session_key(&self) -> Option<[u8; 32]> {
        self.chacha20_key
    }
    /// Whether the host marks LTR anchor frames with `EXTRA_FLAG_LTR_FRAME` (`0x01`)
    /// during post-loss `ACKED_HOLD` for `0x0350` (`SS_LTR_FRAME_ACK`) confirmations.
    /// Enabled for `rlLtrAck=1` (Nightjar) AND whenever stock Moonlight negotiates
    /// reference frame invalidation (`references != 1`, since upstream `moonlight-common-c`
    /// automatically replies with `0x0350` while older clients ignore byte 25).
    pub fn ltr_ack_enabled(&self) -> bool {
        if self.config.codec > 2 {
            return false;
        }
        self.config.references != 1
            || rubylight_protocol::session_cipher::ltr_ack_requested(
                self.launch
                    .options
                    .get(rubylight_protocol::session_cipher::LTR_ACK_LAUNCH_PARAMETER)
                    .map(String::as_str),
            )
    }
    /// Per-frame wire options for [`butterpollo_media_policy::packet::VideoPacketizer`]:
    /// LTR `extra_flags` (when `rlLtrAck=1` and `AckedRefs` is engaged after loss) and
    /// negotiated ChaCha20-Poly1305 key.
    pub fn frame_options(
        &self,
        ltr_marked: bool,
        now: Instant,
    ) -> butterpollo_media_policy::packet::FrameOptions {
        let extra_flags = if self.ltr_ack_enabled() {
            self.ltr_acks.lock().unwrap().extra_flags(ltr_marked, now)
        } else {
            0
        };
        butterpollo_media_policy::packet::FrameOptions {
            extra_flags,
            chacha_key: self.chacha20_session_key(),
            capture_start_us: None,
        }
    }
    /// Monotonic revision bumped whenever `self.output` is written.
    pub fn output_revision(&self) -> u64 {
        self.output.revision()
    }
    /// The client's IP: the launch's, or the one it last roamed to.
    pub fn client_ip(&self) -> IpAddr {
        self.roam.lock().unwrap().client
    }
    /// The client proved it moved to `client` (`crate::roaming`). Its media pings come
    /// from there from now on.
    pub fn roamed(&self, client: IpAddr, now: Instant) {
        *self.roam.lock().unwrap() = Roam {
            client: client.to_canonical(),
            at: Some(now),
            video_peer: None,
        };
        self.roams.fetch_add(1, Ordering::AcqRel);
    }
    /// How often the client roamed.
    pub fn roams(&self) -> u32 {
        self.roams.load(Ordering::Acquire)
    }
    /// The client's link hint (`pyrowaveLinkMbps`), 0 once it roamed: the hint came
    /// with the ANNOUNCE and describes the path the client left.
    pub fn client_link_mbps(&self) -> u32 {
        if self.roams() == 0 {
            self.config.pyrowave_client_link_mbps
        } else {
            0
        }
    }
    /// The wireless hint, like the link speed, describes only the ANNOUNCE path.
    pub fn client_wireless(&self) -> bool {
        self.roams() == 0 && self.config.client_wireless
    }
    /// The client's pace hint (`pyrowavePaceMbps`), 0 once it roamed, as
    /// [`Self::client_link_mbps`].
    pub fn client_pace_mbps(&self) -> u32 {
        if self.roams() == 0 {
            self.config.pyrowave_client_pace_mbps
        } else {
            0
        }
    }
    /// Remember the video destination. True once per roam, for the first
    /// video ping from the new path.
    pub fn take_new_path(&self, peer: SocketAddr) -> bool {
        let mut roam = self.roam.lock().unwrap();
        let first = roam.video_peer.replace(peer).is_none();
        first && roam.at.is_some()
    }
    /// Current confirmed video destination for keep-awake traffic: follows every roam, pauses
    /// while a roam is waiting for the client's first video ping on the new path, and falls back
    /// to `fallback` before any roam when no ping thread ran (unit tests).
    pub fn active_video_peer(&self, fallback: SocketAddr) -> Option<SocketAddr> {
        let roam = self.roam.lock().unwrap();
        if let Some(peer) = roam.video_peer {
            Some(peer)
        } else if roam.at.is_some() {
            None
        } else {
            Some(fallback)
        }
    }
    /// Active Wi-Fi keep-awake gap-fill interval in milliseconds (`0` when disabled).
    pub fn wifi_keepawake_ms(&self) -> u16 {
        self.wifi_keepawake_ms.load(Ordering::Acquire)
    }
    /// Sets the Wi-Fi keep-awake interval (`0` disables, nonzero clamps to `2..=10` ms) and wakes
    /// the video transport thread if one is registered.
    pub fn set_wifi_keepawake_ms(&self, interval_ms: u16) -> u16 {
        let clamped = rubylight_protocol::wifi_keepawake::clamp_interval_ms(u32::from(interval_ms));
        self.wifi_keepawake_ms.store(clamped, Ordering::Release);
        let wake = self
            .keepawake_wake
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(wake) = wake {
            wake();
        }
        clamped
    }
    /// Registers or clears the callback that wakes the video transport thread when
    /// `wifi_keepawake_ms` changes live mid-stream.
    pub fn set_keepawake_wake(&self, waker: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self
            .keepawake_wake
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = waker;
    }
    /// Opens, replaces or (`None`) ends the copies on a second path.
    pub fn set_second_path(&self, path: Option<Arc<dyn crate::multilink::MediaCopy>>) {
        let mut current = self
            .second_path
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.second_path_open
            .store(path.is_some(), Ordering::Release);
        *current = path;
    }
    /// The open second path. A media sender gives it every datagram it sends, encrypted as
    /// the main path gets it. Only the main path counts for pacing and rate control.
    pub fn second_path(&self) -> Option<Arc<dyn crate::multilink::MediaCopy>> {
        if !self.second_path_open.load(Ordering::Acquire) {
            return None;
        }
        self.second_path
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
    /// The encoder runs below [`Self::bitrate`] while the second path stands in for a silent
    /// main one. Neither the main path's silence nor the little that is sent meanwhile says
    /// what it can carry, so automatic bitrate and congestion control rest, and judge
    /// afterwards only what is sent from then on.
    pub fn set_eased(&self, eased: bool) {
        if self.eased.load(Ordering::Acquire) == eased {
            return;
        }
        if !eased {
            let now = Instant::now();
            let mut link = self.link_rate.lock().unwrap();
            link.drain(&self.link_sent);
            link.rate.on_eased_end(now);
            let _congestion = self.congestion.lock().unwrap();
            if self.transport_sent.live() {
                self.transport_sent.new_path(now);
            }
        }
        self.eased.store(eased, Ordering::Release);
    }
    pub fn eased(&self) -> bool {
        self.eased.load(Ordering::Acquire)
    }
    /// The client's video now takes the path it roamed to: what pacing learned about
    /// the old path no longer holds. The automatic pacing estimate starts over and
    /// the keyframe-loss guard starts over without the old path's latch.
    pub fn new_network_path(&self) {
        let mut feedback = self.fec_report_sync.lock().unwrap();
        let now = Instant::now();
        feedback.roamed = true;
        feedback.roamed_at = Some(now);
        feedback.passed_boundary = false;
        feedback.previous_frame = self
            .stats
            .video_frame
            .load(Ordering::Acquire)
            .checked_sub(1)
            .map(|v| v as u32);
        {
            let _congestion = self.congestion.lock().unwrap();
            self.transport_sent.new_path(now);
            self.congestion_pacing_bps.store(0, Ordering::Release);
        }
        // Advance `path_epoch` while holding `keyframe_loss` and reset it first,
        // then reset `automatic_pacing` and clear the warning under the pacing
        // lock so a concurrent `report_keyframe_loss` from the old path cannot
        // install pre-roam post-loss pacing or stale warnings on the new path.
        {
            let mut loss = self.keyframe_loss.lock().unwrap();
            self.path_epoch.fetch_add(1, Ordering::AcqRel);
            let reports_losses = loss.reports_losses();
            *loss = butterpollo_media_policy::keyframe_loss::KeyframeLoss::new(loss.enabled());
            loss.set_reports_losses(reports_losses);
        }
        {
            let mut pacing = self.automatic_pacing.lock().unwrap();
            let keep_adaptive = self.automatic_pacing_enabled()
                && !self.adaptive_pacing_on_loss.load(Ordering::Acquire);
            let mut next =
                butterpollo_media_policy::adaptive_pacing::AdaptivePacing::new(keep_adaptive);
            next.set_wireless_unknown_link(self.wireless_unknown_link());
            *pacing = next;
            self.automatic_pacing_seeded.store(false, Ordering::Release);
            self.automatic_pacing_on
                .store(keep_adaptive, Ordering::Release);
            self.last_pace_bps.store(0, Ordering::Release);
            self.pace_was_fast.store(false, Ordering::Release);
            self.launch.warnings.clear("network_keyframe_loss");
        }
    }
    /// Since when a stream without its client's media ping has waited for one: the
    /// stream's `start`, or the last roam, which drops the old path's media addresses.
    pub fn media_wait_start(&self, start: Instant) -> Instant {
        self.roam
            .lock()
            .unwrap()
            .at
            .map_or(start, |at| at.max(start))
    }
    pub fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
    /// The size and rate the stream runs at now: the negotiated ones until the
    /// client asks for others (0x5532), coded no larger than the host's cap.
    pub fn stream_mode(&self) -> butterpollo_media_policy::reconfigure::Mode {
        let packed = self.applied_mode.load(Ordering::Acquire);
        if let Some(mode) = unpack_stream_mode(packed) {
            return mode;
        }
        self.reconfigure.lock().unwrap().applied()
    }
    /// Record a newly applied encoder mode and refresh the lock-free `stream_mode()` mirror.
    pub fn set_applied_mode(&self, applied: butterpollo_media_policy::reconfigure::Mode) {
        let mut reconfigure = self.reconfigure.lock().unwrap();
        reconfigure.applied_now(applied);
        self.applied_mode
            .store(pack_stream_mode(applied), Ordering::Release);
        drop(reconfigure);
        self.refresh_typical_fec();
    }
    /// Roll back a refused mode switch and refresh the lock-free `stream_mode()` mirror.
    pub fn refuse_reconfigure(
        &self,
        from: butterpollo_media_policy::reconfigure::Mode,
        applied: butterpollo_media_policy::reconfigure::Mode,
        reason: butterpollo_media_policy::rate_change::Reason,
    ) {
        let mut reconfigure = self.reconfigure.lock().unwrap();
        reconfigure.refused(from, applied);
        self.applied_mode
            .store(pack_stream_mode(applied), Ordering::Release);
        drop(reconfigure);
        self.refresh_typical_fec();
        self.rate_changes.switched(from, Some(reason));
    }
    /// The size and rate the client asked for, which its display keeps; the
    /// coded picture is [`Self::stream_mode`] under the host's cap.
    pub fn requested_mode(&self) -> butterpollo_media_policy::reconfigure::Mode {
        self.reconfigure.lock().unwrap().current()
    }
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release)
    }
    /// Fails the stream with the host's reason; the first reason stays, as
    /// later ones are usually its consequences.
    pub fn fail(&self, reason: impl Into<String>) {
        self.failure
            .lock()
            .unwrap()
            .get_or_insert_with(|| failure_text(&reason.into()));
        self.failed.store(true, Ordering::Release);
        self.stop();
    }
    /// Fails the stream on `error`; an [`EncoderFailure`] anywhere in its
    /// chain tells the client the encoder failed.
    pub fn fail_with(&self, error: &anyhow::Error) {
        if error.downcast_ref::<EncoderFailure>().is_some() {
            self.encoder_failed.store(true, Ordering::Release);
        }
        // The outer two contexts say what failed; deeper ones carry paths and
        // driver detail the host log keeps.
        let text: Vec<String> = error.chain().take(2).map(ToString::to_string).collect();
        self.fail(text.join(": "));
    }
    /// The reason of the first `fail`, if the stream failed.
    pub fn failure(&self) -> Option<String> {
        self.failure.lock().unwrap().clone()
    }
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }
    /// The termination reason the control stream sends. Moonlight closes
    /// quietly on 0x80030023 (the host closed the stream) and shows an error
    /// with the code otherwise: 0x800E9403 is moonlight-common-c's
    /// `ML_ERROR_FRAME_CONVERSION`, for which stock Moonlight suggests
    /// encoder settings; 0x80004005 is the generic failure HRESULT.
    pub fn termination_reason(&self) -> u32 {
        if !self.failed() {
            0x8003_0023
        } else if self.encoder_failed.load(Ordering::Acquire) {
            0x800E_9403
        } else {
            0x8000_4005
        }
    }
    /// The encoder's bitrate for the next frame. With a client-chosen FEC
    /// share F, video and parity together fit the video budget: the encoder
    /// gets budget × 100 / (100 + F). F moves at a `fence`, an IDR or a new
    /// encoder, and under `rlFecPercentage=auto` also after a report (see
    /// [`Self::follow_fec_report`]): the encoder takes the new rate on the next
    /// frame, without a keyframe. Host bitrate adaptation already budgets FEC:
    /// while it runs, the encoder gets `bitrate` as it is. A cut by the
    /// link-rate or congestion controller is the encoder's own rate as well,
    /// its parity already counted: the encoder gets the cut, and never more
    /// than its share of the bitrate from before it (`fec_split_full`). Split
    /// again, a cut sized for 50 % parity left a sixth of what the link
    /// carries unused.
    ///
    /// The budget is `bitrate` with the host's own FEC share put back, where
    /// the launch took one off the bitrate the client's user set
    /// (`fec_split_launch`): the share comes off once. Taken off twice, a
    /// client that chose the host's own 20 % got 12490 Kbps of a 20 Mbps
    /// setting where the host's FEC gives 14988. The encoder never gets more
    /// than `bitrate`, which pacing and the bitrate controllers take as its
    /// most: a client share below the host's leaves the rest unused, as the
    /// host's own adaptive FEC does.
    ///
    /// The split follows Foundation Sunshine's `encoder_bitrate_from_total_bitrate`
    /// in `src/video.cpp` (AlkaidLab/foundation-sunshine 880f1ef, GPL-3).
    pub fn encoder_bitrate(&self, fence: bool) -> u32 {
        if !self.fec_split_on.load(Ordering::Acquire) {
            return self.bitrate.load(Ordering::Acquire);
        }
        if fence {
            self.fec_split
                .store(self.fec_percent() as u32, Ordering::Release);
        }
        // A client's bitrate writes both (`take_client_bitrate`). Read again when the share
        // moved meanwhile: a frame never pairs one bitrate with the other's share.
        let (bitrate, launch) = loop {
            let launch = self.fec_split_launch.load(Ordering::Acquire);
            let bitrate = self.bitrate.load(Ordering::Acquire);
            if self.fec_split_launch.load(Ordering::Acquire) == launch {
                break (bitrate, u64::from(launch.min(80)));
            }
        };
        let share = self.fec_split.load(Ordering::Acquire);
        let full = match self.fec_split_full.load(Ordering::Acquire) {
            0 => bitrate,
            full => full,
        };
        let budget = (u64::from(full) * 100 / (100 - launch)).min(u64::from(u32::MAX));
        fec_split_kbps(budget as u32, share).min(full).min(bitrate)
    }
    /// Writes the bitrate the link-rate or congestion controller wants: their cut, with
    /// the bitrate from before it as `full`, or that bitrate again (`fec_split_full`). The
    /// encoder reads the two without the controllers' lock, so they are written in the
    /// order that gives a frame in between too little, never a bitrate without its split.
    fn store_limited(&self, current: u32, applied: u32, full: Option<u32>) {
        if full.is_none() {
            self.fec_split_full.store(0, Ordering::Release);
        }
        if applied != current {
            self.bitrate.store(applied, Ordering::Release);
        }
        if let Some(full) = full {
            self.fec_split_full.store(full, Ordering::Release);
        }
    }
    /// Moves the split after an accepted statistical FEC report instead of
    /// waiting for the next fence: at the first report, which replaces the
    /// fallback share the stream started with, whenever the share rises (so
    /// video and parity stay within the budget), and when it falls by more
    /// than [`FEC_SPLIT_HYSTERESIS`] points, so a noisy estimate doesn't step
    /// the rate every second.
    fn follow_fec_report(&self, first: bool) {
        if !self.fec_split_on.load(Ordering::Acquire) {
            return;
        }
        let share = self.fec_percent() as u32;
        let latched = self.fec_split.load(Ordering::Acquire);
        if first || share > latched || latched - share > FEC_SPLIT_HYSTERESIS {
            self.fec_split.store(share, Ordering::Release);
        }
    }
}
