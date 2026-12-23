//! Main ENet control worker event loop, peer connect/disconnect lifecycle, and top-level
//! control packet dispatch.

use super::super::*;
use super::audio::handle_controller_audio;
use super::clipboard::{handle_clipboard_and_focus_packet, send_clipboard_and_focus_updates};
use super::cursor::{handle_cursor_packet, send_cursor_updates};
use super::extensions::{handle_extension_packet, send_extension_updates};
use super::haptics::{game_suspended, haptics_negotiated, send_audio_haptics, send_pad_feedback};
use super::input::{
    apply_guest_release, apply_input, ensure_input_ready, follow_session, handle_input_packet,
    inject_pending_inputs,
};
use super::peer::{ControlPeer, ReceiveScratch};
use super::qos::{handle_qos_packet, send_clock_syncs, tick_and_send_qos};
use super::socket::{
    CONTROL_EVENT_LIMIT, ControlLoopConfig, ControlSocket, NOTICE_ACK_WAIT, UnattendedSweep,
    control_wait_timeout, end_unattended_sessions, expire_controllers, follow_roam,
    tell_client_stopping,
};

impl Media {
    pub(in crate::stream) fn run_control(
        media: &Weak<Self>,
        h: Shared,
        bind: IpAddr,
        control_port: u16,
        control_wake: Arc<UdpSocket>,
        control_wake_receiver: &UdpSocket,
    ) -> Result<()> {
        let Some(initial) = media.upgrade() else {
            return Ok(());
        };
        let roam_seqs = initial.roam_seqs.clone();
        let second_paths = initial.second_paths.clone();
        drop(initial);
        let socket = Arc::new(ReplySocket::new(crate::network::udp(
            (bind, control_port).into(),
        )?)?);
        butterpollo_win_io::net::configure_udp(&socket)?;
        // Input from every client arrives here; the Windows default buffer is small.
        if let Err(error) = socket2::SockRef::from(&*socket).set_recv_buffer_size(1 << 20) {
            tracing::warn!(%error, "control socket receive buffer unchanged");
        }
        let raw_socket = butterpollo_win_io::os::io::AsRawSocket::as_raw_socket(&*socket);
        let raw_wake =
            butterpollo_win_io::os::io::AsRawSocket::as_raw_socket(control_wake_receiver);
        let mut control_socket = ControlSocket::new(socket.clone());
        control_socket.roaming = roaming::Roaming::remembering(roam_seqs);
        control_socket.multilink = second_path::MultiLink::sharing(second_paths);
        let mut host = Host::new(
            control_socket,
            HostSettings {
                peer_limit: 32,
                // Moonlight opens 48 channels (gamepads from 0x10, motion
                // from 0x20) and folds those above the host's limit onto
                // channel 0, where one lost ping holds up all controller
                // input. The previous host allowed the protocol maximum.
                channel_limit: 255,
                // Round up ENet's integer SRTT steps so host-side smoothed RTT
                // converges back to actual ping latency after a spike instead
                // of stalling up to 7 ms high (matches Nightjar).
                round_up_srtt: true,
                ..Default::default()
            },
        )?;
        let _com = ComGuard::new()?;
        let mut priority = None;
        let (commands, pending_commands) =
            std::sync::mpsc::sync_channel::<(Arc<Session>, crate::process::MenuRun)>(32);
        thread::Builder::new()
            .name("server commands".into())
            .spawn(move || {
                for (session, run) in pending_commands {
                    if session.stopping() {
                        continue;
                    }
                    if let Err(error) = run.start() {
                        tracing::warn!(%error, "configured server command failed");
                    }
                }
            })?;
        let monitor_switches = super::monitor_switch::spawn_worker(&h, &control_wake)?;
        let mut peers: HashMap<PeerID, ControlPeer> = HashMap::new();
        // Active sessions without a control peer, since when.
        let mut unattended: HashMap<String, Instant> = HashMap::new();
        // Keep the snapshot's allocation across high-rate input wakes. Sessions
        // are keyed by their immutable launch ID, so the IDs need no copies.
        let mut active_sessions: Vec<Arc<Session>> = Vec::new();
        // The couch menu workers, one per session.
        let mut menus = crate::couch_menu::Workers::default();
        let input_timer = butterpollo_win_graphics::timing::Timer::new()?;
        let mut feedback_at = Instant::now();
        let mut controller_cleanup = Instant::now();
        let mut unattended_sweep = UnattendedSweep::new(Instant::now());
        let mut scratch: ReceiveScratch = Default::default();
        let mut loop_config = ControlLoopConfig::load(&h);
        host.socket_mut()
            .roaming
            .set_enabled(loop_config.client_roaming);
        let mut injected_peers: Vec<PeerID> = Vec::new();
        let mut direct_inputs: Vec<(
            PeerID,
            [u8; rubylight_protocol::direct_input::MAX_PAYLOAD_BYTES],
            usize,
        )> = Vec::new();
        let mut enet_packet: Vec<u8> = Vec::new();
        while !h.stop.load(Ordering::Acquire) {
            let pass_started = Instant::now();
            while control_wake_receiver.recv(&mut [0]).is_ok() {}
            let Some(m) = media.upgrade() else {
                break;
            };
            // The host stops before `h.stop` is set (Ctrl+C): every client hears it, as it
            // would if the maintenance loop had set the flag.
            if m.shutdown_requested.load(Ordering::Acquire) {
                m.tell_clients_of_shutdown(&h, &mut host, &mut peers);
                // The clients told above have only `disconnect_later` queued, and a peer
                // whose session had already stopped was told nothing: end every peer now,
                // as the normal exit does, and send what telling them queued.
                for (peer, p) in std::mem::take(&mut peers) {
                    host.peer_mut(peer).disconnect_now(0);
                    drop(p);
                }
                host.flush();
                return Ok(());
            }
            if loop_config.refresh_on_version_change(&h) {
                host.socket_mut()
                    .roaming
                    .set_enabled(loop_config.client_roaming);
            }
            let ping_timeout = loop_config.ping_timeout;
            // Whether a peer went, so roaming forgets its addresses.
            let mut peers_went = false;
            // Whether a peer came, so the unattended sweep runs at once.
            let mut peers_came = false;
            #[cfg(any(test, feature = "test-support"))]
            if let Some(fixture) = h.reconnect_fixture() {
                fixture.hold_control();
                fixture.reset_peer(&mut host, &peers);
            }
            let mut disconnected = Vec::new();
            // Acknowledgements and anything else ENet sends wait until this
            // pass's input is applied.
            host.socket_mut().hold();
            // Bound each pass so a busy input peer cannot starve cleanup or feedback.
            let mut serviced = 0;
            for _ in 0..CONTROL_EVENT_LIMIT {
                let Some(event) = host.service()? else { break };
                serviced += 1;
                match event {
                    Event::Connect { peer, data } => {
                        let peer_id = peer.id();
                        if handle_connect(
                            &h,
                            &mut host,
                            ping_timeout,
                            &m.control_seqs,
                            m.control_seqs.direct_input(),
                            &mut peers,
                            peer_id,
                            data,
                        ) {
                            peers_came = true;
                        }
                    }
                    Event::Disconnect { peer, .. } => {
                        let peer_id = peer.id();
                        peers_went = true;
                        if let Some(p) =
                            handle_disconnect(&h, &socket, ping_timeout, &mut peers, peer)
                        {
                            disconnected.push(p);
                        }
                        let sock = host.socket_mut();
                        sock.direct_input.remove(peer_id);
                        sock.direct_inputs.retain(|(id, _, _)| *id != peer_id);
                    }
                    Event::Receive { peer, packet, .. } => {
                        // Copy the ENet payload out so we can drop the mutable borrow on `host`
                        // and drain any earlier direct-UDP datagrams intercepted during
                        // `host.service()` before dispatching this ENet packet.
                        let peer_id = peer.id();
                        enet_packet.clear();
                        enet_packet.extend_from_slice(packet.data());
                        drain_direct_inputs(
                            &h,
                            &mut host,
                            &mut peers,
                            &mut direct_inputs,
                            &mut scratch.2,
                        );
                        handle_receive(
                            &h,
                            &control_wake,
                            &commands,
                            m.control_seqs.direct_input(),
                            &mut peers,
                            &mut host,
                            peer_id,
                            &enet_packet,
                            &mut scratch,
                        );
                    }
                }
            }
            // Drain any remaining direct-UDP continuous input payloads intercepted after the
            // last ENet event (or when no ENet event arrived in this pass).
            drain_direct_inputs(
                &h,
                &mut host,
                &mut peers,
                &mut direct_inputs,
                &mut scratch.2,
            );
            // Input first, for every peer: none waits for periodic feedback, QoS, clipboard,
            // extension, or sweep work below.
            let received = host.socket().first_received;
            inject_pending_inputs(
                &h,
                &control_wake,
                &mut peers,
                &mut menus,
                &monitor_switches,
                received,
                &mut injected_peers,
            );
            for commit in host.socket_mut().roaming.take_commits() {
                follow_roam(&h, &m, &mut host, &peers, &socket, commit);
            }
            host.socket_mut().multilink.handle(
                &h,
                &socket,
                loop_config.multi_link,
                loop_config.multi_link_copies,
            );
            // Release held ENet ACKs and timestamped PINGs right after input injection
            // so ACKs never sit behind lazy injector creation, QoS, clipboard, or feedback
            // work inside `poll_peer`.
            host.socket_mut().release()?;
            let now = Instant::now();
            let poll_feedback = now >= feedback_at;
            if poll_feedback {
                feedback_at = now + Duration::from_millis(8);
            }
            let mut remove = vec![];
            for (peer_id, p) in &mut peers {
                let already_injected = injected_peers.contains(peer_id);
                if !poll_peer(
                    &h,
                    &socket,
                    &control_wake,
                    &commands,
                    &monitor_switches,
                    m.control_seqs.direct_input(),
                    &mut host,
                    *peer_id,
                    p,
                    ping_timeout,
                    poll_feedback,
                    received,
                    already_injected,
                    &mut menus,
                    &mut scratch,
                ) {
                    remove.push(*peer_id);
                }
            }
            host.socket_mut().release()?;
            if !scratch.0.is_empty() {
                send_clock_syncs(&mut host, &mut peers, &mut scratch.0);
                host.flush();
            }
            // Release held input now; gamepad workers unplug their pads asynchronously.
            drop(disconnected);
            peers_went |= !remove.is_empty();
            for peer in remove {
                if let Some(p) = peers.remove(&peer) {
                    crate::dsu::forget(&p.id);
                }
                let sock = host.socket_mut();
                sock.direct_input.remove(peer);
                sock.direct_inputs.retain(|(id, _, _)| *id != peer);
            }
            // Haptics from game audio, for the waveform controllers the game
            // leaves without haptics or rumble: after the input was applied
            // and the acks went out, so the analysis delays neither.
            send_audio_haptics(&h, &mut host, &mut peers);
            expire_controllers(&h, &mut controller_cleanup);
            let sweep_due = unattended_sweep.due(Instant::now(), peers_came || peers_went);
            if sweep_due && loop_config.refresh_housekeeping(&h) {
                host.socket_mut()
                    .roaming
                    .set_enabled(loop_config.client_roaming);
            }
            if sweep_due {
                host.socket_mut()
                    .multilink
                    .sweep(&h, &socket, loop_config.multi_link);
            }
            if peers_went && !host.socket().direct_input.is_empty() {
                host.socket_mut()
                    .direct_input
                    .retain(|peer_id| peers.contains_key(&peer_id));
            }
            if peers_went && host.socket().roaming.has_peers() {
                let live: Vec<SocketAddr> = host
                    .peers()
                    .filter(|peer| peer.state() != PeerState::Disconnected)
                    .filter_map(|peer| peer.address())
                    .collect();
                host.socket_mut()
                    .roaming
                    .retain_peers(&socket, |peer| live.contains(&peer));
            }
            if (peers_went || sweep_due) && (!m.roam_seqs.is_empty() || !m.control_seqs.is_empty())
            {
                // An ended launch never returns; sweep both on peer exit and periodically after
                // video teardown finishes so stopping launches do not stay pinned.
                let sessions = h.sessions.lock().unwrap();
                let roam_keys: Vec<[u8; 16]> = sessions
                    .active
                    .values()
                    .map(|s| s.launch.key)
                    .chain(sessions.pending.values().map(|l| l.key))
                    .collect();
                m.roam_seqs.retain_launches(roam_keys.iter());
                host.socket_mut().multilink.retain_launches(&roam_keys);
                let control_live: Vec<(String, [u8; 16])> = sessions
                    .active
                    .values()
                    .filter(|s| !s.stopping())
                    .map(|s| (s.launch.id.clone(), s.launch.key))
                    .chain(sessions.pending.values().map(|l| (l.id.clone(), l.key)))
                    .collect();
                m.control_seqs
                    .retain_launches(control_live.iter().map(|(id, key)| (id.as_str(), key)));
            }
            menus.retain(|id| {
                peers
                    .values()
                    .any(|p| p.id == id && p.session.as_ref().is_some_and(|s| !s.stopping()))
            });
            // A session whose client never connected control, or whose peer
            // this worker lost when it restarted, would otherwise hold the
            // encoder, capture and display forever (Sunshine times it out).
            // Its timeout is seconds long: input passes leave it to the timer.
            if sweep_due {
                active_sessions.extend(h.sessions.lock().unwrap().active.values().cloned());
                unattended.retain(|id, _| active_sessions.iter().any(|s| &s.launch.id == id));
                end_unattended_sessions(
                    &mut active_sessions,
                    |id| peers.values().any(|p| p.id == id),
                    &mut unattended,
                    ping_timeout,
                    &socket,
                );
            }
            host.flush();
            if peers.is_empty() {
                priority = None;
            } else if priority.is_none() {
                priority = Some((
                    Priority::input(),
                    butterpollo_win_graphics::timing::ProcessPriorityScope::enter(),
                ));
            }
            let idle_park = peers.is_empty()
                && can_idle_park(
                    true,
                    host.peers()
                        .any(|peer| peer.state() != PeerState::Disconnected),
                    unattended.is_empty(),
                    m.roam_seqs.is_empty(),
                    m.control_seqs.is_empty(),
                    h.controller_sessions.has_entries(),
                    h.sessions.lock().unwrap().active.is_empty(),
                );
            let now = Instant::now();
            // For `stream timings`: a pass, or a driver call in it, that held input up.
            let calls = butterpollo_input_policy::input_latency::DRIVER_CALLS.take();
            for session in peers.values().filter_map(|p| p.session.as_ref()) {
                session
                    .stats
                    .control_stalls
                    .record(now - pass_started, calls);
            }
            let timeout = if idle_park {
                -1
            } else {
                let due = if peers.is_empty() {
                    now + Duration::from_millis(250)
                } else {
                    peers
                        .values()
                        .flat_map(|p| {
                            [
                                p.injector.as_ref().and_then(Injector::next_due),
                                p.pads_wait.retry_at(),
                                p.couch.next_due(),
                                p.audio_haptics.arbiter.next_due(),
                                p.session.as_ref().and_then(|s| s.client_cursor.next_due()),
                            ]
                        })
                        .flatten()
                        .fold(feedback_at, Instant::min)
                };
                // And for the unattended sweep's timer.
                let due = due.min(unattended_sweep.next());
                control_wait_timeout(due.saturating_duration_since(now), serviced)
            };
            // Release strong `Arc<Media>` before blocking so dropping `Media` fires
            // `Drop`, pokes `control_wake`, and stops this worker immediately.
            drop(m);
            if butterpollo_win_io::net::wait_readable_or_wake(raw_socket, raw_wake, timeout)
                .is_err()
            {
                // A polling error must not spin the loop.
                let pause = if timeout < 0 {
                    250
                } else {
                    timeout.max(1) as u64
                };
                input_timer.until(now + Duration::from_millis(pause));
            }
        }
        // The host stops: every client hears its forwarded USB devices detach and the
        // 0x0109 termination through the path a normal stop uses, before the control
        // socket closes. `Media::clients_told_of_shutdown` waits a second for this.
        if let Some(m) = media.upgrade() {
            m.tell_clients_of_shutdown(&h, &mut host, &mut peers);
        }
        for (peer, p) in peers {
            host.peer_mut(peer).disconnect_now(0);
            drop(p);
        }
        Ok(())
    }

