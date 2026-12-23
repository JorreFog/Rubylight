//! Multi-link on the host: who may receive a copy of a session's media
//! (`rubylight_protocol::multilink`, Nightjar's `docs/protocol/multi-link.md`).
//!
//! A client opens a second path from another address. As with [`crate::roaming`], only a
//! CONFIRM from exactly that address with the challenge sent to it opens the path. An open
//! path stays open only while the client returns tokens sent to it, so an address that
//! stops receiving stops being sent to. [`Table`] decides; it holds no sockets. The
//! control worker feeds it every datagram with the magic and carries out the [`Action`].
//! Every answer is one datagram of the request's size, to an authenticated, fresh and
//! rate-limited request.
//!
//! [`MediaCopy`] is what the media senders see of an open path.
use crate::roaming::{GLOBAL_PER_SECOND, PENDING_LIFETIME, PREAUTH_PER_SECOND, Window};
use butterpollo_config::config::MultiLinkCopies;
use butterpollo_crypto::crypto::{PacketSealer, ecb_block};
use rubylight_protocol::multilink::{
    DecodeError, KEY_BLOCK, Kind, PAYLOAD_BYTES, SESSION_TAG_BYTES, TAG_BLOCK, reason,
};
use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

pub use rubylight_protocol::multilink::{
    DATAGRAM_BYTES, Datagram, Header, MOST_REPEATS, NEED_AGAIN, NEED_VIDEO, Payload, SDP_ATTRIBUTE,
    is_multilink,
};

/// Authentic datagrams handled per session and second: four KEEPALIVEs and REPORTs, up to
/// twenty NEEDs, and four of OPEN or CONFIRM, with room to spare.
pub const SESSION_PER_SECOND: u32 = 40;
/// How long a returned token keeps the path open, from when the host issued it.
pub const PATH_LIFETIME: Duration =
    Duration::from_millis(rubylight_protocol::multilink::PATH_LIFETIME_MS);
/// Tokens remembered per path: more than [`SESSION_PER_SECOND`] issues in [`PATH_LIFETIME`].
const TOKENS: usize = 64;

/// The settings for the copies, which may change while a path is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopySettings {
    pub copies: MultiLinkCopies,
    /// What the path is to carry while it stands in for the main one, in kbps on the wire;
    /// with [`MultiLinkCopies::Auto`] a stream above it rests there otherwise.
    pub standby_kbps: u32,
}

impl Default for CopySettings {
    fn default() -> Self {
        Self {
            copies: MultiLinkCopies::Auto,
            standby_kbps: 35_000,
        }
    }
}

/// The encoder's rate at which a stream with `fec` percent of FEC, its headers and its sound
/// take `wire` kbps.
pub fn eased_kbps(wire: u32, fec: usize) -> u32 {
    const SOUND: u32 = 600;
    const HEADERS: f64 = 1.07;
    let video = f64::from(wire.saturating_sub(SOUND)) / HEADERS;
    ((video * 100. / (100. + fec as f64)) as u32).max(1)
}

/// The media senders' view of an open second path. Neither call waits for the network.
pub trait MediaCopy: Send + Sync {
    /// Queues a copy of a batch of `stride`-byte video datagrams of `picture`, once the
    /// main path has sent them, or drops it when the path cannot take it in time.
    fn video(&self, picture: Picture, datagrams: &[u8], stride: usize);
    /// Sends a copy of one audio datagram, or drops it when the socket is full.
    fn audio(&self, datagram: &[u8]);
    fn counts(&self) -> Counts;
    /// What the client last reported of this path.
    fn health(&self) -> Health;
    /// The client's KEEPALIVE, and the settings now.
    fn report(&self, health: Health, settings: CopySettings);
    /// The client's REPORT.
    fn client_report(&self, report: Report);
    /// The last of them, if the client sends any.
    fn worth(&self) -> Option<Report>;
    /// The client's NEED.
    fn need(&self, need: Need);
    /// Before each picture is encoded: whether the encoder can lower its rate for a moment.
    /// Returns what the path is to carry, in kbps on the wire, if it stands in for the main
    /// one now and the encoder can; see [`eased_kbps`].
    fn ease(&self, can: bool) -> Option<u32>;
}

/// The picture a batch of video datagrams belongs to.
#[derive(Clone, Copy, Debug)]
pub struct Picture {
    /// Its frame number on the wire.
    pub number: u32,
    /// The time from one picture to the next.
    pub period: Duration,
    /// How many datagrams of the batch, from its first, carry data; the rest are FEC. All
    /// of them where the sender does not know.
    pub data: usize,
    /// The bytes of the whole picture's data datagrams, 0 when not known yet.
    pub planned: usize,
}

