//! Takes samples: reads the counters, compares them with the time before, and notices events.

use crate::files::Files;
use crate::keeper::Memo;
use crate::kernel::{self, CpuTime};
use crate::limits::{Level, Limits, Memory, Stated};
use crate::net::Timing;
use crate::sample::{Event, Numbers, Sample, Top};
use crate::sys::{self, Room};
use crate::text;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;

/// What Node.js calls its first thread, and so the whole process. Nobody would know what is meant.
const NAMELESS: &str = "MainThread";
/// Processes looked at in one sample. Somebody who starts more than that has other worries than which one is the largest.
const MOST_PROCESSES: usize = 2000;
/// Mounts asked for their room in one sample.
const MOST_DISKS: usize = 24;
/// Disks smaller than this are of no interest: `/run/lock` and the like.
const SMALLEST_DISK: u64 = 16 << 20;
/// File systems that answer from this machine. A dead network or user space file system could block the question for ever.
const LOCAL_DISKS: [&[u8]; 14] =
    [b"ext4", b"xfs", b"btrfs", b"overlay", b"tmpfs", b"ext3", b"ext2", b"f2fs", b"zfs", b"bcachefs", b"vfat", b"exfat", b"aufs", b"jfs"];

/// Counters at the time of the last sample.
#[derive(Default)]
struct Counters {
    at: Duration,
    cpu: Option<CpuTime>,
    group_cpu: Option<u64>,
    held_back: Option<(u64, u64)>,
    disk: Option<(u64, u64)>,
    network: Option<(u64, u64)>,
    segments: Option<(u64, u64)>,
    processes: Vec<Known>,
}

/// A process seen before. The start time tells it from a later one with the same number.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Known {
    pid: u32,
    started: u64,
    ticks: u64,
    pages: u64,
}

/// A sample and what was noticed while it was taken.
pub struct Taken {
    /// The sample.
    pub sample: Sample,
    /// What happened since the one before.
    pub events: Vec<Event>,
    /// No memory was left, so the sample holds nothing but that.
    pub full: bool,
}

/// Takes samples of this sandbox.
pub struct Collector {
    files: Files,
    limits: Limits,
    /// For quick looks at the memory between two samples.
    level: Option<Level>,
    /// Asks a folder for its room; replaced in tests.
    room: fn(&Path) -> Option<Room>,
    before: Option<Counters>,
    kills: Option<u64>,
    /// Kills that the server knows about.
    confirmed: Option<u64>,
    /// How many of the kills since then were agents before this one.
    agents: u64,
    /// For the next agent, if this one is killed.
    memo: Memo,
    /// The largest process of the last sample, the first suspect when something was killed.
    largest: Option<(Known, String)>,
    /// Names of victims read from the kernel's log since the last sample.
    victims: Vec<String>,
    full_disks: Vec<Vec<u8>>,
    own_pid: u32,
}

fn room_of_folder(path: &Path) -> Option<Room> {
    // Files mounted one by one, like /etc/hosts in a container, belong to the machine's disk.
    if !std::fs::metadata(path).ok()?.is_dir() {
        return None;
    }
    sys::room(path.as_os_str().as_bytes())
}

impl Collector {
    /// A collector for the files below `root`, which is `/` outside of tests.
    pub fn new(root: &Path, stated: Stated) -> Self {
        let mut files = Files::below(root);
        let limits = Limits::find(&mut files, stated);
        let gauge = limits.gauge(&mut files);
        files.watch_memory(gauge);
        let level = limits.level(&files);
        let mut new = Self {
            files,
            limits,
            level,
            room: room_of_folder,
            before: None,
            kills: None,
            confirmed: None,
            agents: 0,
            memo: Memo::default(),
            largest: None,
            victims: Vec::new(),
            full_disks: Vec::new(),
            own_pid: std::process::id(),
        };
        // Whatever is killed from now on has happened under its eyes, even before the first sample.
        new.kills = new.kill_count();
        new.confirmed = new.kills;
        new
    }

    /// Goes on where an agent before this one ended, and notes for the next one what it has to know.
    pub fn remember(&mut self, memo: Memo) {
        let (kills, suspect) = memo.read();
        self.memo = memo;
        self.agents = memo.deaths();
        self.kills = kills.or(self.kills);
        self.confirmed = self.kills;
        self.largest = suspect.map(|s| (Known { pid: s.pid, started: s.started, ticks: 0, pages: 0 }, s.name));
    }

    /// The server has taken every event so far. Until then the next agent would have to tell of them again.
    pub fn confirm(&mut self) {
        self.confirmed = self.kills;
        self.memo.forget_deaths();
        self.note();
    }

    /// Notes for the next agent who is the largest now. As long as a kill is not confirmed, the suspect stays.
    fn note(&self) {
        if self.kills == self.confirmed {
            self.memo.write(self.kills, self.largest.as_ref().map(|(known, name)| (known.pid, known.started, name.as_str())));
        }
    }

    /// The files it reads.
    pub fn files(&mut self) -> &mut Files {
        &mut self.files
    }

    /// Memory in use, and nothing else. Opens no file and needs no memory. `enough`: see [`Level::used`].
    pub fn look(&mut self, enough: u64) -> Option<u64> {
        self.level.as_mut()?.used(enough)
    }

    /// The limits it found.
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Processors and memory of the sandbox.
    pub fn size(&mut self) -> (Option<f64>, Memory) {
        (self.limits.cores(&mut self.files), self.limits.memory(&mut self.files))
    }

