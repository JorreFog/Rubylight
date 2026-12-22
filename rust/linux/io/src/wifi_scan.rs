//! Keeps Wi-Fi adapters responsive while streaming: power saving off through nl80211's `iw`, put
//! back when the stream ends.
use std::process::Command;

pub struct WifiStreamingGuard(Vec<String>);
fn power_save(name: &str) -> Option<bool> {
    let output = Command::new("iw")
        .args(["dev", name, "get", "power_save"])
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&output.stdout).contains("Power save: on"))
}
fn set(name: &str, on: bool) -> bool {
    Command::new("iw")
        .args([
            "dev",
            name,
            "set",
            "power_save",
            if on { "on" } else { "off" },
        ])
        .output()
        .is_ok_and(|o| o.status.success())
}
impl Drop for WifiStreamingGuard {
    fn drop(&mut self) {
        for name in &self.0 {
            if !set(name, true) {
                tracing::warn!(adapter = %name, "Wi-Fi power saving could not be put back");
            }
        }
    }
}
/// Turns power saving off on every connected Wi-Fi adapter; `None` when there is none, when it
/// was off already, or when the host may not change it (it needs CAP_NET_ADMIN).
pub fn enter_streaming_mode() -> Option<WifiStreamingGuard> {
    let changed: Vec<String> = crate::net::physical_names()
        .into_iter()
        .filter(|name| crate::net::wireless(name))
        .filter(|name| crate::net::sysfs(name, "operstate").as_deref() == Some("up"))
        .filter(|name| power_save(name) == Some(true) && set(name, false))
        .collect();
    (!changed.is_empty()).then_some(WifiStreamingGuard(changed))
}
