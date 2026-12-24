//! Keeps the agent alive where memory runs out.
//!
//! When nothing is left, the kernel kills the largest process. Until that one has given its memory back, whoever
//! asks for a page is next, and the agent may be the only one left who does. So it runs in a process of its own,
//! and this one, which only sleeps, starts it again: that a program was killed is what people want to know most.

use crate::agent;
use crate::files::Files;
use crate::limits::{Limits, Stated};
use crate::report::Run;
use crate::sys::{self, Clock, Ending, Fork, Signals};
use std::fs::File;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// How long after its end the agent is started again, at the earliest.
const PAUSE: Duration = Duration::from_millis(200);
/// How often this process looks whether there is memory again.
const LOOK: Duration = Duration::from_millis(100);
/// How long the agent gets for the last report. A little more than it takes for itself.
const GOODBYE: Duration = Duration::from_millis(2300);

/// How long the end of a command may be held back at most, if there is no memory to tell about it.
const NO_ROOM: Duration = Duration::from_secs(10);

/// A name of up to 64 bytes in whole numbers.
const NAME: usize = 8;

/// What the next agent has to know if this one is killed: one page of memory that both processes see.
/// Whatever is in it, nothing worse than a wrong name or number can come of it.
#[derive(Clone, Copy, Default)]
pub struct Memo(Option<&'static [AtomicU64; sys::SHARED]>);

/// The largest process of the last sample.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suspect {
    /// Its number.
    pub pid: u32,
    /// When it was started.
    pub started: u64,
    /// Its name.
    pub name: String,
}

impl Memo {
    /// An empty one.
    pub fn new() -> Self {
        Self(sys::shared_words())
    }

    fn put(self, at: usize, value: u64) {
        if let Some(word) = self.0.and_then(|words| words.get(at)) {
            word.store(value, Ordering::Relaxed);
        }
    }

    fn get(self, at: usize) -> u64 {
        self.0.and_then(|words| words.get(at)).map_or(0, |word| word.load(Ordering::Relaxed))
    }

    /// Notes how many kills are known, and who is the largest now.
    pub fn write(self, kills: Option<u64>, largest: Option<(u32, u64, &str)>) {
        self.put(0, kills.map_or(0, |n| n.saturating_add(1)));
        let (pid, started, name) = largest.unwrap_or_default();
        self.put(1, pid.into());
        self.put(2, started);
        for (at, part) in (4..4 + NAME).zip(name.as_bytes().chunks(8).chain(std::iter::repeat(&[][..]))) {
            let mut word = [0; 8];
            word.iter_mut().zip(part).for_each(|(to, from)| *to = *from);
            self.put(at, u64::from_ne_bytes(word));
        }
    }

    /// What the agent before this one wrote.
    pub fn read(self) -> (Option<u64>, Option<Suspect>) {
        let bytes: Vec<u8> = (4..4 + NAME).flat_map(|at| self.get(at).to_ne_bytes()).take_while(|&b| b != 0).collect();
        let name = String::from_utf8_lossy(&bytes).into_owned();
        let suspect = u32::try_from(self.get(1)).ok().filter(|&pid| pid > 0).map(|pid| Suspect { pid, started: self.get(2), name });
        (self.get(0).checked_sub(1), suspect)
    }

    /// The agent was killed for memory.
    pub fn agent_died(self) {
        self.put(3, self.get(3).saturating_add(1));
    }

    /// How many agents were killed for memory and nobody was told.
    pub fn deaths(self) -> u64 {
        self.get(3)
    }

    /// Now it was told.
    pub fn forget_deaths(self) {
        self.put(3, 0);
    }
}

struct Child {
    pid: i32,
    /// Tells it how the command ended.
    pipe: Option<File>,
}

/// Starts the agent, and again if it was killed for memory. `F` is the agent and gives its exit code.
pub struct Keeper<F: Fn(Option<File>, Memo) -> i32> {
    agent: F,
    memo: Memo,
    files: Files,
    child: Option<Child>,
    /// Kills for memory so far.
    kills: Option<u64>,
    /// When to start it again.
    again: Option<Duration>,
}

impl<F: Fn(Option<File>, Memo) -> i32> Keeper<F> {
    /// Does nothing yet.
    pub fn new(agent: F) -> Self {
        Self { agent, memo: Memo::new(), files: Files::below(Path::new("/")), child: None, kills: None, again: None }
    }

    /// Starts the agent, with a pipe if it is to hear how a command ended.
    pub fn start(&mut self, piped: bool) {
        self.again = None;
        let (reader, writer) = if piped {
            let Ok((reader, writer)) = std::io::pipe() else { return };
            (Some(File::from(OwnedFd::from(reader))), Some(File::from(OwnedFd::from(writer))))
        } else {
            (None, None)
        };
        match sys::fork() {
            Ok(Fork::Parent(pid)) => self.child = Some(Child { pid, pipe: writer }),
            Ok(Fork::Child) => {
                drop(writer);
                self.files.watch_memory(None);
                sys::leave((self.agent)(reader, self.memo));
            }
            Err(_) => {}
        }
    }

    /// Prepares for the worst: from now on this process needs no new memory to wait, and little to act.
    pub fn settle(&mut self) {
        let limits = Limits::find(&mut self.files, Stated::default());
        let gauge = limits.gauge(&mut self.files);
        self.files.watch_memory(gauge);
        // The kernel kills the largest first, and next to a shell this process must never be that: as the first process
        // of a container it would take everything with it. So it keeps only what the following needs, which is all it
        // does until an agent ends.
        sys::shed_program();
        let kills = self.files.kills();
        self.kills = self.kills.or(kills);
        self.files.ask_again();
        sys::keep_in_memory();
    }

