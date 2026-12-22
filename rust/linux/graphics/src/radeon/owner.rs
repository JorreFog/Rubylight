//! Who owns the driver settings' journal: a lock file serializes every load-modify-save of it, and
//! the owner's process id and start time say whether the host that wrote it is still alive.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell, collections::BTreeMap, fs::File, os::fd::AsRawFd, path::Path, path::PathBuf,
};

/// The process that last wrote the journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    pub pid: u32,
    /// The process start time, so a reused pid is not mistaken for the owner.
    pub started: u64,
}
impl Owner {
    /// This process.
    pub fn current() -> Result<Self> {
        let pid = std::process::id();
        let started = identity(pid)?.context("host identity unavailable")?;
        Ok(Self { pid, started })
    }
    /// Another process that still runs. One that cannot be checked counts as alive.
    pub fn is_other_and_alive(&self) -> bool {
        self.pid != std::process::id()
            && identity(self.pid).map_or(true, |started| started == Some(self.started))
    }
}

/// When a running process started, in 100 ns since 1970 as far as the clock was right at boot;
/// `None` when it has exited or never existed.
pub fn identity(pid: u32) -> Result<Option<u64>> {
    let stat = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat,
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                || e.raw_os_error() == Some(libc::ESRCH) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e.into()),
    };
    // The name may hold spaces and brackets; the fields start behind its last bracket.
    let fields: Vec<&str> = stat
        .rsplit_once(')')
        .context("/proc stat has no name")?
        .1
        .split_whitespace()
        .collect();
    if matches!(fields.first(), Some(&("Z" | "X"))) {
        return Ok(None);
    }
    let ticks: u64 = fields.get(19).context("/proc stat is short")?.parse()?;
    // SAFETY: a plain query.
    let per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
    // The boot time tells a process of an earlier boot from one with the same pid and age.
    let boot = std::fs::read_to_string("/proc/stat")?
        .lines()
        .find_map(|line| line.strip_prefix("btime ")?.trim().parse::<u64>().ok())
        .context("/proc/stat has no boot time")?;
    // btime moves by a second when the clock is set; whole seconds of slack would let a pid be
    // mistaken, so the value is only as good as an unchanged clock, which errs to "not alive".
    Ok(Some(boot * 10_000_000 + ticks * 10_000_000 / per_second))
}

thread_local! {
    /// The locks this thread holds, so that it can take one twice.
    static HELD: RefCell<BTreeMap<PathBuf, (File, usize)>> = const { RefCell::new(BTreeMap::new()) };
}
pub struct JournalLock {
    path: PathBuf,
    /// The lock belongs to the thread that took it.
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}
impl Drop for JournalLock {
    fn drop(&mut self) {
        HELD.with_borrow_mut(|held| {
            if let Some((_, count)) = held.get_mut(&self.path) {
                *count -= 1;
                if *count == 0 {
                    // Closing the file ends the lock.
                    held.remove(&self.path);
                }
            }
        });
    }
}
/// Take the journal's lock; wait for another thread or process that holds it.
pub fn lock(path: &Path) -> Result<JournalLock> {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    let path = PathBuf::from(name);
    let guard = || JournalLock {
        path: path.clone(),
        _thread: std::marker::PhantomData,
    };
    let again = HELD.with_borrow_mut(|held| held.get_mut(&path).map(|(_, count)| *count += 1));
    if again.is_some() {
        return Ok(guard());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    loop {
        // SAFETY: an open descriptor and a plain value.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
            break;
        }
        let error = std::io::Error::last_os_error();
        ensure!(error.kind() == std::io::ErrorKind::Interrupted, error);
    }
    HELD.with_borrow_mut(|held| held.insert(path.clone(), (file, 1)));
    Ok(guard())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_live_process_with_its_start_time_is_another_owner_but_a_reused_pid_is_not() {
        let mut other = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let started = identity(other.id()).unwrap().unwrap();
        let owner = Owner {
            pid: other.id(),
            started,
        };
        assert!(owner.is_other_and_alive());
        assert!(
            !Owner {
                started: started - 1,
                ..owner
            }
            .is_other_and_alive()
        );
        other.kill().unwrap();
        // A process nobody waited for yet is gone all the same.
        std::thread::sleep(Duration::from_millis(50));
        assert!(!owner.is_other_and_alive());
        other.wait().unwrap();
        assert!(!owner.is_other_and_alive());
        assert!(!Owner::current().unwrap().is_other_and_alive());
    }
    #[test]
    fn the_lock_is_reentrant_on_a_thread_and_blocks_another_until_released() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("journal.json");
        let outer = lock(&path).unwrap();
        drop(lock(&path).unwrap());
        let (sender, receiver) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let _lock = lock(&path).unwrap();
            sender.send(()).unwrap();
        });
        assert!(receiver.recv_timeout(Duration::from_millis(100)).is_err());
        drop(outer);
        receiver.recv_timeout(Duration::from_secs(10)).unwrap();
        thread.join().unwrap();
    }
}