    /// Forgets all counters: after a restore nothing may be compared with the time before.
    pub fn forget(&mut self) {
        self.before = None;
        self.largest = None;
        self.victims.clear();
        self.files.watch_memory(None);
        self.limits = Limits::find(&mut self.files, self.limits.stated());
        let gauge = self.limits.gauge(&mut self.files);
        self.files.watch_memory(gauge);
        self.kills = self.kill_count();
    }

    /// Remembers a victim named in the kernel's log until its kill is counted.
    pub fn victim(&mut self, name: &[u8]) {
        if self.victims.len() < 8 {
            self.victims.push(text::clean(name));
        }
    }

    /// Whether something was killed for memory since the last sample. Costs no memory.
    pub fn has_new_kills(&mut self) -> bool {
        let now = self.files.kills();
        // The counter of a whole machine is another one, with other numbers. Then a look does no harm.
        !self.limits.contained() || since(now, self.kills).is_none_or(|n| n > 0)
    }

    fn kill_count(&mut self) -> Option<u64> {
        self.files.read(&self.limits.kill_counter()).and_then(|f| kernel::keyed(f, "oom_kill"))
    }

    /// Takes a sample. `now` is the steady clock, `time` the time of day in seconds.
    pub fn sample(&mut self, now: Duration, time: i64, timing: &Timing) -> Taken {
        self.files.ask_again();
        let mut events = Vec::new();
        let mut sample = Sample { time, ..Sample::default() };
        let mut next = Counters { at: now, ..Counters::default() };
        let before = self.before.take().unwrap_or_default();
        // Less than a tenth of a second is too short for a rate.
        let past = now.saturating_sub(before.at).as_secs_f64();
        let past = (before.at > Duration::ZERO && past >= 0.1).then_some(past);

        let n = &mut sample.numbers;
        self.processor(n, &before, &mut next, past);
        self.memory(n);
        self.traffic(n, &before, &mut next, past);
        (n.dns, n.tcp, n.tls, n.push) = (timing.dns, timing.tcp, timing.tls, timing.push);
        self.disks(&mut sample, &mut events);
        let old_largest = self.largest.take();
        self.processes(&mut sample, &before.processes, &mut next, past);
        if !self.files.allowed() {
            // Memory ran out on the way, so half of this is missing. What was known before stays, also who was the
            // largest: probably the next to be killed.
            (self.before, self.largest) = ((before.at > Duration::ZERO).then_some(before), old_largest);
            return Taken { sample: self.only_memory(time), events, full: true };
        }
        self.kills(time, old_largest, &next.processes, &mut events);
        self.before = Some(next);
        self.note();
        Taken { sample, events, full: false }
    }

    /// What can be told without opening a file.
    fn only_memory(&mut self, time: i64) -> Sample {
        let mut sample = Sample { time, ..Sample::default() };
        if let Some((used, total)) = self.files.full() {
            sample.numbers.memory_used = Some(used as f64);
            sample.numbers.memory_total = Some(self.limits.stated().memory.unwrap_or(total) as f64);
        }
        sample
    }

    fn processor(&mut self, n: &mut Numbers, before: &Counters, next: &mut Counters, past: Option<f64>) {
        let (files, limits) = (&mut self.files, &self.limits);
        let own = limits.owns_machine(files);
        n.cores = limits.cores(files).filter(|&c| c > 0.0);
        next.group_cpu = limits.group_cpu_time(files);
        next.held_back = limits.held_back(files);
        let stat = files.read("/proc/stat");
        next.cpu = stat.and_then(kernel::cpu_time).filter(|_| own);
        let processors = stat.and_then(kernel::cpu_count).unwrap_or(1) as f64;
        if own {
            n.load = files.read("/proc/loadavg").and_then(|l| kernel::words(l).next()).and_then(kernel::decimal);
            n.open_files = files.read("/proc/sys/fs/file-nr").and_then(kernel::open_files).map(|(used, most)| share(used, most));
        }
        let pressure = |files: &mut Files, what: &str, group: Option<&str>| {
            let path = group.map_or_else(|| format!("/proc/pressure/{what}"), |g| format!("{g}/{what}.pressure"));
            files.read(&path).and_then(kernel::pressure)
        };
        if own || limits.group().is_some() {
            n.pressure_cpu = pressure(files, "cpu", limits.group());
            n.pressure_memory = pressure(files, "memory", limits.group());
            n.pressure_disk = pressure(files, "io", limits.group());
        }

        let machine = next.cpu.zip(before.cpu).filter(|_| past.is_some()).and_then(|(new, old)| {
            let total = new.total.checked_sub(old.total).filter(|&t| t > 0)?;
            Some((new, old, total))
        });
        if let Some((new, old, total)) = machine {
            n.steal = new.steal.checked_sub(old.steal).map(|d| share(d, total));
            n.iowait = new.iowait.checked_sub(old.iowait).map(|d| share(d, total));
        }
        // Processors in use, on average since the last sample.
        let used = if limits.contained() {
            since(next.group_cpu, before.group_cpu).zip(past).map(|(us, past)| us as f64 / 1e6 / past)
        } else {
            machine.and_then(|(new, old, total)| Some(share(new.busy.checked_sub(old.busy)?, total) / 100.0 * processors))
        };
        n.cpu = used.zip(n.cores).map(|(used, cores)| (100.0 * used / cores).min(100.0));
        n.held_back = next.held_back.zip(before.held_back).and_then(|((held, periods), (held_before, periods_before))| {
            let periods = periods.checked_sub(periods_before).filter(|&p| p > 0)?;
            Some(share(held.checked_sub(held_before)?, periods))
        });
    }

