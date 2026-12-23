//! Multi-link's sockets: the copy of a session's media to the client's second address, and
//! the control port's part in opening and closing it (`butterpollo_session::multilink`).
//!
//! Each open path has its own UDP sockets and a thread, so a slow or blocked path never
//! holds up the main one: the media threads only copy bytes into a queue, after the main
//! path has sent them. The thread sends small batches at the path's own limit
//! ([`CopyLimit`]), marked as background traffic, so that on a network card both paths
//! share they stay behind the main path's.
//!
//! [`queue`] decides what is sent: every picture at once, or at standby what the client asks
//! for (`multi_link_copies`).
//!
//! The other way, a client may send its ENet datagrams over both paths; [`MultiLink`] lets
//! ENet see each once. Direct-UDP input is taken from the main path only: a late copy of an
//! old stick position could be applied as the newest.
use super::{qos::Tagged, roaming};
use crate::state::{Session, Shared};
use butterpollo_config::config::{Config, MultiLinkCopies};
use butterpollo_session::multilink::{
    Action, AutoStandby, CopyLimit, CopySettings, Counts, DATAGRAM_BYTES, Facts, Health, MediaCopy,
    Need, Picture, Refusal, Report, Table, is_multilink,
};
use butterpollo_win_io::net::{Batch, ReplySocket};
use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

mod pace;
mod queue;
mod room;
use queue::{Burst, Lost, Queue, Takeover};

/// Datagrams in one send: about 0.1 ms of a gigabit card, which is the most the main path
/// can find in front of it.
const SEND_DATAGRAMS: usize = 8;
/// How far a send may be ahead of the limit, for a thread that woke late.
const SLACK: Duration = Duration::from_millis(1);
/// IPv4, UDP and Ethernet around each datagram.
const OVERHEAD: usize = 46;
/// What the system may hold for a path whose adapter is slow. Small, since a late copy is
/// of no use.
const SEND_BUFFER: usize = 512 << 10;
const DRAIN_INTERVAL: Duration = Duration::from_millis(100);
/// ENet datagrams remembered per path, to know the other path's copy.
const REMEMBERED: usize = 256;
/// Datagrams held for the control loop's next pass.
const INBOX: usize = 256;
const REFUSAL_LOG_INTERVAL: Duration = Duration::from_secs(10);
/// Spells that end sooner after the last logged one are not logged.
const TAKEOVER_LOG_INTERVAL: Duration = Duration::from_millis(100);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct Inner {
    queue: Mutex<Queue>,
    ready: Condvar,
    sent: AtomicU64,
    sent_bytes: AtomicU64,
    dropped: AtomicU64,
    skipped_pictures: AtomicU64,
    late_pictures: AtomicU64,
    dropped_fec: AtomicU64,
    idle_pictures: AtomicU64,
    /// The last of the client's REPORTs.
    worth: Mutex<Option<Report>>,
    limit: Mutex<CopyLimit>,
    /// And what the queue had held back at the last KEEPALIVE.
    auto: Mutex<(AutoStandby, u64)>,
    limit_bps: AtomicU64,
    health: Mutex<Health>,
}

/// The settings for copies.
pub(super) fn settings(c: &Config) -> CopySettings {
    CopySettings {
        copies: c.multi_link_copies(),
        standby_kbps: c.multi_link_standby_mbps() * 1000,
    }
}

/// One open path. Dropping it ends its thread, without waiting for it.
pub(super) struct SecondPath {
    inner: Arc<Inner>,
    audio: Arc<ReplySocket>,
    peer: SocketAddr,
    ports: (u16, u16),
    _qos: Mutex<Tagged>,
}

