//! Process creation with ownership of everything a command started, inspection, and control.
//!
//! Windows' job object is a cgroup of its own below the host's delegated one where systemd gives
//! the host one, and otherwise an environment marker every descendant inherits.

mod control;
mod inspect;
mod job;
mod security;
mod session;
mod spawn;
pub mod suspend;
pub mod suspend_watch;

pub(crate) use control::Event;
pub use control::{CommandCancellation, HostShutdown, StopSignal, request_stop};
pub(crate) use inspect::pids;
pub use inspect::{
    AudioProcess, Usage, command_arguments, command_target, creation_time, environment_of,
    find_program, image_path, now, processes, shell_command, stop_processes, usage,
};
pub(crate) use inspect::{family, quoted, words};
pub use security::*;
pub use session::*;
pub use spawn::{PipedChild, Process, user_environment};

use std::path::Path;

/// Whether `path` is an existing directory for the signed-in user, who is this process's user.
pub fn directory_exists(path: &Path, _elevated: bool) -> bool {
    path.is_dir()
}

pub fn create_dir_all_for_user(path: &Path, _elevated: bool) -> std::io::Result<()> {
    std::fs::create_dir_all(path)
}
