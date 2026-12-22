//! Installed host ownership of the limited console owner and child worker.
//!
//! The service already runs the host as SYSTEM in the console session. Only
//! that host can mint a launch target. Helpers receive neither a user token
//! nor a caller-supplied path, account, session or command on the command line.

use super::{ConnectionStatus, Inventory, identity, inventory, logon_snapshot};
use crate::{
    ipc::{Pipe, WorkstationMedia},
    process,
};
use anyhow::{Context, Result, ensure};
use butterpollo_config::config::Config;
use butterpollo_media_policy::{rtsp::Negotiated, workstation::app_video::AppVideo};
use butterpollo_session::workstation::{
    child::ChildSessions,
    presentation::bridge::Port,
    provider::ProviderError,
    supervisor::{
        AccountKey, Channel, Command, LaunchRequest, Launcher, MAX_APPLICATIONS, Provision,
        RefusalReason, Reply, Request, SupervisedDesktop, VideoLauncher, WorkerStamp,
    },
};
use std::time::{Duration, Instant};

mod confirmation;
mod helper;
mod microphone;
pub mod service;
pub mod setup;
pub mod share;
pub use helper::{PlaybackSource, WindowFactory, run_helper};
use service::{Setup, WorkerLink};

pub(crate) use butterpollo_session::workstation::supervisor::valid_pipe_id;

// A session number alone is reusable. Keep the WTS logon timestamp and
// authentication LUID in addition to the SID. None of these are serializable.
#[derive(Clone, PartialEq, Eq)]
struct Login {
    session: u32,
    time: i64,
    sid: String,
    luid: u64,
}

impl Login {
    fn check_principal(&self, session: u32, principal: (String, u64)) -> Result<()> {
        ensure!(
            session == self.session && principal.0 == self.sid && principal.1 == self.luid,
            "workstation logon changed"
        );
        Ok(())
    }

    fn sample(session: u32) -> Result<Self> {
        ensure!(
            !matches!(session, 0 | u32::MAX),
            "invalid workstation session"
        );
        let (time, state) = logon_snapshot(session).context("workstation user missing")?;
        ensure!(
            state == ConnectionStatus::Active,
            "workstation session inactive"
        );
        let (sid, luid) = identity::session_principal(session)?;
        ensure!(
            logon_snapshot(session) == Some((time, state)),
            "workstation sign-in changed"
        );
        Ok(Self {
            session,
            time,
            sid,
            luid,
        })
    }
}

/// A capability private to the supervisor. There is deliberately no constructor
/// from a caller-selected session number, SID or elevation flag.
#[derive(Clone)]
pub(crate) struct LaunchTarget {
    console: Login,
    worker: Option<Login>,
    readback: confirmation::Readback,
}

impl LaunchTarget {
    fn owner() -> Result<Self> {
        ensure!(
            process::is_system(),
            "the installed workstation host is required"
        );
        let snapshot = inventory()?;
        snapshot.check_child_parent()?;
        let console = Login::sample(snapshot.current_session_id)?;
        let target = Self {
            console,
            worker: None,
            readback: Default::default(),
        };
        target.recheck()?;
        Ok(target)
    }

    fn child(&self, pair: ChildSessions, started: u64) -> Result<Self> {
        ensure!(
            !self.is_worker() && pair.parent == self.session(),
            "unexpected workstation parent"
        );
        self.check_pair(pair)?;
        let worker = Login::sample(pair.child)?;
        validate_logins(&self.console, &worker, started, process::now())?;
        let target = Self {
            console: self.console.clone(),
            worker: Some(worker),
            readback: Default::default(),
        };
        target.recheck()?;
        Ok(target)
    }

    fn check_pair(&self, pair: ChildSessions) -> Result<()> {
        ensure!(process::is_system(), "workstation host identity lost");
        verify_pair(&inventory()?, pair)?;
        ensure!(
            self.console.session == pair.parent && Login::sample(pair.parent)? == self.console,
            "workstation console logon changed"
        );
        if let Some(worker) = &self.worker {
            ensure!(
                worker.session == pair.child && Login::sample(pair.child)? == *worker,
                "workstation child logon changed"
            );
        }
        Ok(())
    }

