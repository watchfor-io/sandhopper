//! Reading what the kernel writes into its files.
//!
//! Every function takes the raw bytes of one file and returns what it could make
//! out, or `None`. None of them panics or loops on whatever it is fed: processes
//! choose their own names, containers put their own files over the kernel's, and
//! gVisor answers with files of its own.

/// A whole number at the start of `text`, blanks before it skipped. `None` if there is
/// none, or if it does not fit.
pub fn number(text: &[u8]) -> Option<u64> {
    let digits = text.trim_ascii_start();
    let end = digits.iter().position(|c| !c.is_ascii_digit()).unwrap_or(digits.len());
    let (digits, rest) = digits.split_at_checked(end)?;
    // "12abc" is not a number; what may follow one is a blank, a line end or a unit after a blank.
    if digits.is_empty() || rest.first().is_some_and(|c| !c.is_ascii_whitespace()) {
        return None;
    }
    digits.iter().try_fold(0_u64, |n, c| n.checked_mul(10)?.checked_add(u64::from(c - b'0')))
}

/// A number with a point, like `0.25`. Not more than six digits after the point count.
pub fn decimal(text: &[u8]) -> Option<f64> {
    let text = text.trim_ascii();
    let (whole, part) = match text.iter().position(|&c| c == b'.') {
        Some(at) => (text.get(..at)?, text.get(at + 1..)?),
        None => (text, &b"0"[..]),
    };
    let part = part.get(..6).unwrap_or(part);
    let scale = 10_u32.pow(u32::try_from(part.len()).ok()?);
    Some(number(whole)? as f64 + number(part)? as f64 / f64::from(scale))
}

fn lines(file: &[u8]) -> impl Iterator<Item = &[u8]> {
    file.split(|&c| c == b'\n')
}

/// The words of a line.
pub fn words(line: &[u8]) -> impl Iterator<Item = &[u8]> {
    line.split(u8::is_ascii_whitespace).filter(|w| !w.is_empty())
}

/// The number behind `key` in files of the form `key 123` or `Key: 123 kB`.
pub fn keyed(file: &[u8], key: &str) -> Option<u64> {
    lines(file).find_map(|line| {
        let rest = line.strip_prefix(key.as_bytes())?;
        let rest = rest.strip_prefix(b":").unwrap_or(rest);
        rest.first().filter(|c| c.is_ascii_whitespace())?;
        number(rest)
    })
}

/// Time the processors spent, in ticks since the start of the machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuTime {
    /// All of it.
    pub total: u64,
    /// Doing something.
    pub busy: u64,
    /// Idle, but a disk was awaited.
    pub iowait: u64,
    /// Taken by other machines on the same host.
    pub steal: u64,
}

/// The first line of `/proc/stat`.
pub fn cpu_time(stat: &[u8]) -> Option<CpuTime> {
    let line = lines(stat).next()?.strip_prefix(b"cpu ")?;
    let mut numbers = words(line).map(|w| number(w).unwrap_or(0));
    let mut next = || numbers.next().unwrap_or(0);
    let [user, nice, system, idle, iowait, irq, softirq, steal] = std::array::from_fn(|_| next());
    let busy = [user, nice, system, irq, softirq, steal].iter().fold(0_u64, |sum, n| sum.saturating_add(*n));
    let total = busy.saturating_add(idle).saturating_add(iowait);
    // gVisor shows nothing but zeros. That is "unknown", not "idle".
    (total > 0).then_some(CpuTime { total, busy, iowait, steal })
}

/// Processors listed in `/proc/stat`.
pub fn cpu_count(stat: &[u8]) -> Option<u64> {
    let n = lines(stat).filter(|l| l.strip_prefix(b"cpu").and_then(<[u8]>::first).is_some_and(u8::is_ascii_digit)).count();
    (n > 0).then_some(n as u64)
}