/// A socket for copies to `peer`, sending from `local`, the address the client reached, so
/// that they leave by the network it is on.
fn socket(peer: SocketAddr, local: Option<IpAddr>) -> anyhow::Result<Arc<ReplySocket>> {
    let from = |ip: IpAddr| match (ip, peer) {
        (IpAddr::V6(ip), SocketAddr::V6(peer)) => {
            std::net::SocketAddrV6::new(ip, 0, 0, peer.scope_id()).into()
        }
        _ => SocketAddr::new(ip, 0),
    };
    let any = if peer.is_ipv4() {
        IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED)
    } else {
        IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED)
    };
    let socket = local
        .map(|local| local.to_canonical())
        .filter(|local| local.is_ipv4() == peer.is_ipv4())
        .and_then(|local| UdpSocket::bind(from(local)).ok())
        .map_or_else(|| UdpSocket::bind(from(any)), Ok)?;
    butterpollo_win_io::net::configure_udp(&socket)?;
    socket2::SockRef::from(&socket).set_send_buffer_size(SEND_BUFFER)?;
    socket.set_nonblocking(true)?;
    Ok(Arc::new(ReplySocket::new(socket)?))
}

impl SecondPath {
    pub(super) fn open(
        peer: SocketAddr,
        local: Option<IpAddr>,
        audio_qos: bool,
        settings: CopySettings,
    ) -> anyhow::Result<Self> {
        // The new sockets are IPv4 or IPv6, not both.
        let peer = match peer {
            SocketAddr::V6(v6) if v6.ip().to_ipv4_mapped().is_some() => roaming::canonical(peer),
            _ => peer,
        };
        let (video, audio) = (socket(peer, local)?, socket(peer, local)?);
        let ports = (video.local_addr()?.port(), audio.local_addr()?.port());
        // TC_PRIO_BULK: behind the main path where the card's queue knows priorities. The
        // video copies get no QoS mark, which would raise it again.
        #[cfg(target_os = "linux")]
        let _ = socket2::SockRef::from(&**video).set_priority(2);
        let mut qos = Tagged::default();
        if audio_qos {
            qos.follow(&audio, peer, true);
        }
        let inner = Arc::new(Inner::default());
        {
            let mut queue = lock(&inner.queue);
            queue.mode = settings.copies;
            queue.standby_bps = u64::from(settings.standby_kbps) * 1000;
            queue.plan = Burst::from_env();
        }
        let worker = inner.clone();
        thread::Builder::new()
            .name("second-path".into())
            .spawn(move || worker.run(&video, peer))?;
        Ok(Self {
            inner,
            audio,
            peer,
            ports,
            _qos: Mutex::new(qos),
        })
    }
}

impl Drop for SecondPath {
    fn drop(&mut self) {
        lock(&self.inner.queue).stopped = true;
        self.inner.ready.notify_one();
    }
}

impl Inner {
    fn run(&self, socket: &ReplySocket, peer: SocketAddr) {
        let _priority = butterpollo_win_graphics::capture::Priority::new();
        let mut batch = Batch::default();
        batch.quiet = true;
        // No wait at all for a full socket, for the life of the path.
        batch.begin_frame(Duration::ZERO);
        let mut failed = false;
        let mut due = Instant::now();
        let mut chunk = Vec::new();
        let mut drained = due;
        let mut logged: Option<Instant> = None;
        loop {
            let (stride, bps) = {
                let mut queue = lock(&self.queue);
                loop {
                    if queue.stopped {
                        return;
                    }
                    let now = Instant::now();
                    self.note(queue.expire(now));
                    if let Some(takeover) = queue.ended.take() {
                        drop(queue);
                        if logged.is_none_or(|at| now - at >= TAKEOVER_LOG_INTERVAL) {
                            logged = Some(now);
                            self.log(now, takeover);
                        }
                        queue = lock(&self.queue);
                        continue;
                    }
                    if queue.is_empty() || queue.resting(now) {
                        queue = self
                            .ready
                            .wait(queue)
                            .unwrap_or_else(PoisonError::into_inner);
                    } else if due > now {
                        queue = self
                            .ready
                            .wait_timeout(queue, due - now)
                            .unwrap_or_else(PoisonError::into_inner)
                            .0;
                    } else {
                        break;
                    }
                }
                let (now, limit) = (Instant::now(), self.bps());
                let bps = queue.bps(now, limit);
                let Some(stride) = queue.take(now, limit, SEND_DATAGRAMS, &mut chunk) else {
                    continue;
                };
                (stride, bps)
            };
            let count = chunk.len() / stride;
            let sent = match batch.send_slab(socket, &chunk, stride, count, peer) {
                Ok(_) => batch.sent_packets().min(count),
                Err(error) => {
                    if !std::mem::replace(&mut failed, true) {
                        tracing::warn!(error = %format!("{error:#}"), "the second network path does not take video; the main path goes on");
                    }
                    0
                }
            };
            self.sent.fetch_add(sent as u64, Ordering::Relaxed);
            self.sent_bytes
                .fetch_add((sent * stride) as u64, Ordering::Relaxed);
            self.dropped
                .fetch_add((count - sent) as u64, Ordering::Relaxed);
            let bits = (count * (stride + OVERHEAD) * 8) as f64;
            let now = Instant::now();
            // The client sends small datagrams here to keep its radio awake. Nobody needs
            // them; reading them now and then keeps the socket's buffer empty.
            if now.saturating_duration_since(drained) >= DRAIN_INTERVAL {
                drained = now;
                for _ in 0..64 {
                    if socket.recv(&mut [0; 128]).is_err() {
                        break;
                    }
                }
            }
            due = due.max(now.checked_sub(SLACK).unwrap_or(now))
                + Duration::from_secs_f64(bits / bps as f64);
        }
    }

