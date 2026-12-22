//! Stream audio decoding and SDL/WASAPI playback output, with packet-loss concealment
//! driven from the audio device callback.

use std::ffi::c_void;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use super::super::playout::{Fed, Playout};
use super::{Notice, Shared, lock};
use crate::media;
use nightjar_core::session::{self, AudioRenderer, AudioSetup};
use sdl3_sys::everything::*;

/// Said when the stream's sound has no output here.
pub(crate) const NO_OUTPUT: &str = crate::strings::en(
    "No audio output device: this stream plays without sound. Connect an output device or choose one in Settings › Audio.",
);

/// Computes the effective linear playback gain in `0.0..=1.0` from atomic `f32` bits and mute flag.
/// Non-finite values fall back to unity (`1.0`).
pub(crate) fn effective_stream_gain(gain_bits: u32, muted: bool) -> f32 {
    if muted {
        return 0.0;
    }
    let gain = f32::from_bits(gain_bits);
    if gain.is_finite() {
        gain.clamp(0.0, 1.0)
    } else {
        1.0
    }
}

/// Copies and scales `src` by `gain` into `dst` (reusing `dst`'s pre-reserved capacity).
fn scale_pcm_into(src: &[f32], gain: f32, dst: &mut Vec<f32>) {
    dst.clear();
    dst.reserve(src.len());
    if gain <= 0.0 {
        dst.resize(src.len(), 0.0);
    } else if (gain - 1.0).abs() <= f32::EPSILON {
        dst.extend_from_slice(src);
    } else {
        dst.extend(src.iter().map(|&s| s * gain));
    }
}

/// Downmixes interleaved float PCM frames into mono `i16` samples for DualSense Audio-to-Haptics,
/// respecting local stream gain/mute so muting stream audio silences Audio-to-Haptics (`0` frames).
fn downmix_haptics_mono(
    active: &[f32],
    channels: usize,
    local_gain: f32,
    out: &mut [i16],
) -> usize {
    if local_gain <= 0.0 || channels == 0 || out.is_empty() {
        return 0;
    }
    let frames = active.len() / channels;
    let max_frames = out.len().min(frames);
    let dst = &mut out[..max_frames];
    #[inline(always)]
    fn quantize(mix: f32, gain: f32) -> i16 {
        let s = mix * gain;
        let clamped = if s >= -1.0 {
            if s <= 1.0 { s } else { 1.0 }
        } else if s < -1.0 {
            -1.0
        } else {
            0.0
        };
        // SAFETY: `clamped` is finite and in `-1.0..=1.0`, so `clamped * 32767.0` fits in `i32`/`i16`.
        (unsafe { (clamped * 32767.0).to_int_unchecked::<i32>() }) as i16
    }
    match channels {
        1 => {
            for (slot, &s) in dst.iter_mut().zip(active) {
                *slot = quantize(s, local_gain);
            }
        }
        2 => {
            for (slot, &[l, r]) in dst.iter_mut().zip(active.as_chunks::<2>().0) {
                *slot = quantize((l + r) * 0.5, local_gain);
            }
        }
        3 => {
            for (slot, &[c0, c1, c2]) in dst.iter_mut().zip(active.as_chunks::<3>().0) {
                *slot = quantize((c0 + c1 + c2) / 3.0, local_gain);
            }
        }
        4 => {
            for (slot, &[c0, c1, c2, c3]) in dst.iter_mut().zip(active.as_chunks::<4>().0) {
                *slot = quantize((c0 + c1 + c2 + c3) * 0.25, local_gain);
            }
        }
        6 => {
            for (slot, &f) in dst.iter_mut().zip(active.as_chunks::<6>().0) {
                *slot = quantize((f[0] + f[1]) * 0.5 + f[2] / 3.0 + f[3] * 1.5, local_gain);
            }
        }
        8 => {
            for (slot, &f) in dst.iter_mut().zip(active.as_chunks::<8>().0) {
                *slot = quantize((f[0] + f[1]) * 0.5 + f[2] / 3.0 + f[3] * 1.5, local_gain);
            }
        }
        _ => {
            for (slot, frame) in dst.iter_mut().zip(active.chunks_exact(channels)) {
                // Standard Moonlight surround order (5.1/7.1/7.1.4): FL(0), FR(1), C(2), LFE(3)...
                *slot = quantize(
                    (frame[0] + frame[1]) * 0.5 + frame[2] / 3.0 + frame[3] * 1.5,
                    local_gain,
                );
            }
        }
    }
    max_frames
}

/// Minimum reusable PCM scratch capacity (samples) reserved outside locks for non-unity
/// 48 kHz controller headphone scaling (60 ms max Opus/PCM frame * channel count).
const HEADPHONE_SCRATCH_MIN_FRAMES: usize = 2880;

/// Windows 7.1.4 WASAPI exclusive/shared mixer runs at 48 kHz.
#[cfg(any(windows, test))]
const WASAPI_RATE: u32 = 48_000;

/// DualSense USB headphone audio opens at a fixed 48 kHz; bypass Hi-Res PCM rates to the main
/// sink so audio never plays pitch-shifted or overflows the controller queue (matching Android).
const CONTROLLER_HEADPHONE_RATE: u32 = 48_000;

fn supports_controller_headphones(sample_rate: u32) -> bool {
    sample_rate == CONTROLLER_HEADPHONE_RATE
}

/// Applies the `false -> true` / `true -> false` external-routing transitions for one packet so
/// `sink.clear()` runs only on entry and `playout.stop()` runs only on exit, preserving Opus PLC
/// fade state across consecutive lost packets while routed.
fn apply_external_route_transition(
    playout: &mut Playout,
    was_routed: bool,
    routed: bool,
    mut clear_sink: impl FnMut(),
) {
    if routed {
        if !was_routed {
            playout.set_external_routed(true);
            clear_sink();
        }
    } else if was_routed {
        playout.set_external_routed(false);
        playout.stop();
    }
}

/// Unpack four signed little-endian 24-bit samples from three words. Keep
/// their sign bit in bit 31 and compensate for the shift in the scale, so
/// even the largest magnitude still has at most 24 significant bits.
fn unpack_pcm24(bytes: &[u8], pcm: &mut [f32]) {
    const SCALE: f32 = 1.0 / 2_147_483_648.0;
    let (blocks, tail) = bytes.as_chunks::<12>();
    let (frames, remaining) = pcm.as_chunks_mut::<4>();
    for (block, dst) in blocks.iter().zip(frames) {
        let word = |at| u32::from_le_bytes(block[at..at + 4].try_into().unwrap());
        let (a, b, c) = (word(0), word(4), word(8));
        *dst = [
            a << 8,
            ((a >> 24) | (b << 8)) << 8,
            ((b >> 16) | (c << 16)) << 8,
            c & !0xff,
        ]
        .map(|v| v as i32 as f32 * SCALE);
    }
    for (dst, &[a, b, c]) in remaining.iter_mut().zip(tail.as_chunks::<3>().0) {
        *dst = i32::from_le_bytes([0, a, b, c]) as f32 * SCALE;
    }
}

#[cfg(any(windows, test))]
fn interpolate_pcm(out: &mut [f32], a: &[f32], b: &[f32], frac: f32) {
    // The Windows 7.1.4 sink uses twelve channels. A fixed-size frame lets
    // LLVM vectorize the mix without changing the order of its arithmetic.
    const N: usize = rubylight_protocol::audio_ext::CHANNELS_714 as usize;
    if let Ok(frame) = <&mut [f32; N]>::try_from(&mut *out) {
        let a = &a[..N];
        let b = &b[..N];
        *frame = std::array::from_fn(|i| a[i] + (b[i] - a[i]) * frac);
    } else {
        for c in 0..out.len() {
            out[c] = a[c] + (b[c] - a[c]) * frac;
        }
    }
}

/// What decodes each packet into interleaved `f32` frames at the sink sample rate.
pub(in crate::stream) enum AudioDecoder {
    Opus(media::OpusDecoder),
    /// s16le samples, `channels` interleaved.
    Pcm {
        channels: usize,
    },
    /// s24le samples (packed 3 bytes/sample), `channels` interleaved.
    Pcm24 {
        channels: usize,
    },
    /// Decoded PCM linearly resampled to `dst_rate` for fixed-rate sinks such as Windows 7.1.4 WASAPI.
    #[cfg(any(windows, test))]
    Resample {
        inner: Box<AudioDecoder>,
        src_rate: u32,
        dst_rate: u32,
        phase: f64,
        prev_frame: Vec<f32>,
        has_prev: bool,
        scratch: Vec<f32>,
    },
}

impl AudioDecoder {
    pub(in crate::stream) fn channels(&self) -> usize {
        match self {
            Self::Opus(decoder) => decoder.channels,
            Self::Pcm { channels } | Self::Pcm24 { channels } => *channels,
            #[cfg(any(windows, test))]
            Self::Resample { inner, .. } => inner.channels(),
        }
    }

    #[cfg(any(windows, test))]
    fn with_target_rate(self, src_rate: u32, dst_rate: u32) -> Self {
        if src_rate == dst_rate || src_rate == 0 || dst_rate == 0 {
            return self;
        }
        let channels = self.channels().max(1);
        Self::Resample {
            inner: Box::new(self),
            src_rate,
            dst_rate,
            phase: 0.0,
            prev_frame: vec![0.0; channels],
            has_prev: false,
            scratch: Vec::new(),
        }
    }

