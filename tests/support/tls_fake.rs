//! An in-process HTTPS server for tests: rustls (ring) with a throw-away root made by rcgen.
//!
//! It stands in for the fleet backend's Management API so the TLS rules are proven on the wire:
//! which protocol version was negotiated, which ALPN was chosen, whether a session was resumed.
//! It records every request (method, target, headers, body) and can drop a connection without
//! answering, to simulate a lost answer. No real network beyond 127.0.0.1 is used.
#![allow(dead_code)]

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, date_time_ymd,
};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{HandshakeKind, ProtocolVersion, ServerConfig, ServerConnection, StreamOwned};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// The address the leaf certificate is valid for, and the fake listens on.
pub const FAKE_IP: &str = "127.0.0.1";
/// The address a "wrong name" leaf is issued for instead.
const OTHER_IP: &str = "198.51.100.7";
const IO_TIMEOUT: Duration = Duration::from_secs(5);

/// How the fake presents itself. The default is a correct TLS 1.3 server without tickets.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Speak TLS 1.2 only (a client that insists on 1.3 must refuse it).
    pub tls12_only: bool,
    /// The leaf names another address than the one dialled.
    pub wrong_name: bool,
    /// The leaf expired long ago.
    pub expired_leaf: bool,
    /// Issue session tickets, so a client that resumes can be caught.
    pub session_tickets: bool,
    /// Sign the leaf with the one root of this test process (`shared_root_cert_path`) instead
    /// of a root of its own, so a command can be given its root before the fake exists.
    pub shared_root: bool,
    /// Speak plain http on the port instead of TLS (the bench client allows it).
    pub plain_http: bool,
}

/// One request as the fake saw it.
#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    /// Path and query exactly as sent.
    pub target: String,
    /// In wire order, names as sent.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Recorded {
    /// Case-insensitive lookup of the first header with this name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// What the handler decides for one request.
pub enum Reply {
    Answer {
        status: u16,
        headers: Vec<(String, String)>,
        body: String,
    },
    /// Close the connection after reading the whole request, without a byte of answer.
    Drop,
    /// Write these bytes as they are (a truncated or malformed answer), then close.
    Raw(Vec<u8>),
}

impl Reply {
    pub fn ok(body: &str) -> Reply {
        Reply::status(200, body)
    }
    pub fn status(status: u16, body: &str) -> Reply {
        Reply::Answer {
            status,
            headers: Vec::new(),
            body: body.to_string(),
        }
    }
}

/// One completed TLS handshake.
#[derive(Clone, Debug)]
pub struct Handshake {
    pub version: Option<ProtocolVersion>,
    pub alpn: Option<Vec<u8>>,
    pub resumed: bool,
}

type Handler = Box<dyn Fn(&Recorded) -> Reply + Send + Sync>;

#[derive(Default)]
struct Shared {
    requests: Vec<Recorded>,
    handshakes: Vec<Handshake>,
}

pub struct TlsFake {
    port: u16,
    root_path: PathBuf,
    plain: bool,
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// Keeps `root.crt` alive.
    _dir: tempfile::TempDir,
}

impl TlsFake {
    /// A correct server that answers every request with `200` and an empty body.
    pub fn start() -> TlsFake {
        TlsFake::with(Options::default(), |_| Reply::ok(""))
    }