    /// Always verify the current Windows session pair, active protocols,
    /// accounts and authentication LUIDs. Only the duplicate WTS logon-time
    /// queries are shared with this worker's independent, sticky monitor.
    fn observe_pair(&self, pair: ChildSessions) -> Result<Inventory> {
        let worker = self.worker.as_ref().context("missing worker logon")?;
        ensure!(process::is_system(), "workstation host identity lost");
        let snapshot = inventory()?;
        verify_pair(&snapshot, pair)?;
        self.console
            .check_principal(pair.parent, identity::session_principal(pair.parent)?)?;
        worker.check_principal(pair.child, identity::session_principal(pair.child)?)?;
        if !self.readback.recent(Instant::now())? {
            ensure!(
                Login::sample(pair.parent)? == self.console
                    && Login::sample(pair.child)? == *worker,
                "workstation session pair changed"
            );
            // A concurrent monitor failure always wins, including during startup.
            self.readback.recent(Instant::now())?;
        }
        Ok(snapshot)
    }

    pub(crate) fn recheck(&self) -> Result<()> {
        if let Some(worker) = &self.worker {
            return self.check_pair(ChildSessions {
                parent: self.console.session,
                child: worker.session,
            });
        }
        ensure!(process::is_system(), "workstation host identity lost");
        let snapshot = inventory()?;
        snapshot.check_child_parent()?;
        ensure!(
            Login::sample(snapshot.current_session_id)? == self.console,
            "workstation console logon changed before launch"
        );
        Ok(())
    }

    fn login(&self) -> &Login {
        self.worker.as_ref().unwrap_or(&self.console)
    }
    pub(crate) fn session(&self) -> u32 {
        self.login().session
    }
    pub(crate) fn is_worker(&self) -> bool {
        self.worker.is_some()
    }
    pub(crate) fn account_sid(&self) -> &str {
        &self.login().sid
    }
    pub(crate) fn logon_luid(&self) -> u64 {
        self.login().luid
    }
}

fn validate_logins(console: &Login, worker: &Login, started: u64, now: u64) -> Result<()> {
    ensure!(
        console.session != worker.session
            && !console.sid.is_empty()
            && console.sid == worker.sid
            && console.luid != 0
            && worker.luid != 0
            && console.luid != worker.luid
            && started != 0
            && u64::try_from(console.time).is_ok_and(|t| t != 0 && t <= started)
            && u64::try_from(worker.time).is_ok_and(|t| t > started && t <= now),
        "worker does not belong to this workstation sign-in"
    );
    Ok(())
}

fn verify_pair(snapshot: &Inventory, pair: ChildSessions) -> Result<()> {
    identity::validate_console_pair(
        snapshot,
        pair.parent,
        pair.child,
        snapshot.current_session_id,
    )?;
    ensure!(
        snapshot.sessions.len() == 2
            && snapshot
                .sessions
                .iter()
                .all(|s| s.belongs_to_console_account == Some(true)),
        "workstation session pair unavailable"
    );
    Ok(())
}

type ProviderResult<T> = Result<T, ProviderError>;

/// An executable pinned by trusted local policy. No caller-supplied path,
/// command, environment or remote configuration enters the helper channel.
#[derive(Clone)]
pub struct ApprovedApplication {
    console: Login,
    id: u64,
    image: identity::ApprovedExecutable,
    video: AppVideo,
}

impl ApprovedApplication {
    pub fn new(
        id: u64,
        image: identity::ApprovedExecutable,
        negotiated: &Negotiated,
        config: &Config,
    ) -> Result<Self> {
        ensure!(id != 0, "invalid workstation application");
        Ok(Self {
            console: LaunchTarget::owner()?.console,
            id,
            image,
            video: AppVideo::project(negotiated, config)?,
        })
    }
}

