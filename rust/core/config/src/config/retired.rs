//! Settings and values earlier releases and other hosts saved that the
//! host no longer reads, and what replaces each.
mod fold;

#[cfg(test)]
pub use super::retired_gen::LIBRARY_PREFIXES;
pub use super::retired_gen::{
    FOLDED_KEYS, LIBRARY_SYNC_OPTIONS, REMOVED_APP_KEYS, REMOVED_KEYS, REMOVED_PREFIXES,
    RENAMED_APP_SWITCHES, RENAMED_KEYS, RETIRED_VALUES,
};
use super::unquote;
pub use fold::{
    AUTO_UPDATE, BITRATE_ADAPTATION, CONGESTION, DD_DISCONNECT_BEHAVIOR, DD_REVERT_ON_DISCONNECT,
    HDR_OPTION, HDR_REQUEST, HOST_PACING, LINK_RATE, PACING_RATE, PACKET_PACING, PYROWAVE_FEC,
    REMOTE_CLIENT_DISCONNECT, REMOTE_STREAM_END, REMOVE_REMOTE_MONITOR, UPDATE_CHECK_INTERVAL,
    UPDATES, WIRELESS_PACING, fold_bitrate_adaptation, fold_bitrate_adaptation_decided,
    fold_disconnect_behavior, fold_library_sync, fold_packet_pacing, fold_packet_pacing_decided,
    fold_pyrowave_fec, fold_remove_remote_monitor, fold_remove_remote_monitor_decided,
    fold_updates, folded_bitrate_adaptation, folded_bitrate_adaptation_below,
    folded_disconnect_behavior, folded_hdr, folded_in_layer, folded_packet_pacing,
    folded_packet_pacing_below, folded_remove_remote_monitor, folded_remove_remote_monitor_below,
    folded_updates, holds_retired_settings, is_pre_7_0_retired_key, predates_7_0_migrations,
    pyrowave_fec_is_default,
};
pub(super) use fold::{fold_min_qp, fold_min_qp_values};

/// Settings whose values select features Rubylight removed. A value of
/// `key` that `retired` matches is replaced by `current` wherever the host
/// reads settings, and a value read from sunshine.conf is reported once
/// (`Config::load_retiring`).
pub struct RetiredSetting {
    pub key: &'static str,
    pub retired: fn(&str) -> bool,
    pub current: &'static str,
    /// Why the value no longer applies, for the warning.
    pub reason: &'static str,
}

/// The app key that holds device override blocks, by device uuid.
pub const DEVICE_OVERRIDES_SETTING: &str = "device-overrides";
/// The app's general overrides, in the app and in a device override block.
pub const DEVICE_OVERRIDES_CONFIG: &str = "config-overrides";
/// Host-wide selection of the background game provider.
pub const BACKGROUND_MODE_KEY: &str = "background_mode";

/// An `encoder` value naming an encoder this host does not have: software,
/// Media Foundation or anything else. The configuration replaces it with
/// automatic selection. Quick Sync is a native encoder again, under its
/// canonical `qsv` name or the earlier `quicksync` spelling. A Linux host also
/// encodes on the CPU, only when this names it.
pub fn retired_encoder(name: &str) -> bool {
    !(cfg!(target_os = "linux") && name == "software")
        && !matches!(
            name,
            "" | "auto"
                | "amf"
                | "nvenc"
                | "qsv"
                | "quicksync"
                | "pyrowave"
                | "amdvce"
                | "amdvce_experimental"
                | "amdvce_ffmpeg"
                | "amdvce_legacy"
                | "nvenc_experimental"
                | "nvenc_legacy"
        )
}

fn eq_alnum_ignore_ascii_case(value: &str, target: &str) -> bool {
    let mut filtered = value
        .bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|b| b.to_ascii_lowercase());
    for expected in target.bytes() {
        if filtered.next() != Some(expected) {
            return false;
        }
    }
    filtered.next().is_none()
}

/// An app's frame generation naming the NVIDIA driver's Smooth Motion.
pub fn retired_frame_generation(value: &str) -> bool {
    eq_alnum_ignore_ascii_case(value, "nvidia")
        || eq_alnum_ignore_ascii_case(value, "smoothmotion")
        || eq_alnum_ignore_ascii_case(value, "nvidiasmoothmotion")
}

