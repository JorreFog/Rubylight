//! Everything one command started, as Windows' job objects group it.
use super::inspect::{environment_of, pidfd, pids, signal, stat};
use std::{
    path::{Path, PathBuf},
    sync::{
        LazyLock,
        atomic::{AtomicU64, Ordering},
    },
};

/// The variable that marks the processes of a command where the host has no cgroup of its own.
/// Its value names the host process and the command.
pub(super) const MARKER: &str = "RUBYLIGHT_JOB";

/// The host's own cgroup, when this user may make cgroups below it (a systemd unit with
/// `Delegate=yes`).
static DELEGATED: LazyLock<Option<PathBuf>> = LazyLock::new(|| {
    let own = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let own = own.lines().find_map(|line| line.strip_prefix("0::"))?;
    // Only in a unit made for this host: moving a game out of a terminal's or the login
    // session's scope would take it from what systemd tracks there.
    if !own.contains("rubylight") {
        return None;
    }
    let root = Path::new("/sys/fs/cgroup").join(own.trim_start_matches('/'));
    let probe = root.join(format!("rubylight-probe-{}", std::process::id()));
    std::fs::create_dir(&probe).ok()?;
    let _ = std::fs::remove_dir(&probe);
    Some(root)
});

pub(super) struct Job {
    pub marker: String,
    cgroup: Option<PathBuf>,
}

impl Job {
    /// `grouped`: the command joins a cgroup of its own where the host can make one. One started
    /// in a systemd scope is found by its marker instead.
    pub fn new(grouped: bool) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let me = std::process::id();
        let marker = format!("{me}.{:x}.{id}", super::creation_time(me));
        let cgroup = DELEGATED.as_ref().filter(|_| grouped).and_then(|root| {
            let path = root.join(format!("rubylight-app-{me}-{id}"));
            std::fs::create_dir(&path).ok()?;
            Some(path)
        });
        Self { marker, cgroup }
    }
    /// The file a child writes its own id to before it becomes the program.
    pub fn procs_file(&self) -> Option<PathBuf> {
        self.cgroup.as_ref().map(|path| path.join("cgroup.procs"))
    }
    /// The live processes of the command.
    pub fn members(&self) -> Vec<u32> {
        let mut found = Vec::new();
        if let Some(cgroup) = &self.cgroup {
            collect(cgroup, &mut found);
        } else {
            found = pids()
                .unwrap_or_default()
                .into_iter()
                .filter(|pid| environment_of(*pid, MARKER).as_deref() == Some(&self.marker))
                .collect();
        }
        found.retain(|pid| stat(*pid).is_some_and(|s| !matches!(s.state, 'Z' | 'X')));
        found
    }
    pub fn signal(&self, number: i32) {
        for pid in self.members() {
            if let Ok(handle) = pidfd(pid) {
                let _ = signal(&handle, number);
            }
        }
    }
    /// End every process. One that starts another while this runs is caught on the next pass.
    pub fn kill(&self) {
        if let Some(cgroup) = &self.cgroup
            && std::fs::write(cgroup.join("cgroup.kill"), "1").is_ok()
        {
            return;
        }
        for _ in 0..8 {
            if self.members().is_empty() {
                return;
            }
            self.signal(libc::SIGKILL);
        }
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        if let Some(cgroup) = &self.cgroup {
            // Fails while programs left running are still in it; systemd removes it with the unit.
            let _ = std::fs::remove_dir(cgroup);
        }
    }
}

fn collect(cgroup: &Path, found: &mut Vec<u32>) {
    if let Ok(text) = std::fs::read_to_string(cgroup.join("cgroup.procs")) {
        found.extend(text.lines().filter_map(|line| line.parse::<u32>().ok()));
    }
    for entry in std::fs::read_dir(cgroup).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            collect(&entry.path(), found);
        }
    }
}
