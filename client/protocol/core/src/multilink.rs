//! Multi-link, wire format v1: a second network path that carries a copy of the media.
//!
//! A client with two network paths to the host opens the second one from its own socket.
//! The host sends a copy of every video (and audio) datagram to it; the first copy to
//! arrive wins. Nothing here moves the session: that is [`crate::roaming`], whose datagram
//! layout and return-routability check this format repeats under its own magic and keys.
//!
//! The exchange runs on the host's control UDP port, outside ENet. Both sides recognise
//! it by [`MAGIC`], which read as an ENet header is peer id 0xFFD, one no host has. A host
//! offers it with the DESCRIBE attribute [`SDP_ATTRIBUTE`]; the client asks for it by
//! sending OPEN. Every datagram is [`DATAGRAM_BYTES`] long, little-endian, sealed with
//! AES-128-GCM:
//!
//! | Off | Len | Field |
//! |---|---|---|
//! | 0 | 4 | magic `0F FD 52 4C` |
//! | 4 | 1 | version `1` |
//! | 5 | 1 | type ([`Kind`]); odd c→h, even h→c |
//! | 6 | 2 | reserved, 0 |
//! | 8 | 8 | session tag |
//! | 16 | 4 | seq, per sender and launch key, starts at 1 and strictly increases |
//! | 20 | 16 | GCM tag; the AAD is bytes 0..20 |
//! | 36 | 16 | ciphertext of the [`Payload`] |
//!
//! The GCM nonce is `type, direction, 0, 0, seq, 0, 0, 0, 0` ([`Header::nonce`]). Keys come
//! from the per-launch `rikey`: key = AES-128-ECB(rikey, [`KEY_BLOCK`]), session tag = the
//! first 8 bytes of AES-128-ECB(rikey, [`TAG_BLOCK`]). This crate has no AES: the host and
//! the client seal and open with their own. [`vectors`] holds known answers.

pub use crate::roaming::{
    DecodeError, Direction, AAD_BYTES, DATAGRAM_BYTES, GCM_TAG_BYTES, NONCE_BYTES, PAYLOAD_BYTES,
    SESSION_TAG_BYTES,
};

/// DESCRIBE attribute a host adds when it accepts a second path. The number is what the
/// host takes, not the wire format's [`VERSION`]: from 1 the media copies, from
/// [`CONTROL_COPIES`] also REPORT, NEED and copies of the client's control datagrams.
pub const SDP_ATTRIBUTE: &str = "a=x-rl-multilink:2";
/// The lowest [`SDP_ATTRIBUTE`] number whose host takes [`Kind::Report`], [`Kind::Need`] and
/// ENet datagrams from the second path.
pub const CONTROL_COPIES: u8 = 2;
/// First four bytes of every multi-link datagram.
pub const MAGIC: [u8; 4] = [0x0F, 0xFD, 0x52, 0x4C];
/// Wire format version.
pub const VERSION: u8 = 1;
/// AES-128-ECB input that derives the multi-link key from the rikey.
pub const KEY_BLOCK: [u8; 16] = *b"RLMLNK-KEY-v1\0\0\0";
/// AES-128-ECB input whose first [`SESSION_TAG_BYTES`] bytes under the rikey are the
/// session tag.
pub const TAG_BLOCK: [u8; 16] = *b"RLMLNK-TAG-v1\0\0\0";
/// How often the client sends KEEPALIVE on an open path, and repeats an unanswered OPEN or
/// CONFIRM.
pub const KEEPALIVE_MS: u64 = 250;
/// The host stops sending to a path this long after it issued the newest token the client
/// returned. The client gives a path up after the same time without STATUS.
pub const PATH_LIFETIME_MS: u64 = 3_000;

/// Datagram type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// Client to host, from the second path's socket.
    Open = 1,
    /// Host to client, to the address OPEN came from.
    Challenge = 2,
    /// Client to host, from the same socket, echoing the challenge.
    Confirm = 3,
    /// Host to client: the path is open and media copies follow.
    Accept = 4,
    /// Client to host, every [`KEEPALIVE_MS`].
    Keepalive = 5,
    /// Host to client: the answer to each KEEPALIVE.
    Status = 6,
    /// Client to host: stop sending copies.
    Close = 7,
    /// Host to client: the path is not open, and why.
    Closed = 8,
    /// Client to host, after KEEPALIVE and at once when the main path pauses. Not answered.
    Report = 9,
    /// Client to host: the main path is silent and the video must come here, or it is well
    /// again. Not answered but by the video.
    Need = 11,
}