    /// Decodes `packet` into `pcm`, or conceals a lost one for all of `pcm`: Opus with its
    /// concealment, PCM with silence. Returns the samples per channel written.
    pub(in crate::stream) fn decode(&mut self, packet: Option<&[u8]>, pcm: &mut [f32]) -> i32 {
        match self {
            Self::Opus(decoder) => decoder.decode(packet, pcm),
            Self::Pcm24 { channels } => {
                let ch = (*channels).max(1);
                let max_frames = pcm.len() / ch;
                let Some(bytes) = packet else {
                    pcm[..max_frames * ch].fill(0.0);
                    return max_frames as i32;
                };
                let frame_bytes = ch * 3;
                let frames = (bytes.len() / frame_bytes).min(max_frames);
                unpack_pcm24(&bytes[..frames * frame_bytes], &mut pcm[..frames * ch]);
                frames as i32
            }
            Self::Pcm { channels } => {
                media::pcm_s16le(packet, *channels, pcm.len() / (*channels).max(1), pcm) as i32
            }
            #[cfg(any(windows, test))]
            Self::Resample {
                inner,
                src_rate,
                dst_rate,
                phase,
                prev_frame,
                has_prev,
                scratch,
            } => {
                let ch = inner.channels().max(1);
                let max_out_frames = pcm.len() / ch;
                let Some(bytes) = packet else {
                    pcm[..max_out_frames * ch].fill(0.0);
                    *has_prev = false;
                    *phase = 0.0;
                    return max_out_frames as i32;
                };
                let min_pcm_frames = bytes.len() / (ch * 2).max(1) + 1;
                let needed_in = ((max_out_frames as u64 * u64::from(*src_rate))
                    .div_ceil(u64::from(*dst_rate)) as usize
                    + 8)
                .max(min_pcm_frames)
                .max(5760);
                scratch.resize(needed_in * ch, 0.0);
                let in_frames = inner.decode(Some(bytes), scratch);
                if in_frames <= 0 {
                    return in_frames;
                }
                let in_frames = in_frames as usize;
                let step = f64::from(*src_rate) / f64::from(*dst_rate);
                let limit = (in_frames - 1) as f64;
                let mut out_frame = 0usize;
                while *phase < limit && out_frame < max_out_frames {
                    let dst = &mut pcm[out_frame * ch..(out_frame + 1) * ch];
                    if *phase < 0.0 {
                        let frac = (*phase + 1.0) as f32;
                        let first = &scratch[..ch];
                        if *has_prev {
                            interpolate_pcm(dst, prev_frame, first, frac);
                        } else {
                            dst.copy_from_slice(first);
                        }
                    } else {
                        let i0 = *phase as usize;
                        let frac = (*phase - i0 as f64) as f32;
                        let a = &scratch[i0 * ch..(i0 + 1) * ch];
                        let b = &scratch[(i0 + 1) * ch..(i0 + 2) * ch];
                        interpolate_pcm(dst, a, b, frac);
                    }
                    out_frame += 1;
                    *phase += step;
                }
                prev_frame.copy_from_slice(&scratch[(in_frames - 1) * ch..in_frames * ch]);
                *has_prev = true;
                // Clamp on early output truncation so the next packet never extrapolates with frac < 0.
                *phase = (*phase - in_frames as f64).max(-1.0);
                if out_frame == 0 && max_out_frames > 0 {
                    pcm[..ch].copy_from_slice(&prev_frame[..ch]);
                    out_frame = 1;
                }
                out_frame as i32
            }
        }
    }
}

#[cfg(any(windows, test))]
fn scaled_frame_samples(src_rate: u32, dst_rate: u32, frame_samples: usize) -> usize {
    if src_rate == dst_rate || src_rate == 0 || dst_rate == 0 {
        frame_samples
    } else {
        ((frame_samples as u64 * u64::from(dst_rate)).div_ceil(u64::from(src_rate)) as usize).max(1)
    }
}

/// The passthrough codecs SDL plays here: PCM, which it mixes like decoded Opus to any output.
/// AC3 and E-AC3 need a bitstream output, which SDL has not, so they are never asked for.
/// Mute audio asks for none: Opus is the least to receive for sound nobody hears.
pub fn passthrough_codecs(enabled: bool, mute: bool) -> u8 {
    if enabled && !mute {
        rubylight_protocol::audio_ext::CODEC_PCM
    } else {
        0
    }
}

/// SDL's playback devices and their names.
pub fn playback_devices() -> Vec<(SDL_AudioDeviceID, String)> {
    let mut count = 0;
    // SAFETY: SDL returns an array of `count` ids or null; it is freed below.
    unsafe {
        let ids = SDL_GetAudioPlaybackDevices(&mut count);
        if ids.is_null() {
            return Vec::new();
        }
        let devices = std::slice::from_raw_parts(ids, count.max(0) as usize)
            .iter()
            .map(|&id| {
                let name = SDL_GetAudioDeviceName(id);
                (
                    id,
                    if name.is_null() {
                        String::new()
                    } else {
                        std::ffi::CStr::from_ptr(name)
                            .to_string_lossy()
                            .into_owned()
                    },
                )
            })
            .collect();
        SDL_free(ids.cast());
        devices
    }
}

/// Unique non-empty playback device names in SDL's order for the settings picker.
pub fn playback_device_names() -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    playback_devices()
        .into_iter()
        .map(|(_, name)| name)
        .filter(|name| !name.is_empty() && seen.insert(name.clone()))
        .collect()
}

/// Matches a saved playback device name against `devices`, falling back to the OS default.
pub fn resolve_playback_device(
    wanted: &str,
    devices: &[(SDL_AudioDeviceID, String)],
) -> SDL_AudioDeviceID {
    let wanted = wanted.trim();
    if wanted.is_empty() {
        return SDL_AUDIO_DEVICE_DEFAULT_PLAYBACK;
    }
    if let Some((id, _)) = devices.iter().find(|(_, name)| name == wanted) {
        return *id;
    }
    eprintln!("nightjar: audio output {wanted:?} not found; falling back to system default");
    SDL_AUDIO_DEVICE_DEFAULT_PLAYBACK
}

/// The stream's audio renderer: [`Audio`] on this device's output, or with Mute audio one that
/// opens none and plays nothing (`session::SilentAudio`). The audio is received either way.
pub fn audio_renderer(
    shared: Arc<Shared>,
    passthrough: u8,
    mute: bool,
    output_device: String,
) -> Box<dyn AudioRenderer> {
    if mute {
        Box::new(session::SilentAudio)
    } else {
        Box::new(Audio::new(shared, passthrough, output_device))
    }
}

/// How many stream-rate frames the SDL stream's bound output device pulls at once (0 when unknown).
///
/// Never call it holding the stream's lock (`StreamLock`): `SDL_GetAudioDeviceFormat` takes the
/// device's lock, and SDL takes the device's lock before the stream's when it moves a stream to a
/// new default output (`SDL_DefaultAudioDeviceChanged`, on the OS's audio notification thread,
/// CoreAudio's on macOS). Holding both once deadlocked the two on an output change mid-stream, and
/// every later SDL audio call with them: the sound stopped, and leaving the stream froze the
/// launcher on its first UI sound.
///
/// # Safety
/// `stream` must be a live, non-null `SDL_AudioStream`.
unsafe fn sdl_device_frames(stream: *mut SDL_AudioStream, sample_rate: u32) -> usize {
    // SAFETY: caller guarantees `stream` is live; `device` and `device_frames` are valid out-pointers.
    unsafe {
        let mut device = std::mem::zeroed::<SDL_AudioSpec>();
        let mut device_frames = 0;
        if !SDL_GetAudioDeviceFormat(
            SDL_GetAudioStreamDevice(stream),
            &mut device,
            &mut device_frames,
        ) {
            return 0;
        }
        device_frames.max(0) as usize * (sample_rate as usize).max(1) / device.freq.max(1) as usize
    }
}

/// Formats the SDL audio driver, negotiated stream layout, opened OS device layout, and optional
/// SDL channel map for stream-open diagnostics (used to troubleshoot surround downmixing or
/// channel remapping such as #299).
fn describe_sdl_audio_device(
    driver: &str,
    stream_channels: usize,
    stream_rate: u32,
    device_channels: i32,
    device_rate: i32,
    device_frames: i32,
    channel_map: Option<&[i32]>,
) -> String {
    let map = match channel_map {
        Some(map) => format!("{map:?}"),
        None => "default".to_owned(),
    };
    let downmix = if stream_channels > 2
        && device_channels > 0
        && (device_channels as usize) < stream_channels
    {
        " (OS output has fewer channels than stream; SDL/OS is downmixing)"
    } else {
        ""
    };
    format!(
        "nightjar: audio: SDL {driver}, stream {stream_channels} ch {stream_rate} Hz -> \
         device {device_channels} ch {device_rate} Hz, {device_frames} frames, channel map {map}{downmix}"
    )
}

