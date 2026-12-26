//! The main thread: waits, measures, and hands requests to the second thread.

use crate::climb::Climb;
use crate::collect::{Collector, Taken};
use crate::files;
use crate::identity::Identity;
use crate::keeper::Memo;
use crate::kernel;
use crate::net::{Client, Parcel, Timing};
use crate::post::Post;
use crate::provider::{self, Provider};
use crate::reach::Scout;
use crate::report::{Info, Reporter, Run, State};
use crate::run::Beside;
use crate::sample::Event;
use crate::settings::{Credential, Settings};
use crate::sys::{self, Clock, For};
use crate::text;
use crate::wake::{self, Change, Generation, Moment};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Longest time for one request, from connecting to the last byte of the answer.
pub const ONE_REQUEST: Duration = Duration::from_secs(10);
/// Longest time for the goodbye.
pub const GOODBYE: Duration = Duration::from_secs(2);
/// The same if the last request already failed.
const SHORT_GOODBYE: Duration = Duration::from_millis(500);
/// How long a provider gets to write down the id after waking a sandbox.
const SETTLE: Duration = Duration::from_secs(1);
/// After a call from a watched file nobody listens to it for so long. Whoever writes there without end costs nothing.
const MUTE: Duration = Duration::from_secs(1);
/// How long to wait at most until the dead have given their memory back.
const ROOM: Duration = Duration::from_secs(1);
/// How long a killed process gets to give its memory back, before the agent asks the kernel for anything.
const AFTER_A_KILL: Duration = Duration::from_millis(300);
/// When a sample had to stay small because no memory was left, the next one follows after this.
const AGAIN_WHEN_FULL: Duration = Duration::from_secs(5);
/// Longest time a report waits for a little free memory.
const PATIENCE_WHEN_FULL: Duration = Duration::from_secs(10);
/// That much too early is better than waking up twice. The same for samples and reports, so that no report goes without the sample taken for it.
const A_LITTLE: Duration = Duration::from_millis(100);
/// Looks for a token if no file can be watched, and to be sure in any case.
const SLOW_LOOK: Duration = Duration::from_secs(2);
/// More samples soon after the start, in time for the second report: a sandbox may be gone after ten seconds.
const EARLY: [Duration; 3] = [Duration::from_secs(1), Duration::from_secs(3), Duration::from_secs(5)];

/// What the agent listens to. Everything may be missing.
#[derive(Default)]
pub struct Ears {
    /// Signals that ask it to stop.
    pub signals: Option<File>,
    /// From `sandhopper run`: tells how the command ended.
    pub ending: Option<Beside>,
    /// What an agent before this one knew.
    pub memo: Memo,
}

/// The sandbox was away, or may have been. Waiting for the provider to write down who it is now.
#[derive(Clone, Copy)]
struct Waking {
    seconds: f64,
    /// It was away. Otherwise only the clock moved, and the provider's file decides.
    certain: bool,
    machine_changed: bool,
    until: Duration,
}

/// Files and folders that tell about changes.
struct Watch {
    watcher: Option<File>,
    /// The folder watched for the token, and its number.
    folder: Option<(PathBuf, i32)>,
    muted_until: Duration,
}

/// A request of everything that is needed to report.
struct Agent<'a> {
    settings: Settings,
    collector: Collector,
    provider: Provider,
    credential: Option<Credential>,
    reporter: Option<Reporter>,
    post: Post,
    /// Looks whether the addresses can be reached, if there are any.
    scout: Option<Scout>,
    ears: Ears,
    alarm: Option<File>,
    generation: Option<Generation>,
    kernel_log: Option<File>,
    log_muted_until: Duration,
    watch: Watch,
    /// Readable when the kernel is about to kill something in this group for memory.
    kill_alarm: Option<File>,
    kill_muted_until: Duration,
    last: Moment,
    /// How long this thread had waited for a processor at the last sample.
    queued: Option<Duration>,
    waking: Option<Waking>,
    timing: Timing,
    /// When the last sample was taken; `None` asks for one at once.
    sampled: Option<Duration>,
    early: Vec<Duration>,
    /// Follows the memory between the samples.
    climb: Climb,
    next_look: Duration,
    /// Nothing is sent before this moment, because no memory was left.
    hold_until: Duration,
    closing: Option<Duration>,
    /// Tells people how it goes. One line per change, never one per report.
    say: &'a mut dyn FnMut(&str),
    said: String,
}

