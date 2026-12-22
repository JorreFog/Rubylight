//! USB/IP client side: the kernel's own `vhci_hcd` through the `usbip` tool.
use anyhow::{Context, Result, bail};
use butterpollo_input_policy::usbip::{BUS_ID, Device, Export};
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

/// The `usbip` tool, when this user may attach devices with it.
pub(crate) fn usbip_exe() -> Option<PathBuf> {
    UsbipDriver::find().map(|driver| driver.tool)
}

/// An attached device; dropping it detaches its own port.
pub(super) struct UsbPad<D: Device> {
    pub(super) export: Option<Export<D>>,
    driver: Option<UsbipDriver>,
    port: u32,
    /// What a test pad does where a real one is detached.
    #[cfg(test)]
    pub(super) on_detach: Option<Box<dyn FnOnce() + Send>>,
}
/// The gamepad thread's priority for a USB/IP server thread, for as long as it runs.
fn input_priority() -> Box<dyn std::any::Any> {
    // Test servers must not raise their priority.
    #[cfg(not(test))]
    let priority: Box<dyn std::any::Any> = Box::new(crate::os_helpers::InputPriority::enter());
    #[cfg(test)]
    let priority: Box<dyn std::any::Any> = Box::new(());
    priority
}
impl<D: Device> UsbPad<D> {
    /// Serves a device on loopback and attaches it.
    pub(super) fn plug(exe: &Path, device: D, period: Duration) -> Result<Self> {
        let export = Export::listen_started(device, period, input_priority)
            .context("starting the USB/IP server")?;
        let driver = UsbipDriver {
            tool: exe.to_owned(),
        };
        let port = driver.attach(export.port(), BUS_ID)?;
        Ok(Self {
            export: Some(export),
            driver: Some(driver),
            port,
            #[cfg(test)]
            on_detach: None,
        })
    }
    pub(super) fn port(&self) -> u32 {
        self.port
    }
    /// Whether the kernel still has the device.
    pub(super) fn linked(&self) -> bool {
        self.export.as_ref().is_none_or(|export| export.imported())
    }
    #[cfg(test)]
    pub(super) fn stub() -> Self {
        Self {
            export: None,
            driver: None,
            port: 0,
            on_detach: None,
        }
    }
    /// A served device the kernel never attached.
    #[cfg(test)]
    pub(super) fn unlinked(device: D, period: Duration) -> Self {
        Self {
            export: Some(Export::listen(device, period).unwrap()),
            driver: None,
            port: 0,
            on_detach: None,
        }
    }
}
impl<D: Device> Drop for UsbPad<D> {
    fn drop(&mut self) {
        #[cfg(test)]
        if let Some(run) = self.on_detach.take() {
            run();
        }
        if let Some(driver) = &self.driver
            && let Err(error) = driver.detach(self.port, 0, BUS_ID)
        {
            tracing::warn!(error = format!("{error:#}"), "USB controller detach failed");
        }
    }
}

pub struct UsbipDriver {
    tool: PathBuf,
}
const ATTACH: &str = "/sys/devices/platform/vhci_hcd.0/attach";

impl UsbipDriver {
    /// None unless `usbip` is installed, `vhci_hcd` is loaded and this user may attach to it.
    pub fn find() -> Option<Self> {
        let tool = crate::process::find_program("usbip")?;
        let path = std::ffi::CString::new(ATTACH).ok()?;
        // SAFETY: the path is terminated.
        (unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0).then_some(Self { tool })
    }
    fn ports() -> Vec<(u32, String)> {
        let mut ports = vec![];
        for index in 0.. {
            let name = if index == 0 {
                "status".to_owned()
            } else {
                format!("status.{index}")
            };
            let Ok(text) =
                std::fs::read_to_string(format!("/sys/devices/platform/vhci_hcd.0/{name}"))
            else {
                break;
            };
            // hub port sta spd dev sockfd local_busid
            for line in text.lines().skip(1) {
                let fields: Vec<_> = line.split_whitespace().collect();
                if let [_, port, state, .., bus] = fields[..]
                    && state == "006"
                    && let Ok(port) = port.parse()
                {
                    ports.push((port, bus.to_owned()));
                }
            }
        }
        ports
    }
    /// Attaches `busid`, served on 127.0.0.1:`tcp_port`; returns the hub port.
    pub fn attach(&self, tcp_port: u16, busid: &str) -> Result<u32> {
        let before = Self::ports();
        let output = Command::new(&self.tool)
            .args(["--tcp-port", &tcp_port.to_string()])
            .args(["attach", "--remote", "127.0.0.1", "--busid", busid])
            .output()
            .context("running usbip")?;
        if !output.status.success() {
            bail!(
                "usbip could not attach the device: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        for _ in 0..100 {
            let new = Self::ports()
                .into_iter()
                .find(|(port, _)| !before.iter().any(|(old, _)| old == port));
            if let Some((port, _)) = new {
                return Ok(port);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        bail!("the attached USB device did not appear")
    }
    pub fn detach(&self, port: u32, _tcp_port: u16, _busid: &str) -> Result<()> {
        let output = Command::new(&self.tool)
            .args(["detach", "--port", &port.to_string()])
            .output()
            .context("running usbip")?;
        if output.status.success() || !Self::ports().iter().any(|(up, _)| *up == port) {
            return Ok(());
        }
        bail!(
            "usbip could not detach port {port}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
    }
    /// The kernel does not attach a device again by itself.
    pub fn stop(&self, _tcp_port: u16, _busid: &str) -> Result<()> {
        Ok(())
    }
    /// Whether the connection from `peer` to the USB/IP server at `server` is the driver's: here
    /// that of the `usbip` tool root runs, which hands its socket to the kernel. Any process on
    /// the PC could reach a loopback port first.
    pub fn connected(peer: std::net::SocketAddr, server: std::net::SocketAddr) -> Result<bool> {
        let (std::net::SocketAddr::V4(peer), std::net::SocketAddr::V4(server)) = (peer, server)
        else {
            bail!("the USB/IP server listens on IPv4 only, not {server} from {peer}");
        };
        let Some(owner) = crate::net::tcp_owner(peer, server)? else {
            tracing::warn!(%peer, "no TCP connection from this peer to the USB/IP server");
            return Ok(false);
        };
        let tool = crate::process::find_program("usbip").and_then(|p| p.canonicalize().ok());
        let image = crate::process::image_path(owner).map(PathBuf::from);
        Ok(tool.is_some() && image == tool)
    }
}
pub fn invalidate_usbip_cache() {}
