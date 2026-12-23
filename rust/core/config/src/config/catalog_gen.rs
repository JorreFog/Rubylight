//! Generated host settings catalog: overrides, 3.0 list, restart keys, typed accessors, and save validation.
//! Generated from `rust/core/config/settings.toml` by `tools/generated_docs.py`; do not edit by hand.

use super::{
    BitrateAdaptation, Config, DisplayAdjust, MAX_STREAM_RESOLUTION, MultiLinkCopies,
    PrivacyCurtainMode, QuickSuspendMode, RemoveRemoteMonitor, TouchMode, UpdatesMode, invalid,
    parse_boolean, parse_integer, parse_max_stream_resolution, unquote,
};
use anyhow::{Result, bail};
use std::path::PathBuf;

/// Hardware metrics the host may report (`hardware_metrics_selection`).
pub const HARDWARE_METRICS: &[&str] = &[
    "cpu_usage_percent",
    "gpu_usage_percent",
    "gpu_encoder_percent",
    "gpu_clock_mhz",
    "gpu_memory_clock_mhz",
    "gpu_temperature_c",
    "gpu_hotspot_temperature_c",
    "gpu_memory_temperature_c",
    "gpu_voltage_mv",
    "gpu_fan_rpm",
    "gpu_fan_percent",
    "gpu_power_w",
    "gpu_board_power_w",
    "gpu_vram_used_mb",
    "gpu_vram_usage_percent",
];

/// Keys a device or an app may override (`override_allowed`).
pub const OVERRIDE_ALLOWED: &[&str] = &[
    "controller",
    "gamepad",
    "sdl_gamepad_compatibility",
    "ds4_back_as_touchpad_click",
    "back_button_timeout",
    "guide_button_chord",
    "motion_as_ds4",
    "touchpad_as_ds4",
    "back_grip_r4",
    "back_grip_l4",
    "back_grip_r5",
    "back_grip_l5",
    "steam_deck_controller",
    "keyboard",
    "key_repeat_delay",
    "key_repeat_frequency",
    "always_send_scancodes",
    "key_rightalt_to_key_win",
    "guide_button_hotkey",
    "mouse",
    "high_resolution_scrolling",
    "native_pen_touch",
    "mouse_mode",
    "native_touchpad",
    "keybindings",
    "couch_menu",
    "couch_menu_open_with",
    "couch_menu_controller_chord",
    "couch_menu_hold_ms",
    "couch_menu_corner_hold_ms",
    "couch_menu_keyboard_chord",
    "couch_menu_text_scale",
    "audio_haptics",
    "audio_haptics_strength",
    "audio_sink",
    "audio_capture_mode",
    "audio_sink_capture_only",
    "audio_night_mode",
    "audio_headphone_surround",
    "virtual_sink",
    "stream_audio",
    "play_audio_on_pc",
    "stream_mic",
    "adapter_name",
    "adapter_pnp_id",
    "dd_configuration_option",
    "dd_resolution_option",
    "dd_manual_resolution",
    "dd_refresh_rate_option",
    "dd_manual_refresh_rate",
    "dd_hdr_option",
    "dd_config_revert_delay",
    "dd_disconnect_behavior",
    "dd_hold_layout_while_paused",
    "dd_paused_virtual_display_timeout_secs",
    "dd_activate_virtual_display",
    "dd_virtual_display_scale",
    "virtual_display_d3d12",
    "max_bitrate",
    "phase_lock",
    "minimum_fps_target",
    "stream_preset",
    "fec_percentage",
    "packet_pacing",
    "bitrate_adaptation",
    "pyrowave_critical_fec_percentage",
    "hevc_mode",
    "av1_mode",
    "capture",
    "capture_window",
    "capture_window_exe",
    "capture_window_title",
    "capture_window_closed",
    "capture_window_frame",
    "encoder",
    "frame_limiter_enable",
    "frame_limiter_fps_limit",
    "virtual_display_refresh",
    "rtss_frame_limit_type",
    "amd_usage",
    "amd_rc",
    "amd_peak_bitrate_ratio",
    "amd_vbv_buffer_frames",
    "amd_max_frame_size",
    "amd_qvbr_quality_level",
    "amd_enforce_hrd",
    "amd_quality",
    "amd_preanalysis",
    "amd_vbaq",
    "amd_coder",
    "amd_ltr_frames",
    "amd_smart_access_video",
    "amd_split_frame",
    "amd_high_motion_quality_boost",
    "amd_av1_screen_content",
    "amd_av1_latency_mode",
    "amd_realtime_gpu_priority",
    "nvenc_preset",
    "nvenc_twopass",
    "nvenc_rate_control",
    "nvenc_target_quality",
    "nvenc_peak_bitrate_ratio",
    "nvenc_spatial_aq",
    "nvenc_temporal_aq",
    "nvenc_vbv_increase",
    "nvenc_split_encode",
    "nvenc_weighted_prediction",
    "nvenc_min_qp_h264",
    "nvenc_min_qp_hevc",
    "nvenc_min_qp_av1",
    "nvenc_h264_cavlc",
    "nvenc_insert_filler_data",
    "nvenc_high_refresh",
    "nvenc_realtime_hags",
    "encoder_focus",
    "hdr_peak_brightness",
    "rtx_hdr",
    "rtx_hdr_sdr_brightness",
    "rtx_hdr_contrast",
    "rtx_hdr_saturation",
    "rtx_hdr_middle_gray",
    "rtx_video",
    "rtx_video_intensity",
    "rtx_video_scale",
    "hdr_dynamic_metadata",
    "hdr_sdr_tone_map",
    "keyboard_follows_focus",
    "text_input_surrounding_text",
    "keyboard_layout",
    "touch_mode",
    "touch_sensitivity",
    "touch_gestures",
    "client_cursor",
    "dd_rotation_option",
    "dd_manual_rotation",
    "privacy_curtain_mode",
    "privacy_curtain_image",
    "steam_big_picture",
];