    /// Tells every client whose stream is live that the host stops, through the path a
    /// normal stop uses, waits briefly for them to acknowledge it, and records the count and
    /// time for [`Media::clients_told_of_shutdown`]. A session already stopping was told by
    /// the normal path, and its control peer may have gone with it.
    fn tell_clients_of_shutdown(
        &self,
        h: &Shared,
        host: &mut Host<ControlSocket>,
        peers: &mut HashMap<PeerID, ControlPeer>,
    ) {
        let started = Instant::now();
        let mut told = 0;
        for (peer_id, p) in peers.iter_mut() {
            let s = {
                let sessions = h.sessions.lock().unwrap();
                sessions.active.get(&p.id).cloned()
            }
            .or_else(|| p.session.clone());
            let Some(s) = s else { continue };
            if s.stopping() {
                continue;
            }
            if tell_client_stopping(h, host, *peer_id, p, &s) {
                told += 1;
            }
        }
        if told > 0 {
            host.flush();
            // ENet sends the disconnect `tell_client_stopping` queued only once the
            // termination is acknowledged. Wait for that (or a short deadline), so each
            // client dispatches the notice before the caller ends its peer: ending a peer
            // whose notice it has not dispatched drops the notice with its queue.
            let deadline = Instant::now() + NOTICE_ACK_WAIT;
            while Instant::now() < deadline
                && peers
                    .keys()
                    .any(|peer| host.peer(*peer).state() == PeerState::DisconnectLater)
            {
                let _ = host.service();
                thread::sleep(Duration::from_millis(1));
            }
        }
        self.shutdown_told.store(told, Ordering::Release);
        self.shutdown_elapsed_ms
            .store(started.elapsed().as_millis() as u64, Ordering::Release);
        self.shutdown_done.store(true, Ordering::Release);
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_connect(
    h: &Shared,
    host: &mut Host<ControlSocket>,
    ping_timeout: Duration,
    control_seqs: &super::super::ControlSeqMemory,
    direct_input_replays: &butterpollo_session::direct_input::DirectInputReplayMemory,
    peers: &mut HashMap<PeerID, ControlPeer>,
    peer_id: PeerID,
    data: u32,
) -> bool {
    // ENet can reuse a slot in the same service pass. Discard its old credentials and
    // queued plaintext even if the new connection will be refused.
    let sock = host.socket_mut();
    sock.direct_input.remove(peer_id);
    sock.direct_inputs.retain(|(id, _, _)| *id != peer_id);
    let socket = sock.socket.clone();
    let peer = host.peer_mut(peer_id);
    let Some(address) = peer.address() else {
        peer.disconnect_now(0);
        return false;
    };
    let sessions = h.sessions.lock().unwrap();
    let ip = address.ip().to_canonical();
    // A session's client may have roamed since its launch.
    let candidates: Vec<_> = sessions
        .active
        .values()
        .filter(|s| !s.stopping() && s.client_ip() == ip)
        .map(|s| &s.launch)
        .chain(sessions.pending.values().filter(|l| l.peer == ip))
        .collect();
    let launch = candidates
        .iter()
        .find(|l| data == l.connect_data)
        .copied()
        .or_else(|| {
            if data == 0 && candidates.len() == 1 {
                Some(candidates[0])
            } else {
                None
            }
        });
    let local = describe_local(socket.source(address));
    let mut accepted = false;
    if let Some(l) = launch {
        if peers.values().any(|p| p.id == l.id) {
            tracing::warn!(client = %l.client.name, %address, %local, "session already has a control connection; refused another");
            peer.disconnect_now(0);
            socket.forget(address);
            return false;
        }
        tracing::info!(client = %l.client.name, %address, %local, "control connected");
        // ENet's own peer timeout (about 5 s) would end a
        // stream on a Wi-Fi drop the session itself
        // tolerates; let ping_timeout decide instead.
        let timeout = u32::try_from(ping_timeout.as_millis()).unwrap_or(u32::MAX);
        peer.set_timeout(32, timeout, timeout.max(30_000));
        // ENet's packet throttle shrinks the reliable window toward one MTU and silently
        // drops unreliable host-to-client control messages (cursor states, Frame Warp tags,
        // haptics) whenever an acknowledgement is slower than the last round trip plus twice
        // its variance — normal jitter on Wi-Fi or VPN links, not congestion (mirrors
        // Nightjar's control driver, nightjar#97). Control traffic is a few kB/s, so keep
        // full scale.
        peer.set_throttle(
            rusty_enet::consts::PEER_PACKET_THROTTLE_INTERVAL,
            rusty_enet::consts::PEER_PACKET_THROTTLE_ACCELERATION,
            0,
        );
        // After an outage, what the host queued (termination, rumble, HDR
        // metadata) goes out with the client's first datagram rather than
        // up to an outage later (client/protocol/vendor/rusty_enet).
        peer.set_resend_after_silence(true);
        // 8 Hz ENet pings (125 ms instead of ENet's 500 ms default) cut the
        // alpha=1/8 smoothed-RTT reaction lag from ~4 s to ~1 s so stock
        // Moonlight clients without Nightjar's periodic timing probes still
        // get timely Wi-Fi/WAN queue detection.
        peer.set_ping_interval(125);
        // The session can finish before the first
        // control sweep. Retain it while the active
        // map is locked so its termination reason
        // survives the worker moving to teardown.
        let active = sessions.active.get(&l.id).cloned();
        let mut connected = ControlPeer::new(h, l, peer_id, active, control_seqs);
        // The client's first direct move can follow the ENet verify ACK in this very
        // pass. Install the active session before service() reads the next datagram.
        register_direct_input(host, direct_input_replays, peer_id, &mut connected);
        peers.insert(peer_id, connected);
        accepted = true;
    } else {
        tracing::warn!(
            %address,
            %local,
            sessions = candidates.len(),
            "control connection matches no session from this address; refused"
        );
        peer.disconnect_now(0);
        socket.forget(address);
    }
    #[cfg(any(test, feature = "test-support"))]
    if let Some(fixture) = h.reconnect_fixture()
        && let Some(connected) = peers.get(&peer_id)
    {
        let id = connected.id.clone();
        drop(sessions);
        fixture.control_connected(h, &id);
    }
    accepted
}

/// A pending launch gets no direct route until its control peer has a live session.
fn register_direct_input(
    host: &mut Host<ControlSocket>,
    replays: &butterpollo_session::direct_input::DirectInputReplayMemory,
    peer_id: PeerID,
    p: &mut ControlPeer,
) {
    if !p.direct_input
        && let Some(s) = &p.session
        && !s.stopping()
        && let Some(address) = host.peer(peer_id).address()
    {
        let replay = replays.for_launch(&s.launch.id, s.launch.key);
        host.socket_mut()
            .direct_input
            .insert_with_replay(peer_id, &s.launch.key, address, replay);
        p.direct_input = true;
    }
}

fn handle_disconnect(
    h: &Shared,
    socket: &ReplySocket,
    ping_timeout: Duration,
    peers: &mut HashMap<PeerID, ControlPeer>,
    peer: &mut rusty_enet::Peer<ControlSocket>,
) -> Option<ControlPeer> {
    if let Some(address) = peer.address() {
        socket.forget(address);
    }
    let id = peer.id();
    let p = peers.remove(&id)?;
    crate::dsu::forget(&p.id);
    let session = h.sessions.lock().unwrap().active.get(&p.id).cloned();
    // ENet timed out a client that went quiet: the stream was lost, as the
    // ping check below says when it sees that first. A pass that runs late
    // gets ENet's Disconnect before it.
    if let Some(session) = &session
        && !session.stopping()
        && p.seen.elapsed() > ping_timeout
    {
        tracing::warn!(client=%session.launch.client.name,"client control stream timed out");
        session.fail("the client's control stream timed out");
    }
    let canceled = h.sessions.lock().unwrap().request_stop(Some(&p.id));
    drop(canceled);
    // Its forwarded USB devices detach; the client is gone, so nobody
    // hears.
    drop(h.usb.end_session(&p.id));
    h.party_audio.unregister_stream_async(h, &p.id);
    if let Some(session) = session
        && session.launch.role == Role::RemoteMonitor
        && h.config.read().unwrap().remove_remote_monitor()
            == butterpollo_config::config::RemoveRemoteMonitor::Disconnect
    {
        // Laying the displays out again takes long enough to hold up
        // every other client's input, so it runs beside this loop.
        let host = h.clone();
        let client = session.launch.client.uuid.clone();
        let started = thread::Builder::new()
            .name("remote monitor end".into())
            .spawn(move || crate::remote_display::disconnect(&host, Some(&client)));
        if let Err(error) = started {
            tracing::warn!(%error, "remote monitor end thread did not start; ended inline");
            crate::remote_display::disconnect(h, Some(&session.launch.client.uuid));
        }
    }
    Some(p)
}

#[allow(clippy::too_many_arguments)]
fn handle_receive(
    h: &Shared,
    control_wake: &Arc<UdpSocket>,
    commands: &std::sync::mpsc::SyncSender<(Arc<Session>, crate::process::MenuRun)>,
    direct_input_replays: &butterpollo_session::direct_input::DirectInputReplayMemory,
    peers: &mut HashMap<PeerID, ControlPeer>,
    host: &mut Host<ControlSocket>,
    peer_id: PeerID,
    data: &[u8],
    scratch: &mut ReceiveScratch,
) {
    let Some(p) = peers.get_mut(&peer_id) else {
        return;
    };
    let s = match &p.session {
        Some(s) if s.stopping() => return,
        Some(s) => s.clone(),
        None => {
            if let Some(s) = h.sessions.lock().unwrap().active.get(&p.id).cloned() {
                p.session = Some(s.clone());
                register_direct_input(host, direct_input_replays, peer_id, p);
                s
            } else {
                if (2..=65536).contains(&data.len()) {
                    p.seen = Instant::now();
                    if p.pre_active_packets.len() < 64 {
                        p.pre_active_packets.push_back(data.to_vec());
                    }
                }
                return;
            }
        }
    };
    while let Some(buffered) = p.pre_active_packets.pop_front() {
        if s.stopping() {
            p.pre_active_packets.clear();
            break;
        }
        handle_control_packet(
            h,
            control_wake,
            commands,
            host,
            peer_id,
            p,
            &s,
            &buffered,
            scratch,
        );
    }
    if !s.stopping() {
        handle_control_packet(
            h,
            control_wake,
            commands,
            host,
            peer_id,
            p,
            &s,
            data,
            scratch,
        );
    }
}

/// Polls one peer per control-loop pass; returns `false` when the peer should be removed.
#[allow(clippy::too_many_arguments)]
fn poll_peer(
    h: &Shared,
    socket: &Arc<ReplySocket>,
    control_wake: &Arc<UdpSocket>,
    commands: &std::sync::mpsc::SyncSender<(Arc<Session>, crate::process::MenuRun)>,
    monitor_switches: &std::sync::mpsc::SyncSender<(Arc<Session>, u8)>,
    direct_input_replays: &butterpollo_session::direct_input::DirectInputReplayMemory,
    host: &mut Host<ControlSocket>,
    peer_id: PeerID,
    p: &mut ControlPeer,
    ping_timeout: Duration,
    poll_feedback: bool,
    received: Option<Instant>,
    already_injected: bool,
    menus: &mut crate::couch_menu::Workers,
    scratch: &mut ReceiveScratch,
) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if h.reconnect_fixture().is_some() {
        p.injector_tried = true;
    }
    // The sessions lock only while the peer has no session: a
    // launch id names one session, so the map cannot hold another
    // under this peer's id while it has one, live or going. A peer
    // without a session watches for its launch starting, and the
    // pending flag below keeps it until one does or it times out.
    let (s, pending) = match &p.session {
        Some(s) => (Some(s.clone()), true),
        None => {
            let sessions = h.sessions.lock().unwrap();
            let s = sessions.active.get(&p.id).cloned();
            let pending = sessions.pending.contains_key(&p.id);
            (s, pending)
        }
    };
    let Some(s) = s else {
        if !pending || p.seen.elapsed() > ping_timeout {
            drop(h.usb.end_session(&p.id));
            host.peer_mut(peer_id).disconnect_now(0);
            return false;
        }
        return true;
    };
    if p.session.is_none() {
        p.session = Some(s.clone());
        register_direct_input(host, direct_input_replays, peer_id, p);
        while let Some(buffered) = p.pre_active_packets.pop_front() {
            if s.stopping() {
                p.pre_active_packets.clear();
                break;
            }
            handle_control_packet(
                h,
                control_wake,
                commands,
                host,
                peer_id,
                p,
                &s,
                &buffered,
                scratch,
            );
        }
    }
    let timed_out = p.seen.elapsed() > ping_timeout;
    if s.stopping() || timed_out {
        if timed_out && !s.stopping() {
            tracing::warn!(client=%s.launch.client.name,"client control stream timed out");
            s.fail("the client's control stream timed out");
        }
        tell_client_stopping(h, host, peer_id, p, &s);
        return false;
    }
    // Tag control UDP traffic for voice priority (DSCP 56 / WMM VO) when the client
    // requested QoS, matching audio so input ACKs and pings stay ahead of video bursts.
    // Translate through `roaming.wire_of` so post-roam addresses get tagged too.
    if (s.config.audio_qos || s.config.video_qos)
        && let Some(address) = host.peer(peer_id).address()
    {
        let wire = host.socket().roaming.wire_of(address);
        p.qos.follow(socket, wire, true);
    }
    // A session takes roaming probes once its stream and ENet peer are up,
    // and only if its DESCRIBE offered roaming.
    if !p.roaming
        && s.launch.roaming_offered.load(Ordering::Acquire)
        && let Some(address) = host.peer(peer_id).address()
    {
        host.socket_mut()
            .roaming
            .insert(&p.id, &s.launch.key, address);
        p.roaming = true;
    }
    if !p.multilink
        && s.launch.multilink_offered.load(Ordering::Acquire)
        && let Some(address) = host.peer(peer_id).address()
    {
        host.socket_mut()
            .multilink
            .insert(&p.id, &s.launch.key, address);
        p.multilink = true;
    }
    if !p.input_released && p.seen.elapsed() >= Duration::from_secs(1) {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(fixture) = h.reconnect_fixture() {
            fixture.input_releases.fetch_add(1, Ordering::Release);
        }
        if let Some(injector) = &mut p.injector {
            injector.release_all();
        }
        if let Some(player) = &p.coop {
            player.release_all();
        }
        p.monitor_switch.reset();
        p.input_released = true;
    }
    tick_and_send_qos(host, peer_id, p, &s, poll_feedback);
    send_extension_updates(h, control_wake, host, peer_id, p, &s);
    super::quick_suspend::send(h, control_wake, host, peer_id, p, &s);
    super::launch_curtain::send(h, host, peer_id, p, &s);
    send_clipboard_and_focus_updates(h, host, peer_id, p, &s);
    send_cursor_updates(control_wake, host, peer_id, p, &s);
    if !ensure_input_ready(h, control_wake, p, &s) {
        return true;
    }
    p.audio_haptics.follow(
        h.config_version.load(Ordering::Acquire),
        &s.launch.warnings,
        || effective_config(h, &s.launch),
    );
    follow_couch_menu(h, control_wake, p, &s);
    if !already_injected || !p.inputs.is_empty() {
        follow_session(h, p, &s);
        // A peer that lost pointer ownership or keyboard-and-mouse permission lets go of what it holds.
        if p.injector.is_some()
            && let Some(kind) = h.device_guests.take_release(&s)
        {
            apply_guest_release(p, kind);
        }
        // What the pass above left: input of a peer whose injector or
        // co-op player was made just now, and the couch menu's timers.
        apply_input(h, p, &s, menus, monitor_switches, received);
    }
    let suspended = game_suspended(h, &s);
    if suspended
        && !p.was_suspended
        && let Some(i) = &mut p.injector
    {
        i.release_all();
        p.monitor_switch.reset();
    }
    if !poll_feedback
        && let Some(i) = &mut p.injector
        && let Err(e) = if suspended {
            i.flush_suspended()
        } else {
            i.flush_virtual_left_release().and_then(|()| i.due())
        }
    {
        tracing::warn!(error = %format!("{e:#}"), "input release or repeat failed");
        s.launch.warnings.event("input_repeat", "Input release or repeat failed; held controls may not update. Unlock the desktop or reconnect.", butterpollo_session::session::EVENT_PERIOD);
    }
    if poll_feedback
        && let Some(i) = &mut p.injector
        && let Err(e) = if suspended {
            i.flush_suspended()
        } else {
            i.refresh()
        }
    {
        tracing::warn!(error = %format!("{e:#}"), "touch/pen pointer refresh failed");
        s.launch.warnings.event("input_pointer", "Touch/pen pointer refresh failed; pointer updates may be missing. Unlock the desktop or disable native touch/pen if Windows does not support it.", butterpollo_session::session::EVENT_PERIOD);
    }
    send_pad_feedback(h, host, peer_id, p, &s, poll_feedback, suspended);
    true
}

pub(super) fn follow_couch_menu(
    h: &Shared,
    control_wake: &Arc<UdpSocket>,
    p: &mut ControlPeer,
    s: &Arc<Session>,
) {
    if p.couch
        .follow_at(s, h.config_version.load(Ordering::Acquire), || {
            effective_config(h, &s.launch)
        })
    {
        let wake = control_wake.clone();
        s.couch_menu.set_control_wake(move || {
            let _ = wake.send(&[1]);
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_control_packet(
    h: &Shared,
    control_wake: &Arc<UdpSocket>,
    commands: &std::sync::mpsc::SyncSender<(Arc<Session>, crate::process::MenuRun)>,
    host: &mut Host<ControlSocket>,
    peer_id: PeerID,
    p: &mut ControlPeer,
    s: &Arc<Session>,
    b: &[u8],
    scratch: &mut ReceiveScratch,
) {
    if b.len() < 2 || b.len() > 65536 {
        return;
    }
    let encrypted = b[..2] == [1, 0];
    if s.config.encryption & 1 != 0 && !encrypted {
        return;
    }
    let (kind, payload) = match if encrypted {
        let chacha = s.chacha20_session_key();
        p.ciphers
            .get_with_chacha(&s.launch.key, s.config.encryption & 1 != 0, chacha.as_ref())
            .open_into(b, &mut scratch.1)
            .and_then(|(seq, kind, payload)| {
                anyhow::ensure!(
                    p.seq_state.lock().unwrap().received.accept(seq),
                    "replayed control message"
                );
                Ok((kind, payload))
            })
    } else {
        butterpollo_media_policy::packet::control_header(b)
    } {
        Ok(v) => v,
        Err(e) => {
            tracing::debug!(error=%e,"invalid control packet");
            return;
        }
    };
    let now = Instant::now();
    p.seen = now;
    p.input_released = false;
    let peer_channels = host.peer(peer_id).channel_count();
    match kind {
        controller_audio::CONTROL | controller_audio::MICROPHONE
            if encrypted && haptics_negotiated(&s.config, peer_channels) =>
        {
            handle_controller_audio(h, host.peer_mut(peer_id), p, s, kind, payload);
        }
        0x0109 => {
            if encrypted {
                s.stop();
            }
        }
        0x0206 => {
            if let Some(notice) =
                handle_input_packet(h, peer_channels, p, s, payload, encrypted, &mut scratch.2)
            {
                host.socket_mut()
                    .direct_input
                    .note_reliable_input(peer_id, notice, now);
            }
        }
        _ => {
            if handle_qos_packet(host.peer_mut(peer_id), p, s, kind, payload, &mut scratch.0) {
                return;
            }
            if handle_clipboard_and_focus_packet(h, control_wake, p, s, kind, payload, encrypted) {
                return;
            }
            if handle_cursor_packet(h, control_wake, p, s, kind, payload) {
                return;
            }
            handle_extension_packet(h, control_wake, commands, p, s, kind, payload, encrypted);
        }
    }
}

/// Drains authenticated direct-UDP continuous input payloads intercepted before ENet and
/// feeds them through the standard permission, Frame-Warp, DSU, and input-queue pipeline.
fn drain_direct_inputs(
    h: &Shared,
    host: &mut Host<ControlSocket>,
    peers: &mut HashMap<PeerID, ControlPeer>,
    direct_inputs: &mut Vec<(
        PeerID,
        [u8; rubylight_protocol::direct_input::MAX_PAYLOAD_BYTES],
        usize,
    )>,
    legacy_buf: &mut Vec<u8>,
) {
    if host.socket().direct_inputs.is_empty() {
        return;
    }
    direct_inputs.clear();
    std::mem::swap(&mut host.socket_mut().direct_inputs, direct_inputs);
    for &(peer_id, ref payload, len) in direct_inputs.iter() {
        if let Some(p) = peers.get_mut(&peer_id)
            && let Some(s) = p.session.clone()
            && !s.stopping()
        {
            p.seen = Instant::now();
            p.input_released = false;
            let _ = handle_input_packet(
                h,
                host.peer(peer_id).channel_count(),
                p,
                &s,
                &payload[..len],
                true,
                legacy_buf,
            );
        }
    }
}

/// Whether the control event loop may park on an infinite wait (`timeout = -1`).
/// Any live ENet peer state (including mid-handshake or mid-disconnect), active
/// session, unattended session, roaming/control replay sequence, or parked
/// controller keeps periodic ticks running so timers and expiries fire on time.
fn can_idle_park(
    peers_empty: bool,
    enet_active: bool,
    unattended_empty: bool,
    roam_seqs_empty: bool,
    control_seqs_empty: bool,
    controllers_in_use: bool,
    active_sessions_empty: bool,
) -> bool {
    peers_empty
        && !enet_active
        && unattended_empty
        && roam_seqs_empty
        && control_seqs_empty
        && !controllers_in_use
        && active_sessions_empty
}

#[cfg(test)]
mod idle_park_tests {
    use super::can_idle_park;

    #[test]
    fn control_loop_parks_only_when_enet_and_host_state_are_completely_idle() {
        assert!(can_idle_park(true, false, true, true, true, false, true));
        // Mid-handshake or mid-disconnect ENet peer must keep periodic service ticks alive
        // even when the application-level `peers` map is empty.
        assert!(!can_idle_park(true, true, true, true, true, false, true));
        // Parked virtual controllers (e.g. abandoned `/launch?rlControllers=...`) must stay
        // awake so `expire_controllers` unplugs them after the grace window.
        assert!(!can_idle_park(true, false, true, true, true, true, true));
        assert!(!can_idle_park(false, false, true, true, true, false, true));
        assert!(!can_idle_park(true, false, false, true, true, false, true));
        assert!(!can_idle_park(true, false, true, false, true, false, true));
        assert!(!can_idle_park(true, false, true, true, false, false, true));
        assert!(!can_idle_park(true, false, true, true, true, false, false));
    }
}

#[cfg(test)]
mod direct_input_tests {
    use super::*;
    use butterpollo_session::direct_input::{DirectInputKeys, seal_into};
    use rubylight_protocol::direct_input::{FLAG_ADDITIVE, Header, MAX_DATAGRAM_BYTES};

    #[test]
    fn first_direct_move_after_enet_connect_reaches_input_before_peer_poll() {
        let fixture = crate::state::test_support::Fixture::new();
        let session = fixture.session(fixture.client(u32::MAX), Role::Stream);
        let socket = Arc::new(ReplySocket::bind("127.0.0.1:0").unwrap());
        let address = socket.local_addr().unwrap();
        let settings = || HostSettings {
            peer_limit: 1,
            channel_limit: 1,
            ..Default::default()
        };
        let mut host = Host::new(ControlSocket::new(socket), settings()).unwrap();
        let mut client = Host::new(UdpSocket::bind("127.0.0.1:0").unwrap(), settings()).unwrap();
        client
            .connect(address, 1, session.launch.connect_data)
            .unwrap();
        let mut peers = HashMap::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        let peer_id = loop {
            assert!(Instant::now() < deadline, "ENet connect timed out");
            client.service().unwrap();
            client.flush();
            if let Some(Event::Connect { peer, data }) = host.service().unwrap() {
                let id = peer.id();
                assert!(handle_connect(
                    &fixture.host,
                    &mut host,
                    Duration::from_secs(10),
                    &ControlSeqMemory::default(),
                    &butterpollo_session::direct_input::DirectInputReplayMemory::default(),
                    &mut peers,
                    id,
                    data,
                ));
                break id;
            }
            thread::yield_now();
        };

        // Service the same socket again without a poll_peer pass in between, just as
        // when the first move is already waiting behind the verify acknowledgement.
        let keys = DirectInputKeys::derive(&session.launch.key);
        let mut wire = [0; MAX_DATAGRAM_BYTES];
        let len = seal_into(
            &keys.key,
            Header {
                flags: FLAG_ADDITIVE,
                session_tag: keys.session_tag,
                seq: 1,
            },
            &[0, 0, 0, 8, 7, 0, 0, 0, 0, 14, 0xff, 0xf7],
            &mut wire,
        )
        .unwrap();
        client.socket().send_to(&wire[..len], address).unwrap();
        while host.socket().direct_inputs.is_empty() {
            assert!(Instant::now() < deadline, "first direct move was dropped");
            host.service().unwrap();
            thread::yield_now();
        }
        drain_direct_inputs(
            &fixture.host,
            &mut host,
            &mut peers,
            &mut Vec::new(),
            &mut Vec::new(),
        );
        assert_eq!(
            peers[&peer_id].inputs,
            [input::Input::Relative { x: 14, y: -9 }]
        );
    }

    #[test]
    fn direct_input_replay_guard_persists_across_enet_reconnect_for_same_launch() {
        let fixture = crate::state::test_support::Fixture::new();
        let session = fixture.session(fixture.client(u32::MAX), Role::Stream);
        let socket = Arc::new(ReplySocket::bind("127.0.0.1:0").unwrap());
        let address = socket.local_addr().unwrap();
        let settings = || HostSettings {
            peer_limit: 2,
            channel_limit: 1,
            ..Default::default()
        };
        let mut host = Host::new(ControlSocket::new(socket), settings()).unwrap();
        let control_seqs = ControlSeqMemory::default();
        let replays = butterpollo_session::direct_input::DirectInputReplayMemory::default();
        let mut peers = HashMap::new();
        let deadline = Instant::now() + Duration::from_secs(5);

        let connect_client = |host: &mut Host<ControlSocket>,
                              peers: &mut HashMap<PeerID, ControlPeer>|
         -> (Host<UdpSocket>, PeerID) {
            let mut client =
                Host::new(UdpSocket::bind("127.0.0.1:0").unwrap(), settings()).unwrap();
            client
                .connect(address, 1, session.launch.connect_data)
                .unwrap();
            let peer_id = loop {
                assert!(Instant::now() < deadline, "ENet connect timed out");
                client.service().unwrap();
                client.flush();
                if let Some(Event::Connect { peer, data }) = host.service().unwrap() {
                    let id = peer.id();
                    assert!(handle_connect(
                        &fixture.host,
                        host,
                        Duration::from_secs(10),
                        &control_seqs,
                        &replays,
                        peers,
                        id,
                        data,
                    ));
                    break id;
                }
                thread::yield_now();
            };
            (client, peer_id)
        };

        let (client1, peer1) = connect_client(&mut host, &mut peers);
        let keys = DirectInputKeys::derive(&session.launch.key);
        let make_move = |seq: u32, dx: i16, dy: i16| {
            let mut payload = [0u8; 12];
            payload[0..4].copy_from_slice(&8u32.to_be_bytes());
            payload[4..8].copy_from_slice(&7u32.to_le_bytes());
            payload[8..10].copy_from_slice(&dx.to_be_bytes());
            payload[10..12].copy_from_slice(&dy.to_be_bytes());
            let mut wire = [0u8; MAX_DATAGRAM_BYTES];
            let len = seal_into(
                &keys.key,
                Header {
                    flags: FLAG_ADDITIVE,
                    session_tag: keys.session_tag,
                    seq,
                },
                &payload,
                &mut wire,
            )
            .unwrap();
            (wire, len)
        };

        // Deliver seq 1 and seq 2 on initial ENet connection.
        let (pkt1, len1) = make_move(1, 5, 0);
        let (pkt2, len2) = make_move(2, 6, 0);
        client1.socket().send_to(&pkt1[..len1], address).unwrap();
        client1.socket().send_to(&pkt2[..len2], address).unwrap();
        while host.socket().direct_inputs.len() < 2 {
            assert!(Instant::now() < deadline, "initial direct moves dropped");
            host.service().unwrap();
            thread::yield_now();
        }
        drain_direct_inputs(
            &fixture.host,
            &mut host,
            &mut peers,
            &mut Vec::new(),
            &mut Vec::new(),
        );
        assert_eq!(
            peers[&peer1].inputs,
            [input::Input::Relative { x: 11, y: 0 }],
            "both seq 1 (5, 0) and seq 2 (6, 0) must coalesce into (11, 0)"
        );

        // Simulate ENet disconnect and eviction of peer1 while the live session remains active.
        host.peer_mut(peer1).disconnect_now(0);
        peers.remove(&peer1);
        host.socket_mut().direct_input.remove(peer1);
        host.socket_mut()
            .direct_inputs
            .retain(|(id, _, _)| *id != peer1);
        drop(client1);

        // Reconnect ENet control under the same live launch (same rikey).
        let (client2, peer2) = connect_client(&mut host, &mut peers);

        // Replay seq 1 and seq 2, followed by fresh seq 3.
        let (pkt3, len3) = make_move(3, 9, -2);
        client2.socket().send_to(&pkt1[..len1], address).unwrap();
        client2.socket().send_to(&pkt2[..len2], address).unwrap();
        client2.socket().send_to(&pkt3[..len3], address).unwrap();
        while host.socket().direct_inputs.is_empty() {
            assert!(Instant::now() < deadline, "fresh direct move dropped");
            host.service().unwrap();
            thread::yield_now();
        }
        drain_direct_inputs(
            &fixture.host,
            &mut host,
            &mut peers,
            &mut Vec::new(),
            &mut Vec::new(),
        );
        // Only seq 3 must have been accepted; replayed seq 1 & seq 2 were rejected.
        assert_eq!(
            peers[&peer2].inputs,
            [input::Input::Relative { x: 9, y: -2 }]
        );
    }
}