/// Copies on one path since it opened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub sent: u64,
    pub sent_bytes: u64,
    /// Datagrams not sent, for any reason.
    pub dropped: u64,
    /// Pictures left out whole, since the path could not have sent their data in time.
    pub skipped_pictures: u64,
    /// Pictures begun whose rest was dropped, since they became too old.
    pub late_pictures: u64,
    /// FEC datagrams left out for data; also in `dropped`.
    pub dropped_fec: u64,
    /// The path's present limit.
    pub limit_bps: u64,
    /// Pictures kept and let go again, since nobody asked ([`MultiLinkCopies::Standby`]).
    pub idle_pictures: u64,
    /// Whether the path is at standby now.
    pub standby: bool,
    /// Times the client began to ask for the video.
    pub starts: u64,
    /// Datagrams sent again because the client named them as lost; also in `sent`.
    pub repeated: u64,
}

/// How fast copies may leave: a second path is often slower than the main one (2.4 GHz
/// beside 6 GHz), and what it cannot carry would queue in the access point and arrive too
/// late. The limit follows what the client says arrived.
#[derive(Clone, Copy, Debug)]
pub struct CopyLimit {
    bps: u64,
    window: Option<(Instant, Counts, u32)>,
    /// Windows in a row in which too little arrived.
    short: u32,
}

impl Default for CopyLimit {
    fn default() -> Self {
        Self {
            bps: Self::START,
            window: None,
            short: 0,
        }
    }
}

impl CopyLimit {
    /// A 2.4 GHz link beside the main one was measured to carry this much steadily.
    pub const START: u64 = 80_000_000;
    pub const MIN: u64 = 5_000_000;
    pub const MAX: u64 = 150_000_000;
    const WINDOW: Duration = Duration::from_secs(1);

    pub fn bps(&self) -> u64 {
        self.bps
    }

    /// The client's `received` against `counts` now, judged once a second. When copies
    /// come `late` the link's buffer is filling, long before anything is lost: the limit
    /// falls to 80 % of what was sent, each second. When less than 90 % arrived twice in a
    /// row, it falls to 85 % of what did, but by at most 30 %. When 97 % arrived and the
    /// limit held something back, it rises by a quarter. At standby it stays as it is: the
    /// few copies then say nothing about it.
    pub fn report(&mut self, now: Instant, counts: Counts, received: u32, late: bool) -> u64 {
        if counts.standby {
            *self = Self {
                bps: self.bps,
                ..Self::default()
            };
            return self.bps;
        }
        let Some((at, before, heard)) = self.window else {
            self.window = Some((now, counts, received));
            return self.bps;
        };
        let elapsed = now.saturating_duration_since(at);
        if elapsed < Self::WINDOW {
            return self.bps;
        }
        self.window = Some((now, counts, received));
        let sent = counts.sent.saturating_sub(before.sent);
        let bits = counts.sent_bytes.saturating_sub(before.sent_bytes) as f64 * 8.;
        let sent_bps = bits / elapsed.as_secs_f64();
        let held_back = counts.skipped_pictures > before.skipped_pictures
            || counts.late_pictures > before.late_pictures
            || counts.dropped_fec > before.dropped_fec;
        // Audio and a still picture say nothing about what the link can carry. But the
        // limit itself may be what keeps every picture back: try again.
        if sent < 50 || sent_bps < Self::MIN as f64 / 2. {
            self.short = 0;
            if held_back {
                self.raise();
            }
            return self.bps;
        }
        let arrived = f64::from(received.wrapping_sub(heard)) / sent as f64;
        let floor = (self.bps as f64 * 0.7).max(Self::MIN as f64);
        let fall = |to: f64| to.max(floor).min(self.bps as f64) as u64;
        if late {
            self.short = 0;
            self.bps = fall(sent_bps * 0.8);
        } else if arrived < 0.9 {
            self.short += 1;
            if self.short >= 2 {
                self.short = 0;
                self.bps = fall(sent_bps * arrived * 0.85);
            }
        } else {
            self.short = 0;
            if arrived > 0.97 && held_back {
                self.raise();
            }
        }
        self.bps
    }

    fn raise(&mut self) {
        self.bps = (self.bps + self.bps / 4).min(Self::MAX);
    }
}

