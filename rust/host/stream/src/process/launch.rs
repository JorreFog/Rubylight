//! Application launch preparation, environment assembly, and deferred sign-in placeholders.

use super::RunningApp;
use super::commands::{app_bool, exit_timeout, expand};
use super::focus::running_settings_unwatched;
use anyhow::{Context, Result};
use butterpollo_session::state::{App, PrepCommand};
use std::collections::{BTreeMap, HashMap};

/// Sanitizes an application display name before placing it in `SUNSHINE_APP_NAME` /
/// `APOLLO_APP_NAME`, which `expand()` substitutes into `cmd.exe` command templates.
/// Matches `butterpollo_crypto::pairing::command_device_name` by replacing shell
/// metacharacters (`&`, `|`, `"`, `(`, `)`, `%`, `^`, `<`, `>`, `;`, `\r`, `\n`, etc.)
/// while keeping normal letters, digits, spaces, and benign punctuation intact.
fn command_app_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | ':') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Sanitizes an application UUID before placing it in `APOLLO_APP_UUID`.
fn command_app_uuid(uuid: &str) -> String {
    uuid.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect()
}

/// Whether starting the app runs any command, which needs the user's
/// environment and token.
fn runs_commands(h: &crate::state::Shared, app: &App) -> bool {
    !app.cmd.trim().is_empty()
        || !app.prep.is_empty()
        || app
            .extra
            .get("playnite-id")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|id| !id.trim().is_empty())
        || playnite_fullscreen(app)
        || app
            .extra
            .get("detached")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|commands| !commands.is_empty())
        || (!app_bool(app, "exclude-global-prep-cmd", false)
            && h.config.read().unwrap().get("global_prep_cmd", "[]").trim() != "[]")
}
/// The launch argument the host sets for a background stream's app; see
/// [`butterpollo_session::background`].
pub const BACKGROUND_ARG: &str = "rubylightBackgroundStream";
/// The launch argument the host sets when stream-scoped Steam Big Picture is enabled for
/// this launch's effective configuration (never accepted from client query parameters).
pub const STEAM_BIG_PICTURE_ARG: &str = "rubylightSteamBigPicture";
/// Host-only launch decision. HTTPS launches always replace the query value.
pub(crate) const SDL_GAMEPAD_ARG: &str = "rubylightSdlGamepadCompatibility";

/// Pass the SDL hint to the game and its children only. Keep the environment used
/// by preparation, undo and client commands intact, including explicit user hints.
pub(super) fn game_environment(
    environment: &BTreeMap<String, String>,
    sdl_gamepad: bool,
) -> std::borrow::Cow<'_, BTreeMap<String, String>> {
    const RAW_INPUT: &str = "SDL_JOYSTICK_RAWINPUT";
    let mut game = std::borrow::Cow::Borrowed(environment);
    if sdl_gamepad
        && !environment.iter().any(|(key, value)| {
            key.eq_ignore_ascii_case(RAW_INPUT)
                || (key.eq_ignore_ascii_case("SDL_XINPUT_ENABLED")
                    && butterpollo_config::config::parse_boolean(value) == Some(false))
        })
    {
        game.to_mut().insert(RAW_INPUT.into(), "0".into());
    }
    game
}

