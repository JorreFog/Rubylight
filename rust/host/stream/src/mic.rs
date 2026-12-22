//! Client microphones (`butterpollo_session::mic` has the wire format). One
//! receiver serves every session on the microphone port. The client
//! speaking is decoded as its packets arrive and played into Steam
//! Streaming Microphone by a render thread that runs only while it speaks;
//! a second client is heard once the first has been quiet for a second.
use crate::state::{Session, Shared};
use anyhow::{Context, Result};
use butterpollo_config::config::Config;
use butterpollo_crypto::aead_media::{MIC_FLAG_AEAD, MediaSuite, MicAeadOpener};
use butterpollo_media_policy::packet::{CbcKey, mic_open_into, mic_open_single_into};
use butterpollo_session::mic::{self, Arrival, Playout, Sequencer};
use butterpollo_win_graphics::capture::{ComGuard, Priority};
use butterpollo_win_io::{audio::OpusDecoder, audio_route, mic::Render};
use std::{
    net::UdpSocket,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// Packets accepted for a session and refused, for tests and diagnostics.
#[derive(Default)]
pub struct Counters {
    pub accepted: AtomicU64,
    pub refused: AtomicU64,
}
/// A speaker that sends nothing for this long has stopped; its render
/// thread ends and the device is released.
const IDLE: Duration = Duration::from_secs(3);
/// Another client takes the microphone once the speaker has been quiet this long.
const HANDOVER: Duration = Duration::from_secs(1);
/// The stream warning of a device whose microphone waits for another's; `/session` tells
/// that device too ([`busy_for`]).
const MIC_BUSY_WARNING: &str = "microphone_busy";

/// Whether `client`'s microphone waits for another device's: one of its live sessions has
/// the busy warning. It clears once its microphone plays, or a few seconds after it last
/// waited.
pub fn busy_for(h: &Shared, client: &str) -> bool {
    h.sessions.lock().unwrap().active.values().any(|s| {
        !s.stopping()
            && s.launch.client.uuid == client
            && s.launch
                .warnings
                .snapshot()
                .iter()
                .any(|w| w.code == MIC_BUSY_WARNING)
    })
}
/// Wait before opening Steam Streaming Microphone again after a failure.
const RETRY: Duration = Duration::from_secs(5);
const WARNING: &str = "microphone";
const ROUTING_WARNING: &str = "microphone_default";
const FORMAT_WARNING: &str = "microphone_format";
const GAIN_WARNING: &str = "microphone_gain";

pub fn spawn(h: Shared, socket: UdpSocket) -> Result<Arc<Counters>> {
    spawn_with_wake(h, socket, None, None)
}

/// Like [`spawn`], parking with zero idle wakeups on `wake` when neither a
/// speaker nor a party voice talker is active; woken immediately by incoming
/// microphone packets or host/media shutdown (`stop_flag` + `wake`).
pub(crate) fn spawn_with_wake(
    h: Shared,
    socket: UdpSocket,
    wake: Option<UdpSocket>,
    stop_flag: Option<Arc<AtomicBool>>,
) -> Result<Arc<Counters>> {
    // The shared UDP factory is nonblocking, which bypasses the receive timeout.
    socket.set_nonblocking(false)?;
    socket.set_read_timeout(Some(Duration::from_millis(250)))?;
    let directory = exe_directory(std::env::current_exe())?;
    let counters = Arc::new(Counters::default());
    let receiver_counters = counters.clone();
    thread::Builder::new()
        .name("microphone".into())
        .spawn(move || {
            Receiver::new(h, receiver_counters, directory).run(
                &socket,
                wake.as_ref(),
                stop_flag.as_deref(),
            )
        })?;
    Ok(counters)
}

/// The folder of the host's executable, where libopus is: a host that cannot
/// find itself has no decoder, which is an error rather than an empty folder.
fn exe_directory(exe: std::io::Result<PathBuf>) -> Result<PathBuf> {
    let exe = exe.context("the host's executable could not be found for the Opus decoder")?;
    exe.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Into::into)
        .with_context(|| format!("the host's executable {} has no folder", exe.display()))
}

#[derive(Default)]
struct Stats {
    packets: u64,
    concealed: u64,
    recovered: u64,
    late: u64,
    damaged: u64,
}
struct Speaker {
    session: Arc<Session>,
    sequencer: Sequencer,
    heard: Instant,
    started: Instant,
    stats: Stats,
    /// How evenly its packets arrive, for the log.
    gaps: butterpollo_media_policy::arrival_gaps::ArrivalGaps,
}
/// The last session a microphone packet matched, tried before the full lookup.
struct Cached {
    /// Weak, so an ended session is dropped rather than held alive here.
    session: Weak<Session>,
    /// The session's pre-expanded AES-128-CBC key and key id.
    cbc: CbcKey,
    key_id: u32,
    single_pkcs7: bool,
}

