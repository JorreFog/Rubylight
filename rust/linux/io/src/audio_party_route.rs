//! The stream's sound also on the PC's speakers, for whoever sits beside it.
use crate::{
    audio_route::{self, Endpoint},
    pw::{self, Kind, Open, Samples},
};
use anyhow::{Context, Result};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
};

/// Recovery journal file name stored beside `audio-recovery.json`.
pub const JOURNAL_FILE: &str = "party-audio-recovery.json";
/// Interleaved stereo 48 kHz ring capacity (4096 stereo frames = ~85 ms).
const RING_SAMPLES: usize = 8192;
const RING_MASK: usize = RING_SAMPLES - 1;

/// Lock-free single-producer / single-consumer stereo 48 kHz ring buffer feeding the couch
/// mirror render thread. Overruns drop oldest audio rather than ever blocking the audio thread.
pub struct CouchMirrorRing {
    samples: Box<[AtomicU32; RING_SAMPLES]>,
    /// Advanced with a release fence BEFORE writing `samples` so the consumer
    /// can detect a concurrent producer lap mid-copy even before `write_pos` advances.
    write_started: AtomicU64,
    write_pos: AtomicU64,
    read_pos: AtomicU64,
}

impl Default for CouchMirrorRing {
    fn default() -> Self {
        Self::new()
    }
}

impl CouchMirrorRing {
    pub fn new() -> Self {
        let samples = (0..RING_SAMPLES)
            .map(|_| AtomicU32::new(0))
            .collect::<Vec<_>>()
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("ring size is fixed"));
        Self {
            samples,
            write_started: AtomicU64::new(0),
            write_pos: AtomicU64::new(0),
            read_pos: AtomicU64::new(0),
        }
    }

    /// Push interleaved PCM samples (1, 2, or multichannel) downmixed to stereo without locking
    /// or allocating.
    pub fn push_interleaved(&self, pcm: &[f32], channels: usize) {
        if channels == 0 || pcm.is_empty() {
            return;
        }
        let frames = pcm.len() / channels;
        if frames == 0 {
            return;
        }
        // Single-writer ring (matching `PartyVoiceSlot`): producer owns `write_pos` exclusively
        // and never touches `read_pos`; the consumer snaps `read_pos` forward on overflow.
        let mut w = self.write_pos.load(Ordering::Relaxed);
        let next_w = w.wrapping_add((frames * 2) as u64);
        self.write_started.store(next_w, Ordering::Relaxed);
        std::sync::atomic::fence(Ordering::Release);
        match channels {
            2 => {
                for &sample in &pcm[..frames * 2] {
                    let clean = if sample.is_finite() {
                        sample.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    };
                    self.samples[(w as usize) & RING_MASK]
                        .store(clean.to_bits(), Ordering::Relaxed);
                    w = w.wrapping_add(1);
                }
            }
            1 => {
                for &sample in &pcm[..frames] {
                    let clean = if sample.is_finite() {
                        sample.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    };
                    let bits = clean.to_bits();
                    self.samples[(w as usize) & RING_MASK].store(bits, Ordering::Relaxed);
                    self.samples[((w + 1) as usize) & RING_MASK].store(bits, Ordering::Relaxed);
                    w = w.wrapping_add(2);
                }
            }
            _ => {
                // Multichannel fold-down: L + 0.707*C + 0.5*LS, R + 0.707*C + 0.5*RS (ITU-like).
                for frame in pcm.chunks_exact(channels) {
                    let mut l = frame[0];
                    let mut r_ch = frame[1];
                    if channels >= 3 {
                        let c = frame[2] * 0.707_106_77;
                        l += c;
                        r_ch += c;
                    }
                    if channels >= 6 {
                        l += frame[4] * 0.5;
                        r_ch += frame[5] * 0.5;
                    }
                    if channels >= 8 {
                        l += frame[6] * 0.5;
                        r_ch += frame[7] * 0.5;
                    }
                    let cl = if l.is_finite() {
                        l.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    };
                    let cr = if r_ch.is_finite() {
                        r_ch.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    };
                    self.samples[(w as usize) & RING_MASK].store(cl.to_bits(), Ordering::Relaxed);
                    self.samples[((w + 1) as usize) & RING_MASK]
                        .store(cr.to_bits(), Ordering::Relaxed);
                    w = w.wrapping_add(2);
                }
            }
        }
        self.write_pos.store(w, Ordering::Release);
    }

    /// Pop up to `out.len()` interleaved stereo samples (rounded down to whole stereo frames).
    /// Returns the number of stereo frames popped.
    pub fn pop_stereo_frames(&self, out: &mut [f32]) -> usize {
        let max_frames = out.len() / 2;
        if max_frames == 0 {
            return 0;
        }
        let w = self.write_pos.load(Ordering::Acquire);
        let mut r = self.read_pos.load(Ordering::Relaxed);
        let mut avail_samples = w.wrapping_sub(r);
        if avail_samples > RING_SAMPLES as u64 {
            // Producer wrapped past us; snap consumer-owned `read_pos` to a stereo-aligned
            // half-ring window so the producer keeps half a ring of headroom while we copy.
            r = w.wrapping_sub((RING_SAMPLES / 2) as u64) & !1;
            avail_samples = w.wrapping_sub(r);
        }
        let avail_frames = ((avail_samples / 2) as usize).min(RING_SAMPLES / 2);
        let take_frames = avail_frames.min(max_frames);
        let start_r = r;
        for slot in out.iter_mut().take(take_frames * 2) {
            let bits = self.samples[(r as usize) & RING_MASK].load(Ordering::Relaxed);
            *slot = f32::from_bits(bits);
            r = r.wrapping_add(1);
        }
        // Re-check `write_started` after copying with an Acquire fence matching
        // the producer's Release fence before writing `samples`: if the producer
        // started overwriting `start_r` mid-copy, discard the potentially torn
        // L/R frames and snap forward with half-ring headroom.
        std::sync::atomic::fence(Ordering::Acquire);
        let w_started = self.write_started.load(Ordering::Relaxed);
        if w_started.wrapping_sub(start_r) > RING_SAMPLES as u64 {
            let w_after = self.write_pos.load(Ordering::Acquire);
            let snapped = w_after.wrapping_sub((RING_SAMPLES / 2) as u64) & !1;
            self.read_pos.store(snapped, Ordering::Release);
            return 0;
        }
        self.read_pos.store(r, Ordering::Release);
        take_frames
    }
}

