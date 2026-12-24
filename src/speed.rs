//! `sandhopper test`: how fast this sandbox is, in a few seconds and with little of its memory and disk.

use crate::check::{Errand, Visit};
use crate::net::{Client, Timing};
use crate::sample::Event;
use crate::settings::Settings;
use crate::sys::{self, Clock};
use crate::text;
use crate::ui::Page;
use crate::wake::Moment;
use std::fs::{File, OpenOptions};
use std::hint::black_box;
use std::io::Write;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Time for each of the two processor tests.
const CPU_TIME: Duration = Duration::from_millis(800);
/// Time for the memory test.
const MEMORY_TIME: Duration = Duration::from_millis(400);
/// Time for writing, and as much again for making it safe.
const DISK_TIME: Duration = Duration::from_millis(700);
/// Most bytes written to the disk.
const MOST_WRITTEN: u64 = 128 << 20;
/// Most threads in the test of all cores.
const MOST_THREADS: usize = 256;

type Values = Vec<(&'static str, f64, u32)>;

/// Measures, shows and reports. True if the numbers arrived, or nobody asked for that.
pub fn test(settings: Settings, running: bool, page: &Page) -> bool {
    let mut visit = Visit::new(settings);
    let mut values = Values::new();
    page.title("Speed of this sandbox, about 5 seconds");

    let (cores, memory) = visit.collector.size();
    processor(cores, page, &mut values);
    let free = memory.total.zip(memory.used).map(|(total, used)| total.saturating_sub(used));
    memory_speed(free, page, &mut values);
    disk(&mut visit, page, &mut values);
    let client = network(&visit.settings, page, &mut values);
    deliver(&mut visit, client, values, running, page)
}

/// One thread's work: rounds of mixed arithmetic, branches and reads from a small table.
/// Gives back how many million rounds per second, and the longest pause in milliseconds.
fn work(limit: Duration) -> (f64, f64) {
    let table: Vec<u32> = (0..16384_u32).map(|i| i.wrapping_mul(0x9e37_79b9)).collect();
    let begin = sys::clock(Clock::Steady);
    let (mut x, mut rounds, mut last, mut longest) = (0x2545_f491_4f6c_dd1d_u64, 0_u64, begin, Duration::ZERO);
    loop {
        for _ in 0..20_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let found = table.get((x & 16383) as usize).copied().unwrap_or(0);
            x = if found & 1 == 0 { x.wrapping_add(u64::from(found)) } else { x.wrapping_mul(0x5851_f42d_4c95_7f2d) | 1 };
        }
        rounds += 20_000;
        let now = sys::clock(Clock::Steady);
        longest = longest.max(now.saturating_sub(last));
        last = now;
        let past = now.saturating_sub(begin);
        if past >= limit {
            black_box(x);
            return (rounds as f64 / past.as_secs_f64() / 1e6, longest.as_secs_f64() * 1000.0);
        }
    }
}

fn processor(cores: Option<f64>, page: &Page, values: &mut Values) {
    let (one, pause) = work(CPU_TIME);
    page.fact("One core", &format!("{} million steps a second, longest pause {}", text::number(one, 0), text::milliseconds(pause)));
    values.extend([("cpu_one", one, 1), ("cpu_pause_ms", pause, 1)]);
    let threads = std::thread::available_parallelism().map_or(1, usize::from).min(MOST_THREADS);
    let threads = cores.map_or(threads, |c| threads.min(c.ceil().max(1.0) as usize));
    if threads < 2 {
        return;
    }
    let all: f64 = std::thread::scope(|scope| {
        // A system that allows no more threads gets a test with fewer.
        let running: Vec<_> =
            (0..threads).map_while(|_| std::thread::Builder::new().stack_size(64 * 1024).spawn_scoped(scope, || work(CPU_TIME).0).ok()).collect();
        running.into_iter().filter_map(|t| t.join().ok()).sum()
    });
    page.fact("All cores", &format!("{} times one core, with {threads} at work", text::number(all / one, 1)));
    values.extend([("cpu_all", all, 1), ("cpu_threads", threads as f64, 0)]);
}

