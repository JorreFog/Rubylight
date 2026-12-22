//! The end of the login session or the PC, from logind's `PrepareForShutdown`.
use anyhow::{Context, Result};

/// How the session ends, for the log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ending {
    pub logoff: bool,
    pub critical: bool,
    pub close_app: bool,
}

/// Calls a handler when the PC shuts down, which waits for it: the watch holds logind's delay
/// inhibitor until the handler returned.
pub struct SessionEndWatch {
    _alive: std::sync::Arc<()>,
}
impl SessionEndWatch {
    pub fn start(on_end: impl FnOnce(Ending) + Send + 'static) -> Result<Self> {
        let bus = crate::dbus::system()?;
        let manager = zbus::blocking::Proxy::new(
            &bus,
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
        )?;
        let delay: Option<zbus::zvariant::OwnedFd> = manager
            .call(
                "Inhibit",
                &(
                    "shutdown",
                    "Rubylight",
                    "Tell the connected clients and restore the displays",
                    "delay",
                ),
            )
            .ok();
        let signals = manager
            .receive_signal("PrepareForShutdown")
            .context("watch for shutdown")?;
        let alive = std::sync::Arc::new(());
        let watched = std::sync::Arc::downgrade(&alive);
        std::thread::Builder::new()
            .name("session-end".into())
            .spawn(move || {
                let mut on_end = Some(on_end);
                for signal in signals {
                    if watched.upgrade().is_none() {
                        return;
                    }
                    if signal.body().deserialize::<bool>().unwrap_or(false)
                        && let Some(on_end) = on_end.take()
                    {
                        on_end(Ending::default());
                        drop(delay);
                        return;
                    }
                }
            })?;
        Ok(Self { _alive: alive })
    }
}