const SIGNALS: u32 = 1;
const BELL: u32 = 1 << 1;
const ALARM: u32 = 1 << 2;
const WATCHED: u32 = 1 << 3;
const GENERATION: u32 = 1 << 4;
const LOG: u32 = 1 << 5;
const ENDING: u32 = 1 << 6;
const KILL: u32 = 1 << 7;
const REACH: u32 = 1 << 8;

/// Reports until a signal or the end of the command. The error is a sentence for people.
pub fn report(settings: Settings, root: &Path, ears: Ears, say: &mut dyn FnMut(&str)) -> Result<(), String> {
    let host = settings.host.clone()?;
    let client = Client::new(host, settings.proxy.clone(), settings.authorities.clone())?;
    let scout = Scout::new(settings.reach.clone(), client.toward(client.host().clone(), None));
    let post = Post::start(client).map_err(|e| format!("The agent cannot start: {e}."))?;
    let mut collector = Collector::new(root, settings.stated);
    collector.remember(ears.memo);
    let provider = provider::find(collector.files(), variable);
    let watcher = sys::watcher().ok();
    if let Some(watcher) = &watcher
        && let Some(folder) = provider::watched_folder(collector.files())
    {
        let _ = sys::watch(watcher, &collector.files().path(folder));
    }
    let kill_alarm = collector.limits().kill_alarm().and_then(|path| {
        let alarm = sys::watcher().ok()?;
        sys::watch(&alarm, &collector.files().path(&path)).ok()?;
        Some(alarm)
    });
    // The kernel's log of a container is that of the whole machine.
    let kernel_log = if collector.limits().contained() { None } else { open_log() };
    let now = Moment::now();
    let mut agent = Agent {
        settings,
        collector,
        provider,
        credential: None,
        reporter: None,
        post,
        scout,
        ears,
        alarm: sys::clock_alarm().ok(),
        generation: Generation::open(Path::new("/dev/vmclock0")),
        kernel_log,
        log_muted_until: Duration::ZERO,
        watch: Watch { watcher, folder: None, muted_until: Duration::ZERO },
        kill_alarm,
        kill_muted_until: Duration::ZERO,
        last: now,
        queued: wake::queued(),
        waking: None,
        timing: Timing::default(),
        sampled: None,
        early: Vec::new(),
        climb: Climb::default(),
        next_look: Duration::ZERO,
        hold_until: Duration::ZERO,
        closing: None,
        say,
        said: String::new(),
    };
    sys::keep_in_memory();
    agent.work();
    Ok(())
}

fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn open_log() -> Option<File> {
    let mut log = files::open(Path::new("/dev/kmsg"))?;
    log.seek(SeekFrom::End(0)).ok()?;
    Some(log)
}

