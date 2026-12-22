//! The user, account and login session the host streams.
use anyhow::{Result, bail};
use butterpollo_session::nucleus::elevation::Account;
use std::os::unix::fs::MetadataExt;

fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

/// The account ids the host shows and compares are written as Windows writes them. Root is
/// `S-1-5-18` (Windows' SYSTEM), and any other Unix user has Samba's `S-1-22-1-UID`.
pub fn sid_of(uid: u32) -> String {
    if uid == 0 {
        "S-1-5-18".into()
    } else {
        format!("S-1-22-1-{uid}")
    }
}
pub(super) fn uid_of(sid: &str) -> Option<u32> {
    if sid == "S-1-5-18" {
        return Some(0);
    }
    sid.strip_prefix("S-1-22-1-")?.parse().ok()
}

/// The host runs as the user it streams, never as a machine service.
pub fn is_system() -> bool {
    false
}
pub fn user_sid() -> Option<String> {
    Some(sid_of(uid()))
}
pub fn own_sid() -> Result<String> {
    Ok(sid_of(uid()))
}

pub enum Target {
    /// The signed-in user. `elevated` is what the app's setting asks for; a desktop Linux user
    /// is a standard user, so the program gets the user's own rights either way.
    User {
        elevated: bool,
    },
    Account(String),
    SystemSession(u32),
}
impl Target {
    pub(super) fn allowed(&self) -> Result<()> {
        match self {
            Self::User { .. } => Ok(()),
            Self::Account(sid) if *sid == own_sid()? => Ok(()),
            Self::Account(_) => bail!("the host can only start programs as its own user"),
            Self::SystemSession(_) => bail!("Linux has no system session to start programs in"),
        }
    }
}

/// Whether this process runs as root.
pub fn elevated() -> Result<bool> {
    Ok(uid() == 0)
}
pub fn user_runs_elevated() -> Result<bool> {
    elevated()
}
pub fn user_account() -> Result<Account> {
    Ok(if elevated()? {
        Account::Elevates
    } else {
        Account::Standard
    })
}

/// The one session number the host uses for its user's login.
const SESSION: u32 = 1;
pub fn console_session() -> u32 {
    SESSION
}
pub fn current_session() -> Result<u32> {
    Ok(SESSION)
}
/// [`current_session`] for a process of this user, 0 for any other user's.
pub fn process_session(pid: u32) -> Result<u32> {
    let owner = std::fs::metadata(format!("/proc/{pid}"))?.uid();
    Ok(if owner == uid() { SESSION } else { 0 })
}
pub fn ensure_streaming_session() -> Result<()> {
    Ok(())
}
pub fn is_console_session_for_virtual_hid_quiet() -> bool {
    true
}
#[derive(serde::Serialize)]
pub struct ConsoleRecovery {
    pub session_id: u32,
    pub console_session_id: u32,
    pub can_reattach: bool,
    pub reason: String,
}
pub fn console_recovery() -> Result<ConsoleRecovery> {
    Ok(ConsoleRecovery {
        session_id: SESSION,
        console_session_id: SESSION,
        can_reattach: false,
        reason: "Linux has no detached console to bring back".into(),
    })
}
pub fn reattach_console(_expected_session: u32, _expected_console: u32) -> Result<()> {
    bail!("Linux has no detached console to bring back")
}
/// No user is signed in. Never the case on Linux, where the host runs in the user's session.
#[derive(Debug)]
pub struct NoSignedInUser;
impl std::fmt::Display for NoSignedInUser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no user is signed in")
    }
}
impl std::error::Error for NoSignedInUser {}
pub fn is_no_signed_in_user(error: &anyhow::Error) -> bool {
    error.downcast_ref::<NoSignedInUser>().is_some()
}
pub fn signed_in_user_state() -> Result<bool> {
    Ok(true)
}
pub fn user_signed_in() -> bool {
    true
}
