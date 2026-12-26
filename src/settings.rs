//! Settings from environment variables, and where the token comes from.

use crate::files;
use crate::limits::Stated;
use crate::net::{DEFAULT_URL, Host, Proxy};
use crate::reach::{self, Goal};
use crate::sys;
use crate::text;
use crate::token::{self, Kind, Secret};
use std::path::{Path, PathBuf};

const TOKEN_FILE: &str = "/run/watchfor/token";
/// Longest time between two reports, in seconds.
const SLOWEST: u64 = 300;
/// Most tags that are sent.
const MOST_TAGS: usize = 16;

/// Everything that can be set.
#[derive(Clone, PartialEq)]
pub struct Settings {
    /// `WATCHFOR_TOKEN`, which is taken out of the environment.
    token: Option<Secret>,
    /// `WATCHFOR_TOKEN_FILE`
    pub token_file: PathBuf,
    /// `WATCHFOR_ID`
    pub id: Option<String>,
    /// `WATCHFOR_NAME`
    pub name: String,
    /// `WATCHFOR_TEMPLATE`
    pub template: Option<String>,
    /// `WATCHFOR_TAGS`
    pub tags: Vec<(String, String)>,
    /// `WATCHFOR_REACH`: can the sandbox reach these?
    pub reach: Vec<Goal>,
    /// `WATCHFOR_URL`
    pub host: Result<Host, &'static str>,
    /// `HTTPS_PROXY`, unless `NO_PROXY` excludes the server.
    pub proxy: Option<Proxy>,
    /// `WATCHFOR_EVERY`, seconds.
    pub every: Option<u64>,
    /// `WATCHFOR_MEMORY_MB` and `WATCHFOR_CPUS`
    pub stated: Stated,
    /// `SSL_CERT_FILE`
    pub authorities: Option<PathBuf>,
    /// What is wrong with the settings, in plain sentences. Such a setting is left out.
    pub problems: Vec<String>,
}

/// Where the token was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// In the token file.
    File,
    /// In `WATCHFOR_TOKEN`.
    Variable,
}

/// A key or token that has the right form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credential {
    /// The key or token itself.
    pub secret: Secret,
    /// Which of the two, and what it says about itself.
    pub kind: Kind,
    /// Where it was found.
    pub source: Source,
}

impl Credential {
    /// The sandbox it is for, if it is bound to one.
    pub fn sandbox(&self) -> Option<&str> {
        match &self.kind {
            Kind::Token(claims) => claims.sandbox.as_deref(),
            Kind::Key => None,
        }
    }

    /// The template it names.
    pub fn template(&self) -> Option<&str> {
        match &self.kind {
            Kind::Token(claims) => claims.template.as_deref(),
            Kind::Key => None,
        }
    }
}

impl Settings {
    /// Reads the environment and takes the secrets out of it. Only before any thread exists.
    pub fn from_environment() -> Self {
        let token = sys::take_variable("WATCHFOR_TOKEN");
        // The key has no business in a sandbox. If it is here anyway, at least the command does not get it.
        drop(sys::take_variable("WATCHFOR_KEY"));
        Self::read(token.map(|t| Secret::new(&t)), |name| Some(std::env::var_os(name)?.to_string_lossy().into_owned()))
    }