impl Agent<'_> {
    fn work(&mut self) {
        self.look_for_token(self.last.steady);
        loop {
            let now = sys::clock(Clock::Steady);
            if self.finished(now) {
                return;
            }
            self.act(now);
            let meant = self.deadline(now);
            let ready = self.wait(meant, sys::clock(Clock::Steady));
            self.notice(ready, meant);
        }
    }

    fn finished(&self, now: Duration) -> bool {
        self.closing.is_some_and(|until| now >= until || self.reporter.as_ref().is_none_or(Reporter::ended))
    }

    /// Does what is due.
    fn act(&mut self, now: Duration) {
        if self.waking.is_some() {
            return; // nothing may be sent under an id that may be of the past
        }
        if now >= self.next_look {
            self.look_for_token(now);
        }
        let Some(reporter) = &self.reporter else { return };
        let early = self.early.first().is_some_and(|&at| now >= at);
        if self.closing.is_none() && (early || now + A_LITTLE >= self.next_sample(reporter) || self.memory_gets_high(now)) {
            self.sample(now, None);
        }
        if early {
            self.early.remove(0);
        }
        let Some(reporter) = &mut self.reporter else { return };
        if !self.post.busy() && !reporter.ended() && now + A_LITTLE >= reporter.due() {
            // Sending costs a little memory, too. If none is left, it waits a moment, but not for ever: these are
            // the numbers that matter most.
            if self.closing.is_none() && now < reporter.due() + PATIENCE_WHEN_FULL && !self.collector.files().ask_again() {
                self.hold_until = now + Duration::from_secs(1);
                return;
            }
            let Some(credential) = &self.credential else { return };
            let request = reporter.request(now);
            let limit = self.closing.map_or(ONE_REQUEST, |until| until.saturating_sub(now));
            self.post.send(Parcel { token: credential.secret.clone(), body: request.body.into_bytes(), time_at: request.time_at, limit });
        }
        // The first report is on its way by now: nothing comes before that.
        if self.closing.is_none()
            && let Some(scout) = &mut self.scout
            && scout.due().is_some_and(|at| now + A_LITTLE >= at)
        {
            if self.collector.files().ask_again() {
                scout.start(now);
            } else {
                scout.put_off(now + AGAIN_WHEN_FULL);
            }
        }
    }

    /// Looks at the memory if it is time to. A sample is worth it if it has just become high.
    fn memory_gets_high(&mut self, now: Duration) -> bool {
        if self.climb.next().is_none_or(|at| now + A_LITTLE < at) {
            return false;
        }
        let limit = self.climb.limit();
        let Some(used) = self.collector.look(limit / 2) else {
            self.climb.lose_sight();
            return false;
        };
        self.climb.would_tell(now, used) || self.climb.seen(now, used, limit)
    }

    /// One interval after the last one. The server may change the interval at any time.
    fn next_sample(&self, reporter: &Reporter) -> Duration {
        self.sampled.map_or(Duration::ZERO, |last| last + Duration::from_secs(reporter.every()))
    }

    /// `killed` is the name of a command that was killed since the last sample.
    fn sample(&mut self, now: Duration, killed: Option<&str>) {
        self.sampled = Some(now);
        if self.collector.files().ask_again() {
            self.queued = wake::queued();
        }
        let timing = std::mem::take(&mut self.timing);
        let Taken { sample, events, full } = self.collector.sample(now, self.last.unix(), &timing);
        if full {
            self.timing = timing;
            self.sample_soon(now + AGAIN_WHEN_FULL);
        }
        let known = sample.numbers.memory_used.zip(sample.numbers.memory_total);
        let high = known.is_some_and(|(used, total)| self.climb.seen(now, used as u64, total as u64));
        if known.is_none() {
            self.climb.lose_sight();
        }
        if let Some(reporter) = &mut self.reporter {
            if high && self.closing.is_none() && !reporter.is_about_to_tell("mem_high") {
                reporter.add_last_words(Event::new(sample.time, "mem_high"), now);
            }
            reporter.add_sample(sample);
            for mut event in events {
                if event.who.is_empty() && event.kind == "oom_kill" {
                    killed.unwrap_or_default().clone_into(&mut event.who);
                }
                reporter.add_event(event);
            }
        }
    }

    /// When there is something to do next.
    fn deadline(&self, now: Duration) -> Duration {
        let mut next = self.next_look;
        if let Some(reporter) = self.reporter.as_ref().filter(|_| self.closing.is_none()) {
            next = next.min(self.next_sample(reporter)).min(self.early.first().copied().unwrap_or(Duration::MAX));
            next = next.min(self.climb.next().unwrap_or(Duration::MAX));
            next = next.min(self.scout.as_ref().and_then(Scout::due).unwrap_or(Duration::MAX));
        }
        if let Some(reporter) = self.reporter.as_ref().filter(|r| !self.post.busy() && !r.ended()) {
            next = next.min(reporter.due().max(self.hold_until));
        }
        if self.watch.muted_until > now {
            next = next.min(self.watch.muted_until);
        }
        if self.log_muted_until > now {
            next = next.min(self.log_muted_until);
        }
        if let Some(waking) = &self.waking {
            next = waking.until.min(now + Duration::from_millis(50));
        }
        next.min(self.closing.unwrap_or(Duration::MAX))
    }

    fn wait(&self, until: Duration, now: Duration) -> u32 {
        let watching = self.watch.watcher.as_ref().filter(|_| now >= self.watch.muted_until);
        let log = self.kernel_log.as_ref().filter(|_| now >= self.log_muted_until);
        let killed = self.kill_alarm.as_ref().filter(|_| now >= self.kill_muted_until);
        let generation = self.generation.as_ref().and_then(Generation::device);
        // Once it is told to stop, a second signal changes nothing: the goodbye is short anyway.
        let [signals, ending] = [self.ears.signals.as_ref(), self.ears.ending.as_ref().map(|b| &b.pipe)].map(|f| f.filter(|_| self.closing.is_none()));
        let all = [
            (signals.map(AsFd::as_fd), For::Reading),
            (Some(self.post.bell()), For::Reading),
            (self.alarm.as_ref().map(AsFd::as_fd), For::Reading),
            (watching.map(AsFd::as_fd), For::Reading),
            (generation.map(AsFd::as_fd), For::Reading),
            (log.map(AsFd::as_fd), For::Reading),
            (ending.map(AsFd::as_fd), For::Reading),
            (killed.map(AsFd::as_fd), For::Reading),
            (self.scout.as_ref().map(Scout::bell), For::Reading),
        ];
        let at_most = until.saturating_sub(now);
        if self.alarm.as_ref().is_some_and(|alarm| sys::arm_clock_alarm(alarm, at_most)) {
            return ALARM;
        }
        sys::wait(&all, Some(at_most))
    }

    /// Finds out what woke it up.
    fn notice(&mut self, ready: u32, meant: Duration) {
        if ready & KILL != 0 {
            // Before anything else, and without touching anything: see the keeper.
            self.collector.files().wait_for_room(ROOM);
        }
        let moment = Moment::now();
        let queued = self.queued;
        let change = wake::compare(&self.last, &moment, meant, || wake::queued().zip(queued).map_or(Duration::ZERO, |(new, old)| new.saturating_sub(old)));
        self.last = moment;
        let now = moment.steady;
        if ready & ALARM != 0
            && let Some(alarm) = &self.alarm
        {
            let _ = (&mut &*alarm).read(&mut [0; 8]);
        }
        let machine_changed = self.generation.as_mut().is_some_and(Generation::changed);
        if ready & GENERATION != 0 && !machine_changed {
            self.generation.iter_mut().for_each(Generation::called_for_nothing);
        }
        if ready & KILL != 0
            && let Some(alarm) = &self.kill_alarm
        {
            sys::changes(alarm);
            self.kill_muted_until = now + MUTE;
            // The file changes for smaller reasons, too.
            if self.collector.has_new_kills() {
                self.sample_soon(now);
            }
        }
        let watched = ready & WATCHED != 0;
        if watched && let Some(watcher) = &self.watch.watcher {
            sys::changes(watcher);
            self.watch.muted_until = now + MUTE;
        }
        self.notice_waking(change, machine_changed, watched, now);
        if watched && self.waking.is_none() {
            self.look_for_token(now);
        }
        if ready & LOG != 0 {
            self.read_log(now);
        }
        if ready & BELL != 0
            && let Some((result, timing)) = self.post.answer()
        {
            self.timing = timing;
            if let Some(reporter) = &mut self.reporter {
                reporter.answered(result, now, jitter());
                if !reporter.has_events() {
                    self.collector.confirm();
                }
            }
            self.tell();
        }
        if ready & REACH != 0
            && let Some(scout) = &mut self.scout
            && let Some((look, news)) = scout.take(now, self.last.unix())
            && let Some(reporter) = &mut self.reporter
        {
            reporter.add_reach(look, news, now);
        }
        if ready & ENDING != 0 {
            let run = self.ears.ending.take().map(Beside::ending);
            self.close(run, now);
        }
        if ready & SIGNALS != 0 {
            self.close(None, now);
        }
    }

    /// Decides whether the sandbox was away, and goes on as a new boot if so.
    fn notice_waking(&mut self, change: Change, machine_changed: bool, watched: bool, now: Duration) {
        let seconds = match change {
            Change::Away(s) | Change::Set(s) | Change::Little(s) => s,
        };
        let moved = seconds >= 1.0 || matches!(change, Change::Set(_));
        if self.waking.is_none() && !(moved || machine_changed || watched) {
            return;
        }
        if !self.collector.files().ask_again() {
            // No memory for questions. What the clocks said is not forgotten, the rest is looked at a little later.
            if moved || machine_changed {
                let certain = matches!(change, Change::Away(_)) || machine_changed;
                self.remember_waking(seconds, certain, machine_changed, now);
            }
            return;
        }
        let provider = provider::find(self.collector.files(), variable);
        // For a moment the file is empty while the provider writes it again.
        let readable = !provider.id.is_empty() || self.provider.id.is_empty();
        let rewritten = readable && provider.written != self.provider.written;
        let certain = matches!(change, Change::Away(_)) || machine_changed || (readable && provider.id != self.provider.id);
        if certain || moved {
            self.remember_waking(seconds, certain, machine_changed, now);
        }
        let Some(Waking { seconds, certain, machine_changed, until }) = self.waking else {
            if readable {
                self.provider = provider;
            }
            return;
        };
        // Without such a file there is nothing to wait for.
        if !(rewritten || self.provider.written.is_none() || now >= until) {
            return;
        }
        self.waking = None;
        if certain || rewritten {
            self.restore(if readable { provider } else { self.provider.clone() }, seconds, machine_changed, now);
        } else if seconds.abs() >= 2.0
            && let Some(reporter) = &mut self.reporter
        {
            let by = seconds.round() as i64; // a cast from f64 stops at the ends of i64
            reporter.shift(by);
            reporter.add_event(Event { count: Some(by), ..Event::new(self.last.unix(), "clock") });
        }
    }

    fn remember_waking(&mut self, seconds: f64, certain: bool, machine_changed: bool, now: Duration) {
        let waking = self.waking.get_or_insert(Waking { seconds: 0.0, certain: false, machine_changed: false, until: now + SETTLE });
        waking.seconds = if seconds.abs() > waking.seconds.abs() { seconds } else { waking.seconds };
        waking.certain |= certain;
        waking.machine_changed |= machine_changed;
    }

    fn restore(&mut self, provider: Provider, seconds: f64, machine_changed: bool, now: Duration) {
        self.provider = provider;
        self.post.start_over();
        self.collector.forget();
        self.scout.iter_mut().for_each(Scout::start_over);
        self.timing = Timing::default();
        if let Ok(Some(credential)) = self.settings.credential() {
            self.credential = Some(credential);
        }
        let time = u64::try_from(self.last.unix()).ok();
        let info = self.info();
        if let Some(reporter) = &mut self.reporter {
            let identity = reporter.identity().after_restore(self.credential.as_ref(), &self.settings, &self.provider, machine_changed);
            if identity.id != reporter.identity().id {
                self.climb = Climb::default(); // what the original has told is not known of the copy
            }
            self.climb.lose_sight();
            if reporter.known() {
                reporter.restore(identity, time, now);
                reporter.set_info(info);
                let away = seconds.round() as i64;
                reporter.add_event(Event { count: (away > 0).then_some(away), ..Event::new(self.last.unix(), "restore") });
            } else {
                // Nobody has heard of it yet, so nothing was restored: a template with the agent inside comes to life.
                self.begin(now, time);
            }
        }
        self.sample_early(now);
        self.watch.folder = None; // the old folder may be gone
        self.look_for_token(now);
        self.tell();
    }

    /// One more sample at that time, unless one comes earlier anyway.
    fn sample_soon(&mut self, at: Duration) {
        if self.early.first().is_none_or(|&first| first > at) {
            self.early.insert(0, at);
        }
    }

    fn sample_early(&mut self, now: Duration) {
        self.sampled = None;
        self.early = EARLY.iter().map(|&after| now + after).collect();
    }

    /// Begins to report.
    fn begin(&mut self, now: Duration, started: Option<u64>) {
        let identity = Identity::new(self.credential.as_ref(), &self.settings, &self.provider);
        let mut reporter = Reporter::new(identity, started, self.settings.every);
        reporter.set_info(self.info());
        self.reporter = Some(reporter);
        self.sample_early(now);
    }

    fn info(&mut self) -> Info {
        let template = self.credential.as_ref().and_then(Credential::template).map(str::to_owned).or_else(|| self.settings.template.clone());
        info(&mut self.collector, &self.settings, &self.provider, template)
    }

    /// Reads the token again and watches the place where it will appear.
    fn look_for_token(&mut self, now: Duration) {
        if !self.collector.files().ask_again() {
            self.next_look = now + SLOW_LOOK;
            return;
        }
        self.watch_token_folder();
        let found = self.settings.credential();
        let patience = if self.credential.is_some() { Duration::from_secs(60) } else { SLOW_LOOK };
        self.next_look = now + patience;
        match found {
            Ok(Some(credential)) if self.credential.as_ref().is_none_or(|c| c.secret != credential.secret) => {
                self.credential = Some(credential);
                let started = self.started();
                let other = self.reporter.as_ref().is_some_and(|r| r.identity().differs(self.credential.as_ref(), &self.settings, &self.provider));
                let info = self.info();
                match &mut self.reporter {
                    None => {
                        self.begin(now, started);
                    }
                    Some(reporter) if other => {
                        let identity = reporter.identity().after_restore(self.credential.as_ref(), &self.settings, &self.provider, false);
                        reporter.restore(identity, started, now);
                        reporter.set_info(info);
                    }
                    Some(reporter) => {
                        reporter.set_info(info);
                        reporter.retry_now(now);
                    }
                }
            }
            Err(why) if self.credential.is_none() => self.say_once(why),
            Ok(None) if self.credential.is_none() => {
                let line = format!(
                    "Waiting for a token in {} (or start again with WATCHFOR_TOKEN).",
                    text::clean(self.settings.token_file.to_string_lossy().as_bytes())
                );
                self.say_once(&line);
            }
            _ => {}
        }
    }

    /// Watches the folder of the token, or the nearest one above it that exists.
    fn watch_token_folder(&mut self) {
        let Some(watcher) = &self.watch.watcher else { return };
        let Some(folder) = self.settings.token_file.ancestors().skip(1).find(|f| f.is_dir()) else { return };
        if self.watch.folder.as_ref().is_some_and(|(known, _)| known == folder) {
            return;
        }
        if let Some((_, number)) = self.watch.folder.take() {
            sys::unwatch(watcher, number);
        }
        self.watch.folder = sys::watch(watcher, folder).ok().map(|number| (folder.to_owned(), number));
    }

    fn started(&mut self) -> Option<u64> {
        started(&mut self.collector, &self.provider, &self.last)
    }

    /// Reads names of victims. At most a few dozen lines at a time: any program with enough rights can write there.
    fn read_log(&mut self, now: Duration) {
        let Some(log) = &mut self.kernel_log else { return };
        let mut line = [0; 1024];
        let mut soon = false;
        for _ in 0..32 {
            match log.read(&mut line) {
                Ok(n) if n > 0 => {
                    if let Some(name) = line.get(..n).and_then(kernel::victim) {
                        self.collector.victim(name);
                        // The counter follows the line at once.
                        soon = true;
                    }
                }
                Err(e) if e.raw_os_error() == Some(libc::EPIPE) => {} // some lines were overwritten before they were read
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if soon {
                        self.sample_soon(now + AFTER_A_KILL);
                    }
                    return;
                }
                _ => {
                    self.kernel_log = None;
                    return;
                }
            }
        }
        let _ = log.seek(SeekFrom::End(0));
        self.log_muted_until = now + MUTE;
        if soon {
            self.sample_soon(now + AFTER_A_KILL);
        }
    }

    /// Prepares the last report.
    fn close(&mut self, run: Option<Run>, now: Duration) {
        if self.closing.is_some() {
            return;
        }
        if self.credential.is_none() {
            self.look_for_token(now);
        }
        let failing = self.reporter.as_ref().is_some_and(|r| matches!(r.state(), State::Unreachable(_) | State::Busy(_)));
        self.closing = Some(now + if failing { SHORT_GOODBYE } else { GOODBYE });
        self.waking = None;
        self.early.clear();
        if self.reporter.is_some() {
            // What was killed may still be giving its memory back. Without some, there is not much to tell.
            if run.is_some() && !self.collector.files().ask_again() {
                self.collector.files().wait_for_room(AFTER_A_KILL);
            }
            let killed = run.as_ref().filter(|run| run.signal == Some(9)).map(|run| run.name.as_str());
            self.sample(now, killed);
        }
        if let Some(reporter) = &mut self.reporter {
            reporter.end(run, now);
        }
    }

    /// Tells people how it goes, if that has changed.
    fn tell(&mut self) {
        let Some(reporter) = &self.reporter else { return };
        let host = self.settings.host.as_ref().map(|h| h.name.as_str()).unwrap_or_default();
        let line = match reporter.state() {
            State::Fresh => return,
            State::Fine => format!("Reporting as {} to {host}.", reporter.identity().id),
            State::BadToken(reason) => format!("{} Waiting for a new token.", refusal(reason)),
            State::Refused(reason) => format!("{} Trying again later.", refusal(reason)),
            State::Busy(status) => format!("{host} cannot take reports right now (answer {status}). Trying again."),
            State::Unreachable(trouble) => format!("Not delivered: {}. Trying again.", trouble.words(host)),
        };
        self.say_once(&line);
    }

    fn say_once(&mut self, line: &str) {
        if self.said != line {
            line.clone_into(&mut self.said);
            (self.say)(line);
        }
    }
}

