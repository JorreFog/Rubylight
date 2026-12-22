//! PC-owned browser guest room (#189): opens this PC's physical display directly to `/guest/`
//! browsers without a local browser-tab receiver or owner UDP media socket.
//!
//! Encoded video frames and stereo Opus packets are fanned out directly through [`Followers`] to
//! joined guest transports. The PC's monitor mode, layout, speakers, and running apps stay
//! untouched, and starting a normal Moonlight or WebRTC stream ends the room automatically.

use super::{Owner, OwnerGuard};
use crate::{
    input,
    media::{AudioPacket, Followers, FrameData, Submit, VideoFrame},
    sdp::{AudioMode, OfferSpec, VideoCodec, VideoMode},
    server,
    session::{micros, monotonic},
};
use anyhow::{Result, ensure};
use butterpollo_media_policy::{
    audio::OpusLayout,
    performance::{Claims, Timing},
    rtsp::{Negotiated, webrtc_audio_kbps},
};
use butterpollo_session::webrtc::{
    capabilities::{Codec, HostCapabilities, ModeSpec},
    protocol::{AudioSettings, ErrorCode, VideoSettings},
};
use butterpollo_stream::{
    nvhttp::{self, WebRtcLaunch, WebRtcLaunchError},
    state::{Session, Shared},
    stream::cap_stream_resolution,
    webrtc_bridge::{
        GuestRoomError, GuestRoomInfo, GuestRoomRequest, WebRtcAudioSink, WebRtcMediaLink,
        WebRtcVideoSink,
    },
};
use butterpollo_win_graphics::encoder::{Encoded, Unit};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex, atomic::Ordering},
    time::{Duration, Instant},
};

/// How often the guest room watcher checks whether its session stopped from outside (e.g.
/// Sessions page stop, host quit, or a normal stream superseding it).
const WATCH: Duration = Duration::from_millis(100);
/// Maximum wait for startup codec probing when opening a guest room.
const CODEC_PROBE_WAIT: Duration = Duration::from_secs(5);
/// Permission bit required to start streams (matches WebRTC `session::LAUNCH`).
const LAUNCH: u32 = 1 << 26;

/// Audio sink that copies stereo Opus packets directly to joined guest [`Followers`] with no
/// owner UDP transport.
struct FanoutAudioSink {
    layout: OpusLayout,
    followers: Arc<Followers>,
}

impl WebRtcAudioSink for FanoutAudioSink {
    fn layout(&self) -> &OpusLayout {
        &self.layout
    }

    fn has_receivers(&self) -> bool {
        self.followers.has_any()
    }

    fn submit(&self, packet: AudioPacket) -> Submit {
        let Some(feeds) = self.followers.snapshot() else {
            return Submit::Queued;
        };
        let AudioPacket {
            data,
            capture,
            position,
        } = packet;
        for (_, feed) in feeds.iter() {
            feed.submit_audio(AudioPacket {
                data: data.clone(),
                capture,
                position,
            });
        }
        Submit::Queued
    }
}

/// Video sink that fans encoded access units out to joined guest [`Followers`] with no owner UDP
/// transport. When no guests are attached, capture/encode is parked via [`Self::has_receivers`]
/// and woken immediately via [`Self::wait_for_receivers`] on the first follower attach.
struct FanoutVideoSink {
    codec: VideoCodec,
    followers: Arc<Followers>,
    last: Cell<Option<Instant>>,
}

impl WebRtcVideoSink for FanoutVideoSink {
    fn peer(&self) -> Option<SocketAddr> {
        None
    }

    fn simulated_losses(&self) -> Option<u64> {
        None
    }

    fn has_receivers(&self) -> bool {
        self.followers.has_any()
    }

    fn wait_for_receivers(&self, timeout: Duration) {
        let _ = self.followers.wait_for_any(timeout);
    }

