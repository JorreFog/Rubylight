//! UDP socket configuration, readiness polling, transient-error retry budgets, and single-datagram sends.
use super::{batch::send_from, reply::ReplySocket};
use crate::os::io::AsRawSocket;
use anyhow::Result;
use butterpollo_media_policy::network_pacing::FrameRetryBudget;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use windows::Win32::Networking::WinSock::*;

/// Default UDP send buffer applied by [`configure_udp`] (matches WebRTC media).
pub const SEND_BUFFER_DEFAULT: usize = 4 << 20;

pub fn configure_udp(socket: &UdpSocket) -> Result<()> {
    let disabled = 0u32;
    let mut returned = 0;
    // SAFETY: The borrowed socket stays open, `disabled` is the 4-byte input buffer, and the call
    // is synchronous with no output buffer.
    if unsafe {
        WSAIoctl(
            SOCKET(socket.as_raw_socket() as usize),
            SIO_UDP_CONNRESET,
            Some((&disabled as *const u32).cast()),
            4,
            None,
            0,
            &mut returned,
            None,
            None,
        )
    } == SOCKET_ERROR
    {
        // SAFETY: WSAGetLastError only reads this thread's last Winsock error.
        return Err(std::io::Error::from_raw_os_error(unsafe { WSAGetLastError() }.0).into());
    }
    // Vibepollo's video socket buffer: 4 MiB absorbs startup keyframe and
    // initial audio bursts without the non-blocking socket refusing them.
    socket2::SockRef::from(socket).set_send_buffer_size(SEND_BUFFER_DEFAULT)?;
    Ok(())
}

/// Set whether this socket refuses to fragment its later datagrams:
/// `IP_DONTFRAGMENT` and `IPV6_DONTFRAG`, so an oversized probe packet fails
/// with WSAEMSGSIZE at the sender instead of being fragmented and lost whole
/// on a hop that cannot reassemble it. Both options are tried because a
/// dual-stack socket carries both families; the one the socket does not carry
/// refuses its option harmlessly. The PyroWave probe sets it on its own socket
/// and clears it again; the shared video socket never sets it, since the flag
/// would govern every stream using that process-wide socket.
pub fn set_dont_fragment(socket: &UdpSocket, enabled: bool) -> Result<()> {
    let raw = SOCKET(socket.as_raw_socket() as usize);
    let value = u32::from(enabled).to_ne_bytes();
    let mut applied = false;
    let mut last = None;
    for (level, option) in [(IPPROTO_IP, IP_DONTFRAGMENT), (IPPROTO_IPV6, IPV6_DONTFRAG)] {
        // SAFETY: the borrowed socket stays open, and the option takes this 4-byte BOOL.
        if unsafe { setsockopt(raw, level.0, option, Some(&value)) } == SOCKET_ERROR {
            // SAFETY: WSAGetLastError only reads this thread's last Winsock error.
            let error = unsafe { WSAGetLastError() };
            // A family the socket does not carry refuses only its own option.
            if !matches!(error, WSAENOPROTOOPT | WSAEINVAL | WSAEPROTONOSUPPORT) {
                return Err(std::io::Error::from_raw_os_error(error.0).into());
            }
            last = Some(error);
        } else {
            applied = true;
        }
    }
    if applied {
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(last.unwrap_or(WSAEINVAL).0).into())
    }
}

/// Send errors meaning the PC has no route to the peer (e.g. Wi-Fi or mobile
/// hotspot dropped), as opposed to a full local socket send buffer.
pub(super) fn route_unavailable(error: WSA_ERROR) -> bool {
    matches!(
        error,
        WSAENETDOWN
            | WSAENETUNREACH
            | WSAENETRESET
            | WSAEHOSTUNREACH
            | WSAEHOSTDOWN
            | WSAEADDRNOTAVAIL
    )
}

/// Send errors after which the socket still works and only these datagrams
/// are lost: a full send buffer, no buffer space, or a route that is down for
/// the moment. Vibepollo drops the packets and keeps streaming; so do we.
pub(super) fn transient(error: WSA_ERROR) -> bool {
    matches!(error, WSAEWOULDBLOCK | WSAENOBUFS | WSAECONNRESET) || route_unavailable(error)
}

