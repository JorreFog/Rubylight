//! Async Tokio host server lifecycle, logging, panic hook, and graceful shutdown.
use crate::service_tasks;
use anyhow::{Context, Result};
use butterpollo_stream::{
    dsu, game_files, game_settings, host_warnings, internet_play, invites, library, logging,
    mcp_bridge, multiclient, network, nvhttp, nvidia_component, radeon_session, remote_display,
    rtsp_server, runtime, session_end, state, steamgriddb, stream, tls,
    webrtc_bridge::WebRtcWebService, win_bridge,
};
use butterpollo_web::{native_api, web};
use butterpollo_webrtc::WebRtcRuntime;
use std::{
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

fn log_encoder_gpu_check() {
    use butterpollo_media_policy::encoder_gpu::{Refusal, Runtimes, check};
    let adapters = butterpollo_win_graphics::capture::gpus()
        .map(|gpus| butterpollo_win_graphics::capture::gpu_adapters(&gpus))
        .unwrap_or_default();
    match check(&adapters, Runtimes::ALL) {
        Ok(()) => {}
        // No driver may only mean the GPU is not up yet, as at boot.
        Err(refusal @ Refusal::NoGpu) => {
            tracing::warn!(%refusal, "no graphics adapter yet; streams wait for an AMD, NVIDIA or Intel GPU");
        }
        Err(refusal) => {
            tracing::error!(%refusal, "this PC cannot stream; no AMD, NVIDIA or Intel GPU");
        }
    }
}

enum StartupSink {
    Buffer(Vec<u8>),
    Live(tracing_appender::non_blocking::NonBlocking),
}

const STARTUP_LOG_BUFFER_MAX: usize = 1024 * 1024;

#[derive(Clone)]
struct StartupWriter(Arc<std::sync::Mutex<StartupSink>>);

struct StartupWriterGuard(Arc<std::sync::Mutex<StartupSink>>);

impl StartupWriter {
    fn new() -> Self {
        Self(Arc::new(std::sync::Mutex::new(StartupSink::Buffer(
            Vec::new(),
        ))))
    }

    fn attach(
        &self,
        shared_log: &SharedLogFile,
        writer: tracing_appender::non_blocking::NonBlocking,
    ) {
        let mut sink = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let StartupSink::Buffer(buffered) = &*sink
            && !buffered.is_empty()
        {
            use std::io::Write;
            let mut file = shared_log
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = file.write_all(buffered);
            let _ = file.flush();
        }
        *sink = StartupSink::Live(writer);
    }
}

impl std::io::Write for StartupWriterGuard {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut sink = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &mut *sink {
            StartupSink::Buffer(pending) => {
                let room = STARTUP_LOG_BUFFER_MAX.saturating_sub(pending.len());
                let take = buf.len().min(room);
                pending.extend_from_slice(&buf[..take]);
                Ok(buf.len())
            }
            StartupSink::Live(writer) => writer.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let mut sink = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &mut *sink {
            StartupSink::Buffer(_) => Ok(()),
            StartupSink::Live(writer) => writer.flush(),
        }
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for StartupWriter {
    type Writer = StartupWriterGuard;

    fn make_writer(&'a self) -> Self::Writer {
        StartupWriterGuard(self.0.clone())
    }
}

#[derive(Clone)]
struct SharedLogFile(std::sync::Arc<std::sync::Mutex<butterpollo_session::logfile::RotatingFile>>);

impl SharedLogFile {
    fn new(file: butterpollo_session::logfile::RotatingFile) -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(file)))
    }
}

impl std::io::Write for SharedLogFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .flush()
    }
}

fn utc_timestamp(now: std::time::SystemTime) -> String {
    let dt = time::OffsetDateTime::from(now);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}Z",
        dt.year(),
        u8::from(dt.month()),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second(),
        dt.microsecond(),
    )
}

fn panic_payload(info: &std::panic::PanicHookInfo<'_>) -> String {
    if let Some(s) = info.payload().downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

fn format_panic_line(
    timestamp: &str,
    thread: &str,
    location: Option<&str>,
    message: &str,
) -> String {
    let location = location.unwrap_or("unknown");
    format!(
        "{timestamp} ERROR butterpollo: host panicked thread={thread:?} location={location:?} message={message:?}\n"
    )
}

fn write_panic_line(log: &SharedLogFile, line: &str) -> bool {
    let deadline = Instant::now() + Duration::from_millis(50);
    loop {
        match log.0.try_lock() {
            Ok(mut file) => {
                use std::io::Write;
                return file.write_all(line.as_bytes()).is_ok() && file.flush().is_ok();
            }
            Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                use std::io::Write;
                let mut file = poisoned.into_inner();
                return file.write_all(line.as_bytes()).is_ok() && file.flush().is_ok();
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

/// Logs panics directly to `butterpollo.log` and flushes before the process aborts
/// (`panic = "abort"` in release) or the crash minidump helper runs.
fn install_panic_hook(log: SharedLogFile) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        thread_local! {
            static IN_HOOK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        if !IN_HOOK.replace(true) {
            let thread = std::thread::current()
                .name()
                .unwrap_or("unnamed")
                .to_owned();
            let location = info
                .location()
                .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()));
            let message = panic_payload(info);
            let timestamp = utc_timestamp(std::time::SystemTime::now());
            let line = format_panic_line(&timestamp, &thread, location.as_deref(), &message);
            if !write_panic_line(&log, &line) {
                tracing::error!(
                    thread = %thread,
                    location = location.as_deref().unwrap_or("unknown"),
                    panic = %message,
                    "host panicked"
                );
            }
            IN_HOOK.set(false);
        }
        previous(info);
    }));
}