fn open_packet<'a>(
    cbc: &CbcKey,
    key_id: u32,
    single_pkcs7: bool,
    packet: &mic::Packet<'_>,
    out: &'a mut Vec<u8>,
) -> Result<&'a [u8]> {
    if single_pkcs7 {
        mic_open_single_into(cbc, key_id, packet, out)
    } else {
        mic_open_into(cbc, key_id, packet, out)
    }
}
struct Receiver {
    h: Shared,
    counters: Arc<Counters>,
    /// Off in the GPU-free reconnect tests, which only count packets.
    native: bool,
    directory: PathBuf,
    speaker: Option<Speaker>,
    /// Per-session pre-expanded AES-128-CBC keys for legacy microphone packets.
    cbc_openers: std::collections::HashMap<String, Cached>,
    /// Launch id of the last CBC session a packet matched, tried first before scanning
    /// other cached openers or locking `h.sessions`.
    cached_cbc: Option<String>,
    /// Per-session AEAD openers with sliding replay windows for `x-rl-audio.aead:1` sessions.
    aead_openers: std::collections::HashMap<String, (Weak<Session>, MicAeadOpener)>,
    /// Launch id of the last AEAD session a packet matched, tried first before scanning
    /// other cached openers or locking `h.sessions`.
    cached_aead: Option<String>,
    /// Shared with the render thread, which conceals dry spells with it.
    /// Lock order: the decoder before the playout, on both threads.
    decoder: Arc<Mutex<Option<OpusDecoder>>>,
    playout: Arc<Mutex<Playout>>,
    output: Output,
    party_tap: party_tap::PartyTap,
    opus: Vec<u8>,
    pcm: Vec<f32>,
}
impl Receiver {
    fn new(h: Shared, counters: Arc<Counters>, directory: PathBuf) -> Self {
        #[cfg(any(test, feature = "test-support"))]
        let native = h.reconnect_fixture().is_none();
        #[cfg(not(any(test, feature = "test-support")))]
        let native = true;
        Self {
            h,
            counters,
            native,
            directory,
            speaker: None,
            cbc_openers: std::collections::HashMap::new(),
            cached_cbc: None,
            aead_openers: std::collections::HashMap::new(),
            cached_aead: None,
            decoder: Default::default(),
            playout: Default::default(),
            output: Output::default(),
            party_tap: Default::default(),
            opus: Vec::new(),
            pcm: Vec::new(),
        }
    }
    fn run(mut self, socket: &UdpSocket, wake: Option<&UdpSocket>, stop_flag: Option<&AtomicBool>) {
        use butterpollo_win_io::os::io::AsRawSocket;
        let mut datagram = [0; 2048];
        let mut failures = 0u32;
        let raw_socket = socket.as_raw_socket();
        let raw_wake = wake.map(AsRawSocket::as_raw_socket);
        let stopped = |h: &Shared, flag: Option<&AtomicBool>| {
            h.stop.load(Ordering::Acquire) || flag.is_some_and(|f| f.load(Ordering::Acquire))
        };
        while !stopped(&self.h, stop_flag) {
            let should_recv = if let (Some(wake_rx), Some(raw_wake)) = (wake, raw_wake) {
                let active = self.speaker.is_some()
                    || self.party_tap.has_talkers()
                    || self.h.party_audio.has_pending_vad_broadcast();
                let timeout = if active { 250 } else { -1 };
                match butterpollo_win_io::net::wait_readable_many([raw_socket, raw_wake], timeout) {
                    Ok([sock_ready, wake_ready]) => {
                        if wake_ready {
                            while wake_rx.recv(&mut [0]).is_ok() {}
                        }
                        if stopped(&self.h, stop_flag) {
                            break;
                        }
                        sock_ready
                    }
                    Err(e) => {
                        failures += 1;
                        if failures == 1 {
                            tracing::warn!(error = %e, "microphone wait failed");
                        }
                        thread::sleep(Duration::from_millis(10));
                        false
                    }
                }
            } else {
                true
            };
            if should_recv {
                match socket.recv_from(&mut datagram) {
                    Ok((n, peer)) => {
                        failures = 0;
                        self.receive(&datagram[..n], peer.ip().to_canonical());
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    // Windows reports an ICMP port unreachable for an earlier
                    // datagram as a reset on the next receive; nothing is lost.
                    Err(e) if butterpollo_win_io::net::datagram_lost(&e) => {}
                    Err(e) => {
                        failures += 1;
                        if failures == 1 {
                            tracing::warn!(error = %e, "microphone receive failed");
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                }
            }
            if self
                .speaker
                .as_ref()
                .is_some_and(|s| s.heard.elapsed() > IDLE || s.session.stopping())
            {
                self.finish();
            }
            self.party_tap.sweep(&self.h);
        }
        self.finish();
    }
    /// The session `packet` belongs to and its Opus payload, trying the last
    /// session a packet matched and any other live cached opener before locking
    /// `h.sessions`: cached CBC keys avoid re-expanding AES schedules on every
    /// packet even when concurrent clients alternate on the same port/IP.
    fn resolve(
        &mut self,
        packet: &mic::Packet<'_>,
        peer: std::net::IpAddr,
    ) -> Option<Arc<Session>> {
        // Fast path 1: try the last matched CBC session without locking `h.sessions`.
        if let Some(cached_id) = self.cached_cbc.as_deref()
            && let Some(cached) = self.cbc_openers.get(cached_id)
            && let Some(session) = cached.session.upgrade()
            && session.config.mic
            && !session.config.audio_aead
            && !session.stopping()
            && session.client_ip() == peer
            && cached.key_id == session.launch.key_id
            && cached.single_pkcs7 == session.config.mic_single_pkcs7
            && open_packet(
                &cached.cbc,
                cached.key_id,
                cached.single_pkcs7,
                packet,
                &mut self.opus,
            )
            .is_ok()
        {
            return Some(session);
        }
        // Fast path 2: try any other live cached CBC opener for `peer` without locking.
        let mut matched = None;
        for (id, cached) in &self.cbc_openers {
            if self.cached_cbc.as_deref() == Some(id.as_str()) {
                continue;
            }
            let Some(session) = cached.session.upgrade() else {
                continue;
            };
            if session.config.mic
                && !session.config.audio_aead
                && !session.stopping()
                && session.client_ip() == peer
                && cached.key_id == session.launch.key_id
                && cached.single_pkcs7 == session.config.mic_single_pkcs7
                && open_packet(
                    &cached.cbc,
                    cached.key_id,
                    cached.single_pkcs7,
                    packet,
                    &mut self.opus,
                )
                .is_ok()
            {
                matched = Some(session);
                break;
            }
        }
        if let Some(session) = matched {
            let slot = self.cached_cbc.get_or_insert_with(String::new);
            slot.clear();
            slot.push_str(&session.launch.id);
            return Some(session);
        }
        // Slow path: prune dead/stopping openers and inspect active sessions in `h.sessions`.
        self.cbc_openers
            .retain(|_, cached| cached.session.upgrade().is_some_and(|s| !s.stopping()));
        if self
            .cached_cbc
            .as_deref()
            .is_some_and(|id| !self.cbc_openers.contains_key(id))
        {
            self.cached_cbc = None;
        }
        let candidates: Vec<_> = self
            .h
            .sessions
            .lock()
            .unwrap()
            .active
            .values()
            .filter(|s| {
                s.config.mic && !s.config.audio_aead && s.client_ip() == peer && !s.stopping()
            })
            .cloned()
            .collect();
        for session in candidates {
            let entry = self
                .cbc_openers
                .entry(session.launch.id.clone())
                .or_insert_with(|| Cached {
                    session: Arc::downgrade(&session),
                    cbc: CbcKey::new(&session.launch.key),
                    key_id: session.launch.key_id,
                    single_pkcs7: session.config.mic_single_pkcs7,
                });
            if !entry
                .session
                .upgrade()
                .is_some_and(|existing| Arc::ptr_eq(&existing, &session))
                || entry.key_id != session.launch.key_id
                || entry.single_pkcs7 != session.config.mic_single_pkcs7
            {
                *entry = Cached {
                    session: Arc::downgrade(&session),
                    cbc: CbcKey::new(&session.launch.key),
                    key_id: session.launch.key_id,
                    single_pkcs7: session.config.mic_single_pkcs7,
                };
            }
            if open_packet(
                &entry.cbc,
                entry.key_id,
                entry.single_pkcs7,
                packet,
                &mut self.opus,
            )
            .is_ok()
            {
                self.cached_cbc = Some(session.launch.id.clone());
                return Some(session);
            }
        }
        None
    }

    fn resolve_aead(
        &mut self,
        datagram: &[u8],
        peer: std::net::IpAddr,
    ) -> Option<(Arc<Session>, u16)> {
        // Fast path 1: try the last matched AEAD session without locking `h.sessions` or allocating.
        if let Some(cached_id) = self.cached_aead.as_deref()
            && let Some((weak, opener)) = self.aead_openers.get_mut(cached_id)
            && let Some(session) = weak.upgrade()
            && session.config.mic
            && session.config.audio_aead
            && !session.stopping()
            && session.client_ip() == peer
            && let Ok((seq64, _ts, _plain)) = opener.open_opus(datagram, &mut self.opus)
        {
            return Some((session, seq64 as u16));
        }
        // Fast path 2: try any other live cached AEAD opener for `peer` (e.g. concurrent party talkers).
        let mut matched = None;
        for (id, (weak, opener)) in &mut self.aead_openers {
            if self.cached_aead.as_deref() == Some(id.as_str()) {
                continue;
            }
            let Some(session) = weak.upgrade() else {
                continue;
            };
            if session.config.mic
                && session.config.audio_aead
                && !session.stopping()
                && session.client_ip() == peer
                && let Ok((seq64, _ts, _plain)) = opener.open_opus(datagram, &mut self.opus)
            {
                matched = Some((session, seq64 as u16));
                break;
            }
        }
        if let Some((session, seq)) = matched {
            let slot = self.cached_aead.get_or_insert_with(String::new);
            slot.clear();
            slot.push_str(&session.launch.id);
            return Some((session, seq));
        }
        // Slow path: prune dead/stopping openers and look up active AEAD sessions from `h.sessions`.
        self.aead_openers
            .retain(|_, (weak, _)| weak.upgrade().is_some_and(|s| !s.stopping()));
        if self
            .cached_aead
            .as_deref()
            .is_some_and(|id| !self.aead_openers.contains_key(id))
        {
            self.cached_aead = None;
        }
        let candidates: Vec<_> = self
            .h
            .sessions
            .lock()
            .unwrap()
            .active
            .values()
            .filter(|s| {
                s.config.mic && s.config.audio_aead && s.client_ip() == peer && !s.stopping()
            })
            .cloned()
            .collect();
        for session in candidates {
            let suite = if session.config.uses_chacha20() {
                MediaSuite::ChaCha20Poly1305
            } else {
                MediaSuite::Aes128Gcm
            };
            let entry = self
                .aead_openers
                .entry(session.launch.id.clone())
                .or_insert_with(|| {
                    (
                        Arc::downgrade(&session),
                        MicAeadOpener::new(suite, &session.launch.key, session.launch.key_id),
                    )
                });
            if !entry
                .0
                .upgrade()
                .is_some_and(|existing| Arc::ptr_eq(&existing, &session))
            {
                *entry = (
                    Arc::downgrade(&session),
                    MicAeadOpener::new(suite, &session.launch.key, session.launch.key_id),
                );
            }
            if let Ok((seq64, _ts, _plain)) = entry.1.open_opus(datagram, &mut self.opus) {
                self.cached_aead = Some(session.launch.id.clone());
                return Some((session, seq64 as u16));
            }
        }
        None
    }

    fn receive(&mut self, datagram: &[u8], peer: std::net::IpAddr) {
        let (session, sequence) = if datagram.first().is_some_and(|&f| f & MIC_FLAG_AEAD != 0) {
            let Some((session, seq)) = self.resolve_aead(datagram, peer) else {
                self.counters.refused.fetch_add(1, Ordering::Relaxed);
                return;
            };
            (session, seq)
        } else {
            let Some(packet) = mic::parse(datagram) else {
                return;
            };
            let Some(session) = self.resolve(&packet, peer) else {
                self.counters.refused.fetch_add(1, Ordering::Relaxed);
                return;
            };
            (session, packet.sequence)
        };
        // Feed every authenticated party participant's voice into its lock-free slot ring
        // before single-speaker Windows virtual-mic handover refusal.
        self.party_tap.on_packet(
            &self.h,
            &self.directory,
            self.native,
            &session,
            sequence,
            &self.opus,
        );
        // A guest's microphone plays on the PC only with its keyboard-and-mouse permission.
        if !self.h.device_guests.full_access(&session) {
            self.counters.refused.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if !self
            .speaker
            .as_ref()
            .is_some_and(|s| Arc::ptr_eq(&s.session, &session))
        {
            if let Some(speaker) = self
                .speaker
                .as_ref()
                .filter(|s| s.heard.elapsed() < HANDOVER)
            {
                // One microphone plays at a time; this one waits until the other goes quiet.
                self.counters.refused.fetch_add(1, Ordering::Relaxed);
                // On the waiting device's stream card and in the log, while it lasts.
                session.launch.warnings.event(
                    MIC_BUSY_WARNING,
                    format!(
                        "This device's microphone is not played while {}'s is; it plays once that one stops.",
                        speaker.session.launch.client.name
                    ),
                    HANDOVER * 5,
                );
                return;
            }
            self.finish();
            session.launch.warnings.clear(MIC_BUSY_WARNING);
            tracing::info!(client = %session.launch.client.name, "microphone started");
            self.speaker = Some(Speaker {
                session,
                sequencer: Sequencer::default(),
                heard: Instant::now(),
                started: Instant::now(),
                stats: Stats::default(),
                gaps: Default::default(),
            });
        }
        self.counters.accepted.fetch_add(1, Ordering::Relaxed);
        let speaker = self.speaker.as_mut().unwrap();
        speaker.heard = Instant::now();
        speaker.stats.packets += 1;
        if let Some(window) = speaker.gaps.note(speaker.heard) {
            tracing::info!(
                client = %speaker.session.launch.client.name,
                packets = window.arrivals,
                gaps_25_50 = window.gaps_25_50,
                gaps_50_plus = window.gaps_50_plus,
                pauses = window.pauses,
                max_gap_ms = window.max_gap_ms,
                "microphone arrivals"
            );
        }
        let arrival = speaker.sequencer.arrive(sequence);
        if arrival == Arrival::Late {
            speaker.stats.late += 1;
            return;
        }
        if !self.native {
            return;
        }
        let mut decoder = self.decoder.lock().unwrap();
        if decoder.is_none() {
            match OpusDecoder::new(&self.directory) {
                Ok(opened) => *decoder = Some(opened),
                Err(error) => {
                    speaker.session.launch.warnings.set(
                        WARNING,
                        format!("Microphone unavailable: the Opus decoder could not be loaded ({error:#}). Reinstall Rubylight."),
                    );
                    return;
                }
            }
        }
        self.pcm.clear();
        let packet_frames = decode_packet(
            decoder.as_mut().unwrap(),
            arrival,
            &self.opus,
            &mut self.pcm,
            &mut speaker.stats,
        );
        // Still holding the decoder: no concealment runs between this
        // packet's decoding and its audio reaching the queue.
        self.playout
            .lock()
            .unwrap()
            .push_batch(&self.pcm, packet_frames);
        drop(decoder);
        let session = speaker.session.clone();
        self.output
            .ensure(&self.h, &session, &self.decoder, &self.playout);
    }
    fn finish(&mut self) {
        let Some(speaker) = self.speaker.take() else {
            return;
        };
        self.output.stop(&speaker.session);
        let (trimmed, underruns, underrun, filled, conceal_failed) = {
            let mut playout = self.playout.lock().unwrap();
            let counts = (
                playout.trimmed,
                playout.underruns,
                playout.underrun_samples,
                playout.concealed_samples,
                playout.conceal_failed,
            );
            playout.clear();
            counts
        };
        let s = &speaker.stats;
        tracing::info!(
            client = %speaker.session.launch.client.name,
            seconds = speaker.started.elapsed().as_secs(),
            packets = s.packets,
            concealed = s.concealed,
            recovered = s.recovered,
            late = s.late,
            damaged = s.damaged,
            trimmed_ms = trimmed * 1000 / mic::RATE as u64,
            underruns,
            underrun_ms = underrun * 1000 / mic::RATE as u64,
            underrun_concealed_ms = filled * 1000 / mic::RATE as u64,
            conceal_failed,
            "microphone stopped"
        );
    }
}

fn decode_packet(
    decoder: &mut OpusDecoder,
    arrival: Arrival,
    opus: &[u8],
    pcm: &mut Vec<f32>,
    stats: &mut Stats,
) -> usize {
    let conceal = |decoder: &mut OpusDecoder, pcm: &mut Vec<f32>, stats: &mut Stats| match decoder
        .decode(None, false, pcm)
    {
        Ok(frames) => {
            stats.concealed += 1;
            frames
        }
        Err(_) => 0,
    };
    match arrival {
        Arrival::Restart => decoder.reset(),
        Arrival::AfterLoss { missing } => {
            for _ in 1..missing {
                conceal(decoder, pcm, stats);
            }
            if decoder.decode(Some(opus), true, pcm).is_ok() {
                stats.recovered += 1;
            } else {
                conceal(decoder, pcm, stats);
            }
        }
        Arrival::Next => {}
        Arrival::Late => return 0,
    }
    match decoder.decode(Some(opus), false, pcm) {
        Ok(frames) => frames,
        Err(_) => {
            // The sequencer has consumed this packet. The next packet will be
            // in order, so conceal this one now to preserve the playout clock.
            stats.damaged += 1;
            conceal(decoder, pcm, stats)
        }
    }
}

/// The render thread and what it plays.
#[derive(Default)]
struct Output {
    thread: Option<(Arc<AtomicBool>, thread::JoinHandle<Result<()>>)>,
    /// A stopped render thread still installing or opening the device. The
    /// next one starts once it has gone, so they never share the device.
    stopping: Option<thread::JoinHandle<Result<()>>>,
    /// Set by the render thread once Steam Streaming Microphone is open.
    opened: Arc<AtomicBool>,
    retry: Option<Instant>,
}
impl Output {
    fn ensure(
        &mut self,
        h: &Shared,
        session: &Arc<Session>,
        decoder: &Arc<Mutex<Option<OpusDecoder>>>,
        playout: &Arc<Mutex<Playout>>,
    ) {
        if !self.stopped() {
            return;
        }
        if self.opened.swap(false, Ordering::AcqRel) {
            session.launch.warnings.clear(WARNING);
        }
        if self
            .thread
            .as_ref()
            .is_some_and(|(_, thread)| !thread.is_finished())
        {
            return;
        }
        if let Some((_, thread)) = self.thread.take() {
            Self::report(session, thread.join());
            self.retry = Some(Instant::now() + RETRY);
        }
        if self.retry.is_some_and(|at| Instant::now() < at) {
            return;
        }
        let config = h.config.read().unwrap().clone();
        let directory = h.directory.clone();
        let warnings = session.launch.warnings.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let decoder = decoder.clone();
        let playout = playout.clone();
        let thread_stop = stop.clone();
        let opened = self.opened.clone();
        match thread::Builder::new()
            .name("microphone render".into())
            .spawn(move || {
                render(
                    &config,
                    &directory,
                    &decoder,
                    &playout,
                    &thread_stop,
                    &opened,
                    &warnings,
                )
            }) {
            Ok(thread) => self.thread = Some((stop, thread)),
            Err(error) => {
                tracing::warn!(%error, "microphone render thread could not start");
                self.retry = Some(Instant::now() + RETRY);
            }
        }
    }
    fn stop(&mut self, session: &Arc<Session>) {
        if let Some(result) = self.retire() {
            Self::report(session, result);
        }
        self.retry = None;
        session.launch.warnings.clear(ROUTING_WARNING);
        session.launch.warnings.clear(FORMAT_WARNING);
        session.launch.warnings.clear(GAIN_WARNING);
    }
    /// Stops the render thread without waiting for one still installing or
    /// opening the device: that would hold up the receiver, and with it every
    /// other session's microphone packets. Its result, if it has ended.
    fn retire(&mut self) -> Option<thread::Result<Result<()>>> {
        let (stop, thread) = self.thread.take()?;
        stop.store(true, Ordering::Release);
        // A late "opened" from it must not clear the next session's warning.
        self.opened = Arc::default();
        if thread.is_finished() {
            return Some(thread.join());
        }
        self.stopping = Some(thread);
        None
    }
    /// Whether no stopped render thread is still running.
    fn stopped(&mut self) -> bool {
        let Some(thread) = self.stopping.take_if(|thread| thread.is_finished()) else {
            return self.stopping.is_none();
        };
        match thread.join() {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(error = %format!("{error:#}"), "stopped microphone output failed")
            }
            Err(_) => tracing::warn!("stopped microphone render thread panicked"),
        }
        true
    }
    fn report(session: &Arc<Session>, result: thread::Result<Result<()>>) {
        let error = match result {
            Ok(Ok(())) => return,
            Ok(Err(error)) => format!("{error:#}"),
            Err(_) => "the render thread panicked".into(),
        };
        tracing::warn!(%error, "microphone output failed");
        session
            .launch
            .warnings
            .set(WARNING, format!("Microphone unavailable: {error}"));
    }
}

impl Drop for Output {
    /// At shutdown or unwind, signal and join both an active and a retiring
    /// render thread so neither leaks holding `MicrophoneRoute` defaults.
    fn drop(&mut self) {
        if let Some((stop, thread)) = self.thread.take() {
            stop.store(true, Ordering::Release);
            let _ = thread.join();
        }
        if let Some(thread) = self.stopping.take() {
            let _ = thread.join();
        }
    }
}

fn render(
    config: &Config,
    directory: &std::path::Path,
    decoder: &Mutex<Option<OpusDecoder>>,
    playout: &Mutex<Playout>,
    stop: &AtomicBool,
    opened: &AtomicBool,
    warnings: &butterpollo_session::session::Warnings,
) -> Result<()> {
    let _com = ComGuard::new()?;
    let _priority = Priority::input();
    let endpoint = endpoint(config)?;
    // Stopped while installing: neither open the device nor move the defaults.
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    // Before opening: the driver copies samples between its sides unconverted.
    match audio_route::match_steam_microphone_format(&endpoint) {
        Ok(formats) => {
            warnings.clear(FORMAT_WARNING);
            tracing::info!(
                playback_before = %formats.before,
                playback = %formats.after,
                recording = %formats.recording,
                changed = formats.changed(),
                "Steam Streaming Microphone formats"
            );
        }
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "Steam Streaming Microphone formats could not be matched; the microphone may sound distorted");
            // Output::stop has cleared the warning already when this thread was retired meanwhile.
            if !stop.load(Ordering::Acquire) {
                warnings.set(FORMAT_WARNING, format!("Microphone may sound distorted: Steam Streaming Microphone's playback format could not be matched to its recording format ({error:#}). Give both the same format in Windows' Sound settings."));
            }
        }
    }
    let mut render = Render::open(&endpoint)?;
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let _route = match audio_route::MicrophoneRoute::acquire(directory) {
        Ok(route) => {
            warnings.clear(ROUTING_WARNING);
            Some(route)
        }
        Err(error) => {
            tracing::warn!(%error, "client microphone could not become the default; forwarding continues");
            warnings.set(ROUTING_WARNING, format!("Microphone is forwarding, but Windows could not select it automatically ({error:#}). Select Microphone (Steam Streaming Microphone) in your app."));
            None
        }
    };
    opened.store(true, Ordering::Release);
    // The level checks are calls into Windows' audio service, which can
    // stall: they run beside the render loop, never in it.
    struct DoneGuard<'a>(&'a (Mutex<bool>, Condvar));
    impl Drop for DoneGuard<'_> {
        fn drop(&mut self) {
            *self.0.0.lock().unwrap() = true;
            self.0.1.notify_all();
        }
    }
    let done = (Mutex::new(false), Condvar::new());
    thread::scope(|scope| {
        thread::Builder::new()
            .name("microphone level".into())
            .spawn_scoped(scope, || keep_gain(warnings, stop, &done))
            .map_err(|error| tracing::warn!(%error, "microphone level thread could not start"))
            .ok();
        let _done_guard = DoneGuard(&done);
        let mut warned = None;
        while !stop.load(Ordering::Acquire) {
            render.wait(Duration::from_millis(50));
            // A dry spell plays the decoder's concealment, not silence.
            // The playout is locked for the pull only, and the decoder
            // only inside it, without waiting.
            render.fill_concealing(playout, &mut |out| {
                conceal_frame(decoder, out, &mut warned, Instant::now())
            })?;
        }
        Ok(())
    })
}
/// How often a failing concealment is logged.
const CONCEAL_WARNING: Duration = Duration::from_secs(10);
/// One concealed frame from the receiver's decoder for the render thread's
/// playout ([`mic::Conceal`]). The render thread runs at raised priority and
/// must not wait on the receiver: while the receiver holds the decoder it is
/// queueing a packet, which ends the dry spell anyway, so a busy decoder
/// gives nothing this wake-up. A failure is logged at most once every
/// `CONCEAL_WARNING` (`warned`: the last time) and counted by the playout.
fn conceal_frame(
    decoder: &Mutex<Option<OpusDecoder>>,
    out: &mut Vec<f32>,
    warned: &mut Option<Instant>,
    now: Instant,
) -> std::result::Result<usize, ()> {
    let Ok(mut decoder) = decoder.try_lock() else {
        return Ok(0);
    };
    let Some(decoder) = decoder.as_mut() else {
        return Ok(0);
    };
    decoder.decode(None, false, out).map_err(|error| {
        if warning_due(warned, now) {
            tracing::warn!(error = %format!("{error:#}"), "microphone underrun could not be concealed; playing silence");
        }
    })
}
/// Whether a concealment failure at `now` is logged; each logged one
/// silences the next `CONCEAL_WARNING`.
fn warning_due(warned: &mut Option<Instant>, now: Instant) -> bool {
    let due = warned.is_none_or(|at| now.saturating_duration_since(at) >= CONCEAL_WARNING);
    if due {
        *warned = Some(now);
    }
    due
}
/// Waits until `done` or `stop` is signaled, or `wait` elapses; returns `true` when stopped.
fn wait_gain_step(done: &(Mutex<bool>, Condvar), stop: &AtomicBool, wait: Duration) -> bool {
    if stop.load(Ordering::Acquire) {
        return true;
    }
    let guard = done.0.lock().unwrap();
    let (guard, _) = done
        .1
        .wait_timeout_while(guard, wait, |finished| {
            !*finished && !stop.load(Ordering::Acquire)
        })
        .unwrap();
    *guard || stop.load(Ordering::Acquire)
}

