//! What the host asks of the virtual display driver by name.
use rubylight_linux_vdisplay::{Driver, Features};

/// Whether the installed driver gives the cursor apart from the picture.
pub fn hardware_cursor_supported() -> bool {
    Driver::open().is_ok_and(|driver| driver.info().features.contains(Features::CURSOR))
}
