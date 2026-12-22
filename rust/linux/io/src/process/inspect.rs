//! Process inspection from `/proc`, command-line parsing, and bulk termination.
use super::session::{current_session, process_session};
use anyhow::Result;
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

/// Read-only process identity held open throughout audio capture. The pidfd keeps the process
/// object alive, so the id cannot be reused unnoticed.
#[derive(Clone)]
pub struct AudioProcess {
    pub identity: butterpollo_session::audio_scope::Identity,
    handle: std::sync::Arc<std::os::fd::OwnedFd>,
}
impl AudioProcess {
    pub fn open(identity: butterpollo_session::audio_scope::Identity) -> Result<Self> {
        let handle = pidfd(identity.pid)?;
        anyhow::ensure!(
            creation_time(identity.pid) == identity.started && identity.started != 0,
            "game process identity changed"
        );
        anyhow::ensure!(
            process_session(identity.pid)? == current_session()?,
            "game process belongs to another user"
        );
        let target = Self {
            identity,
            handle: std::sync::Arc::new(handle),
        };
        anyhow::ensure!(target.alive(), "game process has already exited");
        Ok(target)
    }
    pub fn alive(&self) -> bool {
        !wait_fd(&self.handle, Duration::ZERO)
    }
}

/// A descriptor that names the process `pid` and becomes readable when it exits.
pub(crate) fn pidfd(pid: u32) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    // SAFETY: pidfd_open takes a pid and flags and returns a new descriptor or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the descriptor was just returned to this process and is owned once.
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as i32) })
}

/// Whether `fd` becomes readable within `timeout`.
pub(crate) fn wait_fd(fd: &impl std::os::fd::AsRawFd, timeout: Duration) -> bool {
    super::control::wait_any(&[fd.as_raw_fd()], Some(timeout)).is_some()
}

/// The program a command line starts: its first argument, without quotes.
pub fn command_target(command: &str) -> &str {
    let command = command.trim_start();
    for quote in ['"', '\''] {
        if let Some(rest) = command.strip_prefix(quote) {
            return rest.split(quote).next().unwrap_or(rest);
        }
    }
    command.split(char::is_whitespace).next().unwrap_or("")
}
/// What a command line passes its program: everything after [`command_target`], trimmed.
pub fn command_arguments(command: &str) -> &str {
    let command = command.trim_start();
    for quote in ['"', '\''] {
        if let Some(rest) = command.strip_prefix(quote) {
            return rest.split_once(quote).map_or("", |(_, rest)| rest).trim();
        }
    }
    command
        .split_once(char::is_whitespace)
        .map_or("", |(_, rest)| rest)
        .trim()
}
/// The words of a command line with a shell's quoting, and nothing else of a shell's.
pub(crate) fn words(line: &str) -> Vec<String> {
    let mut words = vec![];
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut characters = line.chars();
    while let Some(c) = characters.next() {
        match (quote, c) {
            (None, ' ' | '\t' | '\n') => words.extend(word.take()),
            (None, '"' | '\'') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (Some(open), _) if c == open => quote = None,
            (None | Some('"'), '\\') => {
                if let Some(next) = characters.next() {
                    word.get_or_insert_default().push(next);
                }
            }
            _ => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    words
}
/// Whether the desktop must open the target through its association: a URL (`steam://`,
/// `heroic://`) or a desktop entry.
fn opens_through_shell(target: &str) -> bool {
    if let Some((scheme, _)) = target.split_once(':')
        && scheme.len() > 1
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return true;
    }
    target.ends_with(".desktop") && Path::new(target).is_file()
}
/// `text` as one word of a shell command.
pub(crate) fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}
/// The link that `cmd /c start "" <link>` opens. Any other use of `cmd` stays as it is.
fn windows_start(command: &str) -> Option<&str> {
    let target = command_target(command);
    if !["cmd", "cmd.exe"]
        .iter()
        .any(|cmd| target.eq_ignore_ascii_case(cmd))
    {
        return None;
    }
    let mut rest = command_arguments(command);
    for word in ["/c", "start", "\"\""] {
        let (head, tail) = rest.split_at_checked(word.len())?;
        if !head.eq_ignore_ascii_case(word) || !tail.starts_with(char::is_whitespace) {
            return None;
        }
        rest = tail.trim_start();
    }
    opens_through_shell(command_target(rest)).then_some(rest)
}
/// The command for the shell. URLs go to Steam itself when they are Steam's and it is installed,
/// since `xdg-open` returns before the handler has them; other URLs and desktop entries are
/// opened as the desktop opens them.
///
/// Synced libraries keep the command Windows starts a game with, `cmd /c start "" steam://...`:
/// what it opens is opened here.
pub fn shell_command(command: &str) -> String {
    let command = windows_start(command).unwrap_or(command);
    let target = command_target(command);
    if target.is_empty() || !opens_through_shell(target) {
        return command.to_owned();
    }
    let rest = command_arguments(command);
    let rest = if rest.is_empty() {
        String::new()
    } else {
        format!(" {rest}")
    };
    let link = quoted(target);
    if target.ends_with(".desktop") {
        return format!("gio launch {link}{rest}");
    }
    if target.starts_with("steam:") {
        let silent = if crate::steam::starts_for_a_game(target) {
            "-silent "
        } else {
            ""
        };
        if let Some(steam) = find_program("steam") {
            let steam = quoted(&steam.to_string_lossy());
            return super::spawn::not_owned(&format!("{steam} {silent}{link}{rest}"));
        }
        if crate::steam::flatpak_installed() {
            return super::spawn::not_owned(&format!(
                "flatpak run com.valvesoftware.Steam {silent}{link}{rest}"
            ));
        }
    }
    format!("xdg-open {link}{rest}")
}

