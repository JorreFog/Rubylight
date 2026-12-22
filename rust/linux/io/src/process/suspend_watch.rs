//! The Quick Suspend watchdog and the recovery of a journal a host left behind.
//!
//! While a game is suspended the host keeps a helper process beside it
//! (`--quick-suspend-watch HOST_PID --config-dir PROFILE`), started outside the host's systemd
//! unit where it can be, so that stopping the unit leaves it running. The helper waits for the
//! host to exit; if the host goes while the journal it wrote still names processes, the helper
//! resumes them. When the host resumes the game itself it writes a byte to the helper's standard
//! input, and the helper exits. The journal's reads and writes are serialised by a lock file in
//! the profile.
use super::{control::wait_any, inspect::pidfd, spawn::outside_unit, suspend};
use anyhow::{Context, Result, bail};
use butterpollo_session::quick_suspend::{self, Journal, Recovery, journal};
use std::{
    fs::File,
    io::{Read, Write},
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::Path,
    process::{Child, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

static WATCH: Mutex<Option<Child>> = Mutex::new(None);

/// The journal's lock: held while it is read and changed.
pub struct JournalLock {
    _file: File,
}

/// Take the lock of the journal in `profile`.
pub fn lock(profile: &Path) -> Result<JournalLock> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::create_dir_all(profile)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(profile.join(".quick-suspend.lock"))
        .context("opening the Quick Suspend journal's lock")?;
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        // SAFETY: the descriptor is open for the call.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(JournalLock { _file: file });
        }
        if Instant::now() >= end {
            bail!("the Quick Suspend journal is busy");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// This process's identity: id and creation time.
pub fn me() -> (u32, u64) {
    let pid = std::process::id();
    (pid, super::creation_time(pid))
}

/// Start this host's helper for `profile` unless it runs. A suspend that cannot start it does
/// not suspend.
pub fn watch(profile: &Path) -> Result<()> {
    let mut slot = WATCH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(child) = slot.as_mut()
        && child.try_wait()?.is_none()
    {
        return Ok(());
    }
    let child = outside_unit(std::env::current_exe()?.as_os_str())
        .arg("--quick-suspend-watch")
        .arg(std::process::id().to_string())
        .arg("--config-dir")
        .arg(profile)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .process_group(0)
        .spawn()
        .context("starting the Quick Suspend watchdog")?;
    *slot = Some(child);
    Ok(())
}

/// Tell this host's helper that nothing is suspended any more, and let it go.
pub fn release() {
    let taken = WATCH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    let Some(mut child) = taken else { return };
    if let Some(mut input) = child.stdin.take() {
        let _ = input.write_all(b"d");
    }
    let end = Instant::now() + Duration::from_millis(500);
    while Instant::now() < end {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    tracing::warn!("the Quick Suspend watchdog did not exit within 500 ms; stopping it");
    let _ = child.kill();
    let _ = child.wait();
}

/// The helper's work: wait for the host `host_pid` to exit or to say nothing is suspended, and
/// in the first case resume what its journal names.
pub fn wait_and_recover(host_pid: u32, profile: &Path) -> Result<Option<Recovery>> {
    let owner = {
        let _lock = lock(profile)?;
        journal::load(profile)?
    };
    let Some(owner) = owner.filter(|owner| owner.host_pid == host_pid) else {
        return Ok(None);
    };
    if let Ok(host) = pidfd(host_pid)
        && super::creation_time(host_pid) == owner.host_started
    {
        let input = std::io::stdin();
        let mut done = [0u8; 1];
        // The end of the input without a byte is the host's own end, which the pidfd confirms.
        if wait_any(&[host.as_raw_fd(), input.as_raw_fd()], None) == Some(1)
            && input.lock().read(&mut done).unwrap_or(0) == 1
        {
            return Ok(None);
        }
        wait_any(&[host.as_raw_fd()], None);
    }
    let host = (owner.host_pid, owner.host_started);
    recover_owned(profile, |journal| {
        (journal.host_pid, journal.host_started) == host
    })
    .map(|found| found.map(|(_, recovery)| recovery))
}

/// At a host's start: resume what a journal of a host that no longer runs names, and clear it.
/// An unreadable journal is set aside (`.bad`) and reported, never guessed at.
pub fn recover_at_start(profile: &Path) -> Result<Option<(Journal, Recovery)>> {
    let me = me();
    {
        let _lock = lock(profile)?;
        if let Err(error) = journal::load(profile) {
            let aside = journal::set_aside(profile)?;
            bail!("{error:#}; it was set aside as {}", aside.display());
        }
    }
    recover_owned(profile, |journal| {
        quick_suspend::stale(journal, me, suspend::alive)
    })
}

fn recover_owned(
    profile: &Path,
    owns: impl Fn(&Journal) -> bool,
) -> Result<Option<(Journal, Recovery)>> {
    let _lock = lock(profile)?;
    let Some(journal) = journal::load(profile)? else {
        return Ok(None);
    };
    if !owns(&journal) {
        return Ok(None);
    }
    let recovery = quick_suspend::recover(&journal, &mut suspend::Thaw);
    if recovery.complete() {
        journal::remove(profile)?;
    } else {
        let mut left = journal.clone();
        left.processes = recovery
            .failed
            .iter()
            .map(|(record, _)| record.clone())
            .collect();
        journal::save(profile, &left)?;
    }
    Ok(Some((journal, recovery)))
}