    /// Whether an agent is there.
    pub fn has_agent(&self) -> bool {
        self.child.is_some()
    }

    /// A child has ended. If it was the agent and it is not to come back, this gives its ending.
    pub fn collected(&mut self, who: i32, ending: Ending) -> Option<Ending> {
        self.child.take_if(|child| child.pid == who)?;
        // Somebody may also have killed it on purpose.
        let kills = self.files.kills();
        let for_memory = ending == Ending::Signal(libc::SIGKILL) && kills > self.kills;
        self.kills = kills;
        if !for_memory {
            return Some(ending);
        }
        self.memo.agent_died();
        self.again = Some(sys::clock(Clock::Steady) + PAUSE);
        None
    }

    /// How long to wait at most until [`Keeper::revive`].
    pub fn pause(&self) -> Option<Duration> {
        self.again.map(|at| at.saturating_sub(sys::clock(Clock::Steady)))
    }

    /// Starts it again if it is time and there is memory.
    pub fn revive(&mut self, piped: bool) {
        let now = sys::clock(Clock::Steady);
        if self.again.is_none_or(|at| now < at) {
            return;
        }
        if self.files.ask_again() {
            self.start(piped);
            self.settle();
        } else {
            self.again = Some(now + LOOK);
        }
    }

    /// Tells the agent how the command ended, and gives it a moment for its last report.
    /// Whoever cannot wait sends another signal.
    pub fn say_goodbye(&mut self, run: &Run, signals: &Signals) {
        if run.signal == Some(libc::SIGKILL) || run.code == Some(128 + libc::SIGKILL) {
            // Perhaps for memory. Then even a few bytes into a pipe can be too much now.
            self.files.wait_for_room(PAUSE);
        }
        let begin = sys::clock(Clock::Steady);
        let mut until = begin + GOODBYE;
        loop {
            while let Some((who, ending)) = sys::collect_child() {
                if self.collected(who, ending).is_some() {
                    return;
                }
            }
            self.revive(true);
            if self.again.is_some() {
                // The agent was killed, too, and there is no room for the next one yet. It would be the only one
                // who can say why the command died, so its time begins when it is there.
                until = (sys::clock(Clock::Steady) + GOODBYE).min(begin + NO_ROOM);
            }
            if let Some(mut pipe) = self.child.as_mut().and_then(|child| child.pipe.take()) {
                let _ = pipe.write_all(&agent::write_ending(run));
            }
            let left = until.saturating_sub(sys::clock(Clock::Steady));
            if left.is_zero() || (self.child.is_none() && self.again.is_none()) {
                break;
            }
            let next = signals.next(Some(self.pause().map_or(left, |pause| pause.min(left))));
            if matches!(next, Some((libc::SIGTERM | libc::SIGINT | libc::SIGQUIT | libc::SIGHUP, _))) {
                break;
            }
        }
        if let Some(child) = self.child.take() {
            sys::kill(child.pid, libc::SIGKILL);
        }
    }
}

/// Keeps the agent running until it ends by itself or somebody stops this process. Gives back the exit code.
pub fn keep(agent: impl Fn(Memo) -> i32) -> i32 {
    let me = sys::own_pid();
    let stop = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGQUIT];
    let signals = Signals::of(&[libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGQUIT, libc::SIGCHLD]);
    let _ = signals.hold();
    let _ = sys::notice_children();
    let mut keeper = Keeper::new(|_, memo| {
        // If this process is killed, the agent says goodbye by itself.
        if sys::die_with(me, libc::SIGTERM) { agent(memo) } else { 0 }
    });
    keeper.start(false);
    if !keeper.has_agent() {
        return agent(Memo::default()); // no room for a second process
    }
    keeper.settle();
    loop {
        // As the first process of a container this one inherits orphans, too.
        while let Some((who, ending)) = sys::collect_child() {
            if let Some(ending) = keeper.collected(who, ending) {
                return ending.exit_code();
            }
        }
        keeper.revive(false);
        match (signals.next(keeper.pause()), &keeper.child) {
            (Some((signal, _)), Some(child)) if stop.contains(&signal) => sys::kill(child.pid, signal),
            (Some((signal, _)), None) if stop.contains(&signal) => return 0,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_memo_outlives_the_one_who_wrote_it() {
        let memo = Memo::new();
        assert_eq!(memo.read(), (None, None));
        memo.write(Some(0), None);
        assert_eq!(memo.read(), (Some(0), None));
        let long = "ž".repeat(40);
        memo.write(Some(7), Some((42, 9, &long)));
        let (kills, suspect) = memo.read();
        let suspect = suspect.unwrap();
        assert_eq!((kills, suspect.pid, suspect.started, suspect.name), (Some(7), 42, 9, "ž".repeat(32)));
        memo.write(None, Some((42, 9, "tail")));
        assert_eq!(memo.read(), (None, Some(Suspect { pid: 42, started: 9, name: "tail".into() })));
        memo.agent_died();
        memo.agent_died();
        assert_eq!(memo.deaths(), 2);
        memo.forget_deaths();
        assert_eq!(memo.deaths(), 0);
        // Without shared memory everything works, only nothing is remembered.
        Memo::default().write(Some(1), None);
        assert_eq!(Memo::default().read(), (None, None));
    }
}
