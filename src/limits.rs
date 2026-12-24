//! What this sandbox may use, and how much of it is in use.
//!
//! A container sees the files of the machine under it: `/proc/meminfo` and
//! `/proc/stat` of a sandbox with 1 GB may show 750 GB and 48 processors. The
//! truth is in the control group, so that is asked first: version 2, then
//! version 1, then `/proc`, which is right in a virtual machine.

use crate::files::{self, Files};
use crate::kernel;
use std::fs::File;
use std::os::unix::fs::FileExt;

const GROUPS: &str = "/sys/fs/cgroup";

/// Where the limits and counters of this sandbox are.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Layout {
    /// A machine of its own: `/proc` is right. The name is that of a group in it with a memory limit for the user's work.
    Machine(Option<String>),
    /// A container with cgroup v2, and the folder of its group.
    Two(String),
    /// A container with cgroup v1.
    One,
}

/// Memory in bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Memory {
    /// In use, without file cache that the kernel can drop at any time.
    pub used: Option<u64>,
    /// The real limit. `None` if it cannot be seen.
    pub total: Option<u64>,
    /// Swap in use.
    pub swap: Option<u64>,
}

/// The real size of the sandbox as the user knows it, for providers that hide it. It wins over what the system shows.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Stated {
    /// Memory in bytes.
    pub memory: Option<u64>,
    /// Processors, 0.125 is fine.
    pub cpus: Option<f64>,
}

/// Below this much free memory the agent opens no file.
const TIGHT: u64 = 2 << 20;

/// Reads memory in use without asking the kernel for any.
///
/// Opening a file costs the kernel a little memory, and that counts as the sandbox's. When
/// nothing is left, the question itself makes the kernel kill somebody, and not
/// necessarily the one who used everything up. So these files stay open, and
/// have been read once before they are needed.
#[derive(Debug)]
pub struct Gauge {
    limit: u64,
    current: File,
    stat: File,
    events: File,
    buffer: Vec<u8>,
}

impl Gauge {
    fn read<'a>(file: &File, buffer: &'a mut [u8]) -> Option<&'a [u8]> {
        let length = file.read_at(buffer, 0).ok()?;
        buffer.get(..length)
    }

    /// How many processes of the group were killed for memory so far.
    pub fn kills(&mut self) -> Option<u64> {
        kernel::keyed(Self::read(&self.events, &mut self.buffer)?, "oom_kill")
    }

    /// Memory in use and the limit, if next to nothing is free. `None` if there is room.
    pub fn full(&mut self) -> Option<(u64, u64)> {
        let current = Self::read(&self.current, &mut self.buffer).and_then(kernel::number)?;
        if current.saturating_add(TIGHT) < self.limit {
            return None;
        }
        // Usually that is file cache, which gives way. What is not on the disk yet gives way only after it is.
        let stat = Self::read(&self.stat, &mut self.buffer)?;
        let unwritten = droppable(stat, &["file_dirty", "file_writeback"]);
        let used = current.saturating_sub(droppable(stat, &DROPPABLE).saturating_sub(unwritten));
        (used.saturating_add(TIGHT) >= self.limit).then_some((used, self.limit))
    }
}

/// A quick look at the memory in use: the same number as [`Memory::used`], from files that stay open.
#[derive(Debug)]
pub struct Level {
    place: Place,
    buffer: Vec<u8>,
}

#[derive(Debug)]
enum Place {
    /// `/proc/meminfo`
    Machine(File),
    /// Memory charged to a group. Its `memory.stat`, which gVisor has not got, tells how much of that can be dropped.
    Group { usage: File, stat: Option<File>, droppable: &'static [&'static str] },
}

impl Level {
    fn of(place: Place) -> Option<Self> {
        let mut level = Self { place, buffer: vec![0; 8192] };
        // As with the gauge: the first look needs memory, the others do not.
        level.used(0)?;
        Some(level)
    }

    /// Memory in use. As long as it is less than `enough` all file cache counts, which saves a second look.
    pub fn used(&mut self, enough: u64) -> Option<u64> {
        let buffer = &mut self.buffer;
        match &self.place {
            Place::Machine(file) => machine_used(Gauge::read(file, buffer)?),
            Place::Group { usage, stat, droppable: keys } => {
                let usage = Gauge::read(usage, buffer).and_then(kernel::number)?;
                let stat = stat.as_ref().filter(|_| usage >= enough);
                Some(usage.saturating_sub(stat.and_then(|stat| Gauge::read(stat, buffer)).map_or(0, |stat| droppable(stat, keys))))
            }
        }
    }
}

