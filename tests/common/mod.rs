//! A TLS server that does as it is told, also what no server should do, and the agent as a process beside it.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing, missing_docs)]

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use sandhopper::agent::{self, Ears};
use sandhopper::json::{Value, read_object};
use sandhopper::keeper::Memo;
use sandhopper::settings::Settings;
use sandhopper::token::Secret;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const PROGRAM: &str = env!("CARGO_BIN_EXE_sandhopper");
/// Made up, like everything here.
pub const KEY: &str = "wfsk_abcdefghijkl_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

/// What the server does with a connection or a request.
#[derive(Clone)]
pub enum Act {
    /// An ordinary answer.
    Say(u16, &'static str, &'static str),
    /// These bytes as the answer, and the connection stays open.
    Raw(Vec<u8>),
    /// The same, and then the connection is closed.
    RawClose(Vec<u8>),
    /// One byte a second.
    Trickle(Vec<u8>),
    /// These bytes, and then letters without end.
    Endless(Vec<u8>),
    /// Reads the request and never answers.
    Hang,
    /// Reads the request and hangs up.
    Drop,
}

pub const FINE: Act = Act::Say(202, "", r#"{"ok":true,"every":5}"#);

/// A request that arrived.
#[derive(Clone, Debug)]
pub struct Seen {
    pub at: Instant,
    pub connection: usize,
    pub head: String,
    pub body: String,
}

impl Seen {
    pub fn text(&self, name: &str) -> String {
        match self.field(name) {
            Some(Value::Text(t)) => t,
            other => panic!("{name}: {other:?} in {}", self.body),
        }
    }

    pub fn number(&self, name: &str) -> i64 {
        match self.field(name) {
            Some(Value::Whole(n)) => n,
            other => panic!("{name}: {other:?} in {}", self.body),
        }
    }

    pub fn field(&self, name: &str) -> Option<Value> {
        read_object(&self.body).expect("the report is JSON").into_iter().find(|(n, _)| n == name).map(|(_, v)| v)
    }

    pub fn token(&self) -> String {
        self.head.lines().find_map(|l| l.strip_prefix("Authorization: Bearer ")).unwrap().to_owned()
    }

    /// The times of all samples.
    pub fn times(&self) -> Vec<i64> {
        let Some((_, samples)) = self.body.split_once("\"samples\":[") else { return vec![] };
        let samples = samples.split(']').next().unwrap();
        samples.split("{\"t\":").skip(1).map(|s| s.split([',', '}']).next().unwrap().parse().unwrap()).collect()
    }
}

pub struct Certificates {
    pub folder: PathBuf,
}

impl Certificates {
    /// An authority, a certificate for localhost, one that is valid only from in three days, one that has expired, one for another host.
    pub fn get() -> &'static Self {
        static ALL: OnceLock<Certificates> = OnceLock::new();
        ALL.get_or_init(|| {
            let folder = std::env::temp_dir().join(format!("sandhopper-tests-{}", std::process::id()));
            std::fs::create_dir_all(&folder).unwrap();
            let script = r#"
                set -e
                new="openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes"
                $new -x509 -keyout ca.key -out ca.pem -days 9 -subj "/CN=sandhopper tests"
                $new -x509 -keyout other.key -out other.pem -days 9 -subj "/CN=somebody else"
                request() {
                    $new -keyout $1.key -out $1.csr -subj "/CN=$2"
                    printf 'subjectAltName=DNS:%s\nbasicConstraints=CA:FALSE\n' $2 >$1.ext
                }
                make() {
                    request $1 $2
                    openssl x509 -req -in $1.csr -CA ca.pem -CAkey ca.key -CAcreateserial -out $1.pem -extfile $1.ext -days 5
                }
                # `openssl x509` takes dates only since 3.4, `openssl ca` always did.
                : >index.txt
                printf '%s\n' '[ca]' 'default_ca=here' '[here]' 'database=index.txt' 'new_certs_dir=.' 'serial=serial' 'default_md=sha256' \
                    'policy=any' 'unique_subject=no' '[any]' 'commonName=supplied' >ca.conf
                dated() {
                    request $1 localhost
                    openssl ca -batch -notext -config ca.conf -rand_serial -cert ca.pem -keyfile ca.key -in $1.csr -out $1.pem \
                        -extfile $1.ext -startdate $(day "$2") -enddate $(day "$3")
                }
                day() { date -u -d "$1" +%Y%m%d%H%M%SZ; }
                make good localhost
                make wrong other.example
                dated early '+3 days' '+8 days'
                dated late '-8 days' '-3 days'
            "#;
            let made = Command::new("sh").arg("-c").arg(script).current_dir(&folder).output().unwrap();
            assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
            Self { folder }
        })
    }

    pub fn authority(&self) -> PathBuf {
        self.folder.join("ca.pem")
    }
}