impl Kind {
    pub fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            1 => Self::Open,
            2 => Self::Challenge,
            3 => Self::Confirm,
            4 => Self::Accept,
            5 => Self::Keepalive,
            6 => Self::Status,
            7 => Self::Close,
            8 => Self::Closed,
            9 => Self::Report,
            11 => Self::Need,
            _ => return None,
        })
    }

    pub fn direction(self) -> Direction {
        if self as u8 % 2 == 1 {
            Direction::ClientToHost
        } else {
            Direction::HostToClient
        }
    }
}

/// Why the host has no second path open. Unknown values read as "closed".
pub mod reason {
    /// The client sent CLOSE.
    pub const ASKED: u32 = 1;
    /// The host's setting is off, or was turned off.
    pub const DISABLED: u32 = 2;
    /// The path's IP is the one the main path uses (also after a roam onto it).
    pub const MAIN_PATH: u32 = 3;
    /// No path is open at this address: it expired, or was replaced. OPEN again.
    pub const NOT_OPEN: u32 = 4;
    /// The host could not set the path up.
    pub const FAILED: u32 = 5;
}

/// True when `datagram` starts with [`MAGIC`]. A receiver takes every such datagram, and
/// drops it when [`Datagram::decode`] or the GCM open refuses it.
pub fn is_multilink(datagram: &[u8]) -> bool {
    datagram.starts_with(&MAGIC)
}

/// The clear part of a datagram, authenticated as the AAD.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub kind: Kind,
    /// [`TAG_BLOCK`] under the session's rikey; lets the host find the session.
    pub session_tag: [u8; SESSION_TAG_BYTES],
    /// Per sender, starting at 1 and strictly increasing.
    pub seq: u32,
}

impl Header {
    /// Bytes 0..20 of the datagram, which the GCM tag also covers.
    pub fn aad(&self) -> [u8; AAD_BYTES] {
        let mut out = [0; AAD_BYTES];
        out[0..4].copy_from_slice(&MAGIC);
        out[4] = VERSION;
        out[5] = self.kind as u8;
        out[8..16].copy_from_slice(&self.session_tag);
        out[16..20].copy_from_slice(&self.seq.to_le_bytes());
        out
    }

    /// AES-GCM nonce: type, direction, two zero bytes, seq, four zero bytes.
    pub fn nonce(&self) -> [u8; NONCE_BYTES] {
        let mut out = [0; NONCE_BYTES];
        out[0] = self.kind as u8;
        out[1] = self.kind.direction() as u8;
        out[4..8].copy_from_slice(&self.seq.to_le_bytes());
        out
    }
}

/// A whole datagram, still sealed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Datagram {
    pub header: Header,
    pub gcm_tag: [u8; GCM_TAG_BYTES],
    pub ciphertext: [u8; PAYLOAD_BYTES],
}

impl Datagram {
    /// Wire form: [`Header::aad`], GCM tag, ciphertext (the tag comes first).
    pub fn encode(&self) -> [u8; DATAGRAM_BYTES] {
        let mut out = [0; DATAGRAM_BYTES];
        out[..AAD_BYTES].copy_from_slice(&self.header.aad());
        out[AAD_BYTES..AAD_BYTES + GCM_TAG_BYTES].copy_from_slice(&self.gcm_tag);
        out[AAD_BYTES + GCM_TAG_BYTES..].copy_from_slice(&self.ciphertext);
        out
    }

    /// Parses the clear header strictly. The caller then opens the ciphertext with
    /// [`Header::nonce`] and [`Header::aad`], and drops the datagram when that fails.
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        if data.len() != DATAGRAM_BYTES {
            return Err(DecodeError::Length);
        }
        if !is_multilink(data) {
            return Err(DecodeError::Magic);
        }
        if data[4] != VERSION {
            return Err(DecodeError::Version);
        }
        let kind = Kind::from_u8(data[5]).ok_or(DecodeError::Kind)?;
        if data[6] != 0 || data[7] != 0 {
            return Err(DecodeError::Reserved);
        }
        let seq = u32::from_le_bytes([data[16], data[17], data[18], data[19]]);
        if seq == 0 {
            return Err(DecodeError::Seq);
        }
        let mut datagram = Self {
            header: Header {
                kind,
                session_tag: [0; SESSION_TAG_BYTES],
                seq,
            },
            gcm_tag: [0; GCM_TAG_BYTES],
            ciphertext: [0; PAYLOAD_BYTES],
        };
        datagram.header.session_tag.copy_from_slice(&data[8..16]);
        datagram
            .gcm_tag
            .copy_from_slice(&data[AAD_BYTES..AAD_BYTES + GCM_TAG_BYTES]);
        datagram
            .ciphertext
            .copy_from_slice(&data[AAD_BYTES + GCM_TAG_BYTES..]);
        Ok(datagram)
    }
}