/// Logs the opened SDL playback device's driver, format, and channel map once on stream open.
/// Must be called without holding `StreamLock` (same lock-ordering rule as [`sdl_device_frames`]).
///
/// # Safety
/// `stream` must be a live, non-null `SDL_AudioStream`.
unsafe fn log_sdl_audio_device(
    stream: *mut SDL_AudioStream,
    stream_channels: usize,
    stream_rate: u32,
) {
    // SAFETY: caller guarantees `stream` is live; pointers returned by SDL are checked for null
    // and freed with `SDL_free` when owned.
    unsafe {
        let devid = SDL_GetAudioStreamDevice(stream);
        let mut device = std::mem::zeroed::<SDL_AudioSpec>();
        let mut device_frames = 0;
        if !SDL_GetAudioDeviceFormat(devid, &mut device, &mut device_frames) {
            return;
        }
        let driver_ptr = SDL_GetCurrentAudioDriver();
        let driver = if driver_ptr.is_null() {
            "unknown".into()
        } else {
            std::ffi::CStr::from_ptr(driver_ptr).to_string_lossy()
        };
        let mut count = 0;
        let map_ptr = SDL_GetAudioDeviceChannelMap(devid, &mut count);
        let channel_map = if !map_ptr.is_null() && count > 0 {
            let slice = std::slice::from_raw_parts(map_ptr, count as usize).to_vec();
            SDL_free(map_ptr.cast());
            Some(slice)
        } else {
            if !map_ptr.is_null() {
                SDL_free(map_ptr.cast());
            }
            None
        };
        eprintln!(
            "{}",
            describe_sdl_audio_device(
                &driver,
                stream_channels,
                stream_rate,
                device.channels,
                device.freq,
                device_frames,
                channel_map.as_deref(),
            )
        );
    }
}

/// Opus or PCM to an SDL audio stream, with the queue kept short. What runs dry between packets
/// is concealed from SDL's request callback (see [`Playout`]).
pub struct Audio {
    pub shared: Arc<Shared>,
    playout: Option<Arc<Mutex<Playout>>>,
    /// The passthrough codecs the stream asked for (`passthrough_codecs`).
    passthrough: u8,
    /// Preferred SDL playback device name; empty opens the OS default.
    output_device: String,
    stream: *mut SDL_AudioStream,
    /// SDL device ID that `stream` was opened against (default or explicit device ID).
    opened_device_id: SDL_AudioDeviceID,
    /// Stream channel count once initialized, for reopening SDL output on hotplug.
    channels: usize,
    /// Stream sample rate in Hz once initialized, for reopening SDL output on hotplug.
    sample_rate: u32,
    /// Last observed `shared.audio_devices_changed` generation.
    last_device_gen: u64,
    /// 7.1.4's output instead of `stream`: SDL opens at most 8 channels.
    #[cfg(windows)]
    wasapi: Option<super::super::wasapi::Output>,
    /// The callback's reference to `playout`, released after the stream is destroyed.
    callback: *const Mutex<Playout>,
    /// The no-output-device toast was shown: once per stream, not per reopen attempt.
    no_output_noted: bool,
    /// Scratch list of upgraded controller headphone sinks, reused across `play` calls so we
    /// snapshot `shared.controller_audio` before taking the `sink` or `playout` locks.
    controller_sinks: Vec<Arc<Mutex<crate::controller_audio::Playback>>>,
    /// Reusable PCM buffer for controller-headphone capture/gain scaling, pre-reserved outside
    /// both SDL output and playout locks to avoid per-packet allocations under real-time locks.
    headphone_pcm_scratch: Vec<f32>,
    /// Reusable packed stereo `s16le` downmix buffer fed to controller headphone sinks outside
    /// both SDL output and playout locks.
    headphone_s16le_scratch: Vec<u8>,
    /// Reusable mono `i16` scratch buffer for Audio-to-Haptics (lazily sized outside locks only
    /// when Audio-to-Haptics is enabled, avoiding a 3840-byte stack zero-init per 5 ms packet).
    haptics_mono_scratch: Vec<i16>,
    /// Last effective linear gain (`f32::to_bits()`) applied to `self.stream` via
    /// `SDL_SetAudioStreamGain`, avoiding any FFI call when unmuted at unity (`1.0`).
    last_sdl_gain_bits: u32,
}

// SAFETY: SDL audio streams are thread-safe; the pointers are used by the audio thread and
// SDL's callback only, under the stream's lock.
unsafe impl Send for Audio {}

impl Audio {
    pub fn new(shared: Arc<Shared>, passthrough: u8, output_device: String) -> Self {
        let last_device_gen = shared.audio_devices_changed.load(Ordering::Acquire);
        Self {
            shared,
            playout: None,
            passthrough,
            output_device,
            stream: std::ptr::null_mut(),
            opened_device_id: SDL_AudioDeviceID(0),
            channels: 0,
            sample_rate: 48_000,
            last_device_gen,
            #[cfg(windows)]
            wasapi: None,
            callback: std::ptr::null(),
            no_output_noted: false,
            controller_sinks: Vec::new(),
            headphone_pcm_scratch: Vec::new(),
            headphone_s16le_scratch: Vec::new(),
            haptics_mono_scratch: Vec::new(),
            last_sdl_gain_bits: 1.0_f32.to_bits(),
        }
    }

    /// Reads the current effective local playback gain from `shared.stream_gain` / `stream_muted`.
    fn current_local_gain(&self) -> f32 {
        effective_stream_gain(
            self.shared.stream_gain.load(Ordering::Relaxed),
            self.shared.stream_muted.load(Ordering::Relaxed),
        )
    }

    /// Applies local playback gain to the active SDL audio stream when it differs from the last
    /// applied value. Must be called without holding `StreamLock`. Zero overhead when unchanged at `1.0`.
    fn sync_sdl_gain(&mut self) -> f32 {
        let gain = self.current_local_gain();
        let bits = gain.to_bits();
        if !self.stream.is_null() && bits != self.last_sdl_gain_bits {
            // SAFETY: `self.stream` is live on this audio thread and unlocked here.
            if unsafe { SDL_SetAudioStreamGain(self.stream, gain) } {
                self.last_sdl_gain_bits = bits;
            }
        }
        gain
    }

    /// A failed output open: logged as before, and said once per stream as a toast (the
    /// `EchoCancelOff` notice channel is the generic toast-only notice). Silent continuation
    /// left users with a silent stream and no reason.
    fn note_no_output(&mut self) {
        eprintln!("nightjar: no audio output ({})", crate::sdl::error());
        self.say_no_output();
    }

    fn say_no_output(&mut self) {
        self.output_open(false);
        if !self.no_output_noted {
            self.no_output_noted = true;
            self.shared.notify(Notice::EchoCancelOff(
                crate::strings::tr(NO_OUTPUT).to_owned(),
            ));
        }
    }

    /// Whether the sound has an output, for the Control Center's first page.
    fn output_open(&self, open: bool) {
        self.shared
            .counters
            .audio_no_output
            .store(!open, Ordering::Relaxed);
    }

    /// Opens (or reopens after audio device hotplug) SDL's playback stream for `self.playout`.
    fn open_sdl_stream(&mut self, device_id: SDL_AudioDeviceID) {
        let Some(playout) = self.playout.as_ref().cloned() else {
            return;
        };
        if !self.stream.is_null() {
            // SAFETY: opened previously on this Audio instance; destroys callback registration first.
            unsafe { SDL_DestroyAudioStream(self.stream) };
            self.stream = std::ptr::null_mut();
        }
        if !self.callback.is_null() {
            // SAFETY: leaked via Arc::into_raw when the previous stream was opened.
            drop(unsafe { Arc::from_raw(self.callback) });
            self.callback = std::ptr::null();
        }
        self.opened_device_id = SDL_AudioDeviceID(0);
        let spec = SDL_AudioSpec {
            format: SDL_AUDIO_F32,
            channels: self.channels as i32,
            freq: self.sample_rate as i32,
        };
        // SAFETY: SDL audio subsystem is active; `spec` outlives the call.
        unsafe {
            self.stream = SDL_OpenAudioDeviceStream(device_id, &spec, None, std::ptr::null_mut());
            if self.stream.is_null() {
                self.note_no_output();
                self.shared
                    .counters
                    .audio_channels
                    .store(0, Ordering::Relaxed);
                return;
            }
            self.opened_device_id = device_id;
            self.output_open(true);
            log_sdl_audio_device(self.stream, self.channels, self.sample_rate);
            let device_frames = sdl_device_frames(self.stream, self.sample_rate);
            {
                let mut guard = lock(&playout);
                guard.set_device_frames(device_frames);
                guard.stop();
            }
            self.callback = Arc::into_raw(playout);
            if !SDL_SetAudioStreamGetCallback(
                self.stream,
                Some(conceal),
                self.callback as *mut c_void,
            ) {
                eprintln!(
                    "nightjar: late audio plays silence, not concealment ({})",
                    crate::sdl::error()
                );
                lock(&*self.callback).without_requests();
            }
            SDL_ResumeAudioStreamDevice(self.stream);
        }
        self.last_sdl_gain_bits = 1.0_f32.to_bits();
        self.sync_sdl_gain();
        self.shared
            .counters
            .audio_channels
            .store(self.channels as u64, Ordering::Relaxed);
    }

