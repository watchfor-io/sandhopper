//! One kept-alive TLS 1.3 connection, a buffer of 20 batches, retry with backoff.
use crate::{Settings, random, say};
use rustls::crypto::ring;
use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned, client::Resumption};
use std::collections::VecDeque;
use std::io::{Error, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A socket whose reads and writes all end at one deadline.
struct Timed {
    s: TcpStream,
    deadline: Instant,
}
impl Timed {
    fn left(&self) -> std::io::Result<Option<Duration>> {
        match self.deadline.saturating_duration_since(Instant::now()) {
            Duration::ZERO => Err(Error::from(ErrorKind::TimedOut)),
            d => Ok(Some(d.max(Duration::from_millis(1)))),
        }
    }
}
/// A timeout shows up as WouldBlock, which rustls would try again.
fn late(e: Error) -> Error {
    if e.kind() == ErrorKind::WouldBlock { Error::from(ErrorKind::TimedOut) } else { e }
}
impl Read for Timed {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        self.s.set_read_timeout(self.left()?)?;
        self.s.read(b).map_err(late)
    }
}
impl Write for Timed {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.s.set_write_timeout(self.left()?)?;
        self.s.write(b).map_err(late)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

type Conn = StreamOwned<ClientConnection, Timed>;
pub struct Sender {
    set: Settings,
    tls: Arc<ClientConfig>,
    conn: Option<Conn>,
    used: bool, // an answer already came over this connection
    kept: VecDeque<Vec<u8>>,
    accepted: bool,
    backoff: Duration,
    pub retry_at: Option<Instant>, // a push failed, the next try is then
}

impl Sender {
    pub fn new(set: Settings, ca: &[u8]) -> Result<Self, String> {
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(CertificateDer::pem_slice_iter(ca).flatten());
        if roots.is_empty() {
            return Err("no CA certificate".into());
        }
        #[allow(deprecated)] // rustls marks ring because it has no post-quantum key exchange; the bigger aws-lc-rs has it
        let mut p = ring::default_provider();
        p.cipher_suites = vec![ring::cipher_suite::TLS13_AES_128_GCM_SHA256, ring::cipher_suite::TLS13_CHACHA20_POLY1305_SHA256, ring::cipher_suite::TLS13_AES_256_GCM_SHA384];
        p.kx_groups = vec![ring::kx_group::X25519, ring::kx_group::SECP256R1];
        let b = ClientConfig::builder_with_provider(p.into()).with_protocol_versions(&[&rustls::version::TLS13]).map_err(|e| e.to_string())?;
        let mut tls = b.with_root_certificates(roots).with_no_client_auth();
        tls.resumption = Resumption::disabled();
        Ok(Sender { set, tls: tls.into(), conn: None, used: false, kept: VecDeque::new(), accepted: false, backoff: Duration::ZERO, retry_at: None })
    }

    pub fn keep(&mut self, b: Vec<u8>) {
        if self.kept.len() == 20 {
            self.kept.pop_front();
        }
        self.kept.push_back(b);
    }

    pub fn close(&mut self) {
        if let Some(mut c) = self.conn.take() {
            c.sock.deadline = Instant::now() + Duration::from_secs(1);
            c.conn.send_close_notify();
            let _ = c.flush();
        }
    }

    pub fn restored(&mut self, id: String) {
        self.conn = None; // without a word: the peer has forgotten us
        self.set.parent = std::mem::replace(&mut self.set.id, id);
        (self.backoff, self.retry_at) = (Duration::ZERO, None);
        say(&format!("restored, new id {}, was {}", self.set.id, self.set.parent));
    }

    pub fn request(&self, why: &str) -> Vec<u8> {
        let Settings { host, token, id, parent, .. } = &self.set;
        let tag = |k: &str, v: &str| if v.is_empty() { String::new() } else { format!(",\"{k}\":\"{v}\"") };
        let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "amd64" };
        let head = format!(
            "{{\"v\":1,\"agent\":\"lab-rust\",\"host\":{{\"id\":\"{id}\",\"name\":\"sandbox-{id}\",\"tags\":{{\"kind\":\"sandbox\"{}{}}},\"arch\":\"{arch}\"}},\"samples\":[",
            tag("restored_from", parent), tag("why", why)
        );
        let n = head.len() + self.kept.iter().map(|k| k.len() + 1).sum::<usize>() - 1 + 2;
        let mut r = Vec::with_capacity(n + 700);
        let _ = write!(r, "POST /v1/agent/metrics HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nUser-Agent: watchfor-sandbox/rust\r\nContent-Length: {n}\r\n\r\n{head}");
        for (i, k) in self.kept.iter().enumerate() {
            if i > 0 {
                r.push(b',')
            }
            r.extend_from_slice(k);
        }
        r.extend_from_slice(b"]}");
        r
    }