/// A failed preparation command as the device shows it: the app, which command (counted
/// across the global ones and the app's own, in the order they run), what went wrong and
/// where to look.
pub(super) fn prep_failure(app: &str, index: usize, what: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "{app}: preparation command {} {what}. On the PC, check the preparation commands of this app in the Library and the Global prep commands in Settings, Games.",
        index + 1
    )
}
/// Why waiting for preparation command `index` failed. When the launch was `stopped`, the stop
/// is the reason, also when ending the command failed (an elevated command Windows would not
/// end, or one slow to go): not a timeout.
pub(super) fn wait_failure(app: &str, index: usize, stopped: bool) -> anyhow::Error {
    if stopped {
        anyhow::anyhow!(LAUNCH_STOPPED)
    } else {
        prep_failure(app, index, "did not finish within 120 seconds")
    }
}
/// Why a launch that Quit, End session or the device's next launch stopped failed.
pub const LAUNCH_STOPPED: &str = "The launch was stopped before the game started.";
pub fn launch(
    h: &crate::state::Shared,
    app: &App,
    args: &HashMap<String, String>,
) -> Result<RunningApp> {
    // Reading the signed-in user's environment opens their token: a launch stage of its own.
    let environment = crate::nvhttp::launch::timed("app environment", || {
        butterpollo_win_io::process::user_environment()
    });
    launch_with_environment(h, app, args, environment)
}
pub(super) fn launch_with_environment(
    h: &crate::state::Shared,
    app: &App,
    args: &HashMap<String, String>,
    environment: Result<BTreeMap<String, String>>,
) -> Result<RunningApp> {
    let background = args.get(BACKGROUND_ARG).is_some_and(|v| v == "1");
    let terminate_on_pause = app_bool(
        app,
        "terminate-on-pause",
        h.config
            .read()
            .unwrap()
            .boolean("terminate_on_pause", false),
    );
    let exit_timeout = exit_timeout(app, &h.config.read().unwrap());
    let scale_factor = args
        .get("scaleFactor")
        .map(|v| v.parse::<u32>())
        .transpose()?
        .unwrap_or(100);
    let gcmap = args
        .get("gcmap")
        .map(|v| v.parse::<u32>())
        .transpose()?
        .unwrap_or(0);
    // The PlayStation controllers among gcmap's slots (`psmap`, additive; older clients omit it).
    let psmap = args
        .get("psmap")
        .map(|v| v.parse::<u32>())
        .transpose()?
        .unwrap_or(0)
        & gcmap
        & 0xFFFF;
    if let Some(value) = args.get("surroundParams") {
        value.parse::<u64>()?;
    }
    if let Some(value) = args.get("surroundAudioInfo") {
        // Java clients send 7.1.4's mask << 16 | count as a negative int.
        crate::stream::audio_encoder::surround_audio_info(value)
            .with_context(|| format!("surroundAudioInfo {value:?} is not a number"))?;
    }
    let mut environment = match environment {
        Ok(environment) => environment,
        Err(error) => {
            // Before anyone signs in (a service after a reboot) the sign-in
            // screen can still be streamed. As in Vibepollo, the app's
            // commands wait until a user signs in.
            let mut placeholder = app.clone();
            placeholder.cmd.clear();
            placeholder.prep.clear();
            placeholder.extra.remove("detached");
            placeholder.extra.remove("state-cmd");
            placeholder.extra.remove("steam-id");
            placeholder.extra.remove("steam-install-dir");
            placeholder.extra.remove("launcher-install-dir");
            placeholder.extra.remove("launcher-launch");
            placeholder.extra.remove("launcher-command");
            placeholder.extra.remove("playnite-id");
            placeholder.extra.remove("playnite-fullscreen");
            placeholder
                .extra
                .insert("exclude-global-prep-cmd".into(), true.into());
            placeholder
                .extra
                .insert("exclude-global-state-cmd".into(), true.into());
            let mut system = BTreeMap::new();
            // The launching client owns the session, as with a started app.
            for (arg, name) in [("clientUuid", "UUID"), ("clientName", "NAME")] {
                if let Some(value) = args.get(arg) {
                    let value = if arg == "clientName" {
                        butterpollo_crypto::pairing::command_device_name(value)
                    } else {
                        value.clone()
                    };
                    system.insert(format!("SUNSHINE_CLIENT_{name}"), value.clone());
                    system.insert(format!("APOLLO_CLIENT_{name}"), value);
                }
            }
            let mut running = RunningApp::with_environment(&placeholder, system)?;
            running.background = background;
            running.terminate_on_pause = terminate_on_pause;
            running.exit_timeout = exit_timeout;
            if runs_commands(h, app) {
                tracing::info!(app = %app.name, %error, "no signed-in user; the application starts after sign-in");
                running.deferred = Some((app.clone(), args.clone()));
            }
            return Ok(running);
        }
    };
    let mut app = app.clone();
    let document = h.app_document.read().unwrap();
    if let Some(values) = document.get("env").and_then(serde_json::Value::as_object) {
        for (key, value) in values {
            environment.insert(
                key.to_uppercase(),
                expand(
                    value.as_str().ok_or_else(|| {
                        anyhow::anyhow!("application environment must contain strings")
                    })?,
                    &environment,
                )?,
            );
        }
    }
    drop(document);
    if background {
        for (key, value) in butterpollo_session::background::ENVIRONMENT {
            environment.insert(key.into(), value.into());
        }
    }
    if !app_bool(&app, "exclude-global-state-cmd", false) {
        let mut global: Vec<PrepCommand> =
            serde_json::from_str(h.config.read().unwrap().get("global_state_cmd", "[]"))?;
        let mut local: Vec<PrepCommand> = serde_json::from_value(
            app.extra
                .get("state-cmd")
                .cloned()
                .unwrap_or_else(|| serde_json::json!([])),
        )?;
        global.append(&mut local);
        app.extra
            .insert("state-cmd".into(), serde_json::to_value(global)?);
    }
    let fallback_mode = h
        .config
        .read()
        .unwrap()
        .get("fallback_mode", "1920x1080x60")
        .to_owned();
    let mode: Vec<_> = args
        .get("mode")
        .unwrap_or(&fallback_mode)
        .split('x')
        .collect();
    let (render_width, render_height) = butterpollo_media_policy::display_policy::render_dimensions(
        mode.first()
            .and_then(|value| value.parse().ok())
            .unwrap_or(1920),
        mode.get(1)
            .and_then(|value| value.parse().ok())
            .unwrap_or(1080),
        i64::from(scale_factor),
        app.extra
            .get("scale-factor")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(100),
    );
    for (name, value) in [
        ("SUNSHINE_APP_ID", app.id().to_string()),
        ("SUNSHINE_APP_NAME", command_app_name(&app.name)),
        ("SUNSHINE_CLIENT_WIDTH", render_width.to_string()),
        ("SUNSHINE_CLIENT_HEIGHT", render_height.to_string()),
        (
            "SUNSHINE_CLIENT_FPS",
            mode.get(2).unwrap_or(&"60").to_string(),
        ),
        (
            "SUNSHINE_CLIENT_HDR",
            if args.get("hdrMode").is_some_and(|v| v == "1") {
                "true"
            } else {
                "false"
            }
            .into(),
        ),
        ("SUNSHINE_CLIENT_GCMAP", gcmap.to_string()),
        ("SUNSHINE_CLIENT_PSMAP", psmap.to_string()),
        (
            "SUNSHINE_CLIENT_HOST_AUDIO",
            if args.get("localAudioPlayMode").is_some_and(|v| v == "1") {
                "true"
            } else {
                "false"
            }
            .into(),
        ),
        (
            "SUNSHINE_CLIENT_ENABLE_SOPS",
            if args.get("sops").is_some_and(|v| v == "1") {
                "true"
            } else {
                "false"
            }
            .into(),
        ),
    ] {
        environment.insert(name.into(), value);
    }
    if let Some(rate) = mode.get(2) {
        let rate = crate::nvhttp::launch_steps::parse_launch_mode_rate(rate)?;
        environment.insert("SUNSHINE_CLIENT_FPS".into(), rate.to_string());
    }
    #[cfg(target_os = "linux")]
    for (name, value) in butterpollo_win_io::limiter::game_environment(environment.keys()) {
        environment.insert(name.into(), value);
    }
    for (key, value) in args {
        let name = match key.as_str() {
            "clientName" => Some("NAME"),
            "clientUuid" => Some("UUID"),
            "surroundParams" => Some("AUDIO_SURROUND_PARAMS"),
            "surroundAudioInfo" => Some("AUDIO_CONFIGURATION"),
            _ => None,
        };
        if let Some(name) = name {
            let value = if key == "clientName" {
                butterpollo_crypto::pairing::command_device_name(value)
            } else {
                value.clone()
            };
            environment.insert(format!("SUNSHINE_CLIENT_{name}"), value);
        }
    }
    for (key, value) in environment.clone() {
        if let Some(suffix) = key.strip_prefix("SUNSHINE_") {
            environment.insert(format!("APOLLO_{suffix}"), value);
        }
    }
    // Apollo/Vibepollo additions: the app's UUID, the client's own mode
    // before render scaling, and its scale factor.
    for (name, value) in [
        (
            "APOLLO_APP_UUID",
            command_app_uuid(
                app.extra
                    .get("uuid")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default(),
            ),
        ),
        (
            "APOLLO_CLIENT_RENDER_WIDTH",
            mode.first()
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(1920)
                .to_string(),
        ),
        (
            "APOLLO_CLIENT_RENDER_HEIGHT",
            mode.get(1)
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(1080)
                .to_string(),
        ),
        ("APOLLO_CLIENT_SCALE_FACTOR", scale_factor.to_string()),
        ("APOLLO_APP_STATUS", "STARTING".to_owned()),
    ] {
        environment.insert(name.into(), value);
    }
    if !app_bool(&app, "exclude-global-prep-cmd", false) {
        let mut global: Vec<PrepCommand> =
            serde_json::from_str(h.config.read().unwrap().get("global_prep_cmd", "[]"))?;
        global.append(&mut app.prep);
        app.prep = global;
    }
    // Untouched imported launcher commands (such as ROM profiles and game folders) hold literal
    // paths in `launcher-launch`; expanding `$` in `app.cmd` would mangle or fail on filenames
    // containing `$` and break the `launcher-command == app.cmd` match in `RunningApp`.
    let unmodified_imported = app.extra.contains_key("launcher-launch")
        && app
            .extra
            .get("launcher-command")
            .and_then(serde_json::Value::as_str)
            == Some(app.cmd.as_str());
    if !unmodified_imported {
        app.cmd = expand(&app.cmd, &environment)?;
    }
    let unmodified_working_dir = unmodified_imported
        && (app
            .extra
            .get("launcher-install-dir")
            .and_then(serde_json::Value::as_str)
            == Some(app.working_dir.as_str())
            || app
                .extra
                .get("launcher-launch")
                .and_then(|v| v.get("program"))
                .and_then(serde_json::Value::as_str)
                .and_then(|p| std::path::Path::new(p).parent())
                .is_some_and(|parent| parent.to_string_lossy() == app.working_dir));
    if !unmodified_working_dir {
        app.working_dir = expand(&app.working_dir, &environment)?;
    }
    for prep in &mut app.prep {
        prep.r#do = expand(&prep.r#do, &environment)?;
        prep.undo = expand(&prep.undo, &environment)?;
    }
    if let Some(commands) = app
        .extra
        .get_mut("detached")
        .and_then(serde_json::Value::as_array_mut)
    {
        for command in commands {
            *command = serde_json::Value::String(expand(
                command
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("detached command must be a string"))?,
                &environment,
            )?);
        }
    }
    // An app linked to a Playnite game has no command: Playnite starts it.
    let playnite_id = app
        .extra
        .get("playnite-id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty() && app.cmd.trim().is_empty())
        .map(str::to_owned);
    let fullscreen = app.cmd.trim().is_empty() && playnite_fullscreen(&app);
    let config = h.config.read().unwrap().clone();
    // Without this the device was left on the desktop, and nothing said why.
    if !fullscreen && playnite_id.is_some() && !config.boolean("playnite_enabled", true) {
        anyhow::bail!(
            "{}: Playnite integration is turned off on this PC, and only Playnite can start this game. Turn it on in the Rubylight console, under Settings, Games.",
            app.name
        );
    }
    let sdl_gamepad = !fullscreen
        && playnite_id.is_none()
        && match args.get(SDL_GAMEPAD_ARG) {
            Some(value) => value == "1",
            None => crate::stream::console_sdl_gamepad(&config, &app)?,
        };
    // Lossless Scaling scales the focused window; it would pull the game in
    // front of the person using the PC.
    let lossless = if fullscreen || background {
        None
    } else {
        let fps = mode
            .get(2)
            .and_then(|rate| rate.parse::<f64>().ok())
            .map_or(60., |rate| if rate >= 1000. { rate / 1000. } else { rate });
        butterpollo_media_policy::lossless::options(&serde_json::to_value(&app)?, &config, fps)
    };
    // Lossless Scaling looks for the game among the processes that start
    // after this.
    let baseline = lossless
        .as_ref()
        .map(|_| butterpollo_win_io::process::processes().unwrap_or_default());
    // The game reads its own settings files as it starts: the device's own go in first (a
    // launch they cannot be swapped for fails), then the stream's keys.
    let settings_swap = crate::nvhttp::launch::timed("game settings", || {
        crate::game_settings::launching(h, &app, args, &environment)
    })?;
    // Until the game runs, a failed launch puts back only the PC's files: the device's copies
    // stay as they were.
    let cancel = |swap: Option<crate::game_settings::Swap>| {
        if let Some(swap) = swap {
            swap.cancel();
        }
    };
    let swapped = settings_swap
        .as_ref()
        .map_or_else(Vec::new, |swap| swap.files().to_vec());
    if let Err(error) = crate::nvhttp::launch::timed("game files", || {
        crate::game_files::launching_beside(h, &app, args, &swapped)
    }) {
        cancel(settings_swap);
        return Err(error);
    }
    let exit_grace = std::time::Duration::from_secs(config.game_exit_grace_secs());
    let steam_big_picture = resolve_steam_big_picture(background, args, &app, &config);
    let cancellation = h.launch_cancellation();
    let mut running = match RunningApp::with_environment_cancellable_options(
        &app,
        environment,
        cancellation.as_deref(),
        exit_grace,
        steam_big_picture.then(|| h.directory.clone()),
        sdl_gamepad,
    ) {
        Ok(running) => running,
        Err(error) => {
            cancel(settings_swap);
            return Err(error);
        }
    };
    if running_settings_unwatched(&app) && settings_swap.is_some() {
        let warning = format!(
            "{}: game settings files: this app starts its game through detached commands or a launcher, whose game the host may not see, so its settings files go back when the stream ends even if the game still runs. The PC's last three files stay as backups.",
            app.name
        );
        h.warnings
            .set(crate::game_settings::UNWATCHED_WARNING, warning);
    }
    running.settings_swap = settings_swap;
    // Recorded at once: a host crash in the first seconds still waits for the game.
    running.watch_game();
    running.background = background;
    running.terminate_on_pause = terminate_on_pause;
    running.exit_timeout = exit_timeout;
    if fullscreen || playnite_id.is_some() {
        let launch = crate::playnite::Launch::start(
            h,
            if fullscreen {
                None
            } else {
                playnite_id.as_deref()
            },
            &running.environment,
            background,
            running.settings_swap.is_some(),
        );
        match launch {
            Ok(launch) => running.playnite = Some(launch),
            Err(error) => {
                cancel(running.settings_swap.take());
                return Err(error);
            }
        }
    }
    running.playnite_fullscreen = fullscreen;
    if let (Some(options), Some(baseline)) = (lossless, baseline) {
        let folder: Box<dyn Fn() -> Option<String> + Send> = match &running.playnite {
            Some(launch) => Box::new(launch.folder()),
            None => {
                let steam = app
                    .extra
                    .get("steam-install-dir")
                    .or_else(|| app.extra.get("launcher-install-dir"))
                    .and_then(serde_json::Value::as_str)
                    .filter(|folder| !folder.trim().is_empty())
                    .map(str::to_owned)
                    .or_else(|| (!running.working.is_empty()).then(|| running.working.clone()));
                Box::new(move || steam.clone())
            }
        };
        running.lossless = Some(crate::lossless::Session::start(
            options,
            config.get("lossless_scaling_path", "").to_owned(),
            baseline,
            running.child.as_ref().map_or(0, |child| child.pid),
            folder,
        ));
    }
    Ok(running)
}
fn resolve_steam_big_picture(
    background: bool,
    args: &HashMap<String, String>,
    app: &App,
    config: &butterpollo_config::config::Config,
) -> bool {
    !background
        && args.get(STEAM_BIG_PICTURE_ARG).map_or_else(
            || app_bool(app, "steam-big-picture", config.steam_big_picture()),
            |v| v == "1",
        )
}

