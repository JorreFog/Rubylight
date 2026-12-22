//! The full-screen PIN prompt of the Windows host. Here the tray's notification and the console
//! ask for the PIN instead.
use butterpollo_session::pairing_popup::PopupOutcome;
use std::time::Duration;

pub fn interactive_session() -> bool {
    false
}
pub fn dismiss(_request_id: Option<&str>) {}
pub fn show(
    _request_id: String,
    _device_name: String,
    _source: String,
    _timeout: Duration,
    on_done: impl FnOnce(PopupOutcome) + Send + 'static,
) {
    on_done(PopupOutcome::Cancelled);
}