fn machine_used(meminfo: &[u8]) -> Option<u64> {
    let bytes = |key| kernel::keyed(meminfo, key).map(|kb| kb.saturating_mul(1024));
    Some(bytes("MemTotal")?.saturating_sub(bytes("MemAvailable")?))
}

/// What the kernel can take back at any time: file cache, and caches of its own.
const DROPPABLE: [&str; 3] = ["active_file", "inactive_file", "slab_reclaimable"];
/// The same in version 1, which does not say what of its own caches can be dropped.
const DROPPABLE_ONE: [&str; 2] = ["total_active_file", "total_inactive_file"];

fn droppable(stat: &[u8], keys: &[&str]) -> u64 {
    keys.iter().filter_map(|key| kernel::keyed(stat, key)).fold(0, u64::saturating_add)
}

/// Finds and reads limits.
#[derive(Debug, Clone)]
pub struct Limits {
    layout: Layout,
    gvisor: bool,
    stated: Stated,
}

impl Limits {
    /// Looks where this process is.
    pub fn find(files: &mut Files, stated: Stated) -> Self {
        let gvisor = files.read("/proc/version").is_some_and(|v| v.windows(6).any(|w| w == b"gvisor"));
        Self { layout: Self::layout(files, gvisor), gvisor, stated }
    }

    fn layout(files: &mut Files, gvisor: bool) -> Layout {
        if files.exists("/sys/fs/cgroup/memory.max") || files.exists("/sys/fs/cgroup/cpu.max") {
            // Only a group that is not the root has these files, so this is a container's own view.
            return Layout::Two(GROUPS.into());
        }
        if files.exists("/sys/fs/cgroup/memory/memory.limit_in_bytes") {
            let machine = Self::machine_memory(files);
            let limit = files.read("/sys/fs/cgroup/memory/memory.limit_in_bytes").and_then(kernel::number);
            let quota = files.read("/sys/fs/cgroup/cpu/cpu.cfs_quota_us").and_then(kernel::number);
            let marked = ["/.dockerenv", "/run/.containerenv"].iter().any(|f| files.exists(f));
            let limited = limit.zip(machine).is_some_and(|(limit, machine)| limit < machine) || quota.is_some();
            return if gvisor || marked || limited { Layout::One } else { Layout::Machine(None) };
        }
        // A container that sees the groups of the whole machine: its own is named after its runtime.
        let own = files.read("/proc/self/cgroup").and_then(kernel::own_group).and_then(|g| std::str::from_utf8(g).ok()).map(str::to_owned);
        let runtimes = ["docker", "kubepods", "libpod", "containerd", "crio", "lxc"];
        if let Some(own) = own.filter(|own| runtimes.iter().any(|r| own.contains(r)) && !own.contains("..")) {
            let folder = format!("{GROUPS}{}", own.trim_end_matches('/'));
            if files.exists(&format!("{folder}/memory.max")) {
                return Layout::Two(folder);
            }
        }
        // E2B puts everything that is started through its API into this group and limits its memory below that of the machine.
        let work = format!("{GROUPS}/user");
        let limited = files.exists("/run/e2b") && files.read(&format!("{work}/memory.max")).and_then(kernel::number).is_some();
        Layout::Machine(limited.then_some(work))
    }

    fn machine_memory(files: &mut Files) -> Option<u64> {
        files.read("/proc/meminfo").and_then(|m| kernel::keyed(m, "MemTotal")).map(|kb| kb.saturating_mul(1024))
    }

    /// What the user said about the size.
    pub fn stated(&self) -> Stated {
        self.stated
    }

    /// Whether this is a container, where the files in `/proc` may be those of the machine.
    pub fn contained(&self) -> bool {
        !matches!(self.layout, Layout::Machine(_))
    }

    /// Whether the machine's own numbers (load, stolen time, open files) are about this sandbox:
    /// in a virtual machine, and in a container that has one mostly for itself.
    pub fn owns_machine(&self, files: &mut Files) -> bool {
        match &self.layout {
            Layout::Machine(_) => true,
            _ if self.gvisor => false,
            _ => {
                let limit = self.group_limit(files);
                let machine = Self::machine_memory(files);
                limit.zip(machine).is_some_and(|(limit, machine)| limit >= machine / 2)
            }
        }
    }

