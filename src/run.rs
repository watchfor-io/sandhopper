//! `sandhopper run -- command`: the command, and the agent beside it.
//!
//! Three processes. This one starts the command first, then the agent, and from
//! then on only passes signals on and collects the dead. Whatever happens to
//! the agent, the command does not notice.

use crate::agent;
use crate::keeper::{Keeper, Memo};
use crate::report::Run;
use crate::sys::{self, Clock, Ending, Fork, Signals};
use crate::text;
use std::ffi::{CString, OsStr, OsString};
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

/// Not found, as shells say it.
const NOT_FOUND: i32 = 127;
/// Found, but not a program that may be started.
const NOT_EXECUTABLE: i32 = 126;

/// What the agent beside a command knows about it.
pub struct Beside {
    /// Tells how the command ended. Closed without a word if this process was killed.
    pub pipe: File,
    /// The command, without its folder and arguments.
    pub name: String,
    /// When it was started, by the steady clock.
    pub begin: Duration,
}

impl Beside {
    /// Reads how it ended. Only when the pipe has something to say, or is closed.
    pub fn ending(mut self) -> Run {
        agent::read_ending(&mut self.pipe).unwrap_or_else(|| {
            // Whoever watches the command was killed, and the command goes down with it.
            let took = sys::clock(Clock::Steady).saturating_sub(self.begin);
            let milliseconds = u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
            Run { name: self.name, code: None, signal: Some(libc::SIGKILL), milliseconds }
        })
    }
}

/// Starts the command, then `agent` in a process of its own, and waits for the command.
/// Returns the exit code of the command.
pub fn run(command: &[OsString], agent: impl Fn(Beside, Memo)) -> i32 {
    let Some(arguments) = command.iter().map(|a| sys::c_string(a)).collect::<Option<Vec<CString>>>().filter(|a| !a.is_empty()) else {
        complain("there is no command to run");
        return NOT_FOUND;
    };
    let me = sys::own_pid();
    // Everything that can be passed on is held back and fetched one by one. What stops and continues
    // a process group is left alone, so that Ctrl-Z works as usual.
    let left_alone = [libc::SIGTSTP, libc::SIGTTIN, libc::SIGTTOU, libc::SIGCONT, libc::SIGSEGV, libc::SIGBUS, libc::SIGFPE, libc::SIGILL, libc::SIGABRT];
    let ours = Signals::all_but(&left_alone);
    let before = ours.hold();
    let children = sys::notice_children();
    let begin = sys::clock(Clock::Steady);

    let pid = match sys::fork() {
        Ok(Fork::Parent(pid)) => pid,
        Ok(Fork::Child) => {
            children.put_back();
            before.hold_only();
            if !sys::die_with(me, libc::SIGKILL) {
                sys::leave(128 + libc::SIGKILL);
            }
            sys::leave(become_command(&arguments));
        }
        Err(_) => {
            // No room for another process. Then the command takes the place of this one: it matters more.
            children.put_back();
            before.hold_only();
            return become_command(&arguments);
        }
    };

    // The command alone decides when input, output and errors are closed.
    sys::detach_stdio();
    sys::close_all_but(None);
    let name = command.first().map(|c| short_name(c)).unwrap_or_default();
    let mut keeper = Keeper::new(|pipe, memo| {
        // Its own session: Ctrl-C and the end of the terminal are meant for the command. All signals stay held
        // back: when somebody tells every process to stop, the agent still has to report how the command ended.
        sys::new_session();
        if let Some(pipe) = pipe {
            agent(Beside { pipe, name: name.clone(), begin }, memo);
        }
        0
    });
    keeper.start(true);
    keeper.settle();

    let ending = follow(pid, &ours, &mut keeper);
    let (code, signal) = match ending {
        Ending::Code(code) => (Some(code), None),
        Ending::Signal(signal) => (None, Some(signal)),
    };
    let took = sys::clock(Clock::Steady).saturating_sub(begin);
    keeper.say_goodbye(&Run { name: name.clone(), code, signal, milliseconds: u64::try_from(took.as_millis()).unwrap_or(u64::MAX) }, &ours);
    ending.exit_code()
}

fn complain(what: &str) {
    let _ = writeln!(std::io::stderr(), "sandhopper: {what}"); // eprintln! would panic if nobody reads any more
}

/// Turns this process into the command. Returns only if that is impossible.
fn become_command(arguments: &[CString]) -> i32 {
    let Some(program) = arguments.first() else { return NOT_FOUND };
    let mut error = sys::exec(program, arguments);
    if error.raw_os_error() == Some(libc::ENOEXEC) {
        // A script without a first line that names its interpreter: shells run it, so do we.
        let script: Vec<CString> = [CString::from(c"sh")].into_iter().chain(arguments.iter().cloned()).collect();
        error = sys::exec(c"/bin/sh", &script);
    }
    let name = text::clean(program.to_bytes());
    let (code, why) = match error.raw_os_error() {
        Some(libc::ENOENT) => (NOT_FOUND, "command not found".to_owned()),
        Some(libc::EACCES) => (NOT_EXECUTABLE, "permission denied".to_owned()),
        _ => (NOT_EXECUTABLE, error.to_string()),
    };
    complain(&format!("{name}: {why}"));
    code
}

/// Passes signals on until the command has ended, and collects everybody else's orphans on the way:
/// as the first process of a container this one inherits them all.
fn follow(pid: i32, signals: &Signals, keeper: &mut Keeper<impl Fn(Option<File>, Memo) -> i32>) -> Ending {
    let leader = sys::leads_session();
    loop {
        // Before the wait, too: several ended children can be behind one signal.
        while let Some((who, ending)) = sys::collect_child() {
            if who == pid {
                return ending;
            }
            keeper.collected(who, ending);
        }
        keeper.revive(true);
        let Some((signal, from_kernel)) = signals.next(keeper.pause()) else { continue };
        // What the terminal sends goes to the whole foreground group, the command included. Twice would be wrong.
        let by_terminal = from_kernel && matches!(signal, libc::SIGINT | libc::SIGQUIT | libc::SIGWINCH);
        let by_hangup = from_kernel && signal == libc::SIGHUP && !leader;
        if signal != libc::SIGCHLD && !by_terminal && !by_hangup {
            sys::kill(pid, signal);
        }
    }
}

/// The name under which the command is reported: never its folder or arguments.
fn short_name(command: &OsStr) -> String {
    text::clean(Path::new(command).file_name().unwrap_or(command).as_encoded_bytes())
}
