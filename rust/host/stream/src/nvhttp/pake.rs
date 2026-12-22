//! Certificate-fingerprint-bound SPAKE2 PIN pairing endpoints (`POST /access/v1/pake/start`,
//! `POST /access/v1/pake/finish`).
//!
//! Runs over HTTPS with client-certificate proof-of-possession (`tls::Connection::certificate`).
//! Both the client and host SHA-256 X.509 DER fingerprints are bound into the SPAKE2 transcript
//! and confirmation MACs so an active MITM gets at most one online PIN guess and zero offline
//! dictionary search. Legacy `/pair` remains untouched for stock Moonlight clients.

use super::*;
use axum::Json;
use butterpollo_crypto::spake2::{
    CONFIRM_LEN, FINGERPRINT_LEN, HostSpake2Pairing, cert_fingerprint_der, identity_fingerprint,
};
use rubylight_protocol::session_cipher::PAKE_MAX_ATTEMPTS;
use serde::{Deserialize, Serialize};
use std::net::IpAddr;

const SESSION_TTL: Duration = Duration::from_secs(300);
const MAX_SESSIONS: usize = 32;
/// [`SESSION_TTL`] is how long the attempts of an address count.
const TOO_MANY_ATTEMPTS: &str =
    "Too many pairings with this PC failed. Wait five minutes, then try again.";

/// Active SPAKE2 pairing sessions and per-peer failed-attempt lockout state.
#[derive(Default)]
pub struct PakeStore {
    sessions: HashMap<String, ActivePake>,
    attempts: HashMap<IpAddr, (u8, Instant)>,
}

struct ActivePake {
    pake: HostSpake2Pairing,
    pairing_id: String,
    cert_pem: String,
    peer: IpAddr,
    client_fp: [u8; FINGERPRINT_LEN],
    permission: Option<u32>,
    offer: Option<butterpollo_crypto::pairing::Offer>,
    approver: Option<String>,
    created: Instant,
}

impl PakeStore {
    fn expire(&mut self) -> Vec<String> {
        let mut abandoned_approved = Vec::new();
        self.sessions.retain(|_, s| {
            let alive = s.created.elapsed() < SESSION_TTL;
            if !alive && s.approver.is_some() {
                abandoned_approved.push(s.pairing_id.clone());
            }
            alive
        });
        self.attempts
            .retain(|_, (_, at)| at.elapsed() < SESSION_TTL);
        abandoned_approved
    }

    fn locked_out(&mut self, peer: IpAddr) -> (bool, Vec<String>) {
        let abandoned = self.expire();
        let group = crate::network::peer_group(peer.to_canonical());
        let locked = self
            .attempts
            .get(&group)
            .is_some_and(|&(count, _)| u32::from(count) >= PAKE_MAX_ATTEMPTS);
        (locked, abandoned)
    }

    fn record_attempt(&mut self, peer: IpAddr) -> (u8, Vec<String>) {
        let abandoned = self.expire();
        let group = crate::network::peer_group(peer.to_canonical());
        let entry = self.attempts.entry(group).or_insert((0, Instant::now()));
        entry.0 = entry.0.saturating_add(1);
        entry.1 = Instant::now();
        (entry.0, abandoned)
    }

    fn clear_failures(&mut self, peer: IpAddr) {
        let group = crate::network::peer_group(peer.to_canonical());
        self.attempts.remove(&group);
    }
}

fn strike_abandoned_approvals(h: &crate::state::Host, ids: Vec<String>) {
    for id in ids {
        crate::pairing_approvals::failed(h, &id);
    }
}

#[derive(Deserialize)]
pub(super) struct StartRequest {
    unique_id: String,
    #[serde(default)]
    name: Option<String>,
    client_msg_hex: String,
    #[serde(default)]
    otp_auth: Option<String>,
    #[serde(default)]
    salt_hex: Option<String>,
}

#[derive(Serialize)]
struct StartResponse {
    session_id: String,
    host_msg_hex: String,
    host_confirm_hex: String,
    host_cert_pem: String,
}

#[derive(Deserialize)]
pub(super) struct FinishRequest {
    session_id: String,
    client_confirm_hex: String,
}

