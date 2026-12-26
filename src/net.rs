//! One kept-alive TLS 1.3 connection to the server.
//!
//! Everything here has a deadline. The only call that cannot be cut short is the
//! name lookup, which is why this code runs on a thread of its own.

use crate::http::{self, Body, Head};
use crate::sys::{self, Clock, For};
use crate::text;
use crate::token;
use crate::trust::{self, Trust};
use rustls::crypto::ring;
use rustls::pki_types::ServerName;
use rustls::{AlertDescription, CertificateError, ClientConfig, ClientConnection, Error as TlsError, Stream};
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Where reports go when nobody says otherwise.
pub const DEFAULT_URL: &str = "https://ingest.watchfor.io";
const PATH: &str = "/v1/sandbox";
/// Addresses of the server that are tried, one after the other.
const MOST_ADDRESSES: usize = 6;
/// Longest wait for one of them.
const ONE_ADDRESS: Duration = Duration::from_secs(4);

/// A host and a port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    /// Name or address, without brackets.
    pub name: String,
    /// The port.
    pub port: u16,
}

impl Host {
    /// Reads `https://host[:port]`.
    pub fn from_url(url: &str) -> Result<Self, &'static str> {
        let rest = url.trim().strip_prefix("https://").ok_or("WATCHFOR_URL has to start with https:// because the token travels with every report.")?;
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        Self::parse(rest, 443).ok_or("WATCHFOR_URL is a host and nothing else, like https://ingest.watchfor.io")
    }

    fn parse(text: &str, usual_port: u16) -> Option<Self> {
        let (name, port) = if let Some(rest) = text.strip_prefix('[') {
            let (name, rest) = rest.split_once(']')?;
            name.parse::<std::net::Ipv6Addr>().ok()?;
            (name, rest.strip_prefix(':').or(rest.is_empty().then_some("")))
        } else {
            match text.split_once(':') {
                Some((name, port)) => (name, Some(port)),
                None => (text, Some("")),
            }
        };
        let fine = !name.is_empty()
            && name.len() <= 253
            && (text.starts_with('[') || name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_')));
        let port = match port? {
            "" => usual_port,
            digits if digits.bytes().all(|c| c.is_ascii_digit()) => digits.parse().ok().filter(|&p| p > 0)?,
            _ => return None,
        };
        fine.then(|| Self { name: name.to_owned(), port })
    }

    /// Reads an address to look at: `github.com`, `db.internal:5432`, or a web address, of which only host and port
    /// count. The flag tells whether it speaks TLS: with `https://`, or on port 443.
    pub fn from_address(text: &str) -> Option<(Self, bool)> {
        let text = text.trim();
        let (rest, port, tls) = match text.split_once("://") {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("https") => (rest, 443, true),
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") => (rest, 80, false),
            Some(_) => return None,
            None => (text, 443, false),
        };
        let host = Self::parse(rest.split(['/', '?', '#']).next().unwrap_or(rest), port)?;
        Some((Self { name: host.name.to_ascii_lowercase(), port: host.port }, tls || host.port == 443))
    }

    /// Host and port for people; port 443 goes without saying.
    pub fn label(&self) -> String {
        self.header()
    }

    /// As in a `Host` header.
    fn header(&self) -> String {
        match (self.name.contains(':'), self.port) {
            (true, 443) => format!("[{}]", self.name),
            (true, port) => format!("[{}]:{port}", self.name),
            (false, 443) => self.name.clone(),
            (false, port) => format!("{}:{port}", self.name),
        }
    }
}

/// An HTTP proxy that all traffic has to go through.
#[derive(Clone, PartialEq, Eq)]
pub struct Proxy {
    host: Host,
    /// The value of the `Proxy-Authorization` header.
    login: Option<token::Secret>,
}

