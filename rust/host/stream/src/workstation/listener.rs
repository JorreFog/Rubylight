//! Dedicated Work mTLS endpoint. No HTTP, guest, gaming or plaintext
//! fallback. Frame limits, partial reads, channel sequence and key derivation
//! belong to the shared Work transport.
mod webauthn;
use super::{
    runtime::{Engine, Live, access_path},
    worker::{BrowserDriverClaim, FileRequest, Services},
};
use crate::state::Shared;
use butterpollo_session::workstation::{
    Attachment, Role,
    child::ChildDesktop,
    connection::{ChannelPoll, Event, Route, Service},
    presentation::{
        Receiver,
        bridge::AccessUnit,
        feed::{Feed, WindowSource, video},
    },
    provider::{CoordinatorError, CoordinatorPhase, ProviderError, clipboard},
    supervisor::{SupervisedDesktop, VideoLauncher},
    transfer::service,
};
use butterpollo_win_io::os::io::AsRawSocket;
use rubylight_wire::work_bind::{self, transport::ServerTransport};
use rubylight_wire::work_webauthn::CancelReason;
use rustls::{ServerConnection, StreamOwned};
use std::{
    cell::Cell,
    collections::VecDeque,
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

const FIRST_MESSAGE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_CONTROL_BURST: usize = 16;
const MAX_DEFERRED_INPUT: usize = 64;
const CLIPBOARD_POLL_INTERVAL: Duration = Duration::from_millis(25);
const LISTENER_POLL_MAX: Duration = Duration::from_millis(50);
/// Cumulative wall-clock budget for writing all `RWVD` records of one picture
/// so a slow/stalled peer cannot renew a fresh 15 s socket timeout per fragment.
const VIDEO_PICTURE_SEND_BUDGET: Duration = Duration::from_secs(2);

// Keep the existing ceiling for stop, join and approval checks. A pending
// encoder poll or fractional frame deadline can be due sooner.
fn feed_wait(now: Instant, deadlines: impl IntoIterator<Item = Instant>) -> Duration {
    deadlines
        .into_iter()
        .fold(Duration::from_millis(4), |wait, due| {
            wait.min(due.saturating_duration_since(now))
        })
}

fn wait_for_feeds<S: WindowSource>(feeds: &[Feed<S>]) {
    let wait = feed_wait(
        Instant::now(),
        feeds.iter().filter_map(|feed| feed.next_tick().ok()),
    );
    if !wait.is_zero() {
        butterpollo_win_graphics::timing::wait(wait);
    }
}

fn listener_poll_timeout_ms(now: Instant, next_tick: Instant) -> i32 {
    let remaining = next_tick
        .saturating_duration_since(now)
        .min(LISTENER_POLL_MAX);
    if remaining.is_zero() {
        return 0;
    }
    (remaining.as_nanos().div_ceil(1_000_000) as i32).clamp(1, 50)
}

pub(super) type Stream = StreamOwned<ServerConnection, TcpStream>;

pub(super) fn prepare(
    h: &Shared,
    socket: TcpListener,
    runtime: &Arc<super::WorkstationRuntime>,
) -> anyhow::Result<(mpsc::Sender<()>, std::thread::JoinHandle<()>)> {
    socket.set_nonblocking(true)?;
    let config = crate::tls::work_config(h)?;
    let host = Arc::downgrade(h);
    let (tx, rx) = mpsc::channel();
    let listening = runtime.listening.clone();
    let instance = Arc::downgrade(runtime);
    let handle = std::thread::Builder::new()
        .name("work-listener".into())
        .spawn(move || {
            if rx.recv().is_err() {
                return;
            }
            let slots = Arc::new(tokio::sync::Semaphore::new(32));
            let mut next = Instant::now();
            while let Some(h) = host.upgrade() {
                if !listening.load(Ordering::Acquire)
                    || h.stop.load(Ordering::Acquire)
                    || h.restart.load(Ordering::Acquire)
                {
                    break;
                }
                if Instant::now() >= next {
                    if let Some(r) = instance.upgrade() {
                        r.tick(&h)
                    }
                    next = Instant::now() + Duration::from_millis(250);
                }
                match socket.accept() {
                    Ok((tcp, peer)) => {
                        let Ok(slot) = slots.clone().try_acquire_owned() else {
                            continue;
                        };
                        let instance = instance.clone();
                        let config = config.clone();
                        let _ = std::thread::Builder::new()
                            .name("work-member".into())
                            .spawn(move || {
                                let _slot = slot;
                                let Some(stream) = handshake(tcp, config) else {
                                    return;
                                };
                                let Some(cert) = stream
                                    .conn
                                    .peer_certificates()
                                    .and_then(|certs| certs.first())
                                else {
                                    return;
                                };
                                let Some(client) = h
                                    .paired
                                    .read()
                                    .ok()
                                    .and_then(|p| p.client_by_certificate(cert).cloned())
                                else {
                                    return;
                                };
                                if let Some(r) = instance.upgrade() {
                                    r.accept(&h, client, access_path(peer), stream)
                                }
                            });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        let wait_ms = listener_poll_timeout_ms(Instant::now(), next);
                        if wait_ms > 0
                            && butterpollo_win_io::net::wait_readable(
                                socket.as_raw_socket(),
                                wait_ms,
                            )
                            .is_err()
                        {
                            butterpollo_win_graphics::timing::wait(Duration::from_millis(50));
                        }
                    }
                    Err(_) => butterpollo_win_graphics::timing::wait(Duration::from_millis(50)),
                }
            }
        })?;
    Ok((tx, handle))
}
fn handshake(mut tcp: TcpStream, config: Arc<rustls::ServerConfig>) -> Option<Stream> {
    let mut tls = ServerConnection::new(config).ok()?;
    tcp.set_nonblocking(true).ok()?;
    let until = Instant::now() + Duration::from_secs(8);
    while tls.is_handshaking() || tls.wants_write() {
        if Instant::now() >= until {
            return None;
        }
        match tls.complete_io(&mut tcp) {
            Ok((0, 0)) => return None,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                butterpollo_win_graphics::timing::wait(Duration::from_millis(2))
            }
            Err(_) => return None,
        }
    }
    (tls.alpn_protocol() == Some(work_bind::ALPN)
        && tls.protocol_version() == Some(rustls::ProtocolVersion::TLSv1_3)
        && matches!(
            tls.handshake_kind(),
            Some(rustls::HandshakeKind::Full | rustls::HandshakeKind::FullWithHelloRetryRequest)
        ))
    .then(|| StreamOwned::new(tls, tcp))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BrowserExit {
    Idle,
    Closed,
    Stopped,
    Failed,
}

/// Own the native capture slot until every source is gone or it has
/// atomically moved to a continuation. Admission failures also release it.
struct NativeClaim<'a> {
    services: &'a dyn Services,
    owner: &'a Attachment,
    active: bool,
}
impl<'a> NativeClaim<'a> {
    fn begin(services: &'a dyn Services, owner: &'a Attachment) -> Result<Self, Error> {
        if !services.browser_publisher_begin(owner) {
            return Err(Error::Conflict);
        }
        Ok(Self {
            services,
            owner,
            active: true,
        })
    }

    fn handoff(&mut self) -> Option<u64> {
        let token = self.services.browser_publisher_handoff(self.owner)?;
        self.active = false;
        Some(token)
    }
}
impl Drop for NativeClaim<'_> {
    fn drop(&mut self) {
        if self.active {
            self.services.browser_publisher_end(self.owner);
        }
    }
}

struct BrowserClaim {
    services: Arc<dyn Services>,
    owner: Attachment,
    token: Option<u64>,
}
impl BrowserClaim {
    fn new(services: Arc<dyn Services>, owner: Attachment, token: u64) -> Self {
        Self {
            services,
            owner,
            token: Some(token),
        }
    }
    fn token(&self) -> u64 {
        self.token.expect("active browser driver")
    }
    fn release(&mut self) {
        if let Some(token) = self.token.take() {
            self.services.browser_driver_release(&self.owner, token);
        }
    }
}
impl Drop for BrowserClaim {
    fn drop(&mut self) {
        self.release();
    }
}

fn exact_browser_viewer(owner: &Attachment, viewer: &Attachment) -> bool {
    owner.role == Role::Control
        && viewer.role == Role::Viewer
        && viewer.device.starts_with("browser-viewer:")
        && viewer.presentation == owner.presentation
        && viewer.generation == owner.generation
}
fn source_member_live<D: ChildDesktop>(
    live: &Live<D>,
    owner: &Attachment,
    viewer: Option<&Attachment>,
) -> (bool, bool) {
    let surface = live.publisher_surface_live(owner);
    let member = match viewer {
        Some(viewer) => {
            exact_browser_viewer(owner, viewer)
                && live
                    .workstation()
                    .is_some_and(|ws| ws.validate_attachment(viewer).is_ok())
        }
        None => live
            .workstation()
            .is_some_and(|ws| ws.validate_attachment(owner).is_ok()),
    };
    (surface, member)
}
fn browser_feed_indices(ids: &[u64], target: Option<u64>, preserve_native: bool) -> Vec<usize> {
    if preserve_native {
        return (0..ids.len()).collect();
    }
    let target = target.filter(|id| *id != 0);
    ids.iter()
        .enumerate()
        .filter_map(|(index, id)| (Some(*id) == target).then_some(index))
        .collect()
}
fn prune_browser_feeds<S: WindowSource>(
    feeds: &mut Vec<Feed<S>>,
    ids: &mut Vec<u64>,
    target: Option<u64>,
    preserve_native: bool,
) {
    if preserve_native || feeds.len() != ids.len() {
        return;
    }
    let keep = browser_feed_indices(ids, target, false);
    let mut keep = keep.into_iter().peekable();
    let old_feeds = std::mem::take(feeds);
    let old_ids = std::mem::take(ids);
    for (index, (mut feed, id)) in old_feeds.into_iter().zip(old_ids).enumerate() {
        if keep.peek() == Some(&index) {
            keep.next();
            feeds.push(feed);
            ids.push(id);
        } else {
            feed.retire();
        }
    }
}
fn close_pending_visits(services: &dyn Services, visits: Vec<u64>) {
    for visit in visits {
        services.close_browser(visit);
    }
}
enum BrowserDriverFinish {
    Keep,
    Release,
    Failed(Vec<u64>),
}
fn finish_browser_driver(
    claim: &mut BrowserClaim,
    services: &dyn Services,
    owner: &Attachment,
    exit: BrowserExit,
) -> BrowserDriverFinish {
    let Some(token) = claim.token else {
        return BrowserDriverFinish::Release;
    };
    match exit {
        BrowserExit::Idle => {
            if services.browser_driver_finish(owner, token) {
                BrowserDriverFinish::Release
            } else {
                BrowserDriverFinish::Keep
            }
        }
        BrowserExit::Closed | BrowserExit::Stopped => {
            // Keep the closing slot occupied while the caller retires its
            // pinned source, then release the exact token after the drop.
            services.browser_driver_request_stop(owner, token);
            BrowserDriverFinish::Release
        }
        BrowserExit::Failed => {
            // Mark the slot as closing first so a concurrent work-attach
            // retries instead of silently giving up, then tear down only the
            // visits that belonged to this failed driver.
            if !services.browser_driver_request_stop(owner, token) {
                return BrowserDriverFinish::Release;
            }
            let failed = services.browser_pending_visits(owner);
            BrowserDriverFinish::Failed(failed)
        }
    }
}
mod viewers;
use viewers::{Audience, SharedFeeds, ViewerBudget, ViewerRelay, continue_viewers};

// A pending viewer can outlive its signaller. Until signalling has
// resolved an exact, approved application there is no eligible track.
fn browser_track(ids: &[u64], target: Option<u64>) -> Option<usize> {
    let target = target.filter(|id| *id != 0)?;
    ids.iter().position(|id| *id == target)
}

// Native and WebRTC drivers must pin the same approved app and revalidate
// the worker's application ID and its live grant at each boundary.
fn open_approved_feed<L>(
    live: &mut Live<SupervisedDesktop<L>>,
    services: &Arc<dyn Services>,
    owner: &Attachment,
    app: butterpollo_session::workstation::supervisor::Application,
    choices: Option<butterpollo_media_policy::workstation::UserChoices>,
) -> Result<Feed<impl WindowSource<Encoded = AccessUnit> + use<L>>, Error>
where
    L: VideoLauncher<Media = butterpollo_win_io::ipc::WorkstationMedia> + Send + 'static,
    L::Handle: Send,
{
    if app.reopen.is_some() {
        return Err(Error::Denied);
    }
    let selection = live
        .select_running_window(owner, app)
        .map_err(|_| Error::Denied)?;
    let mut feed = live
        .open_window(owner, selection)
        .map_err(|_| Error::Unavailable)?;
    let approved = services.clone();
    let owner = owner.clone();
    feed.bind_provisioned_window(app.id, move || approved.can_stream(&owner, app.id))
        .map_err(|_| Error::Denied)?;
    if let Some(choices) = choices {
        feed.set_choices(choices).map_err(|_| Error::Unavailable)?;
    }
    Ok(feed)
}

type OpenBrowserFeed<D, S> = fn(
    &mut Live<D>,
    &Arc<dyn Services>,
    &Attachment,
    butterpollo_session::workstation::supervisor::Application,
    Option<butterpollo_media_policy::workstation::UserChoices>,
) -> Result<Feed<S>, Error>;

/// Without a native publisher socket, drive the same approved feed for
/// browser recipients until their last grant or the surface goes away.
pub(super) fn start_browser<L>(
    engine: &Engine<SupervisedDesktop<L>>,
    live: &mut Live<SupervisedDesktop<L>>,
    owner: &Attachment,
    choices: Option<butterpollo_media_policy::workstation::UserChoices>,
) -> Result<(), rubylight_native_api::error::ErrorCode>
where
    L: VideoLauncher<Media = butterpollo_win_io::ipc::WorkstationMedia> + Send + 'static,
    L::Handle: Send,
{
    start_browser_with(engine, live, owner, choices, open_approved_feed)
}

// Only the capture source differs in loopback tests. Keep driver claims,
// viewer membership checks and handover on the installed host's path.
fn start_browser_with<D, S>(
    engine: &Engine<D>,
    live: &mut Live<D>,
    owner: &Attachment,
    choices: Option<butterpollo_media_policy::workstation::UserChoices>,
    open: OpenBrowserFeed<D, S>,
) -> Result<(), rubylight_native_api::error::ErrorCode>
where
    D: ChildDesktop + Send + 'static,
    S: WindowSource<Encoded = AccessUnit> + Send + 'static,
{
    let services = engine.resources.services.clone();
    let coordinator = engine.live.clone();
    let token = match services.browser_driver_claim(owner) {
        BrowserDriverClaim::Claimed(token) => token,
        BrowserDriverClaim::Busy | BrowserDriverClaim::Native => {
            // The current healthy driver or native publisher loop owns the
            // capture path and will serve the pending join. Never duplicate it.
            return Ok(());
        }
        BrowserDriverClaim::Stopping => {
            // Handover/failure is racing this work-attach. Wait off the
            // coordinator lock and restart the driver only if it is still
            // needed once the old slot is released.
            return spawn_browser_retry(coordinator, services, owner.clone(), choices, open);
        }
    };
    let result = launch_browser_driver(
        live,
        coordinator,
        services.clone(),
        owner,
        choices,
        token,
        open,
    );
    if result.is_err() {
        services.browser_driver_release(owner, token);
    }
    result
}

