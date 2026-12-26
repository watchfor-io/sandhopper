//! Decides what to send and when. No clock, no network, no files: the caller
//! tells the time and brings the answers, so every rule can be tested.

use crate::identity::Identity;
use crate::json::Writer;
use crate::net::{Answer, Trouble};
use crate::reach::Look;
use crate::sample::{Event, Sample};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

/// Samples kept while the server cannot be reached: half an hour at the usual interval.
const MOST_SAMPLES: usize = 120;
/// Events kept.
const MOST_EVENTS: usize = 32;
/// A request is filled up to this many bytes. The server takes 64 KB.
const FULL: usize = 48 * 1024;
/// Seconds between reports until the server says otherwise.
pub const USUAL_INTERVAL: u64 = 15;
/// `info` goes again with every so many requests.
const INFO_EVERY: u32 = 20;
/// Events wait for each other at least so long, so that a storm of them is one request.
const EVENT_GAP: Duration = Duration::from_secs(5);
/// The same for one that cannot wait, but only once in [`HURRY_AGAIN`].
const HURRY_GAP: Duration = Duration::from_secs(1);
const HURRY_AGAIN: Duration = Duration::from_secs(15);
/// The second report of a boot follows after this, whatever the interval: only the difference between two
/// samples tells how busy the processor is, and somebody may be waiting to see it.
const SECOND: Duration = Duration::from_secs(5);
/// Between two requests that only work off what has piled up.
const BACKLOG_GAP: Duration = Duration::from_secs(1);

/// What hardly ever changes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Info {
    /// Text fields: name in the report and value.
    pub texts: Vec<(&'static str, String)>,
    /// Processors.
    pub cpus: Option<f64>,
    /// Memory in bytes.
    pub memory: Option<u64>,
    /// Tags from the settings.
    pub tags: Vec<(String, String)>,
}

/// How the command of `sandhopper run` ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    /// The command, without its folder and arguments.
    pub name: String,
    /// Its exit code.
    pub code: Option<i32>,
    /// The signal that killed it.
    pub signal: Option<i32>,
    /// How long it ran.
    pub milliseconds: u64,
}

/// Why a request is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// The first of this agent.
    Start,
    /// Time for the next.
    Tick,
    /// Something happened.
    Event,
    /// The first after a restore.
    Restore,
    /// The last one.
    End,
}

impl Why {
    fn name(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Tick => "tick",
            Self::Event => "event",
            Self::Restore => "restore",
            Self::End => "end",
        }
    }
}

/// A request that has been put together. Until it is answered it stays the same, but for the time of sending.
#[derive(Debug, Clone, PartialEq)]
struct Sealed {
    seq: u64,
    why: Why,
    samples: usize,
    events: usize,
    info: bool,
    run: bool,
    reach: Option<Arc<Look>>,
    tries: u32,
}

/// A request ready to be sent.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    /// The JSON.
    pub body: String,
    /// Where in it the 13 digits of `now` are.
    pub time_at: usize,
}

/// How reporting goes, for messages to people.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// Nothing has been answered yet.
    Fresh,
    /// The last report arrived.
    Fine,
    /// The server refuses the token; its reason.
    BadToken(String),
    /// The server refuses for another reason: plan, limit, paused.
    Refused(String),
    /// The server asks to wait or has trouble of its own; the status.
    Busy(u16),
    /// The report could not be delivered.
    Unreachable(Trouble),
}

/// Collects samples and events and turns them into requests.
#[allow(clippy::struct_excessive_bools)] // independent facts, not one state
pub struct Reporter {
    identity: Identity,
    started: Option<u64>,
    info: Info,
    samples: VecDeque<Sample>,
    events: VecDeque<Event>,
    /// One of the events cannot wait.
    hurry: bool,
    /// When that was so the last time.
    hurried: Option<Duration>,
    run: Option<Run>,
    /// What was seen of the addresses and nobody has been told yet.
    reach: Option<Arc<Look>>,
    /// It is news: something can be reached no more, or again.
    reach_is_news: bool,
    sealed: Option<Sealed>,
    seq: u64,
    /// The server has taken a request of this boot.
    opened: bool,
    /// The server has taken a request of any boot.
    known: bool,
    /// Requests since `info` went out last.
    since_info: u32,
    own_every: Option<u64>,
    every: u64,
    /// Not before this moment, whatever happens.
    not_before: Duration,
    /// The next regular request.
    next: Duration,
    last_sent: Option<Duration>,
    failures: u32,
    ending: bool,
    ended: bool,
    /// A single request beside a running agent, which goes on: no goodbye.
    beside: bool,
    state: State,
}