    /// The folder with this group's files, for cgroup v2.
    pub fn group(&self) -> Option<&str> {
        match &self.layout {
            Layout::Two(folder) => Some(folder),
            _ => None,
        }
    }

    /// The file whose `oom_kill` counts processes of this sandbox that were killed for memory.
    pub fn kill_counter(&self) -> String {
        match &self.layout {
            Layout::Machine(_) => "/proc/vmstat".into(),
            Layout::Two(folder) => format!("{folder}/memory.events"),
            Layout::One => format!("{GROUPS}/memory/memory.oom_control"),
        }
    }

    /// A file that the kernel marks as changed when something is killed for memory.
    pub fn kill_alarm(&self) -> Option<String> {
        match &self.layout {
            Layout::Machine(work) => work.as_ref().map(|w| format!("{w}/memory.events")),
            Layout::Two(folder) => Some(format!("{folder}/memory.events")),
            Layout::One => None,
        }
    }

    /// The folder of the group whose memory runs out first, for cgroup v2.
    fn memory_folder(&self) -> Option<&str> {
        match &self.layout {
            Layout::Two(folder) | Layout::Machine(Some(folder)) => Some(folder),
            _ => None,
        }
    }

    /// A gauge for the memory of this group. `None` without a limit, or where only version 1 is there.
    pub fn gauge(&self, files: &mut Files) -> Option<Gauge> {
        let limit = self.group_limit(files)?;
        let folder = self.memory_folder()?;
        let open = |name: &str| files::open(&files.path(&format!("{folder}/{name}")));
        let mut gauge = Gauge { limit, current: open("memory.current")?, stat: open("memory.stat")?, events: open("memory.events")?, buffer: vec![0; 8192] };
        // The kernel makes a buffer for each open file when it is read for the first time, and keeps it.
        // That has to happen while there is room.
        Gauge::read(&gauge.current, &mut gauge.buffer)?;
        Gauge::read(&gauge.stat, &mut gauge.buffer)?;
        Gauge::read(&gauge.events, &mut gauge.buffer)?;
        Some(gauge)
    }

    /// For quick looks at the memory in use, from the same place as [`Limits::memory`].
    pub fn level(&self, files: &Files) -> Option<Level> {
        let open = |path: &str| files::open(&files.path(path));
        let machine = || Level::of(Place::Machine(open("/proc/meminfo")?));
        let two = |folder: &str| {
            let stat = open(&format!("{folder}/memory.stat"));
            Level::of(Place::Group { usage: open(&format!("{folder}/memory.current"))?, stat, droppable: &DROPPABLE })
        };
        match &self.layout {
            Layout::Two(folder) => two(folder),
            Layout::Machine(Some(folder)) => two(folder).or_else(machine),
            Layout::Machine(None) => machine(),
            Layout::One => {
                let usage = open("/sys/fs/cgroup/memory/memory.usage_in_bytes")?;
                Level::of(Place::Group { usage, stat: open("/sys/fs/cgroup/memory/memory.stat"), droppable: &DROPPABLE_ONE })
            }
        }
    }

    fn group_limit(&self, files: &mut Files) -> Option<u64> {
        let folder = match &self.layout {
            Layout::Two(folder) | Layout::Machine(Some(folder)) => folder,
            Layout::One => return files.read("/sys/fs/cgroup/memory/memory.limit_in_bytes").and_then(kernel::number),
            Layout::Machine(None) => return None,
        };
        // Over memory.high the kernel holds every process back until it gives memory up: nobody gets past it.
        ["max", "high"].iter().filter_map(|f| files.read(&format!("{folder}/memory.{f}")).and_then(kernel::number)).min()
    }