/// The sealed content of each type. Counters are since ACCEPT and wrap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Payload {
    /// `nonce_c` is fresh for each attempt and echoed in the CHALLENGE.
    Open {
        nonce_c: u64,
    },
    /// The `nonce_c` and a random challenge for the opening address.
    Challenge {
        nonce_c: u64,
        challenge: u64,
    },
    /// The challenge, proving the client received it at that address.
    Confirm {
        challenge: u64,
    },
    /// The confirmed challenge, the host's UDP source ports for the copies (`audio_port`
    /// 0: audio is not copied) and the first token.
    Accept {
        challenge: u64,
        video_port: u16,
        audio_port: u16,
        token: u32,
    },
    /// The newest token received. `received`: media datagrams that arrived on this path;
    /// `first`: those of them that arrived before the main path's copy, or without one;
    /// `main`: media datagrams that arrived on the main path.
    Keepalive {
        token: u32,
        received: u32,
        first: u32,
        main: u32,
    },
    /// `echo_seq` is the KEEPALIVE's seq (round trip), `token` the next one to return.
    /// `sent` and `dropped`: copies the host sent on this path, and those it did not
    /// because the path's queue or socket was full.
    Status {
        echo_seq: u32,
        token: u32,
        sent: u32,
        dropped: u32,
    },
    Close,
    /// One of [`reason`].
    Closed {
        reason: u32,
    },
    /// What the second path was worth. `main_lost`: video datagrams only the second path
    /// brought; `frames_saved`: pictures complete only thanks to it; `lag_us`: how far the
    /// second path's copies were behind in the last 250 ms, on average, 0 when ahead;
    /// `pauses`: pauses of the main path; `both_pauses`: those during which the second path
    /// was silent too.
    Report {
        main_lost: u32,
        frames_saved: u32,
        lag_us: u32,
        pauses: u16,
        both_pauses: u16,
    },
    /// `picture`: the first picture the client does not have whole, by its frame number on
    /// the wire. `skip`: how many of that picture's datagrams, from its first as sent, need
    /// not come; 0 when unsure. `flags`: [`NEED_VIDEO`] while the main path is silent,
    /// [`NEED_AGAIN`] when this path lost some of `picture`, 0 when all is well. `missing`,
    /// with [`NEED_AGAIN`]: bit `i` is datagram `skip + i` of `picture`; 0 means all from
    /// `skip` on.
    Need {
        picture: u32,
        skip: u16,
        flags: u16,
        missing: u64,
    },
}

/// Flag of [`Payload::Need`]: send the video on this path now. Other bits are ignored.
pub const NEED_VIDEO: u16 = 1;
/// Flag of [`Payload::Need`]: this path lost the `missing` datagrams; send them again.
pub const NEED_AGAIN: u16 = 2;
/// How often the host sends one datagram again on this path, at most.
pub const MOST_REPEATS: u8 = 2;

