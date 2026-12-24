//! The sandbox agent in Rust with rustls (ring). Behaviour: ../../SPEC.md
mod collect;
mod send;

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static STOPPING: AtomicBool = AtomicBool::new(false);
extern "C" fn on_term(_: libc::c_int) {
    STOPPING.store(true, Ordering::Relaxed);
}

pub fn say(s: &str) {
    let _ = std::io::stderr().write_all(format!("watchfor-sandbox: {s}\n").as_bytes());
}
fn die(s: &str) -> ! {
    say(s);
    std::process::exit(2)
}
/// What may stand between quotes in JSON.
pub fn clean(s: &[u8]) -> String {
    s.iter().map(|&c| if !(0x20..=0x7e).contains(&c) || c == b'"' || c == b'\\' { '_' } else { c as char }).collect()
}
pub fn random<const N: usize>() -> [u8; N] {
    let (mut b, mut n) = ([0u8; N], 0);
    while n < N {
        // SAFETY: the pointer and the length stay inside b.
        let k = unsafe { libc::getrandom(b[n..].as_mut_ptr().cast(), N - n, 0) };
        if k > 0 {
            n += k as usize
        } else if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            die("no random numbers")
        }
    }
    b
}
fn random_id() -> String {
    random::<8>().iter().map(|b| format!("{b:02x}")).collect()
}
fn env(k: &str) -> String {
    std::env::var(k).unwrap_or_default()
}

pub struct Settings {
    pub host: String,
    pub port: u16,
    pub addr: String,
    pub token: String,
    pub id: String,
    pub parent: String,
    pub backoff_max: Duration,
    pub began: Instant,
}

fn settings(began: Instant) -> Settings {
    let mut u = env("WATCHFOR_URL");
    if u.is_empty() {
        u = "https://ingest.lab".into()
    }
    let Some(h) = u.strip_prefix("https://") else { die("WATCHFOR_URL must start with https://") };
    let h = h.split('/').next().unwrap_or("");
    let (host, port) = h.split_once(':').unwrap_or((h, "443"));
    let (token, mut id) = (env("WATCHFOR_TOKEN"), clean(env("WATCHFOR_ID").as_bytes()));
    if host.is_empty() || host.len() > 255 || token.len() > 255 || id.len() > 255 || token.contains(['\r', '\n']) {
        die("host, token and id: 1 to 255 characters")
    }
    if id.is_empty() {
        id = random_id()
    }
    Settings { host: host.into(), port: port.parse().unwrap_or(443), addr: env("WATCHFOR_ADDR"), token, id, parent: String::new(), backoff_max: env_ms("WATCHFOR_BACKOFF_MAX_MS", 60000), began }
}
fn env_ms(k: &str, d: u64) -> Duration {
    Duration::from_millis(env(k).parse().ok().filter(|&n| n > 0).unwrap_or(d))
}