    fn memory(&mut self, n: &mut Numbers) {
        let memory = self.limits.memory(&mut self.files);
        n.memory_used = memory.used.map(|b| b as f64);
        n.memory_total = memory.total.filter(|&b| b > 0).map(|b| b as f64);
        n.swap_used = memory.swap.map(|b| b as f64);
    }

    fn traffic(&mut self, n: &mut Numbers, before: &Counters, next: &mut Counters, past: Option<f64>) {
        let files = &mut self.files;
        next.disk = match self.limits.group() {
            Some(group) => files.read(&format!("{group}/io.stat")).and_then(kernel::group_traffic),
            None if self.limits.contained() => None,
            None => files.read("/proc/diskstats").and_then(kernel::disk_traffic),
        };
        next.network = files.read("/proc/net/dev").and_then(kernel::network);
        next.segments = files.read("/proc/net/snmp").and_then(kernel::segments);
        let rates = |new: Option<(u64, u64)>, old: Option<(u64, u64)>| {
            let rate = |new: Option<u64>, old: Option<u64>| since(new, old).zip(past).map(|(bytes, past)| bytes as f64 / past);
            (rate(new.map(|p| p.0), old.map(|p| p.0)), rate(new.map(|p| p.1), old.map(|p| p.1)))
        };
        (n.disk_read, n.disk_written) = rates(next.disk, before.disk);
        (n.received, n.sent) = rates(next.network, before.network);
        n.resent = next.segments.zip(before.segments).and_then(|((sent, again), (sent_before, again_before))| {
            let (sent, again) = (sent.checked_sub(sent_before)?, again.checked_sub(again_before)?);
            (sent + again > 0).then(|| share(again, sent + again))
        });
    }

    /// Finds the fullest writable disk, and those that have just become full.
    fn disks(&mut self, sample: &mut Sample, events: &mut Vec<Event>) {
        let Some(list) = self.files.read_up_to("/proc/self/mountinfo", 256 * 1024) else { return };
        let mut mounts: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let mut machines_disk: Vec<Vec<u8>> = Vec::new();
        for mount in kernel::mounts(list) {
            if [&b"/etc/hosts"[..], b"/etc/hostname", b"/etc/resolv.conf"].contains(&mount.at.as_slice()) {
                machines_disk.push(mount.device.to_vec());
            }
            // What was mounted later hides what was there before.
            mounts.retain(|(at, _)| *at != mount.at);
            let hidden = [&b"/proc"[..], b"/sys", b"/etc", b"/run/credentials"].iter().any(|top| is_below(&mount.at, top));
            let device_folder = is_below(&mount.at, b"/dev") && mount.at != b"/dev/shm";
            let usual = LOCAL_DISKS.contains(&mount.kind) && !hidden && !device_folder;
            if mount.writable && (usual || mount.at == b"/") && mounts.len() < 1000 {
                mounts.push((mount.at, mount.device.to_vec()));
            }
        }
        let mut seen: Vec<Vec<u8>> = Vec::new();
        let mut fullest: Option<(f64, Room, Vec<u8>)> = None;
        mounts.sort_by_key(|(at, _)| at != b"/");
        for (at, device) in mounts {
            // One disk can be mounted in many places. In a container, the disk that also holds /etc/hosts is the machine's.
            if seen.contains(&device) || (at != b"/" && self.limits.contained() && machines_disk.contains(&device)) {
                continue;
            }
            if seen.len() >= MOST_DISKS {
                break;
            }
            seen.push(device);
            let place = std::ffi::OsStr::from_bytes(at.get(1..).unwrap_or_default());
            if !self.files.allowed() {
                return;
            }
            let Some(room) = (self.room)(&self.files.path("/").join(place)) else { continue };
            let total = room.used.saturating_add(room.free);
            if total < SMALLEST_DISK {
                continue;
            }
            self.watch_disk(&at, room, total, sample.time, events);
            let fullness = share(room.used, total);
            if fullest.as_ref().is_none_or(|(most, ..)| fullness > *most) {
                fullest = Some((fullness, room, at));
            }
        }
        if let Some((_, room, at)) = fullest {
            let n = &mut sample.numbers;
            n.disk_used = Some(room.used as f64);
            n.disk_total = Some(room.used.saturating_add(room.free) as f64);
            n.inodes = (room.inodes > 0).then(|| share(room.inodes_used, room.inodes));
            sample.disk_at = text::clean(&at);
        }
    }

    /// Full is less than 1 % free, or less than 50 MB on a disk of 1 GB and more. It is over with 5 % free.
    fn watch_disk(&mut self, at: &[u8], room: Room, total: u64, time: i64, events: &mut Vec<Event>) {
        let free = room.free;
        let full = free < total / 100 || (total >= 1 << 30 && free < 50 << 20);
        let known = self.full_disks.iter().position(|d| d == at);
        match known {
            None if full && self.full_disks.len() < MOST_DISKS => {
                self.full_disks.push(at.to_vec());
                events.push(Event { who: text::clean(at), ..Event::new(time, "disk_full") });
            }
            Some(place) if free >= total / 20 => drop(self.full_disks.swap_remove(place)),
            _ => {}
        }
    }

