//! `sandhopper check`: does it work, and if not, what to do.

use crate::agent;
use crate::collect::Collector;
use crate::identity::Identity;
use crate::net::{Answer, Cause, Client, DEFAULT_URL, Parcel, Stage, Timing, Trouble};
use crate::provider::{self, Provider};
use crate::reach;
use crate::report::{Info, Reporter, Run};
use crate::sample::{Event, Sample};
use crate::settings::{Credential, Settings, Source};
use crate::sys::{self, Clock};
use crate::text;
use crate::token::Kind;
use crate::ui::Page;
use crate::wake::Moment;
use std::path::Path;
use std::time::Duration;

/// Longest time for connecting or for the report.
const PATIENCE: Duration = Duration::from_secs(10);

/// What a single report is about.
pub struct Errand {
    /// Samples to send.
    pub samples: Vec<Sample>,
    /// Events to send.
    pub events: Vec<Event>,
    /// How a command ended.
    pub run: Option<Run>,
    /// An agent is running here and goes on reporting.
    pub beside: bool,
    /// Longest time for it.
    pub limit: Duration,
}

/// One visit: everything that `check`, `test` and a single report have in common.
pub struct Visit {
    /// What was set.
    pub settings: Settings,
    /// Takes the samples.
    pub collector: Collector,
    /// Who runs this sandbox.
    pub provider: Provider,
}

impl Visit {
    /// Looks around.
    pub fn new(settings: Settings) -> Self {
        let mut collector = Collector::new(Path::new("/"), settings.stated);
        let provider = provider::find(collector.files(), |name| std::env::var(name).ok());
        Self { settings, collector, provider }
    }

    /// Takes a sample.
    pub fn sample(&mut self, timing: &Timing) -> Sample {
        let now = Moment::now();
        self.collector.sample(now.steady, now.unix(), timing).sample
    }

    /// The id under which this sandbox reports.
    pub fn identity(&self, credential: Option<&Credential>) -> Identity {
        Identity::new(credential, &self.settings, &self.provider)
    }

    /// `info` for the report.
    pub fn info(&mut self, credential: &Credential) -> Info {
        let template = credential.template().map(str::to_owned).or_else(|| self.settings.template.clone());
        agent::info(&mut self.collector, &self.settings, &self.provider, template)
    }

    /// Sends a single report.
    pub fn report(&mut self, client: &mut Client, credential: &Credential, errand: Errand, timing: &mut Timing) -> Result<(Answer, String), Trouble> {
        let identity = self.identity(Some(credential));
        let id = identity.id.clone();
        let now = Moment::now();
        let mut reporter = Reporter::new(identity, agent::started(&mut self.collector, &self.provider, &now), self.settings.every);
        reporter.set_info(self.info(credential));
        errand.samples.into_iter().for_each(|s| reporter.add_sample(s));
        errand.events.into_iter().for_each(|e| reporter.add_event(e));
        let request = reporter.once(errand.run, errand.beside, now.steady);
        let mut parcel = Parcel { token: credential.secret.clone(), body: request.body.into_bytes(), time_at: request.time_at, limit: errand.limit };
        client.send(&mut parcel, timing).map(|answer| (answer, id))
    }
}

/// Shows what the agent sees and whether reports arrive. True if everything is fine.
pub fn check(settings: Settings, running: bool, page: &Page) -> bool {
    let mut visit = Visit::new(settings);
    let first = visit.sample(&Timing::default());
    page.title(&format!("sandhopper {}", env!("CARGO_PKG_VERSION")));
    show_sandbox(&mut visit, page);
    let looked_at = sys::clock(Clock::Steady);

    let credential = show_token(&visit, page);
    let connected = connect(&visit.settings, page);
    let (Some(credential), Some((mut client, mut timing))) = (credential, connected) else {
        page.sum(false, "Not ready yet: see the lines with ✗ above.");
        return false;
    };
    // Use of the processor can only be told from two looks some time apart.
    let since = sys::clock(Clock::Steady).saturating_sub(looked_at);
    std::thread::sleep(Duration::from_millis(250).saturating_sub(since));
    let second = visit.sample(&timing);
    let host = client.host().name.clone();
    let errand = Errand { samples: vec![first, second], events: vec![], run: None, beside: running, limit: PATIENCE };
    match visit.report(&mut client, &credential, errand, &mut timing) {
        Ok((answer, id)) if (200..300).contains(&answer.status) => {
            page.good("WatchFor", &format!("took a report in {}", text::milliseconds(timing.push.unwrap_or(0.0))));
            show_addresses(&visit.settings, &client, page);
            page.sum(true, &format!("It works. This sandbox reports as {}.", called(&visit.settings.name, &id)));
            if let Some(address) = &answer.page {
                page.hint(&format!("See it at:             {address}"));
            }
            page.hint(if running { "The agent is already running here." } else { "Keep it reporting:  sandhopper start" });
            true
        }
        Ok((answer, id)) => {
            let (what, advice) = explain_answer(&answer, &id, &credential, &host);
            page.bad("WatchFor", &what);
            page.sum(false, &advice);
            false
        }
        Err(trouble) => {
            page.bad("WatchFor", &trouble.words(&host));
            page.sum(false, &advice(&trouble, &host));
            false
        }
    }
}