impl Payload {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Open { .. } => Kind::Open,
            Self::Challenge { .. } => Kind::Challenge,
            Self::Confirm { .. } => Kind::Confirm,
            Self::Accept { .. } => Kind::Accept,
            Self::Keepalive { .. } => Kind::Keepalive,
            Self::Status { .. } => Kind::Status,
            Self::Close => Kind::Close,
            Self::Closed { .. } => Kind::Closed,
            Self::Report { .. } => Kind::Report,
            Self::Need { .. } => Kind::Need,
        }
    }

    /// Plaintext: the fields in declaration order, then zeros.
    pub fn encode(&self) -> [u8; PAYLOAD_BYTES] {
        let mut out = [0; PAYLOAD_BYTES];
        let words = |out: &mut [u8; PAYLOAD_BYTES], words: [u32; 4]| {
            for (at, word) in words.into_iter().enumerate() {
                out[at * 4..at * 4 + 4].copy_from_slice(&word.to_le_bytes());
            }
        };
        match *self {
            Self::Open { nonce_c } => out[0..8].copy_from_slice(&nonce_c.to_le_bytes()),
            Self::Challenge { nonce_c, challenge } => {
                out[0..8].copy_from_slice(&nonce_c.to_le_bytes());
                out[8..16].copy_from_slice(&challenge.to_le_bytes());
            }
            Self::Confirm { challenge } => out[0..8].copy_from_slice(&challenge.to_le_bytes()),
            Self::Accept {
                challenge,
                video_port,
                audio_port,
                token,
            } => {
                out[0..8].copy_from_slice(&challenge.to_le_bytes());
                out[8..10].copy_from_slice(&video_port.to_le_bytes());
                out[10..12].copy_from_slice(&audio_port.to_le_bytes());
                out[12..16].copy_from_slice(&token.to_le_bytes());
            }
            Self::Keepalive {
                token,
                received,
                first,
                main,
            } => words(&mut out, [token, received, first, main]),
            Self::Status {
                echo_seq,
                token,
                sent,
                dropped,
            } => words(&mut out, [echo_seq, token, sent, dropped]),
            Self::Close => {}
            Self::Closed { reason } => words(&mut out, [reason, 0, 0, 0]),
            Self::Report {
                main_lost,
                frames_saved,
                lag_us,
                pauses,
                both_pauses,
            } => {
                let both = u32::from(pauses) | u32::from(both_pauses) << 16;
                words(&mut out, [main_lost, frames_saved, lag_us, both]);
            }
            Self::Need {
                picture,
                skip,
                flags,
                missing,
            } => {
                out[0..4].copy_from_slice(&picture.to_le_bytes());
                out[4..6].copy_from_slice(&skip.to_le_bytes());
                out[6..8].copy_from_slice(&flags.to_le_bytes());
                out[8..16].copy_from_slice(&missing.to_le_bytes());
            }
        }
        out
    }

    /// Parses an opened plaintext of type `kind`; nonzero padding is refused.
    pub fn decode(kind: Kind, plaintext: &[u8; PAYLOAD_BYTES]) -> Option<Self> {
        let u32_at = |at: usize| {
            u32::from_le_bytes([
                plaintext[at],
                plaintext[at + 1],
                plaintext[at + 2],
                plaintext[at + 3],
            ])
        };
        let u64_at = |at: usize| u64::from(u32_at(at)) | u64::from(u32_at(at + 4)) << 32;
        let u16_at = |at: usize| u16::from_le_bytes([plaintext[at], plaintext[at + 1]]);
        let zero_from = |at: usize| plaintext[at..].iter().all(|&byte| byte == 0);
        match kind {
            Kind::Open => zero_from(8).then(|| Self::Open { nonce_c: u64_at(0) }),
            Kind::Challenge => Some(Self::Challenge {
                nonce_c: u64_at(0),
                challenge: u64_at(8),
            }),
            Kind::Confirm => zero_from(8).then(|| Self::Confirm {
                challenge: u64_at(0),
            }),
            Kind::Accept => Some(Self::Accept {
                challenge: u64_at(0),
                video_port: u16_at(8),
                audio_port: u16_at(10),
                token: u32_at(12),
            }),
            Kind::Keepalive => Some(Self::Keepalive {
                token: u32_at(0),
                received: u32_at(4),
                first: u32_at(8),
                main: u32_at(12),
            }),
            Kind::Status => Some(Self::Status {
                echo_seq: u32_at(0),
                token: u32_at(4),
                sent: u32_at(8),
                dropped: u32_at(12),
            }),
            Kind::Close => zero_from(0).then_some(Self::Close),
            Kind::Closed => zero_from(4).then(|| Self::Closed { reason: u32_at(0) }),
            Kind::Report => Some(Self::Report {
                main_lost: u32_at(0),
                frames_saved: u32_at(4),
                lag_us: u32_at(8),
                pauses: u16_at(12),
                both_pauses: u16_at(14),
            }),
            Kind::Need => Some(Self::Need {
                picture: u32_at(0),
                skip: u16_at(4),
                flags: u16_at(6),
                missing: u64_at(8),
            }),
        }
    }
}

