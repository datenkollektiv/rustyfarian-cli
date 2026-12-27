//! `fleet next-version` and the fleet client shared with `fleet bundle`.
//!
//! The client speaks https only, with TLS 1.3 and the one root of `FLEET_ROOT_CERT` (see `tls`).
//! It speaks the hawkBit Management API (`/rest/v1/softwaremodules`, `/rest/v1/targets/...`) and,
//! for the bundle commands, the fleet backend's own `/rest/v1/fleet/*` routes, so those commands
//! need the lab fleet backend. It is a client only: nothing here serves anything.

mod http;
pub(crate) mod text;
pub(crate) mod tls;
pub(crate) mod view;

#[cfg(test)]
pub(crate) use http::tls_fake;
pub(crate) use http::{Method, Request};

/// A client for the TLS fake in another module's unit tests, with the shared test credentials.
#[cfg(test)]
pub(crate) fn test_client(fake: &tls_fake::TlsFake) -> Result<Client, String> {
    let root = load_root_cert(Some(fake.root_cert_path().as_os_str()))?;
    let base = parse_mgmt_url(&fake.url())?;
    let creds = Credentials::new("tester".into(), "pw-secret-0123456789".into())?;
    Ok(Client::new(base, &creds, root))
}

use std::ffi::OsStr;
use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use serde_json::Value;
use ureq::http::Uri;

pub const ENV_URL: &str = "FLEET_MGMT_URL";
pub const ENV_USER: &str = "FLEET_MGMT_USER";
pub const ENV_PASSWORD: &str = "FLEET_MGMT_PASSWORD";
pub const ENV_ROOT_CERT: &str = "FLEET_ROOT_CERT";
pub const DEFAULT_URL: &str = "https://127.0.0.1:8081";

/// hawkBit allows up to 500 entries per page; 100 keeps responses small.
pub(crate) const PAGE_LIMIT: usize = 100;
/// A sanity cap on paging: 100 pages of 100 entries.
pub(crate) const MAX_PAGES: usize = 100;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(30);

/// The resolve and the connect stage (proxy tunnel and TLS handshake included) each get at most
/// this much of a request's `total`, and never more than `CONNECT_TIMEOUT`. Their sum stays under
/// `total`, so the overall timeout can only fire once the request head may be on the wire: a
/// timeout while still connecting is always the connect or resolve one, which is "unreachable".
fn stage_timeout(total: Duration) -> Duration {
    CONNECT_TIMEOUT.min(total / 3)
}
/// No answer of the Management API this tool reads is near this size (100 modules are a few
/// tens of KiB); ureq's implicit limit is 10 MiB.
const MAX_BODY: u64 = 1024 * 1024;

// ---- versions -------------------------------------------------------------------------------

/// MAJOR.MINOR.PATCH, decimal, each at most 65535 (the fleet's ingest rule).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u16, u16, u16);

#[derive(Debug, PartialEq, Eq)]
pub enum VersionError {
    Format(String),
    Component(String, String),
}

impl fmt::Display for VersionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VersionError::Format(v) => write!(
                f,
                "version must be MAJOR.MINOR.PATCH (decimal, no sign, no leading zeros), got {v:?}"
            ),
            VersionError::Component(part, v) => {
                write!(f, "version component \"{part}\" in {v:?} is above 65535")
            }
        }
    }
}

impl std::error::Error for VersionError {}

impl Version {
    /// Strict parse. Whole-string match, so an embedded newline cannot pass.
    pub fn parse(s: &str) -> Result<Version, VersionError> {
        let bad = || VersionError::Format(s.to_string());
        let parts: Vec<&str> = s.split('.').collect();
        if parts.len() != 3 {
            return Err(bad());
        }
        let mut nums = [0u16; 3];
        for (slot, part) in nums.iter_mut().zip(&parts) {
            let digits_only = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
            if !digits_only || (part.len() > 1 && part.starts_with('0')) {
                return Err(bad());
            }
            *slot = part
                .parse::<u16>()
                .map_err(|_| VersionError::Component((*part).to_string(), s.to_string()))?;
        }
        Ok(Version(nums[0], nums[1], nums[2]))
    }

    /// Patch + 1; a component at 65535 carries into the next one; `None` past 65535.65535.65535.
    pub fn next(self) -> Option<Version> {
        let Version(a, b, c) = self;
        if c < u16::MAX {
            Some(Version(a, b, c + 1))
        } else if b < u16::MAX {
            Some(Version(a, b + 1, 0))
        } else if a < u16::MAX {
            Some(Version(a + 1, 0, 0))
        } else {
            None
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// The highest known version with patch + 1; nothing known means `0.1.0`.
pub fn propose(known: &[Version]) -> anyhow::Result<Version> {
    match known.iter().max() {
        None => Ok(Version(0, 1, 0)),
        Some(v) => v
            .next()
            .ok_or_else(|| anyhow::anyhow!("no version is above {v}; pick one by hand")),
    }
}

/// A module belongs to `binary` when its name is the binary or `<binary>-v<something>`
/// (the lab names bundles `<binary>-v<version>`).
pub fn module_belongs_to(name: &str, binary: &str) -> bool {
    name == binary
        || name
            .strip_prefix(binary)
            .is_some_and(|rest| rest.starts_with("-v"))
}

// ---- URL and device id ----------------------------------------------------------------------

/// A validated Management API base URL, without a trailing slash and without userinfo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MgmtUrl(String);

impl MgmtUrl {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The host as written in the URL (an IPv6 literal keeps its brackets).
    fn host(&self) -> String {
        self.0
            .parse::<Uri>()
            .ok()
            .and_then(|u| u.host().map(str::to_string))
            .unwrap_or_default()
    }
}

pub(crate) fn host_is_loopback(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let bare = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    bare.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// `https://` only: the fleet backend has no plain mode, not even on loopback. A DNS name
/// `localhost` is refused too, since the server certificate carries IP addresses only.
pub fn parse_mgmt_url(raw: &str) -> Result<MgmtUrl, String> {
    let uri: Uri = raw
        .parse()
        .map_err(|_| format!("management URL {raw:?} is not a valid URL"))?;
    let (scheme, authority) = (uri.scheme_str(), uri.authority());
    let (Some(scheme), Some(authority)) = (scheme, authority) else {
        return Err(format!(
            "management URL {raw:?} must look like https://127.0.0.1:8081 (https://HOST[:PORT])"
        ));
    };
    if authority.as_str().contains('@') {
        return Err("management URL must not contain a user name or password; credentials come from FLEET_MGMT_USER and FLEET_MGMT_PASSWORD, or a prompt".into());
    }
    if uri.query().is_some() {
        return Err(format!("management URL {raw:?} must not carry a query"));
    }
    match scheme {
        "https" => {}
        "http" => {
            return Err(format!(
                "the fleet backend is https only, so {raw:?} is refused; use https://{}{} and set {ENV_ROOT_CERT} to the fleet root certificate",
                authority.host(),
                authority.port().map_or(String::new(), |p| format!(":{p}")),
            ));
        }
        other => {
            return Err(format!(
                "management URL scheme {other:?} is not supported; use https://"
            ));
        }
    }
    if authority
        .host()
        .trim_end_matches('.')
        .eq_ignore_ascii_case("localhost")
    {
        return Err(format!(
            "{raw:?} is refused: the server certificate names IP addresses only, never a host name; use https://127.0.0.1:{} (or https://[::1]:{})",
            authority.port_u16().unwrap_or(8081),
            authority.port_u16().unwrap_or(8081),
        ));
    }
    Ok(MgmtUrl(raw.trim_end_matches('/').to_string()))
}

/// Conservative URL-safe controller ids: ASCII letters, digits and `._-:@`, starting alphanumeric.
pub fn validate_device_id(id: &str) -> Result<(), String> {
    let ok = !id.is_empty()
        && id.len() <= 128
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-:@".contains(c));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "device id {id:?} must be 1-128 ASCII letters, digits or . _ - : @, starting with a letter or digit"
        ))
    }
}

/// The backend's controller ids: `^[a-z0-9][a-z0-9-]{2,19}$`, and never the `svc-` prefix its
/// service credentials use. Narrower than `validate_device_id`, which only keeps a URL safe.
pub(crate) fn valid_controller_id(id: &str) -> bool {
    let mut chars = id.chars();
    (3..=20).contains(&id.len())
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !id.starts_with("svc-")
}

pub(crate) fn encode_path_segment(s: &str) -> String {
    use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
    const KEEP: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_');
    utf8_percent_encode(s, KEEP).to_string()
}

// ---- credentials ----------------------------------------------------------------------------

/// Basic-auth credentials. Debug is hand-written so the password cannot reach a log.
pub struct Credentials {
    user: String,
    password: String,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credentials(<redacted>)")
    }
}