/// Whether the addresses of `WATCHFOR_REACH` can be reached.
fn show_addresses(settings: &Settings, client: &Client, page: &Page) {
    for (i, found) in reach::look(&settings.reach, client).iter().enumerate() {
        let name = if i == 0 { "Addresses" } else { "" };
        match &found.result {
            Ok(ms) => page.good(name, &format!("{}, {}", found.address, text::milliseconds(f64::from(*ms)))),
            Err(trouble) => page.bad(name, &trouble.words(&found.address)),
        }
    }
}

/// The name that somebody gave this sandbox, if any, and its id.
fn called(name: &str, id: &str) -> String {
    if name.is_empty() || name == id { id.to_owned() } else { format!("{name} ({id})") }
}

fn show_sandbox(visit: &mut Visit, page: &Page) {
    // A second look for the use of the processor would cost time before the first line appears. Memory is known at once.
    let stated = visit.settings.stated;
    let (cores, memory) = visit.collector.size();
    let name = provider::title(visit.provider.name);
    let id = visit.identity(visit.settings.credential().ok().flatten().as_ref()).id;
    let unnamed = visit.provider.id.is_empty() && visit.settings.id.is_none() && !id.is_empty();
    page.fact(
        "Sandbox",
        &if name.is_empty() {
            "a machine or container of its own".to_owned()
        } else if unnamed {
            name.to_owned()
        } else {
            format!("{name}, {id}")
        },
    );
    let template = visit.settings.credential().ok().flatten().and_then(|c| c.template().map(str::to_owned)).or_else(|| visit.settings.template.clone());
    let template = template.unwrap_or_else(|| visit.provider.template.clone());
    if !template.is_empty() {
        page.fact("Template", &template);
    }
    if !visit.provider.region.is_empty() {
        page.fact("Region", &visit.provider.region);
    }
    let given = |yes: bool| if yes { " (limit given by you)" } else { "" };
    if let Some(cores) = cores {
        page.fact("CPU", &format!("{}{}", cores_text(cores), given(stated.cpus.is_some())));
    }
    match (memory.used, memory.total) {
        (Some(used), Some(total)) => page.fact("Memory", &format!("{} of {} in use{}", text::bytes(used), text::bytes(total), given(stated.memory.is_some()))),
        (Some(used), None) => {
            page.fact("Memory", &format!("{} in use. The limit is hidden here: set WATCHFOR_MEMORY_MB to see percentages", text::bytes(used)));
        }
        (None, Some(total)) => page.fact("Memory", &text::bytes(total)),
        (None, None) => {}
    }
    let look = visit.sample(&Timing::default());
    if let (Some(used), Some(total)) = (look.numbers.disk_used, look.numbers.disk_total) {
        page.fact("Disk", &format!("{} of {} in use on {}", text::bytes(used as u64), text::bytes(total as u64), look.disk_at));
    }
    page.line("");
    for problem in &visit.settings.problems {
        page.note("Settings", problem);
    }
}