    fn submit(
        &self,
        session: &Session,
        frames: Vec<Encoded>,
        call_latency: Duration,
        processing_started: Instant,
        claims: &mut Claims,
    ) -> Result<()> {
        if frames.is_empty() {
            return Ok(());
        }
        let feeds = self.followers.snapshot();
        if let Some(feeds) = &feeds {
            // A guest room has no owner transport: the followers alone share the uplink.
            let kbps = self
                .followers
                .capped_bitrate(session.bitrate.load(Ordering::Acquire), false);
            for (_, feed) in feeds.iter() {
                feed.set_bitrate_kbps(kbps);
            }
        }
        let polled = Instant::now();
        for mut frame in frames {
            ensure!(
                matches!(frame.unit, Unit::Whole),
                "WebRTC takes whole access units, not slices"
            );
            let latency = frame.latency.unwrap_or(call_latency);
            let claimed = polled.checked_sub(latency).unwrap_or(polled);
            let claim = claims.take(frame.presentation, frame.ready_at);
            let capture = monotonic(&self.last, frame.presentation.unwrap_or(claimed));
            let bytes = frame.bytes.len() as u64;
            if let Some(feeds) = &feeds {
                match FrameData::take_encoder_buffer(&mut frame.bytes).share(self.codec) {
                    Ok(shared) => {
                        for (_, feed) in feeds.iter() {
                            feed.submit_video(VideoFrame {
                                data: FrameData::Shared(shared.clone()),
                                capture,
                                keyframe: frame.idr,
                            });
                        }
                    }
                    Err(e) => {
                        tracing::error!("webrtc guest room: {e:#}");
                        for (_, feed) in feeds.iter() {
                            feed.missed_frame();
                        }
                    }
                }
            }
            let sent_at = Instant::now();
            let stats = &session.stats;
            stats.latency_us.store(micros(latency), Ordering::Relaxed);
            stats.frames.fetch_add(1, Ordering::Relaxed);
            stats.bytes.fetch_add(bytes, Ordering::Relaxed);
            let age = claim.as_ref().map_or(0, |claim| {
                micros(claim.claimed.saturating_duration_since(claim.presented))
            });
            stats.performance.lock().unwrap().record_timing(
                sent_at,
                Timing {
                    period: session.stream_mode().period(),
                    encode: micros(latency),
                    host: micros(polled.saturating_duration_since(processing_started)),
                    age,
                    sent: micros(sent_at.saturating_duration_since(claimed)),
                },
                bytes,
            );
        }
        Ok(())
    }
}

/// [`WebRtcMediaLink`] for a PC-owned guest room: zero owner UDP socket, fan-out only.
pub struct FanoutLink {
    codec: VideoCodec,
    followers: Arc<Followers>,
    audio_layout: OpusLayout,
}

impl FanoutLink {
    pub fn new(codec: VideoCodec, followers: Arc<Followers>, audio_layout: OpusLayout) -> Self {
        Self {
            codec,
            followers,
            audio_layout,
        }
    }
}

impl WebRtcMediaLink for FanoutLink {
    fn audio_sender(&self) -> Option<Box<dyn WebRtcAudioSink>> {
        Some(Box::new(FanoutAudioSink {
            layout: self.audio_layout.clone(),
            followers: self.followers.clone(),
        }))
    }

    fn into_video_sink(self: Box<Self>) -> Box<dyn WebRtcVideoSink> {
        Box::new(FanoutVideoSink {
            codec: self.codec,
            followers: self.followers,
            last: Cell::new(None),
        })
    }
}

/// Live PC-owned guest room held on [`crate::WebRtcRuntime`]. Dropping it drops [`OwnerGuard`]
/// (disconnecting guests) and aborts the session watcher.
pub(crate) struct GuestRoom {
    launch_id: String,
    session: Arc<Session>,
    _owner: OwnerGuard,
    info: GuestRoomInfo,
    watcher: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for GuestRoom {
    fn drop(&mut self) {
        if let Some(watcher) = self.watcher.take() {
            watcher.abort();
        }
    }
}

#[derive(Default)]
struct RoomState {
    live: Option<GuestRoom>,
    /// Monotonic generation of an in-flight [`start`], if one is running.
    starting: Option<u64>,
    next_gen: u64,
    /// Every generation `<= cancelled_through` has been cancelled by [`RoomSlot::stop`].
    cancelled_through: u64,
}

/// Shared registry holding at most one live PC-owned guest room and tracking in-flight starts so
/// a concurrent [`Self::stop`] cancels an in-progress [`start`] instead of installing a zombie room.
#[derive(Default)]
pub(crate) struct RoomSlot {
    state: Mutex<RoomState>,
}

/// RAII token for an in-flight [`start`]; clears `starting` automatically on early return or panic.
struct StartGuard<'a> {
    slot: &'a RoomSlot,
    generation: u64,
    finished: bool,
}