    pub fn with(
        options: Options,
        handler: impl Fn(&Recorded) -> Reply + Send + Sync + 'static,
    ) -> TlsFake {
        let dir = tempfile::tempdir().expect("tempdir");
        let (root_pem, config) = server_config(options);
        let root_path = dir.path().join("root.crt");
        std::fs::write(&root_path, root_pem).expect("write root.crt");

        let listener = TcpListener::bind((FAKE_IP, 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let handler: Arc<Handler> = Arc::new(Box::new(handler));

        let thread = {
            let (shared, stop, config) = (shared.clone(), stop.clone(), Arc::new(config));
            let plain = options.plain_http;
            std::thread::spawn(move || {
                for tcp in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(tcp) = tcp else { continue };
                    let (shared, config, handler) =
                        (shared.clone(), config.clone(), handler.clone());
                    std::thread::spawn(move || {
                        let _ = if plain {
                            let _ = tcp.set_read_timeout(Some(IO_TIMEOUT));
                            let _ = tcp.set_write_timeout(Some(IO_TIMEOUT));
                            serve_requests(tcp, &shared, &handler)
                        } else {
                            serve_connection(tcp, config, &shared, &handler)
                        };
                    });
                }
            })
        };
        TlsFake {
            port,
            plain: options.plain_http,
            root_path,
            shared,
            stop,
            thread: Some(thread),
            _dir: dir,
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn url(&self) -> String {
        let scheme = if self.plain { "http" } else { "https" };
        format!("{scheme}://{FAKE_IP}:{}", self.port)
    }

    /// The PEM file holding exactly the one root that signed the leaf (`root.crt`).
    pub fn root_cert_path(&self) -> &Path {
        &self.root_path
    }

    /// Every request received, in order (a dropped one included).
    pub fn requests(&self) -> Vec<Recorded> {
        self.lock().requests.clone()
    }

    /// Every handshake that completed.
    pub fn handshakes(&self) -> Vec<Handshake> {
        self.lock().handshakes.clone()
    }

    /// How many completed handshakes resumed an earlier session.
    pub fn resumptions(&self) -> usize {
        self.lock().handshakes.iter().filter(|h| h.resumed).count()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for TlsFake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the blocked accept so the thread sees the flag.
        let _ = TcpStream::connect((FAKE_IP, self.port));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Every root gets its own name, so a client trusting another fake's root fails on the issuer
/// (unknown root) rather than on a signature that merely shares the name.
fn next_root_number() -> usize {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    N.fetch_add(1, Ordering::SeqCst)
}

struct Ca {
    params: CertificateParams,
    key_der: Vec<u8>,
    pem: String,
}

fn make_ca() -> Ca {
    let mut params = CertificateParams::default();
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(
        DnType::CommonName,
        format!("fake fleet root {}", next_root_number()),
    );
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let key = KeyPair::generate().expect("root key");
    let root = params.self_signed(&key).expect("root cert");
    Ca {
        params,
        key_der: key.serialize_der(),
        pem: root.pem(),
    }
}

fn shared_ca() -> &'static Ca {
    static CA: OnceLock<Ca> = OnceLock::new();
    CA.get_or_init(make_ca)
}

/// The certificate file of the root every `shared_root` fake of this process is signed by.
/// Written once, under the target directory of the test run (never the repository).
pub fn shared_root_cert_path() -> PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        // Set for integration tests only; the unit tests that include this file never call here.
        let dir = Path::new(
            option_env!("CARGO_TARGET_TMPDIR")
                .unwrap_or(concat!(env!("CARGO_MANIFEST_DIR"), "/target/tmp")),
        );
        std::fs::create_dir_all(dir).expect("target tmpdir");
        let path = dir.join(format!("fleet-shared-root-{}.crt", std::process::id()));
        std::fs::write(&path, &shared_ca().pem).expect("write shared root");
        path
    })
    .clone()
}

/// Root PEM and the server config whose leaf the root signed.
fn server_config(options: Options) -> (String, ServerConfig) {
    let own;
    let ca = if options.shared_root {
        shared_ca()
    } else {
        own = make_ca();
        &own
    };
    let root_key = KeyPair::try_from(ca.key_der.as_slice()).expect("root key");

    let name = if options.wrong_name {
        OTHER_IP
    } else {
        FAKE_IP
    };
    let mut leaf_params = CertificateParams::new(vec![name.to_string()]).expect("leaf params");
    leaf_params.distinguished_name = DistinguishedName::new();
    leaf_params
        .distinguished_name
        .push(DnType::CommonName, "fake fleet leaf");
    if options.expired_leaf {
        leaf_params.not_before = date_time_ymd(2000, 1, 1);
        leaf_params.not_after = date_time_ymd(2001, 1, 1);
    }
    let leaf_key = KeyPair::generate().expect("leaf key");
    let issuer = Issuer::new(ca.params.clone(), root_key);
    let leaf = leaf_params
        .signed_by(&leaf_key, &issuer)
        .expect("leaf cert");

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let versions: &[&rustls::SupportedProtocolVersion] = if options.tls12_only {
        &[&rustls::version::TLS12]
    } else {
        &[&rustls::version::TLS13]
    };
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)
        .expect("protocol versions")
        .with_no_client_auth()
        .with_single_cert(vec![leaf.der().clone()], key)
        .expect("server cert");
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    if options.session_tickets {
        config.ticketer = rustls::crypto::ring::Ticketer::new().expect("ticketer");
    }
    (ca.pem.clone(), config)
}