/// The installed host's private desktop provider. No process runs until connect, and
/// only locally provisioned Windows services can supply the private side channel. The
/// full local catalog is validated before a desktop opens; the worker must independently
/// reopen and verify each image before startup succeeds.
pub fn provisioned_desktop(
    sign_in: super::desktop::SignIn,
    apps: Vec<ApprovedApplication>,
    link: WorkerLink,
    playback: bool,
    microphone: bool,
) -> Result<SupervisedDesktop<impl VideoLauncher<Media = WorkstationMedia, Handle: Send> + Send>> {
    ensure!(
        (link.2.is_some() || !apps.is_empty())
            && apps.len() <= MAX_APPLICATIONS
            && apps.iter().enumerate().all(|(i, a)| apps[..i]
                .iter()
                .all(|b| a.id != b.id && !a.image.same_file(&b.image)))
    );
    ensure!((!playback && !microphone) || matches!(sign_in, super::desktop::SignIn::Automatic));
    Ok(SupervisedDesktop::new(
        Installed(apps, link, playback, microphone),
        matches!(sign_in, super::desktop::SignIn::LocalWindowsPrompt),
    ))
}

struct Installed(Vec<ApprovedApplication>, WorkerLink, bool, bool);

struct Helper {
    // Drop confirmation authority before releasing the process job.
    confirmation: Option<confirmation::Console>,
    target: LaunchTarget,
    process: process::Process,
    pipe: Pipe,
    created: u64,
    opened: Option<u64>,
    may_have_apps: bool,
    link: WorkerLink,
    channels: Option<(WorkstationMedia, WorkstationMedia, WorkstationMedia)>,
    display: Option<(WorkstationMedia, WorkstationMedia)>,
    microphone: Option<WorkstationMedia>,
    // Dropped after the process job, including on an aborted launch.
    companion: Option<super::webauthn::Staged>,
}

const POLL: Duration = Duration::from_millis(10);

// A single frame can need many independent confirmation exchanges.
// A normal Windows wait can round each short poll up to a scheduler tick.
// Reuse a thread-local timer without changing system timer resolution.
pub(super) fn wait_for_pipe(delay: Duration) {
    thread_local! {static TIMER:Option<crate::os_helpers::Timer>=crate::os_helpers::Timer::new().ok();}
    TIMER.with(|timer| match timer {
        Some(timer) => timer.until(std::time::Instant::now() + delay),
        None => std::thread::sleep(delay),
    });
}

impl Helper {
    fn launch(
        target: LaunchTarget,
        link: WorkerLink,
        playback: bool,
        microphone_enabled: bool,
    ) -> Result<Self> {
        let (pipe, id) = Pipe::workstation_server()?;
        let confirmation = target
            .is_worker()
            .then(|| Pipe::workstation_confirmation_server(&id))
            .transpose()?;
        let process = process::Process::spawn_workstation_helper(&target, &id)?;
        let created = process::creation_time(process.pid);
        let mut helper = Self {
            confirmation: None,
            target,
            process,
            pipe,
            created,
            opened: None,
            may_have_apps: false,
            link,
            channels: None,
            display: None,
            microphone: None,
            companion: None,
        };
        helper.alive()?;
        let start = Instant::now();
        while !helper.pipe.connected(helper.process.pid)? {
            ensure!(
                start.elapsed() < Duration::from_secs(12) && helper.process.exit_code()?.is_none(),
                "workstation helper did not connect"
            );
            std::thread::sleep(POLL);
        }
        helper.target.recheck()?;
        helper.alive()?;
        if let Some(server) = confirmation {
            helper.confirmation = Some(confirmation::Console::start(server, &helper)?);
        }
        let pipes = if helper.target.is_worker() {
            let (rpc, id) = WorkstationMedia::server()?;
            let (fence, stop) = WorkstationMedia::server()?;
            let (playback, playback_id) = WorkstationMedia::server()?;
            helper.channels = Some((rpc, fence, playback));
            Some((id, stop, playback_id))
        } else {
            None
        };
        let display = if !helper.target.is_worker() {
            let (pipe, id) = WorkstationMedia::server()?;
            let (keys, channel) = WorkstationMedia::server()?;
            helper.display = Some((pipe, keys));
            let dll = helper.companion.insert(super::webauthn::Staged::create()?);
            Some((id, channel, dll.id.to_le_bytes()))
        } else {
            None
        };
        let microphone = if !helper.target.is_worker() && microphone_enabled {
            let (pipe, id) = WorkstationMedia::server()?;
            helper.microphone = Some(pipe);
            Some(id)
        } else {
            None
        };
        helper.pipe.send(&Setup {
            video: helper.link.2.clone(),
            playback,
            microphone_enabled,
            pipes,
            display,
            microphone,
        })?;
        Ok(helper)
    }

