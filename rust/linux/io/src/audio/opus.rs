//! Opus, from the system's library.
use anyhow::{Context, Result, bail};
use std::{ffi::c_void, path::Path};

/// The system's libopus, or one beside the host's own files.
fn open_library(directory: &Path) -> Result<libloading::Library> {
    let own = directory.join("libopus.so.0");
    let path = if own.is_file() {
        own.as_path()
    } else {
        Path::new("libopus.so.0")
    };
    // SAFETY: libopus runs no code when it is loaded.
    unsafe { libloading::Library::new(path) }.with_context(|| format!("loading {}", path.display()))
}
/// The most an Opus packet may take: room for RTP, AES padding and parity headers is left
/// within the previous Moonlight receiver's fixed 1400-byte UDP buffer.
const OPUS_PACKET_ROOM: usize = 1360;
type Create = unsafe extern "C" fn(i32, i32, i32, i32, *const u8, i32, *mut i32) -> *mut c_void;
type Encode = unsafe extern "C" fn(*mut c_void, *const f32, i32, *mut u8, i32) -> i32;
type Destroy = unsafe extern "C" fn(*mut c_void);
type Ctl = unsafe extern "C" fn(*mut c_void, i32, ...) -> i32;
pub struct Opus {
    state: *mut c_void,
    encode: Encode,
    destroy: Destroy,
    _library: libloading::Library,
    channels: usize,
    /// Each packet's room, made once.
    output: Vec<u8>,
}
impl Opus {
    pub fn new(directory: &Path, channels: usize, quality: bool) -> Result<Self> {
        Self::new_layout(
            directory,
            &butterpollo_media_policy::audio::OpusLayout::select(channels, quality, None)?,
        )
    }
    pub fn new_layout(
        directory: &Path,
        layout: &butterpollo_media_policy::audio::OpusLayout,
    ) -> Result<Self> {
        Self::new_layout_duration(directory, layout, 5)
    }
    pub fn new_layout_duration(
        directory: &Path,
        layout: &butterpollo_media_policy::audio::OpusLayout,
        packet_ms: u8,
    ) -> Result<Self> {
        if !matches!(packet_ms, 5 | 10 | 20) {
            bail!("unsupported Opus packet duration");
        }
        // High-quality surround at 10/20ms otherwise exceeds Moonlight's
        // fixed UDP buffer. Opus can silently starve the last coded stream
        // when only its output buffer is capped. Bound CBR before encoding,
        // reserving space for each self-delimited stream's length fields.
        let packet_bitrate = (1360 - layout.streams * 4) * 8000 / i32::from(packet_ms);
        let bitrate = layout.bitrate.min(packet_bitrate);
        // SAFETY: the symbol types match libopus, `layout.mapping` has `channels` entries, and
        // `library` is kept in `Self` with its function pointers.
        unsafe {
            let library = open_library(directory)?;
            let create: libloading::Symbol<Create> =
                library.get(b"opus_multistream_encoder_create\0")?;
            let encode = *library.get::<Encode>(b"opus_multistream_encode_float\0")?;
            let destroy = *library.get::<Destroy>(b"opus_multistream_encoder_destroy\0")?;
            let ctl = *library.get::<Ctl>(b"opus_multistream_encoder_ctl\0")?;
            let mut error = 0;
            let state = create(
                48000,
                layout.channels as i32,
                layout.streams,
                layout.coupled,
                layout.mapping.as_ptr(),
                2051,
                &mut error,
            );
            if error != 0 || state.is_null() {
                bail!("Opus initialization failed: {error}");
            }
            let encoder = Self {
                state,
                encode,
                destroy,
                _library: library,
                channels: layout.channels,
                output: vec![0; OPUS_PACKET_ROOM],
            };
            for (request, value) in [(4002, bitrate), (4006, 0i32)] {
                let result = ctl(state, request, value);
                if result != 0 {
                    bail!("Opus control {request} failed: {result}");
                }
            }
            Ok(encoder)
        }
    }
    pub fn encode(&mut self, samples: &[f32]) -> Result<Vec<u8>> {
        self.encode_frame(samples).map(<[u8]>::to_vec)
    }
    /// As [`Self::encode`], in the encoder's own room: the audio thread's way, which makes
    /// nothing per packet.
    pub fn encode_frame(&mut self, samples: &[f32]) -> Result<&[u8]> {
        if !samples.len().is_multiple_of(self.channels) {
            bail!("incomplete audio frame");
        }
        // SAFETY: `self.state` is a live encoder, `samples` holds whole frames for `channels`, and
        // `self.output` is writable for the length passed.
        let n = unsafe {
            (self.encode)(
                self.state,
                samples.as_ptr(),
                (samples.len() / self.channels) as i32,
                self.output.as_mut_ptr(),
                self.output.len() as i32,
            )
        };
        if n < 0 {
            bail!("Opus encoding error {n}");
        }
        // The room stays whole: the next packet is allowed the same length.
        Ok(&self.output[..n as usize])
    }
}
impl Drop for Opus {
    fn drop(&mut self) {
        // SAFETY: `self.state` came from opus_multistream_encoder_create and is destroyed once,
        // here.
        unsafe {
            (self.destroy)(self.state);
        }
    }
}

