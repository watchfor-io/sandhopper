//! Reading small files that may be hostile.

use crate::limits::Gauge;
use crate::sys::{self, Clock};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

/// Most bytes read from an ordinary file. Nothing the agent needs is larger.
const MOST: u64 = 64 * 1024;

/// Opens a file for reading without ever waiting: a named pipe in its place answers with nothing.
pub fn open(path: &Path) -> Option<File> {
    OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY).open(path).ok()
}

/// Reads at most `most` bytes of a file. `None` if it is missing or cannot be read.
pub fn read(path: &Path, most: u64) -> Option<Vec<u8>> {
    let mut content = Vec::new();
    open(path)?.take(most).read_to_end(&mut content).ok()?;
    Some(content)
}

/// Reads files below a root folder, which is `/` outside of tests, into one buffer that is used again.
///
/// It is also the gate that keeps the agent from asking the kernel for memory when the sandbox has none
/// left, see [`Gauge`]: then nothing is opened and every answer is `None`.
pub struct Files {
    root: PathBuf,
    buffer: Vec<u8>,
    gauge: Option<Gauge>,
    refused: bool,
}

impl Files {
    /// Files below `root`.
    pub fn below(root: &Path) -> Self {
        Self { root: root.to_owned(), buffer: Vec::with_capacity(4096), gauge: None, refused: false }
    }

    /// The real path of an absolute path.
    pub fn path(&self, path: &str) -> PathBuf {
        self.root.join(path.trim_start_matches('/'))
    }

    /// Looks at this gauge before anything is opened.
    pub fn watch_memory(&mut self, gauge: Option<Gauge>) {
        (self.gauge, self.refused) = (gauge, false);
    }

    /// Whether anything may be opened now. After a no it stays a no until [`Files::ask_again`], so
    /// that a series of questions is not answered in parts.
    pub fn allowed(&mut self) -> bool {
        self.refused = self.refused || self.full().is_some();
        !self.refused
    }

    /// Begins a new series of questions. Whether anything may be opened now.
    pub fn ask_again(&mut self) -> bool {
        self.refused = false;
        self.allowed()
    }

    /// Memory in use and the limit, if next to nothing is left.
    pub fn full(&mut self) -> Option<(u64, u64)> {
        self.gauge.as_mut().and_then(Gauge::full)
    }

    /// Processes of this group that were killed for memory so far. Costs no memory. `None` without a gauge.
    pub fn kills(&mut self) -> Option<u64> {
        self.gauge.as_mut().and_then(Gauge::kills)
    }

    /// After somebody was killed: sleeps until the dead have given their memory back, so long at most.
    pub fn wait_for_room(&mut self, at_most: Duration) {
        let until = sys::clock(Clock::Steady) + at_most;
        loop {
            // First the sleep: the kernel tells about a kill before it happens.
            std::thread::sleep(Duration::from_millis(20));
            if self.ask_again() || sys::clock(Clock::Steady) >= until {
                return;
            }
        }
    }

    /// The content, at most 64 KB of it. `None` if the file is missing, cannot be read or is empty.
    pub fn read(&mut self, path: &str) -> Option<&[u8]> {
        self.read_up_to(path, MOST)
    }

    /// The same with another limit.
    pub fn read_up_to(&mut self, path: &str, most: u64) -> Option<&[u8]> {
        self.buffer.clear();
        self.buffer.shrink_to(MOST as usize); // one large file must not cost memory for ever
        if !self.allowed() {
            return None;
        }
        let file = open(&self.path(path))?;
        file.take(most).read_to_end(&mut self.buffer).ok()?;
        (!self.buffer.is_empty()).then_some(self.buffer.as_slice())
    }

    /// Whether something is there.
    pub fn exists(&mut self, path: &str) -> bool {
        self.allowed() && self.path(path).exists()
    }

    /// When it was last changed, in milliseconds since 1970.
    pub fn changed(&mut self, path: &str) -> Option<u64> {
        let changed = self.allowed().then(|| std::fs::metadata(self.path(path)).ok()?.modified().ok())??;
        u64::try_from(changed.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_never_waits_and_never_swells() {
        let folder = std::env::temp_dir().join(format!("sandhopper-files-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let mut files = Files::below(&folder);
        assert_eq!(files.read("/missing"), None);
        std::fs::write(folder.join("empty"), "").unwrap();
        assert_eq!(files.read("/empty"), None);
        std::fs::write(folder.join("large"), vec![b'x'; 1_000_000]).unwrap();
        assert_eq!(files.read("/large").unwrap().len(), 65536);
        assert_eq!(files.read_up_to("/large", 300_000).unwrap().len(), 300_000);
        assert_eq!(files.read("/missing"), None);
        assert!(files.buffer.capacity() <= 65536);
        assert_eq!(files.read("/"), None); // a folder
        let pipe = folder.join("pipe");
        assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        assert_eq!(files.read("/pipe"), None); // would wait for ever without O_NONBLOCK
        assert_eq!(Files::below(Path::new("/")).read_up_to("/dev/zero", 5000).unwrap().len(), 5000);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