    /// One pause of the main path that the client asked to have bridged.
    fn log(&self, now: Instant, takeover: Takeover) {
        let ms = |time: Duration| time.as_millis() as u64;
        let after = |at: Option<Instant>| at.map(|at| ms(at - takeover.since));
        tracing::info!(
            asked_ms = ms(now - takeover.since),
            pictures = takeover.pictures,
            first_left_ms = after(takeover.first),
            last_left_ms = after(takeover.last),
            longest_wait_ms = ms(takeover.longest_wait),
            lowest_kbps = (takeover.pictures > 0).then_some(takeover.bps.0 / 1000),
            highest_kbps = takeover.bps.1 / 1000,
            limit_kbps = self.bps() / 1000,
            eased_to_kbps = takeover.eased.map(|bps| bps / 1000),
            carries_kbps = takeover.carries.map(|bps| bps / 1000),
            fec_left_out = takeover.fec_left_out,
            lowered_by_loss_percent = takeover.loss,
            "second network path took over"
        );
    }

    fn note(&self, lost: Lost) {
        for (counter, lost) in [
            (&self.dropped, lost.dropped),
            (&self.dropped_fec, lost.fec),
            (&self.skipped_pictures, lost.skipped_pictures),
            (&self.late_pictures, lost.late_pictures),
            (&self.idle_pictures, lost.idle_pictures),
        ] {
            if lost > 0 {
                counter.fetch_add(lost, Ordering::Relaxed);
            }
        }
    }

    fn bps(&self) -> u64 {
        match self.limit_bps.load(Ordering::Relaxed) {
            0 => CopyLimit::START,
            bps => bps,
        }
    }
}

impl MediaCopy for SecondPath {
    fn video(&self, picture: Picture, datagrams: &[u8], stride: usize) {
        if datagrams.is_empty() || stride == 0 {
            return;
        }
        let inner = &*self.inner;
        let now = Instant::now();
        let (lost, wake) = {
            let mut queue = lock(&inner.queue);
            let lost = queue.push(now, inner.bps(), picture, datagrams, stride);
            // Also to log a spell that ran out.
            (lost, !queue.resting(now) || queue.ended.is_some())
        };
        inner.note(lost);
        if wake {
            inner.ready.notify_one();
        }
    }

