//! Upstream's Direct3D 12 passes. Conversion on Linux is the encoder's; what the host itself asks
//! of this module is here.
pub mod frame_warp;

/// Which parts of the picture get more of the bitrate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FocusSettings {
    pub mode: butterpollo_media_policy::encoder_focus::Mode,
    pub levels: butterpollo_media_policy::encoder_focus::Levels,
    /// The cursor in target pixels, while it is in the picture.
    pub cursor: Option<(i32, i32)>,
}
/// Every GPU object here is freed when it is dropped.
pub fn drain_retained() {}