/// Settings read only when the host starts (`restart_required`).
pub const RESTART_KEYS: &[&str] = &[
    "port",
    "address_family",
    "bind_address",
    "enable_discovery",
    "sunshine_name",
    "upnp",
    "origin_web_ui_allowed",
    "internet_play",
    "internet_play_stun_servers",
    "webrtc_server",
    "webrtc_port",
    "webrtc_media_port",
    "enable_dsu_server",
    "dsu_server_port",
    "dsu_server_lan",
    "system_tray",
    "hide_tray_controls",
    "log_path",
    "hevc_mode",
    "av1_mode",
    "encoder",
    "adapter_name",
    "adapter_pnp_id",
    "output_name",
    "nvenc_latency_over_power",
    "file_state",
    "credentials_file",
    "file_apps",
    "cert",
    "pkey",
];

/// Every 3.0 setting with its default, as `sunshine.conf` would spell it.
pub const SETTINGS_30: &[(&str, &str)] = &[
    ("pen_barrel_roll", "true"),
    ("touch_mode", "client"),
    ("touch_sensitivity", "100"),
    ("touch_gestures", "true"),
    ("client_cursor", "true"),
    ("webhooks", "[]"),
    ("dd_rotation_option", "disabled"),
    ("dd_manual_rotation", "0"),
    ("background_mode", "workstation"),
    ("nucleus_path", ""),
    ("nucleus_coop_players", "4"),
];

/// The values of every `validate = "select"` setting, legacy spellings included, and whether the host
/// reads them by their letters and digits alone.
#[rustfmt::skip]
pub(super) const CHOICES: &[(&str, bool, &[&str])] = &[
    ("locale", false, &["en", "en_GB", "en_US", "bg", "cs", "de", "es", "fr", "hu", "it", "ja", "ko", "pl", "pt", "pt_BR", "ru", "sv", "tr", "uk", "vi", "zh", "zh_TW"]),
    ("updates", false, &["off", "tell_me", "install"]),
    ("privacy_curtain_mode", false, &["off", "blank", "poster"]),
    ("min_log_level", false, &["verbose", "debug", "info", "warning", "error", "none", "0", "1", "2", "3", "4", "5", "6", "trace", "warn", "fatal", "off"]),
    ("address_family", false, &["ipv4", "both", "ipv6"]),
    ("origin_web_ui_allowed", false, &["pc", "lan", "wan"]),
    ("audio_capture_mode", false, &["system", "game", "display"]),
    ("mouse_mode", false, &["auto", "virtual_mouse", "injection", "vmouse", "sendinput"]),
    ("gamepad", false, &["auto", "vhf_xbox", "vhf_xbox_one", "vhf_ds4", "vhf_ds5", "usbip_ds5", "usbip_switch2", "vhf_switch", "vhf_steam", "vigem_x360", "vigem_ds4", "x360", "ds4", "ds5", "vhf"]),
    ("sdl_gamepad_compatibility", false, &["auto", "on", "off"]),
    ("couch_menu_text_scale", false, &["auto", "small", "normal", "large"]),
    ("steam_deck_controller", false, &["auto", "steam_deck", "virtual_pad"]),
    ("back_grip_l4", false, &["none", "a", "b", "x", "y", "lb", "rb", "lt", "rt", "l3", "r3", "back", "start", "guide", "dpad_up", "dpad_down", "dpad_left", "dpad_right", "touchpad", "misc"]),
    ("back_grip_r4", false, &["none", "a", "b", "x", "y", "lb", "rb", "lt", "rt", "l3", "r3", "back", "start", "guide", "dpad_up", "dpad_down", "dpad_left", "dpad_right", "touchpad", "misc"]),
    ("back_grip_l5", false, &["none", "a", "b", "x", "y", "lb", "rb", "lt", "rt", "l3", "r3", "back", "start", "guide", "dpad_up", "dpad_down", "dpad_left", "dpad_right", "touchpad", "misc"]),
    ("back_grip_r5", false, &["none", "a", "b", "x", "y", "lb", "rb", "lt", "rt", "l3", "r3", "back", "start", "guide", "dpad_up", "dpad_down", "dpad_left", "dpad_right", "touchpad", "misc"]),
    ("capture", false, &["auto", "idd-push", "ddx", "wgc", "amd", "dxgi", "dda"]),
    ("capture_window", false, &["display", "window", "window_focus", "1", "app", "true", "on", "yes", "enabled", "focus", "0", "false", "off", "no", "disabled"]),
    ("capture_window_closed", false, &["display", "end", "stop", "quit"]),
    ("capture_window_frame", false, &["full", "client", "content", "cropped"]),
    ("frame_pacing", false, &["arrival", "grid", "fixed"]),
    ("multi_link_copies", false, &["auto", "all", "standby"]),
    ("bitrate_adaptation", false, &["off", "on", "delay"]),
    ("dvr_ring_seconds", false, &["30", "60", "90", "120"]),
    ("encoder", false, &["auto", "amf", "nvenc", "qsv", "pyrowave", "amdvce", "amdvce_experimental", "amdvce_ffmpeg", "amdvce_legacy", "nvenc_experimental", "nvenc_legacy", "quicksync"]),
    ("encoder_focus", false, &["off", "static", "centre", "center"]),
    ("amd_usage", false, &["ultralowlatency", "lowlatency", "lowlatency_high_quality", "high_quality", "webcam", "transcoding", "auto"]),
    ("amd_quality", false, &["speed", "balanced", "quality", "auto"]),
    ("amd_rc", false, &["vbr_latency", "vbr_peak", "cbr", "qvbr", "hqvbr", "hqcbr", "cqp", "auto"]),
    ("amd_coder", false, &["auto", "cabac", "cavlc", "ac", "vlc"]),
    ("amd_av1_latency_mode", false, &["auto", "none", "power_saving", "realtime", "lowest"]),
    ("amd_av1_tiles", false, &["0", "1", "2", "4"]),
    ("nvenc_rate_control", false, &["cbr", "vbr"]),
    ("nvenc_peak_bitrate_ratio", false, &["1", "1.25", "1.5", "2", "3"]),
    ("nvenc_twopass", false, &["disabled", "quarter_res", "full_res"]),
    ("nvenc_split_encode", false, &["auto", "driver_decides", "enabled", "disabled", "two_strips", "three_strips", "four_strips", "true", "forced", "false"]),
    ("virtual_display_mode", false, &["disabled", "per_client", "shared"]),
    ("virtual_display_layout", false, &["exclusive", "extended", "extended_primary", "extended_isolated", "extended_primary_isolated", "ensure_active", "ensure_primary", "ensure_only_display"]),
    ("dd_virtual_display_scale", false, &["0", "-1", "100", "125", "150", "175", "200", "225", "250", "300", "350", "400", "450", "500"]),
    ("dd_configuration_option", false, &["verify_only", "ensure_active", "ensure_primary", "ensure_only_display", "disabled"]),
    ("dd_resolution_option", false, &["auto", "disabled", "manual"]),
    ("dd_refresh_rate_option", false, &["auto", "prefer_highest", "disabled", "manual"]),
    ("dd_disconnect_behavior", false, &["restore", "keep_while_paused"]),
    ("remove_remote_monitor", false, &["never", "stream_end", "disconnect"]),
    ("frame_limiter_enable", true, &["auto", "always", "off", "true", "1", "yes", "on", "enabled", "enable", "false", "0", "no", "disabled", "disable", "none", "automatic"]),
    ("virtual_display_refresh", true, &["legacy", "enabled", "480hz", "vrr", "disabled", "0", "1", "480", "1000", "2x", "fixed-2x", "8x", "fixed-480hz", "enable", "true", "yes", "on", "smooth", "smoother", "fixed-1000hz", "1000hz", "disable", "false", "no", "off"]),
    ("rtss_frame_limit_type", true, &["auto", "async", "front edge sync", "back edge sync", "nvidia reflex", "reflex"]),
    ("dd_hdr_option", false, &["auto", "force_on", "force_off", "disabled"]),
    ("quick_suspend", false, &["off", "manual"]),
    ("guest_join", false, &["off", "ask", "allow"]),
    ("guest_permission", false, &["view", "controller", "controller-keyboard-mouse"]),
    ("touch_mode", false, &["client", "mouse", "trackpad"]),
    ("dd_rotation_option", false, &["disabled", "auto", "manual"]),
];

