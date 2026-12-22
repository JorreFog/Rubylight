//! Route reachability checks and retry waits before a recovery attempt.
//!
//! A Wi-Fi network often returns before it has an address toward the PC (DHCP after the
//! reconnect), so recovery waits for a route, checking every [`ROUTE_RETRY_MS`], instead of
//! failing at once and backing off.
//!
//! A link can also be up and pass nothing. A check that gets no answer waits too, for a few seconds
//! ([`SILENT_HOLD_MS`]), but only when this PC answered a check in time on this network since the
//! player started the stream ([`stream_started`]). A PC whose HTTP port is blocked, or one behind a
//! satellite link, never did, and its attempts start at once.

use std::io::{self, ErrorKind};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use nightjar_policy::recovery::{
    ROUTE_PROBE_TIMEOUT_MS, ROUTE_RETRY_MS, RouteWait, SILENT_HOLD_MS,
};

use crate::session::local_address_toward;

/// [`route_problem`]'s answer for a PC that answered in time before and is silent now. A fixed
/// text, so that it passes Android's callback unchanged and [`wait_for_route`] knows it again.
/// `NightjarJni.ROUTE_SILENT` repeats it, to name the PC instead of the network.
pub const SILENT: &str = "the PC does not answer";

/// How often [`stream_started`] checks before it leaves the PC as one that never answered.
const START_CHECKS: u32 = 3;

/// Outcome of waiting for a route to the PC before a recovery attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteWaitOutcome {
    /// Start the attempt: the PC answered, or nothing says that waiting longer helps.
    Reachable,
    Exhausted,
    Cancelled,
}

/// A route check's immediate no-route error: no address toward the PC (yet). A check that
/// times out (a slow link, or a closed port, which Windows retries before it says so) or fails
/// otherwise is no reason to wait for a route: the attempt itself decides, loudly, at once or
/// after the short wait for a silent PC ([`SILENT`]).
pub fn route_missing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::NetworkUnreachable | ErrorKind::HostUnreachable | ErrorKind::AddrNotAvailable
    )
}

/// A PC that answered a check in time, and the local address the check left from.
struct Answer {
    host: String,
    remote: SocketAddr,
    local: IpAddr,
}

/// The in-time answers since each PC's stream was started by the player. Never stored: another
/// run of the app starts without any.
struct Answers(Vec<Answer>);

static ANSWERS: Mutex<Answers> = Mutex::new(Answers(Vec::new()));

fn lock(known: &Mutex<Answers>) -> MutexGuard<'_, Answers> {
    known.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Answers {
    fn knows(&self, host: &str, remote: SocketAddr, local: IpAddr) -> bool {
        self.0.iter().any(|answer| {
            answer.host == host && answer.remote == remote && same_network(answer.local, local)
        })
    }

    fn remember(&mut self, host: &str, remote: SocketAddr, local: IpAddr) {
        if !self.knows(host, remote, local) {
            self.0.push(Answer {
                host: host.to_owned(),
                remote,
                local,
            });
        }
    }

    fn forget(&mut self, host: &str) {
        self.0.retain(|answer| answer.host != host);
    }
}

/// Whether two local addresses are on one network: the same address, or for IPv6, whose devices
/// change the second half of theirs, the same /64. Every network has the link-local one.
fn same_network(a: IpAddr, b: IpAddr) -> bool {
    match (a, b) {
        (IpAddr::V6(x), IpAddr::V6(y)) if !x.is_unicast_link_local() => {
            x.segments()[..4] == y.segments()[..4]
        }
        _ => a == b,
    }
}

/// What a route check asks of the OS (tests replace it).
trait Network {
    fn connect(&self, remote: SocketAddr) -> io::Result<()>;
    /// The address a connection toward `remote` leaves from now.
    fn local(&self, remote: SocketAddr) -> Option<IpAddr>;
}

struct OsNetwork;