/// Outcome of one datagram send that does not end the stream on transient errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DatagramSend {
    Sent,
    Refused,
    RouteUnavailable,
}

impl DatagramSend {
    pub fn is_sent(self) -> bool {
        matches!(self, Self::Sent)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SegmentedFailure {
    DisableOffload,
    FallbackDatagrams,
    DropBatch,
    Fatal,
}

pub(super) fn classify_segmented_error(error: WSA_ERROR) -> SegmentedFailure {
    if [WSAEINVAL, WSAENOPROTOOPT, WSAEOPNOTSUPP, WSAEMSGSIZE].contains(&error) {
        SegmentedFailure::DisableOffload
    } else if matches!(error, WSAENOBUFS | WSAEWOULDBLOCK) {
        // When the kernel send buffer can accept individual 1-1.4 KB datagrams but not an
        // entire 64 KiB GSO segment (45-63 packets), fall back per datagram so at most a
        // handful of packets drop (repaired by 20% FEC) instead of discarding the whole batch.
        SegmentedFailure::FallbackDatagrams
    } else if transient(error) {
        SegmentedFailure::DropBatch
    } else {
        SegmentedFailure::Fatal
    }
}

/// A send or receive error that loses only this datagram; the socket keeps
/// working. A receive also reports a datagram too large for its buffer this
/// way (WSAEMSGSIZE) after discarding it.
pub fn datagram_lost(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::WouldBlock
        || error.raw_os_error().is_some_and(|code| {
            let code = WSA_ERROR(code);
            transient(code) || code == WSAEMSGSIZE
        })
}

/// How long one send, or all of one batch's sends together, wait for room in
/// a full socket buffer before dropping. Per datagram, 64 refused datagrams
/// would hold the sender for 256 ms. Video instead counts the time waiting
/// for socket space across all batches of a frame ([`super::Batch::begin_frame`]).
pub const WRITABLE_WAIT: std::time::Duration = std::time::Duration::from_millis(4);
pub(super) const BUFFER_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(1);
/// High-resolution retry step for a socket that is not yet writable within the
/// sub-millisecond tail of its budget, or on the first refusal.
pub(super) const WRITABLE_RETRY_DELAY: std::time::Duration = std::time::Duration::from_micros(200);
/// Default shared transient `WSAENOBUFS` retry budget for one audio send pass.
pub const AUDIO_ENOBUFS_WAIT: std::time::Duration = std::time::Duration::from_millis(12);

/// Shared retry deadline across one datagram send pass (such as all audio
/// packets captured in one pass) so a congested socket does not multiply waits
/// per packet beyond one audio interval.
pub struct DatagramPass {
    until: std::time::Instant,
    enobufs_until: std::time::Instant,
    pub(super) deadline: Option<std::time::Instant>,
    pub(super) enobufs_deadline: Option<std::time::Instant>,
    pub(super) backoff_timer: Option<crate::os_helpers::Timer>,
}

impl std::fmt::Debug for DatagramPass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DatagramPass")
            .field("until", &self.until)
            .field("enobufs_until", &self.enobufs_until)
            .field("deadline", &self.deadline)
            .field("enobufs_deadline", &self.enobufs_deadline)
            .field("has_backoff_timer", &self.backoff_timer.is_some())
            .finish()
    }
}

impl DatagramPass {
    /// Start a pass capped at [`WRITABLE_WAIT`] for `WSAEWOULDBLOCK` and
    /// `enobufs_wait` for `WSAENOBUFS`.
    pub fn new(enobufs_wait: std::time::Duration) -> Self {
        let now = std::time::Instant::now();
        Self {
            until: now + WRITABLE_WAIT,
            enobufs_until: now + enobufs_wait,
            deadline: None,
            enobufs_deadline: None,
            backoff_timer: None,
        }
    }

    /// Start a new pass reusing any previously allocated backoff timer handle.
    pub fn reset(&mut self, enobufs_wait: std::time::Duration) {
        let now = std::time::Instant::now();
        self.until = now + WRITABLE_WAIT;
        self.enobufs_until = now + enobufs_wait;
        self.deadline = None;
        self.enobufs_deadline = None;
    }
}

