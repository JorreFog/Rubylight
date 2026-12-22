//! When the program on screen presented a picture. Windows' tracing tells upstream; Wayland
//! compositors give the time a picture went to the output with the picture itself, which
//! capture already uses, so there is nothing to refine.
use std::time::Instant;

pub fn start_failures() -> u32 {
    0
}
pub fn last_error() -> Option<String> {
    None
}
#[derive(Default)]
pub struct Stamper(());
impl Stamper {
    pub fn tracks_presents(&self) -> bool {
        false
    }
    pub fn stamp(&mut self, captured: Instant, _output: &str) -> Instant {
        captured
    }
}
