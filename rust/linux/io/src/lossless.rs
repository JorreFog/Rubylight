//! Lossless Scaling is a Windows program that draws over a game's window. On Linux frame
//! generation of its kind is a Vulkan layer inside the game (lsfg-vk), which this host does not
//! drive, so the program is never found and the console says so.
use std::{collections::BTreeSet, path::PathBuf};

pub const PROCESSES: [&str; 2] = ["LosslessScaling.exe", "Lossless Scaling.exe"];
pub fn scoring_environment() -> (u32, Option<String>) {
    (
        std::thread::available_parallelism().map_or(1, |n| n.get() as u32),
        None,
    )
}
pub fn program(_configured: &str) -> Option<PathBuf> {
    None
}
pub fn settings_path() -> Option<PathBuf> {
    None
}
/// Windows by handle; a compositor gives out none.
pub fn windows_of(_pid: u32) -> Vec<isize> {
    vec![]
}
pub fn minimize(_pid: u32) {}
pub fn minimized_windows() -> BTreeSet<isize> {
    BTreeSet::new()
}
/// Compositors move windows off a display that goes and minimise none.
pub fn restore_minimized(_pid: u32, _before: &BTreeSet<isize>) -> bool {
    false
}
pub fn focus(pid: u32) -> bool {
    crate::window_list::activate(pid)
}
pub fn focus_quietly(pid: u32) -> bool {
    crate::window_list::activate(pid)
}
pub fn press(_modifiers: &[u16], _code: u16) -> bool {
    false
}