/// The level thread: `GainCap` until disabled or the render thread stops.
fn keep_gain(
    warnings: &butterpollo_session::session::Warnings,
    stop: &AtomicBool,
    done: &(Mutex<bool>, Condvar),
) {
    let _com = match ComGuard::new() {
        Ok(com) => com,
        Err(error) => return gain_failed(&error, warnings, stop),
    };
    let mut gain = GainCap::open(warnings, stop);
    while gain.active() && !stop.load(Ordering::Acquire) {
        gain.check(Instant::now(), warnings, stop);
        if !gain.active() {
            break;
        }
        let wait = gain.until_due(Instant::now());
        if wait_gain_step(done, stop, wait) {
            break;
        }
    }
}
/// How often the level thread checks that no app (an automatic gain, as in
/// Discord) raised Steam Streaming Microphone's recording level again.
const GAIN_CHECK: Duration = Duration::from_secs(1);
/// Keeps Steam Streaming Microphone's recording level at or below 0 dB
/// (`audio_route::SteamMicrophoneGain`): at once, then every `GAIN_CHECK`.
/// A failure is reported once and ends the checks.
struct GainCap {
    gain: Option<audio_route::SteamMicrophoneGain>,
    next: Option<Instant>,
}
impl GainCap {
    fn open(warnings: &butterpollo_session::session::Warnings, stop: &AtomicBool) -> Self {
        let gain = audio_route::SteamMicrophoneGain::open()
            .inspect_err(|error| gain_failed(error, warnings, stop))
            .ok();
        Self { gain, next: None }
    }
    fn active(&self) -> bool {
        self.gain.is_some()
    }
    fn until_due(&self, now: Instant) -> Duration {
        self.next
            .map_or(Duration::ZERO, |next| next.saturating_duration_since(now))
    }
    /// Whether a check is due at `now`; each one schedules the next.
    fn due(&mut self, now: Instant) -> bool {
        if self.next.is_some_and(|next| now < next) {
            return false;
        }
        self.next = Some(now + GAIN_CHECK);
        true
    }
    fn check(
        &mut self,
        now: Instant,
        warnings: &butterpollo_session::session::Warnings,
        stop: &AtomicBool,
    ) {
        if self.gain.is_none() || !self.due(now) {
            return;
        }
        match self.gain.as_ref().unwrap().limit() {
            Ok(None) => warnings.clear(GAIN_WARNING),
            Ok(Some(level_db)) => {
                warnings.clear(GAIN_WARNING);
                tracing::info!(
                    level_db,
                    "Steam Streaming Microphone recording level lowered to 0 dB: above it, the client's voice is amplified into clipping"
                );
            }
            Err(error) => {
                gain_failed(&error, warnings, stop);
                self.gain = None;
            }
        }
    }
}
fn gain_failed(
    error: &anyhow::Error,
    warnings: &butterpollo_session::session::Warnings,
    stop: &AtomicBool,
) {
    tracing::warn!(error = %format!("{error:#}"), "Steam Streaming Microphone recording level could not be checked; the microphone may sound distorted");
    // Output::stop has cleared the warning already when this thread was retired meanwhile.
    if !stop.load(Ordering::Acquire) {
        warnings.set(GAIN_WARNING, format!("Microphone may sound distorted: Steam Streaming Microphone's recording level could not be checked ({error:#}). Set Microphone (Steam Streaming Microphone) to 54 or lower in Windows' Sound settings."));
    }
}
mod install;
mod party_tap;
use install::endpoint;
#[cfg(test)]
use install::{INSTALL_BACKOFF, Install, wait_for_installed_endpoint};

#[cfg(test)]
mod tests;