/// `name` on this process's `PATH`.
pub fn find_program(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|folder| folder.join(name))
        .find(|path| {
            path.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

/// 100 ns between 1601 and 1970, the epoch the host's process times count from.
const EPOCH: u64 = 116_444_736_000_000_000;

fn clock(id: libc::clockid_t) -> u64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the out-pointer is a live local.
    unsafe { libc::clock_gettime(id, &mut time) };
    time.tv_sec as u64 * 10_000_000 + time.tv_nsec as u64 / 100
}

/// When this boot began on the 1601 clock. One value per boot, kept in the runtime folder: a
/// clock step must not change a process's identity between two hosts of the same boot, whose
/// journals name processes by it.
static BOOT: LazyLock<u64> = LazyLock::new(|| {
    let computed = EPOCH + clock(libc::CLOCK_REALTIME) - clock(libc::CLOCK_BOOTTIME);
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    let boot = boot.trim();
    let path = crate::runtime_dir().join("boot-epoch");
    let read = || {
        let text = std::fs::read_to_string(&path).ok()?;
        let (id, value) = text.trim().split_once(' ')?;
        (id == boot).then(|| value.parse::<u64>().ok()).flatten()
    };
    if let Some(value) = read() {
        return value;
    }
    let temporary = path.with_extension(format!("{}", std::process::id()));
    if std::fs::write(&temporary, format!("{boot} {computed}")).is_ok() {
        // The first host of the boot wins; a stale file of another boot is replaced.
        if path.exists() {
            let _ = std::fs::rename(&temporary, &path);
        } else {
            let _ = std::fs::hard_link(&temporary, &path);
        }
        let _ = std::fs::remove_file(&temporary);
    }
    read().unwrap_or(computed)
});

/// The current time on the clock of [`creation_time`] (100 ns since 1601).
pub fn now() -> u64 {
    *BOOT + clock(libc::CLOCK_BOOTTIME)
}

/// The fields of `/proc/PID/stat` this crate reads.
pub(crate) struct Stat {
    pub name: String,
    pub state: char,
    pub parent: u32,
    ticks: u64,
    pub started: u64,
}
pub(crate) fn stat(pid: u32) -> Option<Stat> {
    static HERTZ: LazyLock<u64> = LazyLock::new(|| {
        // SAFETY: sysconf has no preconditions.
        (unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).max(1) as u64
    });
    let mut text = Vec::with_capacity(512);
    std::fs::File::open(format!("/proc/{pid}/stat"))
        .ok()?
        .read_to_end(&mut text)
        .ok()?;
    let text = String::from_utf8_lossy(&text);
    let (open, close) = (text.find('(')?, text.rfind(')')?);
    let name = text[open + 1..close].to_owned();
    let fields: Vec<&str> = text[close + 1..].split_ascii_whitespace().collect();
    let number = |index: usize| fields.get(index).and_then(|v| v.parse::<u64>().ok());
    Some(Stat {
        name,
        state: fields.first()?.chars().next()?,
        parent: number(1)? as u32,
        ticks: (number(11)? + number(12)?) * (10_000_000 / *HERTZ),
        started: *BOOT + number(19)? * (10_000_000 / *HERTZ),
    })
}
/// A process's creation time (100 ns since 1601), 0 when it cannot be read or has exited.
pub fn creation_time(pid: u32) -> u64 {
    stat(pid)
        .filter(|s| !matches!(s.state, 'Z' | 'X'))
        .map_or(0, |s| s.started)
}

/// A process's sampled CPU and resident memory usage.
pub struct Usage {
    pub started: u64,
    /// Kernel and user CPU time in 100 ns units.
    pub cpu_time: u64,
    pub working_set: u64,
}
pub fn usage(pid: u32) -> Option<Usage> {
    let stat = stat(pid)?;
    // SAFETY: sysconf has no preconditions.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(1) as u64;
    let resident = std::fs::read_to_string(format!("/proc/{pid}/statm"))
        .ok()
        .and_then(|text| text.split_ascii_whitespace().nth(1)?.parse::<u64>().ok())
        .unwrap_or(0);
    Some(Usage {
        started: stat.started,
        cpu_time: stat.ticks,
        working_set: resident * page,
    })
}

/// The first argument of `pid`'s command line.
fn argument_zero(pid: u32) -> Option<String> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let first = raw.split(|b| *b == 0).next()?;
    (!first.is_empty()).then(|| String::from_utf8_lossy(first).into_owned())
}
/// A Windows path as Wine gives its programs (`Z:\games\game.exe`).
fn is_windows_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\'
}
/// The program name: the kernel keeps 15 bytes of it, so a longer one is completed from the
/// command line. Wine names its processes after the Windows program.
fn full_name(pid: u32, short: &str) -> String {
    if short.len() < 15 {
        return short.to_owned();
    }
    argument_zero(pid)
        .and_then(|first| {
            let name = first.rsplit(['/', '\\']).next()?.to_owned();
            name.starts_with(short).then_some(name)
        })
        .unwrap_or_else(|| short.to_owned())
}