    /// Reads settings that `variable` gives by name.
    pub fn read(token: Option<Secret>, variable: impl Fn(&str) -> Option<String>) -> Self {
        let mut problems = Vec::new();
        let get = |name: &str| variable(name).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        let text = |name: &str| get(name).map(|v| text::clean(v.as_bytes()));
        let path = |name: &str| get(name).map(PathBuf::from).filter(|p| p.is_absolute());

        let id = get("WATCHFOR_ID").and_then(|id| {
            let fine = token::is_sandbox_id(&id);
            if !fine {
                problems.push("WATCHFOR_ID may have 1 to 64 letters, digits, dots, colons, dashes and underscores. It is ignored.".into());
            }
            fine.then_some(id)
        });
        let mut number = |name: &str, low: f64, high: f64| {
            let value = get(name)?;
            let read = value.parse::<f64>().ok().filter(|v| (low..=high).contains(v));
            if read.is_none() {
                problems.push(format!("{name} has to be a number from {} to {}. It is ignored.", text::number(low, 3), text::number(high, 0)));
            }
            read
        };
        let every = number("WATCHFOR_EVERY", 1.0, 86400.0).map(|s| s as u64);
        let cpus = number("WATCHFOR_CPUS", 0.01, 4096.0);
        let memory = number("WATCHFOR_MEMORY_MB", 1.0, 67_108_864.0).map(|mb| (mb * 1024.0 * 1024.0) as u64);
        if every.is_some_and(|s| s > SLOWEST) {
            problems.push(format!("WATCHFOR_EVERY can be {SLOWEST} at most, so {SLOWEST} is used."));
        }
        let every = every.map(|s| s.min(SLOWEST));
        let tags = get("WATCHFOR_TAGS").map(|t| read_tags(&t, &mut problems)).unwrap_or_default();
        let reach = get("WATCHFOR_REACH").map(|list| read_addresses(&list, &mut problems)).unwrap_or_default();
        let url = get("WATCHFOR_URL");
        let host = Host::from_url(url.as_deref().unwrap_or(DEFAULT_URL));
        let either = |lower: &str, upper: &str| get(lower).or_else(|| get(upper));
        let (through, without) = (either("https_proxy", "HTTPS_PROXY"), either("no_proxy", "NO_PROXY"));
        let proxy_to = |host: &Host| Proxy::from_variables(through.as_deref(), without.as_deref(), host);
        let proxy = host.as_ref().ok().and_then(proxy_to);
        let reach = reach.into_iter().map(|(host, tls)| Goal { proxy: proxy_to(&host), host, tls }).collect();
        Self {
            token: token.filter(|t| !t.is_empty()),
            token_file: path("WATCHFOR_TOKEN_FILE").unwrap_or_else(|| TOKEN_FILE.into()),
            id,
            name: text("WATCHFOR_NAME").unwrap_or_default(),
            template: text("WATCHFOR_TEMPLATE"),
            tags,
            reach,
            host,
            proxy,
            every,
            stated: Stated { memory, cpus },
            authorities: path("SSL_CERT_FILE"),
            problems,
        }
    }

    /// Looks for the token: first in the file, which can change while the agent runs, then in the variable.
    /// `Ok(None)` means that there is none yet. The error is a sentence for people.
    pub fn credential(&self) -> Result<Option<Credential>, &'static str> {
        let in_file = read_token_file(&self.token_file).map(|secret| (secret, Source::File));
        let Some((secret, source)) = in_file.or_else(|| Some((self.token.clone()?, Source::Variable))) else {
            return Ok(None);
        };
        Ok(Some(Credential { kind: token::inspect(&secret)?, secret, source }))
    }
}

fn read_token_file(path: &Path) -> Option<Secret> {
    // Only an ordinary file: a pipe or device in its place gives nothing or everything.
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let raw = zeroize::Zeroizing::new(files::read(path, 2 * token::LONGEST as u64)?);
    Some(Secret::new(&raw)).filter(|s| !s.is_empty())
}

/// Reads `github.com,db.internal:5432`.
fn read_addresses(list: &str, problems: &mut Vec<String>) -> Vec<(Host, bool)> {
    let mut hosts: Vec<(Host, bool)> = Vec::new();
    for part in list.split(|c: char| c == ',' || c.is_whitespace()).filter(|p| !p.is_empty()) {
        let Some(address) = Host::from_address(part) else {
            // Not said which one: somebody may have put a password into it.
            problems.push("WATCHFOR_REACH looks like github.com,db.internal:5432. A part that is not a host is ignored.".into());
            continue;
        };
        if hosts.iter().any(|(host, _)| *host == address.0) {
            continue;
        }
        if hosts.len() == reach::MOST {
            problems.push(format!("WATCHFOR_REACH has more than {} addresses. The rest is ignored.", reach::MOST));
            break;
        }
        hosts.push(address);
    }
    hosts
}

