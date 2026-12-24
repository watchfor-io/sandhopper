//! What people see: few words, aligned, coloured only on a terminal.

use crate::sys::{self, For};
use std::io::{self, IsTerminal, Write};
use std::os::fd::AsFd;
use std::time::Duration;

/// Writes to standard output. A closed output is no reason to stop.
pub struct Page {
    colour: bool,
}

/// Width of the first column.
const COLUMN: usize = 13;

impl Page {
    /// Standard output, with colours if somebody sees them and has not asked to leave them out.
    pub fn new() -> Self {
        let plain = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) || std::env::var_os("TERM").is_some_and(|t| t == "dumb");
        Self { colour: !plain && io::stdout().is_terminal() }
    }

    fn painted(&self, colour: &str, text: &str) -> String {
        if self.colour { format!("\x1b[{colour}m{text}\x1b[0m") } else { text.to_owned() }
    }

    /// One line.
    pub fn line(&self, text: &str) {
        let _ = writeln!(io::stdout(), "{text}");
    }

    /// The title.
    pub fn title(&self, text: &str) {
        self.line(&format!("{}\n", self.painted("1", text)));
    }

    /// A name and what is known about it.
    pub fn fact(&self, name: &str, value: &str) {
        self.line(&format!("  {}{value}", self.painted("2", &format!("{name:<COLUMN$}"))));
    }

    /// Something that works.
    pub fn good(&self, name: &str, value: &str) {
        self.line(&format!("  {} {name:<COLUMN$}{value}", self.painted("32", "✓")));
    }

    /// Something that does not.
    pub fn bad(&self, name: &str, value: &str) {
        self.line(&format!("  {} {name:<COLUMN$}{value}", self.painted("31", "✗")));
    }

    /// Something to know.
    pub fn note(&self, name: &str, value: &str) {
        self.line(&format!("  {} {name:<COLUMN$}{value}", self.painted("33", "!")));
    }

    /// The conclusion.
    pub fn sum(&self, fine: bool, text: &str) {
        self.line(&format!("\n  {}", self.painted(if fine { "1;32" } else { "1;31" }, text)));
    }

    /// What to do next.
    pub fn hint(&self, text: &str) {
        self.line(&format!("  {text}"));
    }
}

impl Default for Page {
    fn default() -> Self {
        Self::new()
    }
}

/// Writes a line to standard error if there is room for it. Whoever started the agent with a pipe and
/// never reads it must not bring it to a halt.
pub fn say(line: &str) {
    let errors = io::stderr();
    if sys::wait(&[(Some(errors.as_fd()), For::Writing)], Some(Duration::ZERO)) & 1 != 0 {
        let _ = writeln!(errors.lock(), "sandhopper: {line}");
    }
}