/// Path to `party-audio-recovery.json` inside the host configuration directory.
pub fn journal_path(directory: &Path) -> PathBuf {
    directory.join(JOURNAL_FILE)
}
pub fn physical_speaker_available(directory: &Path) -> Option<Endpoint> {
    audio_route::pre_stream_physical_endpoint(directory)
}
/// Availability of the PC's physical speaker endpoint for couch mirroring.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MirrorEndpoint {
    /// Playback goes to a virtual sink, so the speakers are free for the mirror.
    Available(Endpoint),
    /// The PC's audio already plays on the speakers.
    AlreadyPlayingOnHost(Endpoint),
    Unavailable,
}
pub fn mirror_endpoint(directory: &Path) -> MirrorEndpoint {
    match physical_speaker_available(directory) {
        None => MirrorEndpoint::Unavailable,
        Some(e) if audio_route::redirects_to_virtual_sink(directory, &e.id) => {
            MirrorEndpoint::Available(e)
        }
        Some(e) => MirrorEndpoint::AlreadyPlayingOnHost(e),
    }
}
/// The mirror plays beside other sound and changes no device's volume, so nothing is left behind.
pub fn recover(directory: &Path) -> Result<()> {
    match std::fs::remove_file(journal_path(directory)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

type OnFault = Arc<dyn Fn(String) + Send + Sync>;
struct Player {
    ring: Arc<CouchMirrorRing>,
    fault: Mutex<Option<String>>,
    on_fault: Option<OnFault>,
}
impl Samples for Player {
    fn process(&self, samples: &mut [f32], _channels: usize) {
        let frames = self.ring.pop_stereo_frames(samples);
        samples[frames * 2..].fill(0.);
    }
    fn ended(&self) {
        let reason = "the speakers went away".to_owned();
        *self.fault.lock().unwrap_or_else(PoisonError::into_inner) = Some(reason.clone());
        if let Some(on_fault) = &self.on_fault {
            on_fault(reason);
        }
    }
}
/// Plays what the stream's audio thread pushes while it lives.
pub struct CouchMirror {
    ring: Arc<CouchMirrorRing>,
    player: Arc<Player>,
    endpoint: Endpoint,
    _stream: pw::Stream,
}
impl CouchMirror {
    /// Start couch mirroring on the PC's pre-stream speakers.
    pub fn start(directory: &Path, on_fault: Option<OnFault>) -> Result<Self> {
        let endpoint =
            physical_speaker_available(directory).context("this PC has no speakers to play on")?;
        anyhow::ensure!(
            audio_route::redirects_to_virtual_sink(directory, &endpoint.id),
            "this PC's audio already plays on {}",
            endpoint.name
        );
        let ring = Arc::new(CouchMirrorRing::new());
        let player = Arc::new(Player {
            ring: ring.clone(),
            fault: Mutex::new(None),
            on_fault,
        });
        let stream = pw::connect()?.stream(
            Open {
                kind: Kind::Play,
                target: Some(&endpoint.id),
                name: "Rubylight couch audio",
                rate: 48_000,
                positions: &pw::positions(2),
                latency_frames: 240,
            },
            player.clone(),
        )?;
        Ok(Self {
            ring,
            player,
            endpoint,
            _stream: stream,
        })
    }
    /// Push processed audio samples into the mirror ring without blocking or allocating.
    pub fn push(&self, samples: &[f32], channels: usize) {
        self.ring.push_interleaved(samples, channels);
    }
    pub fn ring(&self) -> &Arc<CouchMirrorRing> {
        &self.ring
    }
    pub fn fault_reason(&self) -> Option<String> {
        self.player
            .fault
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
    pub fn endpoint_id(&self) -> &str {
        &self.endpoint.id
    }
    pub fn endpoint_name(&self) -> &str {
        &self.endpoint.name
    }
}
