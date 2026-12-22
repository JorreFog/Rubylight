//! KWin's displays: straight through its output protocol where it is new enough for modes of
//! one's own, else through `kscreen-doctor`, which speaks every version of it.
mod direct;
mod doctor;
mod protocol;

use crate::heads::{Change, Head, Mode};
use anyhow::Result;

pub(crate) fn available() -> bool {
    direct::available() || doctor::available()
}
pub(crate) fn heads() -> Result<Vec<Head>> {
    if direct::available() {
        direct::heads()
    } else {
        doctor::heads()
    }
}
pub(crate) fn apply(changes: &[Change]) -> Result<()> {
    if direct::available() {
        direct::apply(changes)
    } else {
        doctor::apply(changes)
    }
}
/// Gives a virtual display of KWin's a mode it does not list.
pub(crate) fn add_mode(name: &str, mode: Mode) -> Result<()> {
    anyhow::ensure!(
        direct::available(),
        "this version of KWin takes no modes of other programs"
    );
    direct::add_mode(name, mode)
}
