//! RTX Video Super Resolution: NVIDIA's RTX Video SDK runs this filter on Direct3D only.
use crate::capture::GpuImage;
use anyhow::{Result, bail};

pub struct Filter(std::convert::Infallible);
impl Filter {
    pub fn new_gpu(image: &GpuImage, quality: u32) -> Result<Self> {
        Self::new_gpu_with_scale(image, quality, 100)
    }
    pub fn new_gpu_with_scale(
        _image: &GpuImage,
        _quality: u32,
        _scale_percent: u32,
    ) -> Result<Self> {
        bail!("RTX Video needs Windows")
    }
    pub fn set_quality(&mut self, _quality: u32) {
        match self.0 {}
    }
    pub fn quality(&self) -> u32 {
        match self.0 {}
    }
    pub fn set_scale_percent(&mut self, _scale_percent: u32) {
        match self.0 {}
    }
    pub fn scale_percent(&self) -> u32 {
        match self.0 {}
    }
    pub fn apply_gpu(&mut self, _image: &GpuImage) -> Result<GpuImage> {
        match self.0 {}
    }
}