fn serve_connection(
    mut tcp: TcpStream,
    config: Arc<ServerConfig>,
    shared: &Mutex<Shared>,
    handler: &Handler,
) -> std::io::Result<()> {
    tcp.set_read_timeout(Some(IO_TIMEOUT))?;
    tcp.set_write_timeout(Some(IO_TIMEOUT))?;
    let mut conn = ServerConnection::new(config).map_err(std::io::Error::other)?;
    while conn.is_handshaking() {
        conn.complete_io(&mut tcp)?;
    }
    let handshake = Handshake {
        version: conn.protocol_version(),
        alpn: conn.alpn_protocol().map(<[u8]>::to_vec),
        resumed: matches!(conn.handshake_kind(), Some(HandshakeKind::Resumed)),
    };
    shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .handshakes
        .push(handshake);

    serve_requests(StreamOwned::new(conn, tcp), shared, handler)
}

/// The request loop, over any byte stream: a TLS session or a bare socket.
fn serve_requests<S: Read + Write>(
    stream: S,
    shared: &Mutex<Shared>,
    handler: &Handler,
) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream);
    while let Some(request) = read_request(&mut stream)? {
        // Recorded before the handler runs: a slow or dropped answer still counts as one request.
        shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .requests
            .push(request.clone());
        let reply = handler(&request);
        match reply {
            Reply::Drop => return Ok(()),
            Reply::Raw(bytes) => {
                let out = stream.get_mut();
                out.write_all(&bytes)?;
                out.flush()?;
                return Ok(());
            }
            Reply::Answer {
                status,
                headers,
                body,
            } => {
                let mut head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\n", body.len());
                for (n, v) in headers {
                    head.push_str(&format!("{n}: {v}\r\n"));
                }
                head.push_str("\r\n");
                let out = stream.get_mut();
                out.write_all(head.as_bytes())?;
                out.write_all(body.as_bytes())?;
                out.flush()?;
            }
        }
    }
    Ok(())
}

/// `None` on a clean end of the connection before a request line.
fn read_request<S: Read + Write>(stream: &mut BufReader<S>) -> std::io::Result<Option<Recorded>> {
    let mut line = String::new();
    if stream.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return Err(std::io::Error::other("malformed request line"));
    };
    let (method, target) = (method.to_string(), target.to_string());
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        if stream.read_line(&mut h)? == 0 {
            return Err(std::io::Error::other("connection ended inside the head"));
        }
        let h = h.trim_end_matches(['\r', '\n']);
        if h.is_empty() {
            break;
        }
        if let Some((n, v)) = h.split_once(':') {
            headers.push((n.to_string(), v.trim().to_string()));
        }
    }
    let length = headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    stream.read_exact(&mut body)?;
    let chunked = headers.iter().any(|(n, v)| {
        n.eq_ignore_ascii_case("transfer-encoding") && v.eq_ignore_ascii_case("chunked")
    });
    if chunked {
        loop {
            let mut size_line = String::new();
            if stream.read_line(&mut size_line)? == 0 {
                return Err(std::io::Error::other(
                    "connection ended inside a chunked body",
                ));
            }
            let size = size_line.trim().split(';').next().unwrap_or("");
            let n = usize::from_str_radix(size, 16)
                .map_err(|_| std::io::Error::other("malformed chunk size"))?;
            if n == 0 {
                // Trailers (none expected) end at an empty line.
                loop {
                    let mut t = String::new();
                    if stream.read_line(&mut t)? == 0 || t.trim_end_matches(['\r', '\n']).is_empty()
                    {
                        break;
                    }
                }
                break;
            }
            let start = body.len();
            body.resize(start + n, 0);
            stream.read_exact(&mut body[start..])?;
            let mut crlf = [0u8; 2];
            stream.read_exact(&mut crlf)?;
        }
    }
    Ok(Some(Recorded {
        method,
        target,
        headers,
        body,
    }))
}
