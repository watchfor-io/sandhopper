//! Readings from /proc and cgroup v2.
use crate::clean;
use std::ffi::CString;
use std::io::{Read, Write};
use std::time::{Instant, SystemTime};

#[derive(Default)]
pub struct Collector {
    buf: Vec<u8>,
    out: Vec<u8>,
    stamp: u64,
    at: Option<Instant>,
    cg: Option<&'static str>,
    cpu: [u64; 8],
    used: u64,
    throttled: u64,
    rx: u64,
    tx: u64,
    procs: Vec<(u32, u64)>, // sorted by pid, as procfs lists them
    restores: u32,
}

pub fn page_size() -> usize {
    // SAFETY: no arguments that could be wrong.
    unsafe { libc::sysconf(libc::_SC_PAGESIZE) as usize }
}

fn num(s: &str) -> u64 {
    let s = s.trim_start_matches([' ', '\t', ':']);
    s[..s.bytes().position(|c| !c.is_ascii_digit()).unwrap_or(s.len())].parse().unwrap_or(0)
}
/// The number after key at the start of a line.
fn field(s: &str, key: &str) -> u64 {
    s.lines().find_map(|l| l.strip_prefix(key)).map_or(0, num)
}
fn nth(s: &str, n: usize) -> &str {
    s.split_ascii_whitespace().nth(n).unwrap_or("")
}
fn since(now: u64, prev: &mut u64) -> f64 {
    now.saturating_sub(std::mem::replace(prev, now)) as f64
}
fn statfs(path: &str) -> Option<libc::statfs> {
    let p = CString::new(path).ok()?;
    // SAFETY: p is a C string, f is written by the call and only used if that succeeded.
    unsafe {
        let mut f: libc::statfs = std::mem::zeroed();
        (libc::statfs(p.as_ptr(), &mut f) == 0).then_some(f)
    }
}

/// Reads a file (at most 64 KB) into buf.
fn read<'a>(buf: &'a mut Vec<u8>, path: &str) -> &'a str {
    buf.clear();
    if let Ok(f) = std::fs::File::open(path) {
        let _ = f.take(65536).read_to_end(buf);
    }
    text(buf)
}
fn text(b: &[u8]) -> &str {
    match std::str::from_utf8(b) {
        Ok(s) => s,
        Err(e) => std::str::from_utf8(&b[..e.valid_up_to()]).unwrap_or(""),
    }
}

impl Collector {
    pub fn new() -> Self {
        let cg = std::fs::exists("/sys/fs/cgroup/memory.max").unwrap_or(false).then_some("/sys/fs/cgroup");
        Collector { cg, buf: Vec::with_capacity(8192), ..Default::default() }
    }
    pub fn forget(&mut self) {
        self.at = None;
        self.restores += 1;
    }
    fn read(&mut self, path: &str) -> &str {
        read(&mut self.buf, path)
    }

    fn add(&mut self, name: &str, v: f64, label: &[u8]) {
        let m = (v * 1000.0) as i64;
        let o = &mut self.out;
        let _ = write!(o, "{}{{\"t\":{},\"m\":\"{name}\",\"v\":{}", if o.is_empty() { "" } else { "," }, self.stamp, m / 1000);
        if m % 1000 > 0 {
            let _ = write!(o, ".{:03}", m % 1000);
            while o.last() == Some(&b'0') {
                o.pop();
            }
        }
        if !label.is_empty() {
            let _ = write!(o, ",\"l\":{{\"name\":\"{}\"}}", clean(&label[..label.len().min(64)]));
        }
        o.push(b'}');
    }

