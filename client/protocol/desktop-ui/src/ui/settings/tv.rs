//! The settings a TV leaves out (`Launcher::tv`, the webOS app): rows for what only the desktop
//! app does with a stream (its windows, decoders, presentation, upscaling, desktop-only mouse and
//! keyboard options, microphone, network tuning, updates and diagnostics). The TV's own decoder
//! and panel take care of the picture, so these would change nothing there.

use super::{en, tr};

/// Row ids (a row's first settings key, or its action id) that a TV does not draw.
const HIDDEN: &[&str] = &[
    // Recommended
    "simple_smoothness",
    "simple_screen",
    "mobile_bitrate",
    // Video
    "lower_bitrate",
    "hdr_format",
    "hdr_calibration",
    "color_lut",
    "prefer_yuv444",
    "sdr_10bit",
    "native_decoders",
    "frame_warp",
    "adaptive_quality",
    "quality_min_short_edge",
    "quality_min_fps",
    "hdr_desktop_brightness",
    "rtx_hdr",
    "rtx_video",
    // Display & image, which keeps the PC's own display
    "window_mode",
    "video_scaling",
    "vrr",
    "frame_pacing",
    "vsync",
    "fractional_vsync",
    "phase_lock",
    "upscaling",
    "upscale_sharpness",
    "align_video_top",
    "full_range",
    // Mouse & keyboard (Mouse mode, Mouse speed, the side buttons and Send system keys apply on
    // webOS TVs too)
    "pointer_region_lock",
    "keyboard_follows_text_fields",
    "clipboard_sync",
    "native_touchpad",
    "stream_hotkeys",
    "keyboard_shortcuts",
    "right_alt_as_meta",
    "swap_macos_modifiers",
    // Controller: the TV's app is always in front, its USB devices stay its own, and the Control
    // Center is driven with the D-pad.
    "background_controllers",
    "disable_ui_gamepad",
    "stream_menu_buttons",
    "controller_audio",
    "usb_forwarding",
    // Audio
    "audio_output_device",
    "microphone",
    "mic_echo_cancel",
    "mic_noise_suppression",
    "mic_auto_gain",
    "mic_gain",
    "mute_audio",
    // Always in front on the TV.
    "mute_on_focus_loss",
    "audio_passthrough",
    // Streaming
    "overlay_position",
    "connection_test",
    "client_roaming",
    "jumbo_frames",
    "wifi_keepawake",
    "internet_play",
    "wake_on_lan",
    "compact_overlay_device_info",
    "floating_stream_button",
    "dual_screen",
    "second_screen_width",
    "input_only_any_host",
    "wake_relay",
    // App
    "pin_lock",
    "report_problem",
    "check_updates_now",
    "check_updates",
    "sign_in",
    "windowed_launcher",
    "minimize_to_tray",
    "show_debug_settings",
    "logs",
    // Advanced
    "graphics_card",
    "renderer",
    "display_output",
    "steamos_dock_vrr_recovery",
    "steamgriddb_key",
    "igdb_client_id",
    "igdb_client_secret",
    // Debug
    "error_correction",
    "pyrowave_decoder",
    "decoder",
    "cursor_shapes",
    "pyrowave_pace",
    "latency_benchmark",
    "export_latency_csv",
];

/// Sections with no row left on a TV, left out of its section list.
const HIDDEN_SECTIONS: &[&str] = &[en("Advanced"), en("Debug")];

/// An Apple TV streams with the iPhone's media engine, so it keeps what webOS leaves out (picture,
/// pacing, upscaling, HDR) and leaves out what an iPhone does (`ios::hides`, `ios::is_ios_only`)
/// and what this box has no part for: a mouse, a keyboard to drive the app, a pasteboard, a
/// microphone, a cellular link, files, and a touch screen for the floating button.
const APPLE_TV_HIDDEN: &[&str] = &[
    // The PIN store uses a separate file that tvOS can purge while keeping pairings.
    "pin_lock",
    // There is no file picker on Apple TV to import a .cube file.
    "color_lut",
    "disable_ui_gamepad",
    "mouse_mode",
    "mouse_speed",
    "keyboard_follows_text_fields",
    "clipboard_sync",
    "capture_system_keys",
    "system_keys_fullscreen_only",
    "right_alt_as_meta",
    "swap_macos_modifiers",
    "keyboard_shortcuts",
    "microphone",
    "mic_echo_cancel",
    "mic_noise_suppression",
    "mic_auto_gain",
    "mic_gain",
    "client_roaming",
    "roaming_metered",
    "floating_stream_button",
    "input_only_any_host",
    "cursor_shapes",
    // No battery, and the time is the TV's own.
    "compact_overlay_device_info",
    "logs",
    "report_problem",
    // Rows without a setting of their own, named by their action.
    "mobile_bitrate",
    "restart_nightjar",
    "steamgriddb_key",
    "igdb_client_id",
    "igdb_client_secret",
    // Needs the network adapter set to 9000-byte frames, which tvOS does not let an app do.
    "jumbo_frames",
];