/// The shortest password accepted, in bytes. The Management API is one shared, network-reachable
/// secret, so a short one is refused up front instead of being sent to see whether it works.
pub const MIN_PASSWORD_BYTES: usize = 16;

impl Credentials {
    /// Checks run in this order, all before any connection: empty, control characters, a colon
    /// in the user, password length. The messages never repeat the user or the password.
    fn new(user: String, password: String) -> Result<Credentials, String> {
        if user.is_empty() || password.is_empty() {
            return Err("user and password must not be empty".into());
        }
        if user.chars().any(char::is_control) || password.chars().any(char::is_control) {
            return Err("user and password must not contain control characters".into());
        }
        if user.contains(':') {
            return Err("the user name must not contain ':' (HTTP Basic splits at it)".into());
        }
        if password.len() < MIN_PASSWORD_BYTES {
            return Err(format!(
                "the password is {} bytes; the minimum is {MIN_PASSWORD_BYTES}",
                password.len()
            ));
        }
        Ok(Credentials { user, password })
    }

    fn header(&self) -> String {
        let raw = format!("{}:{}", self.user, self.password);
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(raw)
        )
    }
}

/// Both variables or neither; an empty value counts as unset.
pub fn credentials_from_values(
    user: Option<String>,
    password: Option<String>,
) -> Result<Option<Credentials>, String> {
    let user = user.filter(|v| !v.is_empty());
    let password = password.filter(|v| !v.is_empty());
    match (user, password) {
        (None, None) => Ok(None),
        (Some(u), Some(p)) => Credentials::new(u, p)
            .map(Some)
            .map_err(|e| format!("{ENV_USER}/{ENV_PASSWORD}: {e}")),
        (Some(_), None) => Err(format!(
            "{ENV_USER} is set but {ENV_PASSWORD} is not; set both, or neither to be prompted"
        )),
        (None, Some(_)) => Err(format!(
            "{ENV_PASSWORD} is set but {ENV_USER} is not; set both, or neither to be prompted"
        )),
    }
}

fn env_value(name: &str) -> Result<Option<String>, String> {
    match std::env::var(name) {
        Ok(v) => Ok(Some(v)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(format!("{name} is not valid UTF-8")),
    }
}

/// Ask on the terminal itself (not stdout/stdin), so it works while stdout is captured by `$(...)`.
#[cfg(unix)]
fn prompt_credentials() -> Result<Credentials, FleetError> {
    let no_tty = || {
        FleetError::NoCredentials(format!(
            "no credentials and no terminal to ask on; set {ENV_USER} and {ENV_PASSWORD}"
        ))
    };
    let mut tty = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(|_| no_tty())?;
    write!(tty, "Fleet Mgmt user: ")
        .and_then(|()| tty.flush())
        .map_err(|_| no_tty())?;
    let mut user = String::new();
    BufReader::new(tty.try_clone().map_err(|_| no_tty())?)
        .read_line(&mut user)
        .map_err(|_| no_tty())?;
    let password = rpassword::prompt_password("Fleet Mgmt password: ").map_err(|_| no_tty())?;
    Credentials::new(user.trim().to_string(), password)
        .map_err(|e| FleetError::Request(format!("credentials from the prompt: {e}")))
}

#[cfg(not(unix))]
fn prompt_credentials() -> Result<Credentials, FleetError> {
    Err(FleetError::NoCredentials(format!(
        "no credentials; set {ENV_USER} and {ENV_PASSWORD} (the prompt is unix-only)"
    )))
}

// ---- errors ---------------------------------------------------------------------------------

/// Context for a failed write to stdout. `main` ends quietly only for a broken pipe that carries
/// this marker (the reader left); a broken pipe from anywhere else stays an error.
#[derive(Debug)]
pub(crate) struct StdoutWrite(pub &'static str);

impl fmt::Display for StdoutWrite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

#[derive(Debug)]
pub enum FleetError {
    /// Connection refused, timeout, DNS: nothing answered.
    Unreachable {
        url: String,
        reason: String,
    },
    /// HTTP 401 or 403.
    Rejected {
        url: String,
        status: u16,
    },
    /// The TCP connection was made but the TLS handshake failed: wrong name, unknown root,
    /// expired certificate, or a server that does not speak TLS 1.3. The data is the reason.
    Tls {
        url: String,
        reason: String,
    },
    NoCredentials(String),
    /// A write whose request was sent but whose answer never came (timeout or reset), or came
    /// but was not usable (`answered`): the backend may or may not have acted. `hint` says how to find out and recover. Never
    /// retried, and never raised for a failed connect or handshake (those are `Unreachable`
    /// and `Tls`: nothing was sent).
    Lost {
        what: String,
        reason: String,
        hint: String,
        /// True when the server did answer, but the answer is not usable.
        answered: bool,
    },
    /// The target device is not known to the backend (HTTP 404 on its resource).
    UnknownDevice(String),
    /// Any other status, or an answer that is not what the API documents.
    Request(String),
}

impl FleetError {
    /// The one exit-code map of the fleet commands, applied by `main` to whatever error a
    /// command returns: 0 ok, 1 runtime error or refusal, 2 usage (clap), 3 unreachable (no
    /// connection, or a failed TLS handshake), 4 credentials rejected or missing. `fleet targets
    /// --gopass` adds 2 for a local refusal and 5 for a token gopass did not store, through
    /// `targets::StoreError`, which `main` checks first.
    pub fn exit_code(&self) -> u8 {
        match self {
            FleetError::Unreachable { .. } | FleetError::Tls { .. } => 3,
            FleetError::Rejected { .. } | FleetError::NoCredentials(_) => 4,
            FleetError::UnknownDevice(_) | FleetError::Request(_) | FleetError::Lost { .. } => 1,
        }
    }
}

impl fmt::Display for FleetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FleetError::Unreachable { url, reason } => write!(
                f,
                "fleet backend is not reachable at {url} ({reason})\nhint: is the Management API reachable at {url}? For the lab, open its port-forward first and leave it running, or point {ENV_URL} (or --mgmt-url) at another Management API"
            ),
            FleetError::Tls { url, reason } => write!(
                f,
                "TLS to the fleet backend at {url} failed: {reason}\nhint: {ENV_ROOT_CERT} must name the PEM file of the one root that signed the backend's certificate; the URL must be the IP address that certificate names"
            ),
            FleetError::Rejected { url, status } => write!(
                f,
                "fleet backend at {url} rejected the credentials (HTTP {status}); check {ENV_USER} and {ENV_PASSWORD}, or retype them at the prompt"
            ),
            FleetError::Lost {
                what,
                reason,
                hint,
                answered: false,
            } => write!(
                f,
                "{what}: the request was sent but no answer came ({reason}); {hint}"
            ),
            FleetError::Lost {
                what,
                reason,
                hint,
                answered: true,
            } => write!(
                f,
                "{what}: the server answered, but the answer is not usable ({reason}); the write may have happened; {hint}"
            ),
            FleetError::NoCredentials(m) | FleetError::Request(m) => f.write_str(m),
            FleetError::UnknownDevice(id) => write!(
                f,
                "the fleet backend does not know device {id:?}; check the id (HTTP 404)"
            ),
        }
    }
}

