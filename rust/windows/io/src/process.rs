//! User-session process creation with ownership of the complete Windows job.

use anyhow::{Context, Result, bail};
use std::{
    mem::size_of,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
};
use windows::{
    Win32::{
        Foundation::*,
        Security::*,
        System::{RemoteDesktop::*, Threading::*},
    },
    core::{BOOL, PCWSTR, PWSTR},
};

mod control;
mod inspect;
mod listing;
mod security;
mod session;
mod spawn;
pub mod suspend;
pub mod suspend_watch;
mod tokens;

pub use control::{CommandCancellation, StopSignal};
#[cfg(test)]
use inspect::snapshot_processes;
pub use inspect::{
    AudioProcess, Usage, command_arguments, command_target, creation_time, image_path, now,
    processes, shell_command, stop_processes, usage,
};
pub use security::*;
pub use session::*;
pub(crate) use spawn::ApplicationJob;
pub use spawn::{PipedChild, user_environment};

/// Whether `path` is an existing directory from the signed-in user's namespace when the host
/// runs as SYSTEM (so per-session mapped network drives resolve, issue #198).
pub fn directory_exists(path: &Path, elevated: bool) -> bool {
    if !is_system() {
        return path.is_dir();
    }
    let Ok(token) = tokens::target_token(&Target::User { elevated }) else {
        return path.is_dir();
    };
    let Ok(_guard) = crate::user_folder::Impersonation::begin(token.as_ref()) else {
        return path.is_dir();
    };
    path.is_dir()
}

/// Create `path` (and its parents) in the signed-in user's namespace when running as SYSTEM
/// so app output paths on mapped network drives succeed (issue #198).
/// Fails closed when running as SYSTEM if user impersonation cannot be established.
pub fn create_dir_all_for_user(path: &Path, elevated: bool) -> std::io::Result<()> {
    if !is_system() {
        return std::fs::create_dir_all(path);
    }
    let token = tokens::target_token(&Target::User { elevated })
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::PermissionDenied, error))?;
    let Some(token) = token else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "missing signed-in user token for directory creation",
        ));
    };
    let _guard = crate::user_folder::Impersonation::begin(Some(&token))?;
    std::fs::create_dir_all(path)
}
use tokens::token;
#[cfg(test)]
pub(crate) use tokens::token_elevated;
pub use tokens::{
    NoShell, Target, elevated, is_system, own_sid, standard_user_token, user_account,
    user_runs_elevated, user_sid,
};

pub struct Process {
    handle: OwnedHandle,
    job: OwnedHandle,
    pub pid: u32,
}

fn owned(handle: HANDLE) -> OwnedHandle {
    // SAFETY: callers pass a freshly created handle they own and that nothing else closes.
    unsafe { OwnedHandle::from_raw_handle(handle.0) }
}
fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}
fn wide(s: &std::ffi::OsStr) -> Result<Vec<u16>> {
    let mut value: Vec<_> = s.encode_wide().collect();
    if value.contains(&0) {
        bail!("Windows process string contains NUL");
    }
    value.push(0);
    Ok(value)
}
pub(crate) fn quote(s: &std::ffi::OsStr) -> Result<String> {
    let s = s.to_string_lossy();
    if s.contains('\0') {
        bail!("process argument contains NUL");
    }
    let mut result = String::from("\"");
    let mut slashes = 0;
    for ch in s.chars() {
        if ch == '\\' {
            slashes += 1;
            continue;
        }
        if ch == '"' {
            result.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
        } else {
            result.extend(std::iter::repeat_n('\\', slashes));
        }
        slashes = 0;
        result.push(ch);
    }
    result.extend(std::iter::repeat_n('\\', slashes * 2));
    result.push('"');
    Ok(result)
}

#[cfg(test)]
mod tests;