impl Proxy {
    /// Reads `http://[user:password@]host[:port]`, unless `without` (the usual `NO_PROXY` list) names the server.
    pub fn from_variables(url: Option<&str>, without: Option<&str>, server: &Host) -> Option<Self> {
        let excluded = without.unwrap_or_default().split(',').map(str::trim).filter(|w| !w.is_empty()).any(|w| {
            let w = w.trim_start_matches("*.").trim_start_matches('.');
            w == "*" || server.name.eq_ignore_ascii_case(w) || server.name.to_ascii_lowercase().ends_with(&format!(".{}", w.to_ascii_lowercase()))
        });
        let rest = url?.trim().strip_prefix("http://").filter(|_| !excluded)?;
        let rest = rest.split('/').next().unwrap_or(rest);
        let (login, host) = match rest.rsplit_once('@') {
            Some((login, host)) => (Some(login), host),
            None => (None, rest),
        };
        let login = login.map(|login| {
            let mut encoded = token::encode(&percent_decode(login)).replace('-', "+").replace('_', "/");
            while !encoded.len().is_multiple_of(4) {
                encoded.push('=');
            }
            token::Secret::new(encoded.as_bytes())
        });
        Some(Self { host: Host::parse(host, 80)?, login })
    }
}

fn percent_decode(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&c, after)) = rest.split_first() {
        let hex = |c: &u8| char::from(*c).to_digit(16);
        if let (b'%', Some((high, low))) = (c, after.first().and_then(hex).zip(after.get(1).and_then(hex))) {
            out.push((high * 16 + low) as u8);
            rest = after.get(2..).unwrap_or_default();
        } else {
            out.push(c);
            rest = after;
        }
    }
    out
}

/// How long the parts of the last connection and request took, in milliseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Timing {
    /// Looking up the name.
    pub dns: Option<f64>,
    /// Connecting.
    pub tcp: Option<f64>,
    /// The TLS handshake.
    pub tls: Option<f64>,
    /// From the first byte of the request to the answer.
    pub push: Option<f64>,
}

/// Where something went wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Looking up the name.
    Lookup,
    /// Connecting.
    Connect,
    /// The TLS handshake.
    Tls,
    /// Request and answer.
    Answer,
}

/// What went wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cause {
    /// The name has no address, or nobody answered the question.
    NoAddress,
    /// The other side refused.
    Refused,
    /// The connection was cut.
    Cut,
    /// No answer in time.
    Silent,
    /// The network says that the way is closed.
    NoWay,
    /// The certificate was signed by an authority this system does not know.
    UnknownAuthority,
    /// The certificate is for another host.
    WrongHost,
    /// The certificate has expired by the clock of the sandbox.
    Expired,
    /// The server speaks only old versions of TLS.
    OldTls,
    /// Whoever answered does not speak TLS or HTTP.
    Nonsense,
    /// The proxy did not let us through.
    Proxy,
    /// The agent itself broke off.
    Cancelled,
    /// Anything else, in the words of the system.
    Other(String),
}

/// Why a report did not arrive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trouble {
    /// Where.
    pub stage: Stage,
    /// What.
    pub cause: Cause,
}

impl Trouble {
    /// Nobody answered in time.
    pub fn silent() -> Self {
        Self { stage: Stage::Lookup, cause: Cause::Silent }
    }

    /// Where and what, as in a report.
    pub fn codes(&self) -> (&'static str, &'static str) {
        let at = match self.stage {
            Stage::Lookup => "lookup",
            Stage::Connect => "connect",
            Stage::Tls | Stage::Answer => "tls",
        };
        let why = match self.cause {
            Cause::NoAddress => "no_address",
            Cause::Refused => "refused",
            Cause::Cut => "cut",
            Cause::Silent => "silent",
            Cause::NoWay => "no_way",
            Cause::UnknownAuthority | Cause::WrongHost | Cause::Expired => "certificate",
            Cause::Proxy => "proxy",
            Cause::OldTls | Cause::Nonsense | Cause::Cancelled | Cause::Other(_) => "other",
        };
        (at, why)
    }

    /// In one plain sentence, without a final point.
    pub fn words(&self, host: &str) -> String {
        match (&self.cause, self.stage) {
            (Cause::NoAddress, _) => format!("the name {host} cannot be looked up"),
            (Cause::Refused, _) => format!("{host} refuses the connection"),
            (Cause::Cut, _) => format!("the connection to {host} was cut off"),
            (Cause::Silent, Stage::Answer) => format!("{host} does not answer"),
            (Cause::Silent, _) => format!("no connection to {host}: nobody answers"),
            (Cause::NoWay, _) => format!("there is no way to {host} from this network"),
            (Cause::UnknownAuthority, _) => format!("the certificate of {host} comes from an authority this system does not know"),
            (Cause::WrongHost, _) => format!("the certificate shown is not for {host}"),
            (Cause::Expired, _) => format!("the certificate of {host} has expired by this sandbox's clock"),
            (Cause::OldTls, _) => format!("{host} does not agree on TLS 1.3"),
            (Cause::Nonsense, _) => format!("whoever answers at {host} does not speak TLS"),
            (Cause::Proxy, _) => format!("the proxy does not let this sandbox through to {host}"),
            (Cause::Cancelled, _) => "stopped".into(),
            (Cause::Other(why), _) => format!("no connection to {host}: {why}"),
        }
    }
}