    pub fn sample(&mut self) -> Vec<u8> {
        let now = Instant::now();
        self.out = Vec::with_capacity(2048);
        self.stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let dt = self.at.map_or(0.0, |t| (now - t).as_secs_f64());
        let have = dt > 0.0;

        let st = read(&mut self.buf, "/proc/stat");
        let (mut total, mut busy, mut steal) = (0.0, 0.0, 0.0);
        for (i, w) in st.split_ascii_whitespace().skip(1).take(8).enumerate() {
            let d = since(num(w), &mut self.cpu[i]);
            total += d;
            match i {
                3 | 4 => {}
                7 => (busy, steal) = (busy + d, d),
                _ => busy += d,
            }
        }
        let mut cores = st.matches("\ncpu").count() as f64;
        if let Some(cg) = self.cg {
            let m = self.read(&format!("{cg}/cpu.max"));
            if !m.is_empty() && !m.starts_with('m') {
                cores = num(m) as f64 / num(nth(m, 1)).max(1) as f64
            }
            let s = self.read(&format!("{cg}/cpu.stat"));
            let (u, t) = (field(s, "usage_usec"), field(s, "throttled_usec"));
            let (u, t) = (since(u, &mut self.used), since(t, &mut self.throttled));
            if have && cores > 0.0 {
                self.add("cpu.usage_pct", u / 1e4 / dt / cores, b"");
                self.add("cpu.throttled_pct", t / 1e4 / dt, b"");
            }
        } else if have && total > 0.0 {
            self.add("cpu.usage_pct", 100.0 * busy / total, b"");
            self.add("cpu.steal_pct", 100.0 * steal / total, b"");
        }
        self.add("cpu.cores", cores, b"");

        let m = self.read("/proc/meminfo");
        let (mut limit, avail) = (field(m, "MemTotal") * 1024, field(m, "MemAvailable") * 1024);
        let mut used = limit.saturating_sub(avail);
        let oom = if let Some(cg) = self.cg {
            let v = num(self.read(&format!("{cg}/memory.max")));
            if v > 0 && v < limit {
                limit = v;
                used = num(self.read(&format!("{cg}/memory.current")));
                used = used.saturating_sub(field(self.read(&format!("{cg}/memory.stat")), "inactive_file"));
            }
            field(self.read(&format!("{cg}/memory.events")), "oom_kill ")
        } else {
            field(self.read("/proc/vmstat"), "oom_kill ")
        };
        self.add("mem.total_bytes", limit as f64, b"");
        self.add("mem.used_bytes", used as f64, b"");
        self.add("mem.used_pct", 100.0 * used as f64 / limit.max(1) as f64, b"");
        self.add("mem.oom_kills", oom as f64, b"");
        for r in ["cpu", "memory", "io"] {
            let p = self.cg.map_or(format!("/proc/pressure/{r}"), |cg| format!("{cg}/{r}.pressure"));
            let v = self.read(&p).split_once("avg10=").map(|(_, s)| nth(s, 0).parse().unwrap_or(0.0));
            if let Some(v) = v {
                self.add(&format!("psi.{r}_some_pct"), v, b"")
            }
        }
        self.disk();

        let (mut rx, mut tx) = (0, 0);
        for (n, v) in self.read("/proc/net/dev").lines().filter_map(|l| l.split_once(':')) {
            if n.trim() != "lo" {
                rx += num(v);
                tx += num(nth(v, 8));
            }
        }
        let (drx, dtx) = (since(rx, &mut self.rx), since(tx, &mut self.tx));
        if have {
            self.add("net.rx_bytes_per_s", drx / dt, b"");
            self.add("net.tx_bytes_per_s", dtx / dt, b"");
        }
        self.processes(have, dt);
        let up = num(self.read("/proc/uptime"));
        self.add("sys.uptime_s", up as f64, b"");
        self.add("vm.restores", self.restores as f64, b"");
        self.at = Some(now);
        std::mem::take(&mut self.out)
    }

    fn disk(&mut self) {
        let mounts = self.read("/proc/self/mounts");
        let parts = || mounts.lines().map(|l| (nth(l, 1), nth(l, 2), nth(l, 3).starts_with("rw")));
        let mut best = String::new();
        if parts().filter(|m| m.0 == "/").last().is_some_and(|m| m.2) {
            best = "/".into()
        } else {
            let mut size = 0;
            for (p, typ, rw) in parts() {
                if !rw
                    || p == "/"
                    || ["/proc", "/sys", "/dev", "/run", "/etc"].iter().any(|d| p.strip_prefix(d).is_some_and(|r| r.is_empty() || r.starts_with('/')))
                    || ["nfs", "cifs", "smb", "fuse", "9p", "ceph"].iter().any(|t| typ.starts_with(t))
                {
                    continue; // a dead network server would block statfs
                }
                if let Some(n) = statfs(p).map(|f| f.f_blocks as u64 * f.f_bsize as u64).filter(|&n| n > size) {
                    (best, size) = (p.into(), n)
                }
            }
        }
        let Some(f) = statfs(&best).filter(|f| f.f_blocks > 0) else { return };
        let u = (f.f_blocks - f.f_bfree) as f64;
        self.add("disk.used_pct", 100.0 * u / (u + f.f_bavail as f64).max(1.0), best.as_bytes());
        if f.f_files > 0 {
            self.add("disk.inodes_used_pct", 100.0 * (f.f_files - f.f_ffree) as f64 / f.f_files as f64, best.as_bytes());
        }
    }

    fn processes(&mut self, have: bool, dt: f64) {
        let (mut count, mut zombies, mut big, mut top) = (0, 0, 0, 0);
        let (mut big_name, mut top_name) = (Vec::new(), Vec::new());
        let mut next = Vec::with_capacity(self.procs.len() + 8);
        for pid in std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok()) {
            self.buf.clear();
            if std::fs::File::open(format!("/proc/{pid}/stat")).and_then(|mut f| { self.buf.resize(1024, 0); let n = f.read(&mut self.buf)?; self.buf.truncate(n); Ok(()) }).is_err() {
                continue; // it ended meanwhile
            }
            let b = &self.buf[..];
            let (Some(i), Some(j)) = (b.iter().position(|&c| c == b'('), b.iter().rposition(|&c| c == b')')) else { continue };
            if j < i || j + 2 >= b.len() {
                continue;
            }
            let (name, f) = (&b[i + 1..j], text(&b[j + 2..]));
            count += 1;
            zombies += f.starts_with('Z') as u32;
            let mut w = f.split_ascii_whitespace().skip(11).map(num);
            let cpu = w.next().unwrap_or(0) + w.next().unwrap_or(0);
            let rss = w.nth(8).unwrap_or(0);
            next.push((pid, cpu));
            if rss > big {
                big = rss;
                big_name = name.to_vec();
            }
            if let Ok(k) = self.procs.binary_search_by_key(&pid, |p| p.0) {
                let d = cpu.saturating_sub(self.procs[k].1);
                if d > top {
                    top = d;
                    top_name = name.to_vec();
                }
            }
        }
        self.procs = next;
        self.add("proc.count", count as f64, b"");
        self.add("proc.zombies", zombies as f64, b"");
        self.add("proc.top_rss_bytes", (big * page_size() as u64) as f64, &big_name);
        if have {
            self.add("proc.top_cpu_pct", top as f64 / dt, &top_name);
        }
    }
}
