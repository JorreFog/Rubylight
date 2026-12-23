//! Stream media runtime: control/audio/video sockets, session startup, capture sharing,
//! and encoder configuration.
use crate::state::{Launch, Session, Shared};
mod app_window;
pub(crate) mod audio;
pub(crate) mod audio_encoder;
mod audio_haptics;
mod audio_sink;
mod background;
mod capture;
mod capture_worker;
use capture_worker::finish_worker;
pub(crate) mod client_refresh;
pub mod clipboard_blobs;
pub mod clipboard_sync;
mod config;
mod control;
mod couch_audio;
mod device_recovery;
pub mod dvr;
#[cfg(test)]
mod encoder_tests;
pub(crate) mod frame_warp;
mod frame_warp_prior;
mod game_audio;
mod hdr;
mod input_only_video;
mod instance_audio;
mod keyboard_layout;
pub mod party_audio;
mod qos;
mod roaming;
mod second_path;
pub(crate) mod slices;
mod video;
use audio_sink::{AudioPace, AudioSink, GameStreamAudio, WebRtcAudio};
use butterpollo_media_policy::audio_passthrough::Codec;
pub(crate) use config::{after_stream_overrides, console_sdl_gamepad};
#[cfg(test)]
use config::{apply_overrides, sets_peak};
pub use config::{
    cap_stream_resolution, device_config, effective_config, effective_hdr_calibration,
    fec_percentage, launch_app, launch_hdr_calibration, launched_through_steam, plays_host_audio,
    report_stream_resolution_cap,
};
#[cfg(test)]
use control::{
    CONTROL_EVENT_LIMIT, ControlSocket, FEEDBACK_CHANNEL, INPUT_OVERFLOW, INPUT_QUEUE,
    MOTION_EVENT_REQUEST, PadSends, PeerConfig, RUMBLE_MARKER, RumbleForwarded,
    SWALLOWED_PER_RECEIVE, ScaleLookup, UNATTENDED_SWEEP, UnattendedSweep, control_wait_timeout,
    drop_uninjectable_input, end_unattended_sessions, expects_enet_control, expire_controllers,
    first_steam_attributes_refusal, haptics_negotiated, hold_pad_input, monitor_switch_allowed,
    motion_requests, pad_reports, queue_input, server_command,
};
pub use control::{
    PadsWait, RUMBLE_DATA, RUMBLE_TRIGGER_DATA, attach_pads, controllers_back, controllers_wait,
    feedback_packets,
};
pub use instance_audio::{InstanceRoutes, Program, instance_routes, plays_on_pc, put_back};
#[cfg(test)]
use video::{
    COMPUTE_FAILURE_WINDOW, COMPUTE_RETRY_QUIET, ComputeDemotion, ENCODER_RECOVERY, EncoderOutput,
    EncoderRecovery, OUTPUT_POLL, QueryTrace, encoder_progress, next_output_poll,
    observe_foreground_game, poll_fits, wait_for_output,
};
#[cfg(any(test, feature = "test-support"))]
pub mod reconnect_harness;
use anyhow::{Context, Result, bail};
use butterpollo_config::config::Config;
use butterpollo_crypto::crypto;
use butterpollo_input_policy::{
    controller_audio, haptics,
    input::{self, required_permission},
    text_input::Watch as TextWatch,
};
use butterpollo_media_policy::{
    encoder_backlog::{self, Backpressure},
    packet::{AudioPacketizer, VideoPacketizer},
};
use butterpollo_session::session::Role;
use butterpollo_win_graphics::device_loss::DeviceLost;
pub(crate) use hdr::require_hdr_source;
#[cfg(test)]
use hdr::should_fallback_hdr_to_sdr;

/// Backoff only after reopening fails; resource release is acknowledged.
const RECOVERY_RETRY: Duration = Duration::from_millis(150);
/// How long a capture of the app's window that became unavailable (minimised, closed) waits
/// for the app window worker, which checks every 250 ms, to lay the display back over it.
const WINDOW_TARGET_WAIT: Duration = Duration::from_millis(400);
/// What the stream card says after an Automatic streamed display moved to Desktop
/// Duplication because Windows Graphics Capture could not see an exclusive-fullscreen
/// app: the cause, what it costs and when it ends.
const DUPLICATION_WARNING: &str = "Windows Graphics Capture sent no picture while an exclusive-fullscreen app was in front, so this display is captured with Desktop Duplication for the rest of this session, which reads the display itself. Desktop Duplication costs what it always costs: HDR and capture timing can differ, and a turned monitor or a display another GPU drives cannot be captured that way. The next stream starts on the Capture method setting again.";
/// How long capture waits for the stream's display to come back before it
/// shows another one. Switching a virtual display back on takes about a
/// second; recreating it takes up to the driver's 10 s arrival deadline.
const DISPLAY_RETURN_WAIT: Duration = Duration::from_secs(15);
/// How often a still picture may ask Windows whether an exclusive-fullscreen
/// app is in front. Capture polls continuously, so the shell's answer runs
/// twice a second rather than on every idle poll.
const FULLSCREEN_PROBE: Duration = Duration::from_millis(500);
/// Which display a capture reopen uses.
#[derive(Clone, Copy, Debug, PartialEq)]
enum ReopenOn {
    /// The stream's display.
    Stream,
    /// Not yet: the stream's display is not on the desktop.
    Wait,
    /// The primary display, after the stream's did not return in time.
    Primary,
}
/// Capture follows the stream's display. Windows can switch a virtual display
/// off (a game resetting the layout on exit); the heartbeat switches it back
/// on or recreates it and publishes it, possibly under a new name. Capture
/// waits for that and never quietly shows another desktop: only after
/// `DISPLAY_RETURN_WAIT` does a foreground stream open the primary display.
/// A background stream must never expose the local user's desktop.
fn reopen_on(
    present: bool,
    background: bool,
    missing_since: &mut Option<Instant>,
    now: Instant,
) -> ReopenOn {
    if present {
        *missing_since = None;
        return ReopenOn::Stream;
    }
    let since = *missing_since.get_or_insert(now);
    if !background && now.duration_since(since) >= DISPLAY_RETURN_WAIT {
        ReopenOn::Primary
    } else {
        ReopenOn::Wait
    }
}
/// The backend a capture reopens on: the stream's own (the configured one),
/// again after an ordinary reopen such as the secure desktop's, or Desktop
/// Duplication for the rest of the session once the fullscreen fallback moved
/// a frozen picture there. A backend that fell back for a while, as an
/// unavailable Rubylight display push does to Windows Graphics Capture, is
/// therefore tried again on the next reopen.
/// Keeps `"wgc"` when AMD Direct Capture already rejected the surface format on
/// `candidate_output` (matched against the actual active output where rejection occurred,
/// even when that differs from the requested display during primary-display fallback).
fn apply_amd_rejection<'a>(
    backend: &'a str,
    kind: &str,
    amd_rejected_output: Option<&str>,
    candidate_output: &str,
) -> &'a str {
    if kind == "amd"
        && backend == "amd"
        && amd_rejected_output.is_some_and(|r| candidate_output.eq_ignore_ascii_case(r))
    {
        "wgc"
    } else {
        backend
    }
}