/// The writable wait left to one send call, started at its first full buffer.
#[derive(Default)]
pub(super) struct WaitBudget<'a> {
    /// Video counts only time blocked inside `buffer_available`. Audio
    /// passes and standalone datagrams keep their absolute deadlines below.
    pub(super) frame: Option<FrameRetryBudget>,
    pub(super) deadline: Option<std::time::Instant>,
    /// Absolute deadline of an audio send pass, if one is active.
    pub(super) pass_until: Option<std::time::Instant>,
    /// Optional wider window for transient driver pressure on audio sends.
    pub(super) enobufs_deadline: Option<std::time::Instant>,
    pub(super) enobufs_until: Option<std::time::Instant>,
    /// Full-buffer refusals seen by this send call.
    pub(super) refusals: u32,
    /// Borrowed reusable timer owned by [`DatagramPass`].
    pub(super) backoff_timer: Option<&'a mut Option<crate::os_helpers::Timer>>,
    /// Owned timer, returned to [`super::Batch`] for reuse after each video send.
    pub(super) owned_timer: Option<crate::os_helpers::Timer>,
}
impl<'a> WaitBudget<'a> {
    /// The absolute deadlines and reusable timer of an audio send pass.
    pub(super) fn for_pass(
        until: Option<std::time::Instant>,
        deadline: Option<std::time::Instant>,
        enobufs_until: Option<std::time::Instant>,
        enobufs_deadline: Option<std::time::Instant>,
        backoff_timer: Option<&'a mut Option<crate::os_helpers::Timer>>,
    ) -> Self {
        Self {
            deadline,
            pass_until: until,
            enobufs_deadline,
            enobufs_until,
            backoff_timer,
            ..Default::default()
        }
    }
    fn timer(&mut self) -> Option<&crate::os_helpers::Timer> {
        let slot = match &mut self.backoff_timer {
            Some(slot) => &mut **slot,
            None => &mut self.owned_timer,
        };
        if slot.is_none() {
            *slot = crate::os_helpers::Timer::new().ok();
        }
        slot.as_ref()
    }
    #[cfg(test)]
    pub(super) fn has_timer(&self) -> bool {
        match &self.backoff_timer {
            Some(slot) => slot.is_some(),
            None => self.owned_timer.is_some(),
        }
    }
    /// Standalone datagrams get one short wait from the first refusal.
    fn deadline_at(&mut self, now: std::time::Instant) -> std::time::Instant {
        let wait = now + WRITABLE_WAIT;
        *self
            .deadline
            .get_or_insert(self.pass_until.map_or(wait, |until| until.max(wait)))
    }
    pub(super) fn deadline_for(
        &mut self,
        now: std::time::Instant,
        enobufs: bool,
    ) -> std::time::Instant {
        if let Some(frame) = &mut self.frame {
            frame.deadline(now, enobufs)
        } else if enobufs && (self.enobufs_until.is_some() || self.enobufs_deadline.is_some()) {
            let wait = now + WRITABLE_WAIT;
            *self
                .enobufs_deadline
                .get_or_insert(self.enobufs_until.map_or(wait, |until| until.max(wait)))
        } else {
            self.deadline_at(now)
        }
    }
    /// Count a full-buffer refusal; true from the second on, when the retry
    /// should pause first. A socket can poll writable and still refuse a
    /// large segmented batch, and polling alone would spin on it.
    fn refused_again(&mut self) -> bool {
        self.refusals += 1;
        self.refusals > 1
    }
    /// Milliseconds to wait for a full buffer now; 0 once the budget is spent.
    pub(super) fn take(&mut self, now: std::time::Instant) -> i32 {
        let left = self.remaining(now, false);
        if self.frame.is_some() {
            // WSAPoll takes whole milliseconds. Never round a video retry
            // beyond what is left. Shorter waits use writable_tail.
            left.as_millis() as i32
        } else {
            left.as_micros().div_ceil(1000) as i32
        }
    }
    /// Time left in the wait budget for the next retry (`enobufs` chooses the
    /// separate transient no-buffer window).
    pub(super) fn remaining(
        &mut self,
        now: std::time::Instant,
        enobufs: bool,
    ) -> std::time::Duration {
        self.deadline_for(now, enobufs)
            .saturating_duration_since(now)
    }
    /// Reserve a short pause only when it leaves time for the retry.
    pub(super) fn backoff_for(
        &mut self,
        now: std::time::Instant,
        enobufs: bool,
    ) -> Option<std::time::Instant> {
        let retry = now + BUFFER_RETRY_DELAY;
        (retry < self.deadline_for(now, enobufs)).then_some(retry)
    }
    #[cfg(test)]
    pub(super) fn backoff_at(&mut self, now: std::time::Instant) -> Option<std::time::Instant> {
        self.backoff_for(now, false)
    }
}

