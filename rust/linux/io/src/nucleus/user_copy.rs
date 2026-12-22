//! The signed-in user's own copy of Nucleus.
use anyhow::Result;
use butterpollo_session::nucleus::{generic::Setup, handler::Handler};
use std::{
    os::fd::OwnedFd,
    path::{Path, PathBuf},
};

pub fn user() -> Result<OwnedFd> {
    Err(super::unsupported())
}
pub fn sid(_token: &OwnedFd) -> Result<String> {
    Err(super::unsupported())
}
pub fn as_user<T>(_token: Option<&OwnedFd>, work: impl FnOnce() -> T) -> Result<T> {
    Ok(work())
}
pub fn ensure(_data: &Path, _source: &Path, _sid: &str, _token: &OwnedFd) -> Result<PathBuf> {
    Err(super::unsupported())
}
pub fn write_own(
    _folder: &Path,
    _copy: &Path,
    _setup: &Setup,
    _token: Option<&OwnedFd>,
) -> Result<Handler> {
    Err(super::unsupported())
}
pub fn remove_game(_copy: &Path, _guid: &str, _token: Option<&OwnedFd>) -> Result<()> {
    Err(super::unsupported())
}
pub struct Held(super::Never);
impl Held {
    pub fn never(&self) -> ! {
        match self.0 {}
    }
}
pub fn hold(_copy: &Path, _sid: &str) -> Result<Held> {
    Err(super::unsupported())
}