impl std::error::Error for FleetError {}

// ---- client ---------------------------------------------------------------------------------

/// Everything known before the first connection: the validated URL, the one trusted root and
/// any env credentials.
#[derive(Debug)]
pub struct Access {
    url: MgmtUrl,
    root: PrivateRoot,
    env_credentials: Option<Credentials>,
}

/// The one certificate from `FLEET_ROOT_CERT`, already turned into the TLS rules (`tls`).
/// Public material; only the path is ever printed.
#[derive(Clone)]
pub(crate) struct PrivateRoot {
    path: String,
    config: Arc<rustls::ClientConfig>,
}

impl fmt::Debug for PrivateRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrivateRoot")
            .field("path", &self.path)
            .finish()
    }
}

/// Largest root file read; one CA certificate is a kilobyte or two.
const ROOT_CERT_MAX: u64 = 1 << 20;

/// Parses the PEM in `bytes`: exactly one certificate, and a usable one (rustls refuses junk
/// here, before any request, instead of trusting nothing).
fn parse_root_pem(path: &str, bytes: &[u8]) -> Result<PrivateRoot, String> {
    let wrap = |what: String| {
        format!(
            "{ENV_ROOT_CERT}: {path:?} {what}; point it at the fleet backend's root certificate"
        )
    };
    let der = tls::single_certificate(bytes, "the fleet root").map_err(wrap)?;
    let config = tls::client_config(der).map_err(wrap)?;
    Ok(PrivateRoot {
        path: path.to_string(),
        config: Arc::new(config),
    })
}

/// The variable is mandatory: unset is an error, and an empty value is an error too.
fn load_root_cert(value: Option<&OsStr>) -> Result<PrivateRoot, String> {
    let Some(value) = value else {
        return Err(format!(
            "{ENV_ROOT_CERT} is not set; the fleet client trusts exactly one private root and no public CA. Set it to the PEM file with the fleet backend's root certificate"
        ));
    };
    if value.is_empty() {
        return Err(format!(
            "{ENV_ROOT_CERT} is empty; point it at the PEM file with the fleet backend's root certificate"
        ));
    }
    let path = value.to_string_lossy();
    let unreadable =
        |e: std::io::Error| format!("{ENV_ROOT_CERT}: cannot read {path:?} ({e}); check the path");
    let mut bytes = Vec::new();
    std::fs::File::open(value)
        .and_then(|f| f.take(ROOT_CERT_MAX + 1).read_to_end(&mut bytes))
        .map_err(unreadable)?;
    if bytes.len() as u64 > ROOT_CERT_MAX {
        return Err(format!(
            "{ENV_ROOT_CERT}: {path:?} is larger than {ROOT_CERT_MAX} bytes; point it at a PEM file with the one CA certificate"
        ));
    }
    parse_root_pem(&path, &bytes)
}

impl Access {
    /// Flag, else `FLEET_MGMT_URL`, else the loopback default; then the root; then the env
    /// credentials.
    /// Errors here come before any connection and before any prompt.
    pub fn resolve(flag_url: Option<&str>) -> anyhow::Result<Access> {
        let env_url = env_value(ENV_URL).map_err(anyhow::Error::msg)?;
        let raw = flag_url
            .map(str::to_string)
            .or(env_url.filter(|v| !v.is_empty()))
            .unwrap_or_else(|| DEFAULT_URL.to_string());
        let url = parse_mgmt_url(&raw).map_err(anyhow::Error::msg)?;
        let root = load_root_cert(std::env::var_os(ENV_ROOT_CERT).as_deref())
            .map_err(anyhow::Error::msg)?;
        let creds = credentials_from_values(
            env_value(ENV_USER).map_err(anyhow::Error::msg)?,
            env_value(ENV_PASSWORD).map_err(anyhow::Error::msg)?,
        )
        .map_err(anyhow::Error::msg)?;
        Ok(Access {
            url,
            root,
            env_credentials: creds,
        })
    }

    /// Resolves the credentials (the prompt only now, when the env has none) and builds the
    /// client. Once per run: a watch reuses the client and never prompts again.
    pub(crate) fn connect(self) -> Result<Client, FleetError> {
        let creds = match self.env_credentials {
            Some(c) => c,
            None => prompt_credentials()?,
        };
        Ok(Client::new(self.url, &creds, self.root))
    }

    /// The versions the backend knows for `binary`, and the device's when `device` is given.
    /// Prompts for credentials only now, when the env has none. A failure to read the device
    /// does not drop the versions already fetched: it lands in `Known::device_error`.
    pub fn query(self, binary: &str, device: Option<&str>) -> Result<Known, FleetError> {
        let client = self.connect()?;
        let mut known = Known {
            used: client.used_versions(binary)?,
            ..Known::default()
        };
        if let Some(id) = device {
            match client.device_version(id) {
                Ok(v) => known.device = v,
                Err(e) => known.device_error = Some(e),
            }
        }
        Ok(known)
    }
}

/// What the fleet answered.
#[derive(Debug, Default)]
pub struct Known {
    /// Versions of every module of the binary, deleted ones included where the backend lists them.
    pub used: Vec<Version>,
    /// The device's version: the higher of its installed set and its reported `version` attribute.
    pub device: Option<Version>,
    /// Set when the device could not be read; `used` is still valid.
    pub device_error: Option<FleetError>,
}

impl Known {
    pub fn all(&self) -> Vec<Version> {
        self.used.iter().copied().chain(self.device).collect()
    }
    pub fn highest(&self) -> Option<Version> {
        self.all().into_iter().max()
    }
}

