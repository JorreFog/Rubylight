//! Covering the physical monitors while a stream runs. A Wayland client cannot keep its window
//! out of a compositor's capture, so a curtain would hide the stream too; the exclusive layout,
//! which switches the monitors off, gives the same privacy.
use anyhow::{Result, bail};
use butterpollo_config::config::PrivacyCurtainMode;

#[derive(Clone)]
pub struct PosterBitmap {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}
pub struct CurtainSpec {
    pub mode: PrivacyCurtainMode,
    pub captured_output: Option<String>,
    pub poster: Option<PosterBitmap>,
}
pub struct CurtainHandle(std::convert::Infallible);
impl CurtainHandle {
    pub fn monitors_covered(&self) -> u32 {
        match self.0 {}
    }
    pub fn show(
        _spec: CurtainSpec,
        _on_emergency_dismiss: impl Fn() + Send + 'static,
    ) -> Result<Self> {
        bail!(
            "the privacy curtain is not available on Linux; the exclusive display layout switches the monitors off instead"
        )
    }
}
