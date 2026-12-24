//! The system calls that the standard library does not offer.
//!
//! This is the only module with `unsafe` in it. Every function here is safe to
//! call from outside: it takes and returns ordinary Rust values.
#![allow(unsafe_code)]

use std::ffi::{CStr, CString, OsStr, OsString, c_char, c_int, c_long, c_void};
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::time::Duration;
use zeroize::Zeroizing;

fn check(result: c_int) -> io::Result<c_int> {
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(result) }
}

fn owned(fd: c_int) -> io::Result<File> {
    let fd = check(fd)?;
    // SAFETY: the kernel has just handed out this descriptor and nobody else knows it.
    Ok(File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
}

fn timespec(d: Duration) -> libc::timespec {
    // SAFETY: timespec is plain numbers (with padding on some targets), so zeros are valid.
    let mut t: libc::timespec = unsafe { std::mem::zeroed() };
    // Not `libc::time_t`: that name is about to change its size on 32-bit systems, which this is not for.
    t.tv_sec = c_long::try_from(d.as_secs()).unwrap_or(c_long::MAX);
    t.tv_nsec = d.subsec_nanos().into();
    t
}

// ---- the process itself

/// The arguments that the C runtime passed to `main`.
///
/// # Safety
/// `argv` must point to `argc` pointers to C strings that stay valid, which is what `main` gets.
pub unsafe fn arguments(argc: c_int, argv: *const *const c_char) -> Vec<OsString> {
    (0..usize::try_from(argc).unwrap_or(0))
        .map_while(|i| {
            // SAFETY: i is below argc, and the caller promises that these pointers can be read.
            let one = unsafe { *argv.add(i) };
            if one.is_null() {
                return None;
            }
            // SAFETY: not null, and a C string as promised by the caller.
            Some(OsStr::from_bytes(unsafe { CStr::from_ptr(one) }.to_bytes()).to_owned())
        })
        .collect()
}

unsafe extern "C" {
    static mut environ: *mut *mut c_char;
}

/// Takes a variable out of the environment: its value is overwritten where the
/// kernel put it (so `/proc/<pid>/environ` shows zeros) and later children do
/// not inherit it. Call it before any thread exists.
pub fn take_variable(name: &str) -> Option<Zeroizing<Vec<u8>>> {
    let mut first = None;
    // SAFETY: environ is null or a null-terminated array of C strings, set up by the C runtime.
    // There is only one thread, so nothing changes it meanwhile. Bytes are written only between
    // the start and the end of a string, and the array only shrinks, its final null included.
    unsafe {
        let mut at = environ;
        while !at.is_null() && !(*at).is_null() {
            let length = libc::strlen(*at);
            let entry = std::slice::from_raw_parts((*at).cast::<u8>(), length);
            let value = entry.strip_prefix(name.as_bytes()).and_then(|rest| rest.strip_prefix(b"="));
            let Some(value) = value.map(<[u8]>::to_vec) else {
                at = at.add(1);
                continue;
            };
            for i in length - value.len()..length {
                (*at).add(i).write_volatile(0);
            }
            // The first one counts, as in getenv. A hostile parent may pass the name more than once.
            first.get_or_insert(Zeroizing::new(value));
            let mut hole = at;
            while !(*hole).is_null() {
                *hole = *hole.add(1);
                hole = hole.add(1);
            }
        }
    }
    first
}

/// This thread and those it starts step back behind others: they never interrupt a running program, and get less
/// of the processor if somebody else wants it, too. Not `SCHED_IDLE`: beside 100 busy processes such a thread got no
/// turn for more than a minute, and a sandbox that is only busy would look dead.
pub fn step_back() {
    // SAFETY: plain system calls with a live, zeroed parameter. musl's wrapper for the
    // first one always fails, so it is called directly.
    unsafe {
        let parameter: libc::sched_param = std::mem::zeroed();
        libc::syscall(libc::SYS_sched_setscheduler, 0, libc::SCHED_BATCH, &raw const parameter);
        libc::nice(5);
    }
}

/// No core files, and no reading of this process's memory by others of the same user.
pub fn keep_memory_private() {
    // Not with a limit for core files as well: a command would inherit that and could never raise it again.
    // This flag alone prevents them, and it ends when the process becomes another program.
    // SAFETY: no pointers involved.
    unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
}

/// Keeps what this process has in memory there, so that using it again costs nothing when no memory is left.
/// Where that is not allowed, or only for less, everything works as before.
pub fn keep_in_memory() {
    const ON_FAULT: c_int = 4; // MCL_ONFAULT, which the libc crate has not got for musl: nothing is loaded for this
    // SAFETY: no pointers involved.
    unsafe { libc::mlockall(libc::MCL_CURRENT | ON_FAULT) };
}

/// Gives back what this process holds of its own program file. What it needs again comes back by itself, page by
/// page, so afterwards it is as small as the part of the program that it really uses.
pub fn shed_program() {
    extern "C" fn each(object: *mut libc::dl_phdr_info, _: libc::size_t, _: *mut c_void) -> c_int {
        let page = usize::try_from(page_size()).unwrap_or(4096);
        // SAFETY: the C library hands over a valid description, with the headers of a program that stays loaded.
        let (base, headers) = unsafe {
            let object = &*object;
            (object.dlpi_addr as usize, std::slice::from_raw_parts(object.dlpi_phdr, usize::from(object.dlpi_phnum)))
        };
        for header in headers.iter().filter(|h| h.p_type == libc::PT_LOAD && h.p_flags & libc::PF_W == 0) {
            let begin = base.wrapping_add(header.p_vaddr as usize);
            let end = begin.saturating_add(header.p_filesz as usize) / page * page;
            let begin = begin.next_multiple_of(page);
            if begin < end {
                // SAFETY: whole pages of one part of the program file that can only be read or run. Nobody can have
                // changed them, so they are loaded again from the file with the same content.
                unsafe { libc::madvise(begin as *mut c_void, end - begin, libc::MADV_DONTNEED) };
            }
        }
        1 // only the first one, the program itself
    }
    // SAFETY: the function above fits, and nothing is handed through. What is locked cannot be given back.
    unsafe {
        libc::munlockall();
        libc::dl_iterate_phdr(Some(each), std::ptr::null_mut());
    }
}

/// How many numbers [`shared_words`] has.
pub const SHARED: usize = 16;

/// Some numbers that this process and those it starts by `fork` see in common, all 0 at first. They stay for ever.
pub fn shared_words() -> Option<&'static [AtomicU64; SHARED]> {
    let size = size_of::<[AtomicU64; SHARED]>();
    // SAFETY: a new mapping at a place that the kernel chooses touches nothing that exists.
    let place = unsafe { libc::mmap(std::ptr::null_mut(), size, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED | libc::MAP_ANONYMOUS, -1, 0) };
    if place == libc::MAP_FAILED {
        return None;
    }
    // SAFETY: the mapping is large enough, begins at a page, is full of zeros, which are valid numbers, and is
    // never taken away. Several processes may change it, but only through these atomic numbers.
    unsafe { place.cast::<[AtomicU64; SHARED]>().as_ref() }
}