/// Every numeric entry of `/proc`.
pub(crate) fn pids() -> std::io::Result<Vec<u32>> {
    Ok(std::fs::read_dir("/proc")?
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .collect())
}

/// Every running process with its parent, creation time and program name. The creation time is 0
/// for a process of another user, which callers use to leave the system's processes alone.
pub fn processes() -> Result<Vec<butterpollo_session::steam::Process>> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    Ok(pids()?
        .into_iter()
        .filter_map(|pid| {
            let stat = stat(pid)?;
            if matches!(stat.state, 'Z' | 'X') {
                return None;
            }
            let owned = std::fs::metadata(format!("/proc/{pid}")).is_ok_and(|m| m.uid() == me);
            Some(butterpollo_session::steam::Process {
                pid,
                parent: stat.parent,
                started: if owned { stat.started } else { 0 },
                name: full_name(pid, &stat.name),
            })
        })
        .collect())
}

/// `pid` and every process under it. A Proton game's programs are under its launcher's.
pub(crate) fn family(pid: u32) -> std::collections::BTreeSet<u32> {
    let mut children = BTreeMap::<u32, Vec<u32>>::new();
    for other in pids().unwrap_or_default() {
        if let Some(stat) = stat(other) {
            children.entry(stat.parent).or_default().push(other);
        }
    }
    let mut family = std::collections::BTreeSet::from([pid]);
    let mut next = vec![pid];
    while let Some(parent) = next.pop() {
        for child in children.get(&parent).into_iter().flatten() {
            if family.insert(*child) {
                next.push(*child);
            }
        }
    }
    family
}

/// One variable of `pid`'s initial environment.
pub fn environment_of(pid: u32, name: &str) -> Option<String> {
    let raw = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    raw.split(|b| *b == 0).find_map(|entry| {
        let entry = std::str::from_utf8(entry).ok()?;
        let (key, value) = entry.split_once('=')?;
        (key == name).then(|| value.to_owned())
    })
}

/// A process's full program path. For a program Wine or Proton runs, the Windows program's own
/// file, found through the prefix's drive links.
pub fn image_path(pid: u32) -> Option<String> {
    if let Some(first) = argument_zero(pid)
        && is_windows_path(&first)
    {
        let rest = first[3..].replace('\\', "/");
        let drive = first[..1].to_ascii_lowercase();
        let prefix = environment_of(pid, "WINEPREFIX")
            .map(PathBuf::from)
            .or_else(|| {
                environment_of(pid, "STEAM_COMPAT_DATA_PATH").map(|p| Path::new(&p).join("pfx"))
            });
        if let Some(prefix) = prefix {
            let path = prefix
                .join("dosdevices")
                .join(format!("{drive}:"))
                .join(&rest);
            if let Ok(path) = path.canonicalize() {
                return Some(path.to_string_lossy().into_owned());
            }
        }
        if drive == "z" {
            return Some(format!("/{rest}"));
        }
    }
    let path = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let path = path.to_string_lossy();
    Some(path.strip_suffix(" (deleted)").unwrap_or(&path).to_owned())
}

