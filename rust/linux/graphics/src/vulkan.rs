//! The Vulkan layer that shows games an HDR display on Windows. It is not needed on Linux, where
//! the compositor offers HDR to Vulkan programs itself (`wp_color_management_v1`), so the console
//! shows it as not installed.
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub fn manifest() -> Result<PathBuf> {
    bail!("the Vulkan HDR layer is part of the Windows host")
}
pub fn installed(_path: &Path) -> bool {
    false
}
pub fn register(enabled: bool) -> Result<()> {
    if enabled {
        bail!(
            "the Vulkan HDR layer is part of the Windows host; Linux compositors offer HDR themselves"
        );
    }
    Ok(())
}
pub fn reconcile(_enabled: bool) -> Result<()> {
    Ok(())
}
pub fn status(enabled: bool) -> Value {
    json!({"status":true,"installed":false,"enabled":enabled,"available":false,"manifest":"",
        "active":false})
}
pub struct Lease;
impl Lease {
    pub fn acquire() -> Result<Self> {
        Ok(Self)
    }
}
