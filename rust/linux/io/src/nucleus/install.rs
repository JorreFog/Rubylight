//! Finding Nucleus Co-op.
use anyhow::Result;
use butterpollo_session::nucleus::install::Unusable;
use std::path::{Path, PathBuf};

pub fn installed(_data: &Path, _configured: &str) -> Result<Option<PathBuf>> {
    Ok(None)
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub folder: PathBuf,
    pub instead: Option<Unusable>,
}
impl Found {
    pub fn notice(&self) -> Option<String> {
        None
    }
}
pub fn found(_data: &Path, _configured: &str) -> Result<Option<Found>> {
    Ok(None)
}
pub fn hold(_folder: &Path) -> Result<Held> {
    Err(super::unsupported())
}
pub struct Held(super::Never);
impl Held {
    pub fn folder(&self) -> &Path {
        match self.0 {}
    }
    pub fn program(&self) -> PathBuf {
        match self.0 {}
    }
}
pub fn left_in(_data: &Path, _configured: &str) -> Vec<Result<Left>> {
    vec![]
}
pub struct Left(super::Never);
impl Left {
    pub fn folder(&self) -> &Path {
        match self.0 {}
    }
}