impl Network for OsNetwork {
    fn connect(&self, remote: SocketAddr) -> io::Result<()> {
        TcpStream::connect_timeout(&remote, Duration::from_millis(ROUTE_PROBE_TIMEOUT_MS)).map(drop)
    }

    fn local(&self, remote: SocketAddr) -> Option<IpAddr> {
        local_address_toward(remote).ok().map(|local| local.ip())
    }
}

/// `address` without the brackets of an IPv6 literal.
fn host_name(address: &str) -> &str {
    let trimmed = address.trim();
    trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed)
}

/// Whether a check's result came from the PC: a refusal is an answer too.
fn answered(result: &io::Result<()>) -> bool {
    match result {
        Ok(()) => true,
        Err(error) => error.kind() == ErrorKind::ConnectionRefused,
    }
}

/// Why there is no route toward the PC's HTTP port yet ([`route_missing`], or the name does not
/// resolve), [`SILENT`] when it answered in time before on this network and does not now, or
/// `None` to go on with the attempt: an answer, refused included, and also any other check that
/// timed out or failed.
pub fn route_problem(address: &str, port: u16) -> Option<String> {
    let host = host_name(address);
    match (host, port).to_socket_addrs() {
        Ok(found) => check_route(host, found, &OsNetwork, &ANSWERS),
        Err(error) => Some(error.to_string()),
    }
}

fn check_route(
    host: &str,
    remotes: impl Iterator<Item = SocketAddr>,
    network: &dyn Network,
    known: &Mutex<Answers>,
) -> Option<String> {
    let mut any = false;
    let mut silent = false;
    let mut last_missing = None;
    for remote in remotes {
        any = true;
        let result = network.connect(remote);
        let local = network.local(remote);
        if answered(&result) {
            if let Some(local) = local {
                lock(known).remember(host, remote, local);
            }
            return None;
        }
        match result {
            Err(error) if route_missing(&error) => last_missing = Some(error.to_string()),
            Err(error)
                if error.kind() == ErrorKind::TimedOut
                    && local.is_some_and(|local| lock(known).knows(host, remote, local)) =>
            {
                silent = true;
            }
            _ => return None,
        }
    }
    if silent {
        Some(SILENT.to_owned())
    } else if !any {
        Some(format!("{host} did not resolve"))
    } else {
        last_missing
    }
}

/// A stream toward the PC started: checks in the background whether the PC's HTTP port answers in
/// time on this network, which a later [`route_problem`] needs to know. `by_player` is false for an
/// automatic reconnect, which keeps what the stream before it learned; the player's own start
/// forgets it.
pub fn stream_started(address: &str, port: u16, by_player: bool) {
    let host = host_name(address).to_owned();
    if by_player {
        lock(&ANSWERS).forget(&host);
    }
    // Without the thread the PC stays one that never answered: its attempts start at once.
    let _ = std::thread::Builder::new()
        .name("nightjar-route-check".into())
        .spawn(move || {
            for check in 0..START_CHECKS {
                if check > 0 {
                    std::thread::sleep(Duration::from_millis(ROUTE_RETRY_MS));
                }
                let Ok(remotes) = (host.as_str(), port).to_socket_addrs() else {
                    continue;
                };
                if learn_route(&host, remotes, &OsNetwork, &ANSWERS) {
                    return;
                }
            }
        });
}

/// Remembers every address of the PC that answers in time now. Whether one did.
fn learn_route(
    host: &str,
    remotes: impl Iterator<Item = SocketAddr>,
    network: &dyn Network,
    known: &Mutex<Answers>,
) -> bool {
    let mut any = false;
    for remote in remotes {
        if !answered(&network.connect(remote)) {
            continue;
        }
        if let Some(local) = network.local(remote) {
            lock(known).remember(host, remote, local);
            any = true;
        }
    }
    any
}