fn spawn_browser_retry<D, S>(
    coordinator: Arc<Mutex<Live<D>>>,
    services: Arc<dyn Services>,
    owner: Attachment,
    choices: Option<butterpollo_media_policy::workstation::UserChoices>,
    open: OpenBrowserFeed<D, S>,
) -> Result<(), rubylight_native_api::error::ErrorCode>
where
    D: ChildDesktop + Send + 'static,
    S: WindowSource<Encoded = AccessUnit> + Send + 'static,
{
    // Snapshot the visits while work-attach holds the coordinator. A timeout
    // belongs to these visits alone. Later arrivals have their own attempt.
    let waiting = services.browser_pending_visits(&owner);
    std::thread::Builder::new()
        .name("work-browser-start".into())
        .spawn(move || {
            let until = Instant::now() + Duration::from_secs(11);
            let failed = loop {
                let Ok(mut live) = coordinator.lock() else {
                    break waiting;
                };
                if !services.browser_pending(&owner) {
                    return;
                }
                match services.browser_driver_claim(&owner) {
                    BrowserDriverClaim::Claimed(token) => {
                        let attempts = services.browser_pending_visits(&owner);
                        if launch_browser_driver(
                            &mut live,
                            coordinator.clone(),
                            services.clone(),
                            &owner,
                            choices,
                            token,
                            open,
                        )
                        .is_ok()
                        {
                            return;
                        }
                        services.browser_driver_release(&owner, token);
                        break attempts;
                    }
                    BrowserDriverClaim::Busy | BrowserDriverClaim::Native => return,
                    BrowserDriverClaim::Stopping => {
                        if Instant::now() >= until {
                            break waiting;
                        }
                        drop(live);
                        butterpollo_win_graphics::timing::wait(Duration::from_millis(2));
                    }
                }
            };
            close_pending_visits(services.as_ref(), failed);
        })
        .map(|_| ())
        .map_err(|_| rubylight_native_api::error::ErrorCode::TemporarilyUnavailable)
}

fn launch_browser_driver<D, S>(
    live: &mut Live<D>,
    coordinator: Arc<Mutex<Live<D>>>,
    services: Arc<dyn Services>,
    owner: &Attachment,
    choices: Option<butterpollo_media_policy::workstation::UserChoices>,
    token: u64,
    open: OpenBrowserFeed<D, S>,
) -> Result<(), rubylight_native_api::error::ErrorCode>
where
    D: ChildDesktop + Send + 'static,
    S: WindowSource<Encoded = AccessUnit> + Send + 'static,
{
    use rubylight_native_api::error::ErrorCode::TemporarilyUnavailable as Unavailable;
    let viewer = services.browser_viewer_member(owner);
    let subscriber = match &viewer {
        Some(viewer) => {
            let (surface, member) = source_member_live(live, owner, Some(viewer));
            if !surface || !member {
                return Err(Unavailable);
            }
            viewer.clone()
        }
        None => {
            let (surface, member) = source_member_live(live, owner, None);
            if !surface || !member {
                return Err(Unavailable);
            }
            owner.clone()
        }
    };
    let app = services
        .browser_source(owner, viewer.as_ref())
        .map_err(|_| Unavailable)?;
    let mut feed = open(live, &services, owner, app, choices).map_err(|_| Unavailable)?;
    let receiver = feed.subscribe(live, &subscriber).map_err(|_| Unavailable)?;
    let active_id = app.id;
    services.publisher_pinned(owner, &[active_id]);
    let presentation = services.presentation();
    let owner = owner.clone();
    let thread_services = services.clone();
    let claim = BrowserClaim::new(services, owner.clone(), token);
    std::thread::Builder::new()
        .name("work-browser-video".into())
        .spawn(move || {
            let mut claim = claim;
            let services = thread_services;
            let token = claim.token();
            let mut feed = feed;
            let mut receiver = receiver;
            let mut subscriber = subscriber;
            let mut active_id = active_id;
            let mut presentation = presentation;
            'driver: loop {
                let exit = loop {
                    if services.browser_driver_stop_requested(&owner, token) {
                        break BrowserExit::Stopped;
                    }
                    let current_viewer = services.browser_viewer_member(&owner);
                    if let Some(viewer) = &current_viewer
                        && !exact_browser_viewer(&owner, viewer)
                    {
                        break BrowserExit::Failed;
                    }
                    let (surface_live, member_live) = match coordinator.lock() {
                        Ok(live) => source_member_live(&*live, &owner, current_viewer.as_ref()),
                        Err(_) => break BrowserExit::Failed,
                    };
                    if !surface_live || !member_live {
                        let pending = services.browser_pending(&owner);
                        break if pending {
                            BrowserExit::Failed
                        } else if current_viewer.is_some() {
                            BrowserExit::Closed
                        } else {
                            BrowserExit::Idle
                        };
                    }
                    let pending = services.browser_pending(&owner);
                    if !pending {
                        if current_viewer.is_some() {
                            // Continue the already-pinned source for the exact
                            // surviving viewer; a new join reuses this feed.
                            butterpollo_win_graphics::timing::wait(Duration::from_millis(15));
                            continue;
                        }
                        break BrowserExit::Idle;
                    }
                    let target_now = services.browser_video_app();
                    let presentation_now = services.presentation();
                    if target_now != Some(active_id) || presentation_now != presentation {
                        let desired = match services.browser_source(&owner, current_viewer.as_ref())
                        {
                            Ok(app) => app,
                            Err(_) => break BrowserExit::Failed,
                        };
                        if desired.id != active_id {
                            let expected_subscriber =
                                current_viewer.clone().unwrap_or_else(|| owner.clone());
                            let Ok(mut live) = coordinator.lock() else {
                                break BrowserExit::Failed;
                            };
                            let (surface, member) =
                                source_member_live(&*live, &owner, current_viewer.as_ref());
                            if !surface || !member {
                                break BrowserExit::Failed;
                            }
                            let Ok(mut next) = open(&mut live, &services, &owner, desired, choices)
                            else {
                                break BrowserExit::Failed;
                            };
                            let Ok(subscription) = next.subscribe(&mut *live, &expected_subscriber)
                            else {
                                break BrowserExit::Failed;
                            };
                            receiver = subscription;
                            feed = next;
                            active_id = desired.id;
                            services.publisher_pinned(&owner, &[active_id]);
                            subscriber = expected_subscriber;
                        } else {
                            feed.request_keyframe();
                        }
                        presentation = presentation_now;
                    }
                    let expected_subscriber =
                        current_viewer.clone().unwrap_or_else(|| owner.clone());
                    if expected_subscriber != subscriber {
                        let Ok(mut live) = coordinator.lock() else {
                            break BrowserExit::Failed;
                        };
                        let (surface, member) =
                            source_member_live(&*live, &owner, current_viewer.as_ref());
                        if !surface || !member {
                            break BrowserExit::Failed;
                        }
                        let Ok(next) = feed.subscribe(&mut *live, &expected_subscriber) else {
                            break BrowserExit::Failed;
                        };
                        receiver = next;
                        subscriber = expected_subscriber;
                        feed.request_keyframe();
                    }
                    match feed.advance_unlocked(&*coordinator, u32::MAX) {
                        Ok(true) => {
                            let mut key = false;
                            let delivered = feed.deliver_unlocked(
                                &*coordinator,
                                &mut receiver,
                                |member, _, unit| {
                                    key = services.browser_video(member, active_id, unit);
                                    true
                                },
                            );
                            if delivered.is_ok() {
                                if key {
                                    feed.request_keyframe();
                                }
                            } else {
                                // A revoked browser recipient must not tear down
                                // the shared feed for another join/grant.
                                butterpollo_win_graphics::timing::wait(Duration::from_millis(8));
                                continue;
                            }
                        }
                        Ok(false) => {}
                        Err(_) => break BrowserExit::Failed,
                    }
                    wait_for_feeds(std::slice::from_ref(&feed));
                };
                let finish = {
                    // Signalling also holds this lock. A new join either
                    // belongs to the failing driver or sees its closing slot.
                    let _live = coordinator.lock();
                    finish_browser_driver(&mut claim, services.as_ref(), &owner, exit)
                };
                match finish {
                    BrowserDriverFinish::Keep => continue 'driver,
                    BrowserDriverFinish::Release => {
                        drop(receiver);
                        feed.retire();
                        drop(feed);
                        claim.release();
                        break;
                    }
                    BrowserDriverFinish::Failed(failed) => {
                        drop(receiver);
                        feed.retire();
                        drop(feed);
                        claim.release();
                        close_pending_visits(services.as_ref(), failed);
                        break;
                    }
                }
            }
        })
        .map_err(|_| Unavailable)?;
    Ok(())
}

/// A viewer subscribes to the publisher's already pinned feeds. Moving the
/// authenticated transport here keeps the sealed sender and its per-viewer
/// key on the capture loop, with no second claim on the same application.
pub(super) struct Publisher {
    owner: Attachment,
    apps: Vec<u64>,
    joins: std::sync::Weak<mpsc::SyncSender<Viewer>>,
}
const VIEWER_SYNC_INITIAL_BACKOFF: Duration = Duration::from_millis(100);
const VIEWER_SYNC_MAX_SHIFT: u32 = 4;

struct Viewer {
    member: Attachment,
    socket: ServerTransport,
    first: Instant,
    next_sync: Instant,
    idle_syncs: u32,
    _lease: mpsc::Sender<()>,
}
impl Viewer {
    fn wants_sync(&self, now: Instant) -> bool {
        now >= self.next_sync
    }

    fn poll<D: ChildDesktop, S: WindowSource<Encoded = AccessUnit>>(
        &mut self,
        live: &std::sync::Mutex<Live<D>>,
        feeds: &mut [Feed<S>],
        senders: &mut Vec<video::Sender>,
    ) -> Result<(), Error> {
        {
            let guard = live.lock().map_err(|_| Error::Unavailable)?;
            if !guard
                .workstation()
                .is_some_and(|s| s.validate_attachment(&self.member).is_ok())
            {
                return Err(Error::Denied);
            }
        }
        if senders.is_empty() && self.first.elapsed() > Duration::from_secs(10) {
            return Err(Error::Stale);
        }
        // The socket may arrive before the publisher's first video bind.
        // Leave the request pending until there is a real layout to send.
        if feeds.is_empty() {
            return Ok(());
        }
        let Some(record) = self.socket.receive_if_ready()? else {
            if senders.is_empty() {
                let shift = self.idle_syncs.min(VIEWER_SYNC_MAX_SHIFT);
                let backoff = VIEWER_SYNC_INITIAL_BACKOFF.saturating_mul(1u32 << shift);
                self.idle_syncs = self.idle_syncs.saturating_add(1);
                self.next_sync = Instant::now() + backoff;
            }
            return Ok(());
        };
        if !record.starts_with(b"RWBN") || record.get(5) != Some(&5) {
            return Err(Error::Denied);
        }
        let mut tracks = feeds.iter_mut().collect::<Vec<_>>();
        *senders = self
            .socket
            .respond(|tls, r, send| {
                video::subscribe_tls_unlocked(live, &self.member, tls, r, &mut tracks, send)
            })
            .map_err(|_| Error::Denied)?;
        Ok(())
    }
}
/// Native viewers join the same pinned publisher on both the installed
/// host and the synthetic test adapter. Waiting here keeps the exact
/// transport lease alive while the publisher loop owns the socket.
fn join_publisher<D: ChildDesktop>(
    engine: &Engine<D>,
    member: Attachment,
    socket: ServerTransport,
) {
    let Some((publisher, apps)) = engine.windows(&member) else {
        return;
    };
    let ids = apps.iter().map(|app| app.id).collect::<Vec<_>>();
    let Some(joins) = engine.publisher.lock().ok().and_then(|p| {
        p.as_ref()
            .filter(|p| p.owner == publisher && p.apps == ids)?
            .joins
            .upgrade()
    }) else {
        return;
    };
    let (lease, done) = mpsc::channel();
    let now = Instant::now();
    if joins
        .try_send(Viewer {
            member,
            socket,
            first: now,
            next_sync: now,
            idle_syncs: 0,
            _lease: lease,
        })
        .is_ok()
    {
        drop(joins);
        // Dropping the viewer or the publisher frees its transport and
        // lets Engine::connect run normal per-member cleanup.
        let _ = done.recv();
    }
}

/// The installed launcher opens a separate WorkstationMedia pipe for each
/// window and verifies the OS client PID before the feed can be consumed.
pub(super) fn supervised<
    L: VideoLauncher<Media = butterpollo_win_io::ipc::WorkstationMedia> + Send + 'static,
