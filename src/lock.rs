//! One agent per sandbox, without writing a file.

use std::fs::{File, TryLockError};

/// Held as long as the value lives, across `fork`, too.
pub struct Lock(Option<File>);

impl Lock {
    /// Takes the lock. `None` if another agent has it. Where locks do not work, everybody gets one.
    pub fn take() -> Option<Self> {
        // The process namespace itself is what is locked: the kernel shows the same file to everybody in this
        // sandbox, and another one to other containers on the same machine.
        let Ok(file) = File::open("/proc/self/ns/pid") else { return Some(Self(None)) };
        match file.try_lock() {
            Ok(()) => Some(Self(Some(file))),
            Err(TryLockError::WouldBlock) => None,
            Err(TryLockError::Error(_)) => Some(Self(None)),
        }
    }

    /// The descriptor that has to stay open.
    pub fn file(&self) -> Option<&File> {
        self.0.as_ref()
    }
}