/// A device-supplied string for a stderr note: cut short and escaped, so it cannot inject
/// control characters into the terminal.
fn shown(s: &str) -> String {
    format!("{:?}", s.chars().take(40).collect::<String>())
}

/// Only a failure to establish the connection earns the port-forward hint; a reset or a
/// truncated answer after connecting is a failed request, not an unreachable backend.
fn is_connect_failure(e: &ureq::Error) -> bool {
    use std::io::ErrorKind as K;
    match e {
        // A proxy that refuses the CONNECT tunnel: nothing reached the server.
        ureq::Error::HostNotFound
        | ureq::Error::ConnectionFailed
        | ureq::Error::ConnectProxyFailed(_) => true,
        ureq::Error::Timeout(t) => matches!(t, ureq::Timeout::Connect | ureq::Timeout::Resolve),
        ureq::Error::Io(io) => matches!(
            io.kind(),
            K::ConnectionRefused
                | K::HostUnreachable
                | K::NetworkUnreachable
                | K::AddrNotAvailable
                | K::TimedOut
        ),
        _ => false,
    }
}

pub(crate) struct Client {
    agent: ureq::Agent,
    base: MgmtUrl,
    auth: String,
    root: PrivateRoot,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client").field("base", &self.base).finish()
    }
}

fn build_agent(base: &MgmtUrl, root: &PrivateRoot) -> ureq::Agent {
    use ureq::unversioned::resolver::DefaultResolver;
    use ureq::unversioned::transport::{ConnectProxyConnector, Connector as _, TcpConnector};
    // ureq reads HTTP_PROXY/HTTPS_PROXY/ALL_PROXY by default. A loopback target gets no proxy
    // at all, so Mgmt traffic to a local port-forward never leaves the machine through one.
    // Any other host may use one from the environment: it only tunnels (CONNECT), and TLS
    // protects the header end to end.
    let proxy = if host_is_loopback(&base.host()) {
        None
    } else {
        ureq::Proxy::try_from_env()
    };
    let proxy_hop = proxy.as_ref().map(|p| (p.host().to_string(), p.port()));
    let config = ureq::Agent::config_builder()
        .timeout_resolve(Some(stage_timeout(TOTAL_TIMEOUT)))
        .timeout_connect(Some(stage_timeout(TOTAL_TIMEOUT)))
        .timeout_global(Some(TOTAL_TIMEOUT))
        .proxy(proxy)
        // Statuses are handled here, with a message per class.
        .http_status_as_error(false)
        // Never follow a redirect: it could carry the credential to another host.
        .max_redirects(0)
        .max_redirects_will_error(false)
        .user_agent(concat!("rustyfarian-cli/", env!("CARGO_PKG_VERSION")))
        .build();
    // ureq has no TLS feature here: TCP (through a CONNECT proxy if any), then our rustls.
    let connector =
        ().chain(ConnectProxyConnector::default())
            .chain(TcpConnector::default())
            .chain(tls::FleetTlsConnector::new(
                Some(root.config.clone()),
                proxy_hop,
                tls::Policy {
                    allow_plain: false,
                    root_var: ENV_ROOT_CERT,
                },
            ));
    ureq::Agent::with_parts(config, connector, DefaultResolver::default())
}

/// A failed request in the client's terms: a handshake failure and a connection that could not
/// be made are "unreachable" (exit 3); anything after the connection is a failed request.
fn request_error(base: &MgmtUrl, what: &str, e: &ureq::Error) -> FleetError {
    if let Some(reason) = tls::handshake_failure(e) {
        FleetError::Tls {
            url: base.as_str().to_string(),
            reason: reason.to_string(),
        }
    } else if is_connect_failure(e) {
        FleetError::Unreachable {
            url: base.as_str().to_string(),
            reason: e.to_string(),
        }
    } else {
        FleetError::Request(format!("{what} failed: {e}"))
    }
}

/// One page of a hawkBit paged list, as `Client::paged` needs it.
#[derive(Debug)]
pub(crate) struct Page<T> {
    /// Entries on this page, for the next offset.
    pub count: usize,
    pub total: Option<u64>,
    /// The first entry as received, to notice a server that ignores `offset`.
    pub first: Option<Value>,
    pub items: Vec<T>,
}

/// What a page's HTTP status means to `Client::paged_with`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PageStatus {
    /// Go on: `check_status` decides, as for any page.
    Check,
    /// The list is empty (a 204). Honoured on the first page only.
    Empty,
}

impl Client {
    fn new(base: MgmtUrl, creds: &Credentials, root: PrivateRoot) -> Client {
        Client {
            agent: build_agent(&base, &root),
            base,
            auth: creds.header(),
            root,
        }
    }

    /// A fresh connection pool: a watch calls this before each refresh, because a pooled
    /// connection can die while the command sleeps.
    pub(crate) fn reconnect(&mut self) {
        self.agent = build_agent(&self.base, &self.root);
    }

    /// GET `path`; the body is read (at most `MAX_BODY`) only for a 200.
    pub(crate) fn get(&self, path: &str) -> Result<(u16, String), FleetError> {
        self.get_dated(path).map(|(status, body, _)| (status, body))
    }

    /// As `get`, plus the `Date` response header when the server sent a readable one.
    pub(crate) fn get_dated(
        &self,
        path: &str,
    ) -> Result<(u16, String, Option<String>), FleetError> {
        let url = format!("{}{path}", self.base.as_str());
        let mut resp = self
            .agent
            .get(&url)
            .header("Authorization", &self.auth)
            .header("Accept", "application/json")
            .call()
            .map_err(|e| request_error(&self.base, &format!("GET {path}"), &e))?;
        let status = resp.status().as_u16();
        let date = resp
            .headers()
            .get("date")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = if status == 200 {
            resp.body_mut()
                .with_config()
                .limit(MAX_BODY)
                .read_to_string()
                .map_err(|e| {
                    FleetError::Request(format!("GET {path}: reading the answer failed: {e}"))
                })?
        } else {
            String::new()
        };
        Ok((status, body, date))
    }

    /// The base URL, for error texts.
    pub(crate) fn base_url(&self) -> &str {
        self.base.as_str()
    }

    /// `Ok` for 200; any other status goes through the one classifier.
    pub(crate) fn check_status(&self, path: &str, status: u16) -> Result<(), FleetError> {
        if status == 200 {
            return Ok(());
        }
        Err(http::classify_status(
            &self.base,
            Method::Get,
            path,
            status,
            200,
            None,
        ))
    }

    /// Every entry of a hawkBit paged list. `noun` is the entry's singular and plural for error
    /// texts. Four guards end or refuse the loop: an empty page ends it; the same first entry
    /// twice (the server ignores `offset`) and a `total` below the entries seen are errors;
    /// `MAX_PAGES` caps it.
    pub(crate) fn paged<T>(
        &self,
        resource: &str,
        noun: (&str, &str),
        parse: impl FnMut(&str) -> Result<Page<T>, String>,
    ) -> Result<Vec<T>, FleetError> {
        self.paged_dated(resource, noun, parse).map(|(v, _)| v)
    }