>(
    engine: &Engine<SupervisedDesktop<L>>,
    h: &Shared,
    member: Attachment,
    socket: ServerTransport,
) where
    L::Handle: Send,
{
    if member.role == Role::Viewer {
        return join_publisher(engine, member, socket);
    }
    let publisher = member.clone();
    let open = |live: &mut Live<SupervisedDesktop<L>>,
                app: butterpollo_session::workstation::supervisor::Application| {
        open_approved_feed(
            live,
            &engine.resources.services,
            &publisher,
            app,
            engine.choices(),
        )
    };
    let restart =
        |engine: &Engine<SupervisedDesktop<L>>,
         live: &mut Live<SupervisedDesktop<L>>,
         owner: &Attachment| { start_browser(engine, live, owner, engine.choices()) };
    if let Err(error) = serve(engine, h, member, socket, open, restart) {
        tracing::debug!(?error, "workstation mTLS session ended");
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(super) mod fixture;

type Error = work_bind::Error;
type StagedVideo = (Attachment, (u64, u64));

/// Zero-copy staging holder for an active pooled [`video::PacketLease`].
///
/// Adopting a lease transfers packet ownership out of the coordinator delivery
/// callback without copying packet bytes; clearing or dropping `PacketScratch`
/// returns the buffers to the originating sender's bounded pool.
#[derive(Default)]
pub(super) struct PacketScratch {
    lease: Option<video::PacketLease>,
}

impl PacketScratch {
    fn adopt(&mut self, lease: video::PacketLease) {
        self.lease = Some(lease);
    }

    pub(super) fn as_slice(&self) -> &[Vec<u8>] {
        self.lease.as_deref().unwrap_or(&[])
    }

    pub(super) fn clear(&mut self) {
        self.lease = None;
    }
}

/// Lock-free authorization gate for per-packet video delivery. Snapshots
/// `auth_epoch` before the coordinator check in `stage_video_packets_unlocked`;
/// in steady state avoids locking `engine.live` on every packet and falls back
/// to the coordinator lock whenever `auth_epoch` advances or the controller's
/// live grant watch retires.
pub(super) struct VideoAuthGate<'a> {
    auth_epoch: &'a AtomicU64,
    verified_epoch: Cell<u64>,
    grant_watch: Option<&'a (dyn Fn() -> bool + Send + Sync)>,
}

impl<'a> VideoAuthGate<'a> {
    pub(super) fn snapshot(
        auth_epoch: &'a AtomicU64,
        grant_watch: Option<&'a (dyn Fn() -> bool + Send + Sync)>,
    ) -> Self {
        Self {
            auth_epoch,
            verified_epoch: Cell::new(auth_epoch.load(Ordering::Acquire)),
            grant_watch,
        }
    }

    pub(super) fn allow(&self, recheck_locked: impl FnOnce() -> bool) -> bool {
        let current = self.auth_epoch.load(Ordering::Acquire);
        if current == self.verified_epoch.get() && self.grant_watch.is_none_or(|watch| watch()) {
            return true;
        }
        if recheck_locked() {
            self.verified_epoch.set(current);
            true
        } else {
            false
        }
    }
}

fn should_clear_deferred_input(input_window: Option<(u64, u64)>, retired_key: (u64, u64)) -> bool {
    input_window == Some(retired_key)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClipboardEvent {
    Bound,
    Received,
    Stopped,
}

/// Tracks per-link clipboard polling and queued interleaved copy state so a
/// clipboard stop + rebind within one control burst never flushes a discarded
/// copy on the replacement link.
struct ClipboardLoopState<L = clipboard::Link> {
    link: Option<L>,
    copy_pending: Option<L>,
    last_clip_poll: Option<Instant>,
    cached_destination: Option<clipboard::Revision>,
}

impl<L> Default for ClipboardLoopState<L> {
    fn default() -> Self {
        Self {
            link: None,
            copy_pending: None,
            last_clip_poll: None,
            cached_destination: None,
        }
    }
}

impl<L: Copy + PartialEq> ClipboardLoopState<L> {
    fn on_event(&mut self, event: Option<ClipboardEvent>, current_link: Option<L>) {
        self.sync_link(current_link);
        if let Some(kind) = event {
            self.cached_destination = None;
            self.last_clip_poll = None;
            if matches!(kind, ClipboardEvent::Stopped | ClipboardEvent::Bound) {
                self.copy_pending = None;
            }
        }
    }

    fn sync_link(&mut self, current_link: Option<L>) {
        if self.link != current_link {
            *self = Self {
                link: current_link,
                ..Self::default()
            };
        }
    }

    fn poll_due(&self, now: Instant) -> bool {
        self.link.is_some()
            && !self.has_pending_copy()
            && self
                .last_clip_poll
                .is_none_or(|at| now.saturating_duration_since(at) >= CLIPBOARD_POLL_INTERVAL)
    }

    // Record a poll attempt when metadata was transiently unavailable so the
    // loop backs off for `CLIPBOARD_POLL_INTERVAL` instead of spinning or
    // terminating an otherwise healthy workstation attachment.
    fn note_poll_attempt(&mut self, at: Instant) {
        self.last_clip_poll = Some(at);
    }

    // One metadata sample supplies both directions. Never echo an inbound
    // paste, or offer the clipboard contents that predate a fresh binding.
    fn sampled(
        &mut self,
        at: Instant,
        revision: clipboard::Revision,
        format: Option<clipboard::Format>,
    ) -> Option<clipboard::Format> {
        self.last_clip_poll = Some(at);
        let previous = self.cached_destination.replace(revision)?;
        format.filter(|_| revision > previous)
    }

    fn has_pending_copy(&self) -> bool {
        self.copy_pending.is_some()
    }

    fn pending_for(&self, link: L) -> bool {
        self.copy_pending == Some(link)
    }
}

fn stage_video_packets_unlocked<D: ChildDesktop, S: WindowSource<Encoded = AccessUnit>>(
    feed: &mut Feed<S>,
    live: &std::sync::Mutex<Live<D>>,
    sender: &mut video::Sender,
    ts: u32,
    scratch: &mut PacketScratch,
) -> Result<Option<StagedVideo>, video::Error> {
    // Release any previous lease outside the coordinator lock so this sender's
    // bounded pool can immediately reuse its own outer and inner packet buffers.
    scratch.clear();
    let mut staged = None;
    let ready = feed.deliver_video_leased_unlocked(live, sender, ts, |owner, track, lease| {
        scratch.adopt(lease);
        staged = Some((owner.clone(), track));
        true
    })?;
    if !ready {
        scratch.clear();
        return Ok(None);
    }
    Ok(staged)
}

#[allow(clippy::too_many_arguments)]
fn deliver_staged_video(
    services: &dyn super::worker::Services,
    still_authorized: impl Fn() -> bool,
    expected: &Attachment,
    owner: &Attachment,
    track: (u64, u64),
    packets: &[Vec<u8>],
    deadline: Instant,
    mut send_until: impl FnMut(&[u8], Instant) -> Result<(), Error>,
) -> Result<(), Error> {
    if owner != expected {
        return Err(Error::Denied);
    }
    let mut send_failed = false;
    let emitted = services.emit(owner, track, packets, &mut |record| {
        if !still_authorized() || Instant::now() >= deadline {
            send_failed = true;
            return false;
        }
        if send_until(record, deadline).is_ok() {
            true
        } else {
            send_failed = true;
            false
        }
    });
    if send_failed || !emitted {
        return Err(Error::Unavailable);
    }
    Ok(())
}

fn check_transfer<D: ChildDesktop>(
    live: &mut Live<D>,
    m: &Attachment,
    policy: Option<u64>,
) -> Result<(), Error> {
    live.recheck_isolation().map_err(|_| Error::Denied)?;
    if live.share_policy().map(|p| p.0) != policy
        || !live
            .workstation()
            .is_some_and(|w| w.validate_attachment(m).is_ok())
    {
        return Err(Error::Stale);
    }
    Ok(())
}

fn serve<
    D: ChildDesktop + Send + 'static,
    S: WindowSource<Encoded = AccessUnit> + Send + 'static,
    F: Fn(&Engine<D>, &mut Live<D>, &Attachment) -> Result<(), rubylight_native_api::error::ErrorCode>,
>(
    engine: &Engine<D>,
    h: &Shared,
    m: Attachment,
    socket: ServerTransport,
    open: impl Fn(
        &mut Live<D>,
        butterpollo_session::workstation::supervisor::Application,
    ) -> Result<Feed<S>, Error>,
    restart_browser: F,
) -> Result<(), Error> {
    let services = engine.resources.services.clone();
    let authorized = |live: &Live<D>| {
        m.role == Role::Control
            && live.publisher_surface_live(&m)
            && live
                .workstation()
                .is_some_and(|ws| ws.validate_attachment(&m).is_ok())
    };
    let mut claim = {
        // A superseded socket must never ask a replacement's driver to stop.
        let live = engine.live.lock().map_err(|_| Error::Unavailable)?;
        if !authorized(&live) {
            return Err(Error::Denied);
        }
        NativeClaim::begin(services.as_ref(), &m)?
    };
    let until = Instant::now() + Duration::from_secs(11);
    while services.browser_driver_active(&m) {
        if Instant::now() >= until
            || h.stop.load(Ordering::Acquire)
            || h.restart.load(Ordering::Acquire)
            || h.work_access.disconnect_pending()
        {
            return Err(Error::Conflict);
        }
        butterpollo_win_graphics::timing::wait(Duration::from_millis(2));
    }
    let (joins, incoming) = mpsc::sync_channel(32);
    let joins = Arc::new(joins);
    {
        let apps = engine
            .windows(&m)
            .filter(|(owner, _)| owner == &m)
            .map(|(_, apps)| apps.into_iter().map(|app| app.id).collect())
            .unwrap_or_default();
        let live = engine.live.lock().map_err(|_| Error::Unavailable)?;
        if !authorized(&live) {
            return Err(Error::Denied);
        }
        *engine.publisher.lock().map_err(|_| Error::Unavailable)? = Some(Publisher {
            owner: m.clone(),
            apps,
            joins: Arc::downgrade(&joins),
        });
    }
    let connection = socket.connection_id();
    let mut audience = Audience {
        members: Vec::new(),
        started: Instant::now(),
    };
    let mut feeds: Vec<Feed<S>> = vec![];
    let mut ids = Vec::new();
    let mut browser = None;
    let mut browser_feed = None;
    let mut browser_member = None;
    let owner_grant = {
        let live = engine.live.lock().map_err(|_| Error::Unavailable)?;
        engine.watch_owner_grant(h, &live, &m)
    };
    let result = serve_loop(
        engine,
        h,
        m.clone(),
        owner_grant.as_deref(),
        socket,
        open,
        incoming,
        &mut audience,
        &mut feeds,
        &mut ids,
        &mut browser,
        &mut browser_feed,
        &mut browser_member,
    );
    drop(joins);
    let stopping = h.stop.load(Ordering::Acquire)
        || h.restart.load(Ordering::Acquire)
        || h.work_access.disconnect_pending();
    // Discharge the exact controller pin before moving its sources.
    // Otherwise the first viewer poll would reap the dead connection
    // during feed revalidation and retire a still-shared surface.
    let surface_live = engine.live.lock().is_ok_and(|mut live| {
        let ok = live.member_lost(&connection).is_ok() && live.publisher_surface_live(&m);
        engine.bump_auth_epoch();
        ok
    });
    let needs_browser = !stopping
        && surface_live
        && (services.browser_viewer_member(&m).is_some() || services.browser_pending(&m));
    // New subscriptions still require a live publisher. Only already
    // authenticated viewers with an established sender may continue.
    audience.members.retain(|(_, senders)| !senders.is_empty());
    let continuing = !stopping && surface_live && !audience.members.is_empty();
    // Drop old receiver leases before a different publisher can start.
    drop(browser);
    let shared = SharedFeeds {
        feeds,
        ids,
        audience,
    };
    let handed_off = if (needs_browser || continuing)
        && !shared.feeds.is_empty()
        && let Some(token) = claim.handoff()
    {
        let coordinator = engine.live.clone();
        let auth_epoch = engine.auth_epoch.clone();
        let h = h.clone();
        let owner = m.clone();
        let thread_services = services.clone();
        let spawned = std::thread::Builder::new()
            .name("work-viewer-cont".into())
            .spawn(move || {
                continue_viewers(
                    coordinator,
                    auth_epoch,
                    owner_grant,
                    thread_services,
                    h,
                    owner,
                    token,
                    shared,
                );
            })
            .is_ok();
        if !spawned {
            services.browser_driver_release(&m, token);
        }
        spawned
    } else {
        drop(shared);
        false
    };
    drop(claim);
    if !handed_off
        && needs_browser
        && (services.browser_pending(&m) || services.browser_video_app().is_some())
        && let Ok(mut live) = engine.live.lock()
        && restart_browser(engine, &mut live, &m).is_err()
    {
        let failed = services.browser_pending_visits(&m);
        close_pending_visits(services.as_ref(), failed);
    }
    result
}

/// Reusable per-feed background worker that runs `Feed::advance_unlocked` off
/// `serve_loop` so playback audio and incoming control/input records never
/// stall behind slow window capture or encode. Ownership of the `Feed` moves
/// cleanly across the channel; `Drop` joins the thread unconditionally.
type FeedAdvanceResult<S> = (Feed<S>, Result<bool, CoordinatorError>);

struct FeedWorker<S: WindowSource<Encoded = AccessUnit> + Send + 'static> {
    feed: Option<Feed<S>>,
    req_tx: Option<mpsc::SyncSender<Feed<S>>>,
    done_rx: Option<mpsc::Receiver<FeedAdvanceResult<S>>>,
    thread: Option<std::thread::JoinHandle<()>>,
    started: Option<Instant>,
}

const WORKER_TEARDOWN_TIMEOUT: Duration = Duration::from_millis(1500);

impl<S: WindowSource<Encoded = AccessUnit> + Send + 'static> FeedWorker<S> {
    fn new(feed: Feed<S>) -> Self {
        Self {
            feed: Some(feed),
            req_tx: None,
            done_rx: None,
            thread: None,
            started: None,
        }
    }

    fn feed_mut(&mut self) -> Option<&mut Feed<S>> {
        self.feed.as_mut()
    }

    fn is_advancing(&self) -> bool {
        self.feed.is_none()
    }

    fn start_advance<D: ChildDesktop + Send + 'static>(
        &mut self,
        live: &Arc<Mutex<Live<D>>>,
    ) -> Result<(), Error> {
        let Some(feed) = self.feed.take() else {
            return Ok(());
        };
        if self.req_tx.is_none() {
            let (req_tx, req_rx) = mpsc::sync_channel::<Feed<S>>(1);
            let (done_tx, done_rx) = mpsc::sync_channel(1);
            let live = live.clone();
            let thread = match std::thread::Builder::new()
                .name("work-video-feed".into())
                .spawn(move || {
                    while let Ok(mut feed) = req_rx.recv() {
                        let result = feed.advance_unlocked(&*live, u32::MAX);
                        if done_tx.send((feed, result)).is_err() {
                            break;
                        }
                    }
                }) {
                Ok(thread) => thread,
                Err(_) => {
                    self.feed = Some(feed);
                    return Err(Error::Unavailable);
                }
            };
            self.req_tx = Some(req_tx);
            self.done_rx = Some(done_rx);
            self.thread = Some(thread);
        }
        let Some(req_tx) = &self.req_tx else {
            self.feed = Some(feed);
            return Err(Error::Unavailable);
        };
        match req_tx.try_send(feed) {
            Ok(()) => {
                self.started = Some(Instant::now());
                Ok(())
            }
            Err(mpsc::TrySendError::Full(feed) | mpsc::TrySendError::Disconnected(feed)) => {
                self.feed = Some(feed);
                Err(Error::Unavailable)
            }
        }
    }

    fn finish_with(
        &mut self,
        outcome: (Feed<S>, Result<bool, CoordinatorError>),
    ) -> Result<(bool, Duration), CoordinatorError> {
        let elapsed = self
            .started
            .take()
            .map(|at| at.elapsed())
            .unwrap_or_default();
        self.feed = Some(outcome.0);
        outcome.1.map(|ready| (ready, elapsed))
    }

    fn poll_advance(&mut self) -> Option<Result<(bool, Duration), CoordinatorError>> {
        if self.feed.is_some() {
            return None;
        }
        let rx = self.done_rx.as_ref()?;
        match rx.try_recv() {
            Ok(outcome) => Some(self.finish_with(outcome)),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.started = None;
                Some(Err(CoordinatorError::Provider(ProviderError::Unavailable)))
            }
        }
    }

    /// Wait for any in-flight advance to return. Callers MUST NOT hold
    /// `engine.live` while calling this.
    fn finish_advance(&mut self) -> Option<Result<(bool, Duration), CoordinatorError>> {
        if self.feed.is_some() {
            return None;
        }
        let rx = self.done_rx.as_ref()?;
        match rx.recv() {
            Ok(outcome) => Some(self.finish_with(outcome)),
            Err(_) => {
                self.started = None;
                Some(Err(CoordinatorError::Provider(ProviderError::Unavailable)))
            }
        }
    }

    /// Wait for any in-flight advance, stop the worker thread, and recover the
    /// feed, bounding teardown wait so a hung worker cannot wedge shutdown.
    /// Callers MUST NOT hold `engine.live`.
    fn into_feed(self) -> Option<Feed<S>> {
        self.into_feed_until(Instant::now() + WORKER_TEARDOWN_TIMEOUT)
    }

    fn into_feed_until(mut self, deadline: Instant) -> Option<Feed<S>> {
        drop(self.req_tx.take());
        let joined_safely = if self.feed.is_none() {
            self.wait_teardown(deadline)
        } else {
            true
        };
        if let Some(thread) = self.thread.take() {
            if joined_safely {
                let _ = thread.join();
            } else {
                tracing::warn!("detaching stalled workstation video worker thread during teardown");
                drop(thread);
            }
        }
        self.feed.take()
    }

    fn wait_teardown(&mut self, deadline: Instant) -> bool {
        let Some(rx) = self.done_rx.as_ref() else {
            self.started = None;
            return true;
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
            Ok(outcome) => {
                let _ = self.finish_with(outcome);
                true
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.started = None;
                true
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.started = None;
                false
            }
        }
    }
}