/// Bytes per memory page.
pub fn page_size() -> u64 {
    // SAFETY: no pointers involved.
    u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(4096)
}

/// Clock ticks per second in `/proc/<pid>/stat`.
pub fn ticks_per_second() -> u64 {
    // SAFETY: no pointers involved.
    u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).unwrap_or(100).max(1)
}

// ---- clocks

/// The clocks the agent compares with each other.
#[derive(Clone, Copy)]
pub enum Clock {
    /// Time of day. Somebody may set it.
    Wall,
    /// Runs evenly, stands still while the machine sleeps.
    Steady,
    /// Like `Steady`, but counts the sleep.
    Boot,
}

/// Reads a clock. Zero if the kernel does not have it.
pub fn clock(which: Clock) -> Duration {
    let id = match which {
        Clock::Wall => libc::CLOCK_REALTIME,
        Clock::Steady => libc::CLOCK_MONOTONIC,
        Clock::Boot => libc::CLOCK_BOOTTIME,
    };
    let mut t = timespec(Duration::ZERO);
    // SAFETY: t is a live local that the call fills in.
    if unsafe { libc::clock_gettime(id, &raw mut t) } != 0 {
        return Duration::ZERO;
    }
    Duration::new(u64::try_from(t.tv_sec).unwrap_or(0), u32::try_from(t.tv_nsec).unwrap_or(0))
}

/// A descriptor that becomes readable when somebody sets the time of day,
/// which is what happens in a sandbox that was paused and woken up.
pub fn clock_alarm() -> io::Result<File> {
    // SAFETY: no pointers involved.
    owned(unsafe { libc::timerfd_create(libc::CLOCK_REALTIME, libc::TFD_NONBLOCK | libc::TFD_CLOEXEC) })
}