fn reopen_backend(kind: &str, switched_to_duplication: bool, amd_fallback_to_wgc: bool) -> &str {
    if switched_to_duplication {
        "ddx"
    } else if amd_fallback_to_wgc && kind == "amd" {
        "wgc"
    } else {
        kind
    }
}
fn reopen_backend_for_output<'a>(
    kind: &'a str,
    switched_to_duplication: bool,
    amd_fallback_to_wgc: bool,
    target_output: &str,
    previous_output: &str,
) -> &'a str {
    let same_output = target_output == previous_output;
    reopen_backend(
        kind,
        switched_to_duplication && same_output,
        amd_fallback_to_wgc && same_output,
    )
}
/// Whether a capture on Desktop Duplication reopens on Windows Graphics
/// Capture now that the desktop is visible again: it fell back because WGC
/// cannot capture a secure desktop (a UAC prompt, the lock screen), not
/// because the fullscreen fallback moved a frozen game picture there, which
/// keeps its source for the session, nor because the stream asked for Desktop
/// Duplication itself.
fn returns_to_wgc(
    available: bool,
    was_available: bool,
    capture_backend: &str,
    kind: &str,
    switched_to_duplication: bool,
) -> bool {
    available
        && !was_available
        && !switched_to_duplication
        && capture_backend == "ddx"
        && kind != "ddx"
}
/// Whether the fullscreen probe may ask the shell now: at most every
/// [`FULLSCREEN_PROBE`], however fast a still picture polls capture. The next
/// time is advanced before the answer is used, so a probe that finds nothing
/// waits as long as one that switches. `next` starts at the stream's first
/// frame, which lets the first probe through at once.
fn fullscreen_probe_due(now: Instant, next: &mut Instant) -> bool {
    if now < *next {
        return false;
    }
    *next = now + FULLSCREEN_PROBE;
    true
}
/// How long a stream waits for its capture to start: past
/// [`SAME_WINDOW_WAIT`] only for the try of a window the game opened after a
/// whole helper start went by on the one it replaced (#59).
const CAPTURE_START_WAIT: Duration = Duration::from_secs(12);
/// What a window the game still shows gets, tries included: one that sends no
/// frame in a whole helper start fails with its own error, before a client
/// gives up on seeing video and for the next player's capture to go ahead.
const SAME_WINDOW_WAIT: Duration = Duration::from_secs(10);
/// What a try of a game window's capture takes beyond its WGC helper's start.
const WINDOW_OPEN_MARGIN: Duration = Duration::from_secs(1);
/// Whether a game window's first capture, whose stream began waiting for it
/// at `started`, is tried again at `now`: not once the stream stops, and only
/// while the wait before the try and the try itself, with a WGC helper's
/// start of up to [`butterpollo_win_graphics::capture::WGC_START_TIMEOUT`], end
/// before the stream stops waiting, which is [`CAPTURE_START_WAIT`] when the
/// game has `replaced` the window just tried and [`SAME_WINDOW_WAIT`] when it
/// has not. A try that ran past it would end the stream with a timeout
/// instead of the capture's own error.
fn window_open_again(started: Instant, stop: &AtomicBool, now: Instant, replaced: bool) -> bool {
    let wait = if replaced {
        CAPTURE_START_WAIT
    } else {
        SAME_WINDOW_WAIT
    };
    !stop.load(Ordering::Acquire)
        && now
            + RECOVERY_RETRY
            + butterpollo_win_graphics::capture::WGC_START_TIMEOUT
            + WINDOW_OPEN_MARGIN
            <= started + wait
}
/// [`window_open_again`] now, after the wait between tries when it is.
fn wait_to_open_again(started: Instant, stop: &AtomicBool, replaced: bool) -> bool {
    if !window_open_again(started, stop, Instant::now(), replaced) {
        return false;
    }
    thread::sleep(RECOVERY_RETRY);
    true
}
/// Opens a stream's first capture, on the target `target` names when each
/// try starts. A game window's is tried again while `again` (told the target
/// that failed, it waits between tries) allows: at its start a game replaces
/// its splash window, or resizes its window as the capture opens, and that
/// open fails while the next one works (#56: three of five Nucleus Co-op
/// streams ended at once). A display's first failure is the stream's.
fn open_first<T>(
    mut target: impl FnMut() -> (String, u64),
    mut open: impl FnMut(&(String, u64)) -> Result<T>,
    mut again: impl FnMut(&(String, u64)) -> bool,
) -> Result<(T, (String, u64))> {
    loop {
        let next = target();
        let error = match open(&next) {
            Ok(capture) => return Ok((capture, next)),
            Err(error) => error,
        };
        let window = butterpollo_win_graphics::capture::WindowTarget::parse(&next.0)
            .is_ok_and(|window| window.is_some());
        if !window || !again(&next) {
            return Err(error);
        }
        tracing::warn!(target = %next.0, error = %format!("{error:#}"), "the game window's capture did not open; trying again");
    }
}

use crate::win_bridge as wb;
use butterpollo_win_graphics::{
    capture::{Capture, ComGuard, GpuImage, Priority},
    encoder::Encoder,
};
use butterpollo_win_io::{
    audio::{Loopback, Opus},
    input::{Injector, PadReport},
    net::ReplySocket,
};
use rusty_enet::{Event, Host, HostSettings, Packet, PacketKind, PeerID, PeerState};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr, UdpSocket},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

