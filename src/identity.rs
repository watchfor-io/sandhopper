//! Who this sandbox is: its id, and what becomes of the id after a restore.
//!
//! A paused sandbox that wakes up is the same sandbox. A copy of a running
//! sandbox is another one, although its memory, and so this very agent, is the
//! same. The provider's own id tells the two apart where there is one.

use crate::provider::Provider;
use crate::settings::{Credential, Settings};
use crate::sys::{self, Clock};
use ring::digest;
use ring::rand::{SecureRandom, SystemRandom};
use std::fmt::Write as _;

/// The id and boot under which the agent reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// The full id, possibly with the part that marks a copy.
    pub id: String,
    /// The id as given by token, setting or provider.
    base: String,
    /// New for every start of the agent and every restore.
    pub boot: String,
    /// The id before a restore.
    pub from: String,
    /// The provider's id at that time.
    reference: String,
}

/// 16 random hex characters. Time and provider id are mixed in: two copies of one machine
/// may wake up with the same random numbers in their kernels.
fn new_boot(reference: &str) -> String {
    let mut random = [0_u8; 32];
    let _ = SystemRandom::new().fill(&mut random); // before the kernel has any, time and id have to do
    let mut mix = digest::Context::new(&digest::SHA256);
    mix.update(&random);
    mix.update(&sys::clock(Clock::Wall).as_nanos().to_le_bytes());
    mix.update(&sys::clock(Clock::Steady).as_nanos().to_le_bytes());
    mix.update(reference.as_bytes());
    mix.finish().as_ref().iter().take(8).fold(String::with_capacity(16), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

/// The id that somebody gave to this sandbox, in the order of the protocol page.
pub fn given<'a>(credential: Option<&'a Credential>, settings: &'a Settings, provider: &'a Provider) -> Option<&'a str> {
    credential.and_then(Credential::sandbox).or(settings.id.as_deref()).or(Some(provider.id.as_str()).filter(|id| !id.is_empty()))
}

impl Identity {
    /// The identity at the start of the agent.
    pub fn new(credential: Option<&Credential>, settings: &Settings, provider: &Provider) -> Self {
        let boot = new_boot(&provider.id);
        let base = given(credential, settings, provider).map_or_else(|| new_boot(""), str::to_owned);
        Self { id: base.clone(), base, boot, from: String::new(), reference: provider.id.clone() }
    }

    /// The identity after a restore. `machine_changed` means that the machine itself says it is
    /// another one than before.
    #[must_use]
    pub fn after_restore(&self, credential: Option<&Credential>, settings: &Settings, provider: &Provider, machine_changed: bool) -> Self {
        let boot = new_boot(&provider.id);
        let base = given(credential, settings, provider).map_or_else(|| self.base.clone(), str::to_owned);
        let known_copy = provider.id != self.reference && !self.reference.is_empty();
        let possible_copy = machine_changed && provider.id.is_empty();
        let id = if base != self.base {
            base.clone()
        } else if known_copy || possible_copy {
            format!("{base}/{}", boot.get(..8).unwrap_or_default())
        } else {
            self.id.clone()
        };
        Self { id, base, boot, from: self.id.clone(), reference: provider.id.clone() }
    }

    /// Whether another token means another sandbox.
    pub fn differs(&self, credential: Option<&Credential>, settings: &Settings, provider: &Provider) -> bool {
        given(credential, settings, provider).is_some_and(|id| id != self.base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token::{Claims, Kind, Secret};

    fn token(sandbox: Option<&str>) -> Credential {
        let claims = Claims { expires: 1, sandbox: sandbox.map(str::to_owned), template: None };
        Credential { secret: Secret::new(b"x"), kind: Kind::Token(claims), source: crate::settings::Source::File }
    }

    fn provider(id: &str) -> Provider {
        Provider { id: id.into(), ..Provider::default() }
    }

    fn settings(id: Option<&str>) -> Settings {
        let mut s = Settings::from_environment();
        s.id = id.map(str::to_owned);
        s
    }

    #[test]
    fn the_order_of_ids() {
        let id = |t: Option<&str>, s, p| Identity::new(Some(&token(t)), &settings(s), &provider(p)).id;
        assert_eq!(id(Some("t"), Some("s"), "p"), "t");
        assert_eq!(id(None, Some("s"), "p"), "s");
        assert_eq!(id(None, None, "p"), "p");
        let random = id(None, None, "");
        assert!(random.len() == 16 && random.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(random, id(None, None, ""));
    }

    #[test]
    fn waking_up_and_copies() {
        let (free, bound, s) = (token(None), token(Some("run-1")), settings(None));
        let first = Identity::new(Some(&free), &s, &provider("a"));
        let same = first.after_restore(Some(&free), &s, &provider("a"), true);
        assert_eq!((same.id.as_str(), same.from.as_str()), ("a", "a"));
        assert_ne!(same.boot, first.boot);
        let copy = first.after_restore(Some(&free), &s, &provider("b"), true);
        assert_eq!((copy.id.as_str(), copy.from.as_str()), ("b", "a"));

        // The token names the sandbox: the copy is told apart by its boot.
        let first = Identity::new(Some(&bound), &s, &provider("a"));
        let copy = first.after_restore(Some(&bound), &s, &provider("b"), false);
        assert_eq!(copy.id, format!("run-1/{}", &copy.boot[..8]));
        let awake = copy.after_restore(Some(&bound), &s, &provider("b"), false);
        assert_eq!((&awake.id, &awake.from), (&copy.id, &copy.id));
        let second = copy.after_restore(Some(&bound), &s, &provider("c"), false);
        assert_eq!((second.id, second.from), (format!("run-1/{}", &second.boot[..8]), copy.id.clone()));
        // The copy has got a token of its own.
        assert_eq!(first.after_restore(Some(&token(Some("run-2"))), &s, &provider("b"), true).id, "run-2");

        // No id from the provider: only the machine knows.
        let first = Identity::new(Some(&bound), &s, &provider(""));
        assert_eq!(first.after_restore(Some(&bound), &s, &provider(""), false).id, "run-1");
        assert!(first.after_restore(Some(&bound), &s, &provider(""), true).id.starts_with("run-1/"));
        // Baked into a template, it learns the provider's id only now: no copy.
        assert_eq!(first.after_restore(Some(&bound), &s, &provider("x"), false).id, "run-1");
        // Without any id the random one stays.
        let first = Identity::new(None, &s, &provider(""));
        assert_eq!(first.after_restore(None, &s, &provider(""), false).id, first.id);
        assert!(first.differs(Some(&bound), &s, &provider("")) && !first.differs(Some(&free), &s, &provider("")));
    }
}