impl Reporter {
    /// `every` is the interval from the settings.
    pub fn new(identity: Identity, started: Option<u64>, every: Option<u64>) -> Self {
        Self {
            identity,
            started,
            info: Info::default(),
            samples: VecDeque::new(),
            events: VecDeque::new(),
            hurry: false,
            hurried: None,
            run: None,
            reach: None,
            reach_is_news: false,
            sealed: None,
            seq: 0,
            opened: false,
            known: false,
            since_info: 0,
            own_every: every,
            every: every.unwrap_or(0).max(USUAL_INTERVAL),
            not_before: Duration::ZERO,
            next: Duration::ZERO,
            last_sent: None,
            failures: 0,
            ending: false,
            ended: false,
            beside: false,
            state: State::Fresh,
        }
    }

    /// Under which id and boot it reports.
    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    /// How it goes.
    pub fn state(&self) -> &State {
        &self.state
    }

    /// Seconds between two samples and two reports.
    pub fn every(&self) -> u64 {
        self.every
    }

    /// Whether the server has ever taken a request.
    pub fn known(&self) -> bool {
        self.known
    }

    /// Whether the last request has been taken, or nothing is left to be said.
    pub fn ended(&self) -> bool {
        self.ended
    }

    /// Sets what goes out as `info`.
    pub fn set_info(&mut self, info: Info) {
        // A sealed request must not change. It carries info only before the server knows any, so the new one follows.
        if self.info != info && self.opened {
            self.since_info = INFO_EVERY;
        }
        if self.sealed.as_ref().is_none_or(|s| !s.info) {
            self.info = info;
        }
    }

    /// Adds a sample. If there are too many, the oldest that is not on its way goes.
    pub fn add_sample(&mut self, sample: Sample) {
        if self.samples.len() >= MOST_SAMPLES {
            let first_free = self.sealed.as_ref().map_or(0, |s| s.samples);
            self.samples.remove(first_free);
        }
        self.samples.push_back(sample);
    }

    /// Adds an event, which is sent soon.
    pub fn add_event(&mut self, event: Event) {
        if self.events.len() >= MOST_EVENTS {
            let first_free = self.sealed.as_ref().map_or(0, |s| s.events);
            self.events.remove(first_free);
        }
        self.events.push_back(event);
    }

    /// Adds an event that may be the last one this sandbox can tell. It does not wait as long as others.
    pub fn add_last_words(&mut self, event: Event, now: Duration) {
        self.hurry_up(now);
        self.add_event(event);
    }

    fn hurry_up(&mut self, now: Duration) {
        if self.hurried.is_none_or(|at| now >= at + HURRY_AGAIN) {
            (self.hurry, self.hurried) = (true, Some(now));
        }
    }

    /// Adds what was seen of the addresses. It goes with the next report. That comes soon if it is news, and at once
    /// if it is bad news: a sandbox may be gone a few seconds later.
    pub fn add_reach(&mut self, look: Look, news: bool, now: Duration) {
        if news && !look.fine() {
            self.hurry_up(now);
        }
        self.reach_is_news |= news;
        self.reach = Some(look.into());
    }

    /// The clock was set by `seconds`: what waits to be sent moves with it.
    pub fn shift(&mut self, seconds: i64) {
        self.samples.iter_mut().for_each(|s| s.time = s.time.saturating_add(seconds));
        self.events.iter_mut().for_each(|e| e.time = e.time.saturating_add(seconds));
    }