type Latest = capture::Latest<GpuImage>;
#[cfg(test)]
use capture_worker::capture_config;
use capture_worker::{CaptureKey, Source};
/// Each session's video and audio addresses from its pings, by launch ID. The stream and
/// audio threads look theirs up for every frame and packet, so a lookup copies no key.
#[derive(Default)]
pub struct Peers(HashMap<String, [Option<SocketAddr>; 2]>);
impl Peers {
    #[cfg(any(test, feature = "test-support"))]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn get(&self, id: &str, audio: bool) -> Option<SocketAddr> {
        self.0.get(id).and_then(|pair| pair[usize::from(audio)])
    }
    /// The address it replaced, if any.
    fn insert(&mut self, id: &str, audio: bool, peer: SocketAddr) -> Option<SocketAddr> {
        if let Some(pair) = self.0.get_mut(id) {
            return pair[usize::from(audio)].replace(peer);
        }
        let mut pair = [None; 2];
        pair[usize::from(audio)] = Some(peer);
        self.0.insert(id.to_owned(), pair);
        None
    }
    /// Forgets a session's addresses, returning each as (audio, address).
    fn remove(&mut self, id: &str) -> impl Iterator<Item = (bool, SocketAddr)> + use<> {
        let pair = self.0.remove(id).unwrap_or_default();
        [false, true]
            .into_iter()
            .zip(pair)
            .filter_map(|(audio, peer)| Some((audio, peer?)))
    }
    /// Whether any session's video or audio comes from `peer`.
    fn contains(&self, peer: SocketAddr) -> bool {
        self.0.values().flatten().any(|known| *known == Some(peer))
    }
}
/// Target matched by an incoming video/audio UDP ping: either an active session
/// (with its roam generation) or a pending launch whose client (such as stock
/// `moonlight-common-c`) began audio pings immediately after RTSP `SETUP`.
enum PingTarget {
    Active(Arc<Session>, u32),
    Pending { id: String, client_name: String },
}
/// The active session or pending launch a media ping from `peer` is for: its
/// own 16-byte `X-SS-Ping-Payload`, or a bare "PING" when only one session/launch
/// uses that IP and, once active and roamed, from the address that session already uses.
fn ping_session(
    sessions: &crate::state::Sessions,
    peers: &Mutex<Peers>,
    ping: &[u8],
    peer: SocketAddr,
    is_audio: bool,
) -> Option<PingTarget> {
    let ip = peer.ip().to_canonical();
    let from_ip = |s: &&Arc<Session>| s.client_ip() == ip;
    let only_one_active = sessions.active.values().filter(from_ip).count() == 1;
    if let Some(s) = sessions.active.values().filter(from_ip).find(|s| {
        if ping.len() >= 16 && crypto::equal(&ping[..16], s.launch.ping.as_bytes()) {
            return true;
        }
        // Once a client negotiated the session ping payload (ML_FF_SESSION_ID_V1 = 0x02),
        // never fall back to bare "PING", which can be guessed or spoofed behind NAT.
        // After a roam only the session's own ping proves a new address: behind a
        // CGNAT anyone may share the client's IP.
        ping == b"PING"
            && (s.config.moonlight_features & 0x02) == 0
            && only_one_active
            && (s.roams() == 0 || peers.lock().unwrap().get(&s.launch.id, is_audio) == Some(peer))
    }) {
        return Some(PingTarget::Active(s.clone(), s.roams()));
    }
    // Stock moonlight-common-c sends audio ping #1 immediately after RTSP `SETUP audio`
    // before `PLAY` promotes the pending launch to active. Capture its peer using the
    // per-launch 16-byte `X-SS-Ping-Payload` only (never bare `"PING"`, which would break
    // CGNAT isolation before `moonlight_features` is known).
    if ping.len() < 16 {
        return None;
    }
    let pending = sessions
        .pending
        .values()
        .find(|l| l.peer.to_canonical() == ip && crypto::equal(&ping[..16], l.ping.as_bytes()))?;
    Some(PingTarget::Pending {
        id: pending.id.clone(),
        client_name: pending.client.name.clone(),
    })
}
/// Whether `s`, found by [`ping_session`] when it had roamed `roams` times, is still
/// active and has not roamed since.
fn still_current(sessions: &crate::state::Sessions, s: &Arc<Session>, roams: u32) -> bool {
    sessions
        .active
        .get(&s.launch.id)
        .is_some_and(|active| Arc::ptr_eq(active, s))
        && s.roams() == roams
}
/// Takes a media ping from `peer`, which reached this host on `local`: its session
/// learns the address, and replies to it leave from `local` (`answer_from`). That can
/// look up a route, so it runs with the sessions lock released, which launches, the
/// control worker and roams take. A teardown or roam in between is decided again
/// under the lock, as if the ping came after it. Returns the session whose video
/// now takes a new path.
fn take_media_ping(
    h: &Shared,
    m: &Media,
    socket: &ReplySocket,
    is_audio: bool,
    ping: &[u8],
    peer: SocketAddr,
    local: Option<IpAddr>,
) -> Option<Arc<Session>> {
    let found = ping_session(&h.sessions.lock().unwrap(), &m.peers, ping, peer, is_audio)?;
    // Answer from the address the client reached: Windows may route a reply out of a
    // VPN address.
    socket.answer_from(peer, local);
    let sessions = h.sessions.lock().unwrap();
    let resolved = match found {
        PingTarget::Active(s, roams) if still_current(&sessions, &s, roams) => {
            Some(PingTarget::Active(s, roams))
        }
        PingTarget::Pending { id, client_name } if sessions.pending.contains_key(&id) => {
            Some(PingTarget::Pending { id, client_name })
        }
        _ => ping_session(&sessions, &m.peers, ping, peer, is_audio).inspect(|_| {
            socket.answer_from(peer, local);
        }),
    };
    let Some(resolved) = resolved else {
        // What the answer pinned no longer belongs to anyone.
        if !m.peers.lock().unwrap().contains(peer) {
            socket.forget(peer);
        }
        return None;
    };
    let (launch_id, client_name, active_session) = match resolved {
        PingTarget::Active(s, _) => (s.launch.id.clone(), s.launch.client.name.clone(), Some(s)),
        PingTarget::Pending { id, client_name } => (id, client_name, None),
    };
    let (previous, stale_peers) = {
        let mut peers = m.peers.lock().unwrap();
        // Prune early peers left behind by expired/abandoned pending launches.
        let mut stale = Vec::new();
        peers.0.retain(|id, pair| {
            let live = id == &launch_id
                || sessions.active.contains_key(id)
                || sessions.pending.contains_key(id);
            if !live {
                for (audio, addr) in [false, true]
                    .into_iter()
                    .zip(*pair)
                    .filter_map(|(a, p)| Some((a, p?)))
                {
                    stale.push((audio, addr));
                }
            }
            live
        });
        let previous = peers.insert(&launch_id, is_audio, peer);
        stale.retain(|&(_, addr)| addr != peer && !peers.contains(addr));
        (previous, stale)
    };
    for (audio, stale) in stale_peers {
        if audio { &m.audio } else { &m.video }.forget(stale);
    }
    if previous == Some(peer) {
        return None;
    }
    if let Some(previous) = previous {
        socket.forget(previous);
    }
    tracing::info!(
        client = %client_name,
        %peer,
        local = %describe_local(local),
        stream = if is_audio { "audio" } else { "video" },
        early = active_session.is_none(),
        "stream peer"
    );
    active_session.and_then(|s| (!is_audio && s.take_new_path(peer)).then_some(s))
}
pub struct Media {
    video: Arc<ReplySocket>,
    audio: Arc<ReplySocket>,
    control_wake: Arc<UdpSocket>,
    ping_wake: Option<UdpSocket>,
    mic_wake: Option<UdpSocket>,
    /// Signals detached media workers (`media-ping`, `microphone`) to exit when
    /// `Media` is dropped or shutting down, even if `h.stop` was not poked yet.
    workers_stop: Arc<AtomicBool>,
    /// The microphone receiver's counts; None when its port could not be bound.
    pub mic: Option<Arc<crate::mic::Counters>>,
    pub peers: Mutex<Peers>,
    captures: Mutex<HashMap<CaptureKey, Weak<Source>>>,
    bind: IpAddr,
    /// The control worker's answer to [`Media::clients_told_of_shutdown`].
    shutdown_requested: AtomicBool,
    shutdown_told: std::sync::atomic::AtomicUsize,
    shutdown_elapsed_ms: std::sync::atomic::AtomicU64,
    shutdown_done: AtomicBool,
    /// Roaming seqs of the launches, kept across control worker restarts so no launch key
    /// repeats a nonce.
    roam_seqs: butterpollo_session::roaming::SeqMemory,
    /// The clients' second paths (`second_path`), kept as `roam_seqs` is.
    second_paths: Arc<Mutex<butterpollo_session::multilink::Table<String>>>,
    /// Control-stream AES-GCM send sequence, receive replay window, and direct-UDP input
    /// replay window per launch id and key, kept across ENet disconnects and control worker
    /// restarts so no launch repeats a nonce or resets replay state.
    pub(crate) control_seqs: ControlSeqMemory,
}