/// Whether `value` is a background mode an earlier build wrote (trimmed,
/// any case).
pub fn retired_background_mode(value: &str) -> bool {
    // Older versions automatically saved "nucleus" when migrating the
    // other three values. Only "coop_helper" records an explicit choice.
    let v = value.trim();
    v.eq_ignore_ascii_case("auto")
        || v.eq_ignore_ascii_case("child_session")
        || v.eq_ignore_ascii_case("virtual_display")
        || v.eq_ignore_ascii_case("nucleus")
}

pub const RETIRED_SETTINGS: &[RetiredSetting] = &[
    RetiredSetting {
        key: "encoder",
        retired: retired_encoder,
        current: "auto",
        reason: "this host encodes with AMD AMF, NVIDIA NVENC or Intel Quick Sync only",
    },
    RetiredSetting {
        key: "frame-generation-mode",
        retired: retired_frame_generation,
        current: "none",
        reason: "driver frame generation is not supported by this host",
    },
    RetiredSetting {
        key: "frame-generation-provider",
        retired: retired_frame_generation,
        current: "none",
        reason: "driver frame generation is not supported by this host",
    },
    RetiredSetting {
        key: BACKGROUND_MODE_KEY,
        retired: retired_background_mode,
        current: "workstation",
        reason: "background games now use an isolated Windows session by default. Choose Co-op helper in Background game mode to use the helper",
    },
];

/// A retired value the host replaced while reading the configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Retired {
    pub key: String,
    pub value: String,
    pub current: &'static str,
    pub reason: &'static str,
}

/// The one-time warning for values replaced in sunshine.conf, and for
/// removed settings it still listed (read as [`Retired`] with no current
/// value).
pub fn retired_warning(retired: &[Retired]) -> Option<String> {
    let changes: Vec<_> = retired
        .iter()
        .map(|r| {
            if r.current.is_empty() {
                format!("{} {} was removed ({})", r.key, r.value, r.reason)
            } else {
                format!("{} {} is now {} ({})", r.key, r.value, r.current, r.reason)
            }
        })
        .collect();
    (!changes.is_empty()).then(|| {
        format!(
            "Saved settings for removed features were changed: {}. The configuration file now holds the new values and no longer lists the removed ones; check them in Settings.",
            changes.join("; ")
        )
    })
}

static REMOVED_KEYS_SORTED: std::sync::LazyLock<Box<[&'static str]>> =
    std::sync::LazyLock::new(|| {
        let mut keys: Vec<&'static str> = REMOVED_KEYS.to_vec();
        keys.sort_unstable();
        keys.into_boxed_slice()
    });

/// Whether `key` belongs to a removed feature (`REMOVED_KEYS`,
/// `REMOVED_PREFIXES`).
pub fn removed(key: &str) -> bool {
    REMOVED_KEYS_SORTED.binary_search(&key).is_ok()
        || REMOVED_PREFIXES.iter().any(|p| key.starts_with(p))
}

/// Whether `key` is a name the host no longer reads: a removed setting, or
/// one folded into another. Neither name is used again.
pub fn retired_name(key: &str) -> bool {
    removed(key) || FOLDED_KEYS.contains(&key)
}

/// Settings a game or a device could override without any effect: one hotkey and one saved monitor
/// layout serve the whole PC. An override of them left in a profile would block its next save.
const HOST_WIDE_NOW: [&str; 3] = [
    "dd_snapshot_exclude_devices",
    "dd_snapshot_restore_hotkey",
    "dd_snapshot_restore_hotkey_modifiers",
];

/// Bring one layer of overrides (an app's `config-overrides`, a device
/// block's, a paired device's `config_overrides`) to the names and values the
/// host reads now. Returns whether anything changed.
pub fn migrate_overrides(overrides: &mut serde_json::Map<String, serde_json::Value>) -> bool {
    let mut changed = false;
    for &(old, new) in RENAMED_KEYS {
        if let Some(value) = overrides.remove(old) {
            changed = true;
            if !overrides.contains_key(new) {
                overrides.insert(new.to_owned(), value);
            }
        }
    }
    if let Some(option) = overrides
        .get(HDR_OPTION)
        .and_then(serde_json::Value::as_str)
        .filter(|s| !unquote(s.trim()).trim().is_empty())
        .map(str::to_owned)
        && let Some(request) = overrides.remove(HDR_REQUEST)
    {
        changed = true;
        if let Some(folded) = request
            .as_str()
            .and_then(|request| folded_in_layer(&option, request))
        {
            overrides.insert(HDR_OPTION.to_owned(), folded.into());
        }
    }
    changed |= fold_bitrate_adaptation_decided(overrides);
    changed |= fold_packet_pacing_decided(overrides);
    changed |= fold_pyrowave_fec(overrides);
    changed |= fold_remove_remote_monitor_decided(overrides);
    changed |= fold_disconnect_behavior(overrides);
    changed |= fold_min_qp(overrides, |_| false, false);
    let before = overrides.len();
    overrides.retain(|key, _| !removed(key) && !HOST_WIDE_NOW.contains(&key.as_str()));
    changed |= overrides.len() != before;
    replace_retired(overrides.iter_mut()) || changed
}

/// An app switch as the host reads it (`process::app_bool`).
fn app_switch(value: Option<&serde_json::Value>) -> bool {
    match value {
        Some(serde_json::Value::Bool(on)) => *on,
        Some(serde_json::Value::String(text)) => matches!(text.as_str(), "true" | "1" | "yes"),
        _ => false,
    }
}

/// The name the host reads `key` under now.
pub fn current_name(key: &str) -> &str {
    RENAMED_KEYS
        .iter()
        .find(|(old, _)| *old == key)
        .map_or(key, |(_, new)| new)
}

/// The current value for a retired `value` of `key`, if it is one.
pub fn replacement(key: &str, value: &str) -> Option<&'static str> {
    retirement(key, value).map(|(current, _)| current)
}