    pub fn push(&mut self, why: &str, limit: Duration) -> bool {
        if self.kept.is_empty() {
            self.retry_at = None;
            return false;
        }
        let body = self.request(why);
        let again = self.used && self.conn.is_some() && why != "end";
        let mut r = self.exchange(&body, limit);
        if r.is_err() && again {
            self.conn = None;
            r = self.exchange(&body, limit);
        }
        let error = match r {
            Ok(200..=299) => {
                self.kept.clear();
                (self.backoff, self.retry_at) = (Duration::ZERO, None);
                if !std::mem::replace(&mut self.accepted, true) {
                    say(&format!("batch accepted {:.2} ms after the start", self.set.began.elapsed().as_secs_f64() * 1e3));
                }
                return true;
            }
            Ok(code) => {
                if matches!(code, 400 | 413 | 422) {
                    self.kept.clear()
                }
                format!("answered {code}")
            }
            Err(e) => e.to_string(),
        };
        self.conn = None;
        say(&format!("not sent: {error}"));
        self.backoff = (self.backoff * 2).max(Duration::from_secs(1)).min(self.set.backoff_max);
        self.retry_at = Some(Instant::now() + self.backoff.mul_f64(0.8 + 0.4 * random::<1>()[0] as f64 / 255.0));
        false
    }

    fn dial(&self, limit: Duration) -> std::io::Result<Conn> {
        let to: Vec<SocketAddr> = if self.set.addr.is_empty() { (&self.set.host[..], self.set.port).to_socket_addrs()?.collect() } else { self.set.addr.to_socket_addrs()?.collect() };
        let deadline = Instant::now() + limit;
        let mut last = Error::from(ErrorKind::AddrNotAvailable);
        for a in to {
            let left = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
            match TcpStream::connect_timeout(&a, left) {
                Ok(s) => {
                    s.set_nodelay(true)?;
                    let name = ServerName::try_from(self.set.host.clone()).map_err(Error::other)?;
                    let c = ClientConnection::new(self.tls.clone(), name).map_err(Error::other)?;
                    return Ok(StreamOwned::new(c, Timed { s, deadline }));
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn exchange(&mut self, req: &[u8], limit: Duration) -> std::io::Result<u16> {
        let bad = |s: &str| Err(Error::new(ErrorKind::InvalidData, s));
        let c = match &mut self.conn {
            Some(c) => {
                c.sock.deadline = Instant::now() + limit;
                c
            }
            None => {
                self.used = false;
                let c = self.dial(limit)?;
                self.conn.insert(c)
            }
        };
        c.write_all(req)?; // the first write does the handshake
        c.flush()?;
        let (mut b, mut n) = ([0u8; 8192], 0);
        let end = loop {
            if n == b.len() {
                return bad("answer too long");
            }
            match c.read(&mut b[n..])? {
                0 => return bad("connection closed"),
                k => n += k,
            }
            if let Some(i) = b[..n].windows(4).position(|w| w == b"\r\n\r\n") {
                break i;
            }
        };
        if end < 12 || &b[..7] != b"HTTP/1." || b[8] != b' ' || !b[9..12].iter().all(u8::is_ascii_digit) || b[9] == b'0' || !matches!(b[12], b' ' | b'\r') {
            return bad("not HTTP");
        }
        let code = b[9..12].iter().fold(0, |a, &c| a * 10 + (c - b'0') as u16);
        let (mut left, mut closing) = (None, false);
        for l in String::from_utf8_lossy(&b[..end]).split("\r\n").skip(1) {
            let (k, v) = l.split_once(':').unwrap_or((l, ""));
            match k.to_ascii_lowercase().as_str() {
                "content-length" => match v.trim().parse::<usize>() {
                    Ok(n) if n <= 65536 && !v.contains('+') => left = Some(n),
                    _ => return bad("bad Content-Length"),
                },
                "transfer-encoding" => closing = true,
                "connection" => closing |= v.trim().eq_ignore_ascii_case("close"),
                _ => {}
            }
        }
        let mut exact = false;
        if let Some(mut l) = left.filter(|_| !closing) {
            exact = n - end - 4 <= l;
            l = l.saturating_sub(n - end - 4);
            while l > 0 {
                let k = l.min(b.len());
                match c.read(&mut b[..k])? {
                    0 => return bad("connection closed"),
                    k => l -= k,
                }
            }
        }
        self.used = true;
        if !exact {
            self.close()
        }
        Ok(code)
    }
}