/// Waits until the PC is reachable, `deadline_ms` is reached, or `cancelled()` / `sleep_ms`
/// interrupts the wait. A `probe` that says [`SILENT`] waits for [`SILENT_HOLD_MS`] at most.
pub fn wait_for_route(
    deadline_ms: u64,
    now_ms: &dyn Fn() -> u64,
    probe: &dyn Fn() -> Option<String>,
    cancelled: &dyn Fn() -> bool,
    sleep_ms: &dyn Fn(u64) -> bool,
    log_info: &dyn Fn(&str),
    log_warn: &dyn Fn(&str),
) -> RouteWaitOutcome {
    let started_ms = now_ms();
    let mut wait = RouteWait::new(deadline_ms);
    let mut told_no_route = false;
    let mut told_silent = false;
    while !cancelled() {
        let checked_at = now_ms();
        let unreachable = probe();
        let after_probe = now_ms();
        let silent = unreachable.as_deref() == Some(SILENT);
        let next = if silent {
            wait.next_silent(checked_at, after_probe)
        } else {
            wait.next(after_probe, unreachable.is_none())
        };
        match next {
            Some(0) if silent => {
                log_info(&format!(
                    "Recovery: the PC still does not answer after {} ms, trying anyway",
                    after_probe.saturating_sub(started_ms)
                ));
                return RouteWaitOutcome::Reachable;
            }
            Some(0) => {
                if wait.unreachable_checks() > 0 {
                    log_info(&format!(
                        "Recovery: the PC is reachable again after {} ms",
                        after_probe.saturating_sub(started_ms)
                    ));
                }
                return RouteWaitOutcome::Reachable;
            }
            None => {
                log_warn(&format!(
                    "Recovery: the PC stayed unreachable until the recovery window ended: {}",
                    unreachable.unwrap_or_default()
                ));
                return RouteWaitOutcome::Exhausted;
            }
            Some(next) => {
                if silent && !told_silent {
                    told_silent = true;
                    log_info(&format!(
                        "Recovery: the PC answered before on this network and does not now, \
                         checking every {ROUTE_RETRY_MS} ms for up to {SILENT_HOLD_MS} ms"
                    ));
                } else if !silent && !told_no_route {
                    told_no_route = true;
                    log_info(&format!(
                        "Recovery: no route to the PC yet ({}), checking every {} ms",
                        unreachable.unwrap_or_default(),
                        ROUTE_RETRY_MS
                    ));
                }
                let delay = next.saturating_sub(after_probe.saturating_sub(checked_at));
                if !sleep_ms(delay) {
                    return RouteWaitOutcome::Cancelled;
                }
            }
        }
    }
    RouteWaitOutcome::Cancelled
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::net::{Ipv4Addr, TcpListener};

    #[test]
    fn only_an_immediate_no_route_error_waits_for_the_route() {
        for kind in [
            ErrorKind::NetworkUnreachable,
            ErrorKind::HostUnreachable,
            ErrorKind::AddrNotAvailable,
        ] {
            assert!(route_missing(&io::Error::from(kind)), "{kind:?}");
        }
        for kind in [
            ErrorKind::TimedOut,
            ErrorKind::ConnectionRefused,
            ErrorKind::ConnectionReset,
            ErrorKind::Other,
        ] {
            assert!(!route_missing(&io::Error::from(kind)), "{kind:?}");
        }
        #[cfg(windows)]
        let (unreachable, timed_out) = ([10051, 10065, 10049], 10060);
        #[cfg(not(windows))]
        let (unreachable, timed_out) = (
            [libc::ENETUNREACH, libc::EHOSTUNREACH, libc::EADDRNOTAVAIL],
            libc::ETIMEDOUT,
        );
        for code in unreachable {
            assert!(route_missing(&io::Error::from_raw_os_error(code)), "{code}");
        }
        assert!(!route_missing(&io::Error::from_raw_os_error(timed_out)));
    }

    #[test]
    fn route_problem_allows_listening_port_and_flags_bad_host() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert_eq!(route_problem("127.0.0.1", port), None);
        assert!(route_problem("invalid.invalid.", port).is_some());
        // Bracketed IPv6 literal must not fail DNS/parse due to brackets.
        if let Ok(v6) = std::net::TcpListener::bind("[::1]:0") {
            let v6_port = v6.local_addr().unwrap().port();
            assert_eq!(route_problem("[::1]", v6_port), None);
        }
    }

    #[test]
    fn wait_for_route_handles_reachable_exhausted_and_cancelled() {
        let now = Cell::new(100_u64);
        let probes = Cell::new(0_u32);
        let infos = RefCell::new(Vec::new());
        let warns = RefCell::new(Vec::new());
        let outcome = wait_for_route(
            2_000,
            &|| now.get(),
            &|| {
                let n = probes.get();
                probes.set(n + 1);
                if n < 2 {
                    Some("No route to host".into())
                } else {
                    None
                }
            },
            &|| false,
            &|ms| {
                now.set(now.get() + ms);
                true
            },
            &|msg| infos.borrow_mut().push(msg.to_owned()),
            &|msg| warns.borrow_mut().push(msg.to_owned()),
        );
        assert_eq!(outcome, RouteWaitOutcome::Reachable);
        assert_eq!(infos.borrow().len(), 2);
        assert!(warns.borrow().is_empty());

        now.set(1_000);
        let exhausted = wait_for_route(
            1_600,
            &|| now.get(),
            &|| Some("unreachable".into()),
            &|| false,
            &|ms| {
                now.set(now.get() + ms);
                true
            },
            &|_| {},
            &|_| {},
        );
        assert_eq!(exhausted, RouteWaitOutcome::Exhausted);

        let cancelled = wait_for_route(
            2_000,
            &|| 100,
            &|| Some("unreachable".into()),
            &|| false,
            &|_| false,
            &|_| {},
            &|_| {},
        );
        assert_eq!(cancelled, RouteWaitOutcome::Cancelled);
    }

    const V4: &str = "192.0.2.7:47989";
    const V6: &str = "[2001:db8:7::7]:47989";
    const HOME: &str = "192.0.2.20";

    /// Remote addresses with how each answers (`None`: in time), and the device's own address.
    struct FakeNetwork {
        remotes: Vec<(SocketAddr, Option<ErrorKind>)>,
        local: IpAddr,
    }

    impl Network for FakeNetwork {
        fn connect(&self, remote: SocketAddr) -> io::Result<()> {
            let (_, error) = self.remotes.iter().find(|(a, _)| *a == remote).unwrap();
            error.map_or(Ok(()), |kind| Err(kind.into()))
        }

        fn local(&self, _: SocketAddr) -> Option<IpAddr> {
            Some(self.local)
        }
    }

    fn network(local: &str, remotes: &[(&str, Option<ErrorKind>)]) -> FakeNetwork {
        FakeNetwork {
            remotes: remotes
                .iter()
                .map(|(remote, error)| (remote.parse().unwrap(), *error))
                .collect(),
            local: local.parse().unwrap(),
        }
    }

    fn check(network: &FakeNetwork, known: &Mutex<Answers>) -> Option<String> {
        let remotes = network.remotes.iter().map(|(remote, _)| *remote);
        check_route("pc.test", remotes, network, known)
    }

    fn learn(network: &FakeNetwork, known: &Mutex<Answers>) -> bool {
        let remotes = network.remotes.iter().map(|(remote, _)| *remote);
        learn_route("pc.test", remotes, network, known)
    }

    fn nothing_known() -> Mutex<Answers> {
        Mutex::new(Answers(Vec::new()))
    }

    const TIMED_OUT: Option<ErrorKind> = Some(ErrorKind::TimedOut);

    #[test]
    fn a_pc_that_never_answered_in_time_is_not_waited_for() {
        // A blocked HTTP port or a satellite link: every check times out, at the start too.
        let known = nothing_known();
        let silent = network(HOME, &[(V4, TIMED_OUT)]);
        assert!(!learn(&silent, &known));
        assert_eq!(check(&silent, &known), None);
        assert_eq!(check(&silent, &known), None);
    }

    #[test]
    fn a_pc_that_answered_before_and_is_silent_now_is_waited_for() {
        for answer in [None, Some(ErrorKind::ConnectionRefused)] {
            // Learned at the stream's start, or by the check of a reconnect.
            for at_start in [true, false] {
                let known = nothing_known();
                let answers = network(HOME, &[(V4, answer)]);
                if at_start {
                    assert!(learn(&answers, &known));
                } else {
                    assert_eq!(check(&answers, &known), None);
                }
                let silent = network(HOME, &[(V4, TIMED_OUT)]);
                assert_eq!(check(&silent, &known).as_deref(), Some(SILENT));
                assert_eq!(check(&answers, &known), None);
                // Another failure says nothing about silence: the attempt decides.
                let reset = network(HOME, &[(V4, Some(ErrorKind::ConnectionReset))]);
                assert_eq!(check(&reset, &known), None);
            }
        }
    }

    #[test]
    fn another_network_or_pc_does_not_count_as_answered() {
        let known = nothing_known();
        assert!(learn(&network(HOME, &[(V4, None)]), &known));
        let elsewhere = network("198.51.100.4", &[(V4, TIMED_OUT)]);
        assert_eq!(check(&elsewhere, &known), None);
        // Back on the first one, where it had answered.
        let home = network(HOME, &[(V4, TIMED_OUT)]);
        assert_eq!(check(&home, &known).as_deref(), Some(SILENT));
        let other = network(HOME, &[("192.0.2.8:47989", TIMED_OUT)]);
        assert_eq!(check(&other, &known), None);
    }

    #[test]
    fn the_players_own_start_forgets_only_that_pc() {
        let known = nothing_known();
        let answers = network(HOME, &[(V4, None)]);
        let remote: SocketAddr = V4.parse().unwrap();
        assert!(learn(&answers, &known));
        assert!(learn(&answers, &known));
        assert_eq!(lock(&known).0.len(), 1);
        lock(&known).remember("other.test", remote, answers.local);
        lock(&known).forget("pc.test");
        assert_eq!(check(&network(HOME, &[(V4, TIMED_OUT)]), &known), None);
        assert!(lock(&known).knows("other.test", remote, answers.local));
    }

    #[test]
    fn a_started_stream_forgets_only_when_the_player_started_it() {
        // A name no lookup accepts: the check fails at once, and no other test shares its memory.
        let (host, remote, local) = ("pc\0test", V4.parse().unwrap(), HOME.parse().unwrap());
        lock(&ANSWERS).remember(host, remote, local);
        stream_started(host, 47989, false);
        assert!(lock(&ANSWERS).knows(host, remote, local));
        stream_started(host, 47989, true);
        assert!(!lock(&ANSWERS).knows(host, remote, local));
    }

    #[test]
    fn every_address_of_the_pc_is_asked_before_it_counts_as_silent() {
        let known = nothing_known();
        assert!(learn(&network(HOME, &[(V6, None), (V4, None)]), &known));
        let v4_only = network(HOME, &[(V6, TIMED_OUT), (V4, None)]);
        assert_eq!(check(&v4_only, &known), None);
        let neither = network(HOME, &[(V6, TIMED_OUT), (V4, TIMED_OUT)]);
        assert_eq!(check(&neither, &known).as_deref(), Some(SILENT));
        let no_v6_route = network(
            HOME,
            &[(V6, Some(ErrorKind::NetworkUnreachable)), (V4, TIMED_OUT)],
        );
        assert_eq!(check(&no_v6_route, &known).as_deref(), Some(SILENT));
    }

    #[test]
    fn a_new_ipv6_address_on_the_same_network_is_the_same_network() {
        let same = |a: &str, b: &str| same_network(a.parse().unwrap(), b.parse().unwrap());
        assert!(same("2001:db8:1:2::a", "2001:db8:1:2:9::b"));
        assert!(!same("2001:db8:1:2::a", "2001:db8:1:3::a"));
        assert!(same("fe80::1", "fe80::1"));
        assert!(!same("fe80::1", "fe80::2"));
        assert!(same("192.0.2.20", "192.0.2.20"));
        assert!(!same("192.0.2.20", "192.0.2.21"));
        assert!(!same("192.0.2.20", "2001:db8::1"));
    }

    /// Runs a wait whose checks answer `probe(time)`, a silent one after its whole timeout.
    /// Returns the outcome, when it ended and what it logged.
    fn wait(
        deadline_ms: u64,
        probe: impl Fn(u64) -> Option<&'static str>,
        cancelled: impl Fn(u64) -> bool,
    ) -> (RouteWaitOutcome, u64, Vec<String>) {
        let now = Cell::new(0_u64);
        let lines = RefCell::new(Vec::new());
        let outcome = wait_for_route(
            deadline_ms,
            &|| now.get(),
            &|| {
                let problem = probe(now.get());
                if problem == Some(SILENT) {
                    now.set(now.get() + ROUTE_PROBE_TIMEOUT_MS);
                }
                problem.map(str::to_owned)
            },
            &|| cancelled(now.get()),
            &|ms| {
                now.set(now.get() + ms);
                true
            },
            &|line| lines.borrow_mut().push(line.to_owned()),
            &|line| lines.borrow_mut().push(line.to_owned()),
        );
        (outcome, now.get(), lines.into_inner())
    }

    #[test]
    fn a_silent_pc_is_waited_for_until_it_answers() {
        let (outcome, ended, lines) = wait(60_000, |t| (t < 2_300).then_some(SILENT), |_| false);
        assert_eq!((outcome, ended), (RouteWaitOutcome::Reachable, 2_500));
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[1].contains("reachable again"), "{lines:?}");
    }

    #[test]
    fn an_attempt_starts_anyway_after_five_seconds_of_silence() {
        let (outcome, ended, lines) = wait(60_000, |_| Some(SILENT), |_| false);
        assert_eq!(
            (outcome, ended),
            (
                RouteWaitOutcome::Reachable,
                SILENT_HOLD_MS + ROUTE_PROBE_TIMEOUT_MS
            )
        );
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[1].contains("trying anyway"), "{lines:?}");
    }

    #[test]
    fn no_route_after_silence_keeps_the_long_wait() {
        let probe = |t: u64| match t {
            0..1_000 => Some(SILENT),
            1_000..20_000 => Some("No route to host"),
            _ => None,
        };
        let (outcome, ended, lines) = wait(60_000, probe, |_| false);
        assert_eq!((outcome, ended), (RouteWaitOutcome::Reachable, 20_000));
        assert_eq!(lines.len(), 3, "{lines:?}");
        // A PC that is off alternates between the two, which must not hold the attempt for good.
        let off = |t: u64| {
            Some(if t % 3_500 < 3_000 {
                SILENT
            } else {
                "No route to host"
            })
        };
        let (outcome, ended, _) = wait(60_000, off, |_| false);
        assert_eq!((outcome, ended), (RouteWaitOutcome::Reachable, 5_900));
    }

    #[test]
    fn silence_ends_with_a_cancel_or_the_recovery_window() {
        let (outcome, ended, _) = wait(60_000, |_| Some(SILENT), |t| t >= 1_000);
        assert_eq!((outcome, ended), (RouteWaitOutcome::Cancelled, 1_000));
        let (outcome, ended, _) = wait(2_000, |_| Some(SILENT), |_| false);
        assert_eq!((outcome, ended), (RouteWaitOutcome::Exhausted, 2_300));
    }
}