/// The server's answer, reduced to what matters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answer {
    /// The status code.
    pub status: u16,
    /// `X-WatchFor-Reason`
    pub reason: String,
    /// `Retry-After` in seconds.
    pub wait: Option<u64>,
    /// Seconds between reports.
    pub every: Option<u64>,
    /// Where people can see this sandbox.
    pub page: Option<String>,
}

/// One report to send.
pub struct Parcel {
    /// For the `Authorization` header.
    pub token: token::Secret,
    /// The JSON.
    pub body: Vec<u8>,
    /// Where in the body the 13 digits of the time of sending belong.
    pub time_at: usize,
    /// Longest time for everything but the name lookup.
    pub limit: Duration,
}

/// The connection and what is needed to make a new one.
pub struct Client {
    host: Host,
    proxy: Option<Proxy>,
    tls: Arc<ClientConfig>,
    line: Option<Line>,
    /// Rings when the current request should be given up.
    cancel: Option<Arc<File>>,
    /// The address of the last connection.
    pub address: Option<SocketAddr>,
}

struct Line {
    tls: ClientConnection,
    wire: Wire,
}

/// A socket whose waiting ends at one deadline, or when the bell rings.
struct Wire {
    socket: TcpStream,
    until: Duration,
    cancel: Option<Arc<File>>,
}

#[derive(Debug)]
struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}
impl std::error::Error for Cancelled {}

impl Wire {
    fn wait(&self, what: For) -> io::Result<()> {
        loop {
            let left = self.until.checked_sub(sys::clock(Clock::Steady)).filter(|d| !d.is_zero()).ok_or(ErrorKind::TimedOut)?;
            let ready = sys::wait(&[(Some(self.socket.as_fd()), what), (self.cancel.as_ref().map(|c| c.as_fd()), For::Reading)], Some(left));
            if ready & 2 != 0 {
                return Err(io::Error::other(Cancelled));
            }
            if ready & 1 != 0 {
                return Ok(());
            }
        }
    }
}

impl Read for Wire {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.socket.read(into) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => self.wait(For::Reading)?,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                // Data that keeps coming must not stretch the deadline.
                result => return if sys::clock(Clock::Steady) < self.until { result } else { Err(ErrorKind::TimedOut.into()) },
            }
        }
    }
}