/// [`MultiLinkCopies::Auto`]: everything while the copies stay on time, else standby. Parts
/// of pictures are worth nothing, so a path that cannot take all of them rests instead.
#[derive(Clone, Copy, Debug)]
pub struct AutoStandby {
    /// Bad KEEPALIVEs in a row.
    bad: u32,
    /// When the present state began.
    since: Option<Instant>,
    standby: bool,
    /// How long to rest before everything is tried again.
    rest: Duration,
}

impl Default for AutoStandby {
    fn default() -> Self {
        Self {
            bad: 0,
            since: None,
            standby: false,
            rest: Self::REST / 2,
        }
    }
}

impl AutoStandby {
    /// The first rest; each trial that fails within a minute doubles the next, up to
    /// [`Self::LONGEST`], since a trial fills the link's buffer for half a second.
    pub const REST: Duration = Duration::from_secs(30);
    pub const LONGEST: Duration = Duration::from_secs(480);
    const HELD: Duration = Duration::from_secs(60);

    /// The stream takes more than the path is to carry: rest at once, until
    /// [`Self::REST`] after the last of these.
    pub fn too_fast(&mut self, now: Instant) {
        if !self.standby {
            self.rest = Self::REST;
        }
        self.standby = true;
        self.since = Some(now);
        self.bad = 0;
    }

    /// At each KEEPALIVE: whether copies come `late` or were `held_back` since the last.
    /// Two bad ones in a row begin the rest. Returns whether to be at standby.
    pub fn report(&mut self, now: Instant, late: bool, held_back: bool) -> bool {
        let lasted = now.saturating_duration_since(*self.since.get_or_insert(now));
        if self.standby {
            if lasted >= self.rest {
                self.standby = false;
                self.since = Some(now);
                self.bad = 0;
            }
        } else if late || held_back {
            self.bad += 1;
            if self.bad >= 2 {
                self.rest = if lasted < Self::HELD {
                    (self.rest * 2).min(Self::LONGEST)
                } else {
                    Self::REST
                };
                self.standby = true;
                self.since = Some(now);
            }
        } else {
            self.bad = 0;
        }
        self.standby
    }
}

/// The client's counters (`Payload::Keepalive`); they wrap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Health {
    pub received: u32,
    /// Copies that arrived before the main path's, or without one.
    pub first: u32,
    pub main: u32,
}

/// What the client says the path was worth (`Payload::Report`); the counters wrap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub main_lost: u32,
    pub frames_saved: u32,
    pub lag_us: u32,
    pub pauses: u16,
    pub both_pauses: u16,
}

/// The client's request for the video on this path (`Payload::Need`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Need {
    pub picture: u32,
    pub skip: u16,
    pub flags: u16,
    pub missing: u64,
}

/// The multi-link key and session tag of one launch's `rikey`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keys {
    pub key: [u8; 16],
    pub session_tag: [u8; SESSION_TAG_BYTES],
}

impl Keys {
    pub fn derive(rikey: &[u8; 16]) -> Self {
        let mut session_tag = [0; SESSION_TAG_BYTES];
        session_tag.copy_from_slice(&ecb_block(rikey, TAG_BLOCK)[..SESSION_TAG_BYTES]);
        Self {
            key: ecb_block(rikey, KEY_BLOCK),
            session_tag,
        }
    }
}

/// Seals `payload` as the sender's datagram `seq`.
pub fn seal(
    sealer: &PacketSealer,
    session_tag: [u8; SESSION_TAG_BYTES],
    seq: u32,
    payload: Payload,
) -> [u8; DATAGRAM_BYTES] {
    let header = Header {
        kind: payload.kind(),
        session_tag,
        seq,
    };
    let mut ciphertext = payload.encode();
    let gcm_tag = sealer
        .seal_aad(&header.nonce(), &header.aad(), &mut ciphertext)
        .expect("AES-GCM encryption failed");
    Datagram {
        header,
        gcm_tag,
        ciphertext,
    }
    .encode()
}

/// Opens a decoded datagram; `None` when the GCM tag fails or the padding is not zero.
pub fn open(sealer: &PacketSealer, datagram: &Datagram) -> Option<Payload> {
    let mut plaintext: [u8; PAYLOAD_BYTES] = datagram.ciphertext;
    sealer
        .open_aad(
            &datagram.header.nonce(),
            &datagram.header.aad(),
            &datagram.gcm_tag,
            &mut plaintext,
        )
        .then(|| Payload::decode(datagram.header.kind, &plaintext))
        .flatten()
}

