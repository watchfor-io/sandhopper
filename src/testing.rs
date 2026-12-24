//! Help for the unit tests: dice that can be thrown again, and files captured in real sandboxes.

use std::path::{Path, PathBuf};

/// Random numbers from a seed, so that a failure can be repeated.
pub struct Dice(u64);

impl Dice {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    pub fn roll(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    pub fn below(&mut self, end: usize) -> usize {
        (self.roll() >> 16) as usize % end.max(1)
    }

    pub fn bytes(&mut self, most: usize) -> Vec<u8> {
        (0..self.below(most)).map(|_| self.roll() as u8).collect()
    }

    /// Cuts, repeats, swaps and garbles a file a few times.
    pub fn spoil(&mut self, file: &mut Vec<u8>) {
        const NASTY: [&[u8]; 14] = [
            b"-1",
            b"18446744073709551615",
            b"18446744073709551616",
            b"99999999999999999999999999999",
            b"\xff\xfe",
            b"\0",
            b"\n",
            b" ",
            b"(",
            b")",
            b"max",
            b"-",
            b":",
            b"nan",
        ];
        for _ in 0..=self.below(4) {
            let (a, b) = (self.below(file.len() + 1), self.below(file.len() + 1));
            let (from, to) = (a.min(b), a.max(b).min(a.min(b) + 64));
            match self.below(6) {
                0 => file.truncate(from),
                1 => drop(file.drain(from..to)),
                2 => {
                    let part = file[from..to].to_vec();
                    file.splice(to..to, part);
                }
                3 => {
                    let nasty = NASTY[self.below(NASTY.len())];
                    file.splice(from..to, nasty.iter().copied());
                }
                4 => {
                    if let Some(byte) = file.get_mut(from) {
                        *byte = self.roll() as u8;
                    }
                }
                _ => {
                    // Replace a whole number by a nasty one.
                    if let Some(start) = file.iter().skip(from).position(u8::is_ascii_digit).map(|i| i + from) {
                        let end = file.iter().skip(start).position(|c| !c.is_ascii_digit()).map_or(file.len(), |i| i + start);
                        file.splice(start..end, NASTY[self.below(4)].iter().copied());
                    }
                }
            }
        }
    }
}

/// The folder with the files of one captured sandbox.
pub fn captured(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

/// Every captured file.
pub fn captured_files() -> Vec<Vec<u8>> {
    fn walk(folder: &Path, files: &mut Vec<Vec<u8>>) {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            if entry.path().is_dir() {
                walk(&entry.path(), files);
            } else {
                files.extend(std::fs::read(entry.path()));
            }
        }
    }
    let mut files = Vec::new();
    walk(&captured(""), &mut files);
    files
}

/// A folder that stands for `/`, which a test may change. It goes away with this value.
pub struct Place(PathBuf);

impl Place {
    /// An empty one. `name` has to differ from test to test.
    pub fn new(name: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("sandhopper-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }

    /// A copy of a captured sandbox.
    pub fn copy(captured_one: &str, name: &str) -> Self {
        fn copy(from: &Path, to: &Path) {
            std::fs::create_dir_all(to).unwrap();
            for entry in std::fs::read_dir(from).unwrap().flatten() {
                let to = to.join(entry.file_name());
                if entry.path().is_dir() {
                    copy(&entry.path(), &to);
                } else {
                    std::fs::write(to, std::fs::read(entry.path()).unwrap()).unwrap();
                }
            }
        }
        let place = Self::new(name);
        copy(&captured(captured_one), &place.0);
        place
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn write(&self, path: &str, content: impl AsRef<[u8]>) {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// Changes one text in a file. It has to be there.
    pub fn change(&self, path: &str, from: &str, to: &str) {
        let old = std::fs::read_to_string(self.0.join(path)).unwrap();
        assert!(old.contains(from), "{path} has no {from:?}");
        self.write(path, old.replacen(from, to, 1));
    }

    pub fn remove(&self, path: &str) {
        let path = self.0.join(path);
        if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) }.unwrap();
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