/// Arms the alarm of [`clock_alarm`]. It also goes off after `at_most`, by the time of day: when a frozen sandbox
/// goes on, that moment has passed, while a wait with a time limit would first wait for the rest of it.
/// Whether the time of day was set since the last call.
pub fn arm_clock_alarm(alarm: &File, at_most: Duration) -> bool {
    // Zero would switch it off.
    let at = clock(Clock::Wall).saturating_add(at_most.max(Duration::from_millis(1)));
    let when = libc::itimerspec { it_interval: timespec(Duration::ZERO), it_value: timespec(at) };
    let flags = libc::TFD_TIMER_ABSTIME | libc::TFD_TIMER_CANCEL_ON_SET;
    // SAFETY: when is a live local; no old value is asked for.
    let armed = check(unsafe { libc::timerfd_settime(alarm.as_raw_fd(), flags, &raw const when, std::ptr::null_mut()) });
    armed.is_err_and(|e| e.raw_os_error() == Some(libc::ECANCELED))
}

// ---- waiting

/// What to wait for on a descriptor.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum For {
    /// Something can be read, or the other side is gone.
    Reading,
    /// Something can be written.
    Writing,
}

/// Most descriptors that [`wait`] takes.
pub const MOST_WAITS: usize = 10;

/// Waits until one of the descriptors is ready. Bit n of the result stands for
/// entry n; 0 means that the time is up. Entries without a descriptor are skipped.
pub fn wait(on: &[(Option<BorrowedFd<'_>>, For)], at_most: Option<Duration>) -> u32 {
    let mut polls = [libc::pollfd { fd: -1, events: 0, revents: 0 }; MOST_WAITS];
    for (slot, (fd, what)) in polls.iter_mut().zip(on) {
        slot.fd = fd.as_ref().map_or(-1, AsRawFd::as_raw_fd);
        slot.events = if *what == For::Reading { libc::POLLIN } else { libc::POLLOUT };
    }
    let limit = at_most.map(timespec);
    let limit = limit.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
    // SAFETY: the count is the length of the live array; limit is null or points to a live local.
    let ready = unsafe { libc::ppoll(polls.as_mut_ptr(), MOST_WAITS as libc::nfds_t, limit, std::ptr::null()) };
    if ready <= 0 {
        return 0;
    }
    polls.iter().enumerate().filter(|(_, p)| p.fd >= 0 && p.revents != 0).fold(0, |bits, (i, _)| bits | 1 << i)
}

/// A counter that wakes up whoever waits for it.
pub fn bell() -> io::Result<File> {
    // SAFETY: no pointers involved.
    owned(unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) })
}

/// A descriptor that tells when something changes in the watched files and folders.
pub fn watcher() -> io::Result<File> {
    // SAFETY: no pointers involved.
    owned(unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) })
}

/// Adds a file or folder to a [`watcher`].
pub fn watch(watcher: &File, path: &Path) -> io::Result<c_int> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let events = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_CREATE | libc::IN_MODIFY | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF;
    // SAFETY: path is a C string and outlives the call.
    check(unsafe { libc::inotify_add_watch(watcher.as_raw_fd(), path.as_ptr(), events) })
}

/// Takes all news from a [`watcher`]. What exactly happened does not matter: everything that is watched is looked at.
pub fn changes(watcher: &File) {
    let mut news = [0; 4096];
    // The kernel holds back at most some thousand; more calls than that would only serve somebody who writes without end.
    for _ in 0..64 {
        if (&mut &*watcher).read(&mut news).is_err() {
            return;
        }
    }
}

/// Removes what [`watch`] added.
pub fn unwatch(watcher: &File, watch: c_int) {
    // SAFETY: no pointers involved; the kernel refuses an unknown number.
    unsafe { libc::inotify_rm_watch(watcher.as_raw_fd(), watch) };
}

// ---- disks

/// Room on a file system.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Room {
    /// Bytes in use.
    pub used: u64,
    /// Bytes an ordinary user can still write.
    pub free: u64,
    /// Inodes in use.
    pub inodes_used: u64,
    /// All inodes; 0 when the file system does not count them.
    pub inodes: u64,
}

/// How full the file system at `path` is.
#[allow(clippy::unnecessary_cast)] // the types differ between targets
pub fn room(path: &[u8]) -> Option<Room> {
    let path = CString::new(path).ok()?;
    // SAFETY: statvfs is plain numbers, so zeros are valid.
    let mut f: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: path is a C string; f is a live local that the call fills in.
    if unsafe { libc::statvfs(path.as_ptr(), &raw mut f) } != 0 {
        return None;
    }
    let block = f.f_frsize as u64;
    Some(Room {
        used: (f.f_blocks as u64).saturating_sub(f.f_bfree as u64).saturating_mul(block),
        free: (f.f_bavail as u64).saturating_mul(block),
        inodes_used: (f.f_files as u64).saturating_sub(f.f_ffree as u64),
        inodes: f.f_files as u64,
    })
}