/// Known answers every implementation must reproduce, computed with OpenSSL
/// from the rikey of [`crate::roaming::vectors`]. The client's seq runs
/// OPEN 1, KEEPALIVE 3; the host's ACCEPT 2.
pub mod vectors {
    use super::{Payload, DATAGRAM_BYTES};

    pub use crate::roaming::vectors::RIKEY;
    pub const KEY: [u8; 16] = [
        0x1e, 0x9e, 0x53, 0x91, 0xb5, 0xdc, 0x0a, 0x5d, 0x28, 0xae, 0x9b, 0x83, 0xa7, 0x30, 0xd3,
        0x1f,
    ];
    pub const SESSION_TAG: [u8; 8] = [0x18, 0xfe, 0x54, 0x79, 0x5f, 0x7f, 0xd9, 0xf8];
    pub const OPEN: Payload = Payload::Open {
        nonce_c: 0x0123_4567_89ab_cdef,
    };
    pub const ACCEPT: Payload = Payload::Accept {
        challenge: 0xfedc_ba98_7654_3210,
        video_port: 50_000,
        audio_port: 50_001,
        token: 0xdead_beef,
    };
    pub const KEEPALIVE: Payload = Payload::Keepalive {
        token: 0xdead_beef,
        received: 1000,
        first: 10,
        main: 990,
    };
    /// OPEN seq 1.
    pub const OPEN_DATAGRAM: [u8; DATAGRAM_BYTES] = [
        0x0f, 0xfd, 0x52, 0x4c, 0x01, 0x01, 0x00, 0x00, 0x18, 0xfe, 0x54, 0x79, 0x5f, 0x7f, 0xd9,
        0xf8, 0x01, 0x00, 0x00, 0x00, 0xbc, 0xe9, 0x7a, 0x62, 0x17, 0x5b, 0x46, 0x22, 0x0d, 0x49,
        0xd0, 0x44, 0x4b, 0x4b, 0x16, 0x5c, 0xf6, 0x12, 0x4b, 0x5d, 0x17, 0x5a, 0xfd, 0x29, 0xf8,
        0x31, 0xa4, 0xe8, 0xc2, 0xc1, 0xa4, 0x74,
    ];
    /// ACCEPT seq 2.
    pub const ACCEPT_DATAGRAM: [u8; DATAGRAM_BYTES] = [
        0x0f, 0xfd, 0x52, 0x4c, 0x01, 0x04, 0x00, 0x00, 0x18, 0xfe, 0x54, 0x79, 0x5f, 0x7f, 0xd9,
        0xf8, 0x02, 0x00, 0x00, 0x00, 0xcd, 0x65, 0x44, 0xc4, 0x94, 0x32, 0x05, 0xf8, 0x96, 0xdc,
        0x1d, 0xaa, 0x0e, 0x9e, 0x78, 0x0d, 0xfd, 0x8b, 0x47, 0x71, 0x56, 0x1e, 0x27, 0xc5, 0x59,
        0xfa, 0x8a, 0xa2, 0xb8, 0x9b, 0x0e, 0x43,
    ];
    /// KEEPALIVE seq 3.
    pub const KEEPALIVE_DATAGRAM: [u8; DATAGRAM_BYTES] = [
        0x0f, 0xfd, 0x52, 0x4c, 0x01, 0x05, 0x00, 0x00, 0x18, 0xfe, 0x54, 0x79, 0x5f, 0x7f, 0xd9,
        0xf8, 0x03, 0x00, 0x00, 0x00, 0x59, 0xd3, 0x38, 0x18, 0xff, 0x43, 0xc2, 0x68, 0x1c, 0x2a,
        0x6f, 0x81, 0x45, 0x96, 0x43, 0x58, 0x35, 0xe4, 0xc9, 0xf3, 0xbe, 0xcc, 0xbe, 0xdf, 0xc3,
        0x59, 0x4c, 0xba, 0x72, 0xdf, 0xd8, 0xb8,
    ];
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Payload; 10] = [
        Payload::Open {
            nonce_c: 0x0807_0605_0403_0201,
        },
        Payload::Challenge {
            nonce_c: 1,
            challenge: u64::MAX,
        },
        Payload::Confirm { challenge: 9 },
        Payload::Accept {
            challenge: 9,
            video_port: 0x0201,
            audio_port: 0x0403,
            token: 7,
        },
        Payload::Keepalive {
            token: 1,
            received: 2,
            first: 3,
            main: 4,
        },
        Payload::Status {
            echo_seq: 1,
            token: 2,
            sent: 3,
            dropped: 4,
        },
        Payload::Close,
        Payload::Closed {
            reason: reason::DISABLED,
        },
        Payload::Report {
            main_lost: 1,
            frames_saved: 2,
            lag_us: 3,
            pauses: 0x0201,
            both_pauses: 0x0403,
        },
        Payload::Need {
            picture: 9,
            skip: 0x0201,
            flags: NEED_VIDEO | NEED_AGAIN,
            missing: 0x0807_0605_0403_0201,
        },
    ];

    #[test]
    fn magic_reads_as_an_enet_peer_no_host_has_and_is_not_roamings() {
        let peer_id = u16::from_be_bytes([MAGIC[0], MAGIC[1]]);
        assert_eq!(peer_id, 0x0FFD);
        assert!(!crate::roaming::is_roaming(&MAGIC));
        assert!(!is_multilink(&crate::roaming::MAGIC));
        assert_ne!(KEY_BLOCK, crate::roaming::KEY_BLOCK);
        assert_ne!(TAG_BLOCK, crate::roaming::TAG_BLOCK);
    }

    #[test]
    fn payloads_round_trip_and_nonces_never_meet() {
        for (at, payload) in ALL.into_iter().enumerate() {
            let kind = payload.kind();
            let number = if at == 9 { 11 } else { at as u8 + 1 };
            assert_eq!(kind as u8, number);
            assert_eq!(Kind::from_u8(number), Some(kind));
            assert_eq!(Payload::decode(kind, &payload.encode()), Some(payload));
            let nonce = Header {
                kind,
                session_tag: [0; 8],
                seq: 5,
            }
            .nonce();
            assert_eq!(nonce[..2], [number, if number % 2 == 1 { 1 } else { 2 }]);
        }
        assert_eq!((Kind::from_u8(0), Kind::from_u8(10)), (None, None));
        assert_eq!(
            ALL[3].encode(),
            [9, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 7, 0, 0, 0]
        );
        assert_eq!(
            ALL[4].encode(),
            [1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0]
        );
        assert_eq!(
            ALL[8].encode(),
            [1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 1, 2, 3, 4]
        );
        assert_eq!(
            ALL[9].encode(),
            [9, 0, 0, 0, 1, 2, 3, 0, 1, 2, 3, 4, 5, 6, 7, 8]
        );
    }

    #[test]
    fn padding_must_be_zero() {
        for (payload, at) in [(ALL[0], 8), (ALL[2], 15), (ALL[6], 0), (ALL[7], 4)] {
            let mut plain = payload.encode();
            plain[at] = 1;
            assert_eq!(Payload::decode(payload.kind(), &plain), None, "{payload:?}");
        }
    }

    #[test]
    fn decode_is_strict() {
        let header = Header {
            kind: Kind::Open,
            session_tag: [3; 8],
            seq: 1,
        };
        let datagram = Datagram {
            header,
            gcm_tag: [0xAA; 16],
            ciphertext: [0x55; 16],
        };
        let good = datagram.encode();
        assert_eq!(Datagram::decode(&good), Ok(datagram));
        assert_eq!(Datagram::decode(&good[..51]), Err(DecodeError::Length));
        let altered = |at: usize, value: u8| {
            let mut wire = good;
            wire[at] = value;
            Datagram::decode(&wire)
        };
        assert_eq!(altered(1, 0xFE), Err(DecodeError::Magic));
        assert_eq!(altered(4, 2), Err(DecodeError::Version));
        assert_eq!(altered(5, 10), Err(DecodeError::Kind));
        assert_eq!(altered(7, 1), Err(DecodeError::Reserved));
        assert_eq!(altered(16, 0), Err(DecodeError::Seq));
    }

    #[test]
    fn vectors_decode_to_their_headers() {
        for (wire, kind, seq) in [
            (&vectors::OPEN_DATAGRAM, Kind::Open, 1),
            (&vectors::ACCEPT_DATAGRAM, Kind::Accept, 2),
            (&vectors::KEEPALIVE_DATAGRAM, Kind::Keepalive, 3),
        ] {
            let datagram = Datagram::decode(wire).unwrap();
            assert_eq!(
                datagram.header,
                Header {
                    kind,
                    session_tag: vectors::SESSION_TAG,
                    seq
                }
            );
            assert_eq!(&datagram.encode(), wire);
        }
    }
}