fn show_token(visit: &Visit, page: &Page) -> Option<Credential> {
    let file = text::clean(visit.settings.token_file.to_string_lossy().as_bytes());
    match visit.settings.credential() {
        Ok(Some(credential)) => {
            let place = if credential.source == Source::File { format!(", from {file}") } else { String::new() };
            match &credential.kind {
                Kind::Key => {
                    page.good("Token", &format!("this is the key itself{place}"));
                    page.note("", "Better make a token per sandbox on your backend: sandhopper token");
                }
                Kind::Token(claims) => {
                    let whose = claims.sandbox.as_ref().map_or_else(|| "for any sandbox of the monitor".to_owned(), |s| format!("for {s} only"));
                    let now = sys::clock(Clock::Wall).as_secs();
                    if claims.expires <= now {
                        page.bad("Token", &format!("expired on {} UTC{place}", text::date(claims.expires)));
                        page.hint("                Make a new one on your backend: sandhopper token");
                        return None;
                    }
                    page.good("Token", &format!("{whose}, valid for {}{place}", text::span(claims.expires - now)));
                }
            }
            Some(credential)
        }
        Ok(None) => {
            page.bad("Token", &format!("none. Set WATCHFOR_TOKEN or write it into {file}"));
            None
        }
        Err(why) => {
            page.bad("Token", why);
            None
        }
    }
}

/// Makes a connection and shows each part of it.
fn connect(settings: &Settings, page: &Page) -> Option<(Client, Timing)> {
    let client = settings.host.clone().map_err(str::to_owned).and_then(|host| Client::new(host, settings.proxy.clone(), settings.authorities.clone()));
    let mut client = match client {
        Ok(client) => client,
        Err(why) => {
            page.bad("Address", &why);
            return None;
        }
    };
    let host = client.host().name.clone();
    let mut timing = Timing::default();
    let result = client.connect(PATIENCE, &mut timing);
    let took = |ms: Option<f64>| ms.map(text::milliseconds).unwrap_or_default();
    let stage = result.as_ref().err().map(|t| t.stage);
    let through = if client.uses_proxy() { " (through the proxy)" } else { "" };
    if stage != Some(Stage::Lookup) {
        page.good("Name lookup", &format!("{host}, {}", took(timing.dns)));
        if stage != Some(Stage::Connect) {
            page.good("Connection", &format!("{}{through}", took(timing.tcp)));
            if stage.is_none() {
                page.good("Encryption", &format!("TLS 1.3, {}", took(timing.tls)));
            }
        }
    }
    if let Err(trouble) = result {
        let name = match trouble.stage {
            Stage::Lookup => "Name lookup",
            Stage::Connect => "Connection",
            Stage::Tls | Stage::Answer => "Encryption",
        };
        page.bad(name, &trouble.words(&host));
        page.hint(&format!("  {:13}{}", "", advice(&trouble, &host)));
        return None;
    }
    Some((client, timing))
}

/// What to do about it.
fn advice(trouble: &Trouble, host: &str) -> String {
    match (&trouble.cause, trouble.stage) {
        (Cause::NoAddress, _) => "Does this sandbox have internet access? Some providers close it unless you ask.".into(),
        (Cause::Refused | Cause::Cut | Cause::Silent | Cause::NoWay, Stage::Connect | Stage::Tls) => {
            format!("This sandbox's network seems to block {host}. Allow it with your provider.")
        }
        (Cause::Proxy, _) => format!("Allow {host} in the proxy, or add it to NO_PROXY."),
        (Cause::UnknownAuthority, _) => {
            "Something in between shows its own certificate. If that is your proxy, name its authority file in SSL_CERT_FILE.".into()
        }
        (Cause::WrongHost | Cause::Nonsense | Cause::OldTls, _) => "Somebody else answers in its place: a proxy, a login page, or a wrong WATCHFOR_URL.".into(),
        (Cause::Expired, _) => format!("The clock here says {} UTC. If that is wrong, set it.", text::date(sys::clock(Clock::Wall).as_secs())),
        _ => "Try again in a minute. If it stays like this, write to us: https://watchfor.io".into(),
    }
}