    /// Memory in use and the real limit.
    pub fn memory(&self, files: &mut Files) -> Memory {
        let machine = files.read("/proc/meminfo").map(|m| {
            let bytes = |key| kernel::keyed(m, key).map(|kb| kb.saturating_mul(1024));
            let used = |all, free| Some(bytes(all)?.saturating_sub(bytes(free)?));
            (bytes("MemTotal"), machine_used(m), used("SwapTotal", "SwapFree").filter(|_| bytes("SwapTotal") != Some(0)))
        });
        let (machine, machine_used, machine_swap) = machine.unwrap_or_default();
        let limit = self.group_limit(files);
        let below = limit.filter(|&limit| limit > 0 && machine.is_none_or(|machine| limit < machine));
        let (used, swap) = match &self.layout {
            Layout::Machine(None) => (machine_used, machine_swap),
            Layout::Machine(Some(folder)) => (Self::group_memory(files, folder).or(machine_used), machine_swap),
            Layout::Two(folder) => (Self::group_memory(files, folder), files.read(&format!("{folder}/memory.swap.current")).and_then(kernel::number)),
            Layout::One => (Self::group_memory_one(files), None),
        };
        // Without a limit of its own a container may use the machine's memory. On a very large machine, or where
        // the kernel is only imitated, that number says nothing about the sandbox: better none than a wrong one.
        let unseen = below.is_none() && self.contained() && (self.gvisor || machine.is_none_or(|m| m > 64 << 30));
        let seen = if unseen { None } else { below.or(machine) };
        Memory { used, total: self.stated.memory.or(seen), swap }
    }

    /// All memory charged to the group, without what the kernel can drop.
    fn group_memory(files: &mut Files, folder: &str) -> Option<u64> {
        let current = files.read(&format!("{folder}/memory.current")).and_then(kernel::number)?;
        let drop = files.read(&format!("{folder}/memory.stat")).map_or(0, |stat| droppable(stat, &DROPPABLE));
        Some(current.saturating_sub(drop))
    }

    fn group_memory_one(files: &mut Files) -> Option<u64> {
        let current = files.read("/sys/fs/cgroup/memory/memory.usage_in_bytes").and_then(kernel::number)?;
        let drop = files.read("/sys/fs/cgroup/memory/memory.stat").map_or(0, |stat| droppable(stat, &DROPPABLE_ONE));
        Some(current.saturating_sub(drop))
    }

    /// Processors this sandbox may use.
    pub fn cores(&self, files: &mut Files) -> Option<f64> {
        if self.stated.cpus.is_some() {
            return self.stated.cpus;
        }
        let listed = files.read("/proc/stat").and_then(kernel::cpu_count);
        let (set, quota) = match &self.layout {
            Layout::Machine(_) => (None, None),
            Layout::Two(folder) => (
                files.read(&format!("{folder}/cpuset.cpus.effective")).and_then(kernel::cpu_list),
                files.read(&format!("{folder}/cpu.max")).and_then(kernel::cpu_max),
            ),
            Layout::One => {
                let period = files.read("/sys/fs/cgroup/cpu/cpu.cfs_period_us").and_then(kernel::number);
                let quota = files.read("/sys/fs/cgroup/cpu/cpu.cfs_quota_us").and_then(kernel::number);
                (files.read("/sys/fs/cgroup/cpuset/cpuset.cpus").and_then(kernel::cpu_list), quota.zip(period).and_then(|(q, p)| kernel::cpu_share(q, p)))
            }
        };
        let whole = [set, listed].into_iter().flatten().min().map(|n| n as f64);
        [whole, quota].into_iter().flatten().reduce(f64::min)
    }

    /// Processor time used by the group so far, in microseconds. `None` where `/proc/stat` is right instead.
    pub fn group_cpu_time(&self, files: &mut Files) -> Option<u64> {
        match &self.layout {
            Layout::Machine(_) => None,
            Layout::Two(folder) => files.read(&format!("{folder}/cpu.stat")).and_then(|s| kernel::keyed(s, "usage_usec")),
            Layout::One => files.read("/sys/fs/cgroup/cpuacct/cpuacct.usage").and_then(kernel::number).map(|ns| ns / 1000),
        }
    }

    /// Periods in which the limit held the group back, and all periods in which it wanted to run.
    pub fn held_back(&self, files: &mut Files) -> Option<(u64, u64)> {
        let stat = match &self.layout {
            Layout::Machine(_) => return None,
            Layout::Two(folder) => files.read(&format!("{folder}/cpu.stat"))?,
            Layout::One => files.read("/sys/fs/cgroup/cpu/cpu.stat")?,
        };
        Some((kernel::keyed(stat, "nr_throttled")?, kernel::keyed(stat, "nr_periods")?))
    }
}