/// Validate changed settings before saving (`Config::update_with`).
pub(super) fn validate_changed(next: &Config, changed: &dyn Fn(&str) -> bool) -> Result<()> {
    for (key, _, choices) in CHOICES {
        if changed(key) && !choices.contains(&unquote(next.values[*key].trim())) {
            let choices = choices.join(", ");
            bail!("{key} must be one of {choices}");
        }
    }
    let check_tristate = |key: &str| -> Result<()> {
        if changed(key) {
            let value = unquote(next.values[key].trim());
            if value != "auto" && parse_boolean(value).is_none() {
                bail!("{key} must be auto, enabled or disabled");
            }
        }
        Ok(())
    };
    if changed("sleep_after_idle_minutes")
        && !parse_integer(&next.values["sleep_after_idle_minutes"])
            .is_some_and(|n| n == 0 || (5..=1440).contains(&n))
    {
        bail!("sleep_after_idle_minutes must be 0 (off) or between 5 and 1440");
    }
    if changed("sleep_while_suspended")
        && parse_boolean(&next.values["sleep_while_suspended"]).is_none()
    {
        bail!("sleep_while_suspended must be true or false");
    }
    if changed("hardware_metrics_interval")
        && !parse_integer(&next.values["hardware_metrics_interval"])
            .is_some_and(|n| (500..=10000).contains(&n))
    {
        bail!("hardware metrics interval must be between 500 and 10000 milliseconds");
    }
    if changed("hardware_metrics_selection") {
        for metric in next.list("hardware_metrics_selection") {
            if !HARDWARE_METRICS.contains(&metric.as_str()) {
                bail!("unknown hardware metric: {metric}");
            }
        }
    }
    if changed("usb_max_devices")
        && !parse_integer(&next.values["usb_max_devices"]).is_some_and(|n| (1..=16).contains(&n))
    {
        bail!("usb_max_devices must be between 1 and 16");
    }
    if changed("port")
        && !parse_integer(&next.values["port"]).is_some_and(|n| (1029..=65514).contains(&n))
    {
        bail!("port must be between 1029 and 65514");
    }
    if changed("webrtc_port")
        && !parse_integer(&next.values["webrtc_port"]).is_some_and(|n| (1024..=65535).contains(&n))
    {
        bail!("webrtc_port must be between 1024 and 65535");
    }
    if changed("webrtc_media_port")
        && !parse_integer(&next.values["webrtc_media_port"])
            .is_some_and(|n| (1024..=65535).contains(&n))
    {
        bail!("webrtc_media_port must be between 1024 and 65535");
    }
    if changed("file_transfer_max_mb")
        && !parse_integer(&next.values["file_transfer_max_mb"])
            .is_some_and(|n| (1..=8796093022207).contains(&n))
    {
        bail!("file_transfer_max_mb must be 1 or more");
    }
    if changed("file_transfer_stream_mbps")
        && !parse_integer(&next.values["file_transfer_stream_mbps"])
            .is_some_and(|n| (0..=9223372036854775807).contains(&n))
    {
        bail!("file_transfer_stream_mbps must be 0 or more");
    }
    if changed("clipboard_image_max_mb")
        && !parse_integer(&next.values["clipboard_image_max_mb"])
            .is_some_and(|n| (1..=64).contains(&n))
    {
        bail!("clipboard_image_max_mb must be between 1 and 64");
    }
    if changed("lan_encryption_mode")
        && !parse_integer(&next.values["lan_encryption_mode"]).is_some_and(|n| (0..=2).contains(&n))
    {
        bail!("lan_encryption_mode must be between 0 and 2");
    }
    if changed("wan_encryption_mode")
        && !parse_integer(&next.values["wan_encryption_mode"]).is_some_and(|n| (0..=2).contains(&n))
    {
        bail!("wan_encryption_mode must be between 0 and 2");
    }
    if changed("mcp_computer_use_enabled")
        && parse_boolean(&next.values["mcp_computer_use_enabled"]).is_none()
    {
        bail!("mcp_computer_use_enabled must be true or false");
    }
    if changed("mcp_require_session_approval")
        && parse_boolean(&next.values["mcp_require_session_approval"]).is_none()
    {
        bail!("mcp_require_session_approval must be true or false");
    }
    if changed("mcp_human_takeover_cooldown_ms")
        && !parse_integer(&next.values["mcp_human_takeover_cooldown_ms"])
            .is_some_and(|n| (500..=60000).contains(&n))
    {
        bail!("mcp_human_takeover_cooldown_ms must be between 500 and 60000");
    }
    if changed("mcp_max_actions_per_sec")
        && !parse_integer(&next.values["mcp_max_actions_per_sec"])
            .is_some_and(|n| (1..=60).contains(&n))
    {
        bail!("mcp_max_actions_per_sec must be between 1 and 60");
    }
    if changed("mcp_spectator_virtual_display")
        && parse_boolean(&next.values["mcp_spectator_virtual_display"]).is_none()
    {
        bail!("mcp_spectator_virtual_display must be true or false");
    }
    if changed("play_audio_on_pc") && parse_boolean(&next.values["play_audio_on_pc"]).is_none() {
        bail!("play_audio_on_pc must be true or false");
    }
    if changed("audio_night_mode") && parse_boolean(&next.values["audio_night_mode"]).is_none() {
        bail!("audio_night_mode must be true or false");
    }
    if changed("audio_headphone_surround")
        && parse_boolean(&next.values["audio_headphone_surround"]).is_none()
    {
        bail!("audio_headphone_surround must be true or false");
    }
    if changed("key_repeat_delay")
        && !parse_integer(&next.values["key_repeat_delay"])
            .is_some_and(|n| (0..=60000).contains(&n))
    {
        bail!("key_repeat_delay must be between 0 and 60000");
    }
    if changed("back_button_timeout")
        && !parse_integer(&next.values["back_button_timeout"])
            .is_some_and(|n| (-1..=60000).contains(&n))
    {
        bail!("back_button_timeout must be between -1 and 60000");
    }
    if changed("dsu_server_port")
        && !parse_integer(&next.values["dsu_server_port"])
            .is_some_and(|n| (1024..=65535).contains(&n))
    {
        bail!("dsu_server_port must be between 1024 and 65535");
    }
    if changed("hevc_mode")
        && !parse_integer(&next.values["hevc_mode"]).is_some_and(|n| (0..=3).contains(&n))
    {
        bail!("hevc_mode must be between 0 and 3");
    }
    if changed("av1_mode")
        && !parse_integer(&next.values["av1_mode"]).is_some_and(|n| (0..=3).contains(&n))
    {
        bail!("av1_mode must be between 0 and 3");
    }
    if changed("rtx_video_intensity")
        && !parse_integer(&next.values["rtx_video_intensity"])
            .is_some_and(|n| (0..=100).contains(&n))
    {
        bail!("rtx_video_intensity must be between 0 and 100");
    }
    if changed("rtx_video_scale")
        && !parse_integer(&next.values["rtx_video_scale"]).is_some_and(|n| (50..=100).contains(&n))
    {
        bail!("rtx_video_scale must be between 50 and 100");
    }
    if changed("phase_lock") && parse_boolean(&next.values["phase_lock"]).is_none() {
        bail!("phase_lock must be true or false");
    }
    if changed("max_bitrate")
        && !parse_integer(&next.values["max_bitrate"])
            .is_some_and(|n| (0..=9223372036854775807).contains(&n))
    {
        bail!("max_bitrate must be 0 or more");
    }
    if changed("fec_percentage")
        && !parse_integer(&next.values["fec_percentage"]).is_some_and(|n| (0..=80).contains(&n))
    {
        bail!("fec_percentage must be between 0 and 80");
    }
    if changed("multi_link_standby_mbps")
        && !parse_integer(&next.values["multi_link_standby_mbps"])
            .is_some_and(|n| (10..=50).contains(&n))
    {
        bail!("multi_link_standby_mbps must be between 10 and 50");
    }
    if changed("pyrowave_critical_fec_percentage")
        && !parse_integer(&next.values["pyrowave_critical_fec_percentage"])
            .is_some_and(|n| (0..=255).contains(&n))
    {
        bail!("pyrowave_critical_fec_percentage must be between 0 and 255");
    }
    if changed("dvr_max_ram_mb")
        && !parse_integer(&next.values["dvr_max_ram_mb"]).is_some_and(|n| (128..=2048).contains(&n))
    {
        bail!("dvr_max_ram_mb must be between 128 and 2048");
    }
    if changed("dvr_quota_gb")
        && !parse_integer(&next.values["dvr_quota_gb"]).is_some_and(|n| (5..=500).contains(&n))
    {
        bail!("dvr_quota_gb must be between 5 and 500");
    }
    if changed("amd_qvbr_quality_level")
        && !parse_integer(&next.values["amd_qvbr_quality_level"])
            .is_some_and(|n| (0..=51).contains(&n))
    {
        bail!("amd_qvbr_quality_level must be between 0 and 51");
    }
    if changed("amd_preanalysis") && parse_boolean(&next.values["amd_preanalysis"]).is_none() {
        bail!("amd_preanalysis must be true or false");
    }
    check_tristate("amd_vbaq")?;
    if changed("amd_enforce_hrd") && parse_boolean(&next.values["amd_enforce_hrd"]).is_none() {
        bail!("amd_enforce_hrd must be true or false");
    }
    if changed("amd_ltr_frames")
        && !parse_integer(&next.values["amd_ltr_frames"]).is_some_and(|n| (0..=4).contains(&n))
    {
        bail!("amd_ltr_frames must be between 0 and 4");
    }
    check_tristate("amd_high_motion_quality_boost")?;
    check_tristate("amd_smart_access_video")?;
    check_tristate("amd_split_frame")?;
    check_tristate("amd_av1_screen_content")?;
    if changed("nvenc_preset")
        && !parse_integer(&next.values["nvenc_preset"]).is_some_and(|n| (1..=7).contains(&n))
    {
        bail!("nvenc_preset must be between 1 and 7");
    }
    if changed("nvenc_target_quality")
        && !parse_integer(&next.values["nvenc_target_quality"])
            .is_some_and(|n| (0..=63).contains(&n))
    {
        bail!("nvenc_target_quality must be between 0 and 63");
    }
    if changed("nvenc_spatial_aq") && parse_boolean(&next.values["nvenc_spatial_aq"]).is_none() {
        bail!("nvenc_spatial_aq must be true or false");
    }
    if changed("nvenc_temporal_aq") && parse_boolean(&next.values["nvenc_temporal_aq"]).is_none() {
        bail!("nvenc_temporal_aq must be true or false");
    }
    if changed("nvenc_latency_over_power")
        && parse_boolean(&next.values["nvenc_latency_over_power"]).is_none()
    {
        bail!("nvenc_latency_over_power must be true or false");
    }
    if changed("nvidia_virtual_display_vsync")
        && parse_boolean(&next.values["nvidia_virtual_display_vsync"]).is_none()
    {
        bail!("nvidia_virtual_display_vsync must be true or false");
    }
    if changed("nvenc_vbv_increase")
        && !parse_integer(&next.values["nvenc_vbv_increase"])
            .is_some_and(|n| (0..=400).contains(&n))
    {
        bail!("nvenc_vbv_increase must be between 0 and 400");
    }
    if changed("nvenc_weighted_prediction")
        && parse_boolean(&next.values["nvenc_weighted_prediction"]).is_none()
    {
        bail!("nvenc_weighted_prediction must be true or false");
    }
    if changed("nvenc_h264_cavlc") && parse_boolean(&next.values["nvenc_h264_cavlc"]).is_none() {
        bail!("nvenc_h264_cavlc must be true or false");
    }
    if changed("nvenc_insert_filler_data")
        && parse_boolean(&next.values["nvenc_insert_filler_data"]).is_none()
    {
        bail!("nvenc_insert_filler_data must be true or false");
    }
    if changed("nvenc_min_qp_h264")
        && !parse_integer(&next.values["nvenc_min_qp_h264"]).is_some_and(|n| (0..=51).contains(&n))
    {
        bail!("nvenc_min_qp_h264 must be between 0 and 51");
    }
    if changed("nvenc_min_qp_hevc")
        && !parse_integer(&next.values["nvenc_min_qp_hevc"]).is_some_and(|n| (0..=51).contains(&n))
    {
        bail!("nvenc_min_qp_hevc must be between 0 and 51");
    }
    if changed("nvenc_min_qp_av1")
        && !parse_integer(&next.values["nvenc_min_qp_av1"]).is_some_and(|n| (0..=255).contains(&n))
    {
        bail!("nvenc_min_qp_av1 must be between 0 and 255");
    }
    if changed("dd_paused_virtual_display_timeout_secs")
        && !parse_integer(&next.values["dd_paused_virtual_display_timeout_secs"])
            .is_some_and(|n| (0..=9223372036854775807).contains(&n))
    {
        bail!("dd_paused_virtual_display_timeout_secs must be 0 or more");
    }
    if changed("hdr_peak_brightness")
        && !parse_integer(&next.values["hdr_peak_brightness"])
            .is_some_and(|n| (400..=2000).contains(&n))
    {
        bail!("hdr_peak_brightness must be between 400 and 2000");
    }
    if changed("rtx_hdr_sdr_brightness")
        && !parse_integer(&next.values["rtx_hdr_sdr_brightness"])
            .is_some_and(|n| (0..=100).contains(&n))
    {
        bail!("rtx_hdr_sdr_brightness must be between 0 and 100");
    }
    if changed("rtx_hdr_contrast")
        && !parse_integer(&next.values["rtx_hdr_contrast"])
            .is_some_and(|n| (-100..=100).contains(&n))
    {
        bail!("rtx_hdr_contrast must be between -100 and 100");
    }
    if changed("rtx_hdr_saturation")
        && !parse_integer(&next.values["rtx_hdr_saturation"])
            .is_some_and(|n| (-100..=100).contains(&n))
    {
        bail!("rtx_hdr_saturation must be between -100 and 100");
    }
    if changed("rtx_hdr_middle_gray")
        && !parse_integer(&next.values["rtx_hdr_middle_gray"])
            .is_some_and(|n| (10..=100).contains(&n))
    {
        bail!("rtx_hdr_middle_gray must be between 10 and 100");
    }
    if changed(MAX_STREAM_RESOLUTION) {
        parse_max_stream_resolution(&next.values[MAX_STREAM_RESOLUTION])?;
    }
    if changed("exit_timeout")
        && !parse_integer(&next.values["exit_timeout"]).is_some_and(|n| (0..=300).contains(&n))
    {
        bail!("exit_timeout must be between 0 and 300");
    }
    if changed("game_exit_grace_secs")
        && !parse_integer(&next.values["game_exit_grace_secs"])
            .is_some_and(|n| (0..=60).contains(&n))
    {
        bail!("game_exit_grace_secs must be between 0 and 60");
    }
    if changed("steam_big_picture") && parse_boolean(&next.values["steam_big_picture"]).is_none() {
        bail!("steam_big_picture must be true or false");
    }
    if changed("library_recent_games")
        && !parse_integer(&next.values["library_recent_games"])
            .is_some_and(|n| (0..=200).contains(&n))
    {
        bail!("library_recent_games must be between 0 and 200");
    }
    if changed("library_recent_max_age_days")
        && !parse_integer(&next.values["library_recent_max_age_days"])
            .is_some_and(|n| (0..=3650).contains(&n))
    {
        bail!("library_recent_max_age_days must be between 0 and 3650");
    }
    if changed("playnite_autosync_delete_after_days")
        && !parse_integer(&next.values["playnite_autosync_delete_after_days"])
            .is_some_and(|n| (0..=3650).contains(&n))
    {
        bail!("playnite_autosync_delete_after_days must be between 0 and 3650");
    }
    if changed("touch_sensitivity")
        && !parse_integer(&next.values["touch_sensitivity"])
            .is_some_and(|n| (25..=400).contains(&n))
    {
        bail!("touch_sensitivity must be between 25 and 400");
    }
    if changed("nucleus_coop_players")
        && !parse_integer(&next.values["nucleus_coop_players"])
            .is_some_and(|n| (1..=4).contains(&n))
    {
        bail!("nucleus_coop_players must be between 1 and 4");
    }
    Ok(())
}