    fn alive(&self) -> Result<()> {
        ensure!(
            self.created != 0
                && self.process.exit_code()?.is_none()
                && !self.process.elevated()?
                && process::process_session(self.process.pid)? == self.target.session()
                && process::creation_time(self.process.pid) == self.created,
            "workstation helper changed"
        );
        Ok(())
    }

    fn stamp(&self) -> WorkerStamp {
        WorkerStamp {
            pid: self.process.pid,
            created: self.created,
            logon: self.target.logon_luid(),
        }
    }

    fn request(&mut self, request: Request) -> Result<Reply> {
        self.alive()?;
        let command = request.command();
        if !matches!(command, Command::Stop {}) {
            ensure!(
                self.confirmation
                    .as_ref()
                    .is_none_or(confirmation::Console::running),
                "workstation worker confirmation lost"
            );
        }
        let timeout = match command {
            Command::Enter { .. } => {
                ensure!(self.confirmation.is_some(), "unverified workstation worker");
                self.target.recheck()?;
                // Up to 15 seconds for the initial desktop, followed by
                // the worker's independent endpoint and privacy checks.
                Duration::from_secs(25)
            }
            Command::Open { prompt, .. } => {
                self.target.recheck()?;
                self.opened = Some(process::now());
                // Includes the retained STA's own deadline and IPC overhead.
                Duration::from_secs(if prompt { 140 } else { 45 })
            }
            Command::ApplicationLaunch {
                request: LaunchRequest::Start { .. },
            } => {
                ensure!(self.target.is_worker(), "workstation worker required");
                self.target.recheck()?;
                if !self.may_have_apps {
                    // Set this before sending Start. A lost acknowledgement
                    // can still mean an app is running in this job.
                    self.process.preserve_workstation_applications()?;
                    self.may_have_apps = true;
                }
                self.alive()?;
                Duration::from_secs(10)
            }
            Command::End {} => Duration::from_secs(55),
            _ => Duration::from_secs(10),
        };
        let start = Instant::now();
        let generation = request.generation();
        self.pipe.send(&request)?;
        while start.elapsed() < timeout {
            // The very last response can be buffered after a clean exit.
            if let Some(reply) = self.pipe.receive::<Reply>()? {
                if reply.is_refused() {
                    self.display = None;
                    self.microphone = None;
                    self.channels = None;
                    return Ok(reply);
                }
                if matches!(command, Command::Open { .. })
                    && let Some(display) = self.display.take()
                {
                    let microphone = self.microphone.take();
                    self.link
                        .display_owner(self, generation, display, microphone)?;
                }
                if matches!(command, Command::Enter { .. })
                    && let Some((rpc, fence, playback)) = self.channels.take()
                {
                    self.link.connect(self, generation, rpc, fence, playback)?;
                }
                if matches!(command, Command::ProvisionApplication { .. }) && !self.may_have_apps {
                    self.process.preserve_workstation_applications()?;
                    self.may_have_apps = true;
                }
                return Ok(reply);
            }
            wait_for_pipe(Duration::from_micros(500));
        }
        anyhow::bail!("workstation helper response timed out")
    }
}

// Never propagate Windows identity details, pipe identifiers or arbitrary
// deserialization diagnostics into a broker response.
fn private<T>(result: Result<T>) -> ProviderResult<T> {
    result.map_err(|_| ProviderError::Unavailable)
}

