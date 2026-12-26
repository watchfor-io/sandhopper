//! Can the sandbox reach the addresses somebody named in `WATCHFOR_REACH`?
//!
//! The name is looked up, a connection is made, and where TLS is spoken the two sides agree on it. Then it is
//! closed: nothing is asked for and nothing is fetched. Every address has a thread of its own for as long as that
//! takes, so one that never answers holds up neither the others nor the reports.

use crate::json::Writer;
use crate::net::{Client, Host, Proxy, Trouble};
use crate::sys::{self, Clock};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::sync::mpsc::{Receiver, channel, sync_channel};
use std::time::Duration;

/// Most addresses.
pub const MOST: usize = 10;
/// Longest time for one address once its name has been looked up.
const ONE: Duration = Duration::from_secs(5);
/// Longest time for all of them. A name lookup cannot be cut short, so who is not back by then counts as silent.
const ALL: Duration = Duration::from_secs(8);
/// Between two looks when everything is fine.
const FINE_EVERY: Duration = Duration::from_secs(300);
/// The same as long as something cannot be reached.
const BAD_EVERY: Duration = Duration::from_secs(60);
/// The second look after something has just stopped working: a network may come up a moment later than the agent.
const SOON: Duration = Duration::from_secs(5);
/// As for the thread that sends the reports.
const STACK: usize = 256 * 1024;

/// An address to look at, and the proxy that leads there.
#[derive(Clone, PartialEq, Eq)]
pub struct Goal {
    /// Host and port.
    pub host: Host,
    /// It speaks TLS, so the two sides have to agree on encryption, too.
    pub tls: bool,
    /// `HTTPS_PROXY`, unless `NO_PROXY` excludes this host.
    pub proxy: Option<Proxy>,
}

/// What came of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The address, as in the settings.
    pub address: String,
    /// Milliseconds until the connection stood, or what was in the way.
    pub result: Result<u32, Trouble>,
    /// Since when it cannot be reached, unix seconds.
    pub since: i64,
}

/// One look at all addresses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Look {
    /// When, unix seconds.
    pub time: i64,
    /// In the order of the settings.
    pub found: Vec<Found>,
}

impl Look {
    /// The addresses that could not be reached, and why.
    fn missed(&self) -> impl Iterator<Item = (&str, &Trouble)> {
        self.found.iter().filter_map(|f| Some((f.address.as_str(), f.result.as_ref().err()?)))
    }

    /// Whether other addresses than in the look before cannot be reached.
    pub fn differs(&self, before: Option<&Self>) -> bool {
        let names = |look: &Self| look.missed().map(|(address, _)| address.to_owned()).collect::<Vec<_>>();
        before.is_none_or(|before| names(self) != names(before))
    }

    /// Notes since when each address cannot be reached.
    fn remember(&mut self, before: Option<&Self>) {
        for found in self.found.iter_mut().filter(|f| f.result.is_err()) {
            let known = before.and_then(|b| b.found.iter().find(|f| f.address == found.address && f.result.is_err()));
            found.since = known.map_or(self.time, |f| f.since);
        }
    }

    /// Whether everything could be reached.
    pub fn fine(&self) -> bool {
        self.missed().next().is_none()
    }

    /// Writes it into a report.
    pub fn write(&self, out: &mut Writer) {
        out.key("reach");
        out.open('{');
        out.whole("t", self.time);
        out.key("list");
        out.open('[');
        for found in &self.found {
            out.open('{');
            out.text("a", &found.address);
            match &found.result {
                Ok(ms) => out.whole("ms", i64::from(*ms)),
                Err(trouble) => {
                    let (at, why) = trouble.codes();
                    out.text("at", at);
                    out.text("no", why);
                    out.whole("since", found.since);
                }
            }
            out.close('}');
        }
        out.close(']');
        out.close('}');
    }
}

/// Looks at all addresses at the same time and waits for the last. An address that could not even be looked at,
/// because the sandbox gives no more threads, is left out.
pub fn look(goals: &[Goal], like: &Client) -> Vec<Found> {
    let until = sys::clock(Clock::Steady) + ALL;
    let (tell, heard) = channel();
    let mut results: Vec<Option<Result<u32, Trouble>>> = Vec::with_capacity(goals.len());
    for (i, goal) in goals.iter().enumerate() {
        let tls = goal.tls;
        let mut client = like.toward(goal.host.clone(), goal.proxy.clone());
        let tell = tell.clone();
        let started = std::thread::Builder::new().name("sandhopper-reach".into()).stack_size(STACK).spawn(move || {
            let _ = tell.send((i, client.knock(tls, ONE))); // too late if nobody listens any more
        });
        results.push(started.is_ok().then(|| Err(Trouble::silent())));
    }
    drop(tell);
    while let Some(left) = until.checked_sub(sys::clock(Clock::Steady)) {
        let Ok((i, result)) = heard.recv_timeout(left) else { break };
        if let Some(place) = results.get_mut(i) {
            *place = Some(result);
        }
    }
    goals.iter().zip(results).filter_map(|(goal, result)| Some(Found { address: goal.host.label(), result: result?, since: 0 })).collect()
}