    fn processes(&mut self, sample: &mut Sample, before: &[Known], next: &mut Counters, past: Option<f64>) {
        if !self.files.allowed() {
            return;
        }
        let Ok(folder) = std::fs::read_dir(self.files.path("/proc")) else { return };
        let mut pids: Vec<u32> = Vec::with_capacity(before.len() + 16);
        let mut count = 0_u64;
        for pid in folder.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()) {
            count += 1;
            if pids.len() < MOST_PROCESSES {
                pids.push(pid);
            }
        }
        pids.sort_unstable();
        let (mut of_kernel, mut zombies) = (0, 0);
        let (mut largest, mut busiest, mut busy_pid) = (0, 0, 0);
        for pid in pids {
            if !self.files.allowed() {
                return;
            }
            let Some(process) = self.files.read(&format!("/proc/{pid}/stat")).and_then(kernel::process) else { continue };
            if process.of_kernel {
                of_kernel += 1;
                continue;
            }
            zombies += u64::from(process.zombie);
            if pid == self.own_pid {
                continue;
            }
            let known = Known { pid, started: process.started, ticks: process.ticks, pages: if process.leaving { 0 } else { process.pages } };
            if process.pages > largest {
                largest = process.pages;
                self.largest = Some((known, text::clean(process.name)));
            }
            let old = before.binary_search_by_key(&pid, |k| k.pid).ok().and_then(|i| before.get(i)).filter(|old| old.started == known.started);
            // A process that was not there before has used all its time since then.
            let ticks = known.ticks.saturating_sub(old.map_or(0, |old| old.ticks));
            if past.is_some() && !before.is_empty() && ticks > busiest {
                busiest = ticks;
                busy_pid = pid;
                sample.top_cpu = Some(Top { name: text::clean(process.name), value: ticks as f64 });
            }
            next.processes.push(known);
        }
        if let Some(top) = sample.top_cpu.as_mut().filter(|top| top.name == NAMELESS) {
            top.name = self.program(busy_pid).unwrap_or_else(|| NAMELESS.into());
        }
        if let Some(pid) = self.largest.as_ref().filter(|(_, name)| name == NAMELESS).map(|(known, _)| known.pid)
            && let Some(program) = self.program(pid)
            && let Some((_, name)) = &mut self.largest
        {
            *name = program;
        }
        if let (Some(top), Some(past)) = (&mut sample.top_cpu, past) {
            top.value = 100.0 * top.value / sys::ticks_per_second() as f64 / past;
        }
        sample.top_memory = self.largest.as_ref().map(|(_, name)| Top { name: name.clone(), value: largest.saturating_mul(sys::page_size()) as f64 });
        if count > 0 {
            sample.numbers.processes = Some(count.saturating_sub(of_kernel) as f64);
            sample.numbers.zombies = Some(zombies as f64);
        }
    }

    /// The name of the file that a process runs, without its folder.
    fn program(&mut self, pid: u32) -> Option<String> {
        if !self.files.allowed() {
            return None;
        }
        let path = std::fs::read_link(self.files.path(&format!("/proc/{pid}/exe"))).ok()?;
        let name = path.file_name()?.as_bytes();
        Some(text::clean(name.strip_suffix(b" (deleted)").unwrap_or(name))).filter(|name| !name.is_empty())
    }

    /// Tells about processes killed for memory since the last sample.
    fn kills(&mut self, time: i64, largest: Option<(Known, String)>, processes: &[Known], events: &mut Vec<Event>) {
        let now = self.kill_count();
        let before = std::mem::replace(&mut self.kills, now);
        let victims = std::mem::take(&mut self.victims);
        let own = std::mem::take(&mut self.agents);
        let Some(count) = since(now, before).filter(|&n| n > 0) else { return };
        if count <= own {
            let who = env!("CARGO_PKG_NAME").to_owned();
            return events.push(Event { count: i64::try_from(count).ok(), who, ..Event::new(time, "oom_kill") });
        }
        let count = count - own;
        // The kernel's log knows the name. Without it: the largest process, if it is gone now.
        // Or if it is just going: a killed process can stay for a while, but its memory is taken at once.
        let alive = |p: &Known, known: &Known| p.pid == known.pid && p.started == known.started && p.pages > known.pages / 2;
        let gone = |known: &Known| !processes.iter().any(|p| alive(p, known));
        let logged = victims.into_iter().next_back();
        let suspect = || largest.filter(|(known, _)| gone(known)).map(|(_, name)| name);
        let who = if logged.as_deref().is_none_or(|name| name == NAMELESS) { suspect().or(logged) } else { logged };
        events.push(Event { count: i64::try_from(count).ok(), who: who.unwrap_or_default(), ..Event::new(time, "oom_kill") });
    }
}

/// In percent, 100 at most.
fn share(part: u64, whole: u64) -> f64 {
    if whole == 0 { 0.0 } else { (100.0 * part as f64 / whole as f64).min(100.0) }
}

/// How much a counter grew. `None` if one of the two is unknown or it went backwards, which means it began anew.
fn since(now: Option<u64>, before: Option<u64>) -> Option<u64> {
    now?.checked_sub(before?)
}