#[derive(Serialize)]
struct FinishResponse {
    paired: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn json_error(status: StatusCode, message: impl Into<String>) -> Response {
    (
        status,
        Json(FinishResponse {
            paired: false,
            error: Some(message.into()),
        }),
    )
        .into_response()
}

fn der_to_pem(der: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b64 = String::with_capacity(der.len().div_ceil(3) * 4);
    for chunk in der.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        b64.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        b64.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        b64.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        b64.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
    for line in b64.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(line).unwrap());
        pem.push('\n');
    }
    pem.push_str("-----END CERTIFICATE-----\n");
    pem
}

pub(super) async fn pake_start(
    State(h): State<Shared>,
    Extension(connection): Extension<Connection>,
    Json(req): Json<StartRequest>,
) -> Response {
    if !connection.tls {
        return json_error(StatusCode::FORBIDDEN, "TLS client authentication required");
    }
    let Some(client_der) = connection.certificate.as_deref() else {
        return json_error(StatusCode::FORBIDDEN, "client certificate required");
    };
    let peer = connection.peer.ip().to_canonical();
    if !h.config.read().unwrap().boolean("enable_pairing", true) {
        return json_error(StatusCode::FORBIDDEN, pairing::PAIRING_OFF);
    }
    if switched_off(&h, client_der) {
        return json_error(StatusCode::FORBIDDEN, CLIENT_DISABLED);
    }
    let (locked, abandoned) = h.pake_sessions.lock().unwrap().locked_out(peer);
    strike_abandoned_approvals(&h, abandoned);
    if locked {
        return json_error(StatusCode::TOO_MANY_REQUESTS, TOO_MANY_ATTEMPTS);
    }
    if req.unique_id.is_empty()
        || req.unique_id.len() > 256
        || !req
            .unique_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return json_error(StatusCode::BAD_REQUEST, "invalid unique_id");
    }
    let cert_pem = der_to_pem(client_der);
    if let Err(e) = crypto::verify_pairing_certificate(&cert_pem) {
        return json_error(
            StatusCode::BAD_REQUEST,
            format!("invalid client certificate: {e}"),
        );
    }
    let client_msg = match hex::decode(&req.client_msg_hex) {
        Ok(bytes) if !bytes.is_empty() && bytes.len() <= 256 => bytes,
        _ => return json_error(StatusCode::BAD_REQUEST, "invalid client_msg_hex"),
    };
    let name = req.name.unwrap_or_else(|| "Nightjar".into());
    if let Err(e) = butterpollo_crypto::pairing::validate_device_name(&name) {
        return json_error(StatusCode::BAD_REQUEST, e.to_string());
    }
    let client_fp = cert_fingerprint_der(client_der);
    let pid = pairing::pairing_id(&req.unique_id, peer);
    // Evict and strike any previously issued, unfinished SPAKE2 session for this pairing ID
    // belonging to the same client certificate *before* awaiting a new approval so retrying
    // `/pake/start` never kills the new attempt's live approval stored under the same
    // deterministic `pid`, while another NAT peer with a different cert cannot abort it.
    let prior_abandoned = {
        let mut store = h.pake_sessions.lock().unwrap();
        let mut abandoned = Vec::new();
        store.sessions.retain(|_, s| {
            let keep = !(s.pairing_id == pid && s.client_fp == client_fp);
            if !keep && s.approver.is_some() {
                abandoned.push(s.pairing_id.clone());
            }
            keep
        });
        abandoned
    };
    strike_abandoned_approvals(&h, prior_abandoned);
    let (pin, final_name, permission, offer, approver, invite) = if let (
        Some(auth),
        Some(salt_hex),
    ) =
        (req.otp_auth.as_deref(), req.salt_hex.as_deref())
    {
        if let Some((invite, pin)) = crate::invites::matching(&h, auth, salt_hex) {
            tracing::info!(client = %name, invite, %peer, "SPAKE2 pairing from an invite");
            (pin, name, None, None, None, Some(invite))
        } else {
            let matched = match h.otp.lock().unwrap().take_matching(auth, salt_hex, peer) {
                Ok(m) => m,
                Err(e) => {
                    let (_, abandoned) = h.pake_sessions.lock().unwrap().record_attempt(peer);
                    strike_abandoned_approvals(&h, abandoned);
                    return json_error(StatusCode::FORBIDDEN, e.to_string());
                }
            };
            if let Some(otp) = matched {
                tracing::info!(client = %name, "SPAKE2 pairing with a one-time PIN");
                let chosen = if otp.device_name.is_empty() {
                    name
                } else {
                    otp.device_name
                };
                (otp.pin, chosen, otp.permission, Some(otp.offer), None, None)
            } else {
                let (count, abandoned) = h.pake_sessions.lock().unwrap().record_attempt(peer);
                strike_abandoned_approvals(&h, abandoned);
                tracing::warn!(client = %name, attempts = count, "SPAKE2 one-time PIN mismatch");
                return json_error(StatusCode::FORBIDDEN, "invalid one-time PIN");
            }
        }
    } else {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let pending = PendingPin::new(name.clone(), cert_pem.clone(), peer, sender);
        let guard = match pairing::PinGuard::install(&h, &pid, pending) {
            Ok(guard) => guard,
            Err((status, message)) => return json_error(status, message),
        };
        tracing::info!(client = %name, %peer, "SPAKE2 pairing PIN required");
        guard.notify(&name, connection.peer);
        let response = tokio::time::timeout(SESSION_TTL, receiver).await;
        drop(guard);
        let (pin, approved_name, permission, approver) = match response {
            Ok(Ok(approved)) => approved,
            Ok(Err(_)) => {
                return json_error(StatusCode::REQUEST_TIMEOUT, pairing::PAIRING_CANCELLED);
            }
            Err(_) => {
                return json_error(StatusCode::REQUEST_TIMEOUT, pairing::PAIRING_TIMED_OUT);
            }
        };
        (pin, approved_name, permission, None, approver, None)
    };

    let host_fp = identity_fingerprint(&h.identity);
    let mut pake = match HostSpake2Pairing::from_fingerprints(
        pid.clone(),
        final_name,
        client_fp,
        host_fp,
        &pin,
        invite,
    ) {
        Ok(p) => p,
        Err(e) => {
            if approver.is_some() {
                crate::pairing_approvals::not_saved(&h, &pid);
            }
            return json_error(StatusCode::BAD_REQUEST, e.to_string());
        }
    };
    let (host_msg, host_confirm) = match pake.start_challenge(&client_msg) {
        Ok(res) => res,
        Err(e) => {
            let (_, abandoned) = h.pake_sessions.lock().unwrap().record_attempt(peer);
            strike_abandoned_approvals(&h, abandoned);
            if approver.is_some() {
                crate::pairing_approvals::failed(&h, &pid);
            }
            return json_error(StatusCode::BAD_REQUEST, e.to_string());
        }
    };
    let session_id = {
        let mut raw = [0u8; 16];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut raw);
        hex::encode(raw)
    };
    let (abandoned, start_error) = {
        let mut store = h.pake_sessions.lock().unwrap();
        let (locked, mut abandoned) = store.locked_out(peer);
        if locked {
            (
                abandoned,
                Some((StatusCode::TOO_MANY_REQUESTS, TOO_MANY_ATTEMPTS)),
            )
        } else {
            let replacing = store
                .sessions
                .values()
                .any(|s| s.pairing_id == pid && s.client_fp == client_fp);
            if !replacing && store.sessions.len() >= MAX_SESSIONS {
                (
                    abandoned,
                    Some((
                        StatusCode::TOO_MANY_REQUESTS,
                        "too many active SPAKE2 sessions",
                    )),
                )
            } else {
                // Count every issued SPAKE2 challenge against the peer's attempt budget immediately so
                // abandoned /start attempts (e.g. client detects wrong PIN locally and skips /finish)
                // still trigger the 5-attempt lockout. Cleared on successful /finish.
                let (_, more) = store.record_attempt(peer);
                abandoned.extend(more);
                store
                    .sessions
                    .retain(|_, s| !(s.pairing_id == pid && s.client_fp == client_fp));
                store.sessions.insert(
                    session_id.clone(),
                    ActivePake {
                        pake,
                        pairing_id: pid.clone(),
                        cert_pem,
                        peer,
                        client_fp,
                        permission,
                        offer,
                        approver: approver.clone(),
                        created: Instant::now(),
                    },
                );
                (abandoned, None)
            }
        }
    };
    strike_abandoned_approvals(&h, abandoned);
    if let Some((status, msg)) = start_error {
        if approver.is_some() {
            crate::pairing_approvals::not_saved(&h, &pid);
        }
        return json_error(status, msg);
    }
    Json(StartResponse {
        session_id,
        host_msg_hex: hex::encode(host_msg),
        host_confirm_hex: hex::encode(host_confirm),
        host_cert_pem: h.identity.certificate.clone(),
    })
    .into_response()
}