// ---- signals

/// A set of signals.
#[derive(Clone, Copy)]
pub struct Signals(libc::sigset_t);

impl Signals {
    /// The set of these signals.
    pub fn of(list: &[c_int]) -> Self {
        // SAFETY: sigset_t is plain bits; the calls write only into it.
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&raw mut set);
            for &s in list {
                libc::sigaddset(&raw mut set, s);
            }
            Self(set)
        }
    }

    /// Every signal but these.
    pub fn all_but(list: &[c_int]) -> Self {
        // SAFETY: as in `of`.
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigfillset(&raw mut set);
            for &s in list {
                libc::sigdelset(&raw mut set, s);
            }
            Self(set)
        }
    }

    /// Holds these signals back, together with those already held. Returns what was held before.
    #[must_use = "what was held before has to be put back, or dropped on purpose"]
    pub fn hold(&self) -> Self {
        let mut before = Self::of(&[]);
        // SAFETY: both pointers are to live sets.
        unsafe { libc::sigprocmask(libc::SIG_BLOCK, &raw const self.0, &raw mut before.0) };
        before
    }

    /// Holds exactly these signals back.
    pub fn hold_only(&self) {
        // SAFETY: the pointer is to a live set; the old one is not asked for.
        unsafe { libc::sigprocmask(libc::SIG_SETMASK, &raw const self.0, std::ptr::null_mut()) };
    }

    /// Takes the next of these signals: its number, and whether the kernel itself
    /// sent it (Ctrl-C on a terminal) and not another process. `None` when the time is up.
    pub fn next(&self, at_most: Option<Duration>) -> Option<(c_int, bool)> {
        // SAFETY: siginfo_t is plain data, so zeros are valid.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let limit = at_most.map(timespec);
        let limit = limit.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
        // SAFETY: the pointers are to live values, or null for "no limit".
        let signal = unsafe { libc::sigtimedwait(&raw const self.0, &raw mut info, limit) };
        (signal > 0).then_some((signal, info.si_code == SI_KERNEL))
    }

    /// The same as a descriptor: each signal is a record of 128 bytes that starts with its number.
    pub fn descriptor(&self) -> io::Result<File> {
        // SAFETY: the pointer is to a live set.
        owned(unsafe { libc::signalfd(-1, &raw const self.0, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK) })
    }
}

const SI_KERNEL: c_int = 0x80;

/// How ended children were treated before, to hand it on unchanged to the command.
pub struct Before(libc::sigaction);

/// Lets this process learn about its ended children even if whoever started it chose to ignore them.
pub fn notice_children() -> Before {
    treat_children(libc::SIG_DFL)
}

/// Ended children disappear by themselves; for a process that never asks about them.
pub fn ignore_children() {
    treat_children(libc::SIG_IGN);
}

fn treat_children(how: libc::sighandler_t) -> Before {
    // SAFETY: sigaction is plain data; both pointers are to live locals, and `how` is
    // one of the constants "default" and "ignore", so no code of ours is called.
    unsafe {
        let mut new: libc::sigaction = std::mem::zeroed();
        let mut old: libc::sigaction = std::mem::zeroed();
        new.sa_sigaction = how;
        libc::sigaction(libc::SIGCHLD, &raw const new, &raw mut old);
        Before(old)
    }
}

impl Before {
    /// Puts back what was there before.
    pub fn put_back(&self) {
        // SAFETY: the value came from sigaction itself.
        unsafe { libc::sigaction(libc::SIGCHLD, &raw const self.0, std::ptr::null_mut()) };
    }
}

// ---- processes

/// Which of the two processes this is after [`fork`].
pub enum Fork {
    /// The new one.
    Child,
    /// The old one, with the number of the new one.
    Parent(c_int),
}

/// Makes a copy of this process. Only for the time before there are threads.
pub fn fork() -> io::Result<Fork> {
    // SAFETY: the callers run on the only thread, so the child finds no lock held by a thread that is gone.
    Ok(match check(unsafe { libc::fork() })? {
        0 => Fork::Child,
        pid => Fork::Parent(pid),
    })
}

/// Becomes another program, found through `PATH`. Returns only if that failed.
pub fn exec(program: &CStr, arguments: &[CString]) -> io::Error {
    let pointers: Vec<*const c_char> = arguments.iter().map(|a| a.as_ptr()).chain([std::ptr::null()]).collect();
    // SAFETY: a null-terminated array of C strings that outlive the call.
    unsafe { libc::execvp(program.as_ptr(), pointers.as_ptr()) };
    io::Error::last_os_error()
}