/// What the server's reason means, in a sentence.
pub fn refusal(reason: &str) -> &'static str {
    match reason {
        "token_unknown" => "WatchFor does not know this token.",
        "token_expired" => "The token has expired.",
        "wrong_sandbox" => "The token is for another sandbox.",
        "plan_forbidden" => "Your plan does not include sandbox monitoring.",
        "limit_reached" => "Your plan's number of sandboxes is used up.",
        "paused" => "This sandbox monitor is paused in WatchFor.",
        _ => "WatchFor does not accept the report.",
    }
}

/// 0.8 to 1.2 by chance.
pub fn jitter() -> f64 {
    let mut random = [0];
    let _ = ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut random);
    // Whole steps first: 0.8 + 0.4 would be a hair more than 1.2.
    (816.0 + f64::from(random[0]) * 1.5) / 1000.0
}

/// When the sandbox began, in seconds since 1970: as the provider wrote it down, or when its first process started.
pub fn started(collector: &mut Collector, provider: &Provider, now: &Moment) -> Option<u64> {
    if let Some(written) = provider.written {
        return Some(written / 1000);
    }
    let first = collector.files().read("/proc/1/stat").and_then(kernel::process)?;
    let since_boot = Duration::from_millis(first.started.saturating_mul(1000) / sys::ticks_per_second());
    now.wall.checked_sub(now.boot.checked_sub(since_boot)?).map(|d| d.as_secs())
}