impl StartGuard<'_> {
    fn is_cancelled(&self) -> bool {
        let state = self.slot.state.lock().unwrap();
        state.cancelled_through >= self.generation || state.starting != Some(self.generation)
    }

    /// Atomically install `room` if this start was not cancelled and `still_allowed()` holds.
    /// Returns `Err(room)` when cancelled so the caller rolls back the started session cleanly.
    fn install(
        mut self,
        room: GuestRoom,
        still_allowed: impl FnOnce() -> bool,
    ) -> std::result::Result<(), GuestRoom> {
        let mut state = self.slot.state.lock().unwrap();
        let cancelled = state.cancelled_through >= self.generation
            || state.starting != Some(self.generation)
            || !still_allowed();
        if cancelled {
            if state.starting == Some(self.generation) {
                state.starting = None;
            }
            self.finished = true;
            drop(state);
            return Err(room);
        }
        state.starting = None;
        let replaced = state.live.replace(room);
        self.finished = true;
        drop(state);
        drop(replaced);
        Ok(())
    }
}

impl Drop for StartGuard<'_> {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let mut state = self.slot.state.lock().unwrap();
        if state.starting == Some(self.generation) {
            state.starting = None;
        }
    }
}

impl RoomSlot {
    /// Claim the slot for a new in-flight [`start`]. Rejects if a room is already open or opening.
    fn begin_start(&self) -> std::result::Result<StartGuard<'_>, GuestRoomError> {
        let stale = {
            let mut state = self.state.lock().unwrap();
            let stale = if state
                .live
                .as_ref()
                .is_some_and(|room| room.session.stopping())
            {
                state.live.take()
            } else {
                None
            };
            if state.live.is_some() {
                drop(state);
                drop(stale);
                return Err(GuestRoomError::Conflict(
                    "This PC is already open to guests.".into(),
                ));
            }
            if state.starting.is_some() {
                drop(state);
                drop(stale);
                return Err(GuestRoomError::Conflict(
                    "This PC is already opening to guests.".into(),
                ));
            }
            state.next_gen += 1;
            let generation = state.next_gen;
            state.starting = Some(generation);
            (stale, generation)
        };
        drop(stale.0);
        Ok(StartGuard {
            slot: self,
            generation: stale.1,
            finished: false,
        })
    }

    /// Current guest room info if a room is open and its session is still running.
    pub(crate) fn info(&self) -> Option<GuestRoomInfo> {
        let mut state = self.state.lock().unwrap();
        if state
            .live
            .as_ref()
            .is_some_and(|room| room.session.stopping())
        {
            let ended = state.live.take();
            drop(state);
            drop(ended);
            return None;
        }
        state.live.as_ref().map(|room| room.info.clone())
    }

    /// Stops the open guest room (or cancels an in-flight [`start`]), disconnecting guests and
    /// ending capture without touching any running app. Returns `true` if a room was open or
    /// starting.
    pub(crate) fn stop(&self) -> bool {
        let (room, cancelled_start) = {
            let mut state = self.state.lock().unwrap();
            let room = state.live.take();
            let cancelled_start = if let Some(generation) = state.starting.take() {
                state.cancelled_through = state.cancelled_through.max(generation);
                true
            } else {
                false
            };
            (room, cancelled_start)
        };
        if let Some(room) = room {
            tracing::info!(
                codec = %room.info.codec,
                width = room.info.width,
                height = room.info.height,
                fps = room.info.fps,
                "closing PC-owned browser guest room"
            );
            room.session.stop();
            drop(room);
            return true;
        }
        if cancelled_start {
            tracing::info!("cancelling in-flight PC-owned browser guest room start");
            return true;
        }
        false
    }

    /// Stops the open guest room only if its `launch_id` matches. Returns `true` if stopped.
    fn stop_if_matches(&self, launch_id: &str) -> bool {
        let room = {
            let mut state = self.state.lock().unwrap();
            if state
                .live
                .as_ref()
                .is_some_and(|room| room.launch_id == launch_id)
            {
                state.live.take()
            } else {
                None
            }
        };
        let Some(room) = room else {
            return false;
        };
        tracing::info!(
            codec = %room.info.codec,
            width = room.info.width,
            height = room.info.height,
            fps = room.info.fps,
            "closing PC-owned browser guest room"
        );
        room.session.stop();
        drop(room);
        true
    }

    fn clear_if_matches(&self, launch_id: &str) {
        let ended = {
            let mut state = self.state.lock().unwrap();
            if state
                .live
                .as_ref()
                .is_some_and(|room| room.launch_id == launch_id)
            {
                state.live.take()
            } else {
                None
            }
        };
        drop(ended);
    }
}

