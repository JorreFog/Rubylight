//! NVIDIA's RTX HDR and RTX Video. Their runtime exists for Windows only, so nothing is offered,
//! and the console says why.
use anyhow::{Result, bail};
use std::{any::Any, path::PathBuf, sync::Arc};

/// An installed component. Kept so that settings carry over from a Windows host.
#[derive(Clone, Debug)]
pub struct Component {
    pub folder: PathBuf,
    pub adapter_sha256: String,
    pub data: PathBuf,
    pub hold: Arc<dyn Any + Send + Sync>,
}
impl PartialEq for Component {
    fn eq(&self, other: &Self) -> bool {
        (&self.folder, &self.adapter_sha256, &self.data)
            == (&other.folder, &other.adapter_sha256, &other.data)
    }
}
impl Eq for Component {}

const REASON: &str = "NVIDIA's RTX Video runtime exists for Windows only";

pub fn set_component(_component: Option<Component>) {}
pub fn component() -> Option<Component> {
    None
}
pub fn installed() -> bool {
    false
}
pub fn load() -> Result<libloading::Library> {
    bail!(REASON)
}
pub fn probe() -> (u8, Vec<(&'static str, String)>) {
    (
        0,
        ["rtx_hdr", "rtx_video"]
            .map(|name| (name, REASON.to_owned()))
            .into(),
    )
}
pub fn has_nvidia_gpu() -> bool {
    crate::host_diag::gpus()
        .iter()
        .any(|gpu| butterpollo_media_policy::encoder_gpu::is_nvidia(gpu.vendor))
}