/// Reads `team=agents,env=prod`.
fn read_tags(list: &str, problems: &mut Vec<String>) -> Vec<(String, String)> {
    let mut tags: Vec<(String, String)> = Vec::new();
    for part in list.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (name, value) = part.split_once('=').unwrap_or((part, ""));
        let (name, value) = (text::clean(name.as_bytes()), text::clean(value.as_bytes()));
        if name.is_empty() || value.is_empty() {
            problems.push("WATCHFOR_TAGS looks like team=agents,env=prod. A part without a name or value is ignored.".into());
        } else if let Some(known) = tags.iter_mut().find(|(n, _)| *n == name) {
            known.1 = value;
        } else if tags.len() < MOST_TAGS {
            tags.push((name, value));
        } else {
            problems.push(format!("WATCHFOR_TAGS has more than {MOST_TAGS} tags. The rest is ignored."));
            break;
        }
    }
    problems.dedup();
    tags
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(variables: &[(&str, &str)]) -> Settings {
        Settings::read(None, |name| variables.iter().find(|(n, _)| *n == name).map(|(_, v)| (*v).to_owned()))
    }

    #[test]
    fn without_settings() {
        let s = settings(&[]);
        assert_eq!((s.token_file.to_str().unwrap(), s.host.unwrap().name.as_str()), ("/run/watchfor/token", "ingest.watchfor.io"));
        assert_eq!((s.id, s.every, s.stated, s.problems.len(), s.proxy.is_none()), (None, None, Stated::default(), 0, true));
    }

    #[test]
    fn with_settings() {
        let s = settings(&[
            ("WATCHFOR_ID", "run-1"),
            ("WATCHFOR_NAME", "My \u{1b}[31mbox"),
            ("WATCHFOR_TAGS", "team=agents, env=prod,env=stage"),
            ("WATCHFOR_EVERY", "30"),
            ("WATCHFOR_CPUS", "0.125"),
            ("WATCHFOR_MEMORY_MB", "512"),
            ("WATCHFOR_URL", "https://localhost:8443"),
            ("HTTPS_PROXY", "http://proxy:3128"),
        ]);
        assert_eq!(s.problems, Vec::<String>::new());
        assert_eq!((s.id.as_deref(), s.name.as_str(), s.every), (Some("run-1"), "My _[31mbox", Some(30)));
        assert_eq!(s.tags, [("team".into(), "agents".into()), ("env".into(), "stage".into())]);
        assert_eq!(s.stated, Stated { memory: Some(512 << 20), cpus: Some(0.125) });
        assert!(s.proxy.is_some());
    }

    #[test]
    fn wrong_settings_are_named_and_left_out() {
        let many = (0..20).map(|i| format!("t{i}=1")).collect::<Vec<_>>().join(",");
        let s = settings(&[
            ("WATCHFOR_ID", "a b"),
            ("WATCHFOR_CPUS", "NaN"),
            ("WATCHFOR_MEMORY_MB", "-5"),
            ("WATCHFOR_EVERY", "often"),
            ("WATCHFOR_TAGS", &many),
            ("WATCHFOR_URL", "http://plain"),
            ("WATCHFOR_TOKEN_FILE", "relative/token"),
        ]);
        assert_eq!((s.id, s.stated, s.every, s.tags.len()), (None, Stated::default(), None, 16));
        assert!(s.host.unwrap_err().contains("https://"));
        assert_eq!(s.token_file.to_str().unwrap(), "/run/watchfor/token");
        assert_eq!(s.problems.len(), 5, "{:?}", s.problems);
        assert_eq!(settings(&[("WATCHFOR_TAGS", "=x,y,z=")]).problems.len(), 1);
        let slow = settings(&[("WATCHFOR_EVERY", "3600")]);
        assert_eq!((slow.every, slow.problems.len()), (Some(300), 1));
    }

    #[test]
    fn addresses() {
        let labels = |s: &Settings| s.reach.iter().map(|g| g.host.label()).collect::<Vec<_>>();
        let s = settings(&[
            ("WATCHFOR_REACH", "github.com, https://api.openai.com/v1\ndb.internal:5432,GitHub.com,,me:secret@host"),
            ("HTTPS_PROXY", "http://proxy:3128"),
            ("NO_PROXY", ".internal"),
        ]);
        assert_eq!(labels(&s), ["github.com", "api.openai.com", "db.internal:5432"]);
        assert_eq!(s.reach.iter().map(|g| g.proxy.is_some()).collect::<Vec<_>>(), [true, true, false]);
        assert_eq!(s.problems.len(), 1);
        assert!(!s.problems[0].contains("secret"));
        let many = (0..15).map(|i| format!("h{i}.example")).collect::<Vec<_>>().join(",");
        let s = settings(&[("WATCHFOR_REACH", &many)]);
        assert_eq!((s.reach.len(), s.problems.len()), (10, 1), "{:?}", s.problems);
    }

    #[test]
    fn the_token_file_wins_and_may_be_anything() {
        let folder = std::env::temp_dir().join(format!("sandhopper-token-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("token");
        let key = |c: &str| format!("wfsk_abcdefghijkl_{}A", c.repeat(42)); // the last character holds only four bits
        let mut s = settings(&[("WATCHFOR_TOKEN_FILE", file.to_str().unwrap())]);
        assert_eq!(s.credential(), Ok(None));
        s.token = Some(Secret::new(key("A").as_bytes()));
        assert_eq!(s.credential().unwrap().unwrap().source, Source::Variable);
        std::fs::write(&file, " \n").unwrap(); // about to be written
        assert_eq!(s.credential().unwrap().unwrap().source, Source::Variable);
        std::fs::write(&file, key("B") + "\n").unwrap();
        let found = s.credential().unwrap().unwrap();
        assert_eq!((found.source, found.secret.expose(), found.kind), (Source::File, key("B").as_str(), Kind::Key));
        for wrong in [&b"\xff\xfe"[..], &vec![b'x'; 100_000], b"hello"] {
            std::fs::write(&file, wrong).unwrap();
            assert!(s.credential().is_err());
        }
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert_eq!(s.credential().unwrap().unwrap().source, Source::Variable);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
