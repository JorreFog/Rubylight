//! Windows settings Workstation Mode needs.
use crate::workstation::unsupported;
use anyhow::Result;
use std::{fs::File, path::Path};

pub fn policy_exists(_path: &Path) -> Result<bool> {
    Ok(false)
}
pub fn pin_policy(_path: &Path, _directory: bool) -> Result<Vec<File>> {
    Err(unsupported())
}
pub fn enable_children() -> Result<()> {
    Err(unsupported())
}
pub fn disable_clipboard_sync() -> Result<()> {
    Err(unsupported())
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardPreflight {
    Clear,
    HistoryEnabled,
    RoamingEnabled,
    BothEnabled,
    Unknown,
}
pub fn clipboard_privacy_preflight() -> ClipboardPreflight {
    ClipboardPreflight::Unknown
}