/// Host warning code for a service give-up episode
/// (`butterpollo_stream::host_warnings` codes live alongside this pattern).
const SERVICE_RESTART_LIMIT: &str = "service_restart_limit";
/// The supervisor's restart-limit marker file in the profile directory; the
/// name must match `restart_limit_marker` in the service's `supervisor.rs`
/// exactly (the service writes it in this host's `--config-dir`).
const SERVICE_RESTART_LIMIT_MARKER: &str = "service-restart-limit.json";

/// The restart-limit marker at startup, if the service gave up restarting
/// this host in an earlier episode: its path and body, still on disk. The
/// caller surfaces it first and deletes it after (see
/// [`surface_service_restart_limit`]), so it shows once per episode. An
/// unreadable marker still surfaces, with an empty body.
fn read_restart_limit_marker(directory: &std::path::Path) -> Option<(PathBuf, String)> {
    let marker = directory.join(SERVICE_RESTART_LIMIT_MARKER);
    if !marker.is_file() {
        return None;
    }
    let body = std::fs::read_to_string(&marker).unwrap_or_default();
    Some((marker, body))
}

fn delete_restart_limit_marker(marker: &std::path::Path) {
    if let Err(error) = std::fs::remove_file(marker) {
        // It surfaces again at the next start; say why in the log.
        tracing::warn!(%error, "the restart-limit marker could not be deleted; it will be shown again at the next start");
    }
}

/// Surface a previous service give-up episode (the marker the supervisor
/// wrote when it stopped restarting the host) as a host warning, then
/// delete the marker so it shows once. Only restarting the service (or
/// Windows) revives hosting after a give-up.
fn surface_service_restart_limit(h: &state::Shared) {
    let Some((marker, body)) = read_restart_limit_marker(&h.directory) else {
        return;
    };
    tracing::error!(
        marker = %marker.display(),
        marker_body = %body.trim(),
        "the service gave up restarting the host after repeated failures; hosting stopped until the service is restarted"
    );
    h.warnings.set(
        SERVICE_RESTART_LIMIT,
        "Rubylight had stopped after several failures in a short time. It runs again now. If this comes back, download the support bundle under Help and report it.",
    );
    delete_restart_limit_marker(&marker);
}

enum ExitAction {
    Return,
    Exit(i32),
}