impl Drop for Media {
    fn drop(&mut self) {
        self.workers_stop.store(true, Ordering::Release);
        let _ = self.control_wake.send(&[1]);
        if let Some(wake) = &self.ping_wake {
            let _ = wake.send(&[1]);
        }
        if let Some(wake) = &self.mic_wake {
            let _ = wake.send(&[1]);
        }
    }
}

/// Connected nonblocking loopback UDP pair `(sender, receiver)` used to wake a
/// socket-polling worker immediately without periodic idle timers.
fn wake_pair() -> Result<(UdpSocket, UdpSocket)> {
    let receiver = UdpSocket::bind("127.0.0.1:0")?;
    let sender = UdpSocket::bind("127.0.0.1:0")?;
    sender.connect(receiver.local_addr()?)?;
    receiver.connect(sender.local_addr()?)?;
    sender.set_nonblocking(true)?;
    receiver.set_nonblocking(true)?;
    Ok((sender, receiver))
}

#[derive(Default)]
pub(crate) struct ControlSeqState {
    pub(crate) sequence: u32,
    pub(crate) received: butterpollo_media_policy::packet::ReplayWindow,
}

type ControlSeqMap = HashMap<(String, [u8; 16]), Arc<Mutex<ControlSeqState>>>;

/// Control encryption sequences, ENet control replay windows, and direct-UDP input replay
/// windows per `(launch.id, launch.key)`, kept across ENet disconnects and control worker
/// restarts so a live launch never repeats an AES-GCM nonce or clears its replay windows
/// while distinct launches starting with an identical key begin cleanly.
#[derive(Clone, Default)]
pub(crate) struct ControlSeqMemory {
    control: Arc<Mutex<ControlSeqMap>>,
    direct_input: butterpollo_session::direct_input::DirectInputReplayMemory,
}

impl ControlSeqMemory {
    pub(crate) fn for_launch(&self, id: &str, key: [u8; 16]) -> Arc<Mutex<ControlSeqState>> {
        Arc::clone(
            self.control
                .lock()
                .unwrap()
                .entry((id.to_owned(), key))
                .or_insert_with(|| Arc::new(Mutex::new(ControlSeqState::default()))),
        )
    }

    pub(crate) fn direct_input(
        &self,
    ) -> &butterpollo_session::direct_input::DirectInputReplayMemory {
        &self.direct_input
    }

    pub(crate) fn retain_launches<'a>(
        &self,
        live: impl IntoIterator<Item = (&'a str, &'a [u8; 16])>,
    ) {
        let keys: Vec<(&str, [u8; 16])> = live.into_iter().map(|(id, key)| (id, *key)).collect();
        self.control
            .lock()
            .unwrap()
            .retain(|(id, key), _| keys.iter().any(|(k_id, k_key)| k_id == id && k_key == key));
        self.direct_input
            .retain_launches(keys.iter().map(|(id, key)| (*id, key)));
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.control.lock().unwrap().is_empty() && self.direct_input.is_empty()
    }
}
/// The first video ping from the path a client roamed to: the client needs a keyframe,
/// and what the link-rate controller learned about the old path no longer holds.
/// The FEC share is re-evaluated too (before the link-rate rebuild reads it):
/// the wired-LAN default was taken from a link hint that described the path
/// just left, so it lapses back to the configured share on the new path.
fn restart_on_new_path(s: &Session, c: &Config) {
    s.new_network_path();
    let scope = crate::video_send::link_watch::RouteScope::of(s.client_ip());
    let remote_unknown = scope.is_wan() && s.client_link_mbps() == 0;
    s.set_remote_unknown_link(remote_unknown);
    let wireless = s.client_wireless() || remote_unknown || scope.tunnelled();
    s.configure_automatic_pacing(c.adaptive_packet_pacing(s.config.codec, wireless));
    s.configure_adaptive_pacing_on_loss(c.adaptive_pacing_after_loss(s.config.codec, wireless));
    s.configure_keyframe_loss(c.keyframe_loss_pacing(s.config.codec, wireless));
    // Re-running the start-of-stream FEC configuration on the new path: the
    // link hint is gone after a roam (`client_link_mbps` is 0), so the
    // wired-LAN default no longer applies and ordinary frames return to the
    // configured share, while an explicit `fec_percentage` or a client's own
    // `rlFecPercentage` comes out unchanged. Host-adaptive FEC is re-based on
    // the restored share, exactly as at stream start.
    if let Err(error) = configure_video_fec(s, c) {
        tracing::warn!(client = %s.launch.client.name, error = %format!("{error:#}"), "video fec re-evaluation after roam failed; keeping the previous share");
    } else {
        s.configure_host_adaptive_fec(c.link_rate_adaptation());
    }
    s.request_host_keyframe();
    let mut stream = s.config.clone();
    s.requested_mode()
        .apply_to(&mut stream, c.max_stream_resolution());
    s.rebuild_link_rate(&stream, c.link_rate_adaptation(), max_bitrate_kbps(s, c));
    rebuild_congestion(s, &stream, c);
}