/// Turns an argument into what [`exec`] needs.
pub fn c_string(text: &OsStr) -> Option<CString> {
    CString::new(OsString::from(text).into_vec()).ok()
}

/// Asks the kernel to send this process a signal when its parent dies. False if the parent is already gone.
pub fn die_with(parent: c_int, signal: c_int) -> bool {
    // SAFETY: no pointers involved.
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, signal, 0, 0, 0);
        libc::getppid() == parent
    }
}

/// This process's number.
pub fn own_pid() -> c_int {
    // SAFETY: cannot fail and has no arguments.
    unsafe { libc::getpid() }
}

/// Leaves the terminal and the process group of whoever started this.
pub fn new_session() {
    // SAFETY: no arguments; the kernel refuses if this already leads a session.
    unsafe { libc::setsid() };
}

/// Whether this process leads its session: then the end of the terminal is told to it alone.
pub fn leads_session() -> bool {
    // SAFETY: no pointers involved.
    unsafe { libc::getsid(0) == libc::getpid() }
}

/// How a process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    /// By itself, with this code.
    Code(c_int),
    /// Killed by this signal.
    Signal(c_int),
}

impl Ending {
    /// What a shell would say: the code, or 128 and the signal.
    pub fn exit_code(self) -> c_int {
        match self {
            Self::Code(code) => code,
            Self::Signal(signal) => 128 + signal,
        }
    }
}

/// Collects one ended child of any origin, without waiting.
pub fn collect_child() -> Option<(c_int, Ending)> {
    let mut status = 0;
    // SAFETY: status is a live local.
    let pid = unsafe { libc::waitpid(-1, &raw mut status, libc::WNOHANG) };
    if pid <= 0 {
        None
    } else if libc::WIFEXITED(status) {
        Some((pid, Ending::Code(libc::WEXITSTATUS(status))))
    } else {
        // Without WUNTRACED and WCONTINUED the only other news is a signal that killed it.
        Some((pid, Ending::Signal(libc::WTERMSIG(status))))
    }
}

/// Sends a signal to one process.
pub fn kill(pid: c_int, signal: c_int) {
    if pid > 0 {
        // SAFETY: no pointers involved; pid is one process and never a group.
        unsafe { libc::kill(pid, signal) };
    }
}

/// Ends this process now, without any clean-up of the C library.
pub fn leave(code: c_int) -> ! {
    // SAFETY: never returns and has no preconditions.
    unsafe { libc::_exit(code) }
}

/// Points input, output and errors to nowhere, so that nobody waits for this process to close them.
pub fn detach_stdio() {
    // SAFETY: the path is a C string.
    let mut null = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
    if null < 0 {
        // No /dev/null in a very bare container: anything that can hold the three places will do.
        // SAFETY: no pointers involved.
        null = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    }
    for place in 0..3 {
        // SAFETY: plain numbers. Replacing 0 to 2 is the purpose, and no Rust value owns them.
        unsafe {
            if null < 0 {
                libc::close(place);
            } else if null != place {
                libc::dup2(null, place);
            }
        }
    }
    if null > 2 {
        // SAFETY: opened above and not used any more.
        unsafe { libc::close(null) };
    }
}

/// Closes every descriptor from 3 on, but `keep`. They belong to the command, not to the agent.
pub fn close_all_but(keep: Option<RawFd>) {
    match keep.filter(|&fd| fd > 2) {
        Some(fd) => {
            close_range(3, fd - 1);
            close_range(fd.saturating_add(1), RawFd::MAX);
        }
        None => close_range(3, RawFd::MAX),
    }
}

fn close_range(from: RawFd, to: RawFd) {
    // SAFETY: plain numbers. These descriptors came from outside and no Rust value owns them.
    if from > to || unsafe { libc::syscall(libc::SYS_close_range, from, to, 0) } == 0 {
        return;
    }
    // Kernels before 5.9: one by one, as the kernel lists them, or up to a sensible number.
    let listed = std::fs::read_dir("/proc/self/fd").map(|d| d.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).collect());
    for fd in listed.unwrap_or_else(|_| (3..1024).collect::<Vec<RawFd>>()) {
        if (from..=to).contains(&fd) {
            // SAFETY: as above. One of them may be the closed descriptor of the listing itself: refused.
            unsafe { libc::close(fd) };
        }
    }
}