    /// Re-evaluates SDL playback device routing when an audio device was added or removed.
    fn maybe_reopen_on_hotplug(&mut self) {
        #[cfg(windows)]
        if self.wasapi.is_some() {
            // The WASAPI thread reopens on its own: a default-endpoint change, and (for a named
            // output) a device removal or state change, each re-resolved by name there.
            return;
        }
        let current_gen = self.shared.audio_devices_changed.load(Ordering::Acquire);
        if current_gen == self.last_device_gen {
            return;
        }
        self.last_device_gen = current_gen;
        if self.channels == 0 || self.playout.is_none() {
            return;
        }
        let named = !self.output_device.trim().is_empty();
        // SAFETY: `self.stream` is checked non-null before querying its bound device.
        let detached =
            !self.stream.is_null() && unsafe { SDL_GetAudioStreamDevice(self.stream).0 == 0 };
        // On iOS, CoreAudio route changes and AVAudioSession interruption/background recovery
        // leave the default-playback SDL audio stream stopped or stale without detaching it,
        // so reopen/resume the stream whenever `audio_devices_changed` bumps.
        if !cfg!(any(target_os = "ios", target_os = "tvos"))
            && !self.stream.is_null()
            && !named
            && !detached
        {
            // SDL3 migrates `SDL_AUDIO_DEVICE_DEFAULT_PLAYBACK` transparently on OS default
            // output or format changes (e.g. macOS speakers <-> Bluetooth), which can change
            // the device period without detaching the stream.
            self.refresh_device_frames();
            return;
        }
        let wanted = if named {
            resolve_playback_device(&self.output_device, &playback_devices())
        } else {
            SDL_AUDIO_DEVICE_DEFAULT_PLAYBACK
        };
        if !cfg!(any(target_os = "ios", target_os = "tvos"))
            && !self.stream.is_null()
            && !detached
            && wanted == self.opened_device_id
        {
            self.refresh_device_frames();
            return;
        }
        eprintln!("nightjar: audio output devices changed; reopening playback stream");
        self.open_sdl_stream(wanted);
    }

    /// Hands the playout the period of the device SDL now has the stream on, which a move to a
    /// new default output or a format change can alter.
    ///
    /// The playout's lock alone, never the stream's around it: `sdl_device_frames` takes the
    /// device's lock (see there). `conceal` takes the playout's lock inside the stream's, so
    /// taking it alone keeps that order.
    fn refresh_device_frames(&self) {
        let Some(playout) = self.playout.as_ref() else {
            return;
        };
        if self.stream.is_null() {
            return;
        }
        // SAFETY: `self.stream` is non-null and open until cleanup, which runs on this thread.
        let device_frames = unsafe { sdl_device_frames(self.stream, self.sample_rate) };
        lock(playout).set_device_frames(device_frames);
    }

    /// Where `play` puts what it decoded, locked for the call: the output's lock first, as the
    /// output holds it while it asks the playout for concealment.
    fn sink(&self) -> Sink<'_> {
        #[cfg(windows)]
        if let Some(output) = &self.wasapi {
            return Sink::Wasapi(lock(&output.queue));
        }
        if self.stream.is_null() {
            Sink::None
        } else {
            Sink::Sdl {
                stream: self.stream,
                _locked: StreamLock::new(self.stream),
            }
        }
    }

    /// 7.1.4 through WASAPI (`wasapi`); without an output the stream goes on without sound, as
    /// it does on SDL.
    #[cfg(windows)]
    fn init_wasapi(&mut self, decoder: AudioDecoder, frame_samples: usize) {
        let decoder = decoder.with_target_rate(self.sample_rate, WASAPI_RATE);
        let playout_frame_samples =
            scaled_frame_samples(self.sample_rate, WASAPI_RATE, frame_samples);
        // The picked output device too: WASAPI resolves its name, falling back to the default
        // output (said in the log) when no active endpoint has that name.
        match super::super::wasapi::Output::open_named(&self.output_device) {
            Ok(output) => {
                let period = output.period_frames();
                let playout = Arc::new(Mutex::new(Playout::with_sample_rate(
                    decoder,
                    WASAPI_RATE,
                    playout_frame_samples,
                    period,
                )));
                {
                    let mut q = lock(&output.queue);
                    q.playout = Some(playout.clone());
                    q.stream_gain = self.shared.stream_gain.clone();
                    q.stream_muted = self.shared.stream_muted.clone();
                }
                eprintln!(
                    "nightjar: audio: 7.1.4 through WASAPI ({} Hz -> {} Hz), {} frames a period",
                    self.sample_rate, WASAPI_RATE, period
                );
                self.playout = Some(playout);
                self.wasapi = Some(output);
                self.output_open(true);
            }
            Err(e) => {
                eprintln!("nightjar: no 7.1.4 audio output ({e})");
                self.say_no_output();
                self.playout = Some(Arc::new(Mutex::new(Playout::with_sample_rate(
                    decoder,
                    WASAPI_RATE,
                    playout_frame_samples,
                    0,
                ))));
            }
        }
    }

    fn sink_sample_rate(&self) -> u32 {
        #[cfg(windows)]
        if self.wasapi.is_some() {
            return WASAPI_RATE;
        }
        self.sample_rate
    }

    fn haptics_sample_rate(&self) -> u32 {
        #[cfg(windows)]
        if self.wasapi.is_some() {
            return WASAPI_RATE;
        }
        self.shared
            .counters
            .audio_sample_rate
            .load(Ordering::Relaxed)
            .max(48_000)
    }

    fn play_locked(&mut self, packet: Option<&[u8]>, playout: &Arc<Mutex<Playout>>) {
        enum LogNote {
            Burst {
                queued_ms: f64,
                target_lead_ms: f64,
                concealed: u64,
                underruns: u64,
            },
            Trimmed {
                queued_ms: f64,
            },
        }
        // Apply local stream gain / quick-mute outside `StreamLock` (zero overhead at unity 1.0).
        let local_gain = self.sync_sdl_gain();
        // Query controller-headphone routing and pre-reserve reusable scratch buffers OUTSIDE both
        // SDL output and playout locks so `controller_sinks` mutexes are never nested inside
        // `StreamLock` or `Playout`.
        let rate_hint = self.sink_sample_rate().max(1);
        let can_route_external =
            supports_controller_headphones(rate_hint) && !self.controller_sinks.is_empty();
        let any_controller_routed =
            can_route_external && self.controller_sinks.iter().any(|h| lock(h).is_routed());
        if any_controller_routed {
            let min_samples = HEADPHONE_SCRATCH_MIN_FRAMES * self.channels.max(2);
            if self.headphone_pcm_scratch.capacity() < min_samples {
                let extra = min_samples - self.headphone_pcm_scratch.len();
                self.headphone_pcm_scratch.reserve(extra);
            }
            let min_bytes = HEADPHONE_SCRATCH_MIN_FRAMES * 4;
            if self.headphone_s16le_scratch.capacity() < min_bytes {
                let extra = min_bytes - self.headphone_s16le_scratch.len();
                self.headphone_s16le_scratch.reserve(extra);
            }
        }
        let mut headphone_scratch = std::mem::take(&mut self.headphone_pcm_scratch);
        headphone_scratch.clear();
        let mut headphone_s16le_scratch = std::mem::take(&mut self.headphone_s16le_scratch);
        let mut headphone_channels = 0usize;
        let mut log_note: Option<LogNote> = None;
        let audio_haptics_enabled =
            self.shared.audio_haptics_enabled.load(Ordering::Relaxed) && local_gain > 0.0;
        if audio_haptics_enabled && self.haptics_mono_scratch.len() < 1920 {
            self.haptics_mono_scratch.resize(1920, 0);
        }
        let mut haptics_mono = std::mem::take(&mut self.haptics_mono_scratch);
        let mut haptics_frames = 0usize;
        {
            // The output's lock first, as SDL takes it before calling `conceal`.
            let mut sink = self.sink();
            let mut playout = lock(playout);
            playout.set_muted(self.shared.background_muted.load(Ordering::Relaxed));
            let channels = playout.channels();
            let bytes_per_sample = 4 * channels as i32;
            let rate = self.sink_sample_rate().max(1);
            let can_route_external =
                supports_controller_headphones(rate) && !self.controller_sinks.is_empty();
            if !can_route_external && playout.is_external_routed() {
                playout.set_external_routed(false);
                playout.stop();
            }
            let was_routed = playout.is_external_routed();
            let queued = sink.queued();
            let fed = playout.packet(packet, (queued / bytes_per_sample) as usize);
            let counters = &self.shared.counters;
            let bytes_per_us = f64::from(rate) * f64::from(bytes_per_sample) / 1_000_000.0;
            counters
                .audio_queued_us
                .store((f64::from(queued) / bytes_per_us) as u64, Ordering::Relaxed);
            counters
                .audio_concealed
                .fetch_add(playout.take_concealed(), Ordering::Relaxed);
            let bursts_started = playout.take_bursts_started();
            let lead = match fed {
                Fed::Play { lead, underrun } => {
                    if underrun {
                        counters.audio_underruns.fetch_add(1, Ordering::Relaxed);
                    }
                    if bursts_started {
                        log_note = Some(LogNote::Burst {
                            queued_ms: f64::from(queued) / bytes_per_us / 1000.0,
                            target_lead_ms: (playout.target_lead() as f64) * 1000.0
                                / f64::from(rate),
                            concealed: counters.audio_concealed.load(Ordering::Relaxed),
                            underruns: counters.audio_underruns.load(Ordering::Relaxed),
                        });
                    }
                    Some(lead)
                }
                Fed::Dropped => {
                    counters.audio_dropped.fetch_add(1, Ordering::Relaxed);
                    None
                }
                Fed::Trimmed => {
                    counters.audio_dropped.fetch_add(1, Ordering::Relaxed);
                    log_note = Some(LogNote::Trimmed {
                        queued_ms: f64::from(queued) / bytes_per_us / 1000.0,
                    });
                    None
                }
                Fed::Failed => None,
            };
            if let Some(lead) = lead {
                let pcm = playout.pcm();
                if audio_haptics_enabled && channels > 0 {
                    let active = &pcm[lead * channels..];
                    haptics_frames =
                        downmix_haptics_mono(active, channels, local_gain, &mut haptics_mono);
                }
                let routed = can_route_external && any_controller_routed && channels > 0;
                if routed {
                    let active = &pcm[lead * channels..];
                    scale_pcm_into(active, local_gain, &mut headphone_scratch);
                    headphone_channels = channels;
                    counters.audio_queued_us.store(0, Ordering::Relaxed);
                } else if !sink.is_none() {
                    sink.put(pcm);
                }
                apply_external_route_transition(&mut playout, was_routed, routed, || sink.clear());
            }
        }
        // Downmix once and feed controller headphone sinks outside both SDL output and playout
        // locks (zero lock nesting, zero steady-state allocations).
        if headphone_channels > 0 && !headphone_scratch.is_empty() {
            crate::controller_audio::downmix_stereo_s16le(
                &headphone_scratch,
                headphone_channels,
                &mut headphone_s16le_scratch,
            );
            for headphones in &self.controller_sinks {
                lock(headphones).headphones_s16le(&headphone_s16le_scratch);
            }
        }
        self.headphone_pcm_scratch = headphone_scratch;
        self.headphone_s16le_scratch = headphone_s16le_scratch;
        // Perform non-blocking ring push and stderr logging outside SDL's audio stream and
        // playout locks so real-time audio callbacks never stall behind I/O.
        if haptics_frames > 0 {
            let sample_rate = self.haptics_sample_rate();
            self.shared.audio_haptics_ring.try_push_interleaved(
                &haptics_mono[..haptics_frames],
                1,
                sample_rate,
            );
        }
        self.haptics_mono_scratch = haptics_mono;
        match log_note {
            Some(LogNote::Burst {
                queued_ms,
                target_lead_ms,
                concealed,
                underruns,
            }) => {
                eprintln!(
                    "nightjar: audio: packets arrive in late bursts, keeping them to grow the cushion ({queued_ms:.1} ms queued before feed, target lead {target_lead_ms:.1} ms, concealed {concealed}, underruns {underruns})",
                );
            }
            Some(LogNote::Trimmed { queued_ms }) => {
                eprintln!(
                    "nightjar: audio: clock drift, trimmed a packet with {queued_ms:.1} ms queued",
                );
            }
            None => {}
        }
    }
}

