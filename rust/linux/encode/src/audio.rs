//! AC3 and E-AC3 for audio passthrough: frames of 1536 samples at 48 kHz.
use crate::Error;
use std::ffi::{CStr, c_char, c_int};

pub const FRAME_SAMPLES: usize = 1536;
const ROOM: usize = 256;

#[repr(C)]
struct Raw {
    _private: [u8; 0],
}
unsafe extern "C" {
    fn rl_audio_open(
        eac3: c_int,
        channels: c_int,
        bitrate: c_int,
        error: *mut c_char,
        room: usize,
    ) -> *mut Raw;
    fn rl_audio_close(a: *mut Raw);
    fn rl_audio_encode(
        a: *mut Raw,
        samples: *const f32,
        data: *mut *const u8,
        error: *mut c_char,
        room: usize,
    ) -> c_int;
    fn rl_audio_decode(
        a: *mut Raw,
        data: *const u8,
        size: c_int,
        out: *mut f32,
        limit: c_int,
        channels: *mut c_int,
        error: *mut c_char,
        room: usize,
    ) -> c_int;
}

struct Codec(std::ptr::NonNull<Raw>);
// SAFETY: FFmpeg ties no codec to a thread, and every call has `&mut`.
unsafe impl Send for Codec {}
impl Codec {
    fn open(eac3: bool, channels: u8, bitrate: i32) -> Result<Self, Error> {
        let mut error = [0; ROOM];
        // SAFETY: plain values and room for the error.
        let raw = unsafe {
            rl_audio_open(
                eac3.into(),
                channels.into(),
                bitrate,
                error.as_mut_ptr(),
                ROOM,
            )
        };
        std::ptr::NonNull::new(raw)
            .map(Self)
            .ok_or_else(|| text(&error))
    }
}
impl Drop for Codec {
    fn drop(&mut self) {
        // SAFETY: opened once, closed once.
        unsafe { rl_audio_close(self.0.as_ptr()) }
    }
}
fn text(error: &[c_char; ROOM]) -> Error {
    // SAFETY: snprintf ends the text.
    Error(
        unsafe { CStr::from_ptr(error.as_ptr()) }
            .to_string_lossy()
            .into_owned(),
    )
}

pub struct Encoder {
    codec: Codec,
    channels: usize,
}
impl Encoder {
    pub fn new(eac3: bool, channels: u8, bitrate: u32) -> Result<Self, Error> {
        if ![2, 6, 8].contains(&channels) || !(32_000..=6_144_000).contains(&bitrate) {
            return Err(Error(format!(
                "no AC3 for {channels} channels at {bitrate} bit/s"
            )));
        }
        Ok(Self {
            codec: Codec::open(eac3, channels, bitrate as i32)?,
            channels: channels.into(),
        })
    }
    /// One frame of interleaved samples.
    pub fn encode(&mut self, samples: &[f32], out: &mut Vec<u8>) -> Result<(), Error> {
        out.clear();
        if samples.len() != FRAME_SAMPLES * self.channels {
            return Err(Error(format!(
                "{} samples are not one frame",
                samples.len()
            )));
        }
        let (mut data, mut error) = (std::ptr::null(), [0; ROOM]);
        // SAFETY: the samples are one frame, checked above.
        let size = unsafe {
            rl_audio_encode(
                self.codec.0.as_ptr(),
                samples.as_ptr(),
                &mut data,
                error.as_mut_ptr(),
                ROOM,
            )
        };
        let size = usize::try_from(size).map_err(|_| text(&error))?;
        // SAFETY: the packet holds `size` bytes until the next call.
        out.extend_from_slice(unsafe { std::slice::from_raw_parts(data, size) });
        Ok(())
    }
}
pub struct Decoder(Codec);
impl Decoder {
    pub fn new(eac3: bool) -> Result<Self, Error> {
        Codec::open(eac3, 2, 0).map(Self)
    }
    /// One frame's channel count and interleaved samples.
    pub fn decode(&mut self, frame: &[u8]) -> Result<(usize, Vec<f32>), Error> {
        let mut out = vec![0.; FRAME_SAMPLES * 16];
        let (mut channels, mut error) = (0, [0; ROOM]);
        let size = c_int::try_from(frame.len()).map_err(|_| Error("frame too large".into()))?;
        // SAFETY: both buffers live through the call and are passed with their sizes.
        let count = unsafe {
            rl_audio_decode(
                self.0.0.as_ptr(),
                frame.as_ptr(),
                size,
                out.as_mut_ptr(),
                out.len() as c_int,
                &mut channels,
                error.as_mut_ptr(),
                ROOM,
            )
        };
        let count = usize::try_from(count).map_err(|_| text(&error))?;
        out.truncate(count * channels as usize);
        Ok((channels as usize, out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tone_survives_the_round_trip() {
        for (eac3, channels, bitrate) in
            [(false, 2, 192_000), (false, 6, 640_000), (true, 6, 768_000)]
        {
            let mut encoder = Encoder::new(eac3, channels, bitrate).unwrap();
            let mut decoder = Decoder::new(eac3).unwrap();
            let mut frame = vec![];
            let mut peak = 0f32;
            for n in 0..6 {
                let samples: Vec<f32> = (0..FRAME_SAMPLES)
                    .flat_map(|i| {
                        let t = (n * FRAME_SAMPLES + i) as f32 / 48_000.;
                        let value = (t * 440. * std::f32::consts::TAU).sin() * 0.5;
                        (0..channels).map(move |c| if c == 0 { value } else { 0. })
                    })
                    .collect();
                encoder.encode(&samples, &mut frame).unwrap();
                let (got, out) = decoder.decode(&frame).unwrap();
                assert_eq!((got, out.len()), (channels.into(), FRAME_SAMPLES * got));
                if n > 2 {
                    peak = out.iter().step_by(got).fold(peak, |a, b| a.max(b.abs()));
                }
            }
            assert!((0.4..0.6).contains(&peak), "{peak}");
        }
        assert!(Encoder::new(false, 3, 192_000).is_err());
    }
}