type Rule = dyn Fn(usize, &Seen) -> Act + Send + Sync;

pub struct Server {
    pub port: u16,
    pub seen: Arc<Mutex<Vec<Seen>>>,
    pub connections: Arc<AtomicUsize>,
}

impl Server {
    /// A server with a good certificate. `rule` gets the number of the request, from 0.
    pub fn new(rule: impl Fn(usize, &Seen) -> Act + Send + Sync + 'static) -> Self {
        Self::with("good", rule)
    }

    pub fn with(certificate: &str, rule: impl Fn(usize, &Seen) -> Act + Send + Sync + 'static) -> Self {
        let folder = &Certificates::get().folder;
        let chain = CertificateDer::pem_file_iter(folder.join(format!("{certificate}.pem"))).unwrap().map(Result::unwrap).collect();
        let key = PrivateKeyDer::from_pem_file(folder.join(format!("{certificate}.key"))).unwrap();
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut tls = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .unwrap();
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];
        let (tls, rule): (_, Arc<Rule>) = (Arc::new(tls), Arc::new(rule));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (seen, connections) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicUsize::new(0)));
        let (s, c) = (seen.clone(), connections.clone());
        std::thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                let number = c.fetch_add(1, Ordering::SeqCst);
                let (tls, rule, seen) = (tls.clone(), rule.clone(), s.clone());
                std::thread::spawn(move || serve(socket, number, tls, &*rule, &seen));
            }
        });
        Self { port, seen, connections }
    }

    /// Takes connections and does with them what `rule` says, without any TLS.
    pub fn plain(rule: impl Fn(TcpStream) + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let (c, rule) = (connections.clone(), Arc::new(rule));
        std::thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                c.fetch_add(1, Ordering::SeqCst);
                let rule = rule.clone();
                std::thread::spawn(move || rule(socket));
            }
        });
        Self { port, seen: Arc::default(), connections }
    }

    pub fn url(&self) -> String {
        format!("https://localhost:{}", self.port)
    }

    pub fn all(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    /// Waits until so many requests have arrived.
    pub fn wait_for(&self, count: usize, at_most: Duration) -> Vec<Seen> {
        self.wait_until(at_most, |all| all.len() >= count)
    }

    pub fn wait_until(&self, at_most: Duration, enough: impl Fn(&[Seen]) -> bool) -> Vec<Seen> {
        let begin = Instant::now();
        loop {
            let all = self.all();
            if enough(&all) {
                return all;
            }
            assert!(begin.elapsed() < at_most, "after {at_most:?} only {} requests: {all:#?}", all.len());
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn serve(socket: TcpStream, connection: usize, tls: Arc<ServerConfig>, rule: &Rule, seen: &Mutex<Vec<Seen>>) -> Option<()> {
    socket.set_nodelay(true).ok()?;
    let mut stream = BufReader::new(StreamOwned::new(ServerConnection::new(tls).unwrap(), socket));
    loop {
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            if stream.read_line(&mut head).ok()? == 0 {
                return None;
            }
        }
        let length = head.lines().find_map(|l| l.strip_prefix("Content-Length: "))?.parse().ok()?;
        let mut body = vec![0; length];
        stream.read_exact(&mut body).ok()?;
        let one = Seen { at: Instant::now(), connection, head, body: String::from_utf8(body).unwrap() };
        let number = {
            let mut all = seen.lock().unwrap();
            all.push(one.clone());
            all.len() - 1
        };
        let out = stream.get_mut();
        match rule(number, &one) {
            Act::Say(status, headers, body) => {
                let answer = format!("HTTP/1.1 {status} X\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len());
                out.write_all(answer.as_bytes()).ok()?; // in one piece, or the client waits 40 ms for the rest
            }
            Act::Raw(bytes) => out.write_all(&bytes).ok()?,
            Act::RawClose(bytes) => {
                out.write_all(&bytes).ok()?;
                out.conn.send_close_notify();
                let _ = out.flush();
                return None;
            }
            Act::Trickle(bytes) => {
                for byte in bytes {
                    out.write_all(&[byte]).and_then(|()| out.flush()).ok()?;
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
            Act::Endless(bytes) => {
                out.write_all(&bytes).ok()?;
                loop {
                    out.write_all(&[b'a'; 1000]).ok()?;
                }
            }
            Act::Hang => std::thread::sleep(Duration::from_secs(60)),
            Act::Drop => return None,
        }
        out.flush().ok()?;
    }
}

pub fn token(sandbox: &str) -> String {
    let made = Command::new(PROGRAM).args(["token", "--sandbox", sandbox, "--ttl", "1h"]).env_clear().env("WATCHFOR_KEY", KEY).output().unwrap();
    assert!(made.status.success(), "{made:?}");
    String::from_utf8(made.stdout).unwrap().trim().to_owned()
}

/// A command with the settings that every test needs.
pub fn command(url: &str, arguments: &[&str]) -> Command {
    let mut c = Command::new(PROGRAM);
    c.args(arguments).env_clear().env("PATH", std::env::var("PATH").unwrap()).env("WATCHFOR_URL", url);
    c.env("SSL_CERT_FILE", Certificates::get().authority()).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    c
}

pub fn check(url: &str, token: &str) -> (bool, String) {
    let Output { status, stdout, stderr } = command(url, &["check"]).env("WATCHFOR_TOKEN", token).output().unwrap();
    let text = String::from_utf8(stdout).unwrap() + &String::from_utf8(stderr).unwrap();
    assert!(!text.contains(token) && !text.contains('\x1b'), "{text}");
    (status.success(), text)
}

/// The agent inside the test, with settings of its own. As a process there could be only one at a time.
pub struct Agent {
    stop: File,
    thread: JoinHandle<Result<(), String>>,
    pub said: Arc<Mutex<Vec<String>>>,
}

impl Agent {
    pub fn start(url: &str, settings: &[(&str, &str)]) -> Self {
        let mut all: HashMap<String, String> = settings.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect();
        all.insert("WATCHFOR_URL".into(), url.into());
        all.insert("SSL_CERT_FILE".into(), Certificates::get().authority().to_string_lossy().into_owned());
        all.entry("WATCHFOR_TOKEN_FILE".into()).or_insert_with(|| "/nonexistent/token".into());
        let token = all.get("WATCHFOR_TOKEN").map(|t| Secret::new(t.as_bytes()));
        let settings = Settings::read(token, |name| all.get(name).cloned());
        let (signals, stop) = std::io::pipe().unwrap();
        let ears = Ears { signals: Some(File::from(OwnedFd::from(signals))), ending: None, memo: Memo::default() };
        let said = Arc::new(Mutex::new(Vec::new()));
        let lines = said.clone();
        let thread = std::thread::spawn(move || agent::report(settings, Path::new("/"), ears, &mut |line| lines.lock().unwrap().push(line.to_owned())));
        Self { stop: File::from(OwnedFd::from(stop)), thread, said }
    }

    pub fn said(&self) -> Vec<String> {
        self.said.lock().unwrap().clone()
    }

    /// Asks it to stop. Gives back how long that took.
    pub fn stop(mut self) -> Duration {
        let begin = Instant::now();
        self.stop.write_all(b"x").unwrap();
        self.thread.join().unwrap().unwrap();
        begin.elapsed()
    }
}

pub fn write_whole(path: &Path, text: &str) {
    let new = path.with_extension("new");
    std::fs::write(&new, text).unwrap();
    std::fs::rename(&new, path).unwrap();
}