impl<S: WindowSource<Encoded = AccessUnit> + Send + 'static> Drop for FeedWorker<S> {
    fn drop(&mut self) {
        drop(self.req_tx.take());
        if self.thread.is_some() {
            let joined_safely = if self.feed.is_none() {
                self.wait_teardown(Instant::now() + WORKER_TEARDOWN_TIMEOUT)
            } else {
                true
            };
            if let Some(thread) = self.thread.take() {
                if joined_safely {
                    let _ = thread.join();
                } else {
                    tracing::warn!("detaching stalled workstation video worker thread on drop");
                    drop(thread);
                }
            }
        }
    }
}

fn with_ready_feeds<S: WindowSource<Encoded = AccessUnit> + Send + 'static, R>(
    workers: &mut [FeedWorker<S>],
    f: impl FnOnce(&mut [Feed<S>]) -> R,
) -> R {
    let mut indices = Vec::with_capacity(workers.len());
    let mut feeds = Vec::with_capacity(workers.len());
    for (i, worker) in workers.iter_mut().enumerate() {
        if let Some(feed) = worker.feed.take() {
            indices.push(i);
            feeds.push(feed);
        }
    }
    let result = f(&mut feeds);
    for (i, feed) in indices.into_iter().zip(feeds) {
        workers[i].feed = Some(feed);
    }
    result
}

fn drain_worker_slots_until<S: WindowSource<Encoded = AccessUnit> + Send + 'static>(
    workers: &mut Vec<FeedWorker<S>>,
    deadline: Instant,
) -> Vec<Option<Feed<S>>> {
    // Signal every idle/advancing worker up front so they unwind in parallel
    // under one shared teardown deadline while preserving slot indices.
    for worker in workers.iter_mut() {
        drop(worker.req_tx.take());
    }
    workers
        .drain(..)
        .map(|worker| worker.into_feed_until(deadline))
        .collect()
}

/// Reconcile drained worker slots with `ids` and per-viewer sender lists in
/// lockstep. Any worker that missed teardown drops its own app ID and viewer
/// sender slot while surviving feeds keep their exact ID and encrypted sender
/// mapping. Returns `true` if any worker stalled or slot counts diverged.
fn collect_drained_slots<T, V, O>(
    slots: Vec<Option<T>>,
    out: &mut Vec<T>,
    ids: &mut Vec<u64>,
    members: &mut [(V, Vec<O>)],
) -> bool {
    let old_ids = std::mem::take(ids);
    let mut stalled = slots.len() != old_ids.len();
    let mut keep_indices = Vec::with_capacity(slots.len());
    for ((index, slot), id) in slots.into_iter().enumerate().zip(old_ids) {
        match slot {
            Some(feed) => {
                out.push(feed);
                ids.push(id);
                keep_indices.push(index);
            }
            None => {
                stalled = true;
            }
        }
    }
    if stalled {
        for (_, outputs) in members.iter_mut() {
            if outputs.is_empty() {
                continue;
            }
            let mut indexed: Vec<Option<O>> = outputs.drain(..).map(Some).collect();
            for &keep in &keep_indices {
                if let Some(sender) = indexed.get_mut(keep).and_then(Option::take) {
                    outputs.push(sender);
                }
            }
        }
    }
    stalled
}

fn drain_workers<S: WindowSource<Encoded = AccessUnit> + Send + 'static>(
    workers: &mut Vec<FeedWorker<S>>,
    out: &mut Vec<Feed<S>>,
    ids: &mut Vec<u64>,
    members: &mut [(Viewer, Vec<video::Sender>)],
) -> bool {
    let slots = drain_worker_slots_until(workers, Instant::now() + WORKER_TEARDOWN_TIMEOUT);
    collect_drained_slots(slots, out, ids, members)
}