impl Config {
    fn check_range(
        &self,
        key: &str,
        value: i64,
        default: i64,
        range: std::ops::RangeInclusive<i64>,
    ) -> i64 {
        if range.contains(&value) {
            value
        } else {
            invalid(key, self.get(key, ""));
            default
        }
    }
    /// Updates: `off`, `tell_me` (default) or `install`.
    pub fn updates(&self) -> UpdatesMode {
        let value = self.get("updates", "tell_me");
        match unquote(value.trim()).to_ascii_lowercase().as_str() {
            "off" => UpdatesMode::Off,
            "tell_me" => UpdatesMode::TellMe,
            "install" => UpdatesMode::Install,
            _ => {
                invalid("updates", value);
                UpdatesMode::TellMe
            }
        }
    }
    /// Physical monitor privacy curtain mode: `off` (default), `blank`, or `poster`.
    pub fn privacy_curtain_mode(&self) -> PrivacyCurtainMode {
        let value = self.get("privacy_curtain_mode", "off");
        match unquote(value.trim()).to_ascii_lowercase().as_str() {
            "off" => PrivacyCurtainMode::Off,
            "blank" => PrivacyCurtainMode::Blank,
            "poster" => PrivacyCurtainMode::Poster,
            _ => {
                invalid("privacy_curtain_mode", value);
                PrivacyCurtainMode::Off
            }
        }
    }
    /// Whether paired clients may read hardware metrics during a stream (`hardware_metrics`, on unless turned off).
    pub fn hardware_metrics(&self) -> bool {
        self.boolean("hardware_metrics", true)
    }
    /// Shortest interval between hardware metrics readings in ms (clamped to 500..=10000).
    pub fn hardware_metrics_interval(&self) -> u64 {
        self.integer("hardware_metrics_interval", 1000)
            .clamp(500, 10000) as u64
    }
    /// USB forwarding from devices with `allow_usb` (off by default).
    pub fn usb_forwarding(&self) -> bool {
        self.boolean("usb_forwarding", false)
    }
    /// How many forwarded USB devices the host takes at once (`usb_max_devices`, 1 to 16, 4 by default).
    pub fn usb_max_devices(&self) -> u8 {
        self.check_range(
            "usb_max_devices",
            self.integer("usb_max_devices", 4),
            4,
            1..=16,
        ) as u8
    }
    /// Away wake relay (`away_wake_relay`): an always-on paired device on this PC's network wakes it for a device that is away.
    pub fn away_wake_relay(&self) -> bool {
        self.boolean("away_wake_relay", false)
    }
    /// The WebRTC server for TV and browser clients (off by default).
    pub fn webrtc_server(&self) -> bool {
        self.boolean("webrtc_server", false)
    }
    /// The WebRTC signalling port (TCP; discovery always listens on UDP 8000).
    pub fn webrtc_port(&self) -> u16 {
        self.check_range(
            "webrtc_port",
            self.integer("webrtc_port", 8000),
            8000,
            1024..=65535,
        ) as u16
    }
    /// The WebRTC media port (UDP).
    pub fn webrtc_media_port(&self) -> u16 {
        self.check_range(
            "webrtc_media_port",
            self.integer("webrtc_media_port", 8001),
            8001,
            1024..=65535,
        ) as u16
    }
    /// File transfer from paired devices (off by default).
    pub fn file_transfer(&self) -> bool {
        self.boolean("file_transfer", false)
    }
    /// The folder transfers use; `None` (empty) is the signed-in user's `Downloads\Rubylight`.
    pub fn file_transfer_dir(&self) -> Option<PathBuf> {
        let value = unquote(self.get("file_transfer_dir", "").trim()).trim();
        (!value.is_empty()).then(|| PathBuf::from(value))
    }
    /// The largest upload in bytes (`file_transfer_max_mb`, MiB, 4096 by default).
    pub fn file_transfer_max_bytes(&self) -> u64 {
        const MIB: i64 = 1024 * 1024;
        let mib = self.check_range(
            "file_transfer_max_mb",
            self.integer("file_transfer_max_mb", 4096),
            4096,
            1..=i64::MAX / MIB,
        );
        (mib * MIB) as u64
    }
    /// Images on the shared clipboard, besides text (on by default).
    pub fn clipboard_image(&self) -> bool {
        self.boolean("clipboard_image", true)
    }
    /// The largest clipboard image in bytes (`clipboard_image_max_mb`, MiB, 1 to 64, 16 by default).
    pub fn clipboard_image_max_bytes(&self) -> u64 {
        const MIB: i64 = 1024 * 1024;
        let mib = self.check_range(
            "clipboard_image_max_mb",
            self.integer("clipboard_image_max_mb", 16),
            16,
            1..=64,
        );
        (mib * MIB) as u64
    }
    /// Show the device's keyboard when a text field on the host gets the focus (`keyboard_follows_focus`, on by default).
    pub fn keyboard_follows_focus(&self) -> bool {
        self.boolean("keyboard_follows_focus", true)
    }
    /// Send the text around the cursor to the device's keyboard (`text_input_surrounding_text`, off by default).
    pub fn text_input_surrounding_text(&self) -> bool {
        self.boolean("text_input_surrounding_text", false)
    }
    /// Whether the DSU motion server listens where other devices on the network can reach it (`dsu_server_lan`, off by default).
    pub fn dsu_server_lan(&self) -> bool {
        self.boolean("dsu_server_lan", false)
    }
    /// The host-drawn couch menu (on by default).
    pub fn couch_menu(&self) -> bool {
        self.boolean("couch_menu", true)
    }
    /// HDR10+ and HDR Vivid dynamic metadata in HDR streams (`hdr_dynamic_metadata`, on by default).
    pub fn hdr_dynamic_metadata(&self) -> bool {
        self.boolean("hdr_dynamic_metadata", true)
    }
    /// BT.2446 Method B for SDR streams of an HDR desktop (`hdr_sdr_tone_map`, off by default).
    pub fn hdr_sdr_tone_map(&self) -> bool {
        self.boolean("hdr_sdr_tone_map", false)
    }
    /// Whether phase lock (0x5530) aligns captures to the client's display refresh (`phase_lock`, on by default).
    pub fn phase_lock(&self) -> bool {
        self.boolean("phase_lock", true)
    }
    /// Copies of the media over a client's second network path (`multi_link`).
    pub fn multi_link(&self) -> bool {
        self.boolean("multi_link", false)
    }
    /// What a client's second network path carries: `auto` (default), `all` or `standby`.
    pub fn multi_link_copies(&self) -> MultiLinkCopies {
        let value = self.get("multi_link_copies", "auto");
        match unquote(value.trim()).to_ascii_lowercase().as_str() {
            "auto" => MultiLinkCopies::Auto,
            "all" => MultiLinkCopies::All,
            "standby" => MultiLinkCopies::Standby,
            _ => {
                invalid("multi_link_copies", value);
                MultiLinkCopies::Auto
            }
        }
    }
    /// Mbps on the wire that a client's second network path is to carry while the main one is silent.
    pub fn multi_link_standby_mbps(&self) -> u32 {
        self.integer("multi_link_standby_mbps", 35).clamp(10, 50) as u32
    }
    /// Adaptive bitrate: `off`, `on` (default) or `delay`.
    pub fn bitrate_adaptation(&self) -> BitrateAdaptation {
        let value = self.get("bitrate_adaptation", "on");
        match unquote(value.trim()).to_ascii_lowercase().as_str() {
            "off" => BitrateAdaptation::Off,
            "on" => BitrateAdaptation::On,
            "delay" => BitrateAdaptation::Delay,
            _ => {
                invalid("bitrate_adaptation", value);
                BitrateAdaptation::On
            }
        }
    }
    /// Stream DVR: keep a replay buffer and save clips (`dvr_enabled`, off by default).
    pub fn dvr_enabled(&self) -> bool {
        self.boolean("dvr_enabled", false)
    }
    /// `dvr_ring_seconds`: 30, 60 (the default), 90 or 120 seconds of replay buffer.
    pub fn dvr_ring_seconds(&self) -> u16 {
        let value = self.integer("dvr_ring_seconds", 60);
        if matches!(value, 30 | 60 | 90 | 120) {
            value as u16
        } else {
            invalid("dvr_ring_seconds", self.get("dvr_ring_seconds", ""));
            60
        }
    }
    /// The replay buffer's memory ceiling in MiB (`dvr_max_ram_mb`, clamped to 128..=2048, 512 by default).
    pub fn dvr_max_ram_mb(&self) -> u32 {
        self.integer("dvr_max_ram_mb", 512).clamp(128, 2048) as u32
    }
    /// The clips quota in GiB (`dvr_quota_gb`, 5 to 500, 20 by default).
    pub fn dvr_quota_gb(&self) -> u32 {
        self.check_range(
            "dvr_quota_gb",
            self.integer("dvr_quota_gb", 20),
            20,
            5..=500,
        ) as u32
    }
    /// The clips folder; `None` (empty) is `clips` in the configuration folder.
    pub fn dvr_directory(&self) -> Option<PathBuf> {
        let value = unquote(self.get("dvr_directory", "").trim()).trim();
        (!value.is_empty()).then(|| PathBuf::from(value))
    }
    /// When a remote monitor is removed from Windows: `never` (default), `stream_end` or `disconnect`.
    pub fn remove_remote_monitor(&self) -> RemoveRemoteMonitor {
        let value = self.get("remove_remote_monitor", "never");
        match unquote(value.trim()).to_ascii_lowercase().as_str() {
            "never" => RemoveRemoteMonitor::Never,
            "stream_end" => RemoveRemoteMonitor::StreamEnd,
            "disconnect" => RemoveRemoteMonitor::Disconnect,
            _ => {
                invalid("remove_remote_monitor", value);
                RemoveRemoteMonitor::Never
            }
        }
    }
    /// Seconds to wait after a tracked game exits on its own before ending the stream (clamped to 0..=60, 5 by default).
    pub fn game_exit_grace_secs(&self) -> u64 {
        self.integer("game_exit_grace_secs", 5).clamp(0, 60) as u64
    }
    /// Quick Suspend: `off` (default) or `manual`, a device pauses the running game until it is resumed.
    pub fn quick_suspend(&self) -> QuickSuspendMode {
        let value = self.get("quick_suspend", "off");
        match unquote(value.trim()).to_ascii_lowercase().as_str() {
            "off" => QuickSuspendMode::Off,
            "manual" => QuickSuspendMode::Manual,
            _ => {
                invalid("quick_suspend", value);
                QuickSuspendMode::Off
            }
        }
    }
    /// Whether a device may ask for a launch curtain (`launch_curtain`, off by default).
    pub fn launch_curtain(&self) -> bool {
        self.boolean("launch_curtain", false)
    }
    /// Whether Steam-mediated library games automatically open and close Steam Big Picture (`steam_big_picture`, off by default).
    pub fn steam_big_picture(&self) -> bool {
        self.boolean("steam_big_picture", false)
    }
    /// Stylus barrel roll, 0x5500000B (on by default).
    pub fn pen_barrel_roll(&self) -> bool {
        self.boolean("pen_barrel_roll", true)
    }
    /// `touch_mode`: `client` (the default), `mouse` or `trackpad`.
    pub fn touch_mode(&self) -> TouchMode {
        let value = self.get("touch_mode", "client");
        match unquote(value.trim()).to_ascii_lowercase().as_str() {
            "client" => TouchMode::Client,
            "mouse" => TouchMode::Mouse,
            "trackpad" => TouchMode::Trackpad,
            _ => {
                invalid("touch_mode", value);
                TouchMode::Client
            }
        }
    }
    /// Pointer movement for a swipe in mouse or trackpad mode, in percent (25 to 400, 100 by default).
    pub fn touch_sensitivity(&self) -> u16 {
        self.check_range(
            "touch_sensitivity",
            self.integer("touch_sensitivity", 100),
            100,
            25..=400,
        ) as u16
    }
    /// Multi-finger touch gestures as scrolling and clicks (on by default).
    pub fn touch_gestures(&self) -> bool {
        self.boolean("touch_gestures", true)
    }
    /// Let a device draw the cursor itself (on by default).
    pub fn client_cursor(&self) -> bool {
        self.boolean("client_cursor", true)
    }
    /// `dd_rotation_option`: `disabled` (the default), `auto` or `manual`.
    pub fn dd_rotation_option(&self) -> DisplayAdjust {
        let value = self.get("dd_rotation_option", "disabled");
        match unquote(value.trim()).to_ascii_lowercase().as_str() {
            "disabled" => DisplayAdjust::Disabled,
            "auto" => DisplayAdjust::Auto,
            "manual" => DisplayAdjust::Manual,
            _ => {
                invalid("dd_rotation_option", value);
                DisplayAdjust::Disabled
            }
        }
    }
    /// `dd_manual_rotation`: 0 (the default), 90, 180 or 270 degrees clockwise.
    pub fn dd_manual_rotation(&self) -> u16 {
        let value = self.integer("dd_manual_rotation", 0);
        if matches!(value, 0 | 90 | 180 | 270) {
            value as u16
        } else {
            invalid("dd_manual_rotation", self.get("dd_manual_rotation", ""));
            0
        }
    }
    /// The Nucleus Co-op folder: `nucleus_path`, or None for an earlier Rubylight's install, if any.
    pub fn nucleus_path(&self) -> Option<PathBuf> {
        let value = unquote(self.get("nucleus_path", "").trim()).trim();
        (!value.is_empty()).then(|| PathBuf::from(value))
    }
    /// The most players a co-op session gets (1 to 4, 4 by default).
    pub fn nucleus_coop_players(&self) -> u32 {
        self.check_range(
            "nucleus_coop_players",
            self.integer("nucleus_coop_players", 4),
            4,
            1..=4,
        ) as u32
    }
}
