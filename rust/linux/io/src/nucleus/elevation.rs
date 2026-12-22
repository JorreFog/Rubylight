//! Whether a Windows program wants administrator rights, a question only Nucleus asks.
use anyhow::Result;
use butterpollo_session::nucleus::elevation::Need;
use std::{os::fd::OwnedFd, path::Path};

pub fn game_need(_exe: &Path, _sid: &str, _token: Option<&OwnedFd>) -> Result<Need> {
    Err(super::unsupported())
}
pub fn reads_direct_input(_exe: &Path, _token: Option<&OwnedFd>) -> Result<bool> {
    Err(super::unsupported())
}
pub fn folder_need(_folder: &Path, _token: Option<&OwnedFd>) -> Result<Need> {
    Err(super::unsupported())
}
pub fn forget(_folder: &Path) {}
