//! The host's sessions: launches waiting for their clients, live streams
//! and the ones being torn down.
use super::{Launch, Role, Session, Transport};
use anyhow::{Result, bail};
use butterpollo_media_policy::rtsp::Negotiated;
use std::{
    collections::BTreeMap,
    net::IpAddr,
    sync::Arc,
    time::{Duration, Instant},
};

pub struct Sessions<P = (), A = ()> {
    pub pending: BTreeMap<String, Launch<P, A>>,
    pub active: BTreeMap<String, Arc<Session<P, A>>>,
    pub teardown: BTreeMap<String, Instant>,
    /// Since when each stream told to stop has been seen in `active`: its thread has not begun
    /// its teardown yet ([`Sessions::reap_stuck_teardown`]).
    stopping: BTreeMap<String, Instant>,
    /// Told when a launch is queued or a stream starts ([`Sessions::with_waker`]).
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
    idle_watch: Option<Arc<()>>,
}

/// A local confirmation must not survive even a short-lived stream. This
/// observation cannot hold the host open or block a launch.
pub struct IdleWatch(std::sync::Weak<()>);

impl IdleWatch {
    pub fn current(&self) -> bool {
        self.0.strong_count() != 0
    }
}
impl<P, A> Default for Sessions<P, A> {
    fn default() -> Self {
        Self {
            pending: BTreeMap::new(),
            active: BTreeMap::new(),
            teardown: BTreeMap::new(),
            stopping: BTreeMap::new(),
            waker: None,
            idle_watch: None,
        }
    }
}
impl<P, A> Sessions<P, A> {
    /// `waker` is called, with the sessions locked, whenever a launch is queued or a
    /// stream starts: a loop that idles while the host has no sessions wakes for them.
    pub fn with_waker(mut self, waker: impl Fn() + Send + Sync + 'static) -> Self {
        self.waker = Some(Arc::new(waker));
        self
    }
    fn wake(&mut self) {
        self.idle_watch = None;
        if let Some(waker) = &self.waker {
            waker();
        }
    }
    /// Remove the launches whose clients never started their streams, each
    /// with a warning: the device got a launch reply and then gave up.
    #[must_use = "drop expired launches after releasing the sessions lock"]
    pub fn expire(&mut self) -> Vec<Launch<P, A>> {
        let expired = self.remove_pending(|p| !p.live());
        for launch in &expired {
            tracing::warn!(
                client = %launch.client.name,
                id = %launch.id,
                claimed = launch.claimed_until.is_some(),
                "launch expired before its stream started"
            );
        }
        expired
    }
    /// An authenticated RTSP request for launch `id` claims it: the launch
    /// then waits [`RTSP_LEASE`] for the next request, even past
    /// [`LAUNCH_WAIT`], up to [`CLAIM_LIMIT`]. A launch still being prepared,
    /// expired, replaced or already started is refused; the request of a
    /// running stream (its TEARDOWN) passes. Only [`Sessions::start`]
    /// consumes a launch, once.
    pub fn claim(&mut self, id: &str) -> Result<()> {
        let Some(launch) = self.pending.get_mut(id) else {
            if self.active.get(id).is_some_and(|s| !s.stopping()) {
                return Ok(());
            }
            bail!("the launch was replaced, canceled or already started");
        };
        launch.claimable()?;
        launch.claimed_until = Some(launch.lease(Instant::now()));
        Ok(())
    }
    fn remove_pending(
        &mut self,
        mut matches: impl FnMut(&Launch<P, A>) -> bool,
    ) -> Vec<Launch<P, A>> {
        let removed: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, p)| matches(p))
            .map(|(id, _)| id.clone())
            .collect();
        removed
            .iter()
            .filter_map(|id| self.pending.remove(id))
            .collect()
    }
    /// Withdraw a client's launches and streams in one role. Moonlight starts a
    /// stream only after abandoning its previous one, which may never have
    /// connected or may not have timed out yet; either would otherwise block
    /// the new attempt. Returns the removed launches for restoration after unlocking.
    #[must_use = "drop canceled launches after releasing the sessions lock"]
    pub fn supersede(&mut self, client: &str, role: Role) -> Vec<Launch<P, A>> {
        self.stop_role(role, Some(client))
    }
    /// Queue a launch, replacing the same client's earlier launch in its role.
    /// Drop the returned launches after releasing the sessions lock.
    pub fn queue(&mut self, launch: Launch<P, A>) -> Result<Vec<Launch<P, A>>> {
        let replaced =
            |p: &Launch<P, A>| p.client.uuid == launch.client.uuid && p.role == launch.role;
        let streaming = self
            .active
            .values()
            .filter(|s| !s.stopping() && !replaced(&s.launch))
            .count();
        if self
            .pending
            .values()
            .filter(|p| p.live() && !replaced(p))
            .count()
            + streaming
            >= 16
        {
            bail!("session limit reached");
        }
        let mut canceled = self.supersede(&launch.client.uuid, launch.role);
        canceled.extend(self.pending.insert(launch.id.clone(), launch));
        self.wake();
        Ok(canceled)
    }
    /// Authentication and negotiation snapshots only. `start` consumes the
    /// stored pending launch, including its platform preparation, at PLAY.
    pub fn rtsp_for_peer(&self, peer: IpAddr) -> Vec<Launch<P, A>> {
        let canonical = peer.to_canonical();
        self.pending
            .values()
            .filter(|p| p.claimable().is_ok() && p.peer.to_canonical() == canonical)
            .chain(
                self.active
                    .values()
                    .filter(|s| {
                        !s.stopping()
                            && (s.client_ip() == canonical
                                || (s.launch.rtsp_encrypted
                                    && s.launch.peer.to_canonical() == canonical))
                    })
                    .map(|s| &s.launch),
            )
            .map(Launch::rtsp_snapshot)
            .collect()
    }
    pub fn start(
        &mut self,
        launch: Launch<P, A>,
        config: Negotiated,
    ) -> Result<Arc<Session<P, A>>> {
        // RTSP authenticates before awaiting the request. Recheck the stored
        // launch at PLAY so a stale snapshot cannot revive an expired launch,
        // or start one still being prepared. Leave expired preparations for
        // expire() to release outside the lock.
        match self.pending.get(&launch.id) {
            None => bail!("launch expired or already consumed"),
            Some(pending) => pending.claimable()?,
        }
        let launch = self.pending.remove(&launch.id).unwrap();
        let s = Session::new(launch, config);
        self.active.insert(s.launch.id.clone(), s.clone());
        self.wake();
        Ok(s)
    }
    pub fn begin_teardown(&mut self, session: &Session<P, A>) {
        self.active.remove(&session.launch.id);
        self.teardown
            .insert(session.launch.id.clone(), Instant::now());
    }
    /// Forget teardowns older than `max_age` and return their session ids. A stream told to stop
    /// whose thread does not get as far as its teardown, stuck in a driver call, is forgotten too,
    /// `max_age` after this first saw it stopping, but not returned: its game stays open, for its
    /// device could not come back to it until now.
    ///
    /// A teardown normally leaves this map when its stream thread finishes
    /// (`stream/video/teardown.rs`); one wedged forever would otherwise
    /// keep [`Sessions::owns_capture`] busy and every launch of that
    /// session answering 503 STILL_CLOSING. Reaping the entry only
    /// forgets the marker: the wedged thread still holds its own
    /// resources until it ends or the host restarts, and its later
    /// removal is a no-op. The caller stops the session's app and logs.
    pub fn reap_stuck_teardown(&mut self, max_age: Duration, now: Instant) -> Vec<String> {
        let stopping = |id: &String| self.active.get(id).is_some_and(|s| s.stopping());
        self.stopping.retain(|id, _| stopping(id));
        for (id, session) in &self.active {
            if session.stopping() && !self.stopping.contains_key(id) {
                self.stopping.insert(id.clone(), now);
            }
        }
        let older = |since: &BTreeMap<String, Instant>| -> Vec<String> {
            since
                .iter()
                .filter(|(_, since)| now.duration_since(**since) > max_age)
                .map(|(id, _)| id.clone())
                .collect()
        };
        let stuck = older(&self.teardown);
        for id in stuck.iter().chain(&older(&self.stopping)) {
            self.teardown.remove(id);
            self.active.remove(id);
            tracing::error!(
                session = %id,
                max_age_seconds = max_age.as_secs(),
                "stream teardown exceeded its bound; forgetting it so later launches are not blocked forever"
            );
        }
        stuck
    }
    pub fn fail_start(&mut self, session: &Session<P, A>, reason: impl Into<String>) {
        session.fail(reason);
        self.active.remove(&session.launch.id);
    }
    #[must_use = "drop canceled launches after releasing the sessions lock"]
    pub fn request_stop(&mut self, id: Option<&str>) -> Vec<Launch<P, A>> {
        let canceled =
            self.remove_pending(|p| id.is_none_or(|id| p.client.uuid == id || p.id == id));
        for s in self.active.values() {
            if id.is_none_or(|id| s.launch.client.uuid == id || s.launch.id == id) {
                s.stop();
            }
        }
        canceled
    }
    pub fn owns_capture(&self) -> bool {
        !self.pending.is_empty() || !self.active.is_empty() || !self.teardown.is_empty()
    }

    /// Capture one uninterrupted interval without a launch, stream or teardown.
    pub fn watch_idle(&mut self) -> Option<IdleWatch> {
        if self.owns_capture() {
            return None;
        }
        Some(IdleWatch(Arc::downgrade(
            self.idle_watch.get_or_insert_with(|| Arc::new(())),
        )))
    }
    /// No stream runs, tears down or is about to start. Unlike
    /// `owns_capture`, an expired launch that nothing has removed yet, such
    /// as one the client abandoned, does not count.
    pub fn idle(&self) -> bool {
        self.active.is_empty()
            && self.teardown.is_empty()
            && !self.pending.values().any(Launch::live)
    }
    /// A non-guest, non-guest-room stream launch waits for its client, or is still being prepared.
    pub fn stream_pending(&self) -> bool {
        self.pending.values().any(|p| {
            p.role == Role::Stream && p.live() && p.guest().is_none() && !p.is_guest_room()
        })
    }
    /// The devices with a running (not stopping) non-guest, non-guest-room stream session.
    pub fn streaming_devices(&self) -> std::collections::BTreeSet<String> {
        self.active
            .values()
            .filter(|s| {
                s.launch.role == Role::Stream
                    && !s.stopping()
                    && s.launch.guest().is_none()
                    && !s.launch.is_guest_room()
            })
            .map(|s| s.launch.client.uuid.clone())
            .collect()
    }
    /// The devices whose non-guest, non-guest-room stream launch waits for its client or is still
    /// being prepared. [`Sessions::start`] moves one to the streaming devices under the same lock.
    pub fn launching_devices(&self) -> std::collections::BTreeSet<String> {
        self.pending
            .values()
            .filter(|p| {
                p.role == Role::Stream && p.live() && p.guest().is_none() && !p.is_guest_room()
            })
            .map(|p| p.client.uuid.clone())
            .collect()
    }
    /// A new session over one transport ends the sessions of the other in the same role: a
    /// WebRTC stream and a Moonlight stream never run together, whichever came first. Sessions
    /// of the same transport follow the per-client rules of `supersede`. A Nucleus Co-op stream
    /// streams a game window of its own and is never ended this way.
    #[must_use = "drop canceled launches after releasing the sessions lock"]
    pub fn supersede_other_transport(
        &mut self,
        role: Role,
        transport: Transport,
    ) -> Vec<Launch<P, A>> {
        let other =
            |l: &Launch<P, A>| l.role == role && l.transport != transport && l.nucleus.is_none();
        let canceled = self.remove_pending(&other);
        for s in self.active.values() {
            if other(&s.launch) {
                s.stop();
            }
        }
        canceled
    }
    /// Whether another device has a live session of this transport and role: pending, or running
    /// and not stopping. A PC-owned guest room never blocks a normal stream, which ends it.
    pub fn held_by_other(&self, role: Role, transport: Transport, client: &str) -> bool {
        let other = |l: &Launch<P, A>| {
            l.role == role
                && l.transport == transport
                && l.client.uuid != client
                && !l.is_guest_room()
        };
        self.pending.values().any(|p| p.live() && other(p))
            || self
                .active
                .values()
                .any(|s| !s.stopping() && other(&s.launch))
    }
    /// Stops any open PC-owned browser guest room (`Launch::is_guest_room`) when a normal stream
    /// starts on either transport.
    #[must_use = "drop canceled launches after releasing the sessions lock"]
    pub fn supersede_guest_rooms(&mut self) -> Vec<Launch<P, A>> {
        let is_room = |l: &Launch<P, A>| l.is_guest_room();
        let canceled = self.remove_pending(&is_room);
        for s in self.active.values() {
            if is_room(&s.launch) {
                s.stop();
            }
        }
        canceled
    }
    /// Whether any live (non-stopping) or pending `Role::Stream` session currently exists.
    pub fn has_stream_session(&self) -> bool {
        self.pending
            .values()
            .any(|p| p.live() && p.role == Role::Stream)
            || self
                .active
                .values()
                .any(|s| !s.stopping() && s.launch.role == Role::Stream)
    }
    /// The devices with a running plain stream, by name: `Role::Stream` and not Nucleus Co-op's
    /// or a background one. These are the streams Continue here moves.
    pub fn plain_streams(&self) -> BTreeMap<String, String> {
        self.active
            .values()
            .filter(|s| {
                !s.stopping()
                    && s.launch.plain_stream()
                    && s.launch.guest().is_none()
                    && !s.launch.is_guest_room()
            })
            .map(|s| (s.launch.client.uuid.clone(), s.launch.client.name.clone()))
            .collect()
    }
    /// The devices whose plain stream is about to start, by name.
    pub fn plain_launches(&self) -> BTreeMap<String, String> {
        self.pending
            .values()
            .filter(|p| p.live() && p.plain_stream() && p.guest().is_none() && !p.is_guest_room())
            .map(|p| (p.client.uuid.clone(), p.client.name.clone()))
            .collect()
    }
    /// Whether another device's plain WebRTC stream runs: the one guests watch.
    pub fn plain_webrtc_of_other(&self, client: &str) -> bool {
        self.active.values().any(|s| {
            !s.stopping()
                && s.launch.plain_stream()
                && !s.launch.is_guest_room()
                && s.launch.transport == Transport::WebRtc
                && s.launch.client.uuid != client
        })
    }
    /// Whether another device's plain WebRTC stream runs or is about to: what a Moonlight stream of
    /// this device would end (`supersede_other_transport`).
    pub fn plain_webrtc_held_by_other(&self, client: &str) -> bool {
        self.plain_webrtc_of_other(client)
            || self.pending.values().any(|p| {
                p.live()
                    && p.plain_stream()
                    && !p.is_guest_room()
                    && p.transport == Transport::WebRtc
                    && p.client.uuid != client
            })
    }
    /// Continue here: stop every other device's plain stream and launch. A Nucleus Co-op or
    /// background stream, an Input-only or Remote Monitor session, a guest's stream
    /// ([`crate::multiclient`]) and the caller's own stay.
    #[must_use = "drop canceled launches after releasing the sessions lock"]
    pub fn stop_plain_streams_of_others(&mut self, client: &str) -> Vec<Launch<P, A>> {
        let other =
            |l: &Launch<P, A>| l.plain_stream() && l.guest().is_none() && l.client.uuid != client;
        let canceled = self.remove_pending(other);
        for s in self.active.values() {
            if other(&s.launch) {
                s.stop();
            }
        }
        canceled
    }
    #[must_use = "drop canceled launches after releasing the sessions lock"]
    pub fn stop_role(&mut self, role: Role, client: Option<&str>) -> Vec<Launch<P, A>> {
        let canceled =
            self.remove_pending(|p| p.role == role && client.is_none_or(|id| p.client.uuid == id));
        for s in self.active.values() {
            if s.launch.role == role && client.is_none_or(|id| id == s.launch.client.uuid) {
                s.stop();
            }
        }
        canceled
    }
    /// Stop non-Nucleus host `Role::Stream` sessions and pending launches without
    /// disrupting concurrent Nucleus Co-op/background, Remote Monitor, or InputOnly sessions.
    #[must_use = "drop canceled launches after releasing the sessions lock"]
    pub fn stop_host_streams(&mut self) -> Vec<Launch<P, A>> {
        let host_stream = |l: &Launch<P, A>| l.role == Role::Stream && l.nucleus.is_none();
        let canceled = self.remove_pending(host_stream);
        for s in self.active.values() {
            if host_stream(&s.launch) {
                s.stop();
            }
        }
        canceled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Client;
    use std::net::Ipv4Addr;

    fn test_launch(id: &str, uuid: &str, peer: IpAddr) -> Launch<(), ()> {
        Launch {
            id: id.into(),
            client: Client {
                name: uuid.into(),
                cert: String::new(),
                uuid: uuid.into(),
                perm: 0,
                enabled: true,
                extra: Default::default(),
            },
            peer,
            app_id: 1,
            background: None,
            key: [0; 16],
            key_id: 1,
            ping: String::new(),
            connect_data: 1,
            role: Role::Stream,
            created: Instant::now(),
            rtsp_encrypted: true,
            rtsp_counter: Default::default(),
            rtsp_received: Default::default(),
            preparation: Default::default(),
            limiter_policy: Default::default(),
            vrr_requested: false,
            host_audio: false,
            requested_rate: 60_000,
            options: Default::default(),
            audio_preparation: Default::default(),
            preparing: Default::default(),
            transport: Transport::GameStream,
            roaming_offered: Default::default(),
            multilink_offered: Default::default(),
            claimed_until: None,
            nucleus: None,
            held: None,
            warnings: Default::default(),
        }
    }

    #[test]
    fn idle_watch_never_revives_after_a_launch_or_host_restart() {
        let mut sessions = Sessions::default();
        let first = sessions.watch_idle().unwrap();
        let second = sessions.watch_idle().unwrap();
        assert!(first.current() && second.current());
        let launch = test_launch("test", "guest", Ipv4Addr::LOCALHOST.into());
        drop(sessions.queue(launch.clone()).unwrap());
        assert!(!first.current() && !second.current());
        assert!(sessions.watch_idle().is_none());
        let active = sessions.start(launch, Negotiated::default()).unwrap();
        assert!(sessions.watch_idle().is_none());
        sessions.begin_teardown(&active);
        assert!(sessions.watch_idle().is_none());
        sessions.teardown.clear();
        let fresh = sessions.watch_idle().unwrap();
        assert!(fresh.current() && !first.current());
        drop(sessions);
        assert!(!fresh.current());
    }

    #[test]
    fn rtsp_for_peer_follows_roamed_client_ip_and_canonical_v4() {
        let mut sessions = Sessions::default();
        let initial = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10));
        let roamed = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 20));
        let launch = test_launch("s1", "owner", initial);
        let canceled = sessions.queue(launch.clone()).unwrap();
        assert!(canceled.is_empty());
        let session = sessions.start(launch, Negotiated::default()).unwrap();

        assert_eq!(sessions.rtsp_for_peer(initial).len(), 1);
        session.roamed(roamed, Instant::now());
        // Encrypted RTSP still authenticates by key from the original launch peer too.
        assert_eq!(sessions.rtsp_for_peer(initial).len(), 1);
        assert_eq!(sessions.rtsp_for_peer(roamed).len(), 1);
        let mapped = IpAddr::V6(Ipv4Addr::new(10, 0, 0, 20).to_ipv6_mapped());
        assert_eq!(sessions.rtsp_for_peer(mapped).len(), 1);

        // Legacy unencrypted RTSP only follows the roamed peer address.
        let mut plain = test_launch("s2", "plain", initial);
        plain.rtsp_encrypted = false;
        let _ = sessions.queue(plain.clone()).unwrap();
        let plain_session = sessions.start(plain, Negotiated::default()).unwrap();
        plain_session.roamed(roamed, Instant::now());
        assert!(sessions.rtsp_for_peer(initial).iter().all(|l| l.id != "s2"));
        assert!(sessions.rtsp_for_peer(roamed).iter().any(|l| l.id == "s2"));
    }

    #[test]
    fn streaming_devices_excludes_guest_sessions() {
        let mut sessions = Sessions::default();
        let peer = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let owner = test_launch("owner-s", "owner", peer);
        let mut guest = test_launch("guest-s", "guest", peer);
        guest
            .options
            .insert(crate::multiclient::LAUNCH_OPTION.into(), "1".into());
        let _ = sessions.queue(owner.clone()).unwrap();
        let _ = sessions.queue(guest.clone()).unwrap();
        assert_eq!(sessions.launching_devices(), ["owner".to_owned()].into());
        let _owner_session = sessions.start(owner, Negotiated::default()).unwrap();
        let _guest_session = sessions.start(guest, Negotiated::default()).unwrap();

        let devices = sessions.streaming_devices();
        assert!(devices.contains("owner"));
        assert!(!devices.contains("guest"));
    }

    #[test]
    fn a_stuck_teardown_is_reaped_after_its_bound_and_a_fresh_one_is_kept() {
        let mut sessions = Sessions::<(), ()>::default();
        sessions.teardown.insert("stuck".into(), Instant::now());
        sessions.teardown.insert("fresh".into(), Instant::now());
        // Nothing older than a minute is reaped yet.
        assert!(
            sessions
                .reap_stuck_teardown(Duration::from_secs(60), Instant::now())
                .is_empty()
        );
        // Backdating the stuck entry past the bound reaps only it.
        let old = Instant::now() - Duration::from_secs(61);
        sessions.teardown.insert("stuck".into(), old);
        let reaped = sessions.reap_stuck_teardown(Duration::from_secs(60), Instant::now());
        assert_eq!(reaped, ["stuck"]);
        assert!(!sessions.teardown.contains_key("stuck"));
        assert!(sessions.teardown.contains_key("fresh"));
        assert!(sessions.owns_capture(), "the fresh teardown still counts");
    }

    #[test]
    fn a_stream_stuck_before_its_teardown_does_not_block_launches_for_good() {
        let mut sessions = Sessions::<(), ()>::default();
        let peer = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let start = |sessions: &mut Sessions<(), ()>, id: &str| {
            let session = Session::new(test_launch(id, id, peer), Negotiated::default());
            sessions.active.insert(id.into(), session.clone());
            session
        };
        let stuck = start(&mut sessions, "stuck");
        start(&mut sessions, "streaming");
        let bound = Duration::from_secs(60);
        let now = Instant::now();
        // However long a stream runs: its time counts from when it was told to stop.
        assert!(sessions.reap_stuck_teardown(bound, now).is_empty());
        stuck.stop();
        let told = now + bound * 60;
        assert!(sessions.reap_stuck_teardown(bound, told).is_empty());
        assert!(sessions.reap_stuck_teardown(bound, told + bound).is_empty());
        let after = told + bound + Duration::from_secs(1);
        // Not returned, or the caller would close the game the device wants to come back to.
        assert!(sessions.reap_stuck_teardown(bound, after).is_empty());
        assert!(sessions.active.contains_key("streaming"));
        assert!(!sessions.active.contains_key("stuck"));
        // Should its thread go on after all, launches wait for its teardown again.
        sessions.begin_teardown(&stuck);
        assert!(sessions.teardown.contains_key("stuck"));
    }

    #[test]
    fn streaming_launching_and_pending_exclude_guests_and_guest_rooms() {
        let mut sessions = Sessions::default();
        let peer = IpAddr::V4(Ipv4Addr::LOCALHOST);

        let mut guest = test_launch("guest-s", "guest", peer);
        guest
            .options
            .insert(crate::multiclient::LAUNCH_OPTION.into(), "1".into());

        let mut guest_room = test_launch("room-s", "room-host", peer);
        guest_room.transport = Transport::WebRtc;
        guest_room
            .options
            .insert(super::super::GUEST_ROOM_OPTION.into(), "1".into());

        let _ = sessions.queue(guest.clone()).unwrap();
        let _ = sessions.queue(guest_room.clone()).unwrap();

        assert!(!sessions.stream_pending());
        assert!(sessions.launching_devices().is_empty());

        let _guest_session = sessions.start(guest, Negotiated::default()).unwrap();
        let _room_session = sessions.start(guest_room, Negotiated::default()).unwrap();

        assert!(sessions.streaming_devices().is_empty());

        let owner = test_launch("owner-s", "owner", peer);
        let _ = sessions.queue(owner.clone()).unwrap();
        assert!(sessions.stream_pending());
        assert_eq!(sessions.launching_devices(), ["owner".to_owned()].into());

        let _owner_session = sessions.start(owner, Negotiated::default()).unwrap();
        assert!(!sessions.stream_pending());
        assert!(sessions.launching_devices().is_empty());
        assert_eq!(sessions.streaming_devices(), ["owner".to_owned()].into());
    }
}