impl Write for Wire {
    fn write(&mut self, from: &[u8]) -> io::Result<usize> {
        loop {
            match self.socket.write(from) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => self.wait(For::Writing)?,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                result => return result,
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Client {
    /// A client without a connection yet. `authorities` is an extra file with certificate authorities.
    pub fn new(host: Host, proxy: Option<Proxy>, authorities: Option<PathBuf>) -> Result<Self, String> {
        #[allow(deprecated)] // rustls prefers a larger library because ring has no post-quantum key exchange; see docs/design.md
        let mut provider = ring::default_provider();
        provider.cipher_suites = vec![
            ring::cipher_suite::TLS13_AES_128_GCM_SHA256,
            ring::cipher_suite::TLS13_CHACHA20_POLY1305_SHA256,
            ring::cipher_suite::TLS13_AES_256_GCM_SHA384,
        ];
        let provider = Arc::new(provider);
        let trust = Trust::new(provider.clone(), authorities);
        let mut tls = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|e| e.to_string())?
            .dangerous() // the name the library gives to a verifier of one's own; ours asks webpki, see trust.rs
            .with_custom_certificate_verifier(Arc::new(trust))
            .with_no_client_auth();
        tls.resumption = rustls::client::Resumption::disabled();
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self { host, proxy, tls: tls.into(), line: None, cancel: None, address: None })
    }

    /// A client for another host that believes the same certificates.
    #[must_use]
    pub fn toward(&self, host: Host, proxy: Option<Proxy>) -> Self {
        Self { host, proxy, tls: self.tls.clone(), line: None, cancel: None, address: None }
    }

    /// Finds out whether the host can be reached, and in how many milliseconds: name, connection, and if `greet`,
    /// encryption. Then the connection is closed; nothing is asked for.
    pub fn knock(&mut self, greet: bool, limit: Duration) -> Result<u32, Trouble> {
        let begin = sys::clock(Clock::Steady);
        let mut timing = Timing::default();
        let wire = self.wire(limit, &mut timing)?;
        if greet {
            match self.handshake(wire, &mut timing) {
                Ok(line) => {
                    self.line = Some(line);
                    self.close();
                }
                // It does not speak the newest TLS, or wants to be greeted in another way. But it is there and it answers.
                Err(Trouble { cause: Cause::OldTls, .. }) => {}
                // An image without any authorities: many programs bring their own, so that says nothing about the way there.
                Err(Trouble { cause: Cause::UnknownAuthority, .. }) if !trust::on_this_system() => {}
                Err(trouble) => return Err(trouble),
            }
        }
        Ok(ms(sys::clock(Clock::Steady).saturating_sub(begin)).ceil() as u32)
    }

    /// Lets this bell break off whatever the client waits for.
    pub fn cancel_with(&mut self, bell: Arc<File>) {
        self.cancel = Some(bell);
    }

    /// The server.
    pub fn host(&self) -> &Host {
        &self.host
    }

    /// Whether reports go through a proxy.
    pub fn uses_proxy(&self) -> bool {
        self.proxy.is_some()
    }

    /// Drops the connection without a word: after a restore the other side has forgotten it.
    pub fn forget(&mut self) {
        self.line = None;
    }

    /// Says goodbye and closes the connection.
    pub fn close(&mut self) {
        if let Some(mut line) = self.line.take() {
            line.wire.until = sys::clock(Clock::Steady) + Duration::from_millis(200);
            line.tls.send_close_notify();
            let _ = line.tls.complete_io(&mut line.wire);
        }
    }

    /// Makes a connection if there is none, for `check` and the speed test.
    pub fn connect(&mut self, limit: Duration, timing: &mut Timing) -> Result<(), Trouble> {
        if self.line.is_none() {
            self.line = Some(self.dial(limit, timing)?);
        }
        Ok(())
    }

    /// Sends one report and waits for the answer. A connection that turns out to have been closed
    /// meanwhile is replaced once, at once.
    pub fn send(&mut self, parcel: &mut Parcel, timing: &mut Timing) -> Result<Answer, Trouble> {
        *timing = Timing::default();
        let started = sys::clock(Clock::Steady);
        if let Some(mut line) = self.line.take_if(Line::is_open) {
            line.wire.until = started + parcel.limit;
            match self.exchange(line, parcel, timing) {
                Err(Trouble { cause: Cause::Cut, .. }) => {}
                result => return result,
            }
        }
        self.line = None;
        let left = parcel.limit.saturating_sub(sys::clock(Clock::Steady).saturating_sub(started));
        let line = self.dial(left, timing)?;
        self.exchange(line, parcel, timing)
    }

    fn dial(&mut self, limit: Duration, timing: &mut Timing) -> Result<Line, Trouble> {
        let wire = self.wire(limit, timing)?;
        self.handshake(wire, timing)
    }

    /// Looks up the name and connects, through the proxy if there is one.
    fn wire(&mut self, limit: Duration, timing: &mut Timing) -> Result<Wire, Trouble> {
        let target = self.proxy.as_ref().map_or(&self.host, |p| &p.host);
        let begin = sys::clock(Clock::Steady);
        let nowhere = Trouble { stage: Stage::Lookup, cause: Cause::NoAddress };
        let addresses: Vec<SocketAddr> = (target.name.as_str(), target.port).to_socket_addrs().map_err(|_| nowhere.clone())?.take(MOST_ADDRESSES).collect();
        let found = sys::clock(Clock::Steady);
        timing.dns = Some(ms(found.saturating_sub(begin)));
        let until = found + limit;
        let mut trouble = nowhere;
        for (i, address) in addresses.iter().enumerate() {
            let now = sys::clock(Clock::Steady);
            let left = until.saturating_sub(now);
            let share = if i + 1 == addresses.len() { left } else { left.min(ONE_ADDRESS) };
            if share.is_zero() {
                break;
            }
            match TcpStream::connect_timeout(address, share) {
                Ok(socket) => {
                    self.address = Some(*address);
                    let mut wire = Wire { socket, until, cancel: self.cancel.clone() };
                    let opened = wire.socket.set_nodelay(true).and_then(|()| wire.socket.set_nonblocking(true));
                    opened.map_err(|e| Trouble::from_io(Stage::Connect, &e))?;
                    if let Some(proxy) = &self.proxy {
                        pass_proxy(&mut wire, proxy, &self.host)?;
                    }
                    timing.tcp = Some(ms(sys::clock(Clock::Steady).saturating_sub(now)));
                    return Ok(wire);
                }
                Err(e) => trouble = Trouble::from_io(Stage::Connect, &e),
            }
        }
        Err(trouble)
    }

    fn handshake(&self, mut wire: Wire, timing: &mut Timing) -> Result<Line, Trouble> {
        let begin = sys::clock(Clock::Steady);
        let name = ServerName::try_from(self.host.name.clone()).map_err(|_| Trouble { stage: Stage::Tls, cause: Cause::WrongHost })?;
        let mut tls = ClientConnection::new(self.tls.clone(), name).map_err(|e| Trouble { stage: Stage::Tls, cause: Cause::of_tls(&e) })?;
        while tls.is_handshaking() {
            tls.complete_io(&mut wire).map_err(|e| Trouble::from_io(Stage::Tls, &e))?;
        }
        timing.tls = Some(ms(sys::clock(Clock::Steady).saturating_sub(begin)));
        Ok(Line { tls, wire })
    }

    /// One request and its answer. The connection is kept only if it can be used again.
    fn exchange(&mut self, mut line: Line, parcel: &mut Parcel, timing: &mut Timing) -> Result<Answer, Trouble> {
        let mut head = String::with_capacity(token::LONGEST + 512);
        let _ = write!(
            head,
            "POST {PATH} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nUser-Agent: sandhopper/{}\r\nContent-Length: {}\r\n\r\n",
            self.host.header(),
            parcel.token.expose(),
            env!("CARGO_PKG_VERSION"),
            parcel.body.len()
        );
        let head = zeroize::Zeroizing::new(head);
        // The time is filled in at the last moment: the server compares it with its own clock.
        let time = format!("{:013}", sys::clock(Clock::Wall).as_millis());
        if let Some(place) = parcel.body.get_mut(parcel.time_at..parcel.time_at + 13)
            && time.len() == 13
        {
            place.copy_from_slice(time.as_bytes());
        }
        let begin = sys::clock(Clock::Steady);
        let mut stream = Stream::new(&mut line.tls, &mut line.wire);
        // A server may answer before it has read everything, and then close. That answer counts more than the failed write.
        let written = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&parcel.body)).and_then(|()| stream.flush());
        let answer = match (read_answer(&mut stream), written) {
            (Ok(answer), _) => answer,
            (Err(_), Err(e)) => return Err(Trouble::from_io(Stage::Answer, &e)),
            (Err(trouble), Ok(())) => return Err(trouble),
        };
        timing.push = Some(ms(sys::clock(Clock::Steady).saturating_sub(begin)));
        let (head, body, complete) = answer;
        if head.keep && complete {
            self.line = Some(line);
        } else {
            self.line = Some(line);
            self.close();
        }
        let (every, page) = http::wishes(&body);
        Ok(Answer { every, page, status: head.status, reason: head.reason, wait: head.wait })
    }
}