/// Resolves the roamed session's effective (per-device + per-app) configuration before
/// resetting its path state and link-rate/congestion controllers.
pub(in crate::stream) fn restart_roamed_session(h: &Shared, s: &Session) {
    let config = effective_config(h, &s.launch).unwrap_or_else(|error| {
        tracing::warn!(
            error = %format!("{error:#}"),
            client = %s.launch.client.name,
            "effective config unavailable after roam; falling back to global config"
        );
        h.config.read().unwrap().clone()
    });
    restart_on_new_path(s, &config);
}
/// Whether the link-aware FEC default applies to a stream: a measured wired
/// hint from the client and a direct, physical Ethernet route on the host,
/// on a conventional codec, with no explicit `fec_percentage` at any layer;
/// an unmeasured client is unknown, not wired.
pub(crate) fn wired_lan_fec_default(
    codec: u8,
    client_link_mbps: u32,
    client_wireless: bool,
    fec_explicit: bool,
    peer: std::net::IpAddr,
    direct_ethernet: impl FnOnce(std::net::SocketAddr) -> bool,
) -> bool {
    // A client link hint describes its own adapter, even across a WAN. Rule
    // out tunnel peers and public addresses before asking Windows about the
    // route. Unknown or routed paths keep full protection.
    let peer = peer.to_canonical();
    let local = match peer {
        std::net::IpAddr::V4(ip) => ip.is_private() || ip.is_link_local(),
        std::net::IpAddr::V6(ip) => ip.is_unique_local() || ip.is_unicast_link_local(),
    };
    codec != 3
        && client_link_mbps > 0
        && !client_wireless
        && !fec_explicit
        && local
        && direct_ethernet(std::net::SocketAddr::new(peer, 0))
}
/// The stream's video FEC at its start: the configured percentage, for every
/// frame (`fec_percentage`, PyroWave included unless it keeps a share of its
/// own), unless the client chose its own with `rlFecPercentage`.
///
/// Link-aware default: with no explicit `fec_percentage` at any layer, a
/// direct Ethernet stream whose client reported a measured wired link (`client_link_mbps()
/// > 0`, not its wireless route) sends half the default share on ordinary
/// frames (10 % at the default 20 %), while recovery frames keep flooring
/// at the configured percentage. An unmeasured client — stock Moonlight
/// sends neither a wireless flag nor a link hint, and a tunnel address can
/// look local — is unknown, not wired, and keeps the configured share, as
/// do wireless, PyroWave and explicitly configured streams; a client's own
/// `rlFecPercentage` is untouched either way.
fn configure_video_fec(s: &Session, c: &Config) -> Result<()> {
    configure_video_fec_on_route(s, c, |addr| {
        butterpollo_win_io::net::routed_same_link(addr)
            && butterpollo_win_io::net::routed_link_bps(addr) > 0
    })
}
fn configure_video_fec_on_route(
    s: &Session,
    c: &Config,
    direct_ethernet: impl FnOnce(std::net::SocketAddr) -> bool,
) -> Result<()> {
    let requested_fec = config::fec_percentage(c);
    // A conventional codec's FEC stops at 80, the share the bitrate budget
    // reserves (`stream_policy`): a hand-edited `fec_percentage` above it
    // streams at 80, said here as there. PyroWave keeps its own share (255).
    if s.config.codec != 3 && requested_fec != requested_fec.clamp(0, 80) {
        s.launch.warnings.set("network_fec_config", format!("FEC percentage {requested_fec} is outside 0-80; using {}%. Correct fec_percentage in Video settings.", requested_fec.clamp(0, 80)));
    }
    let fec_ceiling = if s.config.codec == 3 {
        c.pyrowave_fec_percentage().clamp(0, 255) as usize
    } else {
        requested_fec.clamp(0, 80) as usize
    };
    // A client's `rlFecPercentage` was checked at /launch.
    let choice = butterpollo_media_policy::extensions::fec_choice(&s.launch.options)?;
    let maximum = butterpollo_config::config::FEC_MAX_PERCENTAGE;
    let wired_lan_default = wired_lan_fec_default(
        s.config.codec,
        s.client_link_mbps(),
        s.client_wireless(),
        config::setting_explicit(c, "fec_percentage")
            || matches!(
                choice,
                butterpollo_media_policy::extensions::FecChoice::Fixed(_)
            ),
        s.client_ip(),
        direct_ethernet,
    );
    let start = s.configure_fec_choice_link_aware(choice, fec_ceiling, maximum, wired_lan_default);
    if wired_lan_default {
        tracing::info!(
            client = %s.launch.client.name,
            percent = start,
            recovery_percent = fec_ceiling,
            "wired lan fec default: measured wired client link, no explicit fec_percentage, ordinary frames below the configured share, recovery frames keep it"
        );
    }
    if choice != butterpollo_media_policy::extensions::FecChoice::Host {
        tracing::info!(
            client = %s.launch.client.name,
            choice = %choice.as_param(),
            pyrowave = s.config.codec == 3,
            percent = start,
            maximum,
            "client fec choice"
        );
    }
    Ok(())
}
/// Packet-level congestion control from the client's arrival feedback: `(enabled, shadow)`.
/// `enabled` offers 0x5547 and arms the controller, which applies nothing until
/// a valid report actually arrives (the send ledger stays off until then, and
/// stock Moonlight, which never sends 0x5547, is unaffected):
///
/// - Adaptive bitrate `delay` (explicit): on.
/// - Adaptive bitrate unset at every layer (the default `on`): NOT armed.
///   Congestion control stays off by default until the A/B recorded in
///   `docs/status.md` runs on the Retroid and the 780M laptop over Wi-Fi; an
///   earlier default-arming was reverted on that decision rule.
/// - Adaptive bitrate explicitly `on`: left exactly as chosen (link-rate
///   adaptation only, no 0x5547 offer).
/// - Adaptive bitrate `off`: never offered, never armed.
///
/// `BUTTERPOLLO_CONGESTION_SHADOW=1` runs it measure-only for the A/B
/// (`rust/release/congestion_ab.py`): it logs what it would do, applies nothing.
pub(crate) fn congestion_mode(c: &Config) -> (bool, bool) {
    let shadow = std::env::var("BUTTERPOLLO_CONGESTION_SHADOW").is_ok_and(|v| v == "1");
    (c.congestion_control() || shadow, shadow)
}
/// Congestion control for a stream whose mode or path changed; call after
/// `rebuild_link_rate`.
fn rebuild_congestion(
    s: &Session,
    stream: &butterpollo_media_policy::rtsp::Negotiated,
    c: &Config,
) {
    let (enabled, shadow) = congestion_mode(c);
    s.rebuild_congestion(stream, enabled, max_bitrate_kbps(s, c), shadow);
}
/// The user's `max_bitrate`, within the codec's protocol limit
/// (`rtsp::max_bitrate_kbps_for`: 2 Gbps for hardware codecs, 8 Gbps for PyroWave);
/// AMF and NVENC clamp further to the GPU driver's own ceiling.
fn max_bitrate_kbps(s: &Session, c: &Config) -> u32 {
    config::max_bitrate_kbps(s.config.codec, c)
}
/// The local address a client's datagrams arrived on, for logs.
fn describe_local(local: Option<IpAddr>) -> String {
    local.map_or_else(|| "unknown".into(), |local| local.to_string())
}
/// Whether a stream's video socket refuses to fragment its datagrams: never.
/// The video socket is process-wide, so a flag set for one jumbo stream would
/// govern every stream, including a stock client behind a WireGuard or
/// Tailscale tunnel whose 1280-byte path would refuse every 1400-byte
/// datagram. The jumbo offer checks the route's MTU, and the PyroWave UDP
/// probe sets the flag on its own socket to test the path with the stream's
/// packet size before a stream starts.
pub(crate) fn video_refuses_fragmentation() -> bool {
    false
}