/// `/run/x` is below `/run`, `/running` is not.
fn is_below(path: &[u8], top: &[u8]) -> bool {
    path.strip_prefix(top).is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Dice, Place, captured};

    const MB: f64 = 1_048_576.0;

    fn collector(root: &Path) -> Collector {
        let mut collector = Collector::new(root, Stated::default());
        collector.room = |_| Some(Room { used: 3 << 30, free: 7 << 30, inodes_used: 1, inodes: 4 });
        collector
    }

    fn at(collector: &mut Collector, seconds: f64) -> Taken {
        collector.sample(Duration::from_secs_f64(100.0 + seconds), 1_800_000_000 + seconds as i64, &Timing::default())
    }

    fn near(value: Option<f64>, wanted: f64) -> bool {
        value.is_some_and(|v| (v - wanted).abs() < 0.01)
    }

    #[test]
    fn what_real_sandboxes_look_like() {
        // Provider, memory in use (current without file cache and kernel caches that can be dropped), limit, cores, processes.
        let all = [
            ("e2b", 2_559_504.0, Some(434_012_160.0), Some(2.0)),
            ("daytona", 45_102_472.0, Some(1_073_741_824.0), Some(1.0)),
            ("vercel", 23_955_560.0, Some(4_294_967_296.0), None),
            ("modal", 1_519_616.0, None, None), // shows its host's 348 GB as the limit, which is not true
        ];
        for (name, used, total, cores) in all {
            let taken = at(&mut collector(&captured(name)), 0.0);
            let n = &taken.sample.numbers;
            assert_eq!((n.memory_used, n.memory_total), (Some(used), total), "{name}");
            assert!(cores.is_none() || n.cores == cores, "{name}: {:?}", n.cores);
            assert!(n.cores.is_some_and(|c| c > 0.0 && c < 64.0), "{name}: {:?}", n.cores);
            assert!(n.processes.is_some_and(|p| p >= 1.0), "{name}: {:?}", n.processes);
            assert!(taken.sample.top_memory.is_some(), "{name}");
            // One look says nothing about a rate, and that is not the same as 0.
            assert_eq!([n.cpu, n.received, n.sent, n.disk_read, n.held_back, n.steal], [None; 6], "{name}");
            assert!(taken.events.is_empty() && !taken.full, "{name}");
        }
    }

    #[test]
    fn a_container_does_not_show_the_numbers_of_its_machine() {
        // Daytona's machine has 188 GB, a load of 31 and thousands of processes of others.
        let n = at(&mut collector(&captured("daytona")), 0.0).sample.numbers;
        assert_eq!([n.load, n.open_files, n.steal, n.iowait], [None; 4]);
        // In a virtual machine of its own they are about the sandbox.
        assert_eq!(at(&mut collector(&captured("e2b")), 0.0).sample.numbers.load, Some(0.0));
    }

    #[test]
    fn rates_come_from_two_looks() {
        let place = Place::copy("daytona", "rates");
        let mut c = collector(place.path());
        at(&mut c, 0.0);
        place.change("sys/fs/cgroup/cpu.stat", "usage_usec 395476", "usage_usec 1395476"); // one second of work in two
        place.change("sys/fs/cgroup/cpu.stat", "nr_periods 105", "nr_periods 125");
        place.change("sys/fs/cgroup/cpu.stat", "nr_throttled 1", "nr_throttled 6");
        let n = at(&mut c, 2.0).sample.numbers;
        assert!(near(n.cpu, 50.0) && near(n.held_back, 25.0), "{n:?}");
        assert!(near(n.received, 0.0) && near(n.sent, 0.0), "{n:?}");

        // More than is allowed for a moment, by rounding or a burst, is still 100 %.
        place.change("sys/fs/cgroup/cpu.stat", "usage_usec 1395476", "usage_usec 9395476");
        assert!(near(at(&mut c, 3.0).sample.numbers.cpu, 100.0));

        // After a restore the counters are older than before: nothing to say, no nonsense.
        place.change("sys/fs/cgroup/cpu.stat", "usage_usec 9395476", "usage_usec 5");
        place.change("sys/fs/cgroup/cpu.stat", "nr_periods 125", "nr_periods 1");
        let n = at(&mut c, 4.0).sample.numbers;
        assert_eq!((n.cpu, n.held_back), (None, None));

        // Two looks at the same moment.
        assert_eq!(at(&mut c, 4.0).sample.numbers.cpu, None);
    }

    #[test]
    fn half_a_core_is_the_whole() {
        let place = Place::copy("daytona", "half");
        place.write("sys/fs/cgroup/cpu.max", "50000 100000\n");
        let mut c = collector(place.path());
        assert_eq!(at(&mut c, 0.0).sample.numbers.cores, Some(0.5));
        place.change("sys/fs/cgroup/cpu.stat", "usage_usec 395476", "usage_usec 895476");
        assert!(near(at(&mut c, 1.0).sample.numbers.cpu, 100.0));
    }

    #[test]
    fn what_the_user_says_wins() {
        let stated = Stated { cpus: Some(0.125), memory: Some(512 << 20) };
        for name in ["e2b", "daytona", "modal", "vercel"] {
            let mut c = Collector::new(&captured(name), stated);
            let n = at(&mut c, 0.0).sample.numbers;
            assert_eq!((n.cores, n.memory_total), (Some(0.125), Some(512.0 * MB)), "{name}");
        }
    }

    #[test]
    fn groups_of_version_1() {
        let place = Place::new("version-1");
        place.write(".dockerenv", "");
        place.write("proc/meminfo", "MemTotal: 16000000 kB\nMemAvailable: 9000000 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n");
        place.write(
            "proc/stat",
            "cpu  1 2 3 4 5 6 7 8 0 0\ncpu0 1 2 3 4 5 6 7 8 0 0\ncpu1 1 2 3 4 5 6 7 8 0 0\ncpu2 0 0 0 0 0 0 0 0 0 0\ncpu3 0 0 0 0 0 0 0 0 0 0\n",
        );
        let group = |file: &str, content: &str| place.write(&format!("sys/fs/cgroup/{file}"), content);
        group("memory/memory.limit_in_bytes", "268435456\n");
        group("memory/memory.usage_in_bytes", "104857600\n");
        group("memory/memory.stat", "cache 9\nactive_file 1\ninactive_file 1\ntotal_active_file 20971520\ntotal_inactive_file 31457280\n");
        group("memory/memory.oom_control", "oom_kill_disable 0\nunder_oom 0\noom_kill 3\n");
        group("cpu/cpu.cfs_quota_us", "150000\n");
        group("cpu/cpu.cfs_period_us", "100000\n");
        group("cpu/cpu.stat", "nr_periods 10\nnr_throttled 1\nthrottled_time 5\n");
        group("cpuacct/cpuacct.usage", "1000000000\n");
        let mut c = collector(place.path());
        let n = at(&mut c, 0.0).sample.numbers;
        assert_eq!((n.memory_used, n.memory_total, n.cores), (Some(50.0 * MB), Some(256.0 * MB), Some(1.5)));
        assert_eq!(c.look(0), Some(50 << 20));
        group("cpuacct/cpuacct.usage", "2500000000\n");
        group("cpu/cpu.stat", "nr_periods 30\nnr_throttled 6\nthrottled_time 5\n");
        group("memory/memory.oom_control", "oom_kill_disable 0\nunder_oom 0\noom_kill 4\n");
        let taken = at(&mut c, 2.0);
        assert!(near(taken.sample.numbers.cpu, 50.0) && near(taken.sample.numbers.held_back, 25.0), "{:?}", taken.sample.numbers);
        assert_eq!(taken.events.iter().map(|e| (e.kind, e.count)).collect::<Vec<_>>(), [("oom_kill", Some(1))]);

        // "No limit" is a very large number there: then the limit is the machine.
        group("memory/memory.limit_in_bytes", "9223372036854771712\n");
        group("cpu/cpu.cfs_quota_us", "-1\n");
        let n = at(&mut collector(place.path()), 0.0).sample.numbers;
        assert_eq!((n.memory_total, n.cores), (Some(16_000_000.0 * 1024.0), Some(4.0)));
    }

    #[test]
    fn a_plain_machine() {
        let place = Place::copy("e2b", "machine");
        place.remove("run");
        place.remove("sys/fs/cgroup/user");
        let n = at(&mut collector(place.path()), 0.0).sample.numbers;
        assert_eq!((n.memory_used, n.memory_total), (Some((484_392.0 - 423_280.0) * 1024.0), Some(484_392.0 * 1024.0)));
        assert_eq!(n.swap_used, None, "there is none, so none is in use");
    }

    #[test]
    fn a_kill_is_told_once_and_with_its_name() {
        let place = Place::copy("daytona", "kill");
        let stat =
            |pid: u32, name: &str, pages: u64| format!("{pid} ({name}) S 1 1 1 0 -1 4194560 1 0 0 0 5 5 0 0 20 0 1 0 77{pid} 1 {pages} 18446744073709551615\n");
        place.write("proc/900/stat", stat(900, "py) (thon3", 200_000));
        let mut c = collector(place.path());
        let sample = at(&mut c, 0.0).sample;
        assert_eq!(sample.top_memory.map(|t| t.name).as_deref(), Some("py) (thon3"));
        place.remove("proc/900");
        place.change("sys/fs/cgroup/memory.events", "oom_kill 0", "oom_kill 1");
        let events = at(&mut c, 1.0).events;
        assert_eq!(events.iter().map(|e| (e.kind, e.count, e.who.as_str())).collect::<Vec<_>>(), [("oom_kill", Some(1), "py) (thon3")]);
        assert_eq!(at(&mut c, 2.0).events.len(), 0);

        // The largest is still there, so it was somebody else, and nobody knows who.
        place.write("proc/901/stat", stat(901, "node", 200_000));
        at(&mut c, 3.0);
        place.change("sys/fs/cgroup/memory.events", "oom_kill 1", "oom_kill 3");
        let events = at(&mut c, 4.0).events;
        assert_eq!(events.iter().map(|e| (e.count, e.who.as_str())).collect::<Vec<_>>(), [(Some(2), "")]);

        // Killed, but still in the list while the kernel takes its memory.
        place.write("proc/901/stat", stat(901, "node", 30_000));
        place.change("sys/fs/cgroup/memory.events", "oom_kill 3", "oom_kill 4");
        assert_eq!(at(&mut c, 4.5).events.first().map(|e| e.who.as_str()), Some("node"));
        // And before the kernel has taken any of it: only the signal is there.
        place.write("proc/901/stat", stat(901, "node", 200_000));
        at(&mut c, 4.6);
        place.write("proc/901/stat", format!("{} 1 1 0 0 0 256 0\n", stat(901, "node", 200_000).trim_end()));
        place.change("sys/fs/cgroup/memory.events", "oom_kill 4", "oom_kill 5");
        assert_eq!(at(&mut c, 4.7).events.first().map(|e| e.who.as_str()), Some("node"));
        place.write("proc/901/stat", stat(901, "node", 200_000));
        at(&mut c, 4.8);

        // Another process with the same number is not the same process.
        place.write("proc/901/stat", stat(901, "node", 200_000).replace("77901", "99999"));
        place.change("sys/fs/cgroup/memory.events", "oom_kill 5", "oom_kill 6");
        assert_eq!(at(&mut c, 5.0).events.first().map(|e| e.who.as_str()), Some("node"));
    }

    #[test]
    fn node_is_called_node() {
        let place = Place::copy("daytona", "node");
        let stat = |ticks: u32| format!("900 (MainThread) S 1 1 1 0 -1 4194560 1 0 0 0 {ticks} 5 0 0 20 0 1 0 77 1 200000 18446744073709551615\n");
        place.write("proc/900/stat", stat(5));
        let mut c = collector(place.path());
        let names = |taken: Taken| [taken.sample.top_memory, taken.sample.top_cpu].map(|top| top.map(|t| t.name).unwrap_or_default());
        assert_eq!(names(at(&mut c, 0.0)), ["MainThread", ""], "the link cannot be read");
        std::os::unix::fs::symlink("/usr/local/bin/node (deleted)", place.path().join("proc/900/exe")).unwrap();
        place.write("proc/900/stat", stat(105));
        assert_eq!(names(at(&mut c, 1.0)), ["node", "node"]);
        // The kernel's log knows only the thread.
        c.victim(b"MainThread");
        place.remove("proc/900");
        place.change("sys/fs/cgroup/memory.events", "oom_kill 0", "oom_kill 1");
        assert_eq!(at(&mut c, 2.0).events.first().map(|e| e.who.as_str()), Some("node"));
        c.victim(b"MainThread");
        place.change("sys/fs/cgroup/memory.events", "oom_kill 1", "oom_kill 2");
        assert_eq!(at(&mut c, 3.0).events.first().map(|e| e.who.as_str()), Some("MainThread"), "better than nothing");
    }

    #[test]
    fn a_kill_outlives_the_agent_that_saw_it() {
        let place = Place::copy("daytona", "memo");
        let stat = |pid: u32, name: &str| format!("{pid} ({name}) S 1 1 1 0 -1 4194560 1 0 0 0 5 5 0 0 20 0 1 0 77 1 200000 18446744073709551615\n");
        let kills = |from: u32, to: u32| place.change("sys/fs/cgroup/memory.events", &format!("oom_kill {from}"), &format!("oom_kill {to}"));
        let told = |c: &mut Collector, second: f64| at(c, second).events.into_iter().map(|e| (e.count, e.who)).collect::<Vec<_>>();
        let memo = Memo::new();
        let next = || {
            let mut c = collector(place.path());
            c.remember(memo);
            c
        };
        place.write("proc/900/stat", stat(900, "tail"));
        let mut first = next();
        assert_eq!(told(&mut first, 0.0), []);
        first.confirm();

        // The first agent sees that `tail` is gone, but is killed before the server hears of it.
        place.remove("proc/900");
        kills(0, 1);
        assert_eq!(told(&mut first, 1.0), [(Some(1), "tail".into())]);
        assert_eq!(told(&mut first, 2.0), [], "it tells it once");
        kills(1, 2);
        memo.agent_died();
        let mut second = next();
        assert_eq!(told(&mut second, 3.0), [(Some(1), "tail".into())], "the agent itself does not count");
        second.confirm();
        assert_eq!(told(&mut next(), 4.0), [], "the server knows");

        // Killed before it could look at all.
        place.write("proc/901/stat", stat(901, "node"));
        assert_eq!(told(&mut second, 5.0), []);
        place.remove("proc/901");
        kills(2, 4);
        memo.agent_died();
        assert_eq!(told(&mut next(), 6.0), [(Some(1), "node".into())]);
        memo.forget_deaths();
        memo.agent_died();
        memo.write(Some(4), None);
        kills(4, 5);
        assert_eq!(told(&mut next(), 7.0), [(Some(1), "sandhopper".into())], "only the agent");
    }

    #[test]
    fn no_memory_left() {
        let place = Place::copy("daytona", "full");
        place.write("proc/900/stat", "900 (tail) S 1 1 1 0 -1 4194560 1 0 0 0 5 5 0 0 20 0 1 0 77 1 200000 18446744073709551615\n");
        let mut c = collector(place.path());
        assert!(!at(&mut c, 0.0).full);

        // The limit is reached, and a kill has been counted, but asking would cost memory.
        place.write("sys/fs/cgroup/memory.current", "1073741824\n");
        place.write("sys/fs/cgroup/memory.stat", "anon 1073000000\nactive_file 4096\ninactive_file 4096\nslab_reclaimable 4096\n");
        place.change("sys/fs/cgroup/memory.events", "oom_kill 0", "oom_kill 1");
        let taken = at(&mut c, 1.0);
        let n = &taken.sample.numbers;
        assert!(taken.full && taken.events.is_empty());
        assert_eq!((n.memory_used, n.memory_total), (Some(1_073_741_824.0 - 12_288.0), Some(1_073_741_824.0)));
        assert_eq!((n.processes, n.cores, taken.sample.top_memory), (None, None, None));
        assert!(!c.files().exists("/proc/meminfo") && c.files().read("/proc/meminfo").is_none(), "nothing is opened");

        // File cache gives way, so that much of it is no lack.
        place.write("sys/fs/cgroup/memory.stat", "anon 1000000\nactive_file 1000000000\ninactive_file 4096\nslab_reclaimable 4096\n");
        assert!(!at(&mut c, 2.0).full);

        // Once there is room again, the kill is told, with the name from before.
        let mut c = collector(place.path());
        place.change("sys/fs/cgroup/memory.events", "oom_kill 1", "oom_kill 0");
        c.forget();
        at(&mut c, 3.0);
        place.write("sys/fs/cgroup/memory.stat", "anon 1073000000\nactive_file 4096\ninactive_file 4096\nslab_reclaimable 4096\n");
        place.change("sys/fs/cgroup/memory.events", "oom_kill 0", "oom_kill 1");
        assert!(at(&mut c, 4.0).full);
        place.remove("proc/900");
        place.write("sys/fs/cgroup/memory.current", "50000000\n");
        let taken = at(&mut c, 5.0);
        assert_eq!(taken.events.iter().map(|e| (e.kind, e.count, e.who.as_str())).collect::<Vec<_>>(), [("oom_kill", Some(1), "tail")]);
        assert!(!taken.full);
    }

    #[test]
    fn unwritten_files_give_no_room() {
        let place = Place::copy("daytona", "unwritten");
        let mut c = collector(place.path());
        place.write("sys/fs/cgroup/memory.current", "1073741824\n");
        let stat = |unwritten: u32| format!("anon 1000000\ninactive_file 1000000000\nactive_file 4096\nfile_dirty {unwritten}\nfile_writeback 4096\n");
        place.write("sys/fs/cgroup/memory.stat", stat(500_000_000));
        assert!(!at(&mut c, 0.0).full);
        place.write("sys/fs/cgroup/memory.stat", stat(999_900_000));
        assert!(at(&mut c, 1.0).full, "all of it has to be written to the disk first");
    }

    #[test]
    fn a_look_says_the_same_as_a_sample() {
        for name in ["e2b", "daytona", "modal", "vercel"] {
            let mut c = collector(&captured(name));
            let sample = at(&mut c, 0.0).sample;
            let look = c.look(0).map(|used| used as f64);
            assert!(look.is_some() && look == sample.numbers.memory_used, "{name}: {look:?} {:?}", sample.numbers.memory_used);
        }
        let mut c = collector(Path::new("/nowhere"));
        assert_eq!(c.look(0), None);

        // File cache is not used memory. If even with it there is plenty of room, nobody asks how much it is.
        let place = Place::copy("daytona", "look");
        let mut c = collector(place.path());
        place.write("sys/fs/cgroup/memory.current", "1000000000\n");
        place.write("sys/fs/cgroup/memory.stat", "anon 100000000\nactive_file 500000000\ninactive_file 400000000\n");
        assert_eq!((c.look(536_870_912), c.look(1_000_000_001)), (Some(100_000_000), Some(1_000_000_000)));
        place.write("sys/fs/cgroup/memory.current", "nonsense\n");
        assert_eq!(c.look(0), None);
    }

    #[test]
    fn a_full_disk_is_told_once() {
        let mut c = collector(&captured("e2b"));
        let mut kinds = |used: u64, free: u64| {
            // `room` is a plain function, so the numbers go through a cell of this thread.
            ROOM.set((used, free));
            c.room = |_| Some(Room { used: ROOM.get().0, free: ROOM.get().1, inodes_used: 0, inodes: 0 });
            at(&mut c, 0.0).events.iter().filter(|e| e.who == "/").map(|e| e.kind).collect::<Vec<_>>()
        };
        let gb = 1 << 30;
        assert_eq!(kinds(5 * gb, 5 * gb), [""; 0]);
        assert_eq!(kinds(10 * gb - (40 << 20), 40 << 20), ["disk_full"]);
        assert_eq!(kinds(10 * gb - (39 << 20), 39 << 20), [""; 0], "still full");
        assert_eq!(kinds(10 * gb - (300 << 20), 300 << 20), [""; 0], "better, but not over");
        assert_eq!(kinds(10 * gb - (30 << 20), 30 << 20), [""; 0]);
        assert_eq!(kinds(9 * gb, gb), [""; 0], "over");
        assert_eq!(kinds(10 * gb - (30 << 20), 30 << 20), ["disk_full"], "and full again");
    }

    thread_local! {
        static ROOM: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
    }

    #[test]
    fn damaged_files_do_no_harm() {
        let mut dice = Dice::new(7);
        for (round, name) in ["e2b", "daytona", "modal", "vercel"].iter().cycle().take(400).enumerate() {
            let place = Place::copy(name, &format!("damaged-{round}"));
            let mut c = collector(place.path());
            for step in 0..4 {
                let taken = at(&mut c, f64::from(step));
                let n = &taken.sample.numbers;
                for part in [n.cpu, n.held_back, n.steal, n.iowait, n.inodes, n.resent].into_iter().flatten() {
                    assert!((0.0..=100.0).contains(&part), "{name}: {n:?}");
                }
                for size in [n.memory_used, n.memory_total, n.cores, n.received, n.sent, n.disk_read, n.disk_written].into_iter().flatten() {
                    assert!(size.is_finite() && size >= 0.0, "{name}: {n:?}");
                }
                for path in ["proc/stat", "proc/meminfo", "proc/net/dev", "proc/net/snmp", "proc/1/stat", "proc/self/mountinfo", "proc/diskstats"]
                    .into_iter()
                    .chain(["cpu.stat", "cpu.max", "memory.current", "memory.max", "memory.stat", "memory.events", "io.stat"].map(|f| match *name {
                        "e2b" => Box::leak(format!("sys/fs/cgroup/user/{f}").into_boxed_str()),
                        _ => Box::leak(format!("sys/fs/cgroup/{f}").into_boxed_str()) as &str,
                    }))
                {
                    if let Ok(mut content) = std::fs::read(place.path().join(path)) {
                        dice.spoil(&mut content);
                        place.write(path, content);
                    }
                }
            }
        }
    }
}
