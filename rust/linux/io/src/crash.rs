//! Crash reports: a text report with the signal and backtrace in the profile's `crashes` folder,
//! before the kernel hands the core to systemd-coredump.
use anyhow::{Context, Result};
use std::{
    os::unix::ffi::OsStrExt,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

const SIGNALS: [i32; 6] = [
    libc::SIGSEGV,
    libc::SIGBUS,
    libc::SIGILL,
    libc::SIGFPE,
    libc::SIGABRT,
    libc::SIGTRAP,
];
const KEEP: usize = 5;
static PATH: std::sync::OnceLock<std::ffi::CString> = std::sync::OnceLock::new();
static CRASHED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn backtrace(buffer: *mut *mut libc::c_void, size: i32) -> i32;
    fn backtrace_symbols_fd(buffer: *const *mut libc::c_void, size: i32, fd: i32);
}

fn write_all(fd: i32, bytes: &[u8]) {
    // SAFETY: the bytes are live; a failed write is given up.
    unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
}

extern "C" fn crashed(signal: i32, info: *mut libc::siginfo_t, _context: *mut libc::c_void) {
    if !CRASHED.swap(true, Ordering::SeqCst)
        && let Some(path) = PATH.get()
    {
        // SAFETY: only async-signal-safe calls: open, write, close, and glibc's backtrace, whose
        // library `initialize` loaded beforehand.
        unsafe {
            let fd = libc::open(
                path.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC,
                0o600,
            );
            if fd >= 0 {
                let mut digits = [0u8; 2];
                digits[0] = b'0' + (signal / 10) as u8;
                digits[1] = b'0' + (signal % 10) as u8;
                write_all(fd, b"Rubylight stopped on signal ");
                write_all(fd, &digits);
                write_all(fd, b" at address 0x");
                let address = if info.is_null() {
                    0
                } else {
                    (*info).si_addr() as usize
                };
                let mut hex = [0u8; 16];
                for (i, digit) in hex.iter_mut().enumerate() {
                    *digit = b"0123456789abcdef"[(address >> (60 - 4 * i)) & 15];
                }
                write_all(fd, &hex);
                write_all(fd, b"\n");
                let mut frames = [std::ptr::null_mut(); 64];
                let count = backtrace(frames.as_mut_ptr(), 64);
                backtrace_symbols_fd(frames.as_ptr(), count, fd);
                libc::close(fd);
            }
        }
    }
    // SAFETY: the default action ends the process and leaves the core to the system.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
}

fn sweep(folder: &Path) {
    let mut reports: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "dmp"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    reports.sort();
    for (_, old) in reports.iter().rev().skip(KEEP) {
        let _ = std::fs::remove_file(old);
    }
}

/// Writes a report to `directory/crashes` when this process crashes. The `.dmp` name is the one
/// the console and the support bundle look for.
pub fn initialize(directory: &Path) -> Result<()> {
    let folder = directory.join("crashes");
    std::fs::create_dir_all(&folder).context("create the crashes folder")?;
    sweep(&folder);
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let path = folder.join(format!("butterpollo.{}.{started}.dmp", std::process::id()));
    let _ = PATH.set(std::ffi::CString::new(path.as_os_str().as_bytes())?);
    // SAFETY: the first backtrace loads libgcc, which a signal handler must not; the handlers
    // are plain functions and the action structure is live.
    unsafe {
        let mut frame = [std::ptr::null_mut(); 1];
        backtrace(frame.as_mut_ptr(), 1);
        for signal in SIGNALS {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = crashed as *const () as usize;
            action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK | libc::SA_RESETHAND;
            if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0 {
                return Err(std::io::Error::last_os_error()).context("watch for crashes");
            }
        }
    }
    Ok(())
}
/// Windows writes its minidump from a second process; the Linux host has none.
pub fn reporter() -> Result<()> {
    anyhow::bail!("the crash reporter process is not used on Linux")
}