fn private_stage<T>(stage: &'static str, started: Instant, result: Result<T>) -> ProviderResult<T> {
    result.map_err(|_| {
        tracing::warn!(
            stage,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "Workstation supervisor step failed"
        );
        ProviderError::Unavailable
    })
}

fn command_stage(command: &Command) -> &'static str {
    match command {
        Command::Open { .. } => "open_err",
        Command::Enter { .. } => "enter_err",
        Command::Pin { .. } => "pin_cmd_err",
        Command::ProvisionApplication { .. } => "provision_cmd_err",
        Command::WithdrawApplication { .. } => "withdraw_cmd_err",
        Command::ApplicationLaunch { .. } => "app_launch_err",
        Command::SelectVideo { .. } => "select_video_err",
        Command::BindVideo { .. } => "bind_video_err",
        Command::Check {} => "check_err",
        Command::Stop {} => "stop_err",
        Command::End {} => "end_err",
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        self.link.forget(self.process.pid)
    }
}
impl Channel for Helper {
    fn exchange(&mut self, request: Request) -> ProviderResult<Reply> {
        let stage = command_stage(&request.command());
        let started = Instant::now();
        let reply = private_stage(stage, started, self.request(request))?;
        if reply.is_refused() {
            tracing::warn!(
                stage,
                role = if self.target.is_worker() {
                    "worker"
                } else {
                    "owner"
                },
                reason = reply
                    .refusal_reason()
                    .map(RefusalReason::code)
                    .unwrap_or("unspecified"),
                elapsed_ms = started.elapsed().as_millis() as u64,
                "Workstation helper refused command"
            );
        }
        Ok(reply)
    }

    fn reap(&mut self) -> ProviderResult<()> {
        let started = Instant::now();
        match self.process.wait(Duration::from_secs(3)) {
            Ok(0) => Ok(()),
            Ok(_) if self.target.is_worker() => Ok(()),
            Err(_) if self.target.is_worker() && !self.may_have_apps => {
                private_stage("reap_stop_err", started, self.process.stop())
            }
            _ => {
                tracing::warn!(
                    stage = "reap_err",
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "Workstation supervisor step failed"
                );
                Err(ProviderError::Unavailable)
            }
        }
    }
}

impl Port for WorkstationMedia {
    fn wait_for_retry(&self, delay: Duration) {
        wait_for_pipe(delay);
    }

    fn try_send(&mut self, data: &[u8]) -> ProviderResult<bool> {
        private(WorkstationMedia::try_send(self, data))
    }
    fn try_receive(&mut self) -> ProviderResult<Option<Vec<u8>>> {
        private(WorkstationMedia::try_receive(self))
    }
}

impl VideoLauncher for Installed {
    type Media = WorkstationMedia;
    fn prepare_media(&self, worker: &Helper) -> ProviderResult<(WorkstationMedia, String)> {
        let started = Instant::now();
        if !worker.target.is_worker() {
            return Err(ProviderError::Unavailable);
        }
        private_stage("prepare_alive_err", started, worker.alive())?;
        private_stage("prepare_recheck_err", started, worker.target.recheck())?;
        private_stage("prepare_pipe_err", started, WorkstationMedia::server())
    }

    fn verify_media(&self, worker: &Helper, media: &WorkstationMedia) -> ProviderResult<()> {
        let started = Instant::now();
        // The helper has already opened its end before acknowledging BindVideo.
        // Match the OS client PID with the still-live, job-pinned worker.
        private_stage("verify_media_alive_err", started, worker.alive())?;
        if !worker.target.is_worker()
            || !private_stage(
                "verify_media_connected_err",
                started,
                media.connected(worker.process.pid),
            )?
        {
            return Err(ProviderError::Unavailable);
        }
        private_stage("verify_media_recheck_err", started, worker.target.recheck())?;
        private_stage("verify_media_alive2_err", started, worker.alive())
    }
}

