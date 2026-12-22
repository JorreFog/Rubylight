//! Sleep, hibernation, restart and shutdown through systemd-logind.
use anyhow::{Context, Result, ensure};
use butterpollo_session::power_action::SleepStates;

const LOGIN: &str = "org.freedesktop.login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const PATH: &str = "/org/freedesktop/login1";

fn ask<A: serde::Serialize + zbus::zvariant::DynamicType>(
    method: &str,
    arguments: &A,
) -> Result<zbus::Message> {
    crate::dbus::system()?
        .call_method(Some(LOGIN), PATH, Some(MANAGER), method, arguments)
        .with_context(|| format!("systemd-logind {method}"))
}
/// Whether logind lets this user do it without a password prompt nobody would see.
fn can(method: &str) -> Result<bool> {
    let answer: String = ask(method, &())?.body().deserialize()?;
    Ok(answer == "yes")
}

/// The sleep states this PC reports and this user may enter. Linux names one sleep, "suspend",
/// whichever of S3 and s2idle the kernel uses for it: unlike Modern Standby it can be asked for.
pub fn sleep_states() -> Result<SleepStates> {
    let suspend = can("CanSuspend")?;
    let mode = std::fs::read_to_string("/sys/power/mem_sleep").unwrap_or_default();
    let deep = mode.contains("[deep]");
    Ok(SleepStates {
        s1: suspend && !deep,
        s2: false,
        s3: suspend && deep,
        modern_standby: !deep && mode.contains("s2idle"),
        hibernate: can("CanHibernate")?,
    })
}

/// Milliseconds the PC has slept since it started.
pub(crate) fn slept_ms() -> Result<u64> {
    let read = |clock| {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: the out-pointer is live.
        let result = unsafe { libc::clock_gettime(clock, &mut time) };
        ensure!(
            result == 0,
            "read the boot clock: {}",
            std::io::Error::last_os_error()
        );
        Ok(time.tv_sec * 1000 + time.tv_nsec / 1_000_000)
    };
    // Awake time first, so a sleep between the two reads is never negative.
    let awake = read(libc::CLOCK_MONOTONIC)?;
    Ok((read(libc::CLOCK_BOOTTIME)? - awake).max(0) as u64)
}

/// logind answers as soon as it starts; these calls return after the PC woke, as upstream's do.
fn sleep(method: &str) -> Result<()> {
    let before = slept_ms()?;
    ask(method, &false)?;
    for _ in 0..150 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if slept_ms()? > before + 200 {
            return Ok(());
        }
    }
    anyhow::bail!(
        "the PC did not go to sleep: another program holds an inhibitor (see systemd-inhibit --list)"
    )
}
/// Suspends the PC; returns after it wakes.
pub fn suspend() -> Result<()> {
    sleep("Suspend")
}
/// Hibernates the PC; returns after it resumes.
pub fn hibernate() -> Result<()> {
    sleep("Hibernate")
}

/// Runs a callback on each resume until dropped.
pub struct ResumeWatch {
    alive: std::sync::Weak<()>,
    _token: std::sync::Arc<()>,
}
/// Runs `on_resume` on its own thread each time the PC resumes from sleep.
pub fn on_resume(on_resume: impl Fn() + Send + Sync + 'static) -> Result<ResumeWatch> {
    let bus = crate::dbus::system()?;
    let proxy = zbus::blocking::Proxy::new(&bus, LOGIN, PATH, MANAGER)?;
    let signals = proxy
        .receive_signal("PrepareForSleep")
        .context("watch for resume")?;
    let token = std::sync::Arc::new(());
    let alive = std::sync::Arc::downgrade(&token);
    let watched = alive.clone();
    std::thread::Builder::new()
        .name("resume-watch".into())
        .spawn(move || {
            for signal in signals {
                if watched.upgrade().is_none() {
                    return;
                }
                if signal
                    .body()
                    .deserialize::<bool>()
                    .is_ok_and(|sleeping| !sleeping)
                {
                    on_resume();
                }
            }
        })?;
    Ok(ResumeWatch {
        alive,
        _token: token,
    })
}
impl ResumeWatch {
    pub fn is_active(&self) -> bool {
        self.alive.strong_count() > 0
    }
}

/// Restarts or shuts down this PC. Programs that hold an inhibitor can still say no.
pub fn power_off(restart: bool) -> Result<()> {
    ask(if restart { "Reboot" } else { "PowerOff" }, &false).map(|_| ())
}

/// A logind inhibitor, held until dropped.
pub(crate) struct Inhibitor(#[allow(dead_code)] zbus::zvariant::OwnedFd);
pub(crate) fn inhibit(what: &str, reason: &str) -> Result<Inhibitor> {
    let fd = ask("Inhibit", &(what, "Rubylight", reason, "block"))?
        .body()
        .deserialize()?;
    Ok(Inhibitor(fd))
}
/// What every "block" inhibitor adds up to, e.g. `sleep:idle`.
pub(crate) fn blocked() -> Result<String> {
    let bus = crate::dbus::system()?;
    Ok(zbus::blocking::Proxy::new(&bus, LOGIN, PATH, MANAGER)?.get_property("BlockInhibited")?)
}