/// Watch a live PC-owned guest room, clearing it when its session stops externally and stopping it
/// cleanly when `webrtc_server` is turned off or the host shuts down.
fn spawn_watcher(
    room_slot: Arc<RoomSlot>,
    h: Shared,
    watched: Arc<Session>,
    watched_id: String,
) -> Option<tokio::task::JoinHandle<()>> {
    tokio::runtime::Handle::try_current().ok().map(|handle| {
        handle.spawn(async move {
            let mut tick = tokio::time::interval(WATCH);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                if watched.stopping() {
                    room_slot.clear_if_matches(&watched_id);
                    break;
                }
                if !h.config.read().unwrap().webrtc_server() || h.stop.load(Ordering::Acquire) {
                    tracing::info!("WebRTC server turned off; closing PC-owned browser guest room");
                    room_slot.stop_if_matches(&watched_id);
                    break;
                }
            }
        })
    })
}

/// Capabilities JSON for the guest room picker (`GET /api/guests`).
pub(crate) fn capabilities_json(h: &Shared) -> Value {
    let enabled = h.config.read().unwrap().webrtc_server();
    if !enabled {
        return json!({ "enabled": false, "capabilities": Value::Null });
    }
    h.request_codec_probe();
    let probe = server::host_probe(h);
    let offer = server::frame_rate_offer(&h.config.read().unwrap());
    let caps = HostCapabilities::new(probe, offer).capabilities();
    json!({
        "enabled": true,
        "capabilities": caps,
    })
}