/// The sections an Apple TV is left with nothing in.
const APPLE_TV_HIDDEN_SECTIONS: &[&str] = &[en("Mouse & keyboard"), en("Advanced")];

/// Whether PyroWave is on offer. A webOS TV decodes in its video hardware, which has no PyroWave;
/// an Apple TV decodes it on its processor as an iPhone does.
pub(super) fn pyrowave_offered(tv: bool) -> bool {
    !tv || cfg!(target_os = "tvos")
}

pub(super) fn hides(id: &str) -> bool {
    if cfg!(target_os = "tvos") {
        APPLE_TV_HIDDEN.contains(&id) || super::ios::hides(id)
    } else {
        HIDDEN.contains(&id)
    }
}

pub(super) fn hides_section(name: &str) -> bool {
    if cfg!(target_os = "tvos") {
        return APPLE_TV_HIDDEN_SECTIONS.contains(&name);
    }
    HIDDEN_SECTIONS.contains(&name)
}

/// Whether a TV stream of `width`×`height` at `fps` asks more than 4K at 60 fps: the most a TV's
/// decoder has been seen to keep up with. NDL sets an LG B2's decoder up for 60 fps (its resource
/// manager logs `max-frame-rate=60, hfr=false`), and there 120 fps fell further behind every
/// second at 1440p and 4K, while 90 fps at 1440p and 60 fps at 4K held steady. Other TVs'
/// decoders differ, so the stream follows the panel and the player is told, not held back.
pub fn stream_may_fall_behind(width: u32, height: u32, fps: u32) -> bool {
    u64::from(width) * u64::from(height) > 3840 * 2160 || fps > 60
}

/// What a TV says of such a stream, in the player's language.
pub fn fall_behind_warning() -> &'static str {
    tr(
        "This may be more than the TV can decode in time. If the stream falls behind, choose a lower frame rate or resolution.",
    )
}

/// Live warning shown once per stream when the TV's decoder falls behind during playback.
pub fn decoder_falling_behind_warning() -> &'static str {
    tr(
        "The TV’s decoder is falling behind. Lower the frame rate or resolution for smoother streaming.",
    )
}

/// Note shown under Send system keys on a TV, explaining Esc/Windows forwarding and how to open
/// the Control Center when short BACK goes to the PC as Esc.
pub fn system_keys_note() -> &'static str {
    tr(
        "On a TV, Always sends Esc and the Windows key to the PC; hold BACK on the remote or press Ctrl+Alt+Shift+Tab for the Control Center.",
    )
}

/// On a TV (webOS), `MouseMode::Automatic` falls back to `MouseMode::Capture` at runtime;
/// map it consistently for display, summaries, and dependent-row notes.
pub(in crate::ui) fn effective_tv_mouse_mode(
    tv: bool,
    mode: crate::config::MouseMode,
) -> crate::config::MouseMode {
    if tv && mode == crate::config::MouseMode::Automatic {
        crate::config::MouseMode::Capture
    } else {
        mode
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tv_skips_file_import_and_cache_only_pin_lock() {
        for hidden in [HIDDEN, APPLE_TV_HIDDEN] {
            assert!(hidden.contains(&"color_lut"));
            assert!(hidden.contains(&"pin_lock"));
        }
        assert!(hides("color_lut"));
        assert!(hides("pin_lock"));
        assert_eq!(hides("hdr_calibration"), !cfg!(target_os = "tvos"));
        assert!(HIDDEN.contains(&"hdr_calibration"));
        assert!(!APPLE_TV_HIDDEN.contains(&"hdr_calibration"));
        assert!(
            !HIDDEN.contains(&"hide_connection_warnings")
                && !APPLE_TV_HIDDEN.contains(&"hide_connection_warnings")
                && !hides("hide_connection_warnings"),
            "TV users can opt back into stream warnings"
        );
    }
}
