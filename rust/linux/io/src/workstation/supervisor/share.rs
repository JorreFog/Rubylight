//! Folders a workstation's files go through.
use crate::{user_folder::UserContext, workstation::unsupported};
use anyhow::Result;
use std::{fs::File, path::Path};

pub fn directories(_path: &Path) -> Result<Vec<File>> {
    Err(unsupported())
}
pub fn directories_in(_path: &Path, _user: &UserContext) -> Result<Vec<File>> {
    Err(unsupported())
}
pub fn pin_directories(_path: &Path) -> Result<Vec<File>> {
    Err(unsupported())
}
pub fn relative_path<'a>(path: &'a Path, root: &Path) -> Option<&'a Path> {
    path.strip_prefix(root).ok()
}
pub fn regular(file: &File) -> Result<()> {
    anyhow::ensure!(file.metadata()?.is_file(), "not a regular file");
    Ok(())
}