fn playnite_fullscreen(app: &App) -> bool {
    match app.extra.get("playnite-fullscreen") {
        Some(serde_json::Value::Number(n)) => n.as_i64() == Some(1),
        _ => app_bool(app, "playnite-fullscreen", false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdl_gamepad_hint_preserves_user_choices_and_background_input() {
        let raw = "SDL_JOYSTICK_RAWINPUT";
        let background = "SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS";
        let base = BTreeMap::from([(background.into(), "1".into())]);
        assert_eq!(*game_environment(&base, false), base);
        let game = game_environment(&base, true);
        assert_eq!(game[raw], "0");
        assert_eq!(game[background], "1");
        assert!(!base.contains_key(raw));
        for (key, value) in [
            (raw, "1"),
            ("Sdl_Joystick_RawInput", "0"),
            ("sdl_joystick_rawinput", ""),
            ("SDL_XINPUT_ENABLED", "0"),
            ("sdl_xinput_enabled", "false"),
        ] {
            let env = BTreeMap::from([(key.into(), value.into())]);
            assert_eq!(*game_environment(&env, true), env);
        }
    }

    #[test]
    fn console_sdl_gamepad_requires_explicit_on_and_honors_the_app_override() {
        let mut app: App = serde_json::from_value(serde_json::json!({"name":"Console"})).unwrap();
        let mut config = butterpollo_config::config::Config::default();
        assert!(!crate::stream::console_sdl_gamepad(&config, &app).unwrap());
        config
            .values
            .insert("sdl_gamepad_compatibility".into(), "on".into());
        assert!(crate::stream::console_sdl_gamepad(&config, &app).unwrap());
        app.extra.insert(
            "config-overrides".into(),
            serde_json::json!({"sdl_gamepad_compatibility":"off"}),
        );
        assert!(!crate::stream::console_sdl_gamepad(&config, &app).unwrap());
        assert_eq!(config.get("sdl_gamepad_compatibility", ""), "on");
    }

    #[test]
    fn explicit_zero_arg_overrides_global_steam_big_picture_true() {
        let global_on =
            butterpollo_config::config::Config::parse("steam_big_picture = true\n").unwrap();
        let app: App = serde_json::from_value(serde_json::json!({
            "name": "Hades",
            "cmd": "cmd /c start \"\" steam://rungameid/1145360"
        }))
        .unwrap();

        // Explicit "0" from launch_steps (per-device/per-app false override or Nucleus Co-op) wins.
        let mut args = HashMap::new();
        args.insert(STEAM_BIG_PICTURE_ARG.into(), "0".into());
        assert!(!resolve_steam_big_picture(false, &args, &app, &global_on));

        // Explicit "1" wins even when global config is false.
        let global_off = butterpollo_config::config::Config::default();
        args.insert(STEAM_BIG_PICTURE_ARG.into(), "1".into());
        assert!(resolve_steam_big_picture(false, &args, &app, &global_off));

        // Background streams never enter Big Picture even with explicit "1".
        assert!(!resolve_steam_big_picture(true, &args, &app, &global_on));

        // Console launch (no arg) respects app/global fallback.
        assert!(resolve_steam_big_picture(
            false,
            &HashMap::new(),
            &app,
            &global_on
        ));
        assert!(!resolve_steam_big_picture(
            false,
            &HashMap::new(),
            &app,
            &global_off
        ));
    }

    #[test]
    fn unmodified_imported_rom_command_with_dollar_is_not_mangled_by_env_expansion() {
        let f = crate::state::test_support::Fixture::new();
        let emu_dir = f.host.directory.join("Eden$Dir");
        std::fs::create_dir_all(&emu_dir).unwrap();
        let missing_emu = emu_dir.join("missing-eden.exe");
        let cmd = format!(
            "\"{}\" -f -g \"D:\\ROMs\\Game$(1).nsp\"",
            missing_emu.display()
        );
        let app: App = serde_json::from_value(serde_json::json!({
            "name": "Game $(1)",
            "cmd": cmd,
            "working-dir": emu_dir.to_string_lossy(),
            "launcher-source": "rom",
            "launcher-install-dir": emu_dir.to_string_lossy(),
            "launcher-command": cmd,
            "launcher-launch": {
                "kind": "program",
                "program": missing_emu.to_string_lossy(),
                "arguments": "-f -g \"D:\\ROMs\\Game$(1).nsp\""
            }
        }))
        .unwrap();
        // Fails only when spawning the nonexistent executable, never with an env-var expansion
        // error on the literal `$(1)` in the ROM filename.
        let err = launch_with_environment(&f.host, &app, &HashMap::new(), Ok(BTreeMap::new()))
            .err()
            .expect("missing executable should fail spawn");
        let text = format!("{err:#}");
        assert!(
            !text.contains("unterminated environment variable")
                && !text.contains("application executable not found"),
            "expected direct launcher-launch path without cmd expansion, got: {text}"
        );
    }
}