type DecoderCreate = unsafe extern "C" fn(i32, i32, *mut i32) -> *mut c_void;
type Decode = unsafe extern "C" fn(*mut c_void, *const u8, i32, *mut f32, i32, i32) -> i32;
type PacketSamples = unsafe extern "C" fn(*const c_void, *const u8, i32) -> i32;
/// Longest Opus frame, 120 ms at 48 kHz.
const MAX_OPUS_FRAMES: usize = 5760;
struct DecoderOps {
    state: *mut c_void,
    decode: Decode,
    samples: PacketSamples,
}

fn decode_opus_with(
    ops: DecoderOps,
    last_frames: &mut usize,
    packet: Option<&[u8]>,
    fec: bool,
    out: &mut Vec<f32>,
) -> Result<usize> {
    let (data, length) = packet.map_or((std::ptr::null(), 0), |p| (p.as_ptr(), p.len() as i32));
    let fec_flag = fec && packet.is_some();
    let frames = match packet {
        // In-band FEC (`fec == true`) reconstructs the lost frame prior to `packet`,
        // whose duration is `*last_frames` rather than `packet`'s `nb_samples`.
        Some(_) if !fec => {
            // SAFETY: `ops.state` is a live decoder and `data` is readable for `length` bytes.
            match unsafe { (ops.samples)(ops.state, data, length) } {
                n if n > 0 && (n as usize) <= MAX_OPUS_FRAMES => n as usize,
                n => bail!("invalid Opus packet ({n})"),
            }
        }
        _ => *last_frames,
    };
    let start = out.len();
    out.resize(start + frames, 0.);
    // SAFETY: `ops.state` is a live decoder, `data` is null or readable for `length` bytes,
    // and `out` has room for `frames` mono samples after `start`.
    let n = unsafe {
        (ops.decode)(
            ops.state,
            data,
            length,
            out[start..].as_mut_ptr(),
            frames as i32,
            i32::from(fec_flag),
        )
    };
    if n < 0 || (n as usize) > frames {
        out.truncate(start);
        bail!("Opus decoding error {n}");
    }
    out.truncate(start + n as usize);
    if !fec && packet.is_some() {
        *last_frames = n as usize;
    }
    Ok(n as usize)
}

/// A mono 48 kHz Opus decoder, for a client's microphone.
pub struct OpusDecoder {
    state: *mut c_void,
    decode: Decode,
    samples: PacketSamples,
    ctl: Ctl,
    destroy: Destroy,
    _library: libloading::Library,
    /// The last frame's length, for concealing the next one.
    frames: usize,
}
// SAFETY: the decoder state is used only through `&mut self`.
unsafe impl Send for OpusDecoder {}
impl OpusDecoder {
    pub fn new(directory: &Path) -> Result<Self> {
        // SAFETY: the symbol types match libopus, and `library` is kept in `Self` with its
        // function pointers.
        unsafe {
            let library = open_library(directory)?;
            let create = *library.get::<DecoderCreate>(b"opus_decoder_create\0")?;
            let decode = *library.get::<Decode>(b"opus_decode_float\0")?;
            let samples = *library.get::<PacketSamples>(b"opus_decoder_get_nb_samples\0")?;
            let ctl = *library.get::<Ctl>(b"opus_decoder_ctl\0")?;
            let destroy = *library.get::<Destroy>(b"opus_decoder_destroy\0")?;
            let mut error = 0;
            let state = create(48000, 1, &mut error);
            if error != 0 || state.is_null() {
                bail!("Opus decoder initialization failed: {error}");
            }
            Ok(Self {
                state,
                decode,
                samples,
                ctl,
                destroy,
                _library: library,
                frames: 960,
            })
        }
    }
    /// Forgets the previous speech, for a stream that starts again.
    pub fn reset(&mut self) {
        // SAFETY: `self.state` is a live decoder; OPUS_RESET_STATE takes no argument.
        unsafe {
            (self.ctl)(self.state, 4028);
        }
    }
    /// Appends a frame to `out` and returns its length: `packet` decoded,
    /// the frame before it from its in-band FEC when `fec` is set, or a
    /// concealed frame when there is no packet.
    pub fn decode(
        &mut self,
        packet: Option<&[u8]>,
        fec: bool,
        out: &mut Vec<f32>,
    ) -> Result<usize> {
        decode_opus_with(
            DecoderOps {
                state: self.state,
                decode: self.decode,
                samples: self.samples,
            },
            &mut self.frames,
            packet,
            fec,
            out,
        )
    }
}
impl Drop for OpusDecoder {
    fn drop(&mut self) {
        // SAFETY: `self.state` came from opus_decoder_create and is destroyed once, here.
        unsafe {
            (self.destroy)(self.state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tone_survives_the_encoder() {
        let mut encoder = Opus::new(Path::new("/"), 2, false).unwrap();
        let mut decoder = OpusDecoder::new(Path::new("/")).unwrap();
        let mut heard = vec![];
        for packet in 0..40 {
            let samples: Vec<f32> = (0..240)
                .flat_map(|i| {
                    let t = (packet * 240 + i) as f32 / 48_000.;
                    [(t * 440. * std::f32::consts::TAU).sin() * 0.5; 2]
                })
                .collect();
            let bytes = encoder.encode_frame(&samples).unwrap();
            assert!(bytes.len() <= OPUS_PACKET_ROOM);
            decoder.decode(Some(bytes), false, &mut heard).unwrap();
        }
        assert_eq!(heard.len(), 40 * 240);
        let tail = &heard[4800..];
        let rms = (tail.iter().map(|v| v * v).sum::<f32>() / tail.len() as f32).sqrt();
        assert!((0.3..0.4).contains(&rms), "{rms}");
    }
}
