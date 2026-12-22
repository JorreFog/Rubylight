//! Which programs are held to the limit: all that draw with Vulkan, but for those that are surely
//! no game. The layer is loaded into every one of them, whoever started it.
use std::path::Path;

/// What only the environment of a started game has.
const STARTERS: [&str; 7] = [
    "RUBYLIGHT_LIMITER",
    "SteamAppId",
    "SteamGameId",
    "STEAM_COMPAT_DATA_PATH",
    "WINEPREFIX",
    "HEROIC_APP_NAME",
    "LUTRIS_GAME_UUID",
];
/// They show other programs' pictures, a game's among them, and must never wait for one.
const COMPOSITORS: [&str; 14] = [
    "Hyprland",
    "Xwayland",
    "cosmic-comp",
    "gamescope",
    "gamescope-wl",
    "gnome-shell",
    "kwin_wayland",
    "kwin_x11",
    "labwc",
    "niri",
    "plasmashell",
    "sway",
    "wayfire",
    "weston",
];
/// Players, recorders and stream clients, which follow a clock of their own.
const PLAYERS: [&str; 8] = [
    "butterpollo",
    "haruna",
    "moonlight",
    "mpv",
    "nightjar",
    "obs",
    "totem",
    "vlc",
];

/// Whether the process with this program, command line and libraries is a game. `started` is
/// whether a launcher started it as one.
fn judge(program: &str, arguments: &[u8], libraries: &str, started: bool) -> bool {
    if COMPOSITORS.contains(&program) {
        return false;
    }
    // One process of a browser, and of each program built on one, draws all of its windows.
    let browser = arguments
        .split(|byte| *byte == 0)
        .any(|argument| argument == b"--type=gpu-process");
    // GTK 4 draws ordinary windows with Vulkan.
    started || !(PLAYERS.contains(&program) || browser || libraries.contains("/libgtk-4.so"))
}
/// Whether this process is a game.
pub fn is_game() -> bool {
    let read = |name: &str| std::fs::read(Path::new("/proc/self").join(name)).unwrap_or_default();
    let program = std::fs::read_link("/proc/self/exe").unwrap_or_default();
    judge(
        &program.file_name().unwrap_or_default().to_string_lossy(),
        &read("cmdline"),
        &String::from_utf8_lossy(&read("maps")),
        STARTERS.iter().any(|name| std::env::var_os(name).is_some()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn games_are_told_from_the_desktop() {
        let plain = |program| judge(program, b"program\0--fullscreen\0", "", false);
        // A game or an emulator that nothing marks as one, and Wine's.
        assert!(plain("vkcube") && plain("dolphin-emu") && plain("wine64-preloader"));
        assert!(!plain("kwin_wayland") && !plain("mpv"));
        // The nested compositor of a game that Steam started waits for the game, not for a clock.
        assert!(!judge("gamescope", b"", "", true));
        let browser = b"app\0--type=gpu-process\0--no-sandbox\0";
        assert!(!judge("vesktop", browser, "", false));
        // A game built on a browser.
        assert!(judge("nw", browser, "", true));
        assert!(!judge("files", b"", "7f00 /usr/lib/libgtk-4.so.1\n", false));
    }
}
