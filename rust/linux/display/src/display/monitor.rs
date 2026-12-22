//! Connected display descriptor shared across topology queries, HDR state, and arrangement.
use rubylight_linux_desktop::Head;
use serde::Serialize;

#[derive(Clone, Serialize)]
pub struct Monitor {
    pub device_id: String,
    pub monitor_device_path: String,
    /// The connector, such as `DP-1`.
    pub display_name: String,
    pub friendly_name: String,
    pub hdr_supported: bool,
    pub hdr_enabled: bool,
    #[serde(skip)]
    pub hdr_requested: bool,
    pub primary: bool,
    #[serde(skip)]
    pub(crate) head: Head,
}
/// The manufacturer in the virtual display driver's EDIDs, as compositors show it: the PNP id
/// or, from a database that knows it, a name.
const OWN_MAKES: [&str; 2] = ["RBL", "Rubylight"];

impl Monitor {
    pub(crate) fn of(head: &Head) -> Self {
        let own = OWN_MAKES
            .iter()
            .any(|make| head.make.eq_ignore_ascii_case(make))
            || super::virtual_display::is_own(&head.name);
        let kind = if own { "rubylight" } else { "drm" };
        // Two of the same screen without serial numbers are told apart by where they plug in.
        let device_id = if head.serial.is_empty() || head.serial == "Unknown" || own {
            head.name.clone()
        } else {
            [&head.make, &head.model, &head.serial]
                .map(|part| part.replace([' ', '\t'], "_"))
                .join(".")
        };
        let model = [head.make.trim(), head.model.trim()].join(" ");
        let friendly_name = if own {
            head.model.trim().to_owned()
        } else {
            model.trim().to_owned()
        };
        Self {
            device_id,
            monitor_device_path: format!("{kind}:{}", head.name),
            display_name: head.name.clone(),
            friendly_name: if friendly_name.is_empty() {
                head.name.clone()
            } else {
                friendly_name
            },
            hdr_supported: head.hdr.is_some(),
            hdr_enabled: head.hdr == Some(true),
            hdr_requested: head.hdr == Some(true),
            primary: head.primary,
            head: head.clone(),
        }
    }
    pub fn matches(&self, hint: &str) -> bool {
        if hint.is_empty() {
            return false;
        }
        [
            &self.device_id,
            &self.monitor_device_path,
            &self.display_name,
        ]
        .iter()
        .any(|value| value.eq_ignore_ascii_case(hint))
    }
    /// Whether this is a Rubylight virtual display rather than a physical one.
    pub fn is_rubylight(&self) -> bool {
        self.monitor_device_path.starts_with("rubylight:")
    }
    /// Whether this is known to be a physical display.
    pub fn is_known_physical(&self) -> bool {
        !self.is_rubylight()
    }
}