/// Whether a control-worker error is its socket bind failing (address in use
/// or not available): the port is taken by something that is going nowhere,
/// so restarting at once only writes the same error line again and again.
fn control_bind_failed(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .and_then(std::io::Error::raw_os_error)
            .is_some_and(|code| matches!(code, 48 | 49 | 98 | 99 | 10048 | 10049))
    })
}

/// How long the control worker waits before restarting after `consecutive`
/// bind failures: exponential from one second, capped at a minute, so a
/// taken port costs one log line and then patience instead of ~86k lines a
/// day. A transient drop keeps the fast one-second restart it always had.
fn control_restart_delay(bind_failed: bool, consecutive: u32) -> Duration {
    if !bind_failed {
        return Duration::from_secs(1);
    }
    let shift = consecutive.saturating_sub(1).min(6);
    Duration::from_secs(1u64 << shift).min(Duration::from_secs(60))
}

impl Media {
    /// The address the host listens on: unspecified unless it was bound to one.
    pub fn bind(&self) -> IpAddr {
        self.bind
    }

    /// Host shutdown: the control worker tells every client that its stream ends, its
    /// forwarded USB devices detaching first, through the path a normal stop uses. Wakes
    /// the worker and waits up to `wait` for it. Returns the clients told and how long
    /// telling them took, in milliseconds; `None` when the worker had not finished then.
    pub fn clients_told_of_shutdown(&self, wait: Duration) -> Option<(usize, u64)> {
        self.shutdown_requested.store(true, Ordering::Release);
        self.workers_stop.store(true, Ordering::Release);
        let _ = self.control_wake.send(&[1]);
        if let Some(wake) = &self.ping_wake {
            let _ = wake.send(&[1]);
        }
        if let Some(wake) = &self.mic_wake {
            let _ = wake.send(&[1]);
        }
        let deadline = Instant::now() + wait;
        while !self.shutdown_done.load(Ordering::Acquire) {
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(2));
        }
        Some((
            self.shutdown_told.load(Ordering::Acquire),
            self.shutdown_elapsed_ms.load(Ordering::Acquire),
        ))
    }

    pub fn new(h: Shared, bind: IpAddr) -> Result<Arc<Self>> {
        let ports = h.config.read().unwrap().ports()?;
        let video = Arc::new(ReplySocket::new(crate::network::udp(
            (bind, ports.video).into(),
        )?)?);
        let audio = Arc::new(ReplySocket::new(crate::network::udp(
            (bind, ports.audio).into(),
        )?)?);
        butterpollo_win_io::net::configure_udp(&video)?;
        butterpollo_win_io::net::configure_udp(&audio)?;
        video.set_nonblocking(true)?;
        audio.set_nonblocking(true)?;
        let (control_wake, control_wake_receiver) = wake_pair()?;
        let (ping_wake, ping_wake_receiver) = wake_pair()?;
        let workers_stop = Arc::new(AtomicBool::new(false));
        // A microphone port taken by another program only costs the microphone.
        let mut mic_wake = None;
        let mic = crate::network::udp((bind, ports.mic).into())
            .and_then(|socket| {
                let (wake_tx, wake_rx) = wake_pair()?;
                let counters = crate::mic::spawn_with_wake(
                    h.clone(),
                    socket,
                    Some(wake_rx),
                    Some(workers_stop.clone()),
                )?;
                mic_wake = Some(wake_tx);
                Ok(counters)
            })
            .inspect_err(|error| {
                tracing::warn!(port = ports.mic, error = %format!("{error:#}"), "client microphones unavailable")
            })
            .ok();
        let control_wake = Arc::new(control_wake);
        h.controller_sessions
            .set_wake(Arc::downgrade(&control_wake));
        let m = Arc::new(Self {
            video: video.clone(),
            audio: audio.clone(),
            control_wake: control_wake.clone(),
            ping_wake: Some(ping_wake),
            mic_wake,
            workers_stop: workers_stop.clone(),
            mic,
            peers: Mutex::default(),
            captures: Mutex::new(HashMap::new()),
            bind,
            shutdown_requested: AtomicBool::new(false),
            shutdown_told: std::sync::atomic::AtomicUsize::new(0),
            shutdown_elapsed_ms: std::sync::atomic::AtomicU64::new(0),
            shutdown_done: AtomicBool::new(false),
            roam_seqs: Default::default(),
            second_paths: Default::default(),
            control_seqs: Default::default(),
        });
        {
            // One event-driven thread watches both video and audio ping sockets with
            // zero idle wakeups, holding only a `Weak<Media>` while parked so dropping
            // `Media` wakes and closes both sockets immediately.
            let ping_media = Arc::downgrade(&m);
            let ping_host = h.clone();
            let ping_stop = workers_stop.clone();
            thread::Builder::new()
                .name("media-ping".into())
                .spawn(move || {
                    use butterpollo_win_io::os::io::AsRawSocket;
                    let mut b = [0; 2048];
                    let raws = [
                        video.as_raw_socket(),
                        audio.as_raw_socket(),
                        ping_wake_receiver.as_raw_socket(),
                    ];
                    let mut ping_throttle = crate::network::Throttle::new();
                    while !ping_host.stop.load(Ordering::Acquire)
                        && !ping_stop.load(Ordering::Acquire)
                        && ping_media.strong_count() > 0
                    {
                        let ready = match butterpollo_win_io::net::wait_readable_many(raws, -1) {
                            Ok(ready) => ready,
                            Err(e) => {
                                tracing::warn!(error = %e, "media ping wait failed");
                                thread::sleep(Duration::from_millis(250));
                                continue;
                            }
                        };
                        if ready[2] {
                            while ping_wake_receiver.recv(&mut [0]).is_ok() {}
                        }
                        if ping_host.stop.load(Ordering::Acquire)
                            || ping_stop.load(Ordering::Acquire)
                        {
                            break;
                        }
                        let Some(m) = ping_media.upgrade() else {
                            break;
                        };
                        for (idx, (is_audio, socket)) in
                            [(false, &video), (true, &audio)].into_iter().enumerate()
                        {
                            if !ready[idx] {
                                continue;
                            }
                            loop {
                                match socket.receive(&mut b) {
                                    Ok((n, peer, local)) => {
                                        if rubylight_protocol::wifi_keepawake::is_datagram(&b[..n])
                                        {
                                            continue;
                                        }
                                        let roamed = take_media_ping(
                                            &ping_host,
                                            &m,
                                            socket,
                                            is_audio,
                                            &b[..n],
                                            peer,
                                            local,
                                        );
                                        if let Some(s) = roamed {
                                            restart_roamed_session(&ping_host, &s);
                                        }
                                    }
                                    // Datagrams the network stack itself drops
                                    // (oversized, reset by the peer, no route)
                                    // lose only that ping: keep serving the
                                    // shared thread silently.
                                    Err(e) if butterpollo_win_io::net::datagram_lost(&e) => break,
                                    Err(e) => {
                                        if let Some(skipped) = ping_throttle.allow() {
                                            tracing::warn!(error = %e, skipped, "media ping receive failed");
                                        }
                                        thread::sleep(Duration::from_millis(10));
                                        break;
                                    }
                                }
                            }
                        }
                    }
                })?;
        }
        let control_media = Arc::downgrade(&m);
        let control_port = ports.control;
        thread::Builder::new()
            .name("control".into())
            .spawn(move || {
                // Input and control for every session pass through this
                // worker: restart it rather than leave later sessions without.
                // A bind that keeps failing backs off exponentially and logs
                // once; a transient drop restarts at once as before.
                let mut bind_failures = 0u32;
                let mut bind_logged = false;
                while !h.stop.load(Ordering::Acquire) && control_media.strong_count() > 0 {
                    let started = Instant::now();
                    match Media::run_control(
                        &control_media,
                        h.clone(),
                        bind,
                        control_port,
                        control_wake.clone(),
                        &control_wake_receiver,
                    ) {
                        Ok(()) => break,
                        Err(e) => {
                            // A worker that ran a while before failing was
                            // healthy: its next failure starts the count fresh.
                            if started.elapsed() >= Duration::from_secs(10) {
                                bind_failures = 0;
                                bind_logged = false;
                            }
                            let bind = control_bind_failed(&e);
                            if bind {
                                bind_failures = bind_failures.saturating_add(1);
                            }
                            let delay = control_restart_delay(bind, bind_failures);
                            if bind && bind_logged {
                                tracing::debug!(failures = bind_failures, delay_secs = delay.as_secs(), "control worker bind still failing; backing off");
                            } else {
                                tracing::error!(error = %format!("{e:#}"), restart_secs = delay.as_secs(), "control worker stopped; restarting");
                                bind_logged = bind;
                            }
                            // Sleep in slices so shutdown and a dropped
                            // `Media` are not held up by a long backoff.
                            let deadline = Instant::now() + delay;
                            while Instant::now() < deadline
                                && !h.stop.load(Ordering::Acquire)
                                && control_media.strong_count() > 0
                            {
                                thread::sleep(
                                    Duration::from_millis(100)
                                        .min(deadline.saturating_duration_since(Instant::now())),
                                );
                            }
                        }
                    }
                }
            })?;
        Ok(m)
    }
    pub fn start(self: &Arc<Self>, h: Shared, s: Arc<Session>) {
        // Wake an idle control worker parked on infinite wait so unattended-session
        // tracking starts immediately for this session.
        let _ = self.control_wake.send(&[1]);
        // Raised first, so a session that ends at once can't end before it started.
        h.session_webhook("session.started", &s);
        let result = self.spawn_session(&h, &s);
        if let Err(e) = result {
            let reason = format!("the stream could not start: {e:#}");
            h.sessions.lock().unwrap().fail_start(&s, reason);
            h.record_failure(&s);
            h.record_session(
                &s,
                butterpollo_session::session_history::REASON_START_FAILED,
            );
            tracing::error!(error=%e,"could not start session worker");
            h.session_webhook("session.ended", &s);
        }
    }
    pub(super) fn switch_scope(
        h: &Shared,
        s: &Session,
        c: &Config,
        prepared: &crate::display_session::Ready,
    ) -> Option<String> {
        (s.launch.role == Role::Stream
            && s.launch.nucleus.is_none()
            && !prepared.is_game_window()
            && !butterpollo_session::background::enabled(c))
        .then(|| {
            // Virtual displays are keyed by their lease identity so streams sharing one
            // virtual display (shared mode, Stream here too on a running game, or guests)
            // share one capture worker and direct driver frame push instead of colliding on
            // the exclusive frame ring, while independent per-client displays stay isolated.
            if let Some(identity) = prepared.display_identity() {
                identity.to_owned()
            } else if s.launch.guest().is_some() {
                h.current_app
                    .lock()
                    .unwrap()
                    .as_ref()
                    .filter(|app| !app.background)
                    .map(|app| butterpollo_session::state::device_uuid(&app.owner).to_owned())
                    .filter(|uuid| !uuid.is_empty())
                    .unwrap_or_else(|| s.launch.id.clone())
            } else {
                s.launch.client.uuid.clone()
            }
        })
    }
    /// Whether session `s` owns monitor-switching authority for its bound switch scope.
    /// Non-joined streams (standalone, per-client Desktop, shared virtual displays) and a
    /// returning owner reattaching to the live display of its own running app keep authority;
    /// guests and non-owner joined streams follow the scope's override without steering it.
    pub(super) fn is_monitor_switch_owner(
        h: &Shared,
        s: &Session,
        prepared: &crate::display_session::Ready,
    ) -> bool {
        if s.launch.guest().is_some() {
            return false;
        }
        if !prepared.is_joined() {
            return true;
        }
        h.current_app.lock().unwrap().as_ref().is_some_and(|app| {
            !app.background
                && !app.owner.is_empty()
                && butterpollo_session::state::device_uuid(&app.owner) == s.launch.client.uuid
        })
    }
    fn open_session_capture<'a>(
        &self,
        h: &Shared,
        s: &Arc<Session>,
        c: &Config,
        prepared: &Arc<crate::display_session::Ready>,
        latest: &'a mut Option<Arc<Source>>,
    ) -> Result<(&'a mut Arc<Source>, Arc<capture::Consumer>)> {
        let switch_scope = Self::switch_scope(h, s, c, prepared);
        let latest = latest.insert(self.capture(
            s.config.hdr,
            c,
            butterpollo_media_policy::framegen::Rate(s.config.fps_millihz()),
            &s.launch.id,
            switch_scope,
            prepared.clone(),
        )?);
        *s.capture_warnings.write().unwrap() = latest.warnings.clone();
        let capture_wake = latest.subscribe(Arc::downgrade(s))?;
        capture_wake.wake_on_recovery(s);
        Ok((latest, capture_wake))
    }
    fn configure_encoder(
        &self,
        s: &Session,
        c: &Config,
        first: &GpuImage,
        prepared: &crate::display_session::Ready,
        encoder: &mut Option<Encoder>,
        rtx_hdr_peak: Option<u16>,
    ) -> Result<()> {
        let stream = s.effective_config();
        let started = Instant::now();
        let created = wb::new_encoder_gpu(&stream, first, c, &s.launch.warnings, true)?;
        // Tells a slow first stream after a host start apart: the conversion's shaders, or the
        // driver's session.
        let total = started.elapsed();
        let conversion = created.conversion_setup();
        tracing::info!(
            encoder = created.backend(),
            total_ms = total.as_millis() as u64,
            conversion_setup_ms = conversion.map(|time| time.as_millis() as u64),
            session_open_ms = conversion.map(|time| total.saturating_sub(time).as_millis() as u64),
            "encoder startup timing"
        );
        *encoder = Some(created);
        *s.encoder.write().unwrap() = encoder.as_ref().unwrap().backend().into();
        let source_refresh_hz =
            butterpollo_win_display::display::mode(&first.gpu.display.display_name)
                .ok()
                .map(|mode| mode.dmDisplayFrequency);
        let requested_capture = prepared.capture();
        let requested_encoder = config::encoder_setting(c);
        tracing::info!(
            width = stream.width,
            height = stream.height,
            display_width = stream.display_size().0,
            display_height = stream.display_size().1,
            capped = stream.capped(),
            fps = f64::from(stream.fps_millihz()) / 1000.,
            requested_fps = stream.fps,
            bitrate_kbps = s.bitrate.load(Ordering::Relaxed),
            configured_bitrate_kbps = stream.configured_bitrate_kbps,
            codec = stream.codec,
            hdr = stream.hdr,
            ten_bit = stream.ten_bit(),
            full_range = stream.full_range(),
            color_matrix = stream.color_matrix(),
            vrr = stream.vrr_low_latency,
            packet_size = stream.packet_size,
            pyrowave_records = stream.pyrowave_records,
            pyrowave_row_order = stream.pyrowave_row_order,
            requested_capture = %requested_capture,
            requested_encoder,
            encoder = encoder.as_ref().unwrap().backend(),
            adapter = %first.gpu.display.adapter,
            source_width = first.width,
            source_height = first.height,
            source_refresh_hz,
            source_pixel = ?first.pixel,
            "stream configured"
        );
        if stream.chroma_packing != 0 {
            let (coded_width, coded_height) = stream.coded_size();
            tracing::info!(
                packing_version = stream.chroma_packing,
                codec = stream.codec,
                coded_width,
                coded_height,
                bit_depth = if stream.ten_bit() { 10 } else { 8 },
                "packed 4:4:4 stream"
            );
        }
        // The same floor link-rate adaptation stops at, measured on the project's test scenes.
        // Whole frames per second, as the client's minimum is, so 59.94 compares as 60.
        let minimum = butterpollo_media_policy::link_rate::pyrowave_floor_kbps(&stream);
        let recommended = butterpollo_media_policy::link_rate::pyrowave_recommended_kbps(&stream);
        let bitrate = s.bitrate.load(Ordering::Relaxed);
        if stream.codec == 3 && bitrate < minimum {
            tracing::warn!(
                bitrate_kbps = bitrate,
                minimum_kbps = minimum,
                recommended_kbps = recommended,
                "PyroWave bitrate is below the level where the project's test scenes kept detail; text and textures may lose detail. Raise the bitrate in Moonlight with network headroom, lower the resolution or frame rate, or use HEVC or AV1"
            );
        } else if stream.codec == 3 && bitrate < recommended {
            tracing::warn!(
                bitrate_kbps = bitrate,
                minimum_kbps = minimum,
                recommended_kbps = recommended,
                "PyroWave bitrate is below recommended: text and textures may lose detail. Quality depends on the picture; raise the bitrate in Moonlight with network headroom, or use HEVC or AV1"
            );
        }
        // HDR metadata describes the captured source, independent of receiver
        // brightness. RTX HDR's picture is generated at its own peak, not the
        // SDR monitor's; its enhancer reports that peak once it has run on `first`.
        let mut display_metadata = first.gpu.hdr_metadata();
        if let Some(peak) = rtx_hdr_peak {
            display_metadata = display_metadata.generated(peak);
        }
        let metadata = self.set_display_hdr_metadata(s, display_metadata);
        if let Some(encoder) = encoder.as_mut() {
            encoder.set_hdr_metadata(metadata);
            encoder.set_hdr_target(s.hdr_target_nits());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
