//! Unit tests for [`HostClient`] request targets, launch timeouts, and placeholder box art.

use super::*;
use std::io::{Read, Write};

// Nightjar #88: a launch waited for the PC's answer without any limit.
#[test]
fn a_launch_the_pc_never_answers_fails_with_its_own_words() {
    assert!(LAUNCH_READ_TIMEOUT > READ_TIMEOUT);
    let timed_out = || Error::Io(std::io::ErrorKind::TimedOut.into());
    let unanswered = launch_failure(timed_out(), LAUNCH_READ_TIMEOUT, LAUNCH_READ_TIMEOUT);
    assert!(unanswered.is_launch_unanswered());
    assert!(
        unanswered.to_string().contains("within 120 seconds"),
        "{unanswered}"
    );
    assert!(
        matches!(&unanswered, Error::Io(e) if e.kind() == std::io::ErrorKind::Other),
        "not a dropped connection a retry would cure"
    );
    let would_block = Error::Io(std::io::ErrorKind::WouldBlock.into());
    assert!(
        launch_failure(would_block, LAUNCH_READ_TIMEOUT, LAUNCH_READ_TIMEOUT)
            .is_launch_unanswered()
    );
    // A connect that timed out early stays the usual failure.
    let early = launch_failure(timed_out(), Duration::from_secs(5), LAUNCH_READ_TIMEOUT);
    assert!(!early.is_launch_unanswered());
    assert!(matches!(&early, Error::Io(e) if e.kind() == std::io::ErrorKind::TimedOut));
    // Anything else is passed on.
    assert!(matches!(
        launch_failure(Error::Cancelled, LAUNCH_READ_TIMEOUT, LAUNCH_READ_TIMEOUT),
        Error::Cancelled
    ));
    assert!(!Error::Cancelled.is_launch_unanswered());
}

#[test]
fn a_detached_client_still_reaches_the_host_after_a_cancel() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let host = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut request = [0u8; 4096];
        let _ = socket.read(&mut request);
        socket
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
    });
    let identity = Arc::new(identity::tests::fixture());
    let client = HostClient::new("127.0.0.1", port, identity)
        .unwrap()
        .with_https_port(47984);
    client.cancel_pending_requests();
    assert!(matches!(
        client.server_info_http(true),
        Err(Error::Cancelled)
    ));
    let detached = client.detached();
    assert_eq!(detached.state.lock().unwrap().https_port, 47984);
    assert!(!matches!(
        detached.server_info_http(true),
        Err(Error::Cancelled)
    ));
    host.join().unwrap();
}

#[test]
fn only_a_second_screens_client_marks_its_requests() {
    let identity = Arc::new(identity::tests::fixture());
    let first = HostClient::new("127.0.0.1", 47989, identity).unwrap();
    let target = first.url_target("launch", Some("appid=1"));
    assert!(target.starts_with("launch?appid=1&uniqueid="), "{target}");
    assert!(!target.contains(SECOND_SCREEN_PARAMETER), "{target}");
    let second = first.detached().with_second_screen();
    for (path, query) in [
        ("launch", Some("appid=1")),
        ("cancel", None),
        ("api/abr", None),
    ] {
        let target = second.url_target(path, query);
        assert!(target.ends_with("&rlSecondScreen=1"), "{target}");
        assert_eq!(
            target.matches(SECOND_SCREEN_PARAMETER).count(),
            1,
            "{target}"
        );
    }
    assert!(
        second
            .detached()
            .url_target("bitrate", None)
            .ends_with("&rlSecondScreen=1")
    );
    assert!(
        !first
            .url_target("bitrate", None)
            .contains(SECOND_SCREEN_PARAMETER)
    );
}

#[test]
fn the_hosts_placeholder_box_art_is_no_cover() {
    let placeholder = include_bytes!("../../tests/fixtures/box-placeholder.png");
    assert!(is_placeholder_box_art(placeholder));
    let mut other = placeholder.to_vec();
    other[600] ^= 1;
    assert!(
        !is_placeholder_box_art(&other),
        "a cover of the same size is a cover"
    );
    assert!(!is_placeholder_box_art(&[]));
    // In the monorepo the fixture is the host's own placeholder.
    let host = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../rust/assets/package/box.png"
    );
    if let Ok(host) = std::fs::read(host) {
        assert_eq!(host, placeholder.to_vec());
    }
}