/// What a refusal means, and what to do about it.
fn explain_answer(answer: &Answer, id: &str, credential: &Credential, host: &str) -> (String, String) {
    let new_token = "Make a new one on your backend: sandhopper token".to_owned();
    match answer.status {
        401 | 403 => {
            let advice = match answer.reason.as_str() {
                "token_unknown" => "Was its key deleted or replaced? Make a token from a key that WatchFor shows for this monitor.".into(),
                "wrong_sandbox" => format!("It was made for {}, and this sandbox reports as {id}.", credential.sandbox().unwrap_or("another one")),
                "token_expired" => new_token,
                "plan_forbidden" | "limit_reached" => "See the plans at https://watchfor.io/pricing".into(),
                "paused" => "Switch it on again in WatchFor, then this sandbox appears there.".into(),
                _ => new_token,
            };
            (agent::refusal(&answer.reason).into(), advice)
        }
        404 | 405 => {
            let advice = if DEFAULT_URL.strip_prefix("https://") == Some(host) {
                "Something in between may answer in its place, for example a proxy. Try again in a minute."
            } else {
                "Is WATCHFOR_URL right? Without it, reports go to WatchFor itself."
            };
            (format!("{host} does not take sandbox reports"), advice.into())
        }
        400 | 413 | 422 => ("did not understand the report".into(), "Is this the newest version of sandhopper? See https://watchfor.io/sandhopper".into()),
        429 | 503 => ("is busy right now".into(), "The agent waits and tries again by itself: sandhopper start".into()),
        status => (format!("answered with an error ({status})"), "Try again in a minute. The agent does so by itself: sandhopper start".into()),
    }
}

/// `0.125 cores`, `1 core`
fn cores_text(cores: f64) -> String {
    let shown = text::number(cores, 3);
    format!("{shown} {}", if shown == "1" { "core" } else { "cores" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token::{self, Claims, Secret};

    fn credential(sandbox: Option<&str>) -> Credential {
        let key = Secret::new(b"wfsk_abcdefghijkl_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
        let secret = token::make(&key, &Claims { expires: 1_800_000_000, sandbox: sandbox.map(Into::into), template: None }).unwrap();
        Credential { kind: token::inspect(&secret).unwrap(), secret, source: Source::Variable }
    }

    #[test]
    fn a_given_name_comes_first() {
        assert_eq!(called("fix-login-bug", "run-1"), "fix-login-bug (run-1)");
        assert_eq!((called("", "run-1"), called("run-1", "run-1")), ("run-1".into(), "run-1".into()));
    }

    #[test]
    fn every_refusal_says_what_to_do() {
        let credential = credential(Some("run-1"));
        let ask =
            |status: u16, reason: &str, host: &str| explain_answer(&Answer { status, reason: reason.into(), ..Answer::default() }, "run-2", &credential, host);
        let mut all = Vec::new();
        for reason in ["token_unknown", "token_expired", "wrong_sandbox", "plan_forbidden", "limit_reached", "paused", "", "something new"] {
            for status in [401, 403] {
                all.push(ask(status, reason, "a.b"));
            }
        }
        for status in [400, 404, 405, 413, 422, 429, 500, 502, 503, 302, 100] {
            all.push(ask(status, "", "a.b"));
        }
        for (what, advice) in &all {
            assert!(!what.is_empty() && advice.len() > 20 && !what.contains('!') && !advice.contains('!'), "{what}: {advice}");
            assert!(!what.contains("wfs") && !advice.contains("wfs"), "no part of a token: {what}: {advice}");
        }
        assert_eq!(ask(401, "wrong_sandbox", "a.b").1, "It was made for run-1, and this sandbox reports as run-2.");
        // Nobody set WATCHFOR_URL, so it is not to blame.
        assert!(ask(404, "", "a.b").1.contains("WATCHFOR_URL"));
        assert!(!ask(404, "", "ingest.watchfor.io").1.contains("WATCHFOR_URL"));
    }

    #[test]
    fn every_trouble_says_what_to_do() {
        for stage in [Stage::Lookup, Stage::Connect, Stage::Tls, Stage::Answer] {
            for cause in [
                Cause::NoAddress,
                Cause::Refused,
                Cause::Cut,
                Cause::Silent,
                Cause::NoWay,
                Cause::Proxy,
                Cause::UnknownAuthority,
                Cause::WrongHost,
                Cause::Nonsense,
                Cause::OldTls,
                Cause::Expired,
            ] {
                let trouble = Trouble { stage, cause };
                assert!(!trouble.words("a.b").is_empty() && advice(&trouble, "a.b").len() > 20);
            }
        }
    }
}