/// Processors in a list like `0-3,8,10-11`.
pub fn cpu_list(list: &[u8]) -> Option<u64> {
    let mut count = 0_u64;
    for part in list.trim_ascii().split(|&c| c == b',') {
        let mut ends = part.splitn(2, |&c| c == b'-');
        let first = number(ends.next()?)?;
        let last = ends.next().map_or(Some(first), number)?;
        count = count.checked_add(last.checked_sub(first)?.checked_add(1)?)?;
    }
    (1..=65536).contains(&count).then_some(count)
}

/// The limit in `cpu.max` (`50000 100000` is half a processor). `None` for no limit.
pub fn cpu_max(file: &[u8]) -> Option<f64> {
    let mut parts = words(file);
    let quota = number(parts.next()?)?;
    let period = parts.next().map_or(Some(100_000), number)?;
    cpu_share(quota, period)
}

/// Processors for a quota per period.
pub fn cpu_share(quota: u64, period: u64) -> Option<f64> {
    (quota > 0 && period > 0).then(|| quota as f64 / period as f64)
}

/// Share of the last 10 seconds in which something had to wait: the `some` line of a pressure file.
pub fn pressure(file: &[u8]) -> Option<f64> {
    let some = lines(file).find_map(|l| l.strip_prefix(b"some "))?;
    words(some).find_map(|w| w.strip_prefix(b"avg10=")).and_then(decimal)
}

/// Bytes received and sent over all interfaces but the loopback, from `/proc/net/dev`.
pub fn network(file: &[u8]) -> Option<(u64, u64)> {
    let mut sums = None;
    for line in lines(file) {
        // The name comes first and may be glued to the first number: "eth0:123".
        let Some(colon) = line.iter().position(|&c| c == b':') else { continue };
        let (Some(name), Some(counters)) = (line.get(..colon), line.get(colon + 1..)) else { continue };
        let mut counters = words(counters).map(number);
        let (Some(Some(received)), Some(Some(sent))) = (counters.next(), counters.nth(7)) else { continue };
        let (r, s) = sums.unwrap_or((0_u64, 0_u64));
        sums = Some(if name.trim_ascii() == b"lo" { (r, s) } else { (r.saturating_add(received), s.saturating_add(sent)) });
    }
    sums
}

/// TCP segments sent, and sent again, from `/proc/net/snmp`.
pub fn segments(file: &[u8]) -> Option<(u64, u64)> {
    let mut tcp = lines(file).filter_map(|l| l.strip_prefix(b"Tcp:"));
    let (names, values) = (tcp.next()?, tcp.next()?);
    let value = |wanted: &[u8]| {
        let place = words(names).position(|n| n == wanted)?;
        number(words(values).nth(place)?)
    };
    Some((value(b"OutSegs")?, value(b"RetransSegs")?))
}

/// Bytes read and written on whole, real disks, from `/proc/diskstats`.
pub fn disk_traffic(file: &[u8]) -> Option<(u64, u64)> {
    const SECTOR: u64 = 512;
    let mut disks: Vec<&[u8]> = Vec::new();
    let mut sums = None;
    for line in lines(file) {
        let mut parts = words(line).skip(2);
        let Some(name) = parts.next() else { continue };
        // Layers above a disk would count the same bytes again.
        let layer = [&b"loop"[..], b"ram", b"zram", b"dm-", b"md", b"sr", b"fd", b"nbd"].iter().any(|p| name.starts_with(p));
        let partition = disks.iter().any(|d| {
            name.strip_prefix(*d).is_some_and(|rest| {
                let rest = if d.last().is_some_and(u8::is_ascii_digit) { rest.strip_prefix(b"p").unwrap_or(b"") } else { rest };
                !rest.is_empty() && rest.iter().all(u8::is_ascii_digit)
            })
        });
        let mut counters = parts.map(number);
        let (Some(Some(read)), Some(Some(written))) = (counters.nth(2), counters.nth(3)) else { continue };
        if layer || partition {
            continue;
        }
        if disks.len() < 64 {
            disks.push(name);
        }
        let (r, w) = sums.unwrap_or((0_u64, 0_u64));
        sums = Some((r.saturating_add(read.saturating_mul(SECTOR)), w.saturating_add(written.saturating_mul(SECTOR))));
    }
    sums
}