/// Wait until `socket` has a datagram to read, or `timeout_ms` passes;
/// returns whether one is there. Unlike a fixed sleep, input waiting on the
/// socket is handled the moment it arrives.
pub fn wait_readable(socket: crate::os::io::RawSocket, timeout_ms: i32) -> std::io::Result<bool> {
    wait_readable_sockets([socket], timeout_ms)
}

/// Include host feedback in the same wait as incoming control traffic.
pub fn wait_readable_or_wake(
    socket: crate::os::io::RawSocket,
    wake: crate::os::io::RawSocket,
    timeout_ms: i32,
) -> std::io::Result<bool> {
    wait_readable_sockets([socket, wake], timeout_ms)
}

/// Wait until any of `sockets` has a datagram to read, or `timeout_ms` passes
/// (`-1` waits indefinitely with zero timer wakeups); returns per-socket readiness.
pub fn wait_readable_many<const N: usize>(
    sockets: [crate::os::io::RawSocket; N],
    timeout_ms: i32,
) -> std::io::Result<[bool; N]> {
    let mut poll = sockets.map(|socket| WSAPOLLFD {
        fd: SOCKET(socket as usize),
        events: POLLRDNORM,
        revents: WSAPOLL_EVENT_FLAGS(0),
    });
    // SAFETY: `poll` holds N entries and outlives the call; a stale socket only makes
    // WSAPoll fail.
    match unsafe { WSAPoll(poll.as_mut_ptr(), N as u32, timeout_ms) } {
        ready if ready >= 0 => Ok(poll.map(|entry| entry.revents.0 != 0)),
        _ => Err(std::io::Error::from_raw_os_error(
            // SAFETY: WSAGetLastError only reads this thread's last Winsock error.
            unsafe { WSAGetLastError() }.0,
        )),
    }
}

fn wait_readable_sockets<const N: usize>(
    sockets: [crate::os::io::RawSocket; N],
    timeout_ms: i32,
) -> std::io::Result<bool> {
    Ok(wait_readable_many(sockets, timeout_ms)?
        .into_iter()
        .any(|ready| ready))
}

#[derive(Clone, Copy, Default)]
pub struct WritableWaits {
    pub count: u64,
    pub elapsed: std::time::Duration,
    /// Last transient socket refusal, including one followed by a successful retry.
    pub last_error: i32,
}

/// ENOBUFS can come from transport/driver allocation pressure while the socket
/// still polls writable. Pause briefly before a retry rather than hot-polling
/// that readiness bit or dropping an entire segmented batch immediately. A
/// repeated WSAEWOULDBLOCK pauses the same way before it polls again.
pub(super) fn buffer_available(
    socket: &UdpSocket,
    error: WSA_ERROR,
    budget: &mut WaitBudget<'_>,
    mut trace: Option<&mut WritableWaits>,
) -> bool {
    if let Some(trace) = trace.as_mut() {
        trace.last_error = error.0;
    }
    let again = budget.refused_again();
    let ready = if error == WSAEWOULDBLOCK {
        (!again || pause(budget, false, trace.as_deref_mut())) && writable(socket, budget, trace)
    } else {
        debug_assert_eq!(error, WSAENOBUFS);
        pause(budget, true, trace)
    };
    if let Some(frame) = &mut budget.frame {
        frame.finish_wait(std::time::Instant::now());
    }
    ready
}