impl Launcher for Installed {
    type Handle = Helper;
    fn owner(&mut self) -> ProviderResult<(Helper, u32)> {
        let started = Instant::now();
        let target = private_stage("owner_target_err", started, LaunchTarget::owner())?;
        if self.0.iter().any(|app| app.console != target.console) {
            return Err(ProviderError::Unavailable);
        }
        let owner = private_stage(
            "owner_launch_err",
            started,
            Helper::launch(target, self.1.clone(), self.2, self.3),
        )?;
        let parent = owner.target.session();
        Ok((owner, parent))
    }

    fn worker(
        &mut self,
        owner: &Helper,
        pair: ChildSessions,
    ) -> ProviderResult<(Helper, WorkerStamp)> {
        let started = Instant::now();
        private_stage("worker_owner_alive_err", started, owner.alive())?;
        let target = private_stage(
            "worker_target_err",
            started,
            owner
                .target
                .child(pair, owner.opened.ok_or(ProviderError::Unavailable)?),
        )?;
        let worker = private_stage(
            "worker_launch_err",
            started,
            Helper::launch(target, self.1.clone(), self.2, self.3),
        )?;
        let stamp = worker.stamp();
        self.verify(owner, &worker, pair, stamp)?;
        Ok((worker, stamp))
    }

    fn verify(
        &self,
        owner: &Helper,
        worker: &Helper,
        pair: ChildSessions,
        stamp: WorkerStamp,
    ) -> ProviderResult<AccountKey> {
        let started = Instant::now();
        if owner.target.is_worker()
            || !worker.target.is_worker()
            || worker.target.console != owner.target.console
            || stamp != worker.stamp()
        {
            return Err(ProviderError::Unavailable);
        }
        let monitor = worker
            .confirmation
            .as_ref()
            .ok_or(ProviderError::Unavailable)?;
        if !monitor.running() {
            return Err(ProviderError::Unavailable);
        }
        private_stage("verify_pair_err", started, worker.target.observe_pair(pair))?;
        private_stage("verify_owner_alive_err", started, owner.alive())?;
        private_stage("verify_worker_alive_err", started, worker.alive())?;
        if !monitor.running() {
            return Err(ProviderError::Unavailable);
        }
        AccountKey::from_verified_pair(owner.target.account_sid(), worker.target.account_sid())
    }

    fn application_ids(&self) -> Vec<u64> {
        self.0.iter().map(|app| app.id).collect()
    }

    fn provision(&self, worker: &Helper, id: u64) -> ProviderResult<Provision> {
        let started = Instant::now();
        let app = self
            .0
            .iter()
            .find(|app| app.id == id)
            .ok_or(ProviderError::Unavailable)?;
        if !worker.target.is_worker() || worker.target.console != app.console {
            return Err(ProviderError::Unavailable);
        }
        private_stage("provision_recheck_err", started, worker.target.recheck())?;
        private_stage("provision_alive_err", started, worker.alive())?;
        let (handle, fingerprint) = private_stage(
            "provision_image_err",
            started,
            worker.process.provision_workstation_image(&app.image),
        )?;
        private_stage("provision_recheck2_err", started, worker.target.recheck())?;
        private_stage("provision_alive2_err", started, worker.alive())?;
        Provision::new(id, handle, fingerprint, app.video.clone())
    }

    /// The installed policy owns the source images, never a worker handle, so it
    /// keeps them: each new worker independently checks and receives a fresh handle.
    fn finish_applications(&mut self) {}
    fn forget_application(&mut self, id: u64) {
        self.0.retain(|app| app.id != id);
    }

    fn verify_closed(&self, owner: &Helper) -> ProviderResult<()> {
        let started = Instant::now();
        // The limited owner may already see an empty slot while SYSTEM
        // still sees the signed-out child's WTSDown row. Never issue a
        // second logoff or weaken the independent parent check.
        private_stage(
            "verify_closed_err",
            started,
            wait_for_closed(
                || owner.target.recheck(),
                || std::thread::sleep(Duration::from_millis(100)),
            ),
        )
    }
}