/// The page of the vmclock device: the hypervisor changes it when a snapshot is restored, and wakes poll(2).
struct Generation {
    fd: libc::c_int,
    page: *const u8,
    polls: bool,
    seen: u64,
}
impl Generation {
    fn open() -> Self {
        // SAFETY: plain system calls; the page is only read, while it stays mapped for the life of the process.
        unsafe {
            let fd = libc::open(c"/dev/vmclock0".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
            let mut g = Generation { fd, page: std::ptr::null(), polls: false, seen: 0 };
            if fd >= 0 {
                let p = libc::mmap(std::ptr::null_mut(), collect::page_size(), libc::PROT_READ, libc::MAP_SHARED, fd, 0);
                if p != libc::MAP_FAILED {
                    g.page = p.cast();
                    g.polls = true;
                    g.seen = g.now();
                }
            }
            g
        }
    }
    fn now(&self) -> u64 {
        if self.page.is_null() {
            return self.seen;
        }
        // SAFETY: both offsets are inside the mapped page; volatile, because the hypervisor writes it.
        unsafe { self.page.add(104).cast::<u64>().read_volatile().wrapping_add(self.page.add(16).cast::<u64>().read_volatile()) }
    }
    /// Sleeps at most d; true if the device has something to say. A signal in `mask`'s absence ends it early.
    fn wait(&mut self, d: Duration, mask: &libc::sigset_t) -> bool {
        let t = libc::timespec { tv_sec: d.as_secs() as _, tv_nsec: d.subsec_nanos() as _ };
        let mut p = libc::pollfd { fd: self.fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: all pointers are to live locals.
        unsafe { libc::ppoll(&mut p, self.polls as _, &t, mask) > 0 }
    }
    fn clear(&self) {
        let mut b = [0u8; 256];
        // SAFETY: reads into b, no more than its length.
        unsafe { libc::read(self.fd, b.as_mut_ptr().cast(), b.len()) };
    }
}

fn main() {
    let began = Instant::now();
    // SAFETY: plain system calls on this process with live arguments; the handler only stores an atomic.
    let mask = unsafe {
        let p: libc::sched_param = std::mem::zeroed();
        // musl's own wrapper for this call always fails, so the system call is made directly
        if libc::syscall(libc::SYS_sched_setscheduler, 0, libc::SCHED_IDLE, &p) != 0 {
            libc::setpriority(libc::PRIO_PROCESS, 0, 19);
        }
        let (mut block, mut mask): (libc::sigset_t, libc::sigset_t) = std::mem::zeroed();
        libc::sigemptyset(&mut block);
        let mut a: libc::sigaction = std::mem::zeroed();
        a.sa_sigaction = on_term as *const () as usize;
        for s in [libc::SIGTERM, libc::SIGINT] {
            libc::sigaddset(&mut block, s);
            libc::sigaction(s, &a, std::ptr::null_mut());
        }
        libc::sigprocmask(libc::SIG_BLOCK, &block, &mut mask);
        libc::sigdelset(&mut mask, libc::SIGTERM);
        libc::sigdelset(&mut mask, libc::SIGINT);
        mask
    };
    let every = env_ms("WATCHFOR_EVERY_MS", 15000);
    let mut c = collect::Collector::new();
    let check = env("WATCHFOR_CHECK") == "1";
    let first = c.sample();
    let ca = match env("WATCHFOR_CA") {
        p if p.is_empty() => include_bytes!("ca.pem").to_vec(),
        p => std::fs::read(p).unwrap_or_else(|e| die(&e.to_string())),
    };
    let mut s = send::Sender::new(settings(began), &ca).unwrap_or_else(|e| die(&e));
    let limit = Duration::from_secs(5);
    if check {
        std::thread::sleep(Duration::from_secs(1));
        s.keep(c.sample());
        let r = s.request("check");
        let body = r.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or(0) + 4;
        let _ = std::io::stdout().write_all(&[&r[body..], b"\n"].concat());
        let ok = s.push("check", limit);
        s.close();
        std::process::exit(!ok as i32);
    }
    s.keep(first);
    s.push("start", limit);
    let mut generation = Generation::open();
    let mut tick = began + Duration::from_secs(1);
    loop {
        let next = s.retry_at.map_or(tick, |r| r.min(tick));
        let ready = !STOPPING.load(Ordering::Relaxed) && generation.wait(next.saturating_duration_since(Instant::now()), &mask);
        if STOPPING.load(Ordering::Relaxed) {
            s.keep(c.sample());
            s.push("end", Duration::from_secs(2));
            s.close();
            return;
        }
        let now = Instant::now();
        let g = generation.now();
        if g != generation.seen {
            generation.seen = g;
            if ready {
                generation.clear()
            }
            s.restored(random_id());
            c.forget();
            s.keep(c.sample());
            s.push("restore", limit);
            tick = now + every;
        } else if ready {
            generation.polls = false // an old driver answers at once
        } else if now >= tick {
            tick = now + every;
            s.keep(c.sample());
            if s.retry_at.is_none_or(|r| now >= r) {
                s.push("", limit);
            }
        } else if s.retry_at.is_some_and(|r| now >= r) {
            s.push("", limit);
        }
    }
}