/// Wait [`BUFFER_RETRY_DELAY`] if the budget leaves time for a retry after
/// it; false when it does not.
fn pause(budget: &mut WaitBudget<'_>, enobufs: bool, trace: Option<&mut WritableWaits>) -> bool {
    let started = std::time::Instant::now();
    let Some(retry_at) = budget.backoff_for(started, enobufs) else {
        return false;
    };
    let Some(timer) = budget.timer() else {
        return false;
    };
    timer.until(retry_at);
    let finished = std::time::Instant::now();
    if let Some(trace) = trace {
        trace.count += 1;
        trace.elapsed += finished.saturating_duration_since(started);
    }
    // A delayed timer wake must not revive an expired batch budget.
    finished < budget.deadline_for(started, enobufs)
}

/// A successful UDP send must never be repeated. Retry buffer pressure for as
/// long as the caller's budget allows, so a socket that is full for a moment
/// (a busy CPU, a late transmit completion) carries the batch instead of
/// losing it; `wait` paces the retries ([`buffer_available`] pauses 1 ms
/// before each after the first). All other errors retain their existing
/// drop/fatal handling.
pub(super) fn send_with_retry<T>(
    mut send: impl FnMut() -> std::result::Result<T, WSA_ERROR>,
    mut wait: impl FnMut(WSA_ERROR) -> bool,
) -> std::result::Result<T, WSA_ERROR> {
    loop {
        match send() {
            Err(error) if [WSAEWOULDBLOCK, WSAENOBUFS].contains(&error) && wait(error) => continue,
            result => return result,
        }
    }
}

/// Poll `socket` for writability up to `timeout_ms`; 0 probes readiness once.
fn poll_writable(socket: &UdpSocket, timeout_ms: i32) -> bool {
    let mut poll = [WSAPOLLFD {
        fd: SOCKET(socket.as_raw_socket() as usize),
        events: POLLWRNORM,
        revents: WSAPOLL_EVENT_FLAGS(0),
    }];
    // SAFETY: `poll` is a one-element array that outlives the call, for a socket the borrow keeps
    // open.
    (unsafe { WSAPoll(poll.as_mut_ptr(), 1, timeout_ms) }) > 0
        && poll[0].revents.0 & POLLWRNORM.0 != 0
}

/// Poll writability in the sub-millisecond (or first-refusal) tail. `clock`
/// is injected as a test seam so a delayed timer wake past the deadline can be
/// simulated without sleeping past the budget.
pub(super) fn writable_tail(
    budget: &mut WaitBudget<'_>,
    mut now: std::time::Instant,
    mut remaining: std::time::Duration,
    mut clock: impl FnMut() -> std::time::Instant,
    mut poll: impl FnMut() -> bool,
) -> bool {
    loop {
        // Check expiry before every poll: a late timer wake must not revive a
        // spent budget by polling a now-writable socket again.
        if remaining.is_zero() {
            return false;
        }
        if poll() {
            // Even a poll that returns ready after the deadline has expired
            // must not authorize a retry past the budget.
            return !budget.remaining(clock(), false).is_zero();
        }
        let wait = WRITABLE_RETRY_DELAY.min(remaining);
        match budget.timer() {
            Some(timer) => timer.until(now + wait),
            None => std::thread::sleep(wait),
        }
        now = clock();
        remaining = budget.remaining(now, false);
    }
}

pub(super) fn writable(
    socket: &UdpSocket,
    budget: &mut WaitBudget<'_>,
    trace: Option<&mut WritableWaits>,
) -> bool {
    let now = std::time::Instant::now();
    let remaining = budget.remaining(now, false);
    if remaining.is_zero() {
        return false;
    }
    let started = trace.as_ref().map(|_| std::time::Instant::now());
    let ready = if remaining < BUFFER_RETRY_DELAY || budget.refusals == 1 {
        // A sub-millisecond tail (or the first refusal, before the repeated
        // refusal backoff starts) must not round up to a full 1 ms WSAPoll:
        // probe readiness at once and wait in bounded sub-millisecond steps on
        // the high-resolution timer while the socket stays full.
        writable_tail(budget, now, remaining, std::time::Instant::now, || {
            poll_writable(socket, 0)
        })
    } else {
        let timeout_ms = budget.take(now);
        timeout_ms != 0
            && budget.remaining(now, false) != std::time::Duration::ZERO
            && poll_writable(socket, timeout_ms)
            && budget.remaining(std::time::Instant::now(), false) != std::time::Duration::ZERO
    };
    if let (Some(trace), Some(started)) = (trace, started) {
        trace.count += 1;
        trace.elapsed += started.elapsed();
    }
    ready
}