/// Open this PC directly to browser guests with no local browser-tab receiver. Blocking: calls
/// `launch_webrtc` and waits for display/codec readiness.
pub(crate) fn start(
    rt: &crate::WebRtcRuntime,
    h: &Shared,
    username: &str,
    request: GuestRoomRequest,
) -> std::result::Result<GuestRoomInfo, GuestRoomError> {
    if !h.config.read().unwrap().webrtc_server() {
        return Err(GuestRoomError::Conflict(
            "Turn on the WebRTC server in Settings to open this PC to guests.".into(),
        ));
    }
    let Some(media) = rt.media.lock().unwrap().clone() else {
        return Err(GuestRoomError::Unavailable(
            "WebRTC streaming is unavailable.".into(),
        ));
    };
    let start_guard = rt.room.begin_start()?;
    let cancelled_err =
        || GuestRoomError::Conflict("Opening this PC to guests was cancelled.".into());
    let server_still_on =
        || h.config.read().unwrap().webrtc_server() && !h.stop.load(Ordering::Acquire);
    let client = rt.clients.console_device(h, username).map_err(|code| {
        if code == ErrorCode::ClientDisabled {
            GuestRoomError::Conflict(
                "Your console device is disabled on Devices; enable it to open this PC to guests."
                    .into(),
            )
        } else {
            GuestRoomError::Failed("Could not resolve the console device.".into())
        }
    })?;
    if !client.allows(LAUNCH) {
        return Err(GuestRoomError::Conflict(
            "Your console device is not allowed to start streams on Devices.".into(),
        ));
    }
    h.request_codec_probe();
    h.wait_for_startup_codecs_blocking(CODEC_PROBE_WAIT);
    if start_guard.is_cancelled() || !server_still_on() {
        return Err(cancelled_err());
    }

    let default_bitrate = ModeSpec::find(request.width, request.height)
        .map_or(20_000, |mode| mode.default_bitrate_kbps);
    let video = VideoSettings {
        codec: request.codec.trim().to_ascii_lowercase(),
        width: i64::from(request.width),
        height: i64::from(request.height),
        fps: i64::from(request.fps),
        bitrate_kbps: i64::from(request.bitrate_kbps.unwrap_or(default_bitrate)),
        hdr: false,
    };
    let audio = AudioSettings {
        channels: 2,
        sample_rate: None,
    };
    let offer = server::frame_rate_offer(&h.config.read().unwrap());
    let capabilities = HostCapabilities::new(server::host_probe(h), offer);
    let settings = capabilities
        .validate(&video, &audio)
        .map_err(|invalid| GuestRoomError::BadRequest(invalid.message))?;

    let codecs = h.codecs.load(Ordering::Acquire);
    let codec_check = butterpollo_media_policy::codec_support::Codec {
        id: match settings.codec {
            Codec::H264 => 0,
            Codec::Hevc => 1,
            Codec::Av1 => 2,
        },
        hdr: false,
        yuv444: false,
    };
    if codecs & codec_check.bit() == 0 {
        let detail = butterpollo_media_policy::codec_support::refusal_for(
            &h.codec_missing.lock().unwrap(),
            codec_check.id,
            false,
            false,
        );
        return Err(GuestRoomError::BadRequest(detail));
    }

    let output = request
        .output
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let launch = nvhttp::launch_webrtc(
        h,
        WebRtcLaunch {
            client,
            peer: IpAddr::V4(Ipv4Addr::LOCALHOST),
            this_pc: true,
            app_id: 0,
            width: settings.width,
            height: settings.height,
            fps: settings.fps,
            hdr: false,
            guest_room: true,
            output: output.clone(),
        },
    )
    .map_err(|error| match error {
        WebRtcLaunchError::SessionActive(msg) => GuestRoomError::Conflict(msg),
        WebRtcLaunchError::HostBusy => {
            GuestRoomError::Conflict("This PC is busy starting or stopping another stream.".into())
        }
        WebRtcLaunchError::InvalidApplication => {
            GuestRoomError::Failed("No launch target available.".into())
        }
        WebRtcLaunchError::Failed(msg) => GuestRoomError::Failed(msg),
    })?;

    let cancel = |h: &Shared, launch: &butterpollo_stream::state::Launch| {
        h.webrtc_links.discard(&launch.id);
        let canceled = h.sessions.lock().unwrap().request_stop(Some(&launch.id));
        drop(canceled);
    };
    if start_guard.is_cancelled() || !server_still_on() {
        cancel(h, &launch);
        return Err(cancelled_err());
    }

    let video_codec = match settings.codec {
        Codec::H264 => VideoCodec::H264,
        Codec::Hevc => VideoCodec::Hevc,
        Codec::Av1 => VideoCodec::Av1,
    };
    let spec = OfferSpec {
        video: VideoMode {
            codec: video_codec,
            width: settings.width,
            height: settings.height,
            fps: settings.fps,
            hdr: false,
            bitrate_kbps: settings.bitrate_kbps,
        },
        audio: AudioMode::request(2).map_err(|error| {
            cancel(h, &launch);
            GuestRoomError::Failed(format!("{error:#}"))
        })?,
        rtx: true,
    };
    let mut audio_layout = OpusLayout::select(2, false, None).map_err(|error| {
        cancel(h, &launch);
        GuestRoomError::Failed(format!("{error:#}"))
    })?;
    audio_layout.bitrate = webrtc_audio_kbps(2) as i32 * 1000;

    let input = input::spawn(h.clone()).map_err(|error| {
        cancel(h, &launch);
        GuestRoomError::Failed(format!("starting guest input failed: {error:#}"))
    })?;
    let followers = Arc::new(Followers::default());
    h.webrtc_links.put(
        launch.id.clone(),
        Box::new(FanoutLink::new(
            video_codec,
            followers.clone(),
            audio_layout,
        )),
    );

    let mut negotiated = Negotiated::webrtc(
        settings.width,
        settings.height,
        settings.fps,
        settings.codec.into(),
        false,
        settings.bitrate_kbps,
        2,
    );
    let cap_config = butterpollo_stream::stream::effective_config(h, &launch)
        .unwrap_or_else(|_| h.config.read().unwrap().clone());
    cap_stream_resolution(&mut negotiated, &cap_config, &launch.warnings);
    if start_guard.is_cancelled() || !server_still_on() {
        cancel(h, &launch);
        return Err(cancelled_err());
    }

    let session = match h.sessions.lock().unwrap().start(launch.clone(), negotiated) {
        Ok(session) => session,
        Err(error) => {
            cancel(h, &launch);
            return Err(GuestRoomError::Failed(format!(
                "starting the guest room stream failed: {error:#}"
            )));
        }
    };
    {
        let weak_session = Arc::downgrade(&session);
        followers.set_on_first_attach(move || {
            if let Some(session) = weak_session.upgrade() {
                session.request_idr();
            }
        });
    }
    if start_guard.is_cancelled() || !server_still_on() {
        abort_unstarted_room_session(h, &session);
        return Err(cancelled_err());
    }
    input.bind(session.clone());
    media.start(h.clone(), session.clone());

    // Set before `owner_started` so a guest joining as the room opens cannot
    // inherit the previous stream's adaptation flag.
    rt.guests
        .set_bitrate_adaptation(super::bitrate_adaptation_for(h, Some(&session)));
    let owner = OwnerGuard::new(
        h,
        Owner {
            spec,
            audio_layout: None,
            followers,
            input,
            session: Arc::downgrade(&session),
            bind: media.bind(),
            networked_owner: false,
        },
    );

    let info = GuestRoomInfo {
        codec: settings.codec.name().to_owned(),
        width: settings.width,
        height: settings.height,
        fps: settings.fps,
        bitrate_kbps: settings.bitrate_kbps,
        output,
    };

    let launch_id = launch.id.clone();
    let watcher = spawn_watcher(
        rt.room.clone(),
        h.clone(),
        session.clone(),
        launch_id.clone(),
    );

    let guest_room = GuestRoom {
        launch_id,
        session,
        _owner: owner,
        info: info.clone(),
        watcher,
    };
    if let Err(room) = start_guard.install(guest_room, server_still_on) {
        tracing::info!("rolling back cancelled PC-owned browser guest room start");
        room.session.stop();
        drop(room);
        return Err(cancelled_err());
    }

    tracing::info!(
        codec = %info.codec,
        width = info.width,
        height = info.height,
        fps = info.fps,
        bitrate_kbps = info.bitrate_kbps,
        output = ?info.output,
        "opened PC-owned browser guest room"
    );

    Ok(info)
}