fn memory_speed(free: Option<u64>, page: &Page, values: &mut Values) {
    // At most an eighth of what is free, so that nothing is killed for this.
    let size = free.unwrap_or(128 << 20) / 16;
    let size = usize::try_from(size.min(32 << 20)).unwrap_or(0) / 8;
    if size < (1 << 20) / 8 {
        page.fact("Memory", "not tested, too little is free");
        return;
    }
    let from: Vec<u64> = (0..size as u64).collect();
    let mut to = vec![0_u64; size];
    let begin = sys::clock(Clock::Steady);
    let mut copied = 0_u64;
    let past = loop {
        to.copy_from_slice(black_box(&from));
        black_box(&mut to);
        copied += size as u64 * 8;
        let past = sys::clock(Clock::Steady).saturating_sub(begin);
        if past >= MEMORY_TIME {
            break past;
        }
    };
    let speed = copied as f64 / past.as_secs_f64() / 1e9;
    page.fact("Memory", &format!("{} GB a second copied", text::number(speed, 1)));
    values.push(("mem_gb_s", speed, 2));
}

/// A file that disappears by itself, in the folder where people work.
struct Scratch {
    file: File,
    path: PathBuf,
}

impl Scratch {
    fn new() -> Option<Self> {
        let folders = [std::env::current_dir().ok(), std::env::var_os("HOME").map(PathBuf::from), Some("/var/tmp".into()), Some("/tmp".into())];
        folders.into_iter().flatten().filter(|f| f.is_absolute()).find_map(|folder| {
            let path = folder.join(format!(".sandhopper-test-{}", std::process::id()));
            // Never follows a link and never opens what is there already.
            let file = OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&path).ok()?;
            // From here on it has no name. Whatever stops the test, its room is free again.
            let _ = std::fs::remove_file(&path);
            Some(Self { file, path: folder })
        })
    }
}

fn disk(visit: &mut Visit, page: &Page, values: &mut Values) {
    let Some(mut scratch) = Scratch::new() else {
        page.fact("Disk", "not tested, no folder can be written to");
        return;
    };
    let free = sys::room(scratch.path.as_os_str().as_encoded_bytes()).map_or(0, |r| r.free);
    // Written data stays in memory until the disk has it, and in some sandboxes the disk is memory.
    let (_, memory) = visit.collector.size();
    let spare = memory.total.zip(memory.used).map_or(256 << 20, |(total, used)| total.saturating_sub(used));
    let most = MOST_WRITTEN.min(free / 10).min(spare / 4);
    if most < 1 << 20 {
        page.fact("Disk", "not tested, too little room");
        return;
    }
    let mut noise = vec![0_u8; 1 << 20];
    let mut x = 0x9e37_79b9_7f4a_7c15_u64;
    for place in noise.as_chunks_mut::<8>().0 {
        // Some disks store zeros and repetitions for free.
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *place = x.to_le_bytes();
    }
    let begin = sys::clock(Clock::Steady);
    let past = || sys::clock(Clock::Steady).saturating_sub(begin);
    let mut written = 0_u64;
    while written < most && past() < DISK_TIME && scratch.file.write_all(&noise).is_ok() {
        written += noise.len() as u64;
    }
    if written == 0 || scratch.file.sync_data().is_err() {
        page.fact("Disk", "not tested, writing failed");
        return;
    }
    let speed = written as f64 / past().as_secs_f64() / 1e6;
    values.push(("disk_write_mb_s", speed, 1));

    let mut each = Vec::with_capacity(50);
    let begin = sys::clock(Clock::Steady);
    while each.len() < 50 && sys::clock(Clock::Steady).saturating_sub(begin) < DISK_TIME {
        let before = sys::clock(Clock::Steady);
        let place = each.len() as u64 * 4096;
        if scratch.file.write_all_at(noise.get(..4096).unwrap_or_default(), place).and_then(|()| scratch.file.sync_data()).is_err() {
            break;
        }
        each.push(sys::clock(Clock::Steady).saturating_sub(before).as_secs_f64() * 1000.0);
    }
    let safe = median(&mut each);
    page.fact("Disk", &format!("{} a second written, {} to save 4 KB safely", megabytes(speed), text::milliseconds(safe)));
    values.push(("fsync_ms", safe, 2));
}

