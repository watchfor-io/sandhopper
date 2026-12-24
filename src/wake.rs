//! Notices that the sandbox was asleep, was copied, or had its clock set.
//!
//! Nobody tells a program that its machine was frozen and thawed. What can be
//! seen from inside: clocks that no longer agree, a deadline that is long past,
//! a counter that newer kernels show in `/dev/vmclock0`, and the id that a
//! provider writes into a file again.

use crate::files;
use crate::kernel;
use crate::sys::{self, Clock};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::time::Duration;

/// All clocks at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Moment {
    /// Time of day.
    pub wall: Duration,
    /// Without sleep.
    pub steady: Duration,
    /// With sleep.
    pub boot: Duration,
}

impl Moment {
    /// Now.
    pub fn now() -> Self {
        Self { wall: sys::clock(Clock::Wall), steady: sys::clock(Clock::Steady), boot: sys::clock(Clock::Boot) }
    }

    /// Time of day in seconds since 1970.
    pub fn unix(&self) -> i64 {
        i64::try_from(self.wall.as_secs()).unwrap_or(i64::MAX)
    }
}

/// What happened between two moments.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Change {
    /// Nothing special. The number is how many seconds the time of day went ahead of the others.
    Little(f64),
    /// Somebody set the clock by so many seconds.
    Set(f64),
    /// The sandbox was away for so many seconds.
    Away(f64),
}

/// How long this thread has been ready to run without getting a processor, if the kernel counts it.
pub fn queued() -> Option<Duration> {
    // "time on the processor, time waiting for it, turns", in nanoseconds
    let raw = files::read(Path::new("/proc/thread-self/schedstat"), 256)?;
    kernel::words(&raw).nth(1).and_then(kernel::number).map(Duration::from_nanos)
}

/// Compares two moments. `meant` is when the agent wanted to look again, by the steady clock. `queued` tells
/// how long it has waited for a processor since; it is only asked if that matters.
pub fn compare(before: &Moment, now: &Moment, meant: Duration, queued: impl FnOnce() -> Duration) -> Change {
    let grown = |new: Duration, old: Duration| new.as_secs_f64() - old.as_secs_f64();
    let boot = grown(now.boot, before.boot);
    let ahead = grown(now.wall, before.wall) - boot;
    let asleep = boot - grown(now.steady, before.steady);
    if asleep >= 2.0 {
        return Change::Away(asleep + ahead.max(0.0));
    }
    if ahead >= 5.0 {
        // A frozen machine keeps its clocks. When it wakes, its host sets the time of day right.
        return Change::Away(ahead);
    }
    // A frozen container has clocks that went on, only nothing ran. Waiting for a busy processor looks
    // the same, but that the kernel counts.
    let late = grown(now.steady, meant.max(before.steady));
    if late >= 30.0 && queued().as_secs_f64() < late / 2.0 {
        return Change::Away(late);
    }
    if ahead.abs() >= 2.0 { Change::Set(ahead) } else { Change::Little(ahead) }
}

/// The clock device of newer virtual machines, which counts how often the machine was restored.
pub struct Generation {
    device: File,
    last: (u64, u64),
    useless_calls: u32,
}

impl Generation {
    /// Opens it, if there is one and it may be read.
    pub fn open(path: &Path) -> Option<Self> {
        let device = files::open(path)?;
        let last = Self::read(&device)?;
        Some(Self { device, last, useless_calls: 0 })
    }

    fn read(device: &File) -> Option<(u64, u64)> {
        let mut page = [0_u8; 112];
        device.read_exact_at(&mut page, 0).ok()?;
        let number = |at: usize| Some(u64::from_le_bytes(page.get(at..at + 8)?.try_into().ok()?));
        // "VCLK", then at 16 the count of interruptions and at 104 that of restores
        page.starts_with(b"VCLK").then_some((number(16)?, number(104)?))
    }