/// What hardly ever changes about this sandbox.
pub fn info(collector: &mut Collector, settings: &Settings, provider: &Provider, template: Option<String>) -> Info {
    let (cpus, memory) = collector.size();
    let files = collector.files();
    let mut word = |path: &str, find: fn(&[u8]) -> Option<&[u8]>| files.read(path).and_then(find).map(text::clean).unwrap_or_default();
    let system = word("/etc/os-release", kernel::system_name);
    let kernel = word("/proc/sys/kernel/osrelease", |f| Some(f));
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    };
    let texts = vec![
        ("name", settings.name.clone()),
        ("provider", provider.name.to_owned()),
        ("ref", provider.id.clone()),
        ("template", template.unwrap_or_else(|| provider.template.clone())),
        ("region", provider.region.clone()),
        ("arch", arch.to_owned()),
        ("os", system),
        ("kernel", kernel),
    ];
    Info { texts, cpus, memory: memory.total, tags: settings.tags.clone() }
}

/// What `sandhopper run` writes into the pipe when the command has ended.
pub fn write_ending(run: &Run) -> Vec<u8> {
    let (kind, number) = match (run.code, run.signal) {
        (_, Some(signal)) => ('s', signal),
        (code, None) => ('c', code.unwrap_or(0)),
    };
    format!("{kind} {number} {} {}\n", run.milliseconds, run.name).into_bytes()
}