    /// As `paged`, plus the `Date` header of the first page's answer.
    pub(crate) fn paged_dated<T>(
        &self,
        resource: &str,
        noun: (&str, &str),
        parse: impl FnMut(&str) -> Result<Page<T>, String>,
    ) -> Result<(Vec<T>, Option<String>), FleetError> {
        self.paged_with(resource, noun, MAX_PAGES, |_| Ok(PageStatus::Check), parse)
    }

    /// The paging loop of `paged_dated` with the page cap as a parameter and a status hook.
    /// `on_status` sees each page's HTTP status before `check_status` does, so a caller can map
    /// a status to its own error (404) or end the list as empty (204, `PageStatus::Empty`).
    pub(crate) fn paged_with<T>(
        &self,
        resource: &str,
        noun: (&str, &str),
        max_pages: usize,
        mut on_status: impl FnMut(u16) -> Result<PageStatus, FleetError>,
        mut parse: impl FnMut(&str) -> Result<Page<T>, String>,
    ) -> Result<(Vec<T>, Option<String>), FleetError> {
        let (singular, plural) = noun;
        let mut items = Vec::new();
        let mut date = None;
        let mut offset = 0usize;
        let mut previous_first: Option<Value> = None;
        for page_no in 0..max_pages {
            let path = format!("{resource}?offset={offset}&limit={PAGE_LIMIT}");
            let (status, body, page_date) = self.get_dated(&path)?;
            if page_no == 0 {
                date = page_date;
            }
            // Only the first page can say "empty": later, entries are still owed, and ending
            // here would pass a cut list off as complete, so `check_status` refuses it.
            if on_status(status)? == PageStatus::Empty && page_no == 0 {
                return Ok((items, date));
            }
            self.check_status(&path, status)?;
            let page = parse(&body).map_err(|e| FleetError::Request(format!("GET {path}: {e}")))?;
            // An empty page is the one sure end.
            if page.count == 0 {
                return Ok((items, date));
            }
            if page.first.is_some() && page.first == previous_first {
                return Err(FleetError::Request(format!(
                    "GET {path}: the server answered with the same first {singular} as the page before; it ignores \"offset\", so the list cannot be read completely"
                )));
            }
            previous_first = page.first;
            items.extend(page.items);
            offset += page.count;
            if let Some(total) = page.total {
                let seen = offset as u64;
                if seen > total {
                    return Err(FleetError::Request(format!(
                        "GET {path}: malformed answer, \"total\" is {total} but {seen} {plural} have been listed"
                    )));
                }
                if seen == total {
                    return Ok((items, date));
                }
            }
        }
        Err(FleetError::Request(format!(
            "GET {resource}: no end of the list after {max_pages} pages ({offset} {plural} read, up to {PAGE_LIMIT} per page); refusing to page further"
        )))
    }

    fn used_versions(&self, binary: &str) -> Result<Vec<Version>, FleetError> {
        self.paged("/rest/v1/softwaremodules", ("module", "modules"), |body| {
            parse_module_page(body, binary).map(|p| Page {
                count: p.count,
                total: p.total,
                first: p.first,
                items: p.versions,
            })
        })
    }

    /// The device's version for the proposal: the higher of its installed set and the version it
    /// reports. Either source being absent or unusable is a note on stderr, not an error.
    fn device_version(&self, id: &str) -> Result<Option<Version>, FleetError> {
        let installed = self.installed_version(id)?;
        let reported = self.reported_version(id)?;
        Ok(installed.max(reported))
    }

    fn installed_version(&self, id: &str) -> Result<Option<Version>, FleetError> {
        let path = format!("/rest/v1/targets/{}/installedDS", encode_path_segment(id));
        let (status, body) = self.get(&path)?;
        match status {
            // hawkBit answers 204 when no distribution set is installed.
            204 => Ok(None),
            404 => Err(FleetError::UnknownDevice(id.to_string())),
            _ => {
                self.check_status(&path, status)?;
                let json: Value = serde_json::from_str(&body).map_err(|_| {
                    FleetError::Request(format!("GET {path}: the answer is not valid JSON"))
                })?;
                let version = json["version"].as_str().ok_or_else(|| {
                    FleetError::Request(format!("GET {path}: the answer has no \"version\""))
                })?;
                // A version that is not MAJOR.MINOR.PATCH cannot raise the proposal.
                let parsed = Version::parse(version).ok();
                if parsed.is_none() {
                    eprintln!(
                        "note: the installed set of device {id} has version {}, which is not MAJOR.MINOR.PATCH; ignored",
                        shown(version)
                    );
                }
                Ok(parsed)
            }
        }
    }

    /// The `version` attribute the device itself reports (`GET /targets/<id>/attributes`).
    fn reported_version(&self, id: &str) -> Result<Option<Version>, FleetError> {
        let path = format!("/rest/v1/targets/{}/attributes", encode_path_segment(id));
        let (status, body) = self.get(&path)?;
        // fleetd-ddi answers `{}` for a device without attributes; 204 and 404 are tolerated
        // for other backends. The device is known by now (installedDS answered), so none of
        // these is an error.
        if status == 204 || status == 404 {
            eprintln!(
                "note: no attributes for device {id} (HTTP {status}); the proposal uses its installed set only"
            );
            return Ok(None);
        }
        self.check_status(&path, status)?;
        let json: Value = serde_json::from_str(&body).map_err(|_| {
            FleetError::Request(format!("GET {path}: the answer is not valid JSON"))
        })?;
        match json.get("version") {
            None => {
                eprintln!(
                    "note: device {id} reports no \"version\" attribute; the proposal uses its installed set only"
                );
                Ok(None)
            }
            Some(value) => {
                let parsed = value.as_str().and_then(|v| Version::parse(v).ok());
                if parsed.is_none() {
                    let text = value
                        .as_str()
                        .map_or_else(|| value.to_string(), str::to_string);
                    eprintln!(
                        "note: device {id} reports version {}, which is not MAJOR.MINOR.PATCH; its reported version is ignored",
                        shown(&text)
                    );
                }
                Ok(parsed)
            }
        }
    }
}

struct ModulePage {
    /// Entries on this page, for the next offset.
    count: usize,
    total: Option<u64>,
    /// The first entry as received, to notice a server that ignores `offset`.
    first: Option<Value>,
    versions: Vec<Version>,
}

/// One hawkBit paged list (`content`, `total`, `size`), filtered client-side for `binary`.
fn parse_module_page(body: &str, binary: &str) -> Result<ModulePage, String> {
    let json: Value = serde_json::from_str(body).map_err(|_| "the answer is not valid JSON")?;
    let content = json["content"]
        .as_array()
        .ok_or("the answer has no \"content\" list")?;
    let versions = content
        .iter()
        .filter(|m| {
            m["name"]
                .as_str()
                .is_some_and(|n| module_belongs_to(n, binary))
        })
        .filter_map(|m| m["version"].as_str())
        .filter_map(|v| Version::parse(v).ok())
        .collect();
    Ok(ModulePage {
        count: content.len(),
        total: json["total"].as_u64(),
        first: content.first().cloned(),
        versions,
    })
}

// ---- command --------------------------------------------------------------------------------

pub struct NextVersionArgs {
    pub binary: String,
    pub device: Option<String>,
    pub mgmt_url: Option<String>,
}