    /// Goes on as another boot, after a restore or with a token for another sandbox.
    pub fn restore(&mut self, identity: Identity, started: Option<u64>, now: Duration) {
        // What was on its way may have arrived: better lost than counted twice.
        if let Some(sealed) = self.sealed.take().filter(|s| s.tries > 0) {
            self.samples.drain(..sealed.samples.min(self.samples.len()));
            self.events.drain(..sealed.events.min(self.events.len()));
        }
        if identity.id != self.identity.id {
            // Another sandbox now. What the old one did is not its story.
            self.samples.clear();
            self.events.clear();
        }
        // Another network, maybe.
        (self.reach, self.reach_is_news) = (None, false);
        self.identity = identity;
        self.started = started;
        (self.seq, self.opened, self.since_info, self.failures) = (0, false, 0, 0);
        (self.not_before, self.next, self.last_sent) = (now, now, None);
    }

    /// There is another token: try at once.
    pub fn retry_now(&mut self, now: Duration) {
        (self.not_before, self.failures) = (now, 0);
    }

    /// Reports for the last time. `run` is what the command came to.
    pub fn end(&mut self, run: Option<Run>, now: Duration) {
        self.ending = true;
        self.run = run;
        self.not_before = now;
        // With a refused token there is nobody to say goodbye to.
        self.ended = matches!(self.state, State::BadToken(_) | State::Refused(_));
    }

    /// Reports a single time. `beside` means that an agent runs here and goes on reporting.
    pub fn once(&mut self, run: Option<Run>, beside: bool, now: Duration) -> Request {
        self.end(run, now);
        self.beside = beside;
        self.request(now)
    }

    /// When the next request is due, by the steady clock.
    pub fn due(&self) -> Duration {
        let wish = if self.ending || !self.opened || self.sealed.is_some() {
            Duration::ZERO
        } else if !self.events.is_empty() || self.reach_is_news {
            let gap = if self.hurry { HURRY_GAP } else { EVENT_GAP };
            self.last_sent.map_or(Duration::ZERO, |last| last + gap).min(self.next)
        } else {
            self.next
        };
        wish.max(self.not_before)
    }

    /// Puts the next request together, or the same one again if it was not answered.
    pub fn request(&mut self, now: Duration) -> Request {
        let sealed = if let Some(sealed) = self.sealed.take() {
            Sealed { tries: sealed.tries + 1, ..sealed }
        } else {
            self.hurry = false;
            self.seal(now)
        };
        let request = self.write(&sealed);
        self.last_sent = Some(now);
        self.sealed = Some(sealed);
        request
    }

    fn seal(&mut self, now: Duration) -> Sealed {
        self.seq += 1;
        let why = if self.beside {
            Why::Event
        } else if self.ending {
            Why::End
        } else if !self.opened {
            if self.known { Why::Restore } else { Why::Start }
        } else if (!self.events.is_empty() || self.reach_is_news) && now < self.next {
            Why::Event
        } else {
            Why::Tick
        };
        let info = !self.opened || self.since_info + 1 >= INFO_EVERY;
        let run = self.ending && self.run.is_some();
        self.reach_is_news = false;
        let mut sealed = Sealed { seq: self.seq, why, samples: 0, events: self.events.len(), info, run, reach: self.reach.take(), tries: 1 };
        // Everything but the samples first, then as many samples as fit.
        let mut size = self.write(&sealed).body.len();
        for sample in &self.samples {
            let mut one = Writer::new(512);
            sample.write(&mut one);
            size += one.len() + 1;
            if size > FULL {
                break;
            }
            sealed.samples += 1;
        }
        sealed
    }

