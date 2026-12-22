//! The service the host runs as: a systemd user unit.
pub const NAME: &str = butterpollo_session::host_service::DEFAULT;
pub fn name() -> &'static str {
    NAME
}
/// The exit code with which the host asks systemd to start it again at once
/// (`RestartForceExitStatus=75` in the unit).
pub const RESTART_EXIT_CODE: u32 = 75;
/// The exit code of a host that shut down with its login session.
pub const SESSION_ENDED_EXIT_CODE: u32 = 0;
/// Nucleus Co-op runs on Windows only, so no session of it can have left settings behind.
pub fn restore_nucleus_layers(_config: &std::path::Path) -> bool {
    true
}