/// Why a datagram was dropped. A dropped datagram is never answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The clear header is malformed.
    Decode(DecodeError),
    /// A type only a host sends.
    Direction,
    /// No session has this tag, or it is stopping.
    UnknownSession,
    GlobalRate,
    SessionRate,
    /// The GCM tag does not verify or the padding is not zero.
    Authentication,
    /// Seq not above the last one seen from the client.
    Replay,
    /// CONFIRM without a pending OPEN from this very address, or after it expired.
    NoPending,
    /// CONFIRM with another challenge than the one sent.
    Challenge,
    /// The host's seq would wrap; it never reuses a nonce.
    SeqExhausted,
}

/// What the table must know of a session to decide.
#[derive(Clone, Copy, Debug)]
pub struct Facts {
    /// The IP the main path uses.
    pub main: IpAddr,
    /// The host's setting.
    pub enabled: bool,
    pub counts: Counts,
}

/// What the caller does with an accepted datagram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action<K> {
    /// Send `datagram` to `to`.
    Reply {
        to: SocketAddr,
        datagram: [u8; DATAGRAM_BYTES],
    },
    /// `peer` proved itself: set the path up, then call [`Table::opened`] and send what it
    /// returns. Replaces any path the session has.
    Open {
        id: K,
        peer: SocketAddr,
        challenge: u64,
    },
    /// As `Reply`, for a KEEPALIVE on the open path.
    Health {
        id: K,
        to: SocketAddr,
        datagram: [u8; DATAGRAM_BYTES],
        health: Health,
    },
    /// A REPORT from the open path. Not answered.
    Report { id: K, report: Report },
    /// A NEED from the open path. Answered only with video.
    Need { id: K, need: Need },
    /// Stop the session's copies, then send `datagram`, if any.
    Close {
        id: K,
        to: SocketAddr,
        datagram: Option<[u8; DATAGRAM_BYTES]>,
        /// One of [`reason`].
        reason: u32,
    },
}

#[derive(Clone, Copy)]
struct Pending {
    peer: SocketAddr,
    nonce_c: u64,
    challenge: u64,
    expires: Instant,
}

struct Path {
    peer: SocketAddr,
    challenge: u64,
    ports: (u16, u16),
    /// Tokens sent to `peer` and not yet returned, oldest first.
    tokens: VecDeque<(Instant, u32)>,
    /// [`PATH_LIFETIME`] after the newest returned token was issued.
    until: Instant,
}

impl Path {
    fn issue(&mut self, now: Instant, token: u32) -> u32 {
        if self.tokens.len() >= TOKENS {
            self.tokens.pop_front();
        }
        self.tokens.push_back((now, token));
        token
    }

    fn returned(&mut self, token: u32) {
        if let Some(at) = self.tokens.iter().position(|(_, sent)| *sent == token) {
            self.until = self.tokens[at].0 + PATH_LIFETIME;
            self.tokens.drain(..=at);
        }
    }
}

struct Entry<K> {
    id: K,
    keys: Keys,
    sealer: PacketSealer,
    client_seq: u32,
    host_seq: u32,
    pending: Option<Pending>,
    path: Option<Path>,
    preauth: Window,
    window: Window,
}

impl<K> Entry<K> {
    fn answer(&mut self, payload: Payload) -> Result<[u8; DATAGRAM_BYTES], Refusal> {
        self.host_seq = self.host_seq.checked_add(1).ok_or(Refusal::SeqExhausted)?;
        Ok(seal(
            &self.sealer,
            self.keys.session_tag,
            self.host_seq,
            payload,
        ))
    }
}

/// The second paths of every session offered one. It outlives the control worker, and an
/// entry lives as long as its launch key, so neither side ever repeats a seq under a key.
pub struct Table<K> {
    entries: Vec<Entry<K>>,
    window: Window,
    random: Box<dyn FnMut() -> u64 + Send>,
}

impl<K: Clone + PartialEq> Default for Table<K> {
    fn default() -> Self {
        Self::with_random(|| u64::from_le_bytes(butterpollo_crypto::crypto::random()))
    }
}