/// An audio output, locked (`Audio::sink`).
enum Sink<'a> {
    None,
    Sdl {
        stream: *mut SDL_AudioStream,
        _locked: StreamLock,
    },
    #[cfg(windows)]
    Wasapi(std::sync::MutexGuard<'a, super::super::wasapi::Queue>),
    #[cfg(not(windows))]
    #[allow(
        dead_code,
        reason = "retains lifetime 'a when Wasapi variant is absent"
    )]
    Unused(std::marker::PhantomData<&'a ()>),
}

impl Sink<'_> {
    fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    /// Bytes waiting for the device.
    fn queued(&self) -> i32 {
        match self {
            // SAFETY: the stream is open until cleanup, which runs on this thread.
            Self::Sdl { stream, .. } => unsafe { SDL_GetAudioStreamQueued(*stream) }.max(0),
            #[cfg(windows)]
            Self::Wasapi(queue) => (queue.pcm.len() * 4) as i32,
            _ => 0,
        }
    }

    fn clear(&mut self) {
        match self {
            // SAFETY: as above.
            Self::Sdl { stream, .. } => {
                unsafe { SDL_ClearAudioStream(*stream) };
            }
            #[cfg(windows)]
            Self::Wasapi(queue) => queue.pcm.clear(),
            _ => {}
        }
    }

    fn put(&mut self, pcm: &[f32]) {
        match self {
            // SAFETY: as above; pcm is valid for the call.
            Self::Sdl { stream, .. } => {
                unsafe {
                    SDL_PutAudioStreamData(
                        *stream,
                        pcm.as_ptr().cast::<c_void>(),
                        (pcm.len() * 4) as i32,
                    )
                };
            }
            #[cfg(windows)]
            Self::Wasapi(queue) => queue.pcm.extend(pcm),
            _ => {}
        }
    }
}

/// Holds an audio stream's lock (none for a null stream) until dropped.
struct StreamLock(*mut SDL_AudioStream);

impl StreamLock {
    fn new(stream: *mut SDL_AudioStream) -> Self {
        // SAFETY: a non-null stream is open until cleanup, which runs on the same thread.
        if !stream.is_null() && !unsafe { SDL_LockAudioStream(stream) } {
            return Self(std::ptr::null_mut());
        }
        Self(stream)
    }
}

impl Drop for StreamLock {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: locked in new.
            unsafe { SDL_UnlockAudioStream(self.0) };
        }
    }
}

/// SDL wants more than is queued: conceal it. SDL holds the stream's lock, so this never runs
/// while `play` feeds the stream.
unsafe extern "C" fn conceal(
    userdata: *mut c_void,
    stream: *mut SDL_AudioStream,
    additional: i32,
    _total: i32,
) {
    if additional <= 0 {
        return;
    }
    // SAFETY: userdata is the `Arc` reference `init` leaked; it outlives the stream.
    let mut playout = lock(unsafe { &*(userdata as *const Mutex<Playout>) });
    let frame_bytes = 4 * playout.channels();
    let pcm = playout.starve(additional as usize / frame_bytes);
    if !pcm.is_empty() {
        // SAFETY: the stream is the one this callback was set on; pcm is valid for the call.
        unsafe {
            SDL_PutAudioStreamData(
                stream,
                pcm.as_ptr().cast::<c_void>(),
                (pcm.len() * 4) as i32,
            )
        };
    }
}

impl AudioRenderer for Audio {
    fn init(&mut self, setup: &AudioSetup) -> Result<(), i32> {
        self.cleanup();
        use rubylight_protocol::audio_ext::{CODEC_OPUS, CODEC_PCM};
        let opus = &setup.opus;
        let channels = setup.configuration.channel_count;
        let name = nightjar_core::audio::passthrough::codec_name(setup.codec);
        let pcm_bits = setup.pcm_format.map_or(16, |fmt| fmt.bits);
        let decoder = match setup.codec {
            CODEC_PCM if pcm_bits == 24 => AudioDecoder::Pcm24 {
                channels: usize::from(channels),
            },
            CODEC_PCM => AudioDecoder::Pcm {
                channels: usize::from(channels),
            },
            CODEC_OPUS => AudioDecoder::Opus(media::OpusDecoder::new(
                opus.channel_count,
                opus.streams,
                opus.coupled_streams,
                &opus.mapping,
            )?),
            _ => {
                // Never asked for (`passthrough_codecs`): refuse rather than play noise.
                eprintln!("nightjar: audio: the stream is {name}, which this client cannot play");
                return Err(-1);
            }
        };
        if setup.codec == CODEC_PCM {
            eprintln!(
                "nightjar: audio: PCM passthrough, {channels} channels, {pcm_bits}-bit, {} ms packets",
                setup.packet_duration_ms
            );
        } else if self.passthrough != 0 {
            eprintln!(
                "nightjar: audio: the PC did not offer PCM audio for {channels} channels; playing Opus"
            );
            self.shared.notify(Notice::PassthroughOpus);
        }
        let channels = decoder.channels();
        let sample_rate = if setup.codec == CODEC_PCM
            && let Some(fmt) = setup.pcm_format
        {
            fmt.rate_hz
        } else if setup.opus.sample_rate > 0 {
            setup.opus.sample_rate
        } else {
            48_000
        };
        let bit_depth = if setup.codec == CODEC_PCM {
            pcm_bits
        } else {
            32
        };
        self.shared
            .counters
            .audio_codec
            .store(setup.codec, Ordering::Relaxed);
        self.shared
            .counters
            .audio_sample_rate
            .store(sample_rate, Ordering::Relaxed);
        self.shared
            .counters
            .audio_bit_depth
            .store(bit_depth, Ordering::Relaxed);
        self.shared.counters.audio_bytes.store(0, Ordering::Relaxed);
        self.channels = channels;
        self.sample_rate = sample_rate;
        self.last_device_gen = self.shared.audio_devices_changed.load(Ordering::Acquire);
        #[cfg(windows)]
        if channels == super::super::wasapi::CHANNELS {
            self.init_wasapi(decoder, setup.samples_per_frame as usize);
            self.shared
                .counters
                .audio_channels
                .store(channels as u64, Ordering::Relaxed);
            return Ok(());
        }
        let spec = SDL_AudioSpec {
            format: SDL_AUDIO_F32,
            channels: channels as i32,
            freq: sample_rate as i32,
        };
        // SAFETY: SDL's audio subsystem is initialised; the spec outlives the call. The
        // callback's reference is released in cleanup, after the stream is destroyed.
        let device_id = if self.output_device.trim().is_empty() {
            SDL_AUDIO_DEVICE_DEFAULT_PLAYBACK
        } else {
            resolve_playback_device(&self.output_device, &playback_devices())
        };
        unsafe {
            self.stream = SDL_OpenAudioDeviceStream(device_id, &spec, None, std::ptr::null_mut());
            if self.stream.is_null() {
                // No audio device: keep streaming without sound, said once as a toast.
                self.note_no_output();
                self.playout = Some(Arc::new(Mutex::new(Playout::with_sample_rate(
                    decoder,
                    sample_rate,
                    setup.samples_per_frame as usize,
                    0,
                ))));
                return Ok(());
            }
            self.opened_device_id = device_id;
            self.output_open(true);
            log_sdl_audio_device(self.stream, channels, sample_rate);
            // How much the device takes at once: the cushion led with must cover it.
            let playout = Arc::new(Mutex::new(Playout::with_sample_rate(
                decoder,
                sample_rate,
                setup.samples_per_frame as usize,
                sdl_device_frames(self.stream, sample_rate),
            )));
            self.playout = Some(playout.clone());
            self.callback = Arc::into_raw(playout);
            if !SDL_SetAudioStreamGetCallback(
                self.stream,
                Some(conceal),
                self.callback as *mut c_void,
            ) {
                eprintln!(
                    "nightjar: late audio plays silence, not concealment ({})",
                    crate::sdl::error()
                );
                lock(&*self.callback).without_requests();
            }
            SDL_ResumeAudioStreamDevice(self.stream);
        }
        self.last_sdl_gain_bits = 1.0_f32.to_bits();
        self.sync_sdl_gain();
        self.shared
            .counters
            .audio_channels
            .store(channels as u64, Ordering::Relaxed);
        Ok(())
    }

