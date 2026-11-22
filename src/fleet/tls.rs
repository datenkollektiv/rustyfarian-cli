//! The fleet client's TLS: our own rustls connector under ureq (ADR-007).
//!
//! ureq's `TlsConfig` cannot say "TLS 1.3 only" or "no session resumption", so ureq is built
//! without any TLS feature and this connector is chained after its TCP and proxy connectors.
//! The rules live in `client_config`: the ring provider passed explicitly (never a process
//! default), TLS 1.3 only, exactly one trusted root, no resumption, no early data, ALPN
//! `http/1.1`. This is the only file that touches the rustls connector API.

use std::fmt;
use std::io::{Read, Write};
use std::sync::Arc;

use rustls::client::Resumption;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{CertificateError, ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, Either, LazyBuffers, NextTimeout, Transport,
    TransportAdapter,
};

/// A failed TLS handshake, carried through ureq as the payload of an `Error::Io` so the client
/// can tell it from a plain I/O failure and report it as "unreachable" with the real reason.
#[derive(Debug)]
pub(crate) struct TlsFailure(pub String);

impl fmt::Display for TlsFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TlsFailure {}

/// The reason text of a handshake failure out of an error chain, when it is one.
pub(crate) fn handshake_failure(e: &ureq::Error) -> Option<&str> {
    match e {
        ureq::Error::Io(io) => io
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<TlsFailure>())
            .map(|f| f.0.as_str()),
        _ => None,
    }
}

/// The certificates in `bytes`; other PEM sections are ignored. Exactly one is required, so a
/// bundle can never widen the trust silently.
///
/// `what` names the root in the "more than one" message ("the fleet root", "the bench CA").
pub(crate) fn single_certificate(
    bytes: &[u8],
    what: &str,
) -> Result<CertificateDer<'static>, String> {
    let mut certs = Vec::new();
    for item in CertificateDer::pem_slice_iter(bytes) {
        match item {
            Ok(c) => certs.push(c),
            Err(e) => return Err(format!("is not valid PEM ({e})")),
        }
    }
    let count = certs.len();
    match (certs.pop(), count) {
        (Some(c), 1) => Ok(c),
        (None, _) => {
            Err("holds no PEM certificate (expected -----BEGIN CERTIFICATE-----)".to_string())
        }
        _ => Err(format!(
            "holds {count} certificates; exactly one is required ({what}), so trust is never widened by a bundle"
        )),
    }
}

/// The one rule set of the fleet client. Fails when `root` is not a usable CA certificate,
/// instead of silently trusting nothing.
pub(crate) fn client_config(root: CertificateDer<'static>) -> Result<ClientConfig, String> {
    let mut store = RootCertStore::empty();
    store
        .add(root)
        .map_err(|e| format!("is not a usable certificate ({e})"))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| format!("TLS 1.3 is not available ({e})"))?
        .with_root_certificates(store)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    config.resumption = Resumption::disabled();
    config.enable_early_data = false;
    Ok(config)
}

/// Words for the operator: what is wrong with the server's certificate, or the handshake.
fn explain(err: &rustls::Error, host: &str, root_var: &str) -> String {
    use rustls::Error as E;
    match err {
        E::InvalidCertificate(CertificateError::UnknownIssuer) => {
            format!("the server certificate is not signed by the root in {root_var}")
        }
        E::InvalidCertificate(
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
        ) => {
            format!("the server certificate is not valid for {host}; it must name that IP address")
        }
        E::InvalidCertificate(
            CertificateError::Expired | CertificateError::ExpiredContext { .. },
        ) => "the server certificate has expired".to_string(),
        E::InvalidCertificate(
            CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. },
        ) => "the server certificate is not valid yet; check this machine's clock".to_string(),
        E::InvalidCertificate(other) => format!("the server certificate is refused ({other:?})"),
        E::PeerIncompatible(_) | E::AlertReceived(_) => {
            format!("the server does not speak TLS 1.3, which is required ({err})")
        }
        other => format!("the TLS handshake failed ({other})"),
    }
}

fn failure(msg: String) -> ureq::Error {
    ureq::Error::Io(std::io::Error::new(
        std::io::ErrorKind::ConnectionAborted,
        TlsFailure(msg),
    ))
}

fn handshake_error(e: &std::io::Error, host: &str, root_var: &str) -> ureq::Error {
    let rustls_err = e
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>());
    match rustls_err {
        Some(err) => failure(explain(err, host, root_var)),
        None => failure(format!("the TLS handshake failed ({e})")),
    }
}

/// What differs between the clients that share this connector.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Policy {
    /// Let plain `http://` through untouched. The fleet client never does.
    pub allow_plain: bool,
    /// The environment variable that names the one trusted root, for error texts.
    pub root_var: &'static str,
}

/// Wraps the chained TCP transport in TLS; refuses plain http unless the policy allows it.
pub(crate) struct FleetTlsConnector {
    /// `None` for a client that has no root (plain http only); a TLS target then fails.
    config: Option<Arc<ClientConfig>>,
    policy: Policy,
    /// Host and port of the CONNECT proxy, if any. The hop to the proxy itself is plain TCP and
    /// passes through; the tunnel to the target is the one wrapped in TLS.
    proxy: Option<(String, u16)>,
}