/// Ask `processes` (pid → creation time) to end, wait up to `timeout` for them to exit, then end
/// the rest. An id that now belongs to another process is left alone.
pub fn stop_processes(processes: &BTreeMap<u32, u64>, timeout: Duration) {
    let handles: Vec<_> = processes
        .iter()
        .filter_map(|(pid, started)| {
            let fd = pidfd(*pid).ok()?;
            // Checked with the descriptor open: it names this process and no later one.
            (*started != 0 && creation_time(*pid) == *started).then_some(fd)
        })
        .collect();
    for handle in &handles {
        let _ = signal(handle, libc::SIGTERM);
    }
    let end = std::time::Instant::now() + timeout;
    for handle in &handles {
        if !wait_fd(
            handle,
            end.saturating_duration_since(std::time::Instant::now()),
        ) {
            let _ = signal(handle, libc::SIGKILL);
        }
    }
}

/// Send `number` to the process a pidfd names.
pub(crate) fn signal(handle: &std::os::fd::OwnedFd, number: i32) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: the pidfd is open for the call; a null siginfo asks for the default one.
    let result = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            handle.as_raw_fd(),
            number,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_lines_split_and_open_through_the_desktop() {
        assert_eq!(command_target("\"/opt/a b/run\" --x"), "/opt/a b/run");
        assert_eq!(command_target("'/opt/a b/run' --x"), "/opt/a b/run");
        assert_eq!(command_arguments("\"/opt/a b/run\"  --x y "), "--x y");
        assert_eq!(command_arguments("run"), "");
        assert_eq!(shell_command("/usr/bin/true a.b"), "/usr/bin/true a.b");
        assert_eq!(shell_command("game.x86_64 -f"), "game.x86_64 -f");
        assert!(shell_command("heroic://launch/x'y").ends_with("'heroic://launch/x'\\''y'"));
        assert!(shell_command("steam://rungameid/1").contains("'steam://rungameid/1'"));
        // As the Steam library is synced on every system.
        assert_eq!(
            shell_command("cmd /c start \"\" steam://rungameid/1"),
            shell_command("steam://rungameid/1")
        );
        for unchanged in ["cmd /c start \"\" notepad", "cmd /c steam://x/1", "cmd"] {
            assert_eq!(shell_command(unchanged), unchanged);
        }
    }

    #[test]
    fn a_process_keeps_one_identity_and_loses_it_on_exit() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let started = creation_time(child.id());
        assert_ne!(started, 0);
        assert!(started <= now() && now() - started < 50_000_000);
        assert_eq!(creation_time(child.id()), started);
        let row = processes()
            .unwrap()
            .into_iter()
            .find(|p| p.pid == child.id())
            .unwrap();
        assert_eq!((row.name.as_str(), row.started), ("sleep", started));
        assert_eq!(row.parent, std::process::id());
        // Another process with this id: left alone.
        stop_processes(&[(child.id(), started + 1)].into(), Duration::ZERO);
        assert!(child.try_wait().unwrap().is_none());
        stop_processes(&[(child.id(), started)].into(), Duration::from_secs(5));
        assert!(child.wait().is_ok());
        assert_eq!(creation_time(child.id()), 0);
    }

    #[test]
    fn a_wine_program_reports_its_windows_file() {
        let folder = tempfile::tempdir().unwrap();
        let game = folder.path().join("Game Folder");
        std::fs::create_dir_all(folder.path().join("pfx/dosdevices")).unwrap();
        std::fs::create_dir(&game).unwrap();
        std::fs::write(game.join("A very long game name.exe"), b"").unwrap();
        std::os::unix::fs::symlink(&game, folder.path().join("pfx/dosdevices/s:")).unwrap();
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("sleep")
            .arg0("S:\\A very long game name.exe")
            .arg("30")
            .env("STEAM_COMPAT_DATA_PATH", folder.path())
            .spawn()
            .unwrap();
        // The new program has its arguments a moment after `spawn` returns.
        let mut path = image_path(child.id());
        for _ in 0..100 {
            if path.as_deref().is_some_and(|path| path.ends_with(".exe")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
            path = image_path(child.id());
        }
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(
            path.as_deref(),
            game.canonicalize()
                .unwrap()
                .join("A very long game name.exe")
                .to_str()
        );
    }
}