/// Bytes read and written by a control group, from its `io.stat`.
///
/// A disk made of other disks shows up together with them, so the same bytes
/// can be listed twice. That is noticed when one entry is as large as all others together.
pub fn group_traffic(file: &[u8]) -> Option<(u64, u64)> {
    let (mut all, mut largest) = ([0_u64; 2], [0_u64; 2]);
    let mut seen = false;
    for line in lines(file) {
        for (i, key) in [&b"rbytes="[..], b"wbytes="].iter().enumerate() {
            let Some(n) = words(line).find_map(|w| w.strip_prefix(*key)).and_then(number) else { continue };
            seen = true;
            if let (Some(sum), Some(top)) = (all.get_mut(i), largest.get_mut(i)) {
                *sum = sum.saturating_add(n);
                *top = n.max(*top);
            }
        }
    }
    let [read, written] = [(all[0], largest[0]), (all[1], largest[1])].map(|(all, top)| {
        let others = all - top;
        if others > 0 && others.abs_diff(top) <= top / 100 { top } else { all }
    });
    seen.then_some((read, written))
}

/// Open files and how many the system allows, from `/proc/sys/fs/file-nr`.
pub fn open_files(file: &[u8]) -> Option<(u64, u64)> {
    let mut parts = words(file).map(number);
    let used = parts.next()??;
    let most = parts.nth(1)??;
    (most > 0).then_some((used, most))
}

/// One process, from `/proc/<pid>/stat`.
#[derive(Debug, PartialEq, Eq)]
pub struct Process<'a> {
    /// Its name as it chose it: up to 15 bytes, any bytes.
    pub name: &'a [u8],
    /// Dead, but nobody has asked for its exit code.
    pub zombie: bool,
    /// A thread of the kernel, not a program.
    pub of_kernel: bool,
    /// Processor time in ticks.
    pub ticks: u64,
    /// When it started, in ticks after the machine did.
    pub started: u64,
    /// Memory in pages.
    pub pages: u64,
    /// Killed or ending, even if it still has its memory.
    pub leaving: bool,
}

/// Reads `/proc/<pid>/stat`. The name may contain blanks, brackets and line ends,
/// so everything is counted from the last closing bracket.
pub fn process(stat: &[u8]) -> Option<Process<'_>> {
    const KERNEL_THREAD: u64 = 0x0020_0000;
    const EXITING_OR_SIGNALED: u64 = 0x404;
    const KILL: u64 = 1 << 8; // signal 9
    let open = stat.iter().position(|&c| c == b'(')?;
    let close = stat.iter().rposition(|&c| c == b')')?;
    let name = stat.get(open + 1..close)?;
    let mut fields = words(stat.get(close + 1..)?);
    let state = fields.next()?;
    // Counted from "state", which is field 3 in proc(5).
    let mut field = |skip: usize| fields.nth(skip).and_then(number);
    let flags = field(5)?; // 9
    let user = field(4)?; // 14
    let system = field(0)?; // 15
    let started = field(6)?; // 22
    let pages = field(1)?; // 24
    let waiting = field(6).unwrap_or(0); // 31, signals that it has not looked at yet
    let leaving = flags & EXITING_OR_SIGNALED != 0 || waiting & KILL != 0;
    Some(Process {
        name,
        zombie: matches!(state, b"Z" | b"X"),
        of_kernel: flags & KERNEL_THREAD != 0,
        ticks: user.saturating_add(system),
        started,
        pages,
        leaving,
    })
}