/// One datagram from `source`, retried once when the socket buffer is full
/// and frees up within `budget`. The inner error is Winsock's.
pub(super) fn send_one(
    socket: &UdpSocket,
    packet: &[u8],
    peer: SocketAddr,
    source: Option<IpAddr>,
    budget: &mut WaitBudget<'_>,
    trace: Option<&mut WritableWaits>,
) -> Result<std::result::Result<(), WSA_ERROR>> {
    let send = || send_from(socket, packet, peer, source);
    let mut trace = trace;
    let result = send_with_retry(send, |error| {
        buffer_available(socket, error, budget, trace.as_deref_mut())
    });
    Ok(match result {
        Ok(size) => {
            anyhow::ensure!(
                size == packet.len(),
                "Winsock returned an incomplete UDP datagram"
            );
            Ok(())
        }
        Err(error) => Err(error),
    })
}

fn send_datagram_budget(
    socket: &ReplySocket,
    packet: &[u8],
    peer: SocketAddr,
    budget: &mut WaitBudget<'_>,
) -> Result<DatagramSend> {
    let (result, _) = socket.send_pinned(peer, socket.source(peer), |source| {
        send_one(socket, packet, peer, source, budget, None)
    })?;
    match result {
        Ok(()) => Ok(DatagramSend::Sent),
        Err(error) if route_unavailable(error) => Ok(DatagramSend::RouteUnavailable),
        Err(error) if transient(error) => Ok(DatagramSend::Refused),
        Err(error) => Err(std::io::Error::from_raw_os_error(error.0).into()),
    }
}

/// Shared wait budget across a group of datagrams sent via [`send_datagram_with_wait`].
#[derive(Default)]
pub struct DatagramWait(WaitBudget<'static>);

/// One datagram, from the address `peer` reached, sharing `wait` so a stalled
/// socket blocks at most [`WRITABLE_WAIT`] across the whole group; `Ok(false)`
/// when a transient error dropped it.
pub fn send_datagram_with_wait(
    socket: &ReplySocket,
    packet: &[u8],
    peer: SocketAddr,
    wait: &mut DatagramWait,
) -> Result<bool> {
    send_datagram_budget(socket, packet, peer, &mut wait.0).map(DatagramSend::is_sent)
}

/// One datagram, from the address `peer` reached; `Ok(false)` when a
/// transient error dropped it.
pub fn send_datagram(socket: &ReplySocket, packet: &[u8], peer: SocketAddr) -> Result<bool> {
    send_datagram_with_wait(socket, packet, peer, &mut DatagramWait::default())
}

/// One datagram using a [`DatagramPass`] shared across a capture pass so
/// `WSAENOBUFS` can recover while persistent refusal fails subsequent packets
/// immediately without multiplying retry sleeps.
pub fn send_datagram_pass(
    socket: &ReplySocket,
    packet: &[u8],
    peer: SocketAddr,
    pass: &mut DatagramPass,
) -> Result<bool> {
    send_datagram_pass_outcome(socket, packet, peer, pass).map(DatagramSend::is_sent)
}

/// Like [`send_datagram_pass`], distinguishing a full socket buffer from an
/// unreachable network route.
pub fn send_datagram_pass_outcome(
    socket: &ReplySocket,
    packet: &[u8],
    peer: SocketAddr,
    pass: &mut DatagramPass,
) -> Result<DatagramSend> {
    let mut budget = WaitBudget::for_pass(
        Some(pass.until),
        pass.deadline,
        Some(pass.enobufs_until),
        pass.enobufs_deadline,
        Some(&mut pass.backoff_timer),
    );
    let outcome = send_datagram_budget(socket, packet, peer, &mut budget)?;
    let ok = outcome.is_sent();
    let deadline = budget.deadline;
    let enobufs_deadline = budget.enobufs_deadline;
    drop(budget);
    pass.deadline = deadline.filter(|_| !ok);
    pass.enobufs_deadline = enobufs_deadline.filter(|_| !ok);
    Ok(outcome)
}
