//! rtnetlink notifications for network interface and address changes.
use std::{
    os::fd::{AsRawFd, OwnedFd},
    time::{Duration, Instant},
};

/// Calls `changed` when an interface or address change begins, and `quiet` once none has come
/// for [`QUIET`]. Dropping it stops the notifications.
pub struct InterfaceChanges {
    stop: crate::process::Event,
    worker: Option<std::thread::JoinHandle<()>>,
}

const QUIET: Duration = Duration::from_secs(2);

impl InterfaceChanges {
    pub fn register(
        changed: impl Fn() + Send + 'static,
        quiet: impl Fn() + Send + 'static,
    ) -> Option<Self> {
        let groups = libc::RTMGRP_LINK | libc::RTMGRP_IPV4_IFADDR | libc::RTMGRP_IPV6_IFADDR;
        let socket = super::netlink::socket(groups as u32, true).ok()?;
        let stop = crate::process::Event::new().ok()?;
        let stopped = stop.clone();
        let worker = std::thread::Builder::new()
            .name("interface-watch".into())
            .spawn(move || watch(&socket, &stopped, changed, quiet))
            .ok()?;
        Some(Self {
            stop,
            worker: Some(worker),
        })
    }
}

fn watch(socket: &OwnedFd, stop: &crate::process::Event, changed: impl Fn(), quiet: impl Fn()) {
    let mut window: Option<Instant> = None;
    loop {
        let mut polls = [socket.as_raw_fd(), stop.fd()].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        let timeout = window.map_or(-1, |end| {
            end.saturating_duration_since(Instant::now())
                .as_micros()
                .div_ceil(1000) as i32
        });
        // SAFETY: two live entries for descriptors this thread keeps open.
        let ready = unsafe { libc::poll(polls.as_mut_ptr(), 2, timeout) };
        if polls[1].revents != 0 {
            return;
        }
        if ready > 0 {
            let mut buffer = [0u8; 8192];
            let mut any = false;
            // SAFETY: the buffer is live and passed with its length. An overrun (ENOBUFS) means
            // changes were lost, which is itself a change.
            while unsafe {
                libc::recv(
                    socket.as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    libc::MSG_DONTWAIT,
                )
            } > 0
                || std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOBUFS)
            {
                any = true;
            }
            if any && window.replace(Instant::now() + QUIET).is_none() {
                changed();
            }
        } else if ready == 0 && window.is_some_and(|end| Instant::now() >= end) {
            window = None;
            quiet();
        }
    }
}

impl Drop for InterfaceChanges {
    fn drop(&mut self) {
        self.stop.set();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