    /// Whether the machine was restored since the last question.
    pub fn changed(&mut self) -> bool {
        let Some(now) = Self::read(&self.device) else { return false };
        std::mem::replace(&mut self.last, now) != now
    }

    /// The device to wait on. Older drivers say "ready" all the time; then nobody waits on it any more.
    pub fn device(&self) -> Option<&File> {
        (self.useless_calls < 3).then_some(&self.device)
    }

    /// It said "ready", and nothing had changed.
    pub fn called_for_nothing(&mut self) {
        self.useless_calls += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(wall: f64, steady: f64, boot: f64) -> Moment {
        let d = Duration::from_secs_f64;
        Moment { wall: d(1000.0 + wall), steady: d(100.0 + steady), boot: d(200.0 + boot) }
    }

    #[test]
    fn clocks_tell_what_happened() {
        let before = at(0.0, 0.0, 0.0);
        let change = |now: Moment| compare(&before, &now, Duration::from_secs(115), || Duration::ZERO);
        assert!(matches!(change(at(15.0, 15.0, 15.0)), Change::Little(d) if d.abs() < 0.001));
        assert!(matches!(change(at(16.5, 15.0, 15.0)), Change::Little(d) if d > 1.4));
        assert!(matches!(change(at(18.0, 15.0, 15.0)), Change::Set(d) if (d - 3.0).abs() < 0.001));
        assert!(matches!(change(at(-985.0, 15.0, 15.0)), Change::Set(d) if (d + 1000.0).abs() < 0.001));
        // Snapshot: only the time of day knows.
        assert!(matches!(change(at(3615.0, 15.0, 15.0)), Change::Away(d) if (d - 3600.0).abs() < 0.001));
        // Laptop lid: the boot clock counts it, too.
        assert!(matches!(change(at(75.0, 15.0, 75.0)), Change::Away(d) if (d - 60.0).abs() < 0.001));
        // Frozen container: a tick that comes 45 s late.
        assert!(matches!(change(at(60.0, 60.0, 60.0)), Change::Away(d) if (d - 45.0).abs() < 0.001));
        assert!(matches!(change(at(40.0, 40.0, 40.0)), Change::Little(_)));
        // The same on a busy machine: it waited for its turn.
        let starved = compare(&before, &at(60.0, 60.0, 60.0), Duration::from_secs(115), || Duration::from_secs(44));
        assert!(matches!(starved, Change::Little(_)));
        // A deadline before the last look does not count.
        assert!(matches!(compare(&before, &at(15.0, 15.0, 15.0), Duration::ZERO, || Duration::ZERO), Change::Little(_)));
    }

    #[test]
    fn the_clock_device() {
        let path = std::env::temp_dir().join(format!("sandhopper-vmclock-{}", std::process::id()));
        let page = |marker: u64, count: u64| {
            let mut page = [0_u8; 4096];
            page[..4].copy_from_slice(b"VCLK");
            page[16..24].copy_from_slice(&marker.to_le_bytes());
            page[104..112].copy_from_slice(&count.to_le_bytes());
            page
        };
        std::fs::write(&path, page(1, 1)).unwrap();
        let mut generation = Generation::open(&path).unwrap();
        assert!(!generation.changed());
        std::fs::write(&path, page(1, 2)).unwrap();
        assert!(generation.changed() && !generation.changed());
        std::fs::write(&path, page(2, 2)).unwrap();
        assert!(generation.changed());
        assert!(generation.device().is_some());
        (0..3).for_each(|_| generation.called_for_nothing());
        assert!(generation.device().is_none());
        std::fs::write(&path, b"something else").unwrap();
        assert!(!generation.changed() && Generation::open(&path).is_none());
        std::fs::remove_file(&path).unwrap();
        assert!(Generation::open(&path).is_none() && Generation::open(Path::new("/dev/null")).is_none());
        assert!(Moment::now().unix() > 1_700_000_000);
    }
}