pub(crate) async fn run(args: crate::cli::Args, assets: PathBuf) -> Result<()> {
    let supervised = args.service_stop_source.is_some();
    let stop_signal =
        butterpollo_win_io::process::StopSignal::new(args.service_stop_source.as_deref())?;
    let directory = match &args.config_dir {
        Some(directory) => directory.clone(),
        None => butterpollo_session::paths::portable_profile()?,
    };
    if let Some(dir) = &args.timing_record {
        let resolved = if dir == std::path::Path::new("@parent") {
            directory.parent().unwrap_or(&directory).join("record")
        } else {
            dir.clone()
        };
        butterpollo_stream::timing_record::set_directory(resolved);
    }
    let startup_writer = StartupWriter::new();
    {
        use tracing_subscriber::prelude::*;
        // Initialize tracing before `Host::load` so startup diagnostics are
        // buffered until the configured log file is opened and attached.
        // The service host has no console; formatting every event a second
        // time for a stdout nobody reads is wasted work.
        let terminal = std::io::IsTerminal::is_terminal(&std::io::stdout());
        tracing_subscriber::registry()
            .with(logging::layer_with_override(
                "info",
                args.rust_log.as_deref(),
            ))
            .with(
                tracing_subscriber::fmt::layer()
                    .with_writer(startup_writer.clone())
                    .with_ansi(false),
            )
            .with(terminal.then(tracing_subscriber::fmt::layer))
            .init();
    }
    let h = state::Host::load(directory, assets, args.port)?;
    butterpollo_stream::dvr_store::recover_at_start(&h);
    // Crash reporting must not keep the host from starting, e.g. when the
    // reporter process is blocked.
    let crash_reporting = butterpollo_win_io::crash::initialize(&h.directory).err();
    win_bridge::install_hooks();
    #[cfg(target_os = "linux")]
    if let Err(error) = butterpollo_win_io::limiter::publish(&h.directory) {
        tracing::warn!(
            error = format!("{error:#}"),
            "games that the host does not start itself have no frame limit"
        );
    }
    let display_recovery = match butterpollo_win_display::display_recovery::initialize_with(
        &h.directory,
        win_bridge::recovery_hooks(),
    ) {
        Ok(outcome) => outcome,
        Err(error) if !error.to_string().contains("another host owns") => {
            tracing::warn!(
                error = format!("{error:#}"),
                "display recovery initialization reported an error; continuing startup"
            );
            Some(error)
        }
        Err(error) => return Err(error),
    };
    let log_path = h
        .config
        .read()
        .unwrap()
        .path("log_path", &h.directory, "logs/butterpollo.log");
    let open = |path: &std::path::Path| -> Result<_> {
        std::fs::create_dir_all(path.parent().context("log directory missing")?)?;
        Ok(butterpollo_session::logfile::RotatingFile::open_default(
            path,
        )?)
    };
    // A log_path that cannot be used (a folder, a missing drive) falls back to
    // the default file instead of keeping the host, and its console, down.
    let default_log = h.directory.join("logs/butterpollo.log");
    let (appender, unusable_log) = match open(&log_path) {
        Ok(appender) => (appender, None),
        Err(error) if log_path != default_log => (open(&default_log)?, Some((log_path, error))),
        Err(error) => return Err(error),
    };
    let log_level = h.config.read().unwrap().log_level();
    let shared_log = SharedLogFile::new(appender);
    let (writer, log_guard) = tracing_appender::non_blocking::NonBlockingBuilder::default()
        .buffered_lines_limit(8192)
        .lossy(true)
        .finish(shared_log.clone());
    startup_writer.attach(&shared_log, writer);
    logging::apply(log_level);
    install_panic_hook(shared_log);
    let action = match run_logged(
        &args,
        h.clone(),
        supervised,
        stop_signal,
        unusable_log,
        crash_reporting,
        display_recovery,
    )
    .await
    {
        Ok(action) => action,
        Err(error) => {
            tracing::error!(
                reason = h.stop_reason().unwrap_or("startup_or_runtime_error"),
                error = %format!("{error:#}"),
                exit_code = 1u32,
                "host exiting with error"
            );
            drop(log_guard);
            return Err(error);
        }
    };
    drop(log_guard);
    if let ExitAction::Exit(code) = action {
        std::process::exit(code);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_logged(
    args: &crate::cli::Args,
    h: state::Shared,
    supervised: bool,
    stop_signal: butterpollo_win_io::process::StopSignal,
    unusable_log: Option<(PathBuf, anyhow::Error)>,
    crash_reporting: Option<anyhow::Error>,
    display_recovery: Option<anyhow::Error>,
) -> Result<ExitAction> {
    if let Some((path, error)) = unusable_log {
        tracing::warn!(
            path = %path.display(),
            error = format!("{error:#}"),
            "log_path cannot be used; logging to the default file"
        );
    }
    if let Some(error) = crash_reporting {
        tracing::warn!(
            error = format!("{error:#}"),
            "crash reporting unavailable; the host runs without crash reports"
        );
    }
    if let Some(error) = display_recovery {
        tracing::warn!(
            error = format!("{error:#}"),
            "display settings from an interrupted stream were not all restored"
        );
    }
    // A service give-up episode from an earlier run shows once here.
    surface_service_restart_limit(&h);
    // Games a host that stopped mid-suspend left frozen run again first.
    crate::suspend_recovery::at_start(&h.directory);
    // Once logging runs: an unreadable file says so.
    butterpollo_win_display::display_arrangement::initialize_remembered(&h.directory);
    if let Err(error) = butterpollo_win_io::audio_app_route::recover(&h.directory) {
        tracing::warn!(
            error = format!("{error:#}"),
            "game audio devices from an interrupted stream were not all restored; retrying"
        );
    }
    if let Some(journal) = h.recover_session() {
        tracing::warn!(
            state = ?journal.state,
            owner = ?journal.owner,
            app = ?journal.app,
            "the previous host stopped during a session; it was cleared"
        );
    }
    if let Err(error) = library::stamp_synced(&h) {
        tracing::error!(error = %format!("{error:#}"), "the synced apps could not be stamped with their sync");
    }
    // NVIDIA's power profile for this executable before any GPU device opens in this process: the
    // driver reads it when the process first loads there, and NVENC at idle clocks encodes slower.
    let nvidia_config = h.config.read().unwrap().clone();
    // The driver panel controls the settings of the GPU the host streams from: Radeon's or
    // NVIDIA's. It is chosen once per host start.
    let panel_driver = tokio::task::spawn_blocking(move || {
        butterpollo_win_graphics::nvidia_profile::apply_configured(&nvidia_config);
        butterpollo_win_graphics::capture::panel_driver(&nvidia_config)
    })
    .await
    .unwrap_or_default();
    // With the NVIDIA component installed, the GPU and driver are asked which image enhancements
    // they offer, after the power profile, off startup's path: serverinfo and the console read
    // the answer. An adapter from an earlier host version is replaced first.
    nvidia_component::start(&h);
    // The first launcher scan for the native library runs on its own thread, so the first request
    // finds it done and startup does not wait.
    library::installed(&h);
    // Radeon settings a crashed run left changed are put back by the Radeon worker thread, which
    // owns every later Radeon write too and queues them behind the recovery. Startup does not
    // wait for it, and with no journal it never touches ADLX. The worker logs failures and retries.
    tracing::info!(
        driver = panel_driver.name(),
        "the driver settings panel controls this GPU maker's driver"
    );
    if let Err(error) = radeon_session::start(&h.radeon, &h.directory, panel_driver) {
        tracing::error!(
            error = %error,
            driver = panel_driver.name(),
            "the driver settings worker could not start; settings from an interrupted session stay in the journal"
        );
    }
    // The restore thread for keys in games' settings files starts, and puts back those a crashed
    // run left changed, as the Windows user once someone is signed in. A stream that writes one
    // of them first puts the PC's own value back itself.
    game_files::start(&h);
    // Game settings files a crashed run left swapped for a device are saved as that device's
    // copies and the PC's own put back, as the Windows user once someone is signed in.
    game_settings::start(&h);
    // Guests from paired devices: their places end with the game or their time.
    multiclient::start(&h);
    // What a Nucleus Co-op session left for the user at the console when an
    // earlier host stopped mid-session is put back before a stream can start
    // a new one.
    service_tasks::restore_nucleus_at_start(
        supervised,
        &h.directory,
        butterpollo_win_io::service::restore_nucleus_layers,
    );
    // The service's keys and backups: SYSTEM and Administrators only, also after a
    // profile was copied in or restored from a backup.
    for folder in ["credentials", butterpollo_session::settings_backup::BACKUPS] {
        let path = h.directory.join(folder);
        if butterpollo_win_io::process::is_system()
            && path.is_dir()
            && let Err(error) = butterpollo_win_io::process::restrict_to_administrators(&path)
        {
            tracing::warn!(%error, folder, "the folder permissions could not be repaired");
        }
    }
    // A SteamGridDB key typed into sunshine.conf, which every local user reads, moves there too.
    steamgriddb::migrate_key(&h);
    let ports = h.config.read().unwrap().ports()?;
    if let Err(error) = butterpollo_win_graphics::vulkan::reconcile(
        h.config.read().unwrap().boolean("vulkan_hdr_layer", true),
    ) {
        tracing::warn!(%error, "Vulkan HDR registration could not be reconciled");
    }
    let bind = network::bind_address(&h.config.read().unwrap(), args.bind)?;
    let discovery = match network::Discovery::start(&h.config.read().unwrap(), bind) {
        Ok(discovery) => discovery,
        Err(error) => {
            tracing::warn!(%error, "Moonlight discovery unavailable");
            None
        }
    };
    // Off unless `enable_dsu_server` is set; a taken port is a console warning.
    let (dsu_port, dsu_lan) = {
        let config = h.config.read().unwrap();
        (config.dsu_server_port(), config.dsu_server_lan())
    };
    dsu::start(dsu_port, dsu_lan, &h.warnings);
    let port_forward = network::port_forward(h.clone(), bind);
    let internet_play = internet_play::start(h.clone(), bind);
    let invite_sweep = invites::start(h.clone());
    let (tray, actions) = if args.no_tray || !h.config.read().unwrap().boolean("system_tray", true)
    {
        (None, None)
    } else {
        let icon = h.assets.parent().unwrap_or(&h.assets).join("apollo.ico");
        let icon = if icon.is_file() {
            icon
        } else {
            h.assets.join("images/apollo.ico")
        };
        match butterpollo_win_io::tray::Tray::new_options(
            icon,
            ports.web,
            h.config
                .read()
                .unwrap()
                .boolean("hide_tray_controls", false),
        ) {
            Ok((tray, events)) => (Some(tray), Some(events)),
            Err(e) => {
                tracing::warn!(error=%e,"tray unavailable");
                (None, None)
            }
        }
    };
    let media = stream::Media::new(h.clone(), bind)?;
    log_encoder_gpu_check();
    h.probe_codecs();
    let webrtc_service: Arc<dyn WebRtcWebService> =
        Arc::new(WebRtcRuntime::install(&h, Some(media.clone())));
    let mut tasks = tokio::task::JoinSet::new();
    for (port, https, web) in [
        (ports.http, false, false),
        (ports.https, true, false),
        (ports.web, true, true),
    ] {
        let router = if web {
            web::router_with(h.clone(), Some(webrtc_service.clone()))
        } else {
            nvhttp::router_with(h.clone(), https, https.then(native_api::router))
        };
        let acceptor = if web {
            Some(tls::console_acceptor(&h.console)?)
        } else if https {
            Some(tls::acceptor(&h.identity, true)?)
        } else {
            None
        };
        let address = (bind, port).into();
        tasks.spawn(tls::serve(address, router, acceptor));
    }
    tasks.spawn(rtsp_server::serve(
        (bind, ports.rtsp).into(),
        h.clone(),
        media.clone(),
    ));
    // The guest page's own port, which serves the play page too: a port that is taken costs the
    // guests and the play page alone, and says so.
    let guest_listener = {
        let address: std::net::SocketAddr = (bind, ports.guest).into();
        let h = h.clone();
        let acceptor = tls::console_acceptor(&h.console)?;
        let router = web::guest_router_with(h.clone(), Some(webrtc_service.clone()));
        tokio::spawn(async move {
            if let Err(error) = tls::serve(address, router, Some(acceptor)).await {
                let error = format!("{error:#}");
                tracing::error!(%error, %address, "the guest page's listener failed");
                h.warnings.set(
                    host_warnings::GUEST_PORT,
                    format!(
                        "Guests can't open their links: TCP port {} could not be opened ({error}).",
                        address.port()
                    ),
                );
            }
        })
    };
    // None when the setting is off or the port is taken; the console says which.
    let webrtc = butterpollo_webrtc::server::start(h.clone(), bind, Some(media.clone()));
    butterpollo_stream::workstation::services::start(
        &h,
        bind,
        Arc::new(butterpollo_webrtc::workstation::Peers::new(bind)),
    );
    // Start the local MCP bridge when opted in via CLI flags or host config,
    // and track config_version so guard settings apply live without restart.
    let mcp_watcher = {
        use butterpollo_session::config_ext::ConfigExt;
        let read_guard_cfg = |host: &state::Shared, force_control: bool| {
            let mut cfg = host.config.read().unwrap().mcp_guard_config();
            if force_control {
                cfg.enabled = true;
            }
            cfg
        };
        let force_start = args.enable_mcp_bridge || args.mcp_allow_control || args.mcp_allow_dev;
        let force_control = args.mcp_allow_control;
        let allow_dev = args.mcp_allow_dev;
        let endpoint_override = args.mcp_socket.clone();
        let initial_cfg = read_guard_cfg(&h, force_control);
        if (force_start || initial_cfg.enabled)
            && let Err(err) = mcp_bridge::StreamMcpBridge::start_server(
                h.clone(),
                initial_cfg,
                allow_dev,
                endpoint_override.clone(),
            )
        {
            tracing::error!(%err, "host MCP bridge failed to start");
        }
        let host_watch = h.clone();
        let mut last_ver = h.config_version.load(Ordering::Acquire);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                if host_watch.stop.load(Ordering::Acquire) {
                    break;
                }
                let ver = host_watch.config_version.load(Ordering::Acquire);
                if ver == last_ver {
                    continue;
                }
                last_ver = ver;
                let next_cfg = read_guard_cfg(&host_watch, force_control);
                if let Some(bridge) = mcp_bridge::active_bridge(&host_watch) {
                    let _ = bridge.update_config(next_cfg);
                } else if next_cfg.enabled
                    && let Err(err) = mcp_bridge::StreamMcpBridge::start_server(
                        host_watch.clone(),
                        next_cfg,
                        allow_dev,
                        endpoint_override.clone(),
                    )
                {
                    tracing::error!(%err, "host MCP bridge failed to start after config update");
                }
            }
        })
    };
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        web_port = ports.web,
        "Butterpollo Rust host started"
    );
    h.power.log_availability();
    // A block rule, left when Windows' "allow access" prompt was dismissed,
    // overrides the installer's allow rule: say so rather than leave users to
    // open ports by hand. Only a host listening on the network is affected.
    // The console shows it as a host warning; setting it logs it.
    if bind.is_unspecified() {
        let h = h.clone();
        std::thread::spawn(move || {
            let Ok(program) = std::env::current_exe() else {
                return;
            };
            host_warnings::watch_firewall(
                &h.warnings,
                || butterpollo_win_io::firewall::problems(&program),
                || {
                    std::thread::sleep(Duration::from_secs(60));
                    !h.stop.load(Ordering::Acquire)
                },
            );
        });
    }
    // Windows ends the host with the session when it shuts down, before the service hears of
    // it: the session's end runs the shutdown below as the service's stop does. Whether Windows
    // also sends the end-session messages at sign-out to this host, which runs with SYSTEM's
    // token, is unverified; without them a sign-out ends the host as before.
    let session_end = std::sync::Arc::new(session_end::SessionEnd::default());
    let session_end_watch = {
        let session_end = session_end.clone();
        butterpollo_win_io::session_end::SessionEndWatch::start(move |ending| {
            tracing::info!(
                logoff = ending.logoff,
                critical = ending.critical,
                close_app = ending.close_app,
                "Windows is ending the session; the host shuts down and tells its clients"
            );
            if !session_end.ended(session_end::WAIT) {
                tracing::warn!(
                    "the clients had not been told or displays restored when the session's end went on"
                );
            }
        })
    };
    let session_end_watch = session_end_watch
        .inspect_err(|error| {
            tracing::warn!(%error, "the end of the Windows session cannot be heard; clients learn of it by their timeout")
        })
        .ok();
    let mut session_ended = false;
    let stop_source: Option<&'static str>;
    let outcome: Result<()> = tokio::select! {
        signal=tokio::signal::ctrl_c()=>{
            match signal {
                Ok(()) => {
                    tracing::info!("Ctrl+C received; host shutting down");
                    stop_source = Some("ctrl_c");
                    Ok(())
                }
                Err(error) => {
                    tracing::error!(error = %format!("{error:#}"), "Ctrl+C listener failed; host shutting down");
                    stop_source = Some("ctrl_c_error");
                    Err(error.into())
                }
            }
        },
        _=session_end.requested()=>{
            session_ended = true;
            stop_source = Some("windows_session_end");
            Ok(())
        },
        task=tasks.join_next()=>{
            stop_source = Some("listener_failed");
            let error = match task {
                Some(Ok(Err(error))) => error.context("host listener failed"),
                Some(Err(error)) => error.into(),
                _ => anyhow::anyhow!("host listener stopped unexpectedly"),
            };
            tracing::error!(error = %format!("{error:#}"), "host listener stopped; shutting down");
            Err(error)
        },
        _=runtime::maintain(h.clone(), stop_signal, actions, ports.web)=>{
            stop_source = h.stop_reason().or(Some("maintenance_stopped"));
            Ok(())
        }
    };
    // The service ends the host 20 s after it asked it to stop (`shutdown_host`). Every wait
    // below takes at most what is left of SHUTDOWN_WAITS, so the host finishes on its own.
    let shutdown_deadline = Instant::now() + SHUTDOWN_WAITS;
    let left = |cap: Duration| cap.min(shutdown_deadline.saturating_duration_since(Instant::now()));
    // A launch still running its preparation commands stops too, at once: the undo commands of
    // those that finished run while the host shuts down, and it starts no game.
    h.stop_launch_for_shutdown();
    // A game moved to another device whose new stream came since the last tick stays with that
    // device: the move is settled while the stream still counts as arrived (telling
    // the clients below stops their sessions). A launch that holds
    // the lock settles its own.
    if let Ok(_transition) = h.launch_transition.try_lock() {
        h.settle_move();
    }
    // Clients hear the host stop before its sockets close: the control worker sends the USB
    // detaches and the 0x0109 termination through the path a normal stop uses, within what is
    // left of a second. What it could not tell then ends with the process, as before.
    match media.clients_told_of_shutdown(left(session_end::CLIENTS_WAIT)) {
        Some((clients, elapsed_ms)) => {
            tracing::info!(clients, elapsed_ms, "shutdown: clients told")
        }
        None => tracing::warn!(
            "shutdown: the control worker had not told the clients when its wait ran out"
        ),
    }
    // Forwarded USB devices end with the host too, including any a session without a control
    // peer still held; the clients told above detach theirs already.
    h.usb.disable();
    h.stop.store(true, Ordering::Release);
    game_settings::wake_shutdown();
    h.invites.wake_shutdown();
    // UPnP mappings and IPv6 pinholes come down while the rest shuts down.
    if let Some(port_forward) = &port_forward {
        port_forward.stop();
    }
    // Nothing waits on a monitor's wake on the way out; the next start puts back what is left.
    mcp_watcher.abort();
    if let Some(bridge) = mcp_bridge::remove_bridge(&h) {
        let _ = within(
            left(Duration::from_secs(2)),
            "mcp bridge shutdown",
            move || {
                bridge.shutdown();
            },
        )
        .await;
    }
    if let Some(work) = h.work_runtime.get() {
        work.interrupt();
    }
    butterpollo_win_display::display_arrangement::close_wake_watch();
    let canceled = h.sessions.lock().unwrap().request_stop(None);
    drop(canceled);
    // The Radeon settings and game file keys the sessions changed go back from now on, on
    // their own threads, while the streams and the game close: neither needs the game gone
    // (End session puts them back under a running game too).
    h.radeon.release_all();
    let files = h.clone();
    if let Err(error) = std::thread::Builder::new()
        .name("game file restore at shutdown".into())
        .spawn(move || files.game_files.release_all(&files.directory))
    {
        tracing::error!(%error, "the game file restore could not start early; it runs below");
    }
    // Wait for session threads to drop capture, encoder and display leases, then release
    // retained stream and remote-monitor displays before letting WM_ENDSESSION proceed,
    // so shutting down Windows mid-stream restores physical monitors and unplugs virtual
    // displays before Explorer and DWM tear down.
    let session_wait = if session_ended {
        left(session_end::SESSION_WAIT)
    } else {
        left(Duration::from_secs(5))
    };
    let deadline = Instant::now() + session_wait;
    while !h.sessions.lock().unwrap().idle() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    if h.has_displays_to_release() {
        let display_wait = if session_ended {
            left(session_end::DISPLAY_WAIT)
        } else {
            left(Duration::from_secs(5))
        };
        let releasing = h.clone();
        if !within(display_wait, "display restore at shutdown", move || {
            releasing.release_displays_for_shutdown();
        })
        .await
        {
            tracing::warn!(
                "the displays had not finished restoring when the host's shutdown wait ran out"
            );
        }
    }
    // Clients have been told and active displays released (or their bounded wait ran out),
    // so the session's end, if it waits, may go on.
    session_end.ready();
    drop(webrtc);
    guest_listener.abort();
    tasks.abort_all();
    // Bounded drain: a listener task that ignores its abort must not hold
    // the shutdown past the service's 20 s kill window. What is left is
    // aborted again when the set drops.
    let drain_deadline = Instant::now() + left(Duration::from_secs(2));
    loop {
        let remaining_time = drain_deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(remaining_time, tasks.join_next()).await {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => {
                tracing::warn!(
                    remaining = tasks.len(),
                    "host listener tasks had not ended within the shutdown wait"
                );
                break;
            }
        }
    }
    // Tunnelled devices are told the host stops; their streams ended above.
    invite_sweep.abort();
    if let Some(internet_play) = internet_play {
        internet_play.stop();
    }
    // Closing the game waits for it and runs its undo commands: for what is left of the
    // shutdown's time, after which the host goes on and the rest ends with it.
    let stopping = h.clone();
    let stop_deadline = shutdown_deadline - SHUTDOWN_MARGIN;
    if !within(
        left(Duration::from_secs(8)),
        "application stop at shutdown",
        move || {
            stopping.nucleus.end_all();
            stopping.stop_app(state::AppStop::Shutdown {
                deadline: stop_deadline,
            })
        },
    )
    .await
    {
        tracing::warn!("the application had not closed when the host's shutdown time ran out");
    }
    let resetting = h.clone();
    within(
        left(Duration::from_secs(5)),
        "session reset at shutdown",
        move || resetting.session_shutdown(),
    )
    .await;
    // Wait for any USB/IP detach relays woken by `h.usb.disable()` (or started right
    // before HTTP listeners aborted) to unplug from `usbip-win2` before the Tokio
    // runtime drops.
    h.usb.disable();
    if !h.usb.wait_drained(left(Duration::from_secs(6))).await {
        tracing::warn!(
            "USB forwarding devices had not finished detaching when the host's shutdown wait ran out"
        );
    }
    // Whatever a session changed goes back before the host exits; the restore thread has had the
    // work since the start of the shutdown. The wait is blocking, so it leaves the async executor.
    // It is shorter than the worker's 150 s limit on one driver call: a restore still stuck
    // then stays journaled, is logged, and the next host start puts it back.
    let radeon = h.clone();
    let wait = left(Duration::from_secs(30));
    if let Err(error) = tokio::task::spawn_blocking(move || radeon.radeon.shutdown(wait)).await {
        tracing::error!(%error, "waiting for the Radeon restore at shutdown failed; the next host start restores what is left");
    }
    // Every game file key goes back too, on its own thread; one it cannot reach in time stays
    // journaled for the next start.
    let files = h.clone();
    let wait = left(Duration::from_secs(10));
    if let Err(error) =
        tokio::task::spawn_blocking(move || files.game_files.shutdown(&files.directory, wait)).await
    {
        tracing::error!(%error, "waiting for the game file restore at shutdown failed; the next host start restores what is left");
    }
    remote_display::disconnect(&h, None);
    drop(discovery);
    if let Some(port_forward) = port_forward {
        port_forward.finish(left(Duration::from_secs(10))).await;
    }
    if let Some(tray) = tray {
        // The tray's own drop joins its worker without a bound; run it on
        // a thread and wait only within the shutdown budget, as the other
        // shutdown steps do. A tray worker still running then ends with
        // the host process.
        if !within(
            left(Duration::from_secs(2)),
            "tray at shutdown",
            move || drop(tray),
        )
        .await
        {
            tracing::warn!("the tray had not ended when the host's shutdown wait ran out");
        }
    }
    drop(session_end_watch);
    let reason = stop_source.or_else(|| h.stop_reason()).unwrap_or("unknown");
    if let Some(code) = session_end::exit_code(supervised, session_ended) {
        tracing::info!(reason, exit_code = code, "host exiting");
        return Ok(ExitAction::Exit(code as i32));
    }
    if h.restart.load(Ordering::Acquire) {
        let exit_code = if supervised {
            butterpollo_win_io::service::RESTART_EXIT_CODE
        } else {
            0
        };
        tracing::info!(reason, exit_code, supervised, "host exiting for restart");
        if supervised {
            return Ok(ExitAction::Exit(exit_code as i32));
        } else {
            use butterpollo_win_io::os::process::CommandExt;
            std::process::Command::new(std::env::current_exe()?)
                .args(std::env::args_os().skip(1))
                .creation_flags(0x08000000)
                .spawn()?;
            outcome?;
            return Ok(ExitAction::Return);
        }
    }
    outcome?;
    tracing::info!(reason, exit_code = 0u32, "host exiting");
    Ok(ExitAction::Return)
}
/// What the host's own waits at a service stop take together, at most: under the 20 s after
/// which the service ends it, with room for the steps that do not wait.
const SHUTDOWN_WAITS: Duration = Duration::from_secs(17);
/// Kept free at the end of the shutdown deadline for the audio route to go
/// back and the rest of the stop to finish.
const SHUTDOWN_MARGIN: Duration = Duration::from_secs(1);
/// Runs `work` on a thread of its own and waits for it, at most `wait`. A thread still running
/// then ends with the host, and does not hold up the runtime's shutdown as a blocking task
/// would. True when it finished.
async fn within(wait: Duration, name: &str, work: impl FnOnce() + Send + 'static) -> bool {
    let (done, finished) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            work();
            let _ = done.send(());
        });
    if let Err(error) = spawned {
        tracing::error!(%error, name, "a shutdown step could not start");
        return false;
    }
    tokio::task::spawn_blocking(move || finished.recv_timeout(wait).is_ok())
        .await
        .unwrap_or(false)
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;

    #[tokio::test]
    async fn a_shutdown_step_is_waited_for_only_while_the_shutdown_has_time_left() {
        // The service ends the host 20 s after it asked it to stop.
        assert!(SHUTDOWN_WAITS < Duration::from_secs(20));
        let started = Instant::now();
        // A game that ignores the close request: the host goes on without it.
        let slow = within(Duration::from_millis(200), "slow step", || {
            std::thread::sleep(Duration::from_secs(3))
        })
        .await;
        assert!(!slow);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(within(Duration::from_secs(5), "quick step", || {}).await);
    }

    #[test]
    fn the_restart_limit_marker_is_read_then_deleted_so_it_surfaces_once() {
        let dir = std::env::temp_dir().join(format!(
            "butterpollo-restart-limit-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(
            read_restart_limit_marker(&dir).is_none(),
            "no marker, nothing to surface"
        );
        let marker = dir.join(SERVICE_RESTART_LIMIT_MARKER);
        std::fs::write(&marker, "{\"failures\":5,\"cause\":\"host exit\"}\n").unwrap();
        let (path, body) = read_restart_limit_marker(&dir).expect("the marker is there");
        assert_eq!(path, marker);
        assert!(body.contains("\"failures\":5"), "{body}");
        assert!(marker.exists(), "still on disk until surfaced and deleted");
        delete_restart_limit_marker(&marker);
        assert!(!marker.exists());
        assert!(read_restart_limit_marker(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn panic_line_is_written_and_flushed_to_rotating_log() {
        let dir = std::env::temp_dir().join(format!(
            "butterpollo-panic-log-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("butterpollo.log");
        let file = butterpollo_session::logfile::RotatingFile::open_default(&path).unwrap();
        let shared = SharedLogFile::new(file);
        let stamp = utc_timestamp(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1));
        assert_eq!(stamp, "1970-01-01T00:00:01.000000Z");
        let line = format_panic_line(&stamp, "session", Some("src/foo.rs:42:5"), "boom");
        assert!(write_panic_line(&shared, &line));
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(
            on_disk.contains("ERROR butterpollo: host panicked"),
            "{on_disk}"
        );
        assert!(on_disk.contains("thread=\"session\""), "{on_disk}");
        assert!(
            on_disk.contains("location=\"src/foo.rs:42:5\""),
            "{on_disk}"
        );
        assert!(on_disk.contains("message=\"boom\""), "{on_disk}");
        drop(shared);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_end_waits_for_sessions_and_display_release_before_unblocking_windows() {
        let server = include_str!("server.rs").replace("\r\n", "\n");
        let shutdown = &server
            [server.find("close_wake_watch();").unwrap()..server.find("drop(webrtc);").unwrap()];
        let sessions_idle = shutdown
            .find("while !h.sessions.lock().unwrap().idle()")
            .expect("shutdown must wait for active sessions to become idle");
        let display_release = shutdown
            .find("releasing.release_displays_for_shutdown()")
            .expect("shutdown must release retained and remote displays");
        let unblock_windows = shutdown
            .find("session_end.ready()")
            .expect("shutdown must release the WM_ENDSESSION wait");
        assert!(
            sessions_idle < display_release && display_release < unblock_windows,
            "WM_ENDSESSION must wait until sessions stop and displays release"
        );
    }

    #[test]
    fn host_request_stop_records_first_reason_and_restart_flag() {
        let fixture = butterpollo_stream::state::test_support::Fixture::new();
        let host = &fixture.host;
        assert_eq!(host.stop_reason(), None);
        host.request_stop("tray_restart", true);
        host.note_stop_reason("service_stop");
        assert_eq!(host.stop_reason(), Some("tray_restart"));
        assert!(host.stop.load(Ordering::Acquire));
        assert!(host.restart.load(Ordering::Acquire));
    }

    #[test]
    fn startup_writer_buffers_early_events_and_flushes_them_before_live_writes() {
        use std::io::Write;
        use tracing_subscriber::fmt::MakeWriter;

        let dir = std::env::temp_dir().join(format!(
            "butterpollo-startup-writer-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("butterpollo.log");

        let startup = StartupWriter::new();
        {
            let mut w = startup.make_writer();
            w.write_all(b"early startup line\n").unwrap();
            w.flush().unwrap();
        }

        let file = butterpollo_session::logfile::RotatingFile::open_default(&path).unwrap();
        let shared = SharedLogFile::new(file);
        let (writer, guard) = tracing_appender::non_blocking::NonBlockingBuilder::default()
            .buffered_lines_limit(1024)
            .lossy(false)
            .finish(shared.clone());
        startup.attach(&shared, writer);
        {
            let mut w = startup.make_writer();
            w.write_all(b"live line\n").unwrap();
            w.flush().unwrap();
        }
        drop(guard);
        drop(shared);

        let contents = std::fs::read_to_string(&path).unwrap();
        let early = contents.find("early startup line").expect(&contents);
        let live = contents.find("live line").expect(&contents);
        assert!(
            early < live,
            "early line must precede live line: {contents}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
