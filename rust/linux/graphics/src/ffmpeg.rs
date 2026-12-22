//! AC3 and E-AC3 for audio passthrough, with the system's FFmpeg. Upstream loads its own build
//! from the host's folder, which the `directory` arguments name; it is not used here.
use anyhow::Result;
pub use rubylight_linux_encode::audio::FRAME_SAMPLES;
use rubylight_linux_encode::audio::{Decoder, Encoder};
use std::path::Path;

pub struct Ac3Encoder(Encoder);
impl Ac3Encoder {
    pub fn new(_directory: &Path, eac3: bool, channels: u8, bitrate: u32) -> Result<Self> {
        Ok(Self(Encoder::new(eac3, channels, bitrate)?))
    }
    /// One frame of [`FRAME_SAMPLES`] interleaved samples per channel.
    pub fn encode(&mut self, samples: &[f32]) -> Result<Vec<u8>> {
        let mut out = vec![];
        self.encode_into(samples, &mut out)?;
        Ok(out)
    }
    pub fn encode_into(&mut self, samples: &[f32], out: &mut Vec<u8>) -> Result<()> {
        Ok(self.0.encode(samples, out)?)
    }
}
pub struct Ac3Decoder(Decoder);
impl Ac3Decoder {
    pub fn new(_directory: &Path, eac3: bool) -> Result<Self> {
        Ok(Self(Decoder::new(eac3)?))
    }
    pub fn decode(&mut self, frame: &[u8]) -> Result<(usize, Vec<f32>)> {
        Ok(self.0.decode(frame)?)
    }
}
/// Whether FFmpeg encodes stereo AC3 and E-AC3, before the host offers them.
pub fn probe(directory: &Path) -> Result<()> {
    Ac3Encoder::new(directory, false, 2, 192_000)?;
    Ac3Encoder::new(directory, true, 2, 256_000)?;
    Ok(())
}