impl<K: Clone + PartialEq> Table<K> {
    /// A table whose challenges and tokens come from `random`.
    pub fn with_random(random: impl FnMut() -> u64 + Send + 'static) -> Self {
        Self {
            entries: Vec::new(),
            window: Window::new(),
            random: Box::new(random),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Accepts multi-link for session `id`. A key seen before keeps its seqs.
    pub fn insert(&mut self, id: K, rikey: &[u8; 16]) {
        let keys = Keys::derive(rikey);
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.keys == keys) {
            if entry.id != id {
                entry.id = id;
                entry.pending = None;
                entry.path = None;
            }
            return;
        }
        self.entries.push(Entry {
            id,
            sealer: PacketSealer::new(&keys.key),
            keys,
            client_seq: 0,
            host_seq: 0,
            pending: None,
            path: None,
            preauth: Window::new(),
            window: Window::new(),
        });
    }

    /// Forgets every launch key not among `rikeys`: its launch ended for good.
    pub fn retain_launches<'a>(&mut self, rikeys: impl IntoIterator<Item = &'a [u8; 16]>) {
        let keys: Vec<Keys> = rikeys.into_iter().map(Keys::derive).collect();
        self.entries.retain(|entry| keys.contains(&entry.keys));
    }

    /// Handles one datagram that starts with the magic. `facts` says what the table must
    /// know of a session, or `None` when it is gone or stopping.
    pub fn on_datagram(
        &mut self,
        now: Instant,
        from: SocketAddr,
        data: &[u8],
        facts: impl FnOnce(&K) -> Option<Facts>,
    ) -> Result<Action<K>, Refusal> {
        let datagram = Datagram::decode(data).map_err(Refusal::Decode)?;
        if !matches!(
            datagram.header.kind,
            Kind::Open | Kind::Confirm | Kind::Keepalive | Kind::Close | Kind::Report | Kind::Need
        ) {
            return Err(Refusal::Direction);
        }
        let entry = self
            .entries
            .iter_mut()
            .find(|entry| entry.keys.session_tag == datagram.header.session_tag)
            .ok_or(Refusal::UnknownSession)?;
        // Bound the GCM work before anything is authenticated, as roaming does.
        if !entry.preauth.admit(now, PREAUTH_PER_SECOND) {
            return Err(Refusal::SessionRate);
        }
        if !self.window.admit(now, GLOBAL_PER_SECOND) {
            return Err(Refusal::GlobalRate);
        }
        let payload = open(&entry.sealer, &datagram).ok_or(Refusal::Authentication)?;
        if datagram.header.seq <= entry.client_seq {
            return Err(Refusal::Replay);
        }
        entry.client_seq = datagram.header.seq;
        if !entry.window.admit(now, SESSION_PER_SECOND) {
            return Err(Refusal::SessionRate);
        }
        let facts = facts(&entry.id).ok_or(Refusal::UnknownSession)?;
        let here = entry
            .path
            .as_ref()
            .is_some_and(|path| path.peer == from && now < path.until);
        let refused = if payload == Payload::Close {
            Some(reason::ASKED)
        } else if !facts.enabled {
            Some(reason::DISABLED)
        } else if facts.main.to_canonical() == from.ip().to_canonical() {
            Some(reason::MAIN_PATH)
        } else if matches!(
            payload,
            Payload::Keepalive { .. } | Payload::Report { .. } | Payload::Need { .. }
        ) && !here
        {
            Some(reason::NOT_OPEN)
        } else {
            None
        };
        if let Some(reason) = refused {
            let datagram = entry.answer(Payload::Closed { reason })?;
            if entry.pending.is_some_and(|pending| pending.peer == from) {
                entry.pending = None;
            }
            // Only the path's own address closes it here; `sweep` handles the rest.
            if !here {
                return Ok(Action::Reply { to: from, datagram });
            }
            entry.path = None;
            return Ok(Action::Close {
                id: entry.id.clone(),
                to: from,
                datagram: Some(datagram),
                reason,
            });
        }
        match payload {
            Payload::Open { nonce_c } => {
                // Repeated OPENs hear the same challenge, which a slow CONFIRM answers.
                let pending = match entry.pending {
                    Some(pending)
                        if pending.peer == from
                            && pending.nonce_c == nonce_c
                            && now < pending.expires =>
                    {
                        pending
                    }
                    _ => Pending {
                        peer: from,
                        nonce_c,
                        challenge: (self.random)(),
                        expires: now + PENDING_LIFETIME,
                    },
                };
                let datagram = entry.answer(Payload::Challenge {
                    nonce_c,
                    challenge: pending.challenge,
                })?;
                entry.pending = Some(pending);
                Ok(Action::Reply { to: from, datagram })
            }
            Payload::Confirm { challenge } => {
                // Its ACCEPT was lost: say it again.
                if here
                    && let Some(path) = &mut entry.path
                    && path.challenge == challenge
                {
                    let token = path.issue(now, (self.random)() as u32);
                    let (video_port, audio_port) = path.ports;
                    let datagram = entry.answer(Payload::Accept {
                        challenge,
                        video_port,
                        audio_port,
                        token,
                    })?;
                    return Ok(Action::Reply { to: from, datagram });
                }
                let pending = entry
                    .pending
                    .filter(|pending| pending.peer == from && now < pending.expires)
                    .ok_or(Refusal::NoPending)?;
                if pending.challenge != challenge {
                    return Err(Refusal::Challenge);
                }
                entry.pending = None;
                Ok(Action::Open {
                    id: entry.id.clone(),
                    peer: from,
                    challenge,
                })
            }
            Payload::Keepalive {
                token,
                received,
                first,
                main,
            } => {
                let next = (self.random)() as u32;
                if let Some(path) = &mut entry.path {
                    path.returned(token);
                    path.issue(now, next);
                }
                let datagram = entry.answer(Payload::Status {
                    echo_seq: datagram.header.seq,
                    token: next,
                    sent: facts.counts.sent as u32,
                    dropped: facts.counts.dropped as u32,
                })?;
                Ok(Action::Health {
                    id: entry.id.clone(),
                    to: from,
                    datagram,
                    health: Health {
                        received,
                        first,
                        main,
                    },
                })
            }
            Payload::Report {
                main_lost,
                frames_saved,
                lag_us,
                pauses,
                both_pauses,
            } => Ok(Action::Report {
                id: entry.id.clone(),
                report: Report {
                    main_lost,
                    frames_saved,
                    lag_us,
                    pauses,
                    both_pauses,
                },
            }),
            Payload::Need {
                picture,
                skip,
                flags,
                missing,
            } => Ok(Action::Need {
                id: entry.id.clone(),
                need: Need {
                    picture,
                    skip,
                    flags,
                    missing,
                },
            }),
            _ => Err(Refusal::Direction),
        }
    }

