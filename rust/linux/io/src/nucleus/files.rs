//! Nucleus' folder, which is never installed here.
use anyhow::Result;
use butterpollo_session::nucleus::{
    generic::{Inject, Setup},
    handler::{Catalog, Handler},
};
use std::path::{Path, PathBuf};

pub fn catalog(_folder: &Path, _signed_in: bool) -> Result<Catalog> {
    Err(super::unsupported())
}
pub fn listed_by_nucleus(_folder: &Path) -> Result<Vec<String>> {
    Err(super::unsupported())
}
pub fn check_own(_folder: &Path, _setup: &Setup) -> Result<()> {
    Err(super::unsupported())
}
pub fn write_own(_folder: &Path, _setup: &Setup) -> Result<Handler> {
    Err(super::unsupported())
}
pub fn inject_for(_folder: &Path, _exe: &str) -> Result<Inject> {
    Err(super::unsupported())
}
pub fn refuse_inject(_folder: &Path, _exe: &str) -> Result<Inject> {
    Err(super::unsupported())
}
pub fn list(folder: &Path) -> PathBuf {
    folder.join("handlers")
}
pub fn check_list(_folder: &Path, _setup: Option<&Setup>, _remove: &[&str]) -> Result<()> {
    Err(super::unsupported())
}
pub fn remove_own(_folder: &Path, _own: &Handler) -> Result<()> {
    Err(super::unsupported())
}
pub fn restore_settings_left(_folder: &Path) -> Result<Option<usize>> {
    Ok(None)
}
pub fn forget_appdata_games(_appdata: &Path) -> Result<usize> {
    Ok(0)
}