/// Reads that again. If nothing was written, whoever ran the command was killed together with it.
pub fn read_ending(pipe: &mut File) -> Option<Run> {
    let mut raw = [0; 512];
    let n = pipe.read(&mut raw).ok()?;
    let line = std::str::from_utf8(raw.get(..n)?).ok()?.strip_suffix('\n')?;
    let mut parts = line.splitn(4, ' ');
    let (kind, number) = (parts.next()?, parts.next()?.parse().ok()?);
    let milliseconds = parts.next()?.parse().ok()?;
    let name = text::clean(parts.next()?.as_bytes());
    Some(if kind == "s" { Run { name, code: None, signal: Some(number), milliseconds } } else { Run { name, code: Some(number), signal: None, milliseconds } })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endings_travel_through_the_pipe() {
        for run in [
            Run { name: "a b\u{17e}".into(), code: Some(3), signal: None, milliseconds: 12 },
            Run { name: "x".into(), code: None, signal: Some(9), milliseconds: u64::MAX },
        ] {
            let path = std::env::temp_dir().join(format!("sandhopper-ending-{}", std::process::id()));
            std::fs::write(&path, write_ending(&run)).unwrap();
            assert_eq!(read_ending(&mut File::open(&path).unwrap()), Some(run));
            std::fs::write(&path, "").unwrap();
            assert_eq!(read_ending(&mut File::open(&path).unwrap()), None);
            std::fs::remove_file(&path).unwrap();
        }
        assert!((0..500).map(|_| jitter()).all(|j| (0.8..=1.2).contains(&j)));
    }
}