/// One line of `/proc/self/mountinfo`.
#[derive(Debug, PartialEq, Eq)]
pub struct Mount<'a> {
    /// Device as `major:minor`.
    pub device: &'a [u8],
    /// Where it is, with `\040` and the like turned back.
    pub at: Vec<u8>,
    /// Whether it can be written.
    pub writable: bool,
    /// Type of the file system.
    pub kind: &'a [u8],
}

/// The mounts in `/proc/self/mountinfo`, broken lines left out.
pub fn mounts(file: &[u8]) -> impl Iterator<Item = Mount<'_>> {
    lines(file).filter_map(|line| {
        let mut parts = words(line);
        let device = parts.nth(2)?;
        let at = unescape(parts.nth(1)?);
        let options = parts.next()?;
        // Any number of optional fields, then a dash.
        let kind = parts.by_ref().skip_while(|&w| w != b"-").nth(1)?;
        let of_disk = parts.nth(1).unwrap_or(b"rw");
        let read_only = |o: &[u8]| o.split(|&c| c == b',').any(|w| w == b"ro");
        Some(Mount { device, at, writable: !read_only(options) && !read_only(of_disk), kind })
    })
}

fn unescape(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut rest = raw;
    while let Some((&c, after)) = rest.split_first() {
        rest = after;
        if c == b'\\'
            && let Some((digits, after)) = after.split_first_chunk::<3>()
            && digits.iter().all(|d| (b'0'..=b'7').contains(d))
        {
            out.push(digits.iter().fold(0_u8, |n, d| n.wrapping_mul(8).wrapping_add(d - b'0')));
            rest = after;
        } else {
            out.push(c);
        }
    }
    out
}