    fn audio(&self, datagram: &[u8]) {
        match self.audio.send_to(datagram, self.peer) {
            Ok(size) => {
                self.inner.sent.fetch_add(1, Ordering::Relaxed);
                self.inner
                    .sent_bytes
                    .fetch_add(size as u64, Ordering::Relaxed);
            }
            Err(_) => {
                self.inner.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn counts(&self) -> Counts {
        let count = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        let (standby, starts, repeated) = {
            let queue = lock(&self.inner.queue);
            (queue.standby(), queue.starts, queue.repeated)
        };
        Counts {
            sent: count(&self.inner.sent),
            sent_bytes: count(&self.inner.sent_bytes),
            dropped: count(&self.inner.dropped),
            skipped_pictures: count(&self.inner.skipped_pictures),
            late_pictures: count(&self.inner.late_pictures),
            dropped_fec: count(&self.inner.dropped_fec),
            limit_bps: self.inner.bps(),
            idle_pictures: count(&self.inner.idle_pictures),
            standby,
            starts,
            repeated,
        }
    }

    fn health(&self) -> Health {
        *lock(&self.inner.health)
    }

    fn report(&self, health: Health, settings: CopySettings) {
        let (now, counts) = (Instant::now(), self.counts());
        let lag = lock(&self.inner.worth).map_or(0, |report| report.lag_us);
        let late = {
            let mut queue = lock(&self.inner.queue);
            queue.mode = settings.copies;
            queue.standby_bps = u64::from(settings.standby_kbps) * 1000;
            if queue.standby() {
                queue.pace.report(counts.sent, health.received);
            } else {
                queue.pace.forget();
            }
            // At standby copies come when the main path is silent; their lag says nothing.
            let late = !queue.standby()
                && !queue.period.is_zero()
                && Duration::from_micros(lag.into()) > queue.period * 2;
            // The client's figures are of before now, so a rest starts from its word.
            let mut auto = lock(&self.inner.auto);
            // Not FEC: the limit still rises then.
            let held = counts.skipped_pictures + counts.late_pictures;
            let held_back = std::mem::replace(&mut auto.1, held) != held;
            if settings.copies == MultiLinkCopies::Auto {
                if queue.pace.stream_bps() > queue.carries_bps() {
                    auto.0.too_fast(now);
                }
                queue.auto_standby = auto.0.report(now, late, held_back);
            }
            late
        };
        *lock(&self.inner.health) = health;
        let bps = lock(&self.inner.limit).report(now, counts, health.received, late);
        self.inner.limit_bps.store(bps, Ordering::Relaxed);
    }

    fn client_report(&self, report: Report) {
        *lock(&self.inner.worth) = Some(report);
    }

    fn worth(&self) -> Option<Report> {
        *lock(&self.inner.worth)
    }

    fn need(&self, need: Need) {
        let lost = lock(&self.inner.queue).need(Instant::now(), need);
        self.inner.note(lost);
        self.inner.ready.notify_one();
    }

    fn ease(&self, can: bool) -> Option<u32> {
        let mut queue = lock(&self.inner.queue);
        queue.ease = if can { queue.standby_bps } else { 0 };
        let now = Instant::now();
        (can && queue.asked(now)).then(|| (queue.eased_bps(now) / 1000) as u32)
    }
}

/// An open path as a second source of its client's ENet datagrams.
struct OpenPath {
    id: String,
    /// The address the client proved.
    second: SocketAddr,
    /// The address ENet knows it by.
    main: SocketAddr,
    /// Hashes of ENet datagrams that came by one path only so far, and whether by the
    /// second, oldest first.
    seen: VecDeque<(u64, bool)>,
    hasher: std::hash::RandomState,
}

impl OpenPath {
    /// Whether the other path brought `data` already. Each copy pairs once, so what the
    /// client repeats on one path stays repeated.
    fn seen(&mut self, data: &[u8], by_second: bool) -> bool {
        let hash = std::hash::BuildHasher::hash_one(&self.hasher, data);
        if let Some(at) = (self.seen.iter()).position(|seen| *seen == (hash, !by_second)) {
            self.seen.remove(at);
            return true;
        }
        if self.seen.len() >= REMEMBERED {
            self.seen.pop_front();
        }
        self.seen.push_back((hash, by_second));
        false
    }
}

/// What a datagram for ENet is to the open second paths.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ControlCopy {
    /// Not from a second path.
    NotOne,
    /// ENet had it, or must not get it from here.
    Seen,
    /// New to ENet, which must take it as from this address.
    First(SocketAddr),
}

/// The control socket's part: it keeps multi-link datagrams from ENet for the next pass.
#[derive(Default)]
pub(super) struct MultiLink {
    /// Shared with `Media`, so the seqs outlive this control worker.
    table: Arc<Mutex<Table<String>>>,
    /// Whether any session was offered multi-link; without one ENet sees every datagram,
    /// as before.
    offered: bool,
    inbox: Vec<(SocketAddr, Option<IpAddr>, [u8; DATAGRAM_BYTES])>,
    /// Each offered session with its launch key and the address ENet knows its client by.
    clients: Vec<(String, [u8; 16], SocketAddr)>,
    open: Vec<OpenPath>,
    refused: Option<Instant>,
}

impl MultiLink {
    pub(super) fn sharing(table: Arc<Mutex<Table<String>>>) -> Self {
        let offered = !lock(&table).is_empty();
        Self {
            offered,
            table,
            ..Default::default()
        }
    }

    /// Accepts multi-link for session `id`, whose client ENet knows by `main`; again when
    /// it reconnected.
    pub(super) fn insert(&mut self, id: &str, rikey: &[u8; 16], main: SocketAddr) {
        lock(&self.table).insert(id.to_owned(), rikey);
        self.offered = true;
        self.clients
            .retain(|(known, key, _)| known != id && key != rikey);
        self.clients.push((id.to_owned(), *rikey, main));
        for path in self.open.iter_mut().filter(|path| path.id == id) {
            path.main = main;
            path.seen.clear();
        }
    }

    /// Sorts an ENet datagram from `from` that may have come by a second path.
    pub(super) fn control_copy(&mut self, from: SocketAddr, data: &[u8]) -> ControlCopy {
        let Some(path) = self.open.iter_mut().find(|path| path.second == from) else {
            return ControlCopy::NotOne;
        };
        // A client connects by its main path; a late copy must not begin another peer.
        if roaming::is_enet_connect(data) || path.seen(data, true) {
            return ControlCopy::Seen;
        }
        ControlCopy::First(path.main)
    }

    /// Whether ENet already had this datagram of `main` by its second path.
    pub(super) fn already_copied(&mut self, main: SocketAddr, data: &[u8]) -> bool {
        (self.open.iter_mut())
            .find(|path| path.main == main)
            .is_some_and(|path| path.seen(data, false))
    }

    /// Takes `data` if it is a multi-link datagram; one of the wrong size is dropped.
    pub(super) fn takes(&mut self, from: SocketAddr, local: Option<IpAddr>, data: &[u8]) -> bool {
        if !self.offered || !is_multilink(data) {
            return false;
        }
        if let Ok(data) = data.try_into()
            && self.inbox.len() < INBOX
        {
            self.inbox.push((from, local, data));
        }
        true
    }

    /// Forgets the launches that ended.
    pub(super) fn retain_launches(&mut self, keys: &[[u8; 16]]) {
        let mut table = lock(&self.table);
        table.retain_launches(keys);
        self.offered = !table.is_empty();
        self.clients.retain(|(_, key, _)| keys.contains(key));
    }

    /// Answers what arrived since the last pass, and opens and closes paths.
    pub(super) fn handle(
        &mut self,
        h: &Shared,
        socket: &ReplySocket,
        enabled: bool,
        settings: CopySettings,
    ) {
        for (from, local, data) in std::mem::take(&mut self.inbox) {
            let now = Instant::now();
            let result = lock(&self.table).on_datagram(now, from, &data, |id| {
                facts(session(h, id).as_deref(), enabled)
            });
            match result {
                Ok(action) => {
                    socket.answer_from(from, local);
                    self.carry_out(h, socket, local, action, settings);
                }
                Err(refusal) => self.note(now, from, refusal),
            }
        }
    }

    /// Closes paths that expired or may no longer be open.
    pub(super) fn sweep(&mut self, h: &Shared, socket: &ReplySocket, enabled: bool) {
        if !self.offered {
            return;
        }
        let closed = lock(&self.table).sweep(Instant::now(), |id| {
            facts(session(h, id).as_deref(), enabled)
        });
        for action in closed {
            self.carry_out(h, socket, None, action, CopySettings::default());
        }
    }

    fn carry_out(
        &mut self,
        h: &Shared,
        socket: &ReplySocket,
        local: Option<IpAddr>,
        action: Action<String>,
        settings: CopySettings,
    ) {
        match action {
            Action::Reply { to, datagram } => roaming::send(socket, &datagram, to),
            Action::Health {
                id,
                to,
                datagram,
                health,
            } => {
                if let Some(path) = session(h, &id).and_then(|s| s.second_path()) {
                    path.report(health, settings);
                }
                roaming::send(socket, &datagram, to);
            }
            Action::Report { id, report } => {
                if let Some(path) = session(h, &id).and_then(|s| s.second_path()) {
                    path.client_report(report);
                }
            }
            Action::Need { id, need } => {
                if let Some(path) = session(h, &id).and_then(|s| s.second_path()) {
                    path.need(need);
                }
            }
            Action::Open {
                id,
                peer,
                challenge,
            } => {
                let Some(s) = session(h, &id) else { return };
                let path = SecondPath::open(peer, local, s.config.audio_qos, settings)
                    .inspect_err(|error| {
                        tracing::warn!(session = %id, error = %format!("{error:#}"), "a second network path could not be opened");
                    })
                    .ok();
                let ports = path.as_ref().map(|path| path.ports);
                let answer = lock(&self.table).opened(Instant::now(), &id, peer, challenge, ports);
                if let Some(datagram) = answer {
                    // ACCEPT first, so the client knows the copies' ports.
                    roaming::send(socket, &datagram, peer);
                }
                self.open.retain(|path| path.id != id);
                if path.is_some() {
                    if let Some((_, _, main)) = self.clients.iter().find(|client| client.0 == id) {
                        self.open.push(OpenPath {
                            id: id.clone(),
                            second: peer,
                            main: *main,
                            seen: VecDeque::new(),
                            hasher: Default::default(),
                        });
                    }
                    tracing::info!(
                        session = %id,
                        client = %s.launch.client.name,
                        peer = %roaming::canonical(peer),
                        "second network path open; the client gets the stream over both"
                    );
                }
                s.set_second_path(path.map(|path| Arc::new(path) as Arc<dyn MediaCopy>));
            }
            Action::Close {
                id,
                to,
                datagram,
                reason,
            } => {
                self.open.retain(|path| path.id != id);
                if let Some(s) = session(h, &id) {
                    if let Some(path) = s.second_path() {
                        let (counts, health) = (path.counts(), path.health());
                        tracing::info!(
                            session = %id,
                            peer = %roaming::canonical(to),
                            reason,
                            sent = counts.sent,
                            dropped = counts.dropped,
                            skipped_pictures = counts.skipped_pictures,
                            late_pictures = counts.late_pictures,
                            received = health.received,
                            first = health.first,
                            "second network path closed"
                        );
                    }
                    s.set_second_path(None);
                }
                if let Some(datagram) = datagram {
                    roaming::send(socket, &datagram, to);
                }
                socket.forget(to);
            }
        }
    }

    /// Logs a refusal, one in [`REFUSAL_LOG_INTERVAL`]: a flood must not flood the log.
    fn note(&mut self, now: Instant, from: SocketAddr, refusal: Refusal) {
        if self
            .refused
            .is_none_or(|at| now.saturating_duration_since(at) >= REFUSAL_LOG_INTERVAL)
        {
            self.refused = Some(now);
            tracing::info!(?refusal, from = %roaming::canonical(from), "multi-link datagram refused");
        }
    }
}

fn session(h: &Shared, id: &str) -> Option<Arc<Session>> {
    let sessions = h.sessions.lock().unwrap();
    sessions.active.get(id).filter(|s| !s.stopping()).cloned()
}

fn facts(session: Option<&Session>, enabled: bool) -> Option<Facts> {
    let session = session?;
    Some(Facts {
        main: session.client_ip(),
        enabled,
        counts: session
            .second_path()
            .map(|path| path.counts())
            .unwrap_or_default(),
    })
}

#[cfg(test)]
mod model;
#[cfg(test)]
mod tests;