/// A paired PC on loopback: answers `requests` HTTPS requests, one a connection, with the status
/// and body `answer` gives for the request head.
fn https_host(
    requests: usize,
    answer: impl Fn(&str) -> (&'static str, String) + Send + 'static,
) -> (HostClient, std::thread::JoinHandle<()>) {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let identity = Arc::new(identity::tests::fixture());
    let certificate = identity.certificate_der().to_vec();
    let key = PrivatePkcs8KeyDer::from(identity.private_key_pkcs8().to_vec());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(certificate.clone())],
            PrivateKeyDer::Pkcs8(key),
        )
        .unwrap();
    let config = Arc::new(config);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        for _ in 0..requests {
            let (socket, _) = listener.accept().unwrap();
            let session = rustls::ServerConnection::new(config.clone()).unwrap();
            let mut tls = rustls::StreamOwned::new(session, socket);
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                tls.read_exact(&mut byte).unwrap();
                head.push(byte[0]);
            }
            let (status, body) = answer(&String::from_utf8_lossy(&head));
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            // A client that gave up has closed: its own result says so.
            let _ = tls.write_all(reply.as_bytes());
            tls.conn.send_close_notify();
            let _ = tls.flush();
        }
    });
    let client = HostClient::new("127.0.0.1", 47989, identity)
        .unwrap()
        .with_https_port(port);
    client.pin_server_certificate_der(Some(certificate));
    (client, server)
}

#[test]
fn a_pc_without_automatic_bitrate_is_not_an_error() {
    let (client, server) = https_host(1, |_| ("404 Not Found", String::new()));
    assert!(!client.abr_capabilities().unwrap().supported);
    server.join().unwrap();
    let (client, server) = https_host(1, |_| ("503 Service Unavailable", String::new()));
    assert!(matches!(
        client.abr_capabilities(),
        Err(Error::Status { code: 503, .. })
    ));
    server.join().unwrap();
}

thread_local! {
    /// The path and timeouts of every request `HostClient::request` built on this thread.
    pub(super) static SENT: std::cell::RefCell<Vec<(String, Timeouts)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

// The PC answers once the game has closed, which may take longer than any read timeout.
#[test]
fn the_cancel_request_has_no_read_timeout() {
    let (client, server) = https_host(2, |head| {
        let body = if head.starts_with("GET /cancel?") {
            "<root status_code=\"200\"><cancel>1</cancel></root>".to_owned()
        } else {
            serverinfo::tests::RUBYLIGHT.replace("<currentgame>5<", "<currentgame>0<")
        };
        ("200 OK", body)
    });
    assert!(client.cancel().unwrap());
    server.join().unwrap();
    let sent = SENT.take();
    let (_, cancel) = sent.iter().find(|(path, _)| path == "cancel").unwrap();
    assert_eq!((cancel.connect, cancel.read), (LONG_CONNECT_TIMEOUT, None));
}

/// A PC with `identity`'s certificate that refuses to pair, saying `plain` over HTTP and `secure`
/// over HTTPS; `pake` is the status of a refused PAKE start, if it offers PAKE. Returns its HTTP
/// port. Its threads end with the test process.
fn refusing_pc(
    identity: ClientIdentity,
    pake: Option<&'static str>,
    plain: &str,
    secure: &str,
) -> u16 {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    trait Stream: Read + Write {}
    impl<T: Read + Write> Stream for T {}
    fn serve(stream: &mut dyn Stream, info: &str, pake: &str, said: &str) {
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") {
            if !matches!(stream.read(&mut byte), Ok(1)) {
                return; // Only the certificate was asked for.
            }
            head.push(byte[0]);
        }
        let head = String::from_utf8(head).unwrap();
        let length = head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .map_or(0, |(_, value)| value.trim().parse().unwrap());
        stream.read_exact(&mut vec![0; length]).unwrap();
        let (status, body) = if head.contains("/serverinfo?") {
            ("200 OK", info.to_owned())
        } else if head.contains("/access/v1/pake/start") {
            let body = serde_json::json!({"paired": false, "error": said});
            (pake, body.to_string())
        } else {
            (
                "200 OK",
                format!(
                    r#"<root status_code="400" status_message="{said}"><paired>0</paired></root>"#
                ),
            )
        };
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.flush();
    }

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(identity.certificate_der().to_vec())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                identity.private_key_pkcs8().to_vec(),
            )),
        )
        .unwrap();
    let config = Arc::new(config);
    let https = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let http = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = http.local_addr().unwrap().port();
    let info = serverinfo::tests::RUBYLIGHT
        .replace("<PairStatus>1<", "<PairStatus>0<")
        .replace(
            "<HttpsPort>47984<",
            &format!("<HttpsPort>{}<", https.local_addr().unwrap().port()),
        )
        .replace(
            "</root>",
            &format!(
                "<PairingPakeVersion>{}</PairingPakeVersion></root>",
                i32::from(pake.is_some())
            ),
        );
    let pake = pake.unwrap_or("404 Not Found");
    let (plain, secure, secure_info) = (plain.to_owned(), secure.to_owned(), info.clone());
    std::thread::spawn(move || {
        for mut socket in http.incoming().flatten() {
            serve(&mut socket, &info, pake, &plain);
        }
    });
    std::thread::spawn(move || {
        for socket in https.incoming().flatten() {
            let session = rustls::ServerConnection::new(config.clone()).unwrap();
            let mut tls = rustls::StreamOwned::new(session, socket);
            serve(&mut tls, &secure_info, pake, &secure);
            tls.conn.send_close_notify();
            let _ = tls.flush();
        }
    });
    port
}

const FORBIDDEN: Option<&str> = Some("403 Forbidden");