impl FleetTlsConnector {
    pub(crate) fn new(
        config: Option<Arc<ClientConfig>>,
        proxy: Option<(String, u16)>,
        policy: Policy,
    ) -> Self {
        FleetTlsConnector {
            config,
            proxy,
            policy,
        }
    }

    fn is_proxy_hop(&self, uri: &ureq::http::Uri) -> bool {
        self.proxy.as_ref().is_some_and(|(host, port)| {
            uri.host().is_some_and(|h| h.eq_ignore_ascii_case(host))
                && uri.port_u16().unwrap_or(80) == *port
        })
    }
}

impl fmt::Debug for FleetTlsConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FleetTlsConnector")
    }
}

impl<In: Transport> Connector<In> for FleetTlsConnector {
    type Out = Either<In, TlsTransport>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        let Some(transport) = chained else {
            return Err(failure("no connection to wrap in TLS".to_string()));
        };
        if !details.needs_tls() && self.is_proxy_hop(details.uri) {
            return Ok(Some(Either::A(transport)));
        }
        if !details.needs_tls() && self.policy.allow_plain {
            return Ok(Some(Either::A(transport)));
        }
        if !details.needs_tls() {
            return Err(failure(
                "refusing plain http: the fleet client speaks https only".to_string(),
            ));
        }
        if transport.is_tls() {
            return Ok(Some(Either::A(transport)));
        }
        let Some(config) = &self.config else {
            return Err(failure(format!(
                "no root certificate is configured; set {} for https",
                self.policy.root_var
            )));
        };
        // The IP literal of the URL: no SNI, and the certificate must carry it as an IP SAN.
        let host = details
            .uri
            .host()
            .map(|h| h.trim_start_matches('[').trim_end_matches(']'))
            .unwrap_or_default();
        let name = ServerName::try_from(host)
            .map_err(|_| failure(format!("{host:?} is not a valid server name")))?
            .to_owned();
        let mut conn = ClientConnection::new(config.clone(), name)
            .map_err(|e| failure(explain(&e, host, self.policy.root_var)))?;
        let mut sock = TransportAdapter::new(transport.boxed(), details.current_time.clone());
        sock.set_timeout(details.timeout);
        while conn.is_handshaking() {
            conn.complete_io(&mut sock)
                .map_err(|e| handshake_error(&e, host, self.policy.root_var))?;
        }
        let buffers = LazyBuffers::new(
            details.config.input_buffer_size(),
            details.config.output_buffer_size(),
        );
        Ok(Some(Either::B(TlsTransport {
            buffers,
            stream: StreamOwned { conn, sock },
        })))
    }
}

pub(crate) struct TlsTransport {
    buffers: LazyBuffers,
    stream: StreamOwned<ClientConnection, TransportAdapter>,
}

impl fmt::Debug for TlsTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TlsTransport")
    }
}

impl Transport for TlsTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.stream.sock.set_timeout(timeout);
        let output = &self.buffers.output()[..amount];
        self.stream.write_all(output)?;
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        self.stream.sock.set_timeout(timeout);
        let input = self.buffers.input_append_buf();
        let amount = self.stream.read(input)?;
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        self.stream.sock.get_mut().is_open()
    }

    fn is_tls(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Public, non-secret bytes: a SEQUENCE that is no certificate.
    fn pem_of(der: &[u8]) -> String {
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD.encode(der);
        format!("-----BEGIN CERTIFICATE-----\n{b64}\n-----END CERTIFICATE-----\n")
    }

    #[test]
    fn exactly_one_certificate_is_required() {
        let one = pem_of(&[0x30, 0x03, 0x02, 0x01, 1]);
        assert!(single_certificate(one.as_bytes(), "the fleet root").is_ok());
        let two = format!("{one}{one}");
        let e = single_certificate(two.as_bytes(), "the fleet root").expect_err("two");
        assert!(
            e.contains("2 certificates") && e.contains("exactly one"),
            "{e}"
        );
        let e = single_certificate(b"hello\n", "the fleet root").expect_err("none");
        assert!(e.contains("no PEM certificate"), "{e}");
        let e = single_certificate(
            b"-----BEGIN CERTIFICATE-----\n%%%\n-----END CERTIFICATE-----\n",
            "the fleet root",
        )
        .expect_err("bad base64");
        assert!(e.contains("not valid PEM"), "{e}");
    }

    #[test]
    fn a_certificate_that_is_junk_does_not_make_a_config() {
        let junk = single_certificate(
            pem_of(&[0x30, 0x03, 0x02, 0x01, 7]).as_bytes(),
            "the fleet root",
        )
        .expect("one");
        let e = client_config(junk).expect_err("junk");
        assert!(e.contains("not a usable certificate"), "{e}");
    }

    #[test]
    fn explain_names_the_certificate_problem() {
        use rustls::Error as E;
        let say = |e: E| explain(&e, "127.0.0.1", "FLEET_ROOT_CERT");
        assert!(
            say(E::InvalidCertificate(CertificateError::UnknownIssuer)).contains("FLEET_ROOT_CERT")
        );
        assert!(
            say(E::InvalidCertificate(CertificateError::NotValidForName)).contains("127.0.0.1")
        );
        assert!(say(E::InvalidCertificate(CertificateError::Expired)).contains("expired"));
        assert!(say(E::HandshakeNotComplete).contains("handshake failed"));
    }
}