/// The current value for a retired `value` of `key`, and why it changed.
pub(super) fn retirement(key: &str, value: &str) -> Option<(&'static str, &'static str)> {
    let value = unquote(value.trim());
    RETIRED_VALUES
        .iter()
        .find(|(k, old, _)| *k == key && *old == value)
        .map(|(_, _, new)| (*new, "the controller type was replaced"))
        .or_else(|| {
            RETIRED_SETTINGS
                .iter()
                .find(|setting| setting.key == key && (setting.retired)(value))
                .map(|setting| (setting.current, setting.reason))
        })
}

/// Replace retired values among an app's or a device's settings, which are
/// JSON. Returns whether anything changed.
pub fn replace_retired<'a>(
    settings: impl IntoIterator<Item = (&'a String, &'a mut serde_json::Value)>,
) -> bool {
    let mut changed = false;
    for (key, value) in settings {
        if let Some(current) = value.as_str().and_then(|old| replacement(key, old)) {
            *value = serde_json::Value::from(current);
            changed = true;
        }
    }
    changed
}

/// Bring a library app to what the host reads now: retired values among its
/// top-level settings, removed/renamed app settings, and its `config-overrides`
/// and `device-overrides` blocks. Returns whether anything changed.
pub fn migrate_app(app: &mut serde_json::Map<String, serde_json::Value>) -> bool {
    let mut changed = replace_retired(app.iter_mut());
    for key in REMOVED_APP_KEYS {
        changed |= app.remove(*key).is_some();
    }
    for &(old, new) in RENAMED_APP_SWITCHES {
        if let Some(value) = app.remove(old) {
            changed = true;
            if app_switch(Some(&value)) && !app_switch(app.get(new)) {
                app.insert(new.to_owned(), true.into());
            }
        }
    }
    if let Some(overrides) = app
        .get_mut("config-overrides")
        .and_then(serde_json::Value::as_object_mut)
    {
        changed |= migrate_overrides(overrides);
    }
    for block in app
        .get_mut(DEVICE_OVERRIDES_SETTING)
        .and_then(serde_json::Value::as_object_mut)
        .into_iter()
        .flat_map(|blocks| blocks.values_mut())
    {
        if let Some(overrides) = block
            .get_mut(DEVICE_OVERRIDES_CONFIG)
            .and_then(serde_json::Value::as_object_mut)
        {
            changed |= migrate_overrides(overrides);
        }
    }
    changed
}