/// Pairs by PIN with the PC on `port`, paired before with `pinned`: how it failed and the words
/// kept of the PC.
fn refused_words(
    port: u16,
    pinned: Option<&ClientIdentity>,
) -> (nightjar_policy::hosts::PairFailureKind, Option<String>) {
    let pin = crate::hosts::pairing::PairSecret::Pin("1234".into());
    refused_secret(port, pinned, &pin)
}

fn refused_secret(
    port: u16,
    pinned: Option<&ClientIdentity>,
    secret: &crate::hosts::pairing::PairSecret,
) -> (nightjar_policy::hosts::PairFailureKind, Option<String>) {
    use crate::hosts::pairing::execute_pair_checked;
    let client = HostClient::new("127.0.0.1", port, Arc::new(identity::tests::fixture())).unwrap();
    client.pin_server_certificate_der(pinned.map(|pc| pc.certificate_der().to_vec()));
    let kind = execute_pair_checked(&client, secret, pinned.is_some(), false, &[]).unwrap_err();
    let words = client.take_pairing_refusal();
    assert_eq!(client.take_pairing_refusal(), None, "read once");
    assert_eq!(
        client.server_certificate_der().as_deref(),
        pinned.map(|pc| pc.certificate_der()),
        "a refused pairing changes no certificate"
    );
    (kind, words)
}

const PAIRING_OFF: &str = "Pairing is turned off on this PC. In the Rubylight console, open Devices and choose Allow pairing.";

#[test]
fn a_refused_pairing_keeps_the_pcs_own_words() {
    use nightjar_policy::hosts::PairFailureKind::Failed;
    let pc = identity::tests::fixture_other;
    // A new PC: the answer to this pairing, in either handshake.
    for pake in [None, FORBIDDEN] {
        let port = refusing_pc(pc(), pake, PAIRING_OFF, PAIRING_OFF);
        let expected = (Failed, Some(PAIRING_OFF.to_owned()));
        assert_eq!(refused_words(port, None), expected, "PAKE {pake:?}");
        // The paired PC says the same over the connection that proves it.
        assert_eq!(refused_words(port, Some(&pc())), expected, "PAKE {pake:?}");
    }
    let port = refusing_pc(pc(), None, "pairing is disabled", "");
    assert_eq!(
        refused_words(port, None),
        (Failed, Some("pairing is disabled".into()))
    );
}

/// Refused before anyone looked at the PIN, so the PIN is not called wrong.
#[test]
fn a_pc_that_takes_no_more_attempts_does_not_call_the_pin_wrong() {
    use nightjar_policy::hosts::PairFailureKind::Failed;
    let wait = "Too many pairings with this PC failed. Wait five minutes, then try again.";
    let pc = identity::tests::fixture_other();
    let port = refusing_pc(pc, Some("429 Too Many Requests"), wait, wait);
    assert_eq!(refused_words(port, None), (Failed, Some(wait.into())));
}

/// A used code is refused at once. Nobody was asked for a PIN, so none came too late.
#[test]
fn a_spent_one_time_code_asks_for_a_new_code() {
    use crate::hosts::pairing::PairSecret;
    use nightjar_policy::hosts::PairFailureKind::{LinkPinWrong, OneTimePinWrong};
    let spent = "no one-time pairing code is live: it was used or has expired";
    let pc = identity::tests::fixture_other;
    let typed = PairSecret::OneTime {
        pin: "1234".into(),
        passphrase: "pass".into(),
    };
    let link = PairSecret::Link(Box::new(rubylight_protocol::pairing_uri::PairingUri {
        host: "127.0.0.1".into(),
        port: 47989,
        otp: "1234".into(),
        passphrase: "pass".into(),
        unique_id: String::new(),
        cert_sha256: crate::http::certificate_sha256_der(pc().certificate_der()),
        name: String::new(),
    }));
    for pake in [None, FORBIDDEN] {
        let port = refusing_pc(pc(), pake, spent, spent);
        for (secret, kind) in [(&typed, OneTimePinWrong), (&link, LinkPinWrong)] {
            assert_eq!(
                refused_secret(port, None, secret),
                (kind, Some(spent.into())),
                "PAKE {pake:?}"
            );
        }
    }
}

#[test]
fn words_that_only_seem_to_come_from_the_paired_pc_are_dropped() {
    use nightjar_policy::hosts::PairFailureKind::Failed;
    let (saved, other) = (identity::tests::fixture, identity::tests::fixture_other);
    let lie = "Your PC needs help. Call the number on this screen and read out the PIN you see.";
    // Another machine answers at the saved PC's address, over HTTP and with its own certificate.
    for pake in [None, FORBIDDEN] {
        let port = refusing_pc(other(), pake, lie, lie);
        assert_eq!(
            refused_words(port, Some(&saved())),
            (Failed, None),
            "PAKE {pake:?}"
        );
    }
    // The saved PC is there, but something else answered the plain request.
    let port = refusing_pc(other(), None, lie, "missing client certificate");
    assert_eq!(refused_words(port, Some(&other())), (Failed, None));
}