/// The number of this container, as `docker ps` shows it. Docker and Podman keep `/etc/hostname`, `/etc/hosts`
/// and `/etc/resolv.conf` of a container in a folder that is named after it, and mount them from there.
pub fn container_id(mountinfo: &[u8]) -> Option<String> {
    let theirs = [&b"/etc/hostname"[..], b"/etc/hosts", b"/etc/resolv.conf"];
    lines(mountinfo).find_map(|line| {
        let mut parts = words(line);
        let from = parts.nth(3)?;
        if !theirs.contains(&parts.next()?) {
            return None;
        }
        let id = from.split(|&c| c == b'/').find(|p| p.len() == 64 && p.iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')))?;
        id.get(..12).map(|id| String::from_utf8_lossy(id).into_owned())
    })
}

/// The path of this process in cgroup v2, from `/proc/self/cgroup`.
pub fn own_group(file: &[u8]) -> Option<&[u8]> {
    lines(file).find_map(|l| l.strip_prefix(b"0::"))
}

/// The name of the system in `/etc/os-release`.
pub fn system_name(file: &[u8]) -> Option<&[u8]> {
    let value = |key: &[u8]| lines(file).find_map(|l| l.strip_prefix(key));
    let name = value(b"PRETTY_NAME=").or_else(|| value(b"NAME="))?.trim_ascii();
    let name = name.strip_prefix(b"\"").and_then(|n| n.strip_suffix(b"\"")).unwrap_or(name);
    (!name.is_empty()).then_some(name)
}

/// The victim in a line of the kernel's log: `Out of memory: Killed process 71 (python3) …`.
/// Lines that a program wrote into that log are not believed.
pub fn victim(record: &[u8]) -> Option<&[u8]> {
    let level = record.iter().position(|&c| c == b',').and_then(|end| number(record.get(..end)?))?;
    if level >= 8 {
        return None; // 0 to 7 is the kernel itself, everything above comes from programs
    }
    let mark = b"Killed process ";
    let at = record.windows(mark.len()).position(|w| w == mark)? + mark.len();
    let rest = record.get(at..)?;
    let open = rest.iter().position(|&c| c == b'(')?;
    let line_end = rest.iter().position(|&c| c == b'\n').unwrap_or(rest.len());
    let rest = rest.get(open + 1..line_end)?;
    // ") total-vm:" or, in some versions, "), UID".
    let close = rest.windows(2).position(|w| w == b") " || w == b"),").or_else(|| rest.iter().rposition(|&c| c == b')'))?;
    rest.get(..close).filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_strict() {
        assert_eq!([number(b"0"), number(b"  42\n"), number(b"7 kB"), number(b"18446744073709551615")], [Some(0), Some(42), Some(7), Some(u64::MAX)]);
        for bad in [&b""[..], b" ", b"-1", b"+1", b"max", b"12abc", b"0x10", b"18446744073709551616", b"99999999999999999999999999", b"\xff"] {
            assert_eq!(number(bad), None, "{bad:?}");
        }
        assert_eq!([decimal(b"0.25"), decimal(b"3"), decimal(b"12.3456789"), decimal(b"100.00")], [Some(0.25), Some(3.0), Some(12.345_678), Some(100.0)]);
        assert_eq!([decimal(b""), decimal(b"."), decimal(b"-0.1"), decimal(b"nan"), decimal(b"1.2.3")], [None; 5]);
    }

    #[test]
    fn cpu() {
        let stat = b"cpu  59 0 63 368 42 0 17 5 9 9\ncpu0 1 2 3\ncpu1 1 2 3\nintr 5\nbtime 1798124579\n";
        assert_eq!(cpu_time(stat), Some(CpuTime { total: 554, busy: 144, iowait: 42, steal: 5 }));
        assert_eq!((cpu_count(stat), keyed(stat, "btime")), (Some(2), Some(1_798_124_579)));
        assert_eq!(cpu_time(b"cpu  0 0 0 0 0 0 0 0 0 0\n"), None);
        assert_eq!(cpu_time(b"cpu  10 0 10 80\n").unwrap().total, 100); // kernels of long ago
        assert_eq!(cpu_time(b"cpu  -5 99999999999999999999 1 1\n").unwrap().total, 2);
        assert_eq!(cpu_time(b"cpu  18446744073709551615 18446744073709551615 1 1\n").unwrap().total, u64::MAX);
        assert_eq!((cpu_list(b"0-47\n"), cpu_list(b"0,2-3,9"), cpu_list(b"5")), (Some(48), Some(4), Some(1)));
        assert_eq!((cpu_list(b""), cpu_list(b"3-1"), cpu_list(b"0-99999999"), cpu_list(b"a-b")), (None, None, None, None));
        assert_eq!((cpu_max(b"100000 100000\n"), cpu_max(b"25000 100000"), cpu_max(b"50000")), (Some(1.0), Some(0.25), Some(0.5)));
        assert_eq!((cpu_max(b"max 100000\n"), cpu_max(b""), cpu_max(b"5 0"), cpu_max(b"0 5")), (None, None, None, None));
    }

    #[test]
    fn keyed_files() {
        let mem = b"MemTotal:         484392 kB\nMemFree:          329984 kB\nMemAvailable:     423280 kB\n";
        assert_eq!((keyed(mem, "MemTotal"), keyed(mem, "Mem"), keyed(mem, "Swap")), (Some(484_392), None, None));
        let events = b"low 0\noom 2\noom_kill 1\noom_group_kill 7\n";
        assert_eq!((keyed(events, "oom_kill"), keyed(events, "oom_group_kill")), (Some(1), Some(7)));
        assert_eq!(keyed(b"oom_kill -3\n", "oom_kill"), None);
    }

    #[test]
    fn pressure_files() {
        assert_eq!(pressure(b"some avg10=12.50 avg60=0.00 avg300=0.00 total=5660\nfull avg10=99.00 avg60=0 avg300=0 total=1\n"), Some(12.5));
        assert_eq!((pressure(b"full avg10=99.00\n"), pressure(b""), pressure(b"some avg60=1.0\n")), (None, None, None));
    }

    #[test]
    fn network_files() {
        let dev = b"Inter-|   Receive        |  Transmit\n face |bytes    packets errs|bytes\n    lo: 900 1 0 0 0 0 0 0 900 1 0 0 0 0 0 0\n  eth0:100 1 0 0 0 0 0 0 50 1 0 0 0 0 0 0\n eth1: 10 1 0 0 0 0 0 0 5 1 0 0 0 0 0 0\n";
        assert_eq!(network(dev), Some((110, 55)));
        assert_eq!(network(b"lo: 900 1 0 0 0 0 0 0 900 1\n"), Some((0, 0)));
        assert_eq!((network(b""), network(b"eth0: 5\n"), network(b"eth0: -1 0 0 0 0 0 0 0 5\n")), (None, None, None));
        let snmp = b"Ip: Forwarding\nIp: 2\nTcp: RtoMin OutSegs RetransSegs\nTcp: 200 1000 13\nUdp: x\n";
        assert_eq!(segments(snmp), Some((1000, 13)));
        assert_eq!((segments(b"Tcp: OutSegs\n"), segments(b"Tcp: OutSegs RetransSegs\nTcp: 5\n")), (None, None));
    }

    #[test]
    fn disks_are_counted_once() {
        let stats = b"   7       0 loop0 1 0 1000 0 1 0 1000 0 0 0 0\n 254       0 vda 8398 0 100 7617 2140 0 50 626 0 528 8246\n 254 1 vda1 1 0 100 0 1 0 50 0 0 0 0\n 259 0 nvme0n1 1 0 10 0 1 0 10 0 0 0 0\n 259 1 nvme0n1p1 1 0 10 0 1 0 10 0 0 0 0\n 253 0 dm-0 1 0 100 0 1 0 50 0 0 0 0\n";
        assert_eq!(disk_traffic(stats), Some((110 * 512, 60 * 512)));
        assert_eq!((disk_traffic(b""), disk_traffic(b"254 0 vda 1 2\n")), (None, None));
        // Daytona, 2026-12-24: 252:0 is made of the five others.
        let io = b"8:16 rbytes=49152 wbytes=0 rios=5\n8:32 rbytes=28672 wbytes=4096\n8:64 rbytes=86016 wbytes=0\n8:80 rbytes=176128 wbytes=4096\n8:48 rbytes=90112 wbytes=8192\n252:0 rbytes=430080 wbytes=16384\n";
        assert_eq!(group_traffic(io), Some((430_080, 16384)));
        assert_eq!(group_traffic(b"8:0 rbytes=100 wbytes=5\n8:16 rbytes=30 wbytes=0\n7:7 \n"), Some((130, 5)));
        assert_eq!((group_traffic(b""), group_traffic(b"7:7 \n")), (None, None));
    }

    #[test]
    fn processes_with_wicked_names() {
        let rest = " S 0 1 1 0 -1 4194560 9184 24264 0 0 14 33 6 8 20 0 24 0 200299964 1407541248 13248 18446744073709551615 1 2";
        let line = format!("1 (daytona){rest}");
        let p = process(line.as_bytes()).unwrap();
        assert_eq!((p.name, p.zombie, p.of_kernel, p.ticks, p.started, p.pages), (&b"daytona"[..], false, false, 47, 200_299_964, 13248));
        for name in ["", ")", "a) Z 1 (b", "x\n2 (y)", "((((", " "] {
            let line = format!("77 ({name}){rest}");
            assert_eq!(process(line.as_bytes()).unwrap().name, name.as_bytes(), "{name:?}");
        }
        assert!(process(b"5 (sh) Z 1 5 5 0 -1 2097152 0 0 0 0 0 0 0 0 20 0 1 0 1 0 0 0").unwrap().zombie);
        assert!(process(b"2 (kthreadd) S 0 0 0 0 -1 2129984 0 0 0 0 0 5 0 0 20 0 1 0 0 0 0 0").unwrap().of_kernel);
        for bad in [&b""[..], b"1", b"1 (x", b"1 x)", b")(", b"1 (x)", b"1 (x) S", b"1 (x) S 0 1 1 0 -1"] {
            assert_eq!(process(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn mount_lines() {
        let file = b"24 1 254:0 / / rw,relatime shared:1 - ext4 /dev/root rw,discard\n30 24 0:25 / /my\\040disk\\134x ro,nosuid - tmpfs tmpfs rw,size=5\n31 24 0:26 / /ro rw - squashfs /dev/loop0 ro\nbroken\n32 24 0:5 / /x rw\n";
        let all: Vec<_> = mounts(file).collect();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0], Mount { device: b"254:0", at: b"/".to_vec(), writable: true, kind: b"ext4" });
        assert_eq!((all[1].at.as_slice(), all[1].writable, all[1].kind), (&b"/my disk\\x"[..], false, &b"tmpfs"[..]));
        assert!(!all[2].writable);
        assert_eq!(unescape(b"\\04"), b"\\04");
        assert_eq!(unescape(b"\\777\\999"), b"\xff\\999");
    }

    #[test]
    fn odds_and_ends() {
        assert_eq!(own_group(b"12:cpu:/x\n0::/user\n"), Some(&b"/user"[..]));
        assert_eq!(system_name(b"NAME=\"Debian\"\nPRETTY_NAME=\"Debian GNU/Linux 12 (bookworm)\"\n"), Some(&b"Debian GNU/Linux 12 (bookworm)"[..]));
        assert_eq!((system_name(b"PRETTY_NAME=\n"), system_name(b"ID=x\n"), system_name(b"NAME=Alpine\n")), (None, None, Some(&b"Alpine"[..])));
        assert_eq!(open_files(b"11936\t0\t9223372036854775807\n"), Some((11936, 9_223_372_036_854_775_807)));
        assert_eq!((open_files(b"5 0 0"), open_files(b"5")), (None, None));
        let line = b"3,812,5160099,-;Out of memory: Killed process 71 (python3) total-vm:1kB, anon-rss:2kB\n SUBSYSTEM=x\n";
        assert_eq!(victim(line), Some(&b"python3"[..]));
        assert_eq!(victim(b"6,1,1,-;Memory cgroup out of memory: Killed process 9 (a) b (c) total-vm:1kB"), Some(&b"a"[..]));
        assert_eq!(victim(b"12,812,5160099,-;Out of memory: Killed process 71 (innocent) total-vm:1kB"), None);
        assert_eq!((victim(b"6,1,1,-;eth0: link up"), victim(b"3,1,1,-;Killed process "), victim(b"")), (None, None, None));
    }

    /// Cuts, doubles, floods and garbles real files, and only asks that nothing panics or hangs.
    #[test]
    fn hostile_files_do_no_harm() {
        let mut dice = crate::testing::Dice::new(20_261_224);
        let real = crate::testing::captured_files();
        assert!(real.len() > 40, "the captured files are missing");
        for round in 0..40_000_u32 {
            let mut file = real[dice.below(real.len())].clone();
            dice.spoil(&mut file);
            feed_all(&file);
            if round % 20 == 0 {
                feed_all(&dice.bytes(300));
            }
        }
        for huge in [vec![b'9'; 300_000], b"1 ".repeat(100_000), b"\n".repeat(200_000), b"a:".repeat(100_000), b"(".repeat(200_000), b"-,".repeat(100_000)] {
            feed_all(&huge);
        }
    }

    fn feed_all(file: &[u8]) {
        let _ = (number(file), decimal(file), keyed(file, "oom_kill"), keyed(file, "MemTotal"), cpu_time(file), cpu_count(file), cpu_list(file), cpu_max(file));
        let _ = (pressure(file), network(file), segments(file), disk_traffic(file), group_traffic(file), open_files(file), process(file));
        let _ = (own_group(file), system_name(file), victim(file), mounts(file).count());
    }
}
