//! Windows' secure desktops have no counterpart: a lock screen is a surface of the same
//! compositor, and virtual devices reach it like real ones.

pub fn follow_input_desktop() -> bool {
    false
}
pub fn input_desktop_name() -> Option<String> {
    Some("Default".into())
}
/// Whether the session is locked, which logind knows.
pub fn secure_desktop_shown() -> bool {
    false
}
pub fn desktop_refused(_error: &anyhow::Error) -> bool {
    false
}
pub fn keep_on_input_desktop() {}
pub fn on_input_desktop<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    work()
}