/// Prints only the proposed version on stdout; any failure is a message on stderr and a non-zero exit
/// (the class is `FleetError::exit_code`, applied by `main`).
pub fn next_version(args: NextVersionArgs) -> anyhow::Result<ExitCode> {
    use anyhow::Context as _;
    if let Some(id) = &args.device {
        validate_device_id(id).map_err(anyhow::Error::msg)?;
    }
    let access = Access::resolve(args.mgmt_url.as_deref())?;
    // A `FleetError` goes to `main`, which prints it and maps it to its exit code.
    let mut known = access.query(&args.binary, args.device.as_deref())?;
    if let Some(e) = known.device_error.take() {
        return Err(e.into());
    }
    let proposal = propose(&known.all())?;
    writeln!(std::io::stdout().lock(), "{proposal}")
        .context(StdoutWrite("failed to write the version to stdout"))?;
    Ok(ExitCode::SUCCESS)
}

/// One line from `input` after a prompt on stderr; end of input is an error, not an empty answer.
pub fn prompt_version(
    proposal: Option<Version>,
    input: &mut impl BufRead,
) -> anyhow::Result<String> {
    use anyhow::Context as _;
    let mut err = std::io::stderr().lock();
    match proposal {
        Some(p) => write!(err, "version [{p}]: "),
        None => write!(err, "version: "),
    }
    .and_then(|()| err.flush())
    .context("cannot write the prompt to stderr")?;
    drop(err);
    let mut line = String::new();
    let n = input
        .read_line(&mut line)
        .context("cannot read the version from stdin")?;
    anyhow::ensure!(
        n > 0,
        "no version given and stdin has no input; pass VERSION as an argument"
    );
    let typed = line.trim();
    if typed.is_empty() {
        return match proposal {
            Some(p) => Ok(p.to_string()),
            None => anyhow::bail!("no version given; pass VERSION as an argument"),
        };
    }
    Ok(typed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controller_ids_follow_the_backends_grammar_and_never_svc() {
        for ok in ["dev", "dev-a1", "a1b", &"a".repeat(20), "0-0"] {
            assert!(valid_controller_id(ok), "{ok}");
        }
        for bad in [
            "",
            "ab",
            "Dev-a1",
            "-abc",
            "a_b",
            "a.b",
            "svc-ingest",
            "svc-x",
            &"a".repeat(21),
            "a b",
            "\u{e9}ab",
        ] {
            assert!(!valid_controller_id(bad), "{bad:?}");
        }
    }

    // ---- FLEET_ROOT_CERT ----

    /// A real, self-signed CA certificate (public material made on the spot).
    fn real_cert_pem() -> String {
        let mut params = rcgen::CertificateParams::default();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let key = rcgen::KeyPair::generate().expect("key");
        params.self_signed(&key).expect("cert").pem()
    }

    /// Well-shaped bytes that are no certificate.
    fn junk_cert_pem(n: u8) -> String {
        let der = base64::engine::general_purpose::STANDARD.encode([0x30, 0x03, 0x02, 0x01, n]);
        format!("-----BEGIN CERTIFICATE-----\n{der}\n-----END CERTIFICATE-----\n")
    }

    fn root_tmp(name: &str) -> std::path::PathBuf {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tmp");
        std::fs::create_dir_all(&dir).expect("tmp dir");
        dir.join(name)
    }

    #[test]
    fn root_cert_single_pem_loads_and_keeps_its_path() {
        let root = parse_root_pem("/r.crt", real_cert_pem().as_bytes()).expect("loads");
        assert_eq!(root.path, "/r.crt");
    }

    #[test]
    fn root_cert_config_pins_the_tls_rules() {
        let root = parse_root_pem("/r.crt", real_cert_pem().as_bytes()).expect("loads");
        let c = &root.config;
        assert_eq!(c.alpn_protocols, vec![b"http/1.1".to_vec()]);
        assert!(!c.enable_early_data);
        // Protocol version and resumption are not readable from a config; the wire tests in
        // tests/fleet_tls.rs prove them against a live server.
    }

    #[test]
    fn root_cert_two_certs_are_refused_with_the_count() {
        let pem = format!("{}{}", real_cert_pem(), real_cert_pem());
        let e = parse_root_pem("/r.crt", pem.as_bytes()).expect_err("two");
        assert!(e.contains("FLEET_ROOT_CERT") && e.contains("/r.crt"), "{e}");
        assert!(
            e.contains("2 certificates") && e.contains("exactly one"),
            "{e}"
        );
    }

    #[test]
    fn root_cert_ignores_private_key_and_other_sections() {
        let key = "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n";
        let other = "-----BEGIN SOMETHING ELSE-----\nAAAA\n-----END SOMETHING ELSE-----\n";
        let pem = format!("{key}{other}{}", real_cert_pem());
        assert!(parse_root_pem("/r.crt", pem.as_bytes()).is_ok());
    }

    #[test]
    fn root_cert_empty_file_errors_naming_var_and_path() {
        let path = root_tmp("root-cert-empty.crt");
        std::fs::write(&path, "").expect("write");
        let e = load_root_cert(Some(path.as_os_str())).expect_err("empty file");
        assert!(e.contains("FLEET_ROOT_CERT"), "{e}");
        assert!(e.contains("root-cert-empty.crt"), "{e}");
        assert!(e.contains("no PEM certificate"), "{e}");
    }

    #[test]
    fn root_cert_good_file_loads_from_disk() {
        let path = root_tmp("root-cert-good.crt");
        std::fs::write(&path, real_cert_pem()).expect("write");
        assert!(load_root_cert(Some(path.as_os_str())).is_ok());
    }

    #[test]
    fn root_cert_without_certificate_errors() {
        let key = "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n";
        let e = parse_root_pem("/r.crt", key.as_bytes()).expect_err("no cert");
        assert!(e.contains("FLEET_ROOT_CERT") && e.contains("/r.crt"), "{e}");
        let e = parse_root_pem("/r.crt", b"just some text\n").expect_err("no cert");
        assert!(e.contains("no PEM certificate"), "{e}");
    }

    #[test]
    fn root_cert_garbage_der_errors_before_any_request() {
        let e = parse_root_pem("/r.crt", junk_cert_pem(1).as_bytes()).expect_err("junk der");
        assert!(
            e.contains("FLEET_ROOT_CERT") && e.contains("not a usable certificate"),
            "{e}"
        );
    }

    #[test]
    fn root_cert_trailing_text_after_end_marker_is_ignored() {
        let pem = format!("{}trailing words\n", real_cert_pem());
        assert!(parse_root_pem("/r.crt", pem.as_bytes()).is_ok());
    }

    #[test]
    fn root_cert_oversized_file_errors() {
        let path = root_tmp("root-cert-huge.crt");
        std::fs::write(&path, vec![b'#'; (ROOT_CERT_MAX as usize) + 10]).expect("write");
        let e = load_root_cert(Some(path.as_os_str())).expect_err("too big");
        assert!(
            e.contains("larger than") && e.contains("root-cert-huge.crt"),
            "{e}"
        );
    }

    #[test]
    fn root_cert_malformed_pem_errors() {
        let bad = "-----BEGIN CERTIFICATE-----\n!!!not base64!!!\n-----END CERTIFICATE-----\n";
        let e = parse_root_pem("/r.crt", bad.as_bytes()).expect_err("malformed");
        assert!(e.contains("FLEET_ROOT_CERT") && e.contains("/r.crt"), "{e}");
    }

    #[test]
    fn root_cert_unreadable_path_errors() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let e = load_root_cert(Some(dir.as_os_str())).expect_err("a directory");
        assert!(
            e.contains("cannot read") && e.contains("FLEET_ROOT_CERT"),
            "{e}"
        );
        let missing = root_tmp("root-cert-does-not-exist.crt");
        let e = load_root_cert(Some(missing.as_os_str())).expect_err("missing");
        assert!(e.contains("root-cert-does-not-exist.crt"), "{e}");
    }

    #[test]
    fn root_cert_empty_value_errors() {
        let e = load_root_cert(Some(OsStr::new(""))).expect_err("empty value");
        assert!(e.contains("FLEET_ROOT_CERT is empty"), "{e}");
    }

    #[test]
    fn root_cert_unset_is_an_error_naming_the_variable() {
        let e = load_root_cert(None).expect_err("mandatory");
        assert!(
            e.contains("FLEET_ROOT_CERT is not set") && e.contains("no public CA"),
            "{e}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn root_cert_non_utf8_path_is_reported_lossily() {
        use std::os::unix::ffi::OsStrExt;
        let e = load_root_cert(Some(OsStr::from_bytes(b"/no/such/\xff.crt"))).expect_err("missing");
        assert!(
            e.contains("FLEET_ROOT_CERT") && e.contains("/no/such/"),
            "{e}"
        );
    }

    fn v(s: &str) -> Version {
        Version::parse(s).expect("valid version")
    }

    #[test]
    fn version_parse_accepts_and_rejects() {
        assert_eq!(v("0.1.1"), Version(0, 1, 1));
        assert_eq!(v("65535.65535.65535"), Version(65535, 65535, 65535));
        for bad in [
            "", "1", "1.2", "1.2.3.4", "01.2.3", "1.02.3", "1.2.03", "+1.2.3", "-1.2.3", "1.2.x",
            "1..3", "1.2.3\n", "1.2.3\n4", " 1.2.3", "1.2.3 ",
        ] {
            assert!(
                matches!(Version::parse(bad), Err(VersionError::Format(_))),
                "{bad:?}"
            );
        }
        assert!(matches!(
            Version::parse("65536.0.0"),
            Err(VersionError::Component(..))
        ));
        assert!(matches!(
            Version::parse("1.2.999999999999"),
            Err(VersionError::Component(..))
        ));
    }

    #[test]
    fn version_orders_numerically() {
        assert!(v("0.10.0") > v("0.9.9"));
        assert!(v("1.0.0") > v("0.65535.65535"));
    }

    #[test]
    fn proposal_is_highest_plus_one_patch() {
        assert_eq!(propose(&[]).expect("ok"), v("0.1.0"));
        assert_eq!(
            propose(&[v("0.1.1"), v("0.2.9"), v("0.2.3")]).expect("ok"),
            v("0.2.10")
        );
    }

    #[test]
    fn proposal_carries() {
        assert_eq!(propose(&[v("0.0.65535")]).expect("ok"), v("0.1.0"));
        assert_eq!(propose(&[v("0.65535.65535")]).expect("ok"), v("1.0.0"));
        assert!(propose(&[v("65535.65535.65535")]).is_err());
    }

    #[test]
    fn mixed_junk_is_ignored_by_the_page_parser() {
        let body = r#"{"total":6,"size":6,"content":[
            {"name":"idf_c3_x-v0.1.4","version":"0.1.4"},
            {"name":"idf_c3_x-v0.2.0","version":"not-a-version"},
            {"name":"idf_c3_x","version":"0.1.9"},
            {"name":"idf_c3_xy-v9.9.9","version":"9.9.9"},
            {"name":"other-v1.0.0","version":"1.0.0"},
            {"name":"idf_c3_x-v1.0.0","version":"01.0.0"}]}"#;
        let page = parse_module_page(body, "idf_c3_x").expect("page");
        assert_eq!(page.versions, vec![v("0.1.4"), v("0.1.9")]);
        assert_eq!((page.count, page.total), (6, Some(6)));
    }

    #[test]
    fn page_parser_rejects_malformed_answers() {
        assert!(parse_module_page("nope", "x").is_err());
        assert!(parse_module_page(r#"{"total":1}"#, "x").is_err());
    }

    #[test]
    fn module_name_matching() {
        assert!(module_belongs_to("idf_c3_x", "idf_c3_x"));
        assert!(module_belongs_to("idf_c3_x-v0.1.0", "idf_c3_x"));
        assert!(!module_belongs_to("idf_c3_xy-v0.1.0", "idf_c3_x"));
        assert!(!module_belongs_to("idf_c3_x-w0.1.0", "idf_c3_x"));
        assert!(!module_belongs_to("my-idf_c3_x-v0.1.0", "idf_c3_x"));
    }

    #[test]
    fn url_rule_is_https_only_to_an_address() {
        for ok in [
            "https://127.0.0.1:8081",
            "https://127.1.2.3",
            "https://[::1]:8081",
            "https://hawkbit.example.com",
            "https://10.0.0.5:8443/base",
        ] {
            assert!(parse_mgmt_url(ok).is_ok(), "{ok}");
        }
        assert_eq!(
            parse_mgmt_url("https://127.0.0.1:8081//")
                .expect("ok")
                .as_str(),
            "https://127.0.0.1:8081"
        );
        for bad in [
            "http://127.0.0.1:8081",
            "http://localhost:8081/",
            "http://[::1]:8081",
            "http://192.168.1.5:8081",
            "http://example.com",
            "https://localhost:8081",
            "https://LOCALHOST",
            "https://localhost.:8081",
            "https://user:pw@example.com",
            "http://user@127.0.0.1",
            "ftp://127.0.0.1",
            "127.0.0.1:8081",
            "",
            "https://example.com/?q=1",
        ] {
            assert!(parse_mgmt_url(bad).is_err(), "{bad}");
        }
        // Not a loopback special case: "localhost.example.com" is just a host name.
        assert!(parse_mgmt_url("https://localhost.example.com").is_ok());
    }

    #[test]
    fn url_refusals_say_what_to_use_instead() {
        let e = parse_mgmt_url("http://127.0.0.1:8081").expect_err("plain http");
        assert!(
            e.contains("https only")
                && e.contains("https://127.0.0.1:8081")
                && e.contains("FLEET_ROOT_CERT"),
            "{e}"
        );
        let e = parse_mgmt_url("https://localhost:9000").expect_err("localhost");
        assert!(
            e.contains("IP addresses") && e.contains("https://127.0.0.1:9000"),
            "{e}"
        );
    }

    #[test]
    fn the_default_url_is_https_on_the_loopback_address() {
        assert_eq!(DEFAULT_URL, "https://127.0.0.1:8081");
        assert!(parse_mgmt_url(DEFAULT_URL).is_ok());
    }

    #[test]
    fn loopback_hosts_are_recognised_for_the_proxy_rule() {
        for h in ["127.0.0.1", "[::1]", "localhost", "[::ffff:127.0.0.1]"] {
            assert!(host_is_loopback(h), "{h}");
        }
        for h in ["10.0.0.5", "example.com", "[2001:db8::1]"] {
            assert!(!host_is_loopback(h), "{h}");
        }
        assert_eq!(
            parse_mgmt_url("https://[::1]:8081").expect("ok").host(),
            "[::1]"
        );
    }

    #[test]
    fn url_errors_never_echo_userinfo() {
        let e = parse_mgmt_url("https://user:s3cret@example.com").expect_err("refused");
        assert!(!e.contains("s3cret"));
    }

    #[test]
    fn device_id_validation_and_encoding() {
        for ok in ["watchtower-b3f2", "a", "Dev_1.2", "urn:x@y"] {
            assert!(validate_device_id(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "-x",
            "a/b",
            "a b",
            "a?b",
            "a%2fb",
            "ä",
            &"a".repeat(129),
        ] {
            assert!(validate_device_id(bad).is_err(), "{bad}");
        }
        assert_eq!(encode_path_segment("urn:x@y.z-1_2"), "urn%3Ax%40y.z-1_2");
    }

    #[test]
    fn credentials_both_or_neither() {
        let some = |s: &str| Some(s.to_string());
        assert!(credentials_from_values(None, None).expect("ok").is_none());
        assert!(
            credentials_from_values(some(""), some(""))
                .expect("ok")
                .is_none()
        );
        assert!(
            credentials_from_values(some("u"), some(LONG_PW))
                .expect("ok")
                .is_some()
        );
        assert!(credentials_from_values(some("u"), None).is_err());
        assert!(credentials_from_values(None, some("p")).is_err());
        assert!(credentials_from_values(some("a:b"), some(LONG_PW)).is_err());
        assert!(credentials_from_values(some("u"), some("0123456789abcde\nq")).is_err());
    }

    const LONG_PW: &str = "0123456789abcdef";

    #[test]
    fn password_floor_is_16_bytes_and_checks_run_in_order() {
        let new = |u: &str, p: &str| Credentials::new(u.to_string(), p.to_string());
        assert!(new("u", &LONG_PW[..15]).is_err());
        assert!(new("u", LONG_PW).is_ok());
        // Bytes, not characters: 8 two-byte characters are 16 bytes.
        assert!(new("u", &"\u{e9}".repeat(8)).is_ok());
        assert!(new("u", &"\u{e9}".repeat(7)).is_err());
        // Order: empty, control characters, colon in the user, length.
        assert!(new("", "x").expect_err("empty").contains("empty"));
        assert!(new("a:b", "x\n").expect_err("control").contains("control"));
        assert!(new("a:b", "short").expect_err("colon").contains("':'"));
        let short = new("u", "short").expect_err("length");
        assert!(short.contains("5 bytes") && short.contains("16"), "{short}");
        assert!(!short.contains("short\""), "{short}");
        // The same floor applies to the environment path.
        assert!(credentials_from_values(Some("u".into()), Some("short".into())).is_err());
    }

    #[test]
    fn credentials_never_show_in_debug_or_errors() {
        let c = credentials_from_values(Some("alice".into()), Some("hunter2-secret-0123".into()))
            .expect("ok")
            .expect("some");
        let debug = format!("{c:?}");
        assert!(!debug.contains("hunter2") && !debug.contains("alice"));
        let e = credentials_from_values(Some("alice:x".into()), Some("hunter2-secret-0123".into()))
            .expect_err("colon");
        assert!(!e.contains("hunter2") && !e.contains("alice"));
        assert_eq!(c.header(), "Basic YWxpY2U6aHVudGVyMi1zZWNyZXQtMDEyMw==");
    }

    #[test]
    fn prompt_accepts_proposal_on_empty_line_and_rejects_eof() {
        let mut empty_line = std::io::Cursor::new(b"\n".to_vec());
        assert_eq!(
            prompt_version(Some(v("0.2.0")), &mut empty_line).expect("ok"),
            "0.2.0"
        );
        let mut typed = std::io::Cursor::new(b" 1.0.0 \n".to_vec());
        assert_eq!(prompt_version(None, &mut typed).expect("ok"), "1.0.0");
        let mut eof = std::io::Cursor::new(Vec::new());
        assert!(prompt_version(Some(v("0.2.0")), &mut eof).is_err());
        let mut blank_no_proposal = std::io::Cursor::new(b"\n".to_vec());
        assert!(prompt_version(None, &mut blank_no_proposal).is_err());
    }

    #[test]
    fn prompt_tolerates_crlf_and_blank_lines() {
        let mut crlf_empty = std::io::Cursor::new(b"\r\n".to_vec());
        assert_eq!(
            prompt_version(Some(v("0.2.0")), &mut crlf_empty).expect("ok"),
            "0.2.0"
        );
        let mut crlf_typed = std::io::Cursor::new(b"1.0.0\r\n".to_vec());
        assert_eq!(prompt_version(None, &mut crlf_typed).expect("ok"), "1.0.0");
        let mut spaces = std::io::Cursor::new(b"  \t \n".to_vec());
        assert_eq!(
            prompt_version(Some(v("0.2.0")), &mut spaces).expect("ok"),
            "0.2.0"
        );
        let mut spaces_no_proposal = std::io::Cursor::new(b"   \r\n".to_vec());
        assert!(prompt_version(None, &mut spaces_no_proposal).is_err());
    }

    #[test]
    fn device_text_is_cut_and_escaped() {
        assert_eq!(shown("a\u{1b}[31mb"), "\"a\\u{1b}[31mb\"");
        assert!(shown(&"x".repeat(500)).len() < 50);
    }

    #[test]
    fn only_connection_establishment_failures_are_unreachable() {
        use std::io::{Error, ErrorKind};
        let io = |k| ureq::Error::Io(Error::from(k));
        assert!(is_connect_failure(&io(ErrorKind::ConnectionRefused)));
        assert!(is_connect_failure(&ureq::Error::HostNotFound));
        assert!(is_connect_failure(&ureq::Error::Timeout(
            ureq::Timeout::Connect
        )));
        assert!(!is_connect_failure(&io(ErrorKind::UnexpectedEof)));
        assert!(!is_connect_failure(&io(ErrorKind::ConnectionReset)));
        assert!(!is_connect_failure(&ureq::Error::Timeout(
            ureq::Timeout::RecvBody
        )));
    }

    #[test]
    fn exit_codes_differ_per_class() {
        let un = FleetError::Unreachable {
            url: "u".into(),
            reason: "r".into(),
        };
        let rej = FleetError::Rejected {
            url: "u".into(),
            status: 401,
        };
        assert_eq!(
            (
                un.exit_code(),
                rej.exit_code(),
                FleetError::Request("x".into()).exit_code()
            ),
            (3, 4, 1)
        );
        let tls = FleetError::Tls {
            url: "u".into(),
            reason: "r".into(),
        };
        assert_eq!(tls.exit_code(), 3);
        assert_eq!(FleetError::NoCredentials("x".into()).exit_code(), 4);
        assert_eq!(FleetError::UnknownDevice("x".into()).exit_code(), 1);
    }
}