/// Rolls back a guest room session that was inserted into `h.sessions.active` via `sessions.start()`
/// before `media.start()` took ownership of its teardown lifecycle.
fn abort_unstarted_room_session(h: &Shared, session: &butterpollo_stream::state::Session) {
    h.webrtc_links.discard(&session.launch.id);
    {
        let mut sessions = h.sessions.lock().unwrap();
        sessions.fail_start(session, "Opening this PC to guests was cancelled.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use butterpollo_media_policy::rtsp::Negotiated;
    use butterpollo_session::{
        session::{GUEST_ROOM_OPTION, Launch, Role, Session, Sessions, Transport},
        state::Client,
    };
    use std::net::Ipv4Addr;

    fn test_launch(uuid: &str, transport: Transport, guest_room: bool) -> Launch<(), ()> {
        let mut options = std::collections::BTreeMap::new();
        if guest_room {
            options.insert(GUEST_ROOM_OPTION.into(), "1".into());
        }
        Launch {
            warnings: Default::default(),
            id: format!("launch-{uuid}"),
            client: Client {
                name: uuid.into(),
                uuid: uuid.into(),
                cert: String::new(),
                perm: u32::MAX,
                enabled: true,
                extra: Default::default(),
            },
            peer: IpAddr::V4(Ipv4Addr::LOCALHOST),
            app_id: 0,
            background: Some(false),
            key: [0; 16],
            key_id: 0,
            ping: String::new(),
            connect_data: 0,
            role: Role::Stream,
            created: Instant::now(),
            rtsp_encrypted: false,
            rtsp_counter: Default::default(),
            rtsp_received: Default::default(),
            preparation: Default::default(),
            limiter_policy: Default::default(),
            vrr_requested: false,
            host_audio: guest_room,
            requested_rate: 60_000,
            options,
            audio_preparation: Default::default(),
            preparing: Default::default(),
            transport,
            roaming_offered: Default::default(),
            multilink_offered: Default::default(),
            claimed_until: None,
            nucleus: None,
            held: None,
        }
    }

    #[test]
    fn guest_room_does_not_block_normal_streams_and_is_superseded() {
        let mut sessions: Sessions<(), ()> = Sessions::default();
        let room = test_launch("console-admin", Transport::WebRtc, true);
        assert!(room.is_guest_room());
        sessions.queue(room.clone()).unwrap();
        let started: Arc<Session<(), ()>> = sessions.start(room, Negotiated::default()).unwrap();

        assert!(sessions.has_stream_session());
        assert!(!sessions.held_by_other(Role::Stream, Transport::WebRtc, "tv-client"));
        assert!(!sessions.plain_webrtc_held_by_other("moonlight-client"));
        assert!(sessions.plain_streams().is_empty());

        let canceled = sessions.supersede_guest_rooms();
        drop(canceled);
        assert!(started.stopping());
        assert!(!sessions.has_stream_session());
    }

    #[test]
    fn fanout_link_accepts_media_with_no_followers_and_no_owner_socket() {
        let followers = Arc::new(Followers::default());
        let mut layout = OpusLayout::select(2, false, None).unwrap();
        layout.bitrate = 128_000;
        let link = Box::new(FanoutLink::new(VideoCodec::H264, followers, layout));
        let audio = link.audio_sender().expect("fanout provides audio sink");
        assert_eq!(audio.layout().channels, 2);
        assert_eq!(
            audio.submit(AudioPacket {
                data: vec![0xAA, 0xBB],
                capture: Instant::now(),
                position: 0,
            }),
            Submit::Queued
        );
        let video = link.into_video_sink();
        assert!(video.peer().is_none());
        assert!(video.simulated_losses().is_none());
        assert!(!audio.has_receivers());
        assert!(!video.has_receivers());
    }

    fn test_room(
        f: &butterpollo_stream::state::test_support::Fixture,
        launch_id: &str,
        watcher: Option<tokio::task::JoinHandle<()>>,
    ) -> (GuestRoom, Arc<butterpollo_stream::state::Session>) {
        let mut launch = f.launch(f.client(u32::MAX), Role::Stream);
        launch.id = launch_id.into();
        let session = butterpollo_stream::state::Session::new(launch, Negotiated::default());
        let owner = OwnerGuard::new(
            &f.host,
            Owner {
                spec: crate::sdp::testing::spec(VideoCodec::H264, false),
                audio_layout: None,
                followers: Arc::default(),
                input: input::InputHandle::probe().0,
                session: Arc::downgrade(&session),
                bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
                networked_owner: false,
            },
        );
        let room = GuestRoom {
            launch_id: launch_id.into(),
            session: session.clone(),
            _owner: owner,
            info: GuestRoomInfo {
                codec: "h264".into(),
                width: 1920,
                height: 1080,
                fps: 60,
                bitrate_kbps: 20_000,
                output: None,
            },
            watcher,
        };
        (room, session)
    }

    #[test]
    fn room_slot_start_stop_cancellation_race() {
        let f = butterpollo_stream::state::test_support::Fixture::new();
        let slot = RoomSlot::default();
        assert!(!slot.stop());

        let guard = slot.begin_start().expect("first start claims slot");
        assert!(
            matches!(slot.begin_start(), Err(GuestRoomError::Conflict(_))),
            "concurrent second start must be rejected while starting"
        );
        assert!(!guard.is_cancelled());

        // `stop()` during an in-flight start cancels it and reports `true`.
        assert!(slot.stop());
        assert!(guard.is_cancelled());

        // Attempting to install after cancellation must refuse and return the room for rollback.
        let (room, session) = test_room(&f, "cancelled-launch", None);
        let rejected = guard
            .install(room, || true)
            .expect_err("cancelled start must not install a zombie room");
        rejected.session.stop();
        drop(rejected);
        assert!(session.stopping());
        assert!(slot.info().is_none());

        // Dropping an unfinished StartGuard frees the slot for a fresh start.
        {
            let _abandoned = slot.begin_start().expect("slot free after cancellation");
        }
        let guard2 = slot.begin_start().expect("slot free after guard drop");
        let (room2, session2) = test_room(&f, "live-launch", None);
        assert!(guard2.install(room2, || true).is_ok());
        assert!(slot.info().is_some());
        assert!(slot.stop());
        assert!(session2.stopping());
        assert!(slot.info().is_none());
    }

    #[test]
    fn room_slot_cancel_before_media_start_removes_session_via_fail_start() {
        let f = butterpollo_stream::state::test_support::Fixture::new();
        let mut launch = f.launch(f.client(u32::MAX), Role::Stream);
        launch.options.insert(GUEST_ROOM_OPTION.into(), "1".into());
        let session = {
            let mut sessions = f.host.sessions.lock().unwrap();
            sessions.queue(launch.clone()).unwrap();
            sessions
                .start(launch.clone(), Negotiated::default())
                .unwrap()
        };
        let mut layout = OpusLayout::select(2, false, None).unwrap();
        layout.bitrate = 128_000;
        f.host.webrtc_links.put(
            launch.id.clone(),
            Box::new(FanoutLink::new(VideoCodec::H264, Arc::default(), layout)),
        );
        assert!(!f.host.sessions.lock().unwrap().idle());
        assert!(
            f.host
                .sessions
                .lock()
                .unwrap()
                .active
                .contains_key(&session.launch.id)
        );

        abort_unstarted_room_session(&f.host, &session);

        assert!(session.stopping());
        assert!(
            !f.host
                .sessions
                .lock()
                .unwrap()
                .active
                .contains_key(&session.launch.id),
            "cancelled unstarted guest room must be removed from Sessions::active"
        );
        assert!(
            f.host.sessions.lock().unwrap().idle(),
            "host must return to idle() after cancelling an unstarted guest room"
        );
        assert!(
            f.host.webrtc_links.take(&session.launch.id).is_none(),
            "fanout link must be discarded on cancel"
        );
    }

    #[test]
    fn fanout_sinks_park_at_zero_followers_and_request_idr_on_first_attach() {
        let f = butterpollo_stream::state::test_support::Fixture::new();
        let session = f.session(f.client(u32::MAX), Role::Stream);
        // Clear the initial session IDR so we observe the first-attach trigger directly.
        assert!(session.idr.swap(false, Ordering::AcqRel));

        let followers = Arc::new(Followers::default());
        {
            let weak = Arc::downgrade(&session);
            followers.set_on_first_attach(move || {
                if let Some(s) = weak.upgrade() {
                    s.request_idr();
                }
            });
        }
        let mut layout = OpusLayout::select(2, false, None).unwrap();
        layout.bitrate = 128_000;
        let link = Box::new(FanoutLink::new(VideoCodec::H264, followers.clone(), layout));
        let audio = link.audio_sender().unwrap();
        let video = link.into_video_sink();

        assert!(!audio.has_receivers());
        assert!(!video.has_receivers());
        assert!(!session.idr.load(Ordering::Acquire));

        let (handle1, _addr1) = crate::media::real_handle(Arc::default());
        let (handle2, _addr2) = crate::media::real_handle(Arc::default());
        let feed1 = handle1.feed();
        let feed2 = handle2.feed();

        // A parked video thread wakes promptly when the first follower attaches.
        let waiter_followers = followers.clone();
        let waiter = std::thread::spawn(move || {
            let started = Instant::now();
            let woke = waiter_followers.wait_for_any(Duration::from_secs(2));
            (woke, started.elapsed())
        });
        std::thread::sleep(Duration::from_millis(20));

        assert!(followers.add(1, feed1));
        let (woke, elapsed) = waiter.join().unwrap();
        assert!(woke);
        assert!(
            elapsed < Duration::from_secs(1),
            "parked waiter took too long to wake: {elapsed:?}"
        );
        assert!(audio.has_receivers());
        assert!(video.has_receivers());
        assert!(
            session.idr.swap(false, Ordering::AcqRel),
            "0 -> 1 attach must request an IDR keyframe"
        );

        // Second follower attach does not re-trigger the 0 -> 1 hook.
        assert!(!followers.add(2, feed2));
        assert!(!session.idr.load(Ordering::Acquire));

        // Removing one follower keeps receivers active; removing the last parks again.
        assert!(followers.remove(1));
        assert!(audio.has_receivers());
        assert!(video.has_receivers());
        assert!(followers.remove(2));
        assert!(!audio.has_receivers());
        assert!(!video.has_receivers());
    }

    #[tokio::test]
    async fn webrtc_server_disabled_closes_active_guest_room() {
        let f = butterpollo_stream::state::test_support::Fixture::new();
        *f.host.config.write().unwrap() =
            butterpollo_config::config::Config::parse("webrtc_server = true\n").unwrap();
        let slot = Arc::new(RoomSlot::default());
        let guard = slot.begin_start().unwrap();
        let (mut room, session) = test_room(&f, "watched-room", None);
        room.watcher = spawn_watcher(
            slot.clone(),
            f.host.clone(),
            session.clone(),
            "watched-room".into(),
        );
        assert!(guard.install(room, || true).is_ok());
        assert!(slot.info().is_some());
        assert!(!session.stopping());

        // Turning off `webrtc_server` must stop the active guest room via its watcher.
        *f.host.config.write().unwrap() =
            butterpollo_config::config::Config::parse("webrtc_server = false\n").unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while slot.info().is_some() || !session.stopping() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "guest room did not close after webrtc_server = false"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(session.stopping());
        assert!(slot.info().is_none());
    }

    #[test]
    fn guest_room_bitrate_recovers_when_guest_improves_or_leaves_and_honors_adaptation_off() {
        let f = butterpollo_stream::state::test_support::Fixture::new();
        let (_room, session) = test_room(&f, "bwe-room", None);
        let ceiling = session.bitrate.load(Ordering::Acquire);
        let guests = &crate::WebRtcRuntime::for_host(&f.host).guests;
        let guest = guests.seat_for_test();

        // With no owner WebRTC BWE, guest recovery and departure both restore up to `ceiling`.
        guests.apply_guest_bwe(guest, 4_000, &session);
        assert_eq!(session.bitrate.load(Ordering::Acquire), 4_000);
        guests.apply_guest_bwe(guest, 15_000, &session);
        assert_eq!(session.bitrate.load(Ordering::Acquire), 15_000);
        guests.left(guest);
        assert_eq!(session.bitrate.load(Ordering::Acquire), ceiling);

        // When `bitrate_adaptation = off`, `bitrate_adaptation_for` disables adaptation.
        *f.host.config.write().unwrap() =
            butterpollo_config::config::Config::parse("bitrate_adaptation = off\n").unwrap();
        assert!(!crate::guests::bitrate_adaptation_for(
            &f.host,
            Some(&session)
        ));
        guests.set_bitrate_adaptation(false);
        let guest2 = guests.seat_for_test();
        guests.apply_guest_bwe(guest2, 3_000, &session);
        assert_eq!(session.bitrate.load(Ordering::Acquire), ceiling);
        guests.left(guest2);
        assert_eq!(session.bitrate.load(Ordering::Acquire), ceiling);
    }
}