/// Millions of bytes, from 1000 on as GB, like the line for the memory.
fn megabytes(n: f64) -> String {
    if n < 999.5 { format!("{} MB", text::number(n, 0)) } else { format!("{} GB", text::number(n / 1000.0, 1)) }
}

fn median(all: &mut [f64]) -> f64 {
    all.sort_by(f64::total_cmp);
    all.get(all.len() / 2).copied().unwrap_or(0.0)
}

/// Connects three times. Gives back the last connection for the report.
fn network(settings: &Settings, page: &Page, values: &mut Values) -> Option<Client> {
    let host = settings.host.clone().ok()?;
    let mut client = Client::new(host.clone(), settings.proxy.clone(), settings.authorities.clone()).ok()?;
    let (mut dns, mut tcp, mut tls) = (vec![], vec![], vec![]);
    for _ in 0..3 {
        client.close();
        let mut timing = Timing::default();
        if let Err(trouble) = client.connect(Duration::from_secs(2), &mut timing) {
            page.fact("Network", &trouble.words(&host.name));
            return None;
        }
        dns.extend(timing.dns);
        tcp.extend(timing.tcp);
        tls.extend(timing.tls);
    }
    let (dns, tcp, tls) = (median(&mut dns), median(&mut tcp), median(&mut tls));
    let ms = text::milliseconds;
    page.fact("Network", &format!("{} to connect to {}, {} for encryption, {} for the name", ms(tcp), host.name, ms(tls), ms(dns)));
    values.extend([("dns_ms", dns, 1), ("tcp_ms", tcp, 1), ("tls_ms", tls, 1)]);
    Some(client)
}

fn deliver(visit: &mut Visit, client: Option<Client>, values: Values, running: bool, page: &Page) -> bool {
    let Ok(Some(credential)) = visit.settings.credential() else {
        page.hint("\n  Shown here only: there is no token to send the numbers to WatchFor with.");
        return true;
    };
    let Some(mut client) = client else {
        page.sum(false, "The numbers did not reach WatchFor. To find out why: sandhopper check");
        return false;
    };
    let mut timing = Timing::default();
    let sample = visit.sample(&timing);
    let event = Event { values, ..Event::new(Moment::now().unix(), "test") };
    let errand = Errand { samples: vec![sample], events: vec![event], run: None, beside: running, limit: Duration::from_secs(5) };
    let result = visit.report(&mut client, &credential, errand, &mut timing);
    let fine = result.is_ok_and(|(answer, _)| (200..300).contains(&answer.status));
    page.sum(fine, if fine { "The numbers are in WatchFor now." } else { "The numbers did not reach WatchFor. To find out why: sandhopper check" });
    fine
}

/// Where the test file goes, for the help text and tests.
pub fn folder() -> Option<PathBuf> {
    Scratch::new().map(|s| s.path)
}

/// Nothing may be left behind.
pub fn left_behind(folder: &Path) -> bool {
    folder.join(format!(".sandhopper-test-{}", std::process::id())).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_test_file_has_no_name() {
        let folder = folder().unwrap();
        assert!(!left_behind(&folder));
        assert_eq!(median(&mut [3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&mut []), 0.0);
    }

    #[test]
    fn large_numbers_are_in_gb() {
        assert_eq!([0.4, 87.0, 999.4, 999.6, 1000.0, 1794.0, 7512.3].map(megabytes), ["0 MB", "87 MB", "999 MB", "1 GB", "1 GB", "1.8 GB", "7.5 GB"]);
    }

    #[test]
    fn work_is_measured() {
        let (speed, pause) = work(Duration::from_millis(20));
        assert!(speed > 0.1 && pause > 0.0);
    }
}