fn retire_worker<S: WindowSource<Encoded = AccessUnit> + Send + 'static>(
    workers: &mut Vec<FeedWorker<S>>,
    ids: &mut Vec<u64>,
    members: &mut [(Viewer, Vec<video::Sender>)],
    index: usize,
) {
    if let Some(mut feed) = workers.remove(index).into_feed() {
        feed.retire();
    }
    ids.remove(index);
    for (_, outputs) in members {
        if index < outputs.len() {
            outputs.remove(index);
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct WorkerTickBatch {
    completed: Vec<usize>,
    failed: Vec<usize>,
}

impl WorkerTickBatch {
    fn collect<E>(
        len: usize,
        next_feed: usize,
        must_sync_workers: bool,
        mut poll_worker: impl FnMut(usize, bool) -> Option<Result<(bool, Duration), E>>,
        mut on_elapsed: impl FnMut(usize, Duration),
        mut on_error: impl FnMut(usize, E),
    ) -> Self {
        let mut batch = Self::default();
        for offset in 0..len {
            let i = (next_feed + offset) % len;
            let Some(result) = poll_worker(i, must_sync_workers) else {
                continue;
            };
            match result {
                Ok((ready, elapsed)) => {
                    on_elapsed(i, elapsed);
                    if ready {
                        batch.completed.push(i);
                        if !must_sync_workers {
                            break;
                        }
                    }
                }
                Err(error) => {
                    on_error(i, error);
                    batch.failed.push(i);
                    if !must_sync_workers {
                        break;
                    }
                }
            }
        }
        batch
    }
}

/// A window can fail on its own. The session goes on only while it is still isolated
/// and this member still attached.
fn session_healthy<D: ChildDesktop>(live: &mut Live<D>, m: &Attachment) -> bool {
    live.phase() == CoordinatorPhase::Active
        && live.recheck_isolation().is_ok()
        && live
            .workstation()
            .is_some_and(|s| s.validate_attachment(m).is_ok())
}

fn sort_retirement_indices(failed: &mut Vec<usize>) {
    failed.sort_unstable_by(|a, b| b.cmp(a));
    failed.dedup();
}

#[allow(clippy::too_many_arguments)]
fn serve_loop<
    D: ChildDesktop + Send + 'static,
    S: WindowSource<Encoded = AccessUnit> + Send + 'static,
>(
    engine: &Engine<D>,
    h: &Shared,
    m: Attachment,
    owner_grant: Option<&(dyn Fn() -> bool + Send + Sync)>,
    socket: ServerTransport,
    open: impl Fn(
        &mut Live<D>,
        butterpollo_session::workstation::supervisor::Application,
    ) -> Result<Feed<S>, Error>,
    incoming: mpsc::Receiver<Viewer>,
    viewers: &mut Audience,
    feeds: &mut Vec<Feed<S>>,
    ids: &mut Vec<u64>,
    browser: &mut Option<Receiver>,
    browser_feed: &mut Option<usize>,
    browser_member: &mut Option<Attachment>,
) -> Result<(), Error> {
    let m_pin = m.clone();
    let mut workers: Vec<FeedWorker<S>> = feeds.drain(..).map(FeedWorker::new).collect();
    let result = serve_loop_inner(
        engine,
        h,
        m,
        owner_grant,
        socket,
        open,
        incoming,
        viewers,
        &mut workers,
        ids,
        browser,
        browser_feed,
        browser_member,
    );
    // Unconditionally join all background feed workers and return every live
    // feed before returning, including on error paths. Any stalled worker's
    // app ID and viewer sender slot are retired in lockstep so handoff cannot
    // desync or panic.
    if drain_workers(&mut workers, feeds, ids, &mut viewers.members) {
        *browser = None;
        *browser_feed = None;
        *browser_member = None;
        engine.resources.services.publisher_pinned(&m_pin, ids);
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn serve_loop_inner<
    D: ChildDesktop + Send + 'static,
    S: WindowSource<Encoded = AccessUnit> + Send + 'static,
>(
    engine: &Engine<D>,
    h: &Shared,
    m: Attachment,
    owner_grant: Option<&(dyn Fn() -> bool + Send + Sync)>,
    socket: ServerTransport,
    open: impl Fn(
        &mut Live<D>,
        butterpollo_session::workstation::supervisor::Application,
    ) -> Result<Feed<S>, Error>,
    incoming: mpsc::Receiver<Viewer>,
    viewers: &mut Audience,
    workers: &mut Vec<FeedWorker<S>>,
    ids: &mut Vec<u64>,
    browser: &mut Option<Receiver>,
    browser_feed: &mut Option<usize>,
    browser_member: &mut Option<Attachment>,
) -> Result<(), Error> {
    let audience = &mut viewers.members;
    let mut connection = webauthn::Connection {
        keys: webauthn::Keys::new(h, &m),
        member: None,
    };
    let webauthn::Connection { keys, member } = &mut connection;
    let mut viewer = None;
    if m.role == Role::Control {
        let mut controller = engine
            .live
            .lock()
            .map_err(|_| Error::Unavailable)?
            .open_channels(&m, socket)?;
        controller.delegate_webauthn();
        *member = Some(controller);
    } else {
        viewer = Some(socket);
    }
    let start = viewers.started;
    let mut senders = Vec::<video::Sender>::new();
    let mut live_keys = Vec::<(u64, u64)>::new();
    let mut video_scratch = PacketScratch::default();
    let mut viewer_budget = ViewerBudget::new(Instant::now());
    let mut deferred_input: VecDeque<(Route, Vec<u8>)> = VecDeque::new();
    let mut pending_input_bind = false;
    let mut transfer = None;
    let mut clip_state: ClipboardLoopState = ClipboardLoopState::default();
    let mut first = true;
    let mut check = Instant::now();
    let mut next_feed = 0usize;
    while !h.stop.load(Ordering::Acquire)
        && !h.restart.load(Ordering::Acquire)
        && !h.work_access.disconnect_pending()
    {
        if first && start.elapsed() > FIRST_MESSAGE_TIMEOUT {
            return Err(Error::Stale);
        }
        // Drain ready incoming TLS records before advancing video feeds so
        // RWIP input and RWCL clipboard are never starved behind capture/encode.
        // Acquire engine.live once and reuse the guard for send_playback and
        // clipboard checks when the control poll returns None.
        let mut drained = false;
        let mut live = Some(engine.live.lock().map_err(|_| Error::Unavailable)?);
        for burst_idx in 0..MAX_CONTROL_BURST {
            if h.stop.load(Ordering::Acquire)
                || h.restart.load(Ordering::Acquire)
                || h.work_access.disconnect_pending()
            {
                break;
            }
            if live.is_none() {
                live = Some(engine.live.lock().map_err(|_| Error::Unavailable)?);
            }
            let live_ref = live.as_mut().expect("live guard acquired");
            if !live_ref
                .workstation()
                .is_some_and(|s| s.validate_attachment(&m).is_ok())
            {
                if let Some(member) = member.as_mut() {
                    keys.stop(member.transport(), CancelReason::Disconnected)?;
                }
                return Err(Error::Denied);
            }
            let (socket, clip, event) = if let Some(member) = member.as_mut() {
                if burst_idx == 0 {
                    keys.poll(live_ref, &m, member.transport())?;
                }
                let clip = member.clipboard_link();
                clip_state.sync_link(clip);
                if let Some(link) = clip
                    && clip_state.cached_destination.is_none()
                {
                    // Binding and paste already sampled the worker. Keep the
                    // same expectation through partial reads. A later local
                    // change invalidates the paste at the worker.
                    clip_state.cached_destination = live_ref.clipboard_destination(&m, link).ok();
                }
                let destination = clip_state.cached_destination;
                live_keys.clear();
                live_keys.extend(senders.iter().map(video::Sender::window_key));
                let mut targets = Vec::with_capacity(senders.len().min(workers.len()));
                for (sender, worker) in senders.iter_mut().zip(workers.iter_mut()) {
                    if let Some(feed) = worker.feed_mut() {
                        targets.push((sender, feed));
                    }
                }
                // Replay any deferred RWIP packets in strict FIFO order as soon
                // as their pinned feed returns from background video advance.
                while deferred_input.front().is_some()
                    && live_ref.input_target_ready(member, &targets)
                {
                    let Some((route, record)) = deferred_input.pop_front() else {
                        break;
                    };
                    match live_ref.deliver_deferred_input(member, &mut targets, &route, &record) {
                        Ok(Some(Event::Stopped(stopped)))
                            if stopped.service() == Service::Input =>
                        {
                            deferred_input.clear();
                            drained = true;
                            break;
                        }
                        Ok(Some(_)) => {
                            drained = true;
                            first = false;
                            engine.activity(&m);
                        }
                        Ok(None) => {}
                        Err(error) => {
                            tracing::debug!(?error, "deferred workstation input ended session");
                            let _ = keys.stop(member.transport(), CancelReason::IsolationLost);
                            return Err(error);
                        }
                    }
                }
                if pending_input_bind {
                    break;
                }
                let poll = match live_ref.serve_channels_windows_with_live(
                    member,
                    &mut targets,
                    &live_keys,
                    destination,
                    false,
                ) {
                    Ok(poll) => poll,
                    Err(error) => {
                        tracing::debug!(?error, "workstation channels poll ended session");
                        let _ = keys.stop(member.transport(), CancelReason::IsolationLost);
                        return Err(error);
                    }
                };
                let event = match poll {
                    None => None,
                    Some(ChannelPoll::DeferredInput { route, record }) => {
                        deferred_input.push_back((route, record));
                        drained = true;
                        first = false;
                        engine.activity(&m);
                        if deferred_input.len() >= MAX_DEFERRED_INPUT {
                            break;
                        }
                        continue;
                    }
                    Some(ChannelPoll::DeferredInputBind) => {
                        pending_input_bind = true;
                        #[cfg(feature = "test-support")]
                        engine.resources.services.test_input_bind_deferred();
                        drained = true;
                        first = false;
                        engine.activity(&m);
                        break;
                    }
                    Some(ChannelPoll::Event(event)) => Some(event),
                };
                if matches!(
                    &event,
                    Some(Event::Stopped(route)) if route.service() == Service::WebAuthn
                ) {
                    keys.peer_stopped();
                }
                if matches!(
                    &event,
                    Some(Event::Stopped(route)) if route.service() == Service::Input
                ) {
                    deferred_input.clear();
                }
                let clip = member.clipboard_link();
                let clip_event = match event.as_ref() {
                    Some(Event::Bound(route)) if route.service() == Service::Clipboard => {
                        Some(ClipboardEvent::Bound)
                    }
                    Some(Event::Received(route)) if route.service() == Service::Clipboard => {
                        Some(ClipboardEvent::Received)
                    }
                    Some(Event::Stopped(route)) if route.service() == Service::Clipboard => {
                        Some(ClipboardEvent::Stopped)
                    }
                    _ => None,
                };
                clip_state.on_event(clip_event, clip);
                (member.transport(), clip, event)
            } else {
                let socket = viewer.as_mut().ok_or(Error::Stale)?;
                if check.elapsed() >= Duration::from_millis(500) {
                    live_ref.recheck_isolation().map_err(|_| Error::Denied)?;
                    check = Instant::now();
                }
                let event = socket.receive_if_ready()?.map(Event::Other);
                (socket, None, event)
            };
            let Some(event) = event else {
                // Keep `live` held so send_playback and clipboard share this lock.
                break;
            };
            drained = true;
            first = false;
            engine.activity(&m);
            let mut stop_burst = false;
            if let Event::Other(bytes) = event {
                match (bytes.get(..4), bytes.get(5)) {
                    (Some(b"RWBN"), Some(10)) if m.role == Role::Control => {
                        keys.bind(engine, live_ref, &m, socket)?;
                        stop_burst = true;
                    }
                    (Some(b"RWWA"), _) if m.role == Role::Control => {
                        keys.receive(live_ref, &m, socket, &bytes)?;
                        stop_burst = true;
                    }
                    (Some(b"RWBN"), Some(5 | 6)) => {
                        // A layout revision may follow a launch, close or transfer.
                        // Preserve exact existing leases and acquire only new ones.
                        // Never reassign the previous window's live input channel.
                        if socket.route(Service::Input).is_some() {
                            return Err(Error::Conflict);
                        }
                        deferred_input.clear();
                        pending_input_bind = false;
                        // Drop engine.live before joining background feed workers.
                        drop(live.take());
                        let mut feeds = Vec::with_capacity(workers.len());
                        let stalled = drain_workers(workers, &mut feeds, ids, audience);
                        if stalled {
                            *browser = None;
                            *browser_feed = None;
                            *browser_member = None;
                        }
                        let (_, apps) = engine.windows(&m).ok_or(Error::Denied)?;
                        let next = apps.iter().map(|app| app.id).collect::<Vec<_>>();
                        if next != *ids {
                            let mut re_live = engine.live.lock().map_err(|_| Error::Unavailable)?;
                            if !re_live
                                .workstation()
                                .is_some_and(|s| s.validate_attachment(&m).is_ok())
                            {
                                return Err(Error::Denied);
                            }
                            let mut refused = None;
                            let mut retained = std::mem::take(ids)
                                .into_iter()
                                .zip(std::mem::take(&mut feeds))
                                .collect::<std::collections::BTreeMap<_, _>>();
                            let mut opened = Vec::with_capacity(next.len());
                            for app in apps {
                                let feed = match retained.remove(&app.id) {
                                    Some(feed) => Ok(feed),
                                    None => open(&mut re_live, app),
                                };
                                match feed {
                                    Ok(feed) => {
                                        feeds.push(feed);
                                        opened.push(app.id);
                                    }
                                    // A window can close or change while it is opened. The
                                    // next layout tries again.
                                    Err(error) => {
                                        tracing::debug!(
                                            app_id = app.id,
                                            ?error,
                                            "workstation window did not open"
                                        );
                                        if !session_healthy(&mut re_live, &m) {
                                            return Err(error);
                                        }
                                        refused = Some(error);
                                    }
                                }
                            }
                            drop(re_live);
                            if feeds.is_empty()
                                && let Some(error) = refused
                            {
                                return Err(error);
                            }
                            let removed_any = !retained.is_empty();
                            for mut retired in retained.into_values() {
                                retired.retire();
                            }
                            if removed_any || !senders.is_empty() || stalled {
                                // A viewer must explicitly subscribe to the new layout.
                                audience.clear();
                                *browser = None;
                                *browser_feed = None;
                                *browser_member = None;
                            }
                            *ids = opened;
                            if let Some(p) = engine
                                .publisher
                                .lock()
                                .map_err(|_| Error::Unavailable)?
                                .as_mut()
                                && p.owner == m
                            {
                                p.apps.clone_from(&*ids);
                            }
                        } else if stalled {
                            // A stalled worker was retired and the new layout already matches
                            // the surviving feeds; drop viewers so they resubscribe cleanly
                            // to the updated track indices and sync publisher state.
                            audience.clear();
                            if let Some(p) = engine
                                .publisher
                                .lock()
                                .map_err(|_| Error::Unavailable)?
                                .as_mut()
                                && p.owner == m
                            {
                                p.apps.clone_from(&*ids);
                            }
                        }
                        let mut tracks = feeds.iter_mut().collect::<Vec<_>>();
                        senders = socket
                            .respond(|tls, r, send| {
                                video::subscribe_tls_unlocked(
                                    &*engine.live,
                                    &m,
                                    tls,
                                    r,
                                    &mut tracks,
                                    send,
                                )
                            })
                            .map_err(|_| Error::Denied)?;
                        workers.extend(feeds.drain(..).map(FeedWorker::new));
                        engine.resources.services.publisher_pinned(&m, ids);
                        next_feed = 0;
                        break;
                    }
                    (Some(b"RWBN"), Some(7 | 8 | 11)) if m.role == Role::Control => {
                        if transfer.is_some() {
                            return Err(Error::Conflict);
                        }
                        let download = bytes.get(6) == Some(&1);
                        let offer = clip.filter(|_| bytes[5] == 7).and_then(|link| {
                            let pending = if download {
                                live_ref.pending_download(&m, link)
                            } else {
                                live_ref.pending_upload(&m, link)
                            };
                            pending.map(|(offer, index)| service::Offer { link, offer, index })
                        });
                        let selected = engine
                            .resources
                            .services
                            .file(&m, offer, bytes[5], download);
                        let begun = socket.respond(|tls, r, send| match selected {
                            Some(FileRequest::Begin(begin)) if Some(begin.0.link) == clip => {
                                let (offer, target) = *begin;
                                live_ref
                                    .begin_file_tls(&m, offer, target, tls, r, |reply| send(reply))
                                    .map(|link| (None, link))
                            }
                            Some(FileRequest::Direct(selection)) => {
                                let (file, destination, direction, target) = *selection;
                                let approval = match live_ref.approve_share_transfer(
                                    file.share,
                                    destination,
                                    direction,
                                ) {
                                    Ok(approval) => approval,
                                    Err(error) => {
                                        // Only an authenticated request gets a refusal.
                                        tls.receive(&m.workspace_token(), m.generation, r)?;
                                        return Err(error);
                                    }
                                };
                                live_ref
                                    .begin_direct_file_tls(
                                        &m,
                                        file,
                                        approval,
                                        target,
                                        tls,
                                        r,
                                        |reply| send(reply),
                                    )
                                    .map(|link| (None, link))
                            }
                            Some(FileRequest::Resume(retained)) => live_ref
                                .resume_selected_file_tls(&m, &retained, tls, r, |reply| {
                                    send(reply)
                                })
                                .map(|(prior, link)| (Some(prior), link)),
                            _ => {
                                tls.receive(&m.workspace_token(), m.generation, r)?;
                                Err(service::Error::Denied)
                            }
                        });
                        let Ok((prior, link)) = begun else {
                            // The refusal has been sent and nothing was started, so only the
                            // transfer ends. `respond` closes the socket on any other failure.
                            if socket.connection_id().strong_count() == 0
                                || live_ref.recheck_isolation().is_err()
                                || !live_ref
                                    .workstation()
                                    .is_some_and(|s| s.validate_attachment(&m).is_ok())
                            {
                                return Err(Error::Denied);
                            }
                            break;
                        };
                        let lifetime = live_ref.file_lifetime(link).ok_or(Error::Denied)?;
                        if engine
                            .resources
                            .services
                            .file_bound(&m, prior, link, lifetime)
                            .is_err()
                        {
                            let _ = live_ref.cancel_file(&m, link);
                            return Err(Error::Unavailable);
                        }
                        transfer = Some((link, download));
                        if download {
                            send_chunk(live_ref, &m, socket, link)?
                        }
                        stop_burst = true;
                    }
                    (Some(b"RWFC"), _) if m.role == Role::Control => {
                        let connection = socket.connection_id();
                        socket.handle_file_cancel(&bytes, |stream| {
                            if let Some(link) = live_ref
                                .cancel_file_tls(&m, connection, stream)
                                .map_err(|_| Error::Denied)?
                            {
                                engine
                                    .resources
                                    .services
                                    .file_cancelled(&m, link)
                                    .map_err(|_| Error::Unavailable)?;
                                transfer.take_if(|(current, _)| *current == link);
                            }
                            Ok(())
                        })?;
                        stop_burst = true;
                    }
                    (Some(b"RWFT"), _) if m.role == Role::Control => {
                        let (link, download) = transfer.ok_or(Error::Denied)?;
                        match live_ref
                            .receive_file(&m, link, &bytes)
                            .map_err(|_| Error::Denied)?
                        {
                            service::Reply::Acknowledged if download => {
                                send_chunk(live_ref, &m, socket, link)?
                            }
                            service::Reply::Ack(ack) => socket.send(&ack)?,
                            service::Reply::Committed { confirmation, file } => {
                                let response = if let Some(file) = file {
                                    let policy = live_ref.share_policy().map(|p| p.0);
                                    drop(live.take());
                                    let services = &engine.resources.services;
                                    let staged = services.stage_upload(&m, link, file);
                                    let mut guard =
                                        engine.live.lock().map_err(|_| Error::Unavailable)?;
                                    check_transfer(&mut guard, &m, policy)?;
                                    let reply = if staged.and_then(|complete| complete()).is_ok() {
                                        confirmation.committed()
                                    } else {
                                        // A clipboard replacement or destination conflict
                                        // retires only this upload. Never acknowledge a
                                        // rolled-back file as successfully published.
                                        services
                                            .file_cancelled(&m, link)
                                            .map_err(|_| Error::Unavailable)?;
                                        confirmation.publication_failed()
                                    };
                                    live = Some(guard);
                                    reply
                                } else if download {
                                    engine
                                        .resources
                                        .services
                                        .downloaded(&m, link)
                                        .map_err(|_| Error::Unavailable)?;
                                    confirmation.committed()
                                } else {
                                    return Err(Error::Denied);
                                }
                                .map_err(|_| Error::Unavailable)?;
                                transfer = None;
                                socket.send(&response)?;
                                stop_burst = true;
                            }
                            _ => return Err(Error::Invalid),
                        }
                    }
                    _ => return Err(Error::Denied),
                }
            }
            if stop_burst {
                break;
            }
        }
        if h.stop.load(Ordering::Acquire)
            || h.restart.load(Ordering::Acquire)
            || h.work_access.disconnect_pending()
        {
            break;
        }
        // Pump playback, throttled clipboard change checks, and clipboard flush,
        // reusing the live lock acquired for the control poll whenever possible.
        let mut clip_progressed = false;
        {
            let mut live_guard = match live.take() {
                Some(guard) => guard,
                None => engine.live.lock().map_err(|_| Error::Unavailable)?,
            };
            if !live_guard
                .workstation()
                .is_some_and(|s| s.validate_attachment(&m).is_ok())
            {
                if let Some(member) = member.as_mut() {
                    keys.stop(member.transport(), CancelReason::Disconnected)?;
                }
                return Err(Error::Denied);
            }
            if let Some(member) = member.as_mut() {
                if let Some(route) = member.transport().route(Service::Playback).cloned() {
                    live_guard.send_playback(member, &route)?;
                }
                let clip = member.clipboard_link();
                clip_state.sync_link(clip);
                if let Some(link) = clip
                    && let Some(route) = member.transport().route(Service::Clipboard).cloned()
                {
                    if clip_state.poll_due(Instant::now()) {
                        if clip_state.cached_destination.is_none() {
                            clip_state.cached_destination =
                                live_guard.clipboard_destination(&m, link).ok();
                        }
                        drop(live_guard);
                        let status = engine.resources.services.clipboard_status(&m);
                        live_guard = engine.live.lock().map_err(|_| Error::Unavailable)?;
                        if !live_guard
                            .workstation()
                            .is_some_and(|s| s.validate_attachment(&m).is_ok())
                            || member.clipboard_link() != Some(link)
                            || live_guard.clipboard_destination(&m, link).is_err()
                        {
                            return Err(Error::Stale);
                        }
                        if let Some((revision, format)) = status {
                            if let Some(format) =
                                clip_state.sampled(Instant::now(), revision, format)
                                && live_guard.can_offer_clipboard(&m, link, format)
                            {
                                let available = if format == clipboard::Format::Files {
                                    let policy = live_guard.share_policy().map(|p| p.0);
                                    drop(live_guard);
                                    let prepared =
                                        engine.resources.services.stage_clipboard(&m, revision);
                                    live_guard =
                                        engine.live.lock().map_err(|_| Error::Unavailable)?;
                                    check_transfer(&mut live_guard, &m, policy)?;
                                    prepared.and_then(|complete| complete()).is_ok()
                                } else {
                                    true
                                };
                                if available && member.clipboard_link() == Some(link) {
                                    let sent = if route.interleaved() {
                                        live_guard.queue_clipboard(member, &route, revision, format)
                                    } else {
                                        live_guard.send_clipboard(member, &route, revision, format)
                                    };
                                    match sent {
                                        Ok(()) if route.interleaved() => {
                                            clip_state.copy_pending = Some(link);
                                        }
                                        Ok(()) | Err(Error::Conflict) => {}
                                        Err(error) => return Err(error),
                                    }
                                }
                            }
                        } else {
                            clip_state.note_poll_attempt(Instant::now());
                        }
                    }
                    if clip_state.pending_for(link) && live_guard.flush_clipboard(member, &route)? {
                        clip_state.copy_pending = None;
                        clip_progressed = true;
                    }
                } else {
                    clip_state.sync_link(None);
                }
            }
        }
        // `engine.live` is unlocked here; safe to wait on background workers
        // when required for deferred input bind or bounded deferred RWIP drain.
        audience.extend(incoming.try_iter().map(|viewer| (viewer, Vec::new())));
        let must_sync_workers = pending_input_bind || deferred_input.len() >= MAX_DEFERRED_INPUT;
        let mut video_work = false;
        let len = workers.len().min(senders.len());
        let mut tick = WorkerTickBatch::collect(
            len,
            next_feed,
            must_sync_workers,
            |i, must_sync| {
                if must_sync && workers[i].is_advancing() {
                    workers[i].finish_advance()
                } else {
                    workers[i].poll_advance()
                }
            },
            |i, elapsed| {
                if tracing::enabled!(tracing::Level::DEBUG) && elapsed >= Duration::from_millis(100)
                {
                    tracing::debug!(feed = i, ?elapsed, "slow workstation video advance");
                }
            },
            |i, error| {
                let reason = match error {
                    CoordinatorError::Provider(_) => "provider",
                    CoordinatorError::CleanupFailed(_) => "cleanup",
                    CoordinatorError::Isolation(_) => "isolation",
                    CoordinatorError::Policy(_) => "policy",
                    _ => "session",
                };
                tracing::debug!(
                    feed = i,
                    app_id = ids[i],
                    reason,
                    "workstation feed advance failed"
                );
            },
        );
        if tick.completed.is_empty()
            && tick.failed.is_empty()
            && !workers.iter().any(FeedWorker::is_advancing)
        {
            with_ready_feeds(workers, |ready_feeds| {
                audience.retain_mut(|(viewer, outputs)| {
                    viewer.poll(&*engine.live, ready_feeds, outputs).is_ok()
                });
            });
        }
        for i in tick.completed {
            if h.stop.load(Ordering::Acquire)
                || h.restart.load(Ordering::Acquire)
                || h.work_access.disconnect_pending()
            {
                break;
            }
            let services = &engine.resources.services;
            let browser_index = if m.role == Role::Control && !ids.is_empty() {
                browser_track(ids, services.browser_video_app())
            } else {
                None
            };
            if browser_index != *browser_feed {
                *browser = None;
                *browser_member = None;
                *browser_feed = browser_index;
            }
            if browser_index == Some(i) && browser.is_some() {
                {
                    let live = engine.live.lock().map_err(|_| Error::Unavailable)?;
                    if !live
                        .workstation()
                        .is_some_and(|s| s.validate_attachment(&m).is_ok())
                    {
                        if let Some(member) = member.as_mut() {
                            keys.stop(member.transport(), CancelReason::Disconnected)?;
                        }
                        return Err(Error::Denied);
                    }
                }
                if let Some(receiver) = browser.as_mut()
                    && let Some(feed) = workers[i].feed_mut()
                {
                    let mut key = false;
                    let delivered =
                        feed.deliver_unlocked(&*engine.live, receiver, |owner, _, unit| {
                            key = services.browser_video(owner, ids[i], unit);
                            true
                        });
                    match delivered {
                        Ok(_) => {
                            if key {
                                feed.request_keyframe();
                            }
                        }
                        Err(_) => {
                            // Revoking/replacing one browser viewer must
                            // not retire the shared native feed.
                            *browser = None;
                            *browser_member = None;
                        }
                    }
                }
            }
            let ts = (start.elapsed().as_micros() * 90 / 1000) as u32;
            let auth_gate = VideoAuthGate::snapshot(engine.auth_epoch.as_ref(), owner_grant);
            {
                let live = engine.live.lock().map_err(|_| Error::Unavailable)?;
                if !live
                    .workstation()
                    .is_some_and(|s| s.validate_attachment(&m).is_ok())
                {
                    if let Some(member) = member.as_mut() {
                        keys.stop(member.transport(), CancelReason::Disconnected)?;
                    }
                    return Err(Error::Denied);
                }
            }
            let main_staged = match workers[i].feed_mut() {
                Some(feed) => stage_video_packets_unlocked(
                    feed,
                    &*engine.live,
                    &mut senders[i],
                    ts,
                    &mut video_scratch,
                ),
                None => Ok(None),
            };
            match main_staged {
                Ok(Some((owner, track))) => {
                    let socket = if let Some(member) = member.as_mut() {
                        member.transport()
                    } else {
                        viewer.as_mut().ok_or(Error::Stale)?
                    };
                    let deadline = Instant::now() + VIDEO_PICTURE_SEND_BUDGET;
                    let still_authorized = || {
                        if h.stop.load(Ordering::Acquire)
                            || h.restart.load(Ordering::Acquire)
                            || h.work_access.disconnect_pending()
                        {
                            return false;
                        }
                        auth_gate.allow(|| {
                            engine
                                .live
                                .lock()
                                .is_ok_and(|live| live.allows_video_packet(&m, track))
                        })
                    };
                    let delivered = deliver_staged_video(
                        services.as_ref(),
                        still_authorized,
                        &m,
                        &owner,
                        track,
                        video_scratch.as_slice(),
                        deadline,
                        |record, limit| socket.send_until(record, limit),
                    );
                    video_scratch.clear();
                    if let Err(error) = delivered {
                        if let Some(member) = member.as_mut() {
                            let _ = keys.stop(member.transport(), CancelReason::Disconnected);
                        }
                        return Err(error);
                    }
                    video_work = true;
                    next_feed = (i + 1) % len;
                }
                Ok(None) => {
                    video_work = true;
                    next_feed = (i + 1) % len;
                }
                Err(error) => {
                    tracing::debug!(
                        feed = i,
                        app_id = ids[i],
                        ?error,
                        "workstation video packet staging failed"
                    );
                    let live = engine.live.lock().map_err(|_| Error::Unavailable)?;
                    if !live
                        .workstation()
                        .is_some_and(|s| s.validate_attachment(&m).is_ok())
                    {
                        if let Some(member) = member.as_mut() {
                            keys.stop(member.transport(), CancelReason::Disconnected)?;
                        }
                        return Err(Error::Denied);
                    }
                    tick.failed.push(i);
                    // The window is retired below for the viewers too.
                    continue;
                }
            }
            // Viewers come after the owner and share a small allowance, so a slow
            // viewer can't set the owner's pace.
            let relay = ViewerRelay {
                live: &engine.live,
                auth_epoch: engine.auth_epoch.as_ref(),
                owner_grant,
                h,
                services: services.as_ref(),
                publisher: &m,
            };
            if let Some(feed) = workers[i].feed_mut()
                && let Err(error) = relay.deliver(
                    audience,
                    feed,
                    i,
                    ts,
                    &mut video_scratch,
                    Some(&mut viewer_budget),
                )
            {
                if let Some(member) = member.as_mut() {
                    keys.stop(member.transport(), CancelReason::Disconnected)?;
                }
                return Err(error);
            }
        }
        if !tick.failed.is_empty() {
            // Only terminate mTLS on verified loss of session isolation or
            // attachment; a single-window capture error retires only that
            // track while keeping RWIP/RWCL and healthy sibling tracks up.
            let healthy = {
                let mut live = engine.live.lock().map_err(|_| Error::Unavailable)?;
                session_healthy(&mut live, &m)
            };
            if !healthy {
                if let Some(member) = member.as_mut() {
                    let _ = keys.stop(member.transport(), CancelReason::IsolationLost);
                }
                return Err(Error::Unavailable);
            }
            sort_retirement_indices(&mut tick.failed);
            let mut last_retired = 0usize;
            for i in tick.failed {
                let retired_key = senders[i].window_key();
                if should_clear_deferred_input(
                    member.as_ref().and_then(|m| m.input_window()),
                    retired_key,
                ) {
                    deferred_input.clear();
                }
                retire_worker(workers, ids, audience, i);
                senders.remove(i);
                last_retired = i;
            }
            engine.bump_auth_epoch();
            engine.resources.services.publisher_pinned(&m, ids);
            *browser = None;
            *browser_member = None;
            if let Some(p) = engine
                .publisher
                .lock()
                .map_err(|_| Error::Unavailable)?
                .as_mut()
                && p.owner == m
            {
                p.apps.clone_from(&*ids);
            }
            next_feed = if workers.is_empty() {
                0
            } else {
                last_retired % workers.len()
            };
            video_work = true;
        }
        // Input may only bind to a picture this viewer has received. The sync above
        // can finish a newer one, so bind once it is sent and failed tracks are gone.
        if pending_input_bind
            && !workers.iter().any(FeedWorker::is_advancing)
            && !h.stop.load(Ordering::Acquire)
            && !h.restart.load(Ordering::Acquire)
            && !h.work_access.disconnect_pending()
        {
            if let Some(member) = member.as_mut() {
                let mut live = engine.live.lock().map_err(|_| Error::Unavailable)?;
                if !live
                    .workstation()
                    .is_some_and(|s| s.validate_attachment(&m).is_ok())
                {
                    keys.stop(member.transport(), CancelReason::Disconnected)?;
                    return Err(Error::Denied);
                }
                let mut targets = Vec::with_capacity(senders.len().min(workers.len()));
                for (sender, worker) in senders.iter_mut().zip(workers.iter_mut()) {
                    if let Some(feed) = worker.feed_mut() {
                        targets.push((sender, feed));
                    }
                }
                if let Err(error) = live.complete_deferred_input_bind(member, &mut targets) {
                    let _ = keys.stop(member.transport(), CancelReason::IsolationLost);
                    return Err(error);
                }
            }
            pending_input_bind = false;
        }
        // The host can stop input on its own, for example when the child loses
        // focus. Records still queued for that window can't be delivered to
        // another one and must not hold back every capture.
        if member
            .as_ref()
            .is_some_and(|member| member.input_window().is_none())
        {
            deferred_input.clear();
        }
        // Start background advance on ready workers without blocking the loop.
        // Only pause `start_advance` while an unsubscribed viewer is due for a
        // subscribe poll; a silent viewer backs off instead of freezing video.
        let now = Instant::now();
        let waiting_viewer = audience
            .iter()
            .any(|(viewer, outputs)| outputs.is_empty() && viewer.wants_sync(now));
        if !waiting_viewer && !pending_input_bind && deferred_input.is_empty() {
            let len = workers.len().min(senders.len());
            let services = &engine.resources.services;
            let browser_index = if m.role == Role::Control && !ids.is_empty() {
                browser_track(ids, services.browser_video_app())
            } else {
                None
            };
            if browser_index != *browser_feed {
                *browser = None;
                *browser_member = None;
                *browser_feed = browser_index;
            }
            for offset in 0..len {
                if h.stop.load(Ordering::Acquire)
                    || h.restart.load(Ordering::Acquire)
                    || h.work_access.disconnect_pending()
                {
                    break;
                }
                let i = (next_feed + offset) % len;
                if workers[i].is_advancing() {
                    continue;
                }
                if browser_index == Some(i) {
                    if !services.browser_pending(&m) {
                        *browser = None;
                        *browser_member = None;
                    } else {
                        let subscriber = services.browser_viewer_member(&m);
                        if subscriber.is_none() {
                            *browser = None;
                            *browser_member = None;
                        } else if *browser_member != subscriber {
                            *browser = None;
                            *browser_member = subscriber.clone();
                        }
                        if browser.is_none()
                            && let Some(subscriber) = subscriber
                            && let Some(feed) = workers[i].feed_mut()
                        {
                            let mut live = engine.live.lock().map_err(|_| Error::Unavailable)?;
                            if !live
                                .workstation()
                                .is_some_and(|s| s.validate_attachment(&m).is_ok())
                            {
                                if let Some(member) = member.as_mut() {
                                    keys.stop(member.transport(), CancelReason::Disconnected)?;
                                }
                                return Err(Error::Denied);
                            }
                            match feed.subscribe(&mut *live, &subscriber) {
                                Ok(sub) => *browser = Some(sub),
                                Err(_) => {
                                    *browser = None;
                                    *browser_member = None;
                                }
                            }
                        }
                    }
                }
                if workers[i].start_advance(&engine.live).is_err() {
                    if let Some(member) = member.as_mut() {
                        let _ = keys.stop(member.transport(), CancelReason::Disconnected);
                    }
                    return Err(Error::Unavailable);
                }
            }
        }
        let has_active_rt = member.as_mut().is_some_and(|member| {
            let t = member.transport();
            t.route(Service::Playback).is_some() || t.route(Service::Input).is_some()
        });
        let any_advancing = workers.iter().any(FeedWorker::is_advancing);
        if !drained && !video_work && !clip_progressed {
            butterpollo_win_graphics::timing::wait(if has_active_rt || any_advancing {
                Duration::from_millis(1)
            } else {
                Duration::from_millis(3)
            });
        }
    }
    if let Some(member) = member.as_mut() {
        keys.stop(member.transport(), CancelReason::Disconnected)?;
    }
    Ok(())
}
fn send_chunk<D: ChildDesktop>(
    live: &mut Live<D>,
    m: &Attachment,
    socket: &mut ServerTransport,
    link: service::Link,
) -> Result<(), Error> {
    match live.download_file_chunk(m, link) {
        Ok(bytes) => socket.send(&bytes),
        Err(service::Error::Conflict) => Ok(()), // Waiting for the peer's Finish.
        Err(_) => Err(Error::Unavailable),
    }
}

/// Test-only client uses an independently pinned root and sends a real
/// binding. A refusal must authenticate under the expected ticket exporter.
#[cfg(feature = "test-support")]
pub fn loopback_test(
    h: &Shared,
    ticket: &rubylight_native_api::workstation::AttachmentTicket,
) -> anyhow::Result<()> {
    let stranger = butterpollo_crypto::crypto::Identity::generate()?;
    anyhow::ensure!(try_binding(h, ticket, &stranger, work_bind::ALPN).is_err());
    anyhow::ensure!(try_binding(h, ticket, &h.identity, b"http/1.1").is_err());
    try_binding(h, ticket, &h.identity, work_bind::ALPN)
}

#[cfg(feature = "test-support")]
fn try_binding(
    h: &Shared,
    ticket: &rubylight_native_api::workstation::AttachmentTicket,
    client: &butterpollo_crypto::crypto::Identity,
    alpn: &[u8],
) -> anyhow::Result<()> {
    use rubylight_wire::{work_audio, work_bind::transport::ClientTransport};
    use rustls::{
        ClientConfig, ClientConnection,
        pki_types::{CertificateDer, ServerName},
    };
    let der = CertificateDer::from(h.identity.der.clone());
    let mut roots = rustls::RootCertStore::empty();
    roots.add(der.clone())?;
    let key = rustls_pemfile::private_key(&mut client.private_pem.as_bytes())?.unwrap();
    let mut cfg =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_root_certificates(roots)
            .with_client_auth_cert(vec![CertificateDer::from(client.der.clone())], key)?;
    cfg.resumption = rustls::client::Resumption::disabled();
    cfg.alpn_protocols = vec![alpn.to_vec()];
    let mut tls = ClientConnection::new(Arc::new(cfg), ServerName::try_from("localhost")?)?;
    let mut tcp = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, ticket.work_port))?;
    tcp.set_read_timeout(Some(Duration::from_secs(5)))?;
    tcp.set_write_timeout(Some(Duration::from_secs(5)))?;
    while tls.is_handshaking() {
        tls.complete_io(&mut tcp)?;
    }
    anyhow::ensure!(
        tls.alpn_protocol() == Some(work_bind::ALPN)
            && tls.protocol_version() == Some(rustls::ProtocolVersion::TLSv1_3)
    );
    let mut client = ClientTransport::new(
        StreamOwned::new(tls, tcp),
        &h.identity.der,
        &ticket.attachment_token,
        ticket.generation,
        Duration::from_secs(5),
    )
    .unwrap();
    let (pending, body) = client
        .binding()
        .unwrap()
        .begin(work_bind::Request::Audio(work_audio::Request {
            challenge: [9; 16],
            direction: work_audio::Direction::Microphone,
        }))
        .unwrap();
    client
        .send(&body)
        .map_err(|_| anyhow::anyhow!("Work binding send failed"))?;
    let reply = client
        .receive()
        .map_err(|_| anyhow::anyhow!("Work binding reply failed"))?;
    anyhow::ensure!(matches!(
        client.binding().unwrap().finish(pending, &reply),
        Err(Error::Denied)
    ));
    client.close();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::{
        recovery::{Mutation, Outcome, Recovery},
        worker::{self, Action, Inventory, Services},
    };
    use butterpollo_session::workstation::{
        AccessPath, ClipboardBoundary, DeviceBoundary, Effects, InputBoundary, IsolationEvidence,
        LockPolicy, MediaBoundary, Permissions, PresentationId, SessionEvidence, SessionIdentity,
        Workstation,
        provider::{ProviderFrame, ProviderSession},
    };
    use std::sync::atomic::AtomicBool;

    #[test]
    fn browser_video_only_uses_the_granted_track() {
        let ids = [45, 93, 12];
        assert_eq!(super::browser_track(&ids, None), None);
        assert_eq!(super::browser_track(&ids, Some(99)), None);
        assert_eq!(super::browser_track(&[0, 3], Some(0)), None);
        assert_eq!(super::browser_track(&ids, Some(12)), Some(2));
        assert_eq!(super::browser_track(&[12, 45, 93], Some(12)), Some(0));
    }

    struct EmitStub;

    impl Recovery for EmitStub {
        fn restore_if_owned(&self, _: &Mutation) -> anyhow::Result<Outcome> {
            Ok(Outcome::AlreadyReleased)
        }
    }

    impl Services for EmitStub {
        fn interrupt(&self) {}
        fn approved(&self) -> Option<butterpollo_session::workstation::catalog::Approved> {
            Some(Default::default())
        }
        fn observe(&self, _: &ProviderSession) -> worker::Result<IsolationEvidence> {
            unreachable!()
        }
        fn first_frame(
            &self,
            _: &ProviderSession,
            _: PresentationId,
        ) -> worker::Result<ProviderFrame> {
            unreachable!()
        }
        fn effects(&self, _: u64, _: Effects) -> worker::Result<()> {
            Ok(())
        }
        fn shutdown(&self, _: u64) -> worker::Result<()> {
            Ok(())
        }
        fn inventory(&self, _: &ProviderSession) -> worker::Result<Inventory> {
            Ok(Inventory::default())
        }
        fn plan(&self, _: u64, _: &Action) -> worker::Result<Vec<Mutation>> {
            Ok(vec![])
        }
        fn execute(
            &self,
            _: &ProviderSession,
            _: &Action,
            _: &dyn Fn() -> bool,
        ) -> worker::Result<()> {
            Ok(())
        }
        fn emit(
            &self,
            m: &Attachment,
            track: (u64, u64),
            packets: &[Vec<u8>],
            send: &mut dyn FnMut(&[u8]) -> bool,
        ) -> bool {
            if packets.is_empty() {
                return false;
            }
            for packet in packets {
                let Ok(record) = work_bind::video_record(m.generation, track, packet) else {
                    return false;
                };
                if !send(&record) {
                    return false;
                }
            }
            true
        }
    }

    fn test_attachment() -> Attachment {
        let pres = PresentationId::new();
        let mut ws = Workstation::start(
            IsolationEvidence {
                sample: 1,
                session: SessionEvidence {
                    target: SessionIdentity {
                        provider: "test".into(),
                        session_id: 2,
                        account: "test".into(),
                        logon_id: 3,
                        desktop: "default".into(),
                        worker_pid: 4,
                        worker_created: 5,
                    },
                    console_session_id: 1,
                    console_account: "test".into(),
                    target_active: true,
                    console_active: true,
                },
                media: MediaBoundary {
                    display_lease: 1,
                    audio_lease: 2,
                    display_bound: true,
                    audio_bound: true,
                },
                input: InputBoundary {
                    desktop_lease: 3,
                    targets_worker: true,
                    console_isolated: true,
                    supported: true,
                },
                clipboard: ClipboardBoundary {
                    clipboard_lease: 4,
                    isolated: true,
                },
                device: DeviceBoundary {
                    device_lease: 5,
                    isolated: true,
                },
            }
            .verify()
            .unwrap(),
            LockPolicy::DisconnectOnLock,
        );
        ws.grant(
            "dev-listener",
            Permissions {
                viewer: Some(pres),
                control: true,
                ..Default::default()
            },
        );
        ws.admit("dev-listener", Role::Control, AccessPath::Lan, pres)
            .unwrap()
    }

    #[test]
    fn idle_clipboard_polls_once_per_interval_and_only_offers_new_content() {
        let mut state: ClipboardLoopState<u64> = ClipboardLoopState::default();
        let start = Instant::now();
        let initial = clipboard::Revision::new(1).unwrap();
        let pasted = clipboard::Revision::new(2).unwrap();
        let changed = clipboard::Revision::new(3).unwrap();
        let text = Some(clipboard::Format::Text);
        assert!(!state.poll_due(start));
        state.on_event(Some(ClipboardEvent::Bound), Some(1));
        state.cached_destination = Some(initial);
        assert!(state.poll_due(start));
        assert_eq!(state.sampled(start, initial, text), None);
        for ms in 0..CLIPBOARD_POLL_INTERVAL.as_millis() as u64 {
            state.on_event(None, Some(1));
            assert!(!state.poll_due(start + Duration::from_millis(ms)));
        }
        let next = start + CLIPBOARD_POLL_INTERVAL;
        assert!(state.poll_due(next));
        state.on_event(Some(ClipboardEvent::Received), Some(1));
        state.cached_destination = Some(pasted);
        assert_eq!(state.sampled(next, pasted, text), None);
        assert_eq!(state.sampled(next, changed, text), text);
        assert_eq!(state.sampled(next, changed, text), None);
        state.copy_pending = Some(1);
        assert!(!state.poll_due(next + CLIPBOARD_POLL_INTERVAL));
        state.sync_link(Some(2));
        assert!(state.cached_destination.is_none());
        assert!(state.poll_due(next));
        // A transiently unavailable metadata poll backs off for one interval without
        // disturbing the cached destination baseline.
        state.cached_destination = Some(initial);
        state.note_poll_attempt(next);
        assert!(!state.poll_due(next + Duration::from_millis(1)));
        assert!(state.poll_due(next + CLIPBOARD_POLL_INTERVAL));
        assert_eq!(state.cached_destination, Some(initial));
    }

    #[test]
    fn clipboard_stop_and_rebind_in_one_burst_clears_copy_pending() {
        let mut state: ClipboardLoopState<u64> = ClipboardLoopState::default();
        state.sync_link(Some(1));
        state.copy_pending = Some(1);
        state.cached_destination = clipboard::Revision::new(5);
        state.last_clip_poll = Some(Instant::now());

        // Control burst step 1: peer stops Clipboard link 1 -> pending copy is cleared.
        state.on_event(Some(ClipboardEvent::Stopped), None);
        assert!(!state.has_pending_copy());
        assert!(state.cached_destination.is_none());
        assert!(state.last_clip_poll.is_none());

        // Control burst step 2: peer immediately rebinds Clipboard link 2 in the same burst.
        state.on_event(Some(ClipboardEvent::Bound), Some(2));
        assert!(!state.has_pending_copy());
        assert!(!state.pending_for(2));

        // Even if copy_pending was still pointing at link 1 when link changed directly to link 2,
        // sync_link / Bound clears it so flush_clipboard is never invoked for link 2.
        state.copy_pending = Some(1);
        state.on_event(Some(ClipboardEvent::Bound), Some(2));
        assert!(!state.has_pending_copy());
        assert!(!state.pending_for(2));

        state.sync_link(Some(1));
        state.copy_pending = Some(1);
        state.sync_link(Some(2));
        assert!(!state.has_pending_copy());
        assert!(!state.pending_for(2));

        // Non-clipboard event on the same link preserves pending copy.
        state.copy_pending = Some(2);
        state.on_event(None, Some(2));
        assert!(state.pending_for(2));
    }

    #[test]
    fn deliver_staged_video_propagates_transport_write_failure_as_unavailable() {
        let owner = test_attachment();
        let packets = vec![vec![1u8; 64], vec![2u8; 64], vec![3u8; 64]];
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut attempts = 0usize;

        let result = deliver_staged_video(
            &EmitStub,
            || true,
            &owner,
            &owner,
            (10, 20),
            &packets,
            deadline,
            |_record, limit| {
                assert_eq!(limit, deadline);
                attempts += 1;
                if attempts == 2 {
                    Err(Error::Unavailable)
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(result, Err(Error::Unavailable));
        assert_eq!(
            attempts, 2,
            "write failure must abort immediately without attempting later packets"
        );
    }

    #[test]
    fn deliver_staged_video_aborts_when_cumulative_budget_expires_or_host_stops() {
        let owner = test_attachment();
        let packets = vec![vec![1u8; 64], vec![2u8; 64], vec![3u8; 64]];

        // 1. Expired cumulative deadline fails closed without sending any record.
        let expired = Instant::now()
            .checked_sub(Duration::from_millis(1))
            .unwrap_or_else(Instant::now);
        let mut sent = 0usize;
        let result = deliver_staged_video(
            &EmitStub,
            || true,
            &owner,
            &owner,
            (10, 20),
            &packets,
            expired,
            |_, _| {
                sent += 1;
                Ok(())
            },
        );
        assert_eq!(result, Err(Error::Unavailable));
        assert_eq!(sent, 0);

        // 2. Host stop/disconnect mid-picture aborts remaining packets cleanly.
        let running = AtomicBool::new(true);
        let mut sent = 0usize;
        let result = deliver_staged_video(
            &EmitStub,
            || running.load(Ordering::Acquire),
            &owner,
            &owner,
            (10, 20),
            &packets,
            Instant::now() + Duration::from_secs(2),
            |_, _| {
                sent += 1;
                running.store(false, Ordering::Release);
                Ok(())
            },
        );
        assert_eq!(result, Err(Error::Unavailable));
        assert_eq!(sent, 1);
    }

    #[test]
    fn browser_feed_pruning_drops_unselected_only_when_safe() {
        let ids = [10, 20, 30];
        assert_eq!(browser_feed_indices(&ids, Some(20), false), vec![1]);
        assert_eq!(browser_feed_indices(&ids, Some(20), true), vec![0, 1, 2]);
        assert!(browser_feed_indices(&ids, None, false).is_empty());
        assert!(browser_feed_indices(&ids, Some(99), false).is_empty());
    }

    #[test]
    fn exact_browser_viewer_requires_exact_scope_and_generation() {
        let owner = test_attachment();
        let mut viewer = owner.clone();
        viewer.role = Role::Viewer;
        viewer.device = "browser-viewer:1".into();
        assert!(exact_browser_viewer(&owner, &viewer));
        let mut stale = viewer.clone();
        stale.generation += 1;
        assert!(!exact_browser_viewer(&owner, &stale));
        let mut wrong_scope = viewer.clone();
        wrong_scope.presentation = PresentationId::new();
        assert!(!exact_browser_viewer(&owner, &wrong_scope));
        let mut paired_viewer = viewer.clone();
        paired_viewer.device = "phone".into();
        assert!(!exact_browser_viewer(&owner, &paired_viewer));
    }

    struct BrowserFinishStub {
        events: Arc<Mutex<Vec<String>>>,
        finish_releases: bool,
        visits: Vec<u64>,
    }

    impl Recovery for BrowserFinishStub {
        fn restore_if_owned(&self, _: &Mutation) -> anyhow::Result<Outcome> {
            Ok(Outcome::AlreadyReleased)
        }
    }

    impl Services for BrowserFinishStub {
        fn interrupt(&self) {}
        fn approved(&self) -> Option<butterpollo_session::workstation::catalog::Approved> {
            Some(Default::default())
        }
        fn observe(&self, _: &ProviderSession) -> worker::Result<IsolationEvidence> {
            unreachable!()
        }
        fn first_frame(
            &self,
            _: &ProviderSession,
            _: PresentationId,
        ) -> worker::Result<ProviderFrame> {
            unreachable!()
        }
        fn effects(&self, _: u64, _: Effects) -> worker::Result<()> {
            Ok(())
        }
        fn shutdown(&self, _: u64) -> worker::Result<()> {
            Ok(())
        }
        fn inventory(&self, _: &ProviderSession) -> worker::Result<Inventory> {
            Ok(Inventory::default())
        }
        fn plan(&self, _: u64, _: &Action) -> worker::Result<Vec<Mutation>> {
            Ok(vec![])
        }
        fn execute(
            &self,
            _: &ProviderSession,
            _: &Action,
            _: &dyn Fn() -> bool,
        ) -> worker::Result<()> {
            Ok(())
        }
        fn browser_driver_finish(&self, _: &Attachment, _: u64) -> bool {
            self.events.lock().unwrap().push("finish".into());
            self.finish_releases
        }
        fn browser_driver_request_stop(&self, _: &Attachment, _: u64) -> bool {
            self.events.lock().unwrap().push("stop".into());
            true
        }
        fn browser_driver_release(&self, _: &Attachment, _: u64) {
            self.events.lock().unwrap().push("release".into());
        }
        fn browser_pending_visits(&self, _: &Attachment) -> Vec<u64> {
            self.visits.clone()
        }
        fn close_browser(&self, visit: u64) {
            self.events.lock().unwrap().push(format!("close:{visit}"));
        }
    }

    fn finish_stub(
        finish_releases: bool,
        visits: Vec<u64>,
    ) -> (Arc<BrowserFinishStub>, Arc<Mutex<Vec<String>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let stub = Arc::new(BrowserFinishStub {
            events: events.clone(),
            finish_releases,
            visits,
        });
        (stub, events)
    }

    #[test]
    fn browser_finish_idle_keeps_racing_join_or_releases_after_feed_drop() {
        let owner = test_attachment();
        let (stub, events) = finish_stub(true, vec![]);
        let services: Arc<dyn Services> = stub.clone();
        let mut claim = BrowserClaim::new(services, owner.clone(), 7);
        assert!(matches!(
            finish_browser_driver(&mut claim, stub.as_ref(), &owner, BrowserExit::Idle),
            BrowserDriverFinish::Release
        ));
        claim.release();
        assert_eq!(
            &events.lock().unwrap()[..],
            &["finish".to_string(), "release".to_string()][..]
        );

        let (stub, events) = finish_stub(false, vec![]);
        let services: Arc<dyn Services> = stub.clone();
        let mut claim = BrowserClaim::new(services, owner.clone(), 8);
        assert!(matches!(
            finish_browser_driver(&mut claim, stub.as_ref(), &owner, BrowserExit::Idle),
            BrowserDriverFinish::Keep
        ));
        drop(claim);
        assert_eq!(
            &events.lock().unwrap()[..],
            &["finish".to_string(), "release".to_string()][..]
        );
    }

    #[test]
    fn browser_failure_teardown_stops_before_source_release_and_closes_only_owned_visits() {
        let owner = test_attachment();
        let (stub, events) = finish_stub(true, vec![11, 12]);
        let services: Arc<dyn Services> = stub.clone();
        let mut claim = BrowserClaim::new(services, owner.clone(), 9);
        let BrowserDriverFinish::Failed(failed) =
            finish_browser_driver(&mut claim, stub.as_ref(), &owner, BrowserExit::Failed)
        else {
            panic!("failed exit");
        };
        claim.release();
        close_pending_visits(stub.as_ref(), failed);
        assert_eq!(
            &events.lock().unwrap()[..],
            &[
                "stop".to_string(),
                "release".to_string(),
                "close:11".to_string(),
                "close:12".to_string()
            ][..]
        );
    }

    #[test]
    fn browser_stopped_and_closed_exits_release_without_closing_newer_joins() {
        for exit in [BrowserExit::Stopped, BrowserExit::Closed] {
            let owner = test_attachment();
            let (stub, events) = finish_stub(true, vec![11]);
            let services: Arc<dyn Services> = stub.clone();
            let mut claim = BrowserClaim::new(services, owner.clone(), 10);
            assert!(matches!(
                finish_browser_driver(&mut claim, stub.as_ref(), &owner, exit),
                BrowserDriverFinish::Release
            ));
            claim.release();
            assert_eq!(
                &events.lock().unwrap()[..],
                &["stop".to_string(), "release".to_string()][..]
            );
        }
    }

    #[test]
    fn deliver_staged_video_stops_remaining_packets_when_viewer_is_disconnected_mid_picture() {
        let viewer = test_attachment();
        let packets = vec![vec![1u8; 64], vec![2u8; 64], vec![3u8; 64]];
        let viewer_attached = AtomicBool::new(true);
        let mut sent = 0usize;
        let result = deliver_staged_video(
            &EmitStub,
            || viewer_attached.load(Ordering::Acquire),
            &viewer,
            &viewer,
            (10, 20),
            &packets,
            Instant::now() + Duration::from_secs(2),
            |_, _| {
                sent += 1;
                // Simulate independent viewer disconnection after packet 1.
                viewer_attached.store(false, Ordering::Release);
                Ok(())
            },
        );
        assert_eq!(result, Err(Error::Unavailable));
        assert_eq!(
            sent, 1,
            "remaining packets must never reach an independently disconnected viewer"
        );
    }

    #[test]
    fn deferred_input_clears_only_when_focused_window_retires() {
        assert!(should_clear_deferred_input(Some((10, 2)), (10, 2)));
        assert!(!should_clear_deferred_input(Some((10, 2)), (10, 3)));
        assert!(!should_clear_deferred_input(Some((10, 2)), (20, 2)));
        assert!(!should_clear_deferred_input(None, (10, 2)));
    }

    #[test]
    fn feed_wait_preserves_earliest_deadline_and_stop_poll_ceiling() {
        let now = Instant::now();
        let soon = now + Duration::from_micros(713);
        let later = now + Duration::from_millis(16);
        assert_eq!(feed_wait(now, []), Duration::from_millis(4));
        assert_eq!(feed_wait(now, [later]), Duration::from_millis(4));
        assert_eq!(feed_wait(now, [later, soon]), Duration::from_micros(713));
        assert_eq!(feed_wait(soon, [now, later]), Duration::ZERO);
    }

    #[test]
    fn listener_poll_timeout_bounds_wait_and_wakes_immediately_on_connect() {
        let now = Instant::now();
        assert_eq!(listener_poll_timeout_ms(now, now), 0);
        assert_eq!(
            listener_poll_timeout_ms(now, now + Duration::from_micros(200)),
            1
        );
        assert_eq!(
            listener_poll_timeout_ms(now, now + Duration::from_millis(12)),
            12
        );
        assert_eq!(
            listener_poll_timeout_ms(now, now + Duration::from_millis(50)),
            50
        );
        assert_eq!(
            listener_poll_timeout_ms(now, now + Duration::from_millis(250)),
            50
        );

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        assert!(
            !butterpollo_win_io::net::wait_readable(listener.as_raw_socket(), 0).unwrap(),
            "idle listener must not report readable before a client connects"
        );
        let _client = TcpStream::connect(addr).unwrap();
        assert!(
            butterpollo_win_io::net::wait_readable(listener.as_raw_socket(), 50).unwrap(),
            "WSAPoll must wake immediately on incoming loopback connection"
        );
        let _ = listener.accept().unwrap();
    }

    #[test]
    fn packet_scratch_adopts_leased_batches_without_copying() {
        let mut scratch = PacketScratch::default();
        assert!(scratch.as_slice().is_empty());

        let frame1 = vec![vec![1u8; 1200], vec![2u8; 1300], vec![3u8; 1400]];
        let outer_ptr1 = frame1.as_ptr();
        let inner_ptrs1: Vec<(*const u8, usize)> =
            frame1.iter().map(|p| (p.as_ptr(), p.capacity())).collect();
        scratch.adopt(video::PacketLease::from(frame1));
        assert_eq!(scratch.as_slice().len(), 3);
        assert_eq!(scratch.as_slice().as_ptr(), outer_ptr1);
        for (slot, expected_ptr) in scratch.as_slice().iter().zip(&inner_ptrs1) {
            assert_eq!((slot.as_ptr(), slot.capacity()), *expected_ptr);
        }

        // Adopting a new lease replaces the previous one without copying either frame.
        let frame2 = vec![vec![9u8; 800], vec![8u8; 900]];
        let outer_ptr2 = frame2.as_ptr();
        let inner_ptrs2: Vec<(*const u8, usize)> =
            frame2.iter().map(|p| (p.as_ptr(), p.capacity())).collect();
        scratch.adopt(video::PacketLease::from(frame2));
        assert_eq!(scratch.as_slice().len(), 2);
        assert_eq!(scratch.as_slice().as_ptr(), outer_ptr2);
        for (slot, expected_ptr) in scratch.as_slice().iter().zip(&inner_ptrs2) {
            assert_eq!((slot.as_ptr(), slot.capacity()), *expected_ptr);
        }

        scratch.clear();
        assert!(scratch.as_slice().is_empty());
    }

    #[test]
    fn video_auth_gate_is_lock_free_in_steady_state_and_rechecks_on_epoch_or_grant_change() {
        let epoch = AtomicU64::new(5);
        let grant_live = AtomicBool::new(true);
        let watch = || grant_live.load(Ordering::Acquire);
        let gate = VideoAuthGate::snapshot(&epoch, Some(&watch));
        let lock_calls = std::sync::atomic::AtomicUsize::new(0);

        // Steady state: never invokes the locked recheck closure.
        for _ in 0..8 {
            assert!(gate.allow(|| {
                lock_calls.fetch_add(1, Ordering::AcqRel);
                true
            }));
        }
        assert_eq!(lock_calls.load(Ordering::Acquire), 0);

        // Unrelated epoch bump triggers one locked recheck, then returns to lock-free steady state.
        epoch.fetch_add(1, Ordering::AcqRel);
        assert!(gate.allow(|| {
            lock_calls.fetch_add(1, Ordering::AcqRel);
            true
        }));
        assert_eq!(lock_calls.load(Ordering::Acquire), 1);
        assert!(gate.allow(|| {
            lock_calls.fetch_add(1, Ordering::AcqRel);
            true
        }));
        assert_eq!(lock_calls.load(Ordering::Acquire), 1);

        // Revocation epoch bump immediately rejects via locked recheck.
        epoch.fetch_add(1, Ordering::AcqRel);
        assert!(!gate.allow(|| {
            lock_calls.fetch_add(1, Ordering::AcqRel);
            false
        }));
        assert_eq!(lock_calls.load(Ordering::Acquire), 2);

        // Controller grant watch retiring triggers locked recheck even before an epoch bump.
        let gate2 = VideoAuthGate::snapshot(&epoch, Some(&watch));
        grant_live.store(false, Ordering::Release);
        assert!(!gate2.allow(|| {
            lock_calls.fetch_add(1, Ordering::AcqRel);
            false
        }));
        assert_eq!(lock_calls.load(Ordering::Acquire), 3);
    }

    #[test]
    fn must_sync_workers_delivers_all_ready_feeds_and_retires_failures_descending() {
        // Simulate 4 active app feeds where feeds 1 & 3 BOTH produce encoded frames
        // and feeds 0 & 2 BOTH fail on a `must_sync_workers == true` tick starting
        // from `next_feed = 1`.
        let mut ready_frames: Vec<Option<u64>> = vec![None, Some(101), None, Some(303)];
        let outcomes: [Option<Result<(bool, Duration), &'static str>>; 4] = [
            Some(Err("capture-0")),
            Some(Ok((true, Duration::from_millis(2)))),
            Some(Err("capture-2")),
            Some(Ok((true, Duration::from_millis(3)))),
        ];
        let mut polled = Vec::new();
        let mut tick = WorkerTickBatch::collect(
            outcomes.len(),
            1,
            true,
            |i, must_sync| {
                assert!(must_sync);
                polled.push(i);
                outcomes[i]
            },
            |_, _| {},
            |_, _| {},
        );
        assert_eq!(polled, vec![1, 2, 3, 0]);
        assert_eq!(
            tick.completed,
            vec![1, 3],
            "every ready feed under must_sync_workers must be collected for delivery"
        );
        assert_eq!(tick.failed, vec![2, 0]);

        // Deliver every collected ready feed before any subsequent start_advance clears `ready`.
        let mut delivered = Vec::new();
        for i in tick.completed {
            delivered.push((i, ready_frames[i].take().expect("ready frame present")));
        }
        assert_eq!(delivered, vec![(1, 101), (3, 303)]);
        assert!(
            ready_frames.iter().all(Option::is_none),
            "no encoded frame may be left undelivered and overwritten on next start_advance"
        );

        // Include a duplicate index (e.g., if staging also failed) and verify descending retirement
        // removes exact failed tracks without shifting lower indices.
        tick.failed.push(0);
        sort_retirement_indices(&mut tick.failed);
        assert_eq!(tick.failed, vec![2, 0]);

        let mut app_ids = vec![10u64, 20, 30, 40];
        let mut viewer_senders = vec![100u64, 200, 300, 400];
        for i in tick.failed {
            app_ids.remove(i);
            viewer_senders.remove(i);
        }
        assert_eq!(app_ids, vec![20, 40]);
        assert_eq!(viewer_senders, vec![200, 400]);

        // Under `must_sync_workers == false`, single-feed pacing stops after the first ready feed.
        let mut non_sync_polled = Vec::new();
        let non_sync = WorkerTickBatch::collect(
            outcomes.len(),
            1,
            false,
            |i, must_sync| {
                assert!(!must_sync);
                non_sync_polled.push(i);
                outcomes[i]
            },
            |_, _| {},
            |_, _| {},
        );
        assert_eq!(non_sync_polled, vec![1]);
        assert_eq!(non_sync.completed, vec![1]);
        assert!(non_sync.failed.is_empty());
    }

    #[test]
    fn stalled_worker_teardown_retires_stalled_slot_and_preserves_surviving_app_and_viewer_mapping()
    {
        // Two active apps [A=101, B=202]: worker A stalls on teardown (returns None),
        // worker B returns its feed cleanly.
        let mut feeds = Vec::new();
        let mut ids = vec![101u64, 202];
        let mut members = vec![
            ("viewer-subscribed", vec!["sender_A", "sender_B"]),
            ("viewer-pending", Vec::new()),
        ];
        let stalled = collect_drained_slots(
            vec![None, Some("feed_B")],
            &mut feeds,
            &mut ids,
            &mut members,
        );
        assert!(stalled);
        assert_eq!(feeds, vec!["feed_B"]);
        assert_eq!(ids, vec![202]);
        assert_eq!(
            members[0].1,
            vec!["sender_B"],
            "surviving feed B must keep its exact encrypted viewer sender"
        );
        assert!(members[1].1.is_empty());

        // Layout reconfiguration for [A=101, B=202] must keep feed_B bound strictly to
        // app 202 and reopen app 101 rather than zipping feed_B onto app 101.
        let mut retained = std::mem::take(&mut ids)
            .into_iter()
            .zip(std::mem::take(&mut feeds))
            .collect::<std::collections::BTreeMap<_, _>>();
        let mut reconfigured = Vec::new();
        for app_id in [101u64, 202] {
            reconfigured.push(retained.remove(&app_id).unwrap_or(if app_id == 101 {
                "feed_A_new"
            } else {
                "bad"
            }));
        }
        assert!(retained.is_empty());
        assert_eq!(reconfigured, vec!["feed_A_new", "feed_B"]);

        // Three apps [A, B, C] where A and C both stall: only B survives with exact mapping.
        let mut feeds = Vec::new();
        let mut ids = vec![10u64, 20, 30];
        let mut members = vec![("v1", vec!["s10", "s20", "s30"])];
        assert!(collect_drained_slots(
            vec![None, Some("feed_20"), None],
            &mut feeds,
            &mut ids,
            &mut members,
        ));
        assert_eq!(feeds, vec!["feed_20"]);
        assert_eq!(ids, vec![20]);
        assert_eq!(members[0].1, vec!["s20"]);

        // Sole worker stalling empties feeds, ids, and viewer senders cleanly.
        let mut feeds: Vec<&str> = Vec::new();
        let mut ids = vec![10u64];
        let mut members = vec![("v1", vec!["s10"])];
        assert!(collect_drained_slots(
            vec![None],
            &mut feeds,
            &mut ids,
            &mut members,
        ));
        assert!(feeds.is_empty());
        assert!(ids.is_empty());
        assert!(members[0].1.is_empty());

        // Healthy teardown leaves all feeds, ids, and viewer senders untouched.
        let mut feeds = Vec::new();
        let mut ids = vec![101u64, 202];
        let mut members = vec![("v1", vec!["sender_A", "sender_B"])];
        assert!(!collect_drained_slots(
            vec![Some("feed_A"), Some("feed_B")],
            &mut feeds,
            &mut ids,
            &mut members,
        ));
        assert_eq!(feeds, vec!["feed_A", "feed_B"]);
        assert_eq!(ids, vec![101, 202]);
        assert_eq!(members[0].1, vec!["sender_A", "sender_B"]);

        // Surplus worker slot (2 healthy slots, 1 ID) must report stalled and trim extra sender.
        let mut feeds = Vec::new();
        let mut ids = vec![101u64];
        let mut members = vec![("v1", vec!["sender_A", "sender_B"])];
        assert!(collect_drained_slots(
            vec![Some("feed_A"), Some("feed_B")],
            &mut feeds,
            &mut ids,
            &mut members,
        ));
        assert_eq!(feeds, vec!["feed_A"]);
        assert_eq!(ids, vec![101]);
        assert_eq!(members[0].1, vec!["sender_A"]);

        // Surplus ID (1 healthy slot, 2 IDs) must report stalled and trim extra sender.
        let mut feeds = Vec::new();
        let mut ids = vec![101u64, 202];
        let mut members = vec![("v1", vec!["sender_A", "sender_B"])];
        assert!(collect_drained_slots(
            vec![Some("feed_A")],
            &mut feeds,
            &mut ids,
            &mut members,
        ));
        assert_eq!(feeds, vec!["feed_A"]);
        assert_eq!(ids, vec![101]);
        assert_eq!(members[0].1, vec!["sender_A"]);
    }
}