/// Looks again and again, beside the main thread.
pub struct Scout {
    goals: Vec<Goal>,
    client: Client,
    /// Rings when a look is over.
    bell: File,
    coming: Option<Receiver<Vec<Found>>>,
    /// What was seen last.
    last: Option<Look>,
    /// That was a new trouble, and nobody has looked again yet.
    unconfirmed: bool,
    next: Duration,
}

impl Scout {
    /// Nothing to do without addresses.
    pub fn new(goals: Vec<Goal>, client: Client) -> Option<Self> {
        let bell = if goals.is_empty() { None } else { sys::bell().ok() };
        Some(Self { goals, client, bell: bell?, coming: None, last: None, unconfirmed: false, next: Duration::ZERO })
    }

    /// What to wait on.
    pub fn bell(&self) -> BorrowedFd<'_> {
        self.bell.as_fd()
    }

    /// When the next look is due, if none is on its way.
    pub fn due(&self) -> Option<Duration> {
        self.coming.is_none().then_some(self.next)
    }

    /// Not now, no memory is left for it.
    pub fn put_off(&mut self, until: Duration) {
        self.next = until;
    }

    /// After a restore the network may be another one: what is on its way is of the past.
    pub fn start_over(&mut self) {
        (self.coming, self.last, self.unconfirmed, self.next) = (None, None, false, Duration::ZERO);
    }

    /// Starts a look.
    pub fn start(&mut self, now: Duration) {
        let (tell, coming) = sync_channel(1);
        let goals = self.goals.clone();
        let Some(bell) = self.bell.try_clone().ok() else { return };
        let like = self.client.toward(self.client.host().clone(), None);
        let started = std::thread::Builder::new().name("sandhopper-reach".into()).stack_size(STACK).spawn(move || {
            if tell.send(look(&goals, &like)).is_ok() {
                let _ = (&mut &bell).write(&1_u64.to_ne_bytes());
            }
        });
        self.next = now + BAD_EVERY;
        self.coming = started.is_ok().then_some(coming);
    }

    /// What was seen, and whether that is news: something can be reached no more, or again, or a second look has
    /// confirmed that it cannot. `None` if the look is not over, or nothing could be looked at.
    pub fn take(&mut self, now: Duration, time: i64) -> Option<(Look, bool)> {
        let _ = (&mut &self.bell).read(&mut [0; 8]);
        let found = self.coming.as_ref()?.try_recv().ok()?;
        self.coming = None;
        if found.is_empty() {
            return None;
        }
        let mut look = Look { time, found };
        look.remember(self.last.as_ref());
        let changed = look.differs(self.last.as_ref());
        let news = changed || (self.unconfirmed && !look.fine());
        self.unconfirmed = changed && !look.fine();
        self.next = now
            + if look.fine() {
                FINE_EVERY
            } else if self.unconfirmed {
                SOON
            } else {
                BAD_EVERY
            };
        self.last = Some(look.clone());
        Some((look, news))
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::net::{Cause, Stage};

    fn found(address: &str, result: Result<u32, (Stage, Cause)>) -> Found {
        Found { address: address.into(), result: result.map_err(|(stage, cause)| Trouble { stage, cause }), since: 0 }
    }

    #[test]
    fn what_it_says() {
        let mut look = Look {
            time: 5,
            found: vec![
                found("github.com", Ok(23)),
                found("db.internal:5432", Err((Stage::Lookup, Cause::NoAddress))),
                found("[::1]", Err((Stage::Tls, Cause::Expired))),
            ],
        };
        look.remember(None);
        let mut out = Writer::new(64);
        out.open('{');
        look.write(&mut out);
        out.close('}');
        assert_eq!(
            out.finish(),
            r#"{"reach":{"t":5,"list":[{"a":"github.com","ms":23},{"a":"db.internal:5432","at":"lookup","no":"no_address","since":5},{"a":"[::1]","at":"tls","no":"certificate","since":5}]}}"#
        );
        let mut later = look.clone();
        later.time = 65;
        later.found[1].result = Ok(3);
        later.remember(Some(&look));
        assert_eq!(later.found[2].since, 5);
        let mut again = look.clone();
        again.time = 125;
        again.remember(Some(&later));
        assert_eq!((again.found[1].since, again.found[2].since), (125, 5));
    }

    #[test]
    fn news_is_what_changed_between_reachable_and_not() {
        let fine = Look { time: 1, found: vec![found("a", Ok(1)), found("b", Ok(2))] };
        let slower = Look { time: 2, found: vec![found("a", Ok(900)), found("b", Ok(2))] };
        let bad = Look { time: 3, found: vec![found("a", Ok(1)), found("b", Err((Stage::Connect, Cause::Silent)))] };
        let other_reason = Look { time: 4, found: vec![found("a", Ok(1)), found("b", Err((Stage::Connect, Cause::Refused)))] };
        assert!(fine.differs(None) && bad.differs(Some(&fine)) && fine.differs(Some(&bad)));
        assert!(!slower.differs(Some(&fine)) && !other_reason.differs(Some(&bad)));
        assert!(fine.fine() && !bad.fine());
    }
}