    fn write(&self, sealed: &Sealed) -> Request {
        let mut out = Writer::new(1024 + 512 * sealed.samples);
        out.open('{');
        out.whole("v", 1);
        out.text("agent", env!("CARGO_PKG_VERSION"));
        out.text("id", &self.identity.id);
        out.text("boot", &self.identity.boot);
        out.whole("seq", i64::try_from(sealed.seq).unwrap_or(i64::MAX));
        out.text("why", sealed.why.name());
        if !self.identity.from.is_empty() && !self.opened {
            out.text("from", &self.identity.from);
        }
        out.key("now");
        let time_at = out.len();
        out.digits(1_000_000_000_000);
        if let Some(started) = self.started {
            out.whole("started", i64::try_from(started).unwrap_or(i64::MAX));
        }
        out.whole("every", i64::try_from(self.every).unwrap_or(i64::MAX));
        if sealed.info {
            self.info.write(&mut out);
        }
        if sealed.samples > 0 {
            out.key("samples");
            out.open('[');
            self.samples.iter().take(sealed.samples).for_each(|s| s.write(&mut out));
            out.close(']');
        }
        if sealed.events > 0 {
            out.key("events");
            out.open('[');
            self.events.iter().take(sealed.events).for_each(|e| e.write(&mut out));
            out.close(']');
        }
        if let Some(look) = &sealed.reach {
            look.write(&mut out);
        }
        if let Some(run) = self.run.as_ref().filter(|_| sealed.run) {
            out.key("run");
            out.open('{');
            out.text("name", &run.name);
            if let Some(code) = run.code {
                out.whole("code", code.into());
            }
            if let Some(signal) = run.signal {
                out.whole("signal", signal.into());
            }
            out.whole("ms", i64::try_from(run.milliseconds).unwrap_or(i64::MAX));
            out.close('}');
        }
        out.close('}');
        Request { body: out.finish(), time_at }
    }

    /// Whether there is anything that the server has not taken yet, apart from samples.
    pub fn has_events(&self) -> bool {
        !self.events.is_empty()
    }

    /// Whether an event of this kind waits to be sent for the first time.
    pub fn is_about_to_tell(&self, kind: &str) -> bool {
        self.events.iter().skip(self.sealed.as_ref().map_or(0, |s| s.events)).any(|e| e.kind == kind)
    }

    /// Takes the server's answer to the last request. `jitter` is a random number from 0.8 to 1.2.
    pub fn answered(&mut self, result: Result<Answer, Trouble>, now: Duration, jitter: f64) {
        let Some(sealed) = &self.sealed else { return };
        let answer = match result {
            Ok(answer) => answer,
            Err(trouble) => {
                self.state = State::Unreachable(trouble);
                return self.back_off(None, now, jitter);
            }
        };
        let wait = |seconds: u64| now + Duration::from_secs(seconds);
        match answer.status {
            200..=299 => {
                self.since_info = if sealed.info { 0 } else { self.since_info + 1 };
                self.every = answer.every.unwrap_or(USUAL_INTERVAL).max(self.own_every.unwrap_or(0));
                self.state = State::Fine;
                let first = !self.opened;
                (self.opened, self.known, self.failures) = (true, true, 0);
                self.finish_sealed(now);
                if first {
                    self.next = self.next.min(self.last_sent.unwrap_or(now) + SECOND);
                }
            }
            400 | 413 | 422 => {
                // Sending it again cannot help. The next one is a new try with the next samples.
                self.state = State::Busy(answer.status);
                self.finish_sealed(now);
                self.failures = self.failures.saturating_add(1);
                self.not_before = if self.ending { now } else { wait(self.every) };
            }
            401 => {
                self.failures = self.failures.saturating_add(1);
                self.not_before = wait(if self.failures <= 5 { 60 } else { 300 });
                self.state = State::BadToken(answer.reason);
                self.ended = self.ending;
            }
            403 => {
                // A place can become free any moment, a plan does not change that fast.
                let soon = answer.wait.filter(|_| answer.reason == "limit_reached").map(|s| s.clamp(5, 300));
                self.not_before = now + soon.map_or(Duration::from_secs(300), |s| no_earlier(s, jitter));
                self.state = State::Refused(answer.reason);
                self.ended = self.ending;
            }
            status => {
                self.state = State::Busy(status);
                self.back_off(answer.wait.filter(|_| matches!(status, 429 | 503)), now, jitter);
            }
        }
    }