pub(super) async fn pake_finish(
    State(h): State<Shared>,
    Extension(connection): Extension<Connection>,
    Json(req): Json<FinishRequest>,
) -> Response {
    if !connection.tls {
        return json_error(StatusCode::FORBIDDEN, "TLS client authentication required");
    }
    let Some(client_der) = connection.certificate.as_deref() else {
        return json_error(StatusCode::FORBIDDEN, "client certificate required");
    };
    let peer = connection.peer.ip().to_canonical();
    let client_fp = cert_fingerprint_der(client_der);
    let confirm_bytes = match hex::decode(&req.client_confirm_hex) {
        Ok(bytes) if bytes.len() == CONFIRM_LEN => {
            let arr: [u8; CONFIRM_LEN] = bytes.try_into().unwrap();
            arr
        }
        _ => return json_error(StatusCode::BAD_REQUEST, "invalid client_confirm_hex"),
    };
    let (active, mismatch, locked, abandoned) = {
        let mut store = h.pake_sessions.lock().unwrap();
        let mut abandoned = store.expire();
        // Verify peer/certificate identity before removing so a mismatched caller cannot
        // destroy another client's in-flight session. Gate lockout only when no session
        // matched: the 5th attempt's `/pake/start` incremented the counter to
        // `PAKE_MAX_ATTEMPTS` before issuing `session_id`, so rejecting here would brick
        // a valid 5th pairing.
        let identity_ok = store
            .sessions
            .get(&req.session_id)
            .map(|entry| entry.client_fp == client_fp && pairing::is_same_peer(entry.peer, peer));
        match identity_ok {
            Some(false) => {
                let (_, more) = store.record_attempt(peer);
                abandoned.extend(more);
                (None, true, false, abandoned)
            }
            Some(true) => (
                store.sessions.remove(&req.session_id),
                false,
                false,
                abandoned,
            ),
            None => {
                let (locked, more) = store.locked_out(peer);
                abandoned.extend(more);
                (None, false, locked, abandoned)
            }
        }
    };
    strike_abandoned_approvals(&h, abandoned);
    if mismatch {
        return json_error(StatusCode::FORBIDDEN, "SPAKE2 session identity mismatch");
    }
    let Some(mut active) = active else {
        if locked {
            return json_error(StatusCode::TOO_MANY_REQUESTS, TOO_MANY_ATTEMPTS);
        }
        return json_error(StatusCode::NOT_FOUND, "unknown or expired SPAKE2 session");
    };
    tokio::task::spawn_blocking(move || {
        if let Err(e) = active.pake.finish(&confirm_bytes) {
            // Attempt was already counted at /start; do not double-count here.
            crate::pairing_approvals::failed(&h, &active.pairing_id);
            tracing::warn!(client = %active.pake.name, "SPAKE2 confirmation failed");
            return json_error(StatusCode::FORBIDDEN, e.to_string());
        }
        h.pake_sessions.lock().unwrap().clear_failures(peer);
        if let Some(invite) = active.pake.invite {
            if let Err(e) = pairing::complete_invite_pairing(
                &h,
                invite,
                &active.pake.name,
                &active.cert_pem,
                peer,
            ) {
                tracing::warn!(error = %e, client = %active.pake.name, "SPAKE2 invite pairing failed");
                return json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "invite pairing could not be completed",
                );
            }
            return Json(FinishResponse {
                paired: true,
                error: None,
            })
            .into_response();
        }
        let saved = (|| -> Result<()> {
            let mut state = h.paired.write().unwrap();
            let (perm, extra) = state.paired_device_rights(active.permission, active.offer);
            let crate::pairing_approvals::Granted {
                perm,
                extra,
                approver,
            } = crate::pairing_approvals::capped(
                &state,
                active.approver.as_deref(),
                perm,
                extra,
            )?;
            let uuid = uuid::Uuid::new_v4().to_string();
            state.add(
                &h.paired_path,
                Client {
                    name: active.pake.name.clone(),
                    cert: active.cert_pem.clone(),
                    uuid: uuid.clone(),
                    perm,
                    enabled: true,
                    extra,
                },
            )?;
            drop(state);
            tracing::info!(client = %active.pake.name, "Client paired via SPAKE2 and saved");
            let mut paired = serde_json::json!({
                "device": crate::webhooks::device(&uuid, &active.pake.name),
                "transport": "moonlight"
            });
            if let Some(approver) = &approver {
                crate::pairing_approvals::paired(
                    &h,
                    &active.pairing_id,
                    approver,
                    &active.pake.name,
                    peer,
                );
                paired["approved_by"] = crate::webhooks::device(&approver.uuid, &approver.name);
            } else {
                crate::pairing_approvals::paired_by_owner(&h, peer);
            }
            h.webhook("pairing.paired", paired);
            Ok(())
        })();
        match saved {
            Ok(()) => Json(FinishResponse {
                paired: true,
                error: None,
            })
            .into_response(),
            Err(e) => {
                if let Some(revoked) =
                    e.downcast_ref::<crate::pairing_approvals::ApproverRevoked>()
                {
                    crate::pairing_approvals::approver_revoked(
                        &h,
                        &active.pairing_id,
                        revoked.missing,
                    );
                    return json_error(StatusCode::FORBIDDEN, revoked.to_string());
                }
                tracing::warn!(error = %e, client = %active.pake.name, "SPAKE2 paired device could not be saved");
                crate::pairing_approvals::not_saved(&h, &active.pairing_id);
                json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "paired device could not be saved",
                )
            }
        }
    })
    .await
    .unwrap_or_else(|e| {
        json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("SPAKE2 pairing failed: {e}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use butterpollo_crypto::spake2::ClientPairing;
    use std::net::SocketAddr;

    fn static_identity(cert_pem: &str, key_pem: &str) -> crypto::Identity {
        crypto::Identity::from_pem(cert_pem.into(), key_pem.into()).unwrap()
    }

    fn test_client_identity() -> crypto::Identity {
        static_identity(
            include_str!("../../../../core/crypto/testdata/test-client.pem"),
            include_str!("../../../../core/crypto/testdata/test-client.key"),
        )
    }

    fn test_other_identity() -> crypto::Identity {
        static_identity(
            include_str!("../../../../core/crypto/testdata/test-other.pem"),
            include_str!("../../../../core/crypto/testdata/test-other.key"),
        )
    }

    fn test_fresh_identity() -> crypto::Identity {
        static_identity(
            include_str!("../../../../core/crypto/testdata/moonlight-tv-client.pem"),
            include_str!("../../../../core/crypto/testdata/moonlight-tv-client.key"),
        )
    }

    fn test_connection(peer: SocketAddr, client_der: Vec<u8>) -> Connection {
        Connection {
            peer,
            local: "127.0.0.1:47984".parse().unwrap(),
            certificate: Some(client_der),
            tls: true,
            second_screen: false,
        }
    }

    fn set_otp(h: &Shared, pin: &str, passphrase: &str) {
        let offer = h.paired.read().unwrap().offer(None);
        h.otp.lock().unwrap().typed = Some(crate::state::OneTimePin {
            pin: pin.into(),
            passphrase: passphrase.into(),
            device_name: "Test Client".into(),
            created: Instant::now(),
            misses: Default::default(),
            permission: None,
            offer,
        });
    }

    fn otp_auth_hex(pin: &str, salt_hex: &str, passphrase: &str) -> String {
        hex::encode(crypto::hash(
            format!("{pin}{salt_hex}{passphrase}").as_bytes(),
        ))
    }

    #[tokio::test]
    async fn fifth_valid_pake_attempt_succeeds_after_four_failures() {
        let f = crate::state::test_support::Fixture::new();
        let client_id = test_client_identity();
        let client_fp = cert_fingerprint_der(&client_id.der);
        let host_fp = identity_fingerprint(&f.host.identity);
        let peer: SocketAddr = "192.168.1.50:54321".parse().unwrap();
        let conn = test_connection(peer, client_id.der.clone());
        let salt_hex = "0102030405060708090a0b0c0d0e0f10";

        // Burn 4 failed SPAKE2 attempts (wrong PIN on client side -> /finish fails).
        for attempt in 0..(PAKE_MAX_ATTEMPTS - 1) {
            set_otp(&f.host, "1234", "pass");
            let (_, client_msg) = ClientPairing::begin("9999", &client_fp, &host_fp).unwrap();
            let start_resp = pake_start(
                State(f.host.clone()),
                Extension(conn.clone()),
                Json(StartRequest {
                    unique_id: format!("dev-{attempt}"),
                    name: Some("Phone".into()),
                    client_msg_hex: hex::encode(&client_msg),
                    otp_auth: Some(otp_auth_hex("1234", salt_hex, "pass")),
                    salt_hex: Some(salt_hex.into()),
                }),
            )
            .await;
            assert_eq!(start_resp.status(), StatusCode::OK);
            let body = axum::body::to_bytes(start_resp.into_body(), 64 * 1024)
                .await
                .unwrap();
            let started: serde_json::Value = serde_json::from_slice(&body).unwrap();
            let session_id = started["session_id"].as_str().unwrap().to_owned();

            let finish_resp = pake_finish(
                State(f.host.clone()),
                Extension(conn.clone()),
                Json(FinishRequest {
                    session_id,
                    client_confirm_hex: hex::encode([0u8; CONFIRM_LEN]),
                }),
            )
            .await;
            assert_eq!(finish_resp.status(), StatusCode::FORBIDDEN);
        }

        // The 5th attempt with the right PIN must succeed instead of hitting 429 on /finish.
        set_otp(&f.host, "4321", "pass");
        let (client_pake, client_msg) = ClientPairing::begin("4321", &client_fp, &host_fp).unwrap();
        let start_resp = pake_start(
            State(f.host.clone()),
            Extension(conn.clone()),
            Json(StartRequest {
                unique_id: "dev-final".into(),
                name: Some("Phone".into()),
                client_msg_hex: hex::encode(&client_msg),
                otp_auth: Some(otp_auth_hex("4321", salt_hex, "pass")),
                salt_hex: Some(salt_hex.into()),
            }),
        )
        .await;
        assert_eq!(start_resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(start_resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let started: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let session_id = started["session_id"].as_str().unwrap().to_owned();
        let host_msg = hex::decode(started["host_msg_hex"].as_str().unwrap()).unwrap();
        let host_confirm: [u8; 32] = hex::decode(started["host_confirm_hex"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let client_confirm = client_pake.finish(&host_msg, &host_confirm).unwrap();

        let finish_resp = pake_finish(
            State(f.host.clone()),
            Extension(conn.clone()),
            Json(FinishRequest {
                session_id,
                client_confirm_hex: hex::encode(client_confirm),
            }),
        )
        .await;
        assert_eq!(finish_resp.status(), StatusCode::OK);
        let finish_body = axum::body::to_bytes(finish_resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let finished: serde_json::Value = serde_json::from_slice(&finish_body).unwrap();
        assert_eq!(finished["paired"], serde_json::json!(true));
        assert!(!f.host.pake_sessions.lock().unwrap().locked_out(peer.ip()).0);
    }

    #[tokio::test]
    async fn a_device_with_too_many_attempts_is_told_to_wait() {
        let f = crate::state::test_support::Fixture::new();
        let client_id = test_client_identity();
        let client_fp = cert_fingerprint_der(&client_id.der);
        let host_fp = identity_fingerprint(&f.host.identity);
        let peer: SocketAddr = "192.168.1.62:55555".parse().unwrap();
        for _ in 0..PAKE_MAX_ATTEMPTS {
            f.host
                .pake_sessions
                .lock()
                .unwrap()
                .record_attempt(peer.ip());
        }
        let (_, client_msg) = ClientPairing::begin("1234", &client_fp, &host_fp).unwrap();
        let refused = pake_start(
            State(f.host.clone()),
            Extension(test_connection(peer, client_id.der.clone())),
            Json(StartRequest {
                unique_id: "tv".into(),
                name: Some("TV".into()),
                client_msg_hex: hex::encode(&client_msg),
                otp_auth: None,
                salt_hex: None,
            }),
        )
        .await;
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
        let body = axum::body::to_bytes(refused.into_body(), 64 * 1024)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["error"], TOO_MANY_ATTEMPTS);
        assert!(f.host.pins.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn refused_and_cancelled_starts_say_what_the_legacy_handshake_says() {
        let f = crate::state::test_support::Fixture::new();
        let client_id = test_client_identity();
        let client_fp = cert_fingerprint_der(&client_id.der);
        let host_fp = identity_fingerprint(&f.host.identity);
        let peer: SocketAddr = "192.168.1.61:55555".parse().unwrap();
        let start = || {
            let (_, client_msg) = ClientPairing::begin("1234", &client_fp, &host_fp).unwrap();
            pake_start(
                State(f.host.clone()),
                Extension(test_connection(peer, client_id.der.clone())),
                Json(StartRequest {
                    unique_id: "tv".into(),
                    name: Some("TV".into()),
                    client_msg_hex: hex::encode(&client_msg),
                    otp_auth: None,
                    salt_hex: None,
                }),
            )
        };
        async fn said(response: Response) -> (StatusCode, String) {
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            (status, body["error"].as_str().unwrap().to_owned())
        }

        // Someone chooses Cancel on the PC: the waiting PIN goes, and its sender with it.
        let cancel = async {
            while f.host.pins.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            f.host.pins.lock().unwrap().clear();
        };
        let (cancelled, ()) = tokio::join!(start(), cancel);
        assert_eq!(
            said(cancelled).await,
            (
                StatusCode::REQUEST_TIMEOUT,
                pairing::PAIRING_CANCELLED.into()
            )
        );

        // The device is known and switched off: nobody is asked for a PIN.
        let client = Client {
            name: "TV".into(),
            cert: client_id.certificate.clone(),
            uuid: "tv".into(),
            perm: u32::MAX,
            enabled: false,
            extra: Default::default(),
        };
        f.host
            .paired
            .write()
            .unwrap()
            .add(&f.host.paired_path, client)
            .unwrap();
        let refused = tokio::time::timeout(Duration::from_secs(20), start())
            .await
            .expect("the PC asked for a PIN");
        assert_eq!(
            said(refused).await,
            (StatusCode::FORBIDDEN, CLIENT_DISABLED.into())
        );
        assert!(f.host.pins.lock().unwrap().is_empty());

        f.host
            .config
            .write()
            .unwrap()
            .values
            .insert("enable_pairing".into(), "false".into());
        assert_eq!(
            said(start().await).await,
            (StatusCode::FORBIDDEN, pairing::PAIRING_OFF.into())
        );
    }

    #[test]
    fn late_pairing_approval_failure_cleans_up_without_double_strike_after_wait_expires() {
        let f = crate::state::test_support::Fixture::new();
        let address: IpAddr = "192.168.1.77".parse().unwrap();
        let (tx, _rx) = tokio::sync::oneshot::channel();
        {
            let mut approvals = crate::pairing_approvals::approvals(&f.host);
            approvals.running.insert(
                "req-late".into(),
                crate::pairing_approvals::Approval {
                    approver_name: "Phone".into(),
                    device: "Intruder".into(),
                    address,
                    created: Instant::now(),
                    outcome: Some(tx),
                },
            );
            // Simulate HANDSHAKE_WAIT timing out: `native_api::pairing` takes `outcome` and
            // records the strike once.
            assert!(
                approvals
                    .running
                    .get_mut("req-late")
                    .unwrap()
                    .outcome
                    .take()
                    .is_some()
            );
        }
        // A subsequent late `failed()` must remove the stale entry without recording a second strike.
        crate::pairing_approvals::failed(&f.host, "req-late");
        let approvals = crate::pairing_approvals::approvals(&f.host);
        assert!(!approvals.running.contains_key("req-late"));
        assert_eq!(approvals.wrong_pins_at("192.168.1.77"), 0);
    }

    #[tokio::test]
    async fn pake_start_enforces_per_peer_pending_pin_cap() {
        let f = crate::state::test_support::Fixture::new();
        let client_id = test_client_identity();
        let client_fp = cert_fingerprint_der(&client_id.der);
        let host_fp = identity_fingerprint(&f.host.identity);
        let peer: SocketAddr = "192.168.1.60:55555".parse().unwrap();
        let conn = test_connection(peer, client_id.der.clone());

        // Pre-populate 2 pending PIN requests from the same peer.
        for idx in 0..2 {
            let (tx, _rx) = tokio::sync::oneshot::channel();
            f.host.pins.lock().unwrap().insert(
                format!("existing-{idx}"),
                PendingPin {
                    request_id: uuid::Uuid::new_v4(),
                    name: format!("Device {idx}"),
                    certificate: "cert".into(),
                    address: peer.ip(),
                    created: Instant::now(),
                    sender: tx,
                },
            );
        }

        let (_, client_msg) = ClientPairing::begin("1234", &client_fp, &host_fp).unwrap();
        let resp = pake_start(
            State(f.host.clone()),
            Extension(conn),
            Json(StartRequest {
                unique_id: "third-req".into(),
                name: Some("Phone".into()),
                client_msg_hex: hex::encode(&client_msg),
                otp_auth: None,
                salt_hex: None,
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn pake_start_session_cap_does_not_lock_out_peer_and_mismatched_finish_preserves_session()
    {
        let f = crate::state::test_support::Fixture::new();
        let owner_id = test_client_identity();
        let other_id = test_other_identity();
        let owner_fp = cert_fingerprint_der(&owner_id.der);
        let host_fp = identity_fingerprint(&f.host.identity);
        let peer: SocketAddr = "192.168.1.70:55555".parse().unwrap();
        let owner_conn = test_connection(peer, owner_id.der.clone());
        let other_conn = test_connection(peer, other_id.der.clone());
        let salt_hex = "0102030405060708090a0b0c0d0e0f10";

        // Start one valid session for `owner_id`.
        set_otp(&f.host, "1234", "pass");
        let (_, client_msg) = ClientPairing::begin("1234", &owner_fp, &host_fp).unwrap();
        let start_resp = pake_start(
            State(f.host.clone()),
            Extension(owner_conn.clone()),
            Json(StartRequest {
                unique_id: "owner-dev".into(),
                name: Some("Phone".into()),
                client_msg_hex: hex::encode(&client_msg),
                otp_auth: Some(otp_auth_hex("1234", salt_hex, "pass")),
                salt_hex: Some(salt_hex.into()),
            }),
        )
        .await;
        assert_eq!(start_resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(start_resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let started: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let session_id = started["session_id"].as_str().unwrap().to_owned();

        // A mismatched certificate calling `/pake/finish` must fail with 403 without evicting
        // the owner's in-flight session.
        let mismatch_resp = pake_finish(
            State(f.host.clone()),
            Extension(other_conn),
            Json(FinishRequest {
                session_id: session_id.clone(),
                client_confirm_hex: hex::encode([0u8; CONFIRM_LEN]),
            }),
        )
        .await;
        assert_eq!(mismatch_resp.status(), StatusCode::FORBIDDEN);
        assert!(
            f.host
                .pake_sessions
                .lock()
                .unwrap()
                .sessions
                .contains_key(&session_id),
            "mismatched /pake/finish must not delete another client's session"
        );

        // Fill the remaining slots up to MAX_SESSIONS with unrelated peers.
        {
            let mut store = f.host.pake_sessions.lock().unwrap();
            let mut idx = 0u32;
            while store.sessions.len() < MAX_SESSIONS {
                let pake = HostSpake2Pairing::from_fingerprints(
                    format!("filler-{idx}"),
                    "Filler".into(),
                    [idx as u8; FINGERPRINT_LEN],
                    host_fp,
                    "1234",
                    None,
                )
                .unwrap();
                store.sessions.insert(
                    format!("filler-sid-{idx}"),
                    ActivePake {
                        pake,
                        pairing_id: format!("filler-{idx}"),
                        cert_pem: String::new(),
                        peer: "192.168.2.1".parse().unwrap(),
                        client_fp: [idx as u8; FINGERPRINT_LEN],
                        permission: None,
                        offer: None,
                        approver: None,
                        created: Instant::now(),
                    },
                );
                idx += 1;
            }
        }

        // A fresh peer rejected for global MAX_SESSIONS saturation must not burn its attempt budget.
        let fresh_id = test_fresh_identity();
        let fresh_fp = cert_fingerprint_der(&fresh_id.der);
        let fresh_peer: SocketAddr = "192.168.1.99:55555".parse().unwrap();
        let fresh_conn = test_connection(fresh_peer, fresh_id.der.clone());
        set_otp(&f.host, "5678", "pass");
        let (_, fresh_msg) = ClientPairing::begin("5678", &fresh_fp, &host_fp).unwrap();
        let cap_resp = pake_start(
            State(f.host.clone()),
            Extension(fresh_conn),
            Json(StartRequest {
                unique_id: "fresh-dev".into(),
                name: Some("Tablet".into()),
                client_msg_hex: hex::encode(&fresh_msg),
                otp_auth: Some(otp_auth_hex("5678", salt_hex, "pass")),
                salt_hex: Some(salt_hex.into()),
            }),
        )
        .await;
        assert_eq!(cap_resp.status(), StatusCode::TOO_MANY_REQUESTS);
        let mut store = f.host.pake_sessions.lock().unwrap();
        assert!(!store.attempts.contains_key(&fresh_peer.ip()));
        assert!(!store.locked_out(fresh_peer.ip()).0);
    }
}