fn wait_for_closed(mut verify: impl FnMut() -> Result<()>, mut pause: impl FnMut()) -> Result<()> {
    for _ in 0..120 {
        if verify().is_ok() {
            return Ok(());
        }
        pause();
    }
    verify()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::{SessionInfo, SessionProtocol};

    #[test]
    fn a_recent_logon_readback_still_requires_the_exact_session_sid_and_luid() {
        let login = Login {
            session: 7,
            time: 23,
            sid: "account".into(),
            luid: 19,
        };
        assert!(login.check_principal(7, ("account".into(), 19)).is_ok());
        assert!(login.check_principal(6, ("account".into(), 19)).is_err());
        assert!(login.check_principal(7, ("other".into(), 19)).is_err());
        assert!(login.check_principal(7, ("account".into(), 20)).is_err());
    }

    #[test]
    fn independent_close_waits_for_wts_to_drain_but_never_assumes_success() {
        let mut polls = 0;
        wait_for_closed(
            || {
                polls += 1;
                ensure!(polls > 6);
                Ok(())
            },
            || {},
        )
        .unwrap();
        assert_eq!(polls, 7);
        let mut pauses = 0;
        assert!(wait_for_closed(|| anyhow::bail!("still present"), || pauses += 1).is_err());
        assert_eq!(pauses, 120);
    }

    fn session(session_id: u32, console: bool) -> SessionInfo {
        SessionInfo {
            session_id,
            connection_status: ConnectionStatus::Active,
            connection_status_code: 0,
            protocol: if console {
                SessionProtocol::Console
            } else {
                SessionProtocol::RemoteDesktop
            },
            protocol_type: Some(if console { 0 } else { 2 }),
            is_console_session: console,
            belongs_to_console_account: Some(true),
        }
    }

    #[test]
    fn only_a_known_pair_in_the_hosts_physical_session_may_launch() {
        let pair = ChildSessions {
            parent: 1,
            child: 7,
        };
        let snapshot = Inventory {
            console_session_id: Some(1),
            current_session_id: 1,
            child_sessions_enabled: Some(true),
            child_session_id: Some(7),
            child_session_id_known: true,
            sessions: vec![session(1, true), session(7, false)],
        };
        assert!(verify_pair(&snapshot, pair).is_ok());
        let changes: &[fn(&mut Inventory)] = &[
            |v| v.current_session_id = 7,
            |v| v.sessions.push(session(8, false)),
            |v| v.child_session_id_known = false,
            |v| v.child_session_id = Some(8),
            |v| v.sessions[1].belongs_to_console_account = None,
            |v| v.sessions[0].belongs_to_console_account = Some(false),
            |v| v.sessions[1].connection_status = ConnectionStatus::Disconnected,
            |v| v.sessions[0].protocol_type = Some(2),
        ];
        for change in changes {
            let mut changed = snapshot.clone();
            change(&mut changed);
            assert!(verify_pair(&changed, pair).is_err());
        }
    }

    #[test]
    fn a_matching_account_needs_a_new_logon_during_this_attempt() {
        let parent = Login {
            session: 1,
            time: 40,
            sid: "account".into(),
            luid: 8,
        };
        let child = Login {
            session: 7,
            time: 120,
            sid: "account".into(),
            luid: 11,
        };
        assert!(validate_logins(&parent, &child, 100, 120).is_ok());
        for time in [-1, 0, 20, 100, 121] {
            assert!(
                validate_logins(
                    &parent,
                    &Login {
                        time,
                        ..child.clone()
                    },
                    100,
                    120
                )
                .is_err()
            );
        }
        for other in [
            Login {
                session: 1,
                ..child.clone()
            },
            Login {
                luid: 0,
                ..child.clone()
            },
            Login {
                luid: 8,
                ..child.clone()
            },
            Login {
                sid: "other".into(),
                ..child.clone()
            },
        ] {
            assert!(validate_logins(&parent, &other, 100, 120).is_err());
        }
        assert!(validate_logins(&parent, &child, 39, 120).is_err());
    }
}