    fn finish_sealed(&mut self, now: Duration) {
        let Some(sealed) = self.sealed.take() else { return };
        self.samples.drain(..sealed.samples.min(self.samples.len()));
        self.events.drain(..sealed.events.min(self.events.len()));
        self.ended |= sealed.why == Why::End;
        let more = self.samples.len() > 8;
        self.next = if more { now + BACKLOG_GAP } else { self.last_sent.unwrap_or(now) + Duration::from_secs(self.every) };
    }

    /// 1, 2, 4 … 60 seconds, a little more or less so that a thousand sandboxes do not come back in step.
    fn back_off(&mut self, asked: Option<u64>, now: Duration, jitter: f64) {
        let usual = 1_u64 << self.failures.min(6);
        self.failures = self.failures.saturating_add(1);
        let pause = match asked {
            Some(seconds) => no_earlier(seconds, jitter),
            None => Duration::from_secs(usual.min(60)).mul_f64(jitter.clamp(0.8, 1.2)),
        };
        self.not_before = now + pause;
    }
}

/// What the server asked for and up to a tenth more, so that not everybody comes at once.
fn no_earlier(seconds: u64, jitter: f64) -> Duration {
    Duration::from_secs(seconds).mul_f64(1.0 + (jitter - 0.8).clamp(0.0, 0.4) / 4.0)
}

