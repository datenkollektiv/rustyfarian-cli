//! Self-test of the in-process TLS fake: it must behave on the wire as each test of the fleet
//! transport will assume, or those tests prove nothing.
mod support;

use rustls::client::Resumption;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, ProtocolVersion, RootCertStore, StreamOwned};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use support::tls_fake::{FAKE_IP, Options, Reply, TlsFake};

fn client_config(
    root: &Path,
    versions: &[&'static rustls::SupportedProtocolVersion],
    resume: bool,
) -> Arc<ClientConfig> {
    let mut store = RootCertStore::empty();
    store
        .add(CertificateDer::from_pem_file(root).expect("root.crt"))
        .expect("add root");
    let mut config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(versions)
            .expect("versions")
            .with_root_certificates(store)
            .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    config.resumption = if resume {
        Resumption::in_memory_sessions(8)
    } else {
        Resumption::disabled()
    };
    Arc::new(config)
}

fn tls13_client(fake: &TlsFake) -> Arc<ClientConfig> {
    client_config(fake.root_cert_path(), &[&rustls::version::TLS13], false)
}

/// One request over a fresh connection; the answer's raw text, or the error that stopped it.
fn request(
    fake: &TlsFake,
    config: &Arc<ClientConfig>,
    head_and_body: &str,
) -> std::io::Result<String> {
    let tcp = TcpStream::connect((FAKE_IP, fake.port()))?;
    tcp.set_read_timeout(Some(Duration::from_secs(5)))?;
    let name = ServerName::try_from(FAKE_IP).expect("name").to_owned();
    let conn = ClientConnection::new(config.clone(), name).map_err(std::io::Error::other)?;
    let mut tls = StreamOwned::new(conn, tcp);
    tls.write_all(head_and_body.as_bytes())?;
    tls.flush()?;
    let mut answer = Vec::new();
    // The fake closes only at the end of the connection; read just the one answer.
    let mut buf = [0u8; 1024];
    loop {
        let n = tls.read(&mut buf)?;
        if n == 0 {
            break;
        }
        answer.extend_from_slice(&buf[..n]);
        if answer_complete(&answer) {
            break;
        }
    }
    if answer.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "connection closed without an answer",
        ));
    }
    Ok(String::from_utf8_lossy(&answer).into_owned())
}

/// True once the head and as many body bytes as its Content-Length announces have arrived.
fn answer_complete(answer: &[u8]) -> bool {
    let text = String::from_utf8_lossy(answer);
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return false;
    };
    let length = head
        .lines()
        .find_map(|l| l.strip_prefix("Content-Length: "))
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    body.len() >= length
}

const GET: &str = "GET /rest/v1/ping?x=1 HTTP/1.1\r\nHost: fake\r\nX-Probe: yes\r\n\r\n";

#[test]
fn good_handshake_is_tls13_with_http11_alpn_and_the_request_is_recorded() {
    let fake = TlsFake::with(Options::default(), |_| Reply::ok("pong"));
    let post = "POST /up HTTP/1.1\r\nHost: fake\r\nAuthorization: Basic abc\r\nContent-Length: 5\r\n\r\nhello";
    let answer = request(&fake, &tls13_client(&fake), post).expect("answer");
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(answer.ends_with("pong"), "{answer}");

    let hs = fake.handshakes();
    assert_eq!(hs.len(), 1);
    assert_eq!(hs[0].version, Some(ProtocolVersion::TLSv1_3));
    assert_eq!(hs[0].alpn.as_deref(), Some(&b"http/1.1"[..]));
    assert!(!hs[0].resumed);

    let seen = fake.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].target, "/up");
    assert_eq!(seen[0].header("authorization"), Some("Basic abc"));
    assert_eq!(seen[0].body, b"hello");
}

#[test]
fn the_root_file_is_named_root_crt_and_holds_one_certificate() {
    let fake = TlsFake::start();
    assert_eq!(fake.root_cert_path().file_name().expect("name"), "root.crt");
    let certs: Vec<_> = CertificateDer::pem_file_iter(fake.root_cert_path())
        .expect("pem")
        .collect();
    assert_eq!(certs.len(), 1);
}

#[test]
fn tls12_only_server_is_refused_by_a_tls13_client_but_does_speak_tls12() {
    let fake = TlsFake::with(
        Options {
            tls12_only: true,
            ..Options::default()
        },
        |_| Reply::ok("old"),
    );
    assert!(request(&fake, &tls13_client(&fake), GET).is_err());
    assert!(fake.requests().is_empty());

    let both = client_config(fake.root_cert_path(), &[&rustls::version::TLS12], false);
    request(&fake, &both, GET).expect("a TLS 1.2 client gets through");
    assert_eq!(fake.handshakes()[0].version, Some(ProtocolVersion::TLSv1_2));
}

#[test]
fn tickets_make_resumption_visible_and_a_non_resuming_client_shows_zero() {
    let fake = TlsFake::with(
        Options {
            session_tickets: true,
            ..Options::default()
        },
        |_| Reply::ok("x"),
    );
    let resuming = client_config(fake.root_cert_path(), &[&rustls::version::TLS13], true);
    request(&fake, &resuming, GET).expect("first");
    request(&fake, &resuming, GET).expect("second");
    assert_eq!(fake.handshakes().len(), 2);
    assert_eq!(fake.resumptions(), 1);

    let plain = TlsFake::with(
        Options {
            session_tickets: true,
            ..Options::default()
        },
        |_| Reply::ok("x"),
    );
    let off = tls13_client(&plain);
    request(&plain, &off, GET).expect("first");
    request(&plain, &off, GET).expect("second");
    assert_eq!(plain.handshakes().len(), 2);
    assert_eq!(plain.resumptions(), 0);
}

#[test]
fn wrong_name_expired_leaf_and_unknown_root_are_each_refused() {
    for options in [
        Options {
            wrong_name: true,
            ..Options::default()
        },
        Options {
            expired_leaf: true,
            ..Options::default()
        },
    ] {
        let fake = TlsFake::with(options, |_| Reply::ok("x"));
        let err = request(&fake, &tls13_client(&fake), GET).expect_err("refused");
        assert!(format!("{err:?}").contains("Certificate"), "{err:?}");
        assert!(fake.requests().is_empty());
    }

    let fake = TlsFake::start();
    let other = TlsFake::start();
    let wrong_root = client_config(other.root_cert_path(), &[&rustls::version::TLS13], false);
    let err = request(&fake, &wrong_root, GET).expect_err("unknown root");
    assert!(format!("{err:?}").contains("UnknownIssuer"), "{err:?}");
}

#[test]
fn a_dropped_connection_records_the_request_and_sends_no_answer() {
    let fake = TlsFake::with(Options::default(), |_| Reply::Drop);
    let err = request(&fake, &tls13_client(&fake), GET).expect_err("no answer");
    let _ = err;
    // The fake counts the request before it drops the connection.
    let seen = fake.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].header("x-probe"), Some("yes"));
}
