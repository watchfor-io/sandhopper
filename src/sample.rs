//! What is measured, and how it is written into a report.

use crate::json::Writer;

macro_rules! numbers {
    ($($(#[$doc:meta])* $field:ident = $name:literal, $places:literal;)*) => {
        /// The numbers of one moment. What cannot be known stays `None` and is left out of the report.
        #[derive(Debug, Clone, Default, PartialEq)]
        pub struct Numbers { $($(#[$doc])* pub $field: Option<f64>,)* }

        impl Numbers {
            fn write(&self, out: &mut Writer) {
                $(if let Some(value) = self.$field.filter(|v| v.is_finite()) { out.number($name, value, $places); })*
            }
        }
    };
}

numbers! {
    /// Processor use, % of what the sandbox may use.
    cpu = "cpu", 1;
    /// Processors it may use.
    cores = "cores", 3;
    /// Share of the time in which the limit held it back, %.
    held_back = "thr", 1;
    /// Taken by other machines on the same host, %.
    steal = "steal", 1;
    /// Load of the last minute.
    load = "load", 2;
    /// Memory in use, bytes.
    memory_used = "mem_used", 0;
    /// The real memory limit, bytes.
    memory_total = "mem_total", 0;
    /// Swap in use, bytes.
    swap_used = "swap_used", 0;
    /// Share of the last 10 s in which something waited for the processor, %.
    pressure_cpu = "psi_cpu", 2;
    /// The same for memory.
    pressure_memory = "psi_mem", 2;
    /// The same for disks.
    pressure_disk = "psi_io", 2;
    /// Idle, waiting for a disk, %.
    iowait = "iowait", 1;
    /// Bytes used on the fullest writable disk.
    disk_used = "disk_used", 0;
    /// Bytes that fit on it.
    disk_total = "disk_total", 0;
    /// Inodes used on it, %.
    inodes = "inodes", 1;
    /// Bytes read from disks per second.
    disk_read = "dr", 0;
    /// Bytes written to disks per second.
    disk_written = "dw", 0;
    /// Bytes received per second.
    received = "rx", 0;
    /// Bytes sent per second.
    sent = "tx", 0;
    /// TCP segments sent again, % of all sent.
    resent = "retr", 2;
    /// The agent's own last name lookup, ms.
    dns = "dns_ms", 1;
    /// Its last connection, ms.
    tcp = "tcp_ms", 1;
    /// Its last TLS handshake, ms.
    tls = "tls_ms", 1;
    /// Its last request, from the first byte sent to the answer, ms.
    push = "push_ms", 1;
    /// Processes.
    processes = "procs", 0;
    /// Dead processes that nobody collected.
    zombies = "zombies", 0;
    /// Open files, % of what the system allows.
    open_files = "fds", 2;
}

/// A process that stands out.
#[derive(Debug, Clone, PartialEq)]
pub struct Top {
    /// Its name, never its arguments.
    pub name: String,
    /// How much it uses.
    pub value: f64,
}

/// One moment.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sample {
    /// Seconds since 1970 by the clock of the sandbox.
    pub time: i64,
    /// The numbers.
    pub numbers: Numbers,
    /// Mount point of the fullest writable disk.
    pub disk_at: String,
    /// The busiest process, in % of one processor.
    pub top_cpu: Option<Top>,
    /// The largest process, in bytes.
    pub top_memory: Option<Top>,
}

impl Sample {
    /// Writes it as one JSON object.
    pub fn write(&self, out: &mut Writer) {
        out.open('{');
        out.whole("t", self.time);
        self.numbers.write(out);
        if !self.disk_at.is_empty() {
            out.text("disk_at", &self.disk_at);
        }
        for (key, top) in [("top_cpu", &self.top_cpu), ("top_mem", &self.top_memory)] {
            if let Some(top) = top {
                out.key(key);
                out.open('{');
                out.text("n", &top.name);
                out.number("v", top.value, 1);
                out.close('}');
            }
        }
        out.close('}');
    }
}

/// Something that happened.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// Seconds since 1970 by the clock of the sandbox.
    pub time: i64,
    /// `oom_kill`, `mem_high`, `disk_full`, `restore`, `clock` or `test`.
    pub kind: &'static str,
    /// How many, or how many seconds.
    pub count: Option<i64>,
    /// The process or the disk it happened to.
    pub who: String,
    /// Results of the speed test: name, value, digits after the point.
    pub values: Vec<(&'static str, f64, u32)>,
}

impl Event {
    /// An event without anything but its time and kind.
    pub fn new(time: i64, kind: &'static str) -> Self {
        Self { time, kind, count: None, who: String::new(), values: Vec::new() }
    }

    /// Writes it as one JSON object.
    pub fn write(&self, out: &mut Writer) {
        out.open('{');
        out.whole("t", self.time);
        out.text("k", self.kind);
        if let Some(count) = self.count {
            out.whole("n", count);
        }
        if !self.who.is_empty() {
            out.text("who", &self.who);
        }
        if !self.values.is_empty() {
            out.key("v");
            out.open('{');
            for (name, value, places) in &self.values {
                out.number(name, *value, *places);
            }
            out.close('}');
        }
        out.close('}');
    }
}
