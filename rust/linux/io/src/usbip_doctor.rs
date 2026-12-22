//! What USB forwarding needs on this PC: the `usbip` tool and the `vhci_hcd` module.
use anyhow::{Result, bail};
use butterpollo_session::usbip_doctor::{Diagnosis, RepairOutcome, UsbipProbe};
use std::path::Path;

pub fn inspect(
    _install_dir: &Path,
    usb_forwarding_enabled: bool,
    active_streams: usize,
    active_usb_attachments: usize,
) -> UsbipProbe {
    let tool = crate::process::find_program("usbip");
    UsbipProbe {
        usb_forwarding_enabled,
        client_exe_present: tool.is_some(),
        client_exe_path: tool.map(|path| path.display().to_string()),
        active_streams,
        active_usb_attachments,
        ..Default::default()
    }
}
pub fn repair(_install_dir: &Path, _diagnosis: &Diagnosis) -> Result<RepairOutcome> {
    bail!(
        "USB forwarding needs the usbip package and the vhci_hcd kernel module, which the administrator installs and loads"
    )
}