impl Line {
    /// Whether the server has not closed the connection while nobody looked.
    fn is_open(&mut self) -> bool {
        self.wire.until = Duration::MAX;
        for _ in 0..16 {
            match self.tls.read_tls(&mut self.wire.socket) {
                Ok(0) => return false,
                Ok(_) => match self.tls.process_new_packets() {
                    // Anything but housekeeping of TLS itself is out of place between two requests.
                    Ok(state) if !state.peer_has_closed() && state.plaintext_bytes_to_read() == 0 => {}
                    _ => return false,
                },
                Err(e) => return e.kind() == ErrorKind::WouldBlock,
            }
        }
        false
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// Reads head and body. The body is cut to 1 KB, and the flag tells whether it came to its proper end.
fn read_answer(stream: &mut impl Read) -> Result<(Head, Vec<u8>, bool), Trouble> {
    let fail = |e: &io::Error| Trouble::from_io(Stage::Answer, e);
    let mut arrived = Vec::with_capacity(1024);
    let mut piece = [0_u8; 2048];
    let (head, start) = loop {
        let n = stream.read(&mut piece).map_err(|e| fail(&e))?;
        if n == 0 {
            return Err(Trouble { stage: Stage::Answer, cause: Cause::Cut });
        }
        arrived.extend_from_slice(piece.get(..n).unwrap_or_default());
        match http::head(&arrived) {
            Ok(Some(found)) => break found,
            Ok(None) if arrived.len() < http::LONGEST_HEAD => {}
            _ => return Err(Trouble { stage: Stage::Answer, cause: Cause::Nonsense }),
        }
    };
    let mut body = Vec::new();
    let mut chunks = http::Chunks::default();
    let mut seen = 0_usize;
    let mut rest = arrived.split_off(start.min(arrived.len()));
    // The status has arrived and counts whatever happens to the body.
    let complete = loop {
        for &c in &rest {
            seen += 1;
            let kept = match head.body {
                Body::Chunked if chunks.done() => return Ok((head, body, false)), // more than was announced
                Body::Chunked => match chunks.take(c) {
                    Ok(kept) => kept,
                    Err(_) => return Ok((head, body, false)),
                },
                Body::Length(n) if seen > n => return Ok((head, body, false)),
                _ => Some(c),
            };
            body.extend(kept.filter(|_| body.len() < 1024));
        }
        let ended = match head.body {
            Body::Length(n) => seen >= n,
            Body::Chunked => chunks.done(),
            Body::UntilClosed => false,
        };
        if ended || seen > http::LONGEST_BODY || matches!(head.body, Body::Length(n) if n > http::LONGEST_BODY) {
            break ended;
        }
        match stream.read(&mut piece) {
            Ok(0) | Err(_) => break false,
            Ok(n) => {
                rest.clear();
                rest.extend_from_slice(piece.get(..n).unwrap_or_default());
            }
        }
    };
    Ok((head, body, complete))
}

/// Asks a proxy for a way to the server.
fn pass_proxy(wire: &mut Wire, proxy: &Proxy, server: &Host) -> Result<(), Trouble> {
    let fail = |e: &io::Error| Trouble::from_io(Stage::Connect, e);
    let target = if server.name.contains(':') { format!("[{}]:{}", server.name, server.port) } else { format!("{}:{}", server.name, server.port) };
    let mut request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    if let Some(login) = &proxy.login {
        let _ = write!(request, "Proxy-Authorization: Basic {}\r\n", login.expose());
    }
    request.push_str("\r\n");
    let request = zeroize::Zeroizing::new(request);
    wire.write_all(request.as_bytes()).map_err(|e| fail(&e))?;
    // Byte by byte, because what follows the empty line already belongs to TLS.
    let mut arrived = Vec::with_capacity(256);
    while arrived.len() < http::LONGEST_HEAD {
        let mut one = [0];
        if wire.read(&mut one).map_err(|e| fail(&e))? == 0 {
            break;
        }
        arrived.extend_from_slice(&one);
        if arrived.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    match http::head(&arrived) {
        Ok(Some((head, _))) if (200..300).contains(&head.status) => Ok(()),
        _ => Err(Trouble { stage: Stage::Connect, cause: Cause::Proxy }),
    }
}

impl Trouble {
    fn from_io(stage: Stage, error: &io::Error) -> Self {
        let inner = error.get_ref();
        let cause = if inner.is_some_and(|e| (e as &dyn std::error::Error).is::<Cancelled>()) {
            Cause::Cancelled
        } else if let Some(tls) = inner.and_then(|e| e.downcast_ref::<TlsError>()) {
            Cause::of_tls(tls)
        } else {
            match error.kind() {
                ErrorKind::ConnectionRefused => Cause::Refused,
                ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::BrokenPipe
                | ErrorKind::UnexpectedEof
                | ErrorKind::NotConnected
                | ErrorKind::WriteZero => Cause::Cut,
                ErrorKind::TimedOut | ErrorKind::WouldBlock => Cause::Silent,
                ErrorKind::NetworkUnreachable
                | ErrorKind::HostUnreachable
                | ErrorKind::PermissionDenied
                | ErrorKind::NetworkDown
                | ErrorKind::AddrNotAvailable => Cause::NoWay,
                _ => Cause::Other(text::clean(error.to_string().as_bytes())),
            }
        };
        Self { stage, cause }
    }
}

impl Cause {
    fn of_tls(error: &TlsError) -> Self {
        match error {
            TlsError::InvalidCertificate(CertificateError::UnknownIssuer | CertificateError::BadSignature) => Self::UnknownAuthority,
            TlsError::InvalidCertificate(CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. }) => Self::WrongHost,
            TlsError::InvalidCertificate(CertificateError::Expired | CertificateError::ExpiredContext { .. }) => Self::Expired,
            TlsError::PeerIncompatible(_)
            | TlsError::AlertReceived(
                AlertDescription::ProtocolVersion
                | AlertDescription::HandshakeFailure
                | AlertDescription::InsufficientSecurity
                | AlertDescription::NoApplicationProtocol,
            ) => Self::OldTls,
            TlsError::InvalidMessage(_) => Self::Nonsense,
            other => Self::Other(text::clean(other.to_string().as_bytes())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_of_the_server() {
        let host = |url| Host::from_url(url).map(|h| (h.header(), h.port));
        assert_eq!(host("https://ingest.watchfor.io"), Ok(("ingest.watchfor.io".into(), 443)));
        assert_eq!(host(" https://localhost:8443/ "), Ok(("localhost:8443".into(), 8443)));
        assert_eq!(host("https://[::1]:9"), Ok(("[::1]:9".into(), 9)));
        assert_eq!(host("https://[::1]"), Ok(("[::1]".into(), 443)));
        for bad in [
            "",
            "http://x",
            "HTTPS://x",
            "x",
            "https://",
            "https://a/b",
            "https://a?b",
            "https://u@a",
            "https://a:0",
            "https://a:x",
            "https://a:99999",
            "https://a:+5",
            "https://a b",
            "https://a\r\nX: y",
            "https://[::1",
            "https://[x]",
            "https://[::1]5",
            "https://ž.lt",
        ] {
            assert!(host(bad).is_err(), "{bad:?}");
        }
        assert!(Host::from_url(&format!("https://{}", "a".repeat(254))).is_err());
        assert!(host("http://x").unwrap_err().contains("https://"));
    }

    #[test]
    fn addresses_to_look_at() {
        let label = |text| Host::from_address(text).map(|(h, _)| h.label());
        for (text, want) in [
            ("github.com", "github.com"),
            (" API.OpenAI.com ", "api.openai.com"),
            ("db.internal:5432", "db.internal:5432"),
            ("https://api.openai.com/v1/chat?x=1", "api.openai.com"),
            ("https://pypi.org:443", "pypi.org"),
            ("http://plain.example/", "plain.example:80"),
            ("10.0.0.5:6379", "10.0.0.5:6379"),
            ("[2001:db8::1]:22", "[2001:db8::1]:22"),
        ] {
            assert_eq!(label(text).as_deref(), Some(want), "{text}");
        }
        let tls = |text| Host::from_address(text).unwrap().1;
        assert!(tls("a.b") && tls("a.b:443") && tls("https://a.b:8443") && !tls("a.b:8443") && !tls("http://a.b"));
        for bad in ["", "a b", "ftp://x", "me:secret@host", "https://me:secret@host/", "x:0", "x:99999", "ž.lt", "a\"b", "<b>"] {
            assert_eq!(label(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn proxies() {
        let server = Host { name: "ingest.watchfor.io".into(), port: 443 };
        let proxy = |url, without| Proxy::from_variables(url, without, &server);
        let p = proxy(Some("http://me:p%40ss@10.0.0.1:3128/"), None).unwrap();
        assert_eq!((p.host, p.login.unwrap().expose()), (Host { name: "10.0.0.1".into(), port: 3128 }, "bWU6cEBzcw=="));
        assert_eq!(proxy(Some("http://proxy"), Some("localhost,.internal")).unwrap().host.port, 80);
        assert!(proxy(None, None).is_none() && proxy(Some("socks5://x:1"), None).is_none() && proxy(Some(""), None).is_none());
        for without in ["*", "watchfor.io", ".watchfor.io", "*.watchfor.io", "x, INGEST.watchfor.io"] {
            assert!(proxy(Some("http://proxy"), Some(without)).is_none(), "{without}");
        }
        assert!(proxy(Some("http://proxy"), Some("for.io")).is_some());
        assert_eq!(percent_decode("%zz%4"), b"%zz%4");
    }
}