    /// The caller set up the path of an [`Action::Open`] with these source ports (video,
    /// audio), or could not. Returns the ACCEPT or CLOSED to send to `peer`.
    pub fn opened(
        &mut self,
        now: Instant,
        id: &K,
        peer: SocketAddr,
        challenge: u64,
        ports: Option<(u16, u16)>,
    ) -> Option<[u8; DATAGRAM_BYTES]> {
        let token = (self.random)() as u32;
        let entry = self.entries.iter_mut().find(|entry| entry.id == *id)?;
        let Some(ports) = ports else {
            entry.path = None;
            return entry
                .answer(Payload::Closed {
                    reason: reason::FAILED,
                })
                .ok();
        };
        let datagram = entry
            .answer(Payload::Accept {
                challenge,
                video_port: ports.0,
                audio_port: ports.1,
                token,
            })
            .ok()?;
        let mut path = Path {
            peer,
            challenge,
            ports,
            tokens: VecDeque::new(),
            until: now + PATH_LIFETIME,
        };
        path.issue(now, token);
        entry.path = Some(path);
        Some(datagram)
    }

    /// Closes the paths that expired, whose session went, whose setting was turned off, or
    /// whose IP the main path moved to. Only the last two are told.
    pub fn sweep(
        &mut self,
        now: Instant,
        mut facts: impl FnMut(&K) -> Option<Facts>,
    ) -> Vec<Action<K>> {
        let mut closed = Vec::new();
        for entry in &mut self.entries {
            let Some(path) = &entry.path else { continue };
            let (peer, expired) = (path.peer, now >= path.until);
            let (reason, tell) = match facts(&entry.id) {
                _ if expired => (reason::NOT_OPEN, false),
                None => (reason::NOT_OPEN, false),
                Some(facts) if !facts.enabled => (reason::DISABLED, true),
                Some(facts) if facts.main.to_canonical() == peer.ip().to_canonical() => {
                    (reason::MAIN_PATH, true)
                }
                Some(_) => continue,
            };
            entry.path = None;
            closed.push(Action::Close {
                id: entry.id.clone(),
                to: peer,
                datagram: tell
                    .then(|| entry.answer(Payload::Closed { reason }).ok())
                    .flatten(),
                reason,
            });
        }
        closed
    }
}

#[cfg(test)]
mod tests;