    fn play(&mut self, packet: Option<&[u8]>) {
        if let Some(bytes) = packet {
            self.shared
                .counters
                .audio_bytes
                .fetch_add(bytes.len() as u64, Ordering::Relaxed);
        }
        self.maybe_reopen_on_hotplug();
        let Some(playout) = self.playout.as_ref().cloned() else {
            return;
        };
        // Snapshot controller sinks before acquiring `sink`/`playout` locks so we never hold
        // audio playout/stream locks across `shared.controller_audio`.
        self.controller_sinks.clear();
        if supports_controller_headphones(self.sink_sample_rate())
            && self.shared.controller_audio.has_any()
        {
            let guard = lock(&self.shared.controller_audio);
            self.controller_sinks
                .extend(guard.iter().filter_map(std::sync::Weak::upgrade));
        }
        self.play_locked(packet, &playout);
        self.controller_sinks.clear();
    }

    fn can_be_left_behind(&self) -> bool {
        // SDL has one device object per output for the whole process: opening that output again and
        // SDL_Quit both wait for a close that hangs. Without an output now, one plugged in later
        // opens through SDL too. Only the WASAPI output is this stream's own.
        #[cfg(windows)]
        {
            self.wasapi.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    fn cleanup(&mut self) {
        // Joins the render thread, which then holds no reference to the playout.
        #[cfg(windows)]
        drop(self.wasapi.take());
        if !self.stream.is_null() {
            // SAFETY: opened in init, destroyed once; the callback cannot run after this.
            unsafe { SDL_DestroyAudioStream(self.stream) };
            self.stream = std::ptr::null_mut();
        }
        if !self.callback.is_null() {
            // SAFETY: leaked by init with Arc::into_raw, released once.
            drop(unsafe { Arc::from_raw(self.callback) });
            self.callback = std::ptr::null();
        }
        self.playout = None;
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[cfg(test)]
mod drop_tests {
    use super::*;

    #[test]
    fn drop_reclaims_leaked_callback_playout_when_cleanup_was_never_called() {
        let shared = Shared::new(Arc::new(|| {}), 4);
        let playout = Arc::new(Mutex::new(Playout::new(
            AudioDecoder::Pcm { channels: 2 },
            5,
            0,
        )));
        let weak = Arc::downgrade(&playout);
        let mut audio = Audio::new(shared, 0, String::new());
        audio.playout = Some(playout.clone());
        audio.callback = Arc::into_raw(playout);
        assert_eq!(
            weak.strong_count(),
            2,
            "playout plus leaked callback reference"
        );

        drop(audio);
        assert_eq!(
            weak.strong_count(),
            0,
            "Drop must release callback Arc::into_raw"
        );
    }

    /// A hung SDL output left behind would hang the next start and the end of the app with it.
    #[test]
    fn an_open_sdl_output_is_never_left_behind() {
        let shared = Shared::new(Arc::new(|| {}), 4);
        let mut audio = Audio::new(shared, 0, String::new());
        assert!(
            !audio.can_be_left_behind(),
            "an output plugged in later opens through SDL"
        );
        audio.stream = std::ptr::NonNull::dangling().as_ptr();
        assert!(!audio.can_be_left_behind());
        // Never a real stream: nothing for the drop to close.
        audio.stream = std::ptr::null_mut();
    }

    #[test]
    fn cleanup_and_drop_are_idempotent() {
        let shared = Shared::new(Arc::new(|| {}), 4);
        let playout = Arc::new(Mutex::new(Playout::new(
            AudioDecoder::Pcm { channels: 2 },
            5,
            0,
        )));
        let weak = Arc::downgrade(&playout);
        let mut audio = Audio::new(shared, 0, String::new());
        audio.playout = Some(playout.clone());
        audio.callback = Arc::into_raw(playout);

        audio.cleanup();
        assert_eq!(weak.strong_count(), 0);
        assert!(audio.callback.is_null());
        assert!(audio.stream.is_null());
        assert!(audio.playout.is_none());

        // Calling cleanup again and then dropping must not double-free.
        audio.cleanup();
        drop(audio);
        assert_eq!(weak.strong_count(), 0);
    }

    #[test]
    fn packed_pcm24_matches_signed_scalar_and_leaves_partial_frames_alone() {
        let bytes: Vec<u8> = (0..256).map(|i| (i * 193) as u8).collect();
        for channels in [1, 2, 6, 8, 12] {
            let mut decoder = AudioDecoder::Pcm24 { channels };
            for len in 0..=bytes.len() {
                let mut actual = [2.0; 79];
                let frames = (len / (channels * 3)).min(actual.len() / channels);
                assert_eq!(
                    decoder.decode(Some(&bytes[..len]), &mut actual),
                    frames as i32
                );
                for (value, chunk) in actual[..frames * channels]
                    .iter()
                    .zip(bytes.as_chunks::<3>().0)
                {
                    let signed = i32::from_le_bytes([0, chunk[0], chunk[1], chunk[2]]) >> 8;
                    assert_eq!(*value, signed as f32 / 8_388_608.0);
                }
                assert!(actual[frames * channels..].iter().all(|v| *v == 2.0));
            }
        }
    }

    #[test]
    fn hires_pcm24_decodes_signed_samples_and_scales_96khz_playout() {
        let mut decoder = AudioDecoder::Pcm24 { channels: 2 };
        // +0.5 (+4194304 = 0x400000 -> [0x00, 0x00, 0x40]) and -1.0 (-8388608 = 0x800000 -> [0x00, 0x00, 0x80])
        let packet = [0x00, 0x00, 0x40, 0x00, 0x00, 0x80];
        let mut out = [0.0f32; 4];
        assert_eq!(decoder.decode(Some(&packet), &mut out), 1);
        assert!((out[0] - 0.5).abs() < 1e-6, "got {}", out[0]);
        assert!((out[1] - (-1.0)).abs() < 1e-6, "got {}", out[1]);

        // Stereo 24-bit Hi-Res PCM carries 200 frames/packet (1200 bytes) on the wire.
        let mut playout =
            Playout::with_sample_rate(AudioDecoder::Pcm24 { channels: 2 }, 96_000, 200, 0);
        let wire_pkt = vec![0u8; 200 * 2 * 3];
        let fed = playout.packet(Some(&wire_pkt), 0);
        // 10 ms lead at 96 kHz = 960 frames, plus 200 decoded frames = 1160 frames (2320 samples).
        assert_eq!(
            fed,
            Fed::Play {
                lead: 960,
                underrun: false
            }
        );
        assert_eq!(playout.pcm().len(), (960 + 200) * 2);
    }

    #[test]
    fn hires_714_wasapi_resampler_converts_all_hires_rates_to_48khz() {
        for (src_rate, packet_frames) in [(44_100u32, 220usize), (88_200, 220), (96_000, 200)] {
            let channels = 12usize;
            let decoder = AudioDecoder::Pcm24 { channels }.with_target_rate(src_rate, WASAPI_RATE);
            let scaled = scaled_frame_samples(src_rate, WASAPI_RATE, packet_frames);
            let mut playout = Playout::with_sample_rate(decoder, WASAPI_RATE, scaled, 0);

            // Feed 10 packets of a +0.5 constant ramp (each channel constant +0.5 -> [0x00, 0x00, 0x40])
            // and verify WASAPI receives valid 48 kHz frames at expected scaled rate without clipping.
            let mut pkt = Vec::with_capacity(packet_frames * channels * 3);
            for _ in 0..packet_frames * channels {
                pkt.extend_from_slice(&[0x00, 0x00, 0x40]);
            }
            let mut total_out_frames = 0usize;
            for i in 0..10 {
                let fed = playout.packet(Some(&pkt), if i == 0 { 0 } else { 480 });
                let lead = match fed {
                    Fed::Play { lead, .. } => lead,
                    other => panic!("{src_rate} Hz packet {i} unexpected status: {other:?}"),
                };
                let pcm = &playout.pcm()[lead * channels..];
                assert!(!pcm.is_empty());
                assert!(pcm.iter().all(|&s| (s - 0.5).abs() < 1e-4));
                total_out_frames += pcm.len() / channels;
            }
            let expected = (10 * packet_frames) * WASAPI_RATE as usize / src_rate as usize;
            assert!(
                total_out_frames.abs_diff(expected) <= 2,
                "{src_rate} Hz resampled {total_out_frames} vs expected ~{expected}"
            );
        }
    }

    #[test]
    fn resampler_phase_stays_clamped_after_output_truncation() {
        let mut decoder = AudioDecoder::Pcm { channels: 1 }.with_target_rate(96_000, 48_000);
        // 100 s16le frames at +0.5 (16384 = 0x4000), fed into a 10-frame buffer to force early truncation.
        let pkt: Vec<u8> = std::iter::repeat_n([0x00u8, 0x40], 100).flatten().collect();
        let mut tiny_out = [0.0f32; 10];
        assert_eq!(decoder.decode(Some(&pkt), &mut tiny_out), 10);
        if let AudioDecoder::Resample { phase, .. } = &decoder {
            assert!(
                *phase >= -1.0,
                "phase must never fall below -1.0, got {phase}"
            );
        }
        // Next packet steps from 0.25 to 0.75: if phase were < -1.0, interpolation would extrapolate
        // well outside [0.25, 0.75].
        let next_pkt: Vec<u8> = (0..100)
            .flat_map(|i| {
                let sample = if i == 0 { 8192i16 } else { 24576i16 };
                sample.to_le_bytes()
            })
            .collect();
        let mut full_out = [0.0f32; 128];
        let frames = decoder.decode(Some(&next_pkt), &mut full_out) as usize;
        assert!(frames > 0);
        assert!(
            full_out[..frames]
                .iter()
                .all(|&s| (0.24..=0.76).contains(&s)),
            "truncated resampler phase extrapolated out of bounds: {:?}",
            &full_out[..frames.min(8)]
        );
    }

    #[test]
    fn sdl_device_summary_reports_channel_map_and_flags_surround_downmix() {
        let exact = describe_sdl_audio_device("pipewire", 8, 48_000, 8, 48_000, 256, None);
        assert!(exact.contains("SDL pipewire, stream 8 ch 48000 Hz -> device 8 ch 48000 Hz"));
        assert!(exact.contains("channel map default"));
        assert!(!exact.contains("downmixing"));

        let mapped = describe_sdl_audio_device(
            "pipewire",
            8,
            48_000,
            8,
            48_000,
            512,
            Some(&[0, 1, 2, 3, 4, 5, 6, 7]),
        );
        assert!(mapped.contains("channel map [0, 1, 2, 3, 4, 5, 6, 7]"));
        assert!(!mapped.contains("downmixing"));

        let downmixed = describe_sdl_audio_device("pipewire", 8, 48_000, 2, 48_000, 256, None);
        assert!(downmixed.contains("downmixing"));
    }

    #[test]
    fn surround_51_and_71_pcm_preserve_channel_isolation_through_playout() {
        for (channels, frame_samples) in [(6usize, 96usize), (8usize, 48usize)] {
            for active_ch in 0..channels {
                let mut playout = Playout::with_sample_rate(
                    AudioDecoder::Pcm { channels },
                    48_000,
                    frame_samples,
                    0,
                );
                let mut wire = Vec::with_capacity(frame_samples * channels * 2);
                for _ in 0..frame_samples {
                    for ch in 0..channels {
                        let sample: i16 = if ch == active_ch { 16384 } else { 0 };
                        wire.extend_from_slice(&sample.to_le_bytes());
                    }
                }
                let Fed::Play { lead, .. } = playout.packet(Some(&wire), 0) else {
                    panic!("expected Play for {channels}ch channel {active_ch}");
                };
                let active_pcm = &playout.pcm()[lead * channels..];
                assert_eq!(active_pcm.len(), frame_samples * channels);
                for frame in active_pcm.chunks_exact(channels) {
                    for (ch, &sample) in frame.iter().enumerate() {
                        if ch == active_ch {
                            assert!(
                                (sample - 0.5).abs() < 1e-4,
                                "{channels}ch ch {ch}: {sample}"
                            );
                        } else {
                            assert_eq!(sample, 0.0, "{channels}ch crosstalk into ch {ch}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn surround_51_and_71_preserve_channel_isolation_through_sdl_postmix() {
        use std::sync::Condvar;
        use std::time::{Duration, Instant};

        let _guard = crate::sdl::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        struct SdlAudioGuard;
        impl Drop for SdlAudioGuard {
            fn drop(&mut self) {
                // SAFETY: serialized under `sdl::TEST_LOCK`.
                unsafe {
                    SDL_QuitSubSystem(SDL_INIT_AUDIO);
                    SDL_ResetHint(SDL_HINT_AUDIO_DRIVER);
                }
            }
        }

        struct PostmixStreamGuard {
            stream: *mut SDL_AudioStream,
            devid: SDL_AudioDeviceID,
        }
        impl Drop for PostmixStreamGuard {
            fn drop(&mut self) {
                // SAFETY: clears postmix callback and destroys stream (stopping device thread)
                // before `capture` drops, even if an assertion unwinds.
                unsafe {
                    if self.devid.0 != 0 {
                        let _ = SDL_SetAudioPostmixCallback(self.devid, None, std::ptr::null_mut());
                    }
                    if !self.stream.is_null() {
                        SDL_DestroyAudioStream(self.stream);
                    }
                }
            }
        }

        struct Capture {
            channels: usize,
            peaks: Vec<f32>,
            saw_signal: bool,
        }

        unsafe extern "C" fn postmix(
            userdata: *mut c_void,
            spec: *const SDL_AudioSpec,
            buffer: *mut f32,
            buflen: i32,
        ) {
            if userdata.is_null() || spec.is_null() || buffer.is_null() || buflen <= 0 {
                return;
            }
            // SAFETY: userdata points to the live `(Mutex<Capture>, Condvar)` until `PostmixStreamGuard` drops.
            let pair = unsafe { &*(userdata as *const (Mutex<Capture>, Condvar)) };
            let spec = unsafe { &*spec };
            let count = (buflen as usize) / std::mem::size_of::<f32>();
            let samples = unsafe { std::slice::from_raw_parts(buffer, count) };
            let ch_count = spec.channels.max(0) as usize;
            let mut state = pair.0.lock().unwrap_or_else(|e| e.into_inner());
            if state.channels == 0 {
                state.channels = ch_count;
                state.peaks.resize(ch_count, 0.0);
            }
            if ch_count == state.channels && ch_count > 0 {
                for frame in samples.chunks_exact(ch_count) {
                    for (ch, &s) in frame.iter().enumerate() {
                        let a = s.abs();
                        if a > state.peaks[ch] {
                            state.peaks[ch] = a;
                        }
                        if a > 0.25 {
                            state.saw_signal = true;
                        }
                    }
                }
            }
            if state.saw_signal {
                pair.1.notify_all();
            }
        }

        // SAFETY: serialized under `sdl::TEST_LOCK` with override priority so an ambient
        // `SDL_AUDIO_DRIVER=dummy` environment variable never fails `SDL_SetHint`.
        unsafe {
            SDL_QuitSubSystem(SDL_INIT_AUDIO);
            assert!(SDL_SetHintWithPriority(
                SDL_HINT_AUDIO_DRIVER,
                c"dummy".as_ptr(),
                SDL_HINT_OVERRIDE,
            ));
            assert!(SDL_InitSubSystem(SDL_INIT_AUDIO));
            let drv = SDL_GetCurrentAudioDriver();
            assert!(!drv.is_null());
            assert_eq!(
                std::ffi::CStr::from_ptr(drv).to_str().unwrap_or(""),
                "dummy"
            );
        }
        let _sdl_guard = SdlAudioGuard;

        for (channels, frame_samples) in [(6usize, 96usize), (8usize, 48usize)] {
            for active_ch in 0..channels {
                let mut playout = Playout::with_sample_rate(
                    AudioDecoder::Pcm { channels },
                    48_000,
                    frame_samples,
                    0,
                );
                let mut wire = Vec::with_capacity(frame_samples * channels * 2);
                for _ in 0..frame_samples {
                    for ch in 0..channels {
                        let sample: i16 = if ch == active_ch { 16384 } else { 0 };
                        wire.extend_from_slice(&sample.to_le_bytes());
                    }
                }
                let Fed::Play { lead, .. } = playout.packet(Some(&wire), 0) else {
                    panic!("expected Play for {channels}ch channel {active_ch}");
                };
                let active_pcm = playout.pcm()[lead * channels..].to_vec();

                let spec = SDL_AudioSpec {
                    format: SDL_AUDIO_F32,
                    channels: channels as i32,
                    freq: 48_000,
                };
                // Declared strictly BEFORE `stream_guard` so `stream_guard` always drops first.
                let capture = Box::new((
                    Mutex::new(Capture {
                        channels: 0,
                        peaks: Vec::new(),
                        saw_signal: false,
                    }),
                    Condvar::new(),
                ));
                let capture_ptr = (&*capture as *const (Mutex<Capture>, Condvar)) as *mut c_void;

                // SAFETY: SDL audio initialized on dummy driver; `stream_guard` clears postmix
                // and stops the audio thread before `capture` drops even on unwind.
                let raw_stream = unsafe {
                    SDL_OpenAudioDeviceStream(
                        SDL_AUDIO_DEVICE_DEFAULT_PLAYBACK,
                        &spec,
                        None,
                        std::ptr::null_mut(),
                    )
                };
                assert!(
                    !raw_stream.is_null(),
                    "failed to open {channels}ch SDL stream"
                );
                let devid = unsafe { SDL_GetAudioStreamDevice(raw_stream) };
                let stream_guard = PostmixStreamGuard {
                    stream: raw_stream,
                    devid,
                };
                unsafe {
                    assert!(SDL_SetAudioPostmixCallback(
                        stream_guard.devid,
                        Some(postmix),
                        capture_ptr
                    ));
                    // Push ~60 ms of PCM so the dummy audio thread mixes multiple device callbacks.
                    let repeat = (48_000 / 16) / frame_samples + 1;
                    let byte_len = std::mem::size_of_val(active_pcm.as_slice()) as i32;
                    for _ in 0..repeat {
                        assert!(SDL_PutAudioStreamData(
                            stream_guard.stream,
                            active_pcm.as_ptr().cast(),
                            byte_len
                        ));
                    }
                    assert!(SDL_ResumeAudioStreamDevice(stream_guard.stream));
                }

                let deadline = Instant::now() + Duration::from_secs(2);
                let mut state = capture.0.lock().unwrap_or_else(|e| e.into_inner());
                while !state.saw_signal {
                    let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    let (guard, timeout) = capture
                        .1
                        .wait_timeout(state, rem)
                        .unwrap_or_else(|e| e.into_inner());
                    state = guard;
                    if timeout.timed_out() {
                        break;
                    }
                }
                let result_channels = state.channels;
                let peaks = state.peaks.clone();
                let saw_signal = state.saw_signal;
                drop(state);
                drop(stream_guard);

                assert!(
                    saw_signal,
                    "{channels}ch ch {active_ch}: postmix saw no audio"
                );
                assert_eq!(
                    result_channels, channels,
                    "{channels}ch ch {active_ch}: SDL postmix downmixed to {result_channels}ch"
                );
                assert!(
                    (peaks[active_ch] - 0.5).abs() < 0.02,
                    "{channels}ch ch {active_ch}: expected ~0.5 peak, got {:?}",
                    peaks
                );
                for (ch, &peak) in peaks.iter().enumerate() {
                    if ch != active_ch {
                        assert!(
                            peak < 1e-4,
                            "{channels}ch ch {active_ch}: crosstalk into ch {ch}: {:?}",
                            peaks
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn controller_headphones_guard_only_routes_48khz_streams() {
        assert!(supports_controller_headphones(48_000));
        for rate in [44_100, 88_200, 96_000, 176_400, 192_000] {
            assert!(
                !supports_controller_headphones(rate),
                "{rate} Hz Hi-Res PCM must bypass 48 kHz DualSense USB headphones"
            );
        }
    }

    #[test]
    fn external_route_transitions_clear_once_on_entry_and_stop_only_on_exit() {
        let mut playout = Playout::new(AudioDecoder::Pcm { channels: 2 }, 5, 480);
        let pkt: Vec<u8> = (0..480).flat_map(|_| 8192i16.to_le_bytes()).collect();
        assert!(matches!(
            playout.packet(Some(&pkt), 0),
            Fed::Play { lead: 480, .. }
        ));

        // false -> true: clears main sink once, marks playout externally routed without stopping.
        let mut clears = 0usize;
        apply_external_route_transition(&mut playout, false, true, || clears += 1);
        assert_eq!(clears, 1);
        assert!(playout.is_external_routed());

        // true -> true across steady packets and lost packets: never clears main sink again.
        for _ in 0..5 {
            assert_eq!(
                playout.packet(None, 0),
                Fed::Play {
                    lead: 0,
                    underrun: false,
                }
            );
            apply_external_route_transition(&mut playout, true, true, || clears += 1);
        }
        assert_eq!(
            clears, 1,
            "steady external routing must not clear sink per packet"
        );
        assert!(playout.is_external_routed());
        assert!(playout.starve(480).is_empty());

        // true -> false: stops playout once so main sink restarts with fresh silence lead.
        apply_external_route_transition(&mut playout, true, false, || clears += 1);
        assert_eq!(clears, 1);
        assert!(!playout.is_external_routed());
        assert_eq!(
            playout.packet(Some(&pkt), 0),
            Fed::Play {
                lead: 480,
                underrun: false,
            }
        );
    }

    #[test]
    fn effective_stream_gain_clamps_mutes_and_handles_non_finite() {
        assert_eq!(effective_stream_gain(1.0_f32.to_bits(), false), 1.0);
        assert_eq!(effective_stream_gain(0.5_f32.to_bits(), false), 0.5);
        assert_eq!(effective_stream_gain(0.0_f32.to_bits(), false), 0.0);
        assert_eq!(effective_stream_gain(2.5_f32.to_bits(), false), 1.0);
        assert_eq!(effective_stream_gain((-0.4_f32).to_bits(), false), 0.0);
        assert_eq!(effective_stream_gain(f32::NAN.to_bits(), false), 1.0);
        assert_eq!(effective_stream_gain(f32::INFINITY.to_bits(), false), 1.0);
        // Mute overrides any stored gain cleanly.
        assert_eq!(effective_stream_gain(1.0_f32.to_bits(), true), 0.0);
        assert_eq!(effective_stream_gain(0.75_f32.to_bits(), true), 0.0);

        let mut dst = Vec::new();
        scale_pcm_into(&[0.5, -0.5, 1.0], 0.5, &mut dst);
        assert_eq!(dst, [0.25, -0.25, 0.5]);
        scale_pcm_into(&[0.5, -0.5, 1.0], 0.0, &mut dst);
        assert_eq!(dst, [0.0, 0.0, 0.0]);
    }

    #[test]
    fn audio_haptics_downmix_silences_when_muted_and_scales_with_local_gain() {
        let pcm = [0.8f32, 0.4, -0.6, -0.2];
        let mut out = [999i16; 4];

        // Muted (local_gain <= 0.0) writes 0 frames so audio_haptics_ring is skipped.
        assert_eq!(downmix_haptics_mono(&pcm, 2, 0.0, &mut out), 0);
        assert_eq!(downmix_haptics_mono(&pcm, 2, -0.5, &mut out), 0);

        // Unity gain writes full stereo downmix: (0.8+0.4)/2 = 0.6, (-0.6-0.2)/2 = -0.4.
        let n_unity = downmix_haptics_mono(&pcm, 2, 1.0, &mut out);
        assert_eq!(n_unity, 2);
        assert!((i32::from(out[0]) - (0.6 * 32767.0) as i32).abs() <= 1);
        assert!((i32::from(out[1]) - (-0.4 * 32767.0) as i32).abs() <= 1);

        // Half gain scales haptics amplitude cleanly by 0.5.
        let n_half = downmix_haptics_mono(&pcm, 2, 0.5, &mut out);
        assert_eq!(n_half, 2);
        assert!((i32::from(out[0]) - (0.3 * 32767.0) as i32).abs() <= 1);
        assert!((i32::from(out[1]) - (-0.2 * 32767.0) as i32).abs() <= 1);
    }

    #[test]
    fn headphone_pcm_scratch_reuses_reserved_allocation_across_packets() {
        let mut scratch = Vec::with_capacity(HEADPHONE_SCRATCH_MIN_FRAMES * 2);
        let initial_ptr = scratch.as_ptr();
        let initial_cap = scratch.capacity();

        let packet = vec![0.5f32; 480];
        for gain in [0.5f32, 0.25, 0.0, 0.8] {
            scale_pcm_into(&packet, gain, &mut scratch);
            assert_eq!(scratch.len(), packet.len());
            assert_eq!(
                scratch.as_ptr(),
                initial_ptr,
                "reusable headphone scratch must not reallocate under audio/playout locks"
            );
            assert_eq!(scratch.capacity(), initial_cap);
        }
    }
}
