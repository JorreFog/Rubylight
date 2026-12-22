//! RTX HDR: NVIDIA's RTX Video SDK runs this filter on Direct3D only.
use crate::capture::GpuImage;
use anyhow::{Result, bail};

pub struct Filter(std::convert::Infallible);
impl Filter {
    pub fn new_gpu(_image: &GpuImage, _parameters: [u32; 4]) -> Result<Self> {
        bail!("RTX HDR needs Windows")
    }
    pub fn set_parameters(&mut self, _parameters: [u32; 4]) {
        match self.0 {}
    }
    pub fn parameters(&self) -> [u32; 4] {
        match self.0 {}
    }
    pub fn apply_gpu(&mut self, _image: &GpuImage) -> Result<GpuImage> {
        match self.0 {}
    }
}
