//! Playnite is a Windows program. It is never found here; the games it would list come from
//! the launchers themselves ([`crate::library`]).
use anyhow::{Result, bail};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::mpsc,
};

pub const PROCESSES: [&str; 2] = ["Playnite.DesktopApp.exe", "Playnite.FullscreenApp.exe"];
/// This user's processes, including games a store client started.
pub fn session_processes() -> Result<Vec<butterpollo_session::steam::Process>> {
    Ok(crate::process::processes()?
        .into_iter()
        .filter(|process| process.started != 0)
        .collect())
}
pub fn running() -> Option<(u32, PathBuf)> {
    None
}
pub fn install_dir() -> Option<PathBuf> {
    None
}
/// A wall-clock time on this PC (Unix seconds as if it were UTC) as Unix seconds.
pub fn local_to_utc(wall: i64) -> Option<i64> {
    // SAFETY: both calls get live structures.
    unsafe {
        let mut parts: libc::tm = std::mem::zeroed();
        if libc::gmtime_r(&wall, &mut parts).is_null() {
            return None;
        }
        parts.tm_isdst = -1;
        match libc::mktime(&mut parts) {
            -1 => None,
            time => Some(time),
        }
    }
}
pub fn executable(_dir: &Path) -> Option<PathBuf> {
    None
}
pub fn extensions_dir() -> Option<PathBuf> {
    None
}
pub fn launch(
    _program: &Path,
    _args: &[&str],
    _environment: &BTreeMap<String, String>,
) -> Result<()> {
    bail!("Playnite needs Windows and is not available on Linux")
}
/// A connection to the plugin, which is never there.
pub struct Pipe {
    pub lines: mpsc::Receiver<String>,
    never: std::convert::Infallible,
}
impl Pipe {
    pub fn connect(_hello: &serde_json::Value) -> Result<Self> {
        bail!("Playnite needs Windows and is not available on Linux")
    }
    pub fn send(&self, _message: &serde_json::Value) -> Result<()> {
        match self.never {}
    }
}