impl Info {
    fn write(&self, out: &mut Writer) {
        out.key("info");
        out.open('{');
        for (name, value) in self.texts.iter().filter(|(_, value)| !value.is_empty()) {
            out.text(name, value);
        }
        if let Some(cpus) = self.cpus {
            out.number("cpus", cpus, 3);
        }
        if let Some(memory) = self.memory {
            out.whole("mem", i64::try_from(memory).unwrap_or(i64::MAX));
        }
        if !self.tags.is_empty() {
            out.key("tags");
            out.open('{');
            for (name, value) in &self.tags {
                out.text(name, value);
            }
            out.close('}');
        }
        out.close('}');
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::{Cause, Stage};
    use crate::provider::Provider;
    use crate::settings::Settings;

    const fn s(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    fn identity(id: &str) -> Identity {
        Identity::new(None, &Settings::from_environment(), &Provider { id: id.into(), ..Provider::default() })
    }

    fn reporter() -> Reporter {
        Reporter::new(identity("box"), Some(1_700_000_000), None)
    }

    fn sample(time: i64) -> Sample {
        Sample { time, ..Sample::default() }
    }

    #[allow(clippy::unnecessary_wraps)] // as it comes from the client
    fn says(status: u16) -> Result<Answer, Trouble> {
        Ok(Answer { status, ..Answer::default() })
    }

    fn dead() -> Result<Answer, Trouble> {
        Err(Trouble { stage: Stage::Connect, cause: Cause::Silent })
    }

    /// The value of a simple field, as text.
    fn field(request: &Request, name: &str) -> String {
        let key = format!("\"{name}\":");
        let rest = request.body.split_once(&key).map(|(_, rest)| rest).unwrap_or_default();
        rest.split([',', '}', ']']).next().unwrap_or_default().trim_matches('"').to_owned()
    }

    fn seen(r: &mut Reporter, now: u64) -> (String, String) {
        let request = r.request(s(now));
        (field(&request, "why"), field(&request, "seq"))
    }

    #[test]
    fn a_usual_life() {
        let mut r = reporter();
        r.add_sample(sample(1));
        assert_eq!(r.due(), Duration::ZERO);
        assert_eq!(seen(&mut r, 100), ("start".into(), "1".into()));
        r.answered(says(202), s(100), 1.0);
        assert_eq!(r.due(), s(105), "the second report comes soon");
        assert_eq!(seen(&mut r, 105), ("tick".into(), "2".into()));
        r.answered(Ok(Answer { status: 202, every: Some(30), ..Answer::default() }), s(105), 1.0);
        assert_eq!((r.due(), r.every()), (s(135), 30), "from then on as the server says");
        r.end(None, s(120));
        assert_eq!(r.due(), s(120));
        assert_eq!(seen(&mut r, 120), ("end".into(), "3".into()));
        assert!(!r.ended());
        r.answered(says(202), s(120), 1.0);
        assert!(r.ended());
    }

    #[test]
    fn addresses_go_with_one_report_and_bad_news_hurry() {
        let look = |good: bool| {
            let result = if good { Ok(7) } else { Err(Trouble { stage: Stage::Connect, cause: Cause::Silent }) };
            Look { time: 1, found: vec![crate::reach::Found { address: "a.b".into(), result, since: 1 }] }
        };
        let mut r = reporter();
        r.request(s(100));
        r.add_reach(look(false), true, s(100));
        assert!(!r.request(s(101)).body.contains("reach"), "the first one, sent again, stays as it was");
        r.answered(says(202), s(101), 1.0);
        assert_eq!(r.due(), s(102), "bad news");
        let told = r.request(s(102));
        assert!(told.body.contains(r#""reach":{"t":1,"list":[{"a":"a.b","at":"connect","no":"silent","since":1}]}"#));
        r.answered(dead(), s(102), 1.0);
        r.add_reach(look(true), true, s(103));
        assert_eq!(r.request(s(103)), told, "sent again without a change");
        r.answered(says(202), s(103), 1.0);
        assert_eq!(r.due(), s(108), "good news wait for others");
        assert!(r.request(s(108)).body.contains(r#"{"a":"a.b","ms":7}"#));
        r.answered(says(202), s(108), 1.0);
        r.add_reach(look(true), false, s(110));
        assert_eq!(r.due(), s(123), "no news go with the usual report");
        assert!(r.request(s(123)).body.contains("reach"));
        r.answered(says(202), s(123), 1.0);
        assert!(!r.request(s(138)).body.contains("reach"), "said once");
    }

    #[test]
    fn a_repeated_request_is_the_same() {
        let mut r = reporter();
        r.add_sample(sample(1));
        let first = r.request(s(0));
        assert_eq!(first.body.get(first.time_at..first.time_at + 13), Some("1000000000000"));
        for (try_number, pause) in [1, 2, 4, 8, 16, 32, 60, 60].into_iter().enumerate() {
            let now = s(1000 * try_number as u64);
            r.add_sample(sample(2));
            r.answered(dead(), now, 1.0);
            assert_eq!(r.due(), now + s(pause));
            assert_eq!(r.request(now + s(pause)), first);
        }
        r.answered(says(202), s(9000), 1.0);
        let second = r.request(s(9001));
        assert_eq!((field(&second, "seq").as_str(), second.body.matches("\"t\":2").count()), ("2", 8));
    }

    #[test]
    fn waiting_as_the_server_asks() {
        for (status, wait, jitter, low, high) in [
            (429, Some(7), 0.8, 7000, 7000),
            (503, Some(300), 1.2, 300_000, 330_000),
            (500, Some(7), 1.0, 1000, 1000), // only 429 and 503 may ask
            (404, None, 0.8, 800, 800),
            (401, None, 1.0, 60_000, 60_000),
            (403, None, 1.0, 300_000, 300_000),
            (403, Some(30), 1.0, 300_000, 300_000), // paused or not in the plan
        ] {
            let mut r = reporter();
            r.request(s(0));
            r.answered(Ok(Answer { status, wait, ..Answer::default() }), s(0), jitter);
            let due = r.due().as_millis();
            assert!((low..=high).contains(&due), "{status}: {due}");
        }
    }

    #[test]
    fn no_room_in_the_plan() {
        for (wait, jitter, low, high) in
            [(Some(30), 0.8, 30_000, 30_000), (Some(30), 1.2, 30_000, 33_000), (Some(1), 0.8, 5000, 5000), (None, 1.0, 300_000, 300_000)]
        {
            let mut r = reporter();
            r.request(s(0));
            r.answered(Ok(Answer { status: 403, reason: "limit_reached".into(), wait, ..Answer::default() }), s(0), jitter);
            let due = r.due().as_millis();
            assert!((low..=high).contains(&due), "{wait:?}: {due}");
        }
    }

    #[test]
    fn it_says_how_often_it_reports() {
        for (own, theirs, first, then) in [(None, Some(30), 15, 30), (Some(60), Some(15), 60, 60), (Some(5), Some(15), 15, 15), (None, None, 15, 15)] {
            let mut r = Reporter::new(identity("box"), None, own);
            assert_eq!(field(&r.request(s(0)), "every"), first.to_string());
            r.answered(Ok(Answer { status: 202, every: theirs, ..Answer::default() }), s(0), 1.0);
            assert_eq!(field(&r.request(s(5)), "every"), then.to_string());
        }
    }

    #[test]
    fn a_refused_token() {
        let mut r = reporter();
        for _ in 0..5 {
            r.request(s(0));
            r.answered(says(401), s(0), 1.0);
            assert_eq!(r.due(), s(60));
        }
        r.request(s(0));
        r.answered(says(401), s(0), 1.0);
        assert_eq!(r.due(), s(300));
        r.retry_now(s(10));
        assert_eq!(r.due(), s(10));
        assert_eq!(seen(&mut r, 10), ("start".into(), "1".into()));
        r.answered(says(401), s(10), 1.0);
        r.end(None, s(11));
        assert!(r.ended(), "nobody to say goodbye to");
    }

    #[test]
    fn a_request_that_cannot_be_helped_is_thrown_away() {
        for status in [400, 413, 422] {
            let mut r = reporter();
            r.add_sample(sample(1));
            r.request(s(0));
            r.answered(says(status), s(0), 1.0);
            r.add_sample(sample(2));
            let next = r.request(r.due());
            assert_eq!((field(&next, "why"), field(&next, "seq")), ("start".into(), "2".into()));
            assert!(next.body.contains("\"info\"") && !next.body.contains("\"t\":1}"));
        }
    }

    #[test]
    fn nothing_grows_without_end() {
        let mut r = reporter();
        let long = "\u{10348}".repeat(64);
        let info = Info { texts: vec![("name", long.clone()); 8], tags: vec![(long.clone(), long.clone()); 16], ..Info::default() };
        r.set_info(info);
        r.add_sample(sample(-1));
        r.request(s(0));
        for i in 0..100_000 {
            let top = Some(crate::sample::Top { name: long.clone(), value: 1.0 });
            r.add_sample(Sample { disk_at: long.clone(), top_cpu: top.clone(), top_memory: top, ..sample(i) });
            r.add_event(Event { who: long.clone(), ..Event::new(i, "oom_kill") });
        }
        assert_eq!((r.samples.len(), r.events.len()), (MOST_SAMPLES, MOST_EVENTS));
        assert_eq!(r.samples.front().map(|s| s.time), Some(-1), "what is on its way stays");
        let mut requests = 0;
        while !(r.samples.is_empty() && r.events.is_empty()) {
            r.answered(says(202), s(1), 1.0);
            let request = r.request(s(1));
            assert!(request.body.len() <= 64 * 1024, "{}", request.body.len());
            requests += 1;
            assert!(requests < 20);
            if r.sealed.as_ref().is_some_and(|sealed| sealed.samples == r.samples.len()) {
                break;
            }
        }
    }

    #[test]
    fn events_go_at_once_but_not_in_a_storm() {
        let mut r = reporter();
        r.request(s(0));
        r.answered(says(202), s(0), 1.0);
        r.request(s(5));
        r.answered(says(202), s(5), 1.0);
        r.add_event(Event::new(12, "oom_kill"));
        assert_eq!(r.due(), s(10));
        assert_eq!(seen(&mut r, 12).0, "event");
        r.answered(says(202), s(12), 1.0);
        r.add_event(Event::new(13, "oom_kill"));
        assert_eq!(r.due(), s(17));
        r.request(s(17));
        r.answered(dead(), s(17), 1.0);
        r.add_event(Event::new(18, "oom_kill"));
        assert_eq!(r.due(), s(18), "a silent server is not asked more often because of events");
    }

    #[test]
    fn last_words_do_not_wait_but_make_no_storm() {
        let mut r = reporter();
        r.request(s(0));
        r.answered(says(202), s(0), 1.0);
        r.request(s(5));
        r.answered(says(202), s(5), 1.0);
        r.add_last_words(Event::new(5, "mem_high"), s(5));
        assert!(r.is_about_to_tell("mem_high") && !r.is_about_to_tell("oom_kill"));
        assert_eq!(r.due(), s(6), "a second after the last one");
        assert_eq!(seen(&mut r, 6).0, "event");
        assert!(!r.is_about_to_tell("mem_high"), "it is on its way");
        r.answered(says(202), s(6), 1.0);
        for time in [7, 12, 20] {
            r.add_last_words(Event::new(time, "mem_high"), s(time as u64));
        }
        assert_eq!(r.due(), s(7), "15 seconds later it may be in a hurry again");
        let mut r = reporter();
        r.request(s(0));
        r.answered(says(202), s(0), 1.0);
        r.add_last_words(Event::new(1, "mem_high"), s(1));
        r.request(s(1));
        r.answered(says(202), s(1), 1.0);
        r.add_last_words(Event::new(3, "mem_high"), s(3));
        assert_eq!(r.due(), s(6), "before that it waits like any other");
        // Sending an older request again does not use the hurry up.
        r.request(s(6));
        r.answered(dead(), s(6), 1.0);
        r.add_last_words(Event::new(70, "mem_high"), s(70));
        r.request(s(70));
        r.answered(says(202), s(70), 1.0);
        assert_eq!(r.due(), s(71));
    }

    #[test]
    fn after_a_restore() {
        let mut r = reporter();
        r.add_sample(sample(1));
        r.request(s(0));
        r.answered(says(202), s(0), 1.0);
        r.add_sample(sample(2));
        r.request(s(5)); // on its way when the sandbox is frozen
        r.add_sample(sample(3));
        let old = r.identity().clone();
        let new = old.after_restore(None, &Settings::from_environment(), &Provider { id: "box".into(), ..Provider::default() }, false);
        r.restore(new, Some(5), s(9));
        r.answered(says(202), s(9), 1.0); // a late answer belongs to nobody
        let request = r.request(s(9));
        assert_eq!((field(&request, "why"), field(&request, "seq"), field(&request, "from")), ("restore".into(), "1".into(), "box".into()));
        assert_ne!(field(&request, "boot"), old.boot);
        assert!(!request.body.contains("\"t\":2") && request.body.contains("\"t\":3") && request.body.contains("\"info\""));
        r.answered(says(202), s(9), 1.0);
        assert!(!r.request(s(14)).body.contains("\"from\""));

        // A copy does not tell the story of the original.
        r.add_sample(sample(4));
        let copy = r.identity().after_restore(None, &Settings::from_environment(), &Provider { id: "copy".into(), ..Provider::default() }, false);
        r.restore(copy, None, s(20));
        assert!(!r.request(s(20)).body.contains("samples"));
    }

    #[test]
    fn info_comes_again() {
        let mut r = reporter();
        let with_info: Vec<bool> = (0..41)
            .map(|i| {
                let has = r.request(s(i)).body.contains("\"info\"");
                r.answered(says(202), s(i), 1.0);
                has
            })
            .collect();
        let at: Vec<usize> = with_info.iter().enumerate().filter(|(_, has)| **has).map(|(i, _)| i).collect();
        assert_eq!(at, [0, 20, 40]);
    }

    #[test]
    fn the_clock_moves_what_waits() {
        let mut r = reporter();
        r.add_sample(sample(100));
        r.shift(-3);
        assert!(r.request(s(0)).body.contains("\"t\":97"));
        r.shift(i64::MIN);
    }

    #[test]
    fn a_run_is_told_once_at_the_end() {
        let mut r = reporter();
        let run = Run { name: "pytest".into(), code: None, signal: Some(9), milliseconds: 5 };
        r.request(s(0)); // the start is still on its way when the command ends
        r.end(Some(run.clone()), s(0));
        r.answered(says(202), s(0), 1.0);
        let last = r.request(s(0));
        assert!(last.body.ends_with(r#""run":{"name":"pytest","signal":9,"ms":5}}"#), "{}", last.body);
        assert_eq!(field(&last, "why"), "end");
        let beside = reporter().once(Some(run), true, s(0));
        assert_eq!(field(&beside, "why"), "event");
    }
}
