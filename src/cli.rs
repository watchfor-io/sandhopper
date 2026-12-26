//! The commands.

use crate::agent::{self, Ears};
use crate::check::{self, Errand, Visit};
use crate::keeper;
use crate::lock::Lock;
use crate::net::{Client, Timing};
use crate::run::{self, Beside};
use crate::settings::Settings;
use crate::speed;
use crate::sys::{self, Clock, Fork, Signals};
use crate::text;
use crate::token::{self, Claims, Secret};
use crate::ui::{Page, say};
use std::ffi::OsString;
use std::fs::File;
use std::io::{IsTerminal, Read};
use std::os::fd::{AsFd, AsRawFd};
use std::path::Path;
use std::time::Duration;

const HELP: &str = "\
sandhopper reports how this sandbox is doing to WatchFor.

  sandhopper                       report until stopped
  sandhopper start                 the same in the background
  sandhopper run -- command …      run a command, watch beside it, report how it ended
  sandhopper check                 does it work, and if not, why
  sandhopper test                  how fast this sandbox is, about 5 seconds
  sandhopper token [options]       make a token from a key, without network
      --sandbox ID                 only for this sandbox
      --ttl 2h                     valid so long: 30m, 2h, 7d (24h if not given, 31d at most)
      --template NAME              name of the template
  sandhopper version

Settings, all from the environment:

  WATCHFOR_TOKEN                   token (or key) to report with
  WATCHFOR_TOKEN_FILE              file with it, /run/watchfor/token if not given; may appear or change later
  WATCHFOR_ID                      id of this sandbox, if the provider's own does not fit
  WATCHFOR_NAME, WATCHFOR_TEMPLATE names to show
  WATCHFOR_TAGS                    team=agents,env=prod
  WATCHFOR_REACH                   github.com,db.internal:5432: can the sandbox reach these? 10 at most
  WATCHFOR_EVERY                   seconds between reports, if WatchFor's choice is too often
  WATCHFOR_MEMORY_MB, WATCHFOR_CPUS  the real size, where the provider hides it
  WATCHFOR_URL                     another server, https only
  WATCHFOR_KEY                     the key, only for sandhopper token
  HTTPS_PROXY, NO_PROXY, SSL_CERT_FILE, NO_COLOR work as usual.
";

/// Does what the arguments say and gives back the exit code.
pub fn main(arguments: &[OsString]) -> i32 {
    sys::keep_memory_private();
    let words: Vec<&str> = arguments.iter().skip(1).map(|a| a.to_str().unwrap_or("\u{fffd}")).collect();
    let alone = words.len() <= 1;
    match words.first().copied() {
        None => report(),
        Some("start") if alone => start(),
        Some("run") => {
            let command = arguments.get(2..).unwrap_or_default();
            let command = if words.get(1) == Some(&"--") { command.get(1..).unwrap_or_default() } else { command };
            if command.is_empty() {
                say("say what to run: sandhopper run -- command arguments");
                return 2;
            }
            run_command(command)
        }
        Some("check") if alone => i32::from(!check::check(Settings::from_environment(), is_running(), &Page::new())),
        Some("test") if alone => i32::from(!speed::test(Settings::from_environment(), is_running(), &Page::new())),
        Some("token") => make_token(words.get(1..).unwrap_or_default()),
        Some("version" | "--version" | "-V") => {
            Page::new().line(&format!("sandhopper {}", env!("CARGO_PKG_VERSION")));
            0
        }
        Some("help" | "--help" | "-h") => {
            Page::new().line(HELP.trim_end());
            0
        }
        Some(other) => {
            say(&format!("there is no command \"{}\". See: sandhopper help", text::clean(words.get(1).filter(|_| !alone).unwrap_or(&other).as_bytes())));
            2
        }
    }
}

const ALREADY: &str = "An agent is already running in this sandbox.";

fn is_running() -> bool {
    Lock::take().is_none()
}

/// The part that all long-running agents have in common.
fn settle_in() {
    sys::step_back();
    // As the first process of a container it inherits orphans. Nobody asks about them.
    sys::ignore_children();
    let _ = std::env::set_current_dir("/"); // keeps no folder busy
}

/// Holds signals back and gives a descriptor for those that mean "stop".
fn stop_signals() -> Option<File> {
    let stop = Signals::of(&[libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGQUIT]);
    let _ = stop.hold();
    // Writing to a closed connection or output is an error to handle, not a reason to die.
    let _ = Signals::of(&[libc::SIGPIPE]).hold();
    stop.descriptor().ok()
}

/// `sandhopper`
fn report() -> i32 {
    let settings = Settings::from_environment();
    let Some(_lock) = Lock::take() else {
        say(ALREADY);
        return 0;
    };
    settings.problems.iter().for_each(|p| say(p));
    keeper::keep(|memo| {
        let signals = stop_signals();
        settle_in();
        finish(agent::report(settings.clone(), Path::new("/"), Ears { signals, ending: None, memo }, &mut say))
    })
}

fn finish(result: Result<(), String>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(why) => {
            say(&why);
            1
        }
    }
}

/// `sandhopper start`
fn start() -> i32 {
    let settings = Settings::from_environment();
    let page = Page::new();
    let Some(lock) = Lock::take() else {
        page.line(ALREADY);
        return 0;
    };
    settings.problems.iter().for_each(|p| say(p));
    // What can never work is said now, while somebody is looking.
    let waiting = match settings.host.clone().and_then(|_| settings.credential()) {
        Ok(credential) => credential.is_none(),
        Err(why) => {
            say(why);
            return 1;
        }
    };
    match sys::fork() {
        Ok(Fork::Parent(pid)) => {
            page.line(&format!("Reporting in the background (process {pid})."));
            if waiting {
                page.line(&format!("It waits for a token in {}.", text::clean(settings.token_file.to_string_lossy().as_bytes())));
            } else {
                page.line("To see whether reports arrive: sandhopper check");
            }
            0
        }
        Ok(Fork::Child) => {
            sys::new_session();
            sys::detach_stdio();
            sys::close_all_but(lock.file().map(AsRawFd::as_raw_fd));
            keeper::keep(|memo| {
                let signals = stop_signals();
                settle_in();
                finish(agent::report(settings.clone(), Path::new("/"), Ears { signals, ending: None, memo }, &mut |_| ()))
            })
        }
        Err(e) => {
            say(&format!("cannot start another process: {e}"));
            1
        }
    }
}

/// `sandhopper run -- command`
fn run_command(command: &[OsString]) -> i32 {
    let settings = Settings::from_environment();
    settings.problems.iter().for_each(|p| say(p));
    if let Err(why) = &settings.host {
        say(why); // and the command runs all the same
    }
    run::run(command, |ending, memo| {
        let settings = settings.clone();
        settle_in();
        if let Some(_lock) = Lock::take() {
            let _ = agent::report(settings, Path::new("/"), Ears { signals: None, ending: Some(ending), memo }, &mut |_| ());
        } else {
            tell_ending(settings, ending);
        }
    })
}

/// Another agent reports already. This one only adds how the command ended.
fn tell_ending(settings: Settings, ending: Beside) {
    let _ = sys::wait(&[(Some(ending.pipe.as_fd()), sys::For::Reading)], None);
    let run = ending.ending();
    let (Ok(Some(credential)), Ok(host)) = (settings.credential(), settings.host.clone()) else { return };
    let Ok(mut client) = Client::new(host, settings.proxy.clone(), settings.authorities.clone()) else { return };
    let mut visit = Visit::new(settings);
    let errand = Errand { samples: vec![], events: vec![], run: Some(run), beside: true, limit: agent::GOODBYE };
    let _ = visit.report(&mut client, &credential, errand, &mut Timing::default());
}

/// `sandhopper token`
fn make_token(options: &[&str]) -> i32 {
    match token_from(options) {
        Ok(token) => {
            Page::new().line(token.expose());
            0
        }
        Err(why) => {
            say(&why);
            1
        }
    }
}

fn token_from(options: &[&str]) -> Result<Secret, String> {
    let mut claims = Claims::default();
    let mut life = 86400;
    let mut rest = options.iter();
    while let Some(option) = rest.next() {
        let (name, value) = match option.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (*option, None),
        };
        if !matches!(name, "--sandbox" | "--ttl" | "--template") {
            return Err("the options of sandhopper token are --sandbox ID, --ttl 2h and --template NAME. The key comes in WATCHFOR_KEY or on standard input, never as an argument, where everybody can see it.".into());
        }
        let value = value.or_else(|| rest.next().copied()).ok_or_else(|| format!("{name} needs a value"))?;
        match name {
            "--sandbox" => claims.sandbox = Some(value.to_owned()),
            "--template" => claims.template = Some(value.to_owned()),
            _ => life = token::read_life(value).ok_or("--ttl looks like 30m, 2h or 7d, and 31d at most")?,
        }
    }
    let key = match sys::take_variable("WATCHFOR_KEY") {
        Some(key) => Secret::new(&key),
        None => key_from_input()?,
    };
    claims.expires = sys::clock(Clock::Wall).saturating_add(Duration::from_secs(life)).as_secs();
    token::make(&key, &claims).map_err(str::to_owned)
}

fn key_from_input() -> Result<Secret, String> {
    let input = std::io::stdin();
    if input.is_terminal() {
        return Err("put the key into WATCHFOR_KEY, or send it to standard input: sandhopper token < key-file".into());
    }
    let mut raw = zeroize::Zeroizing::new(Vec::with_capacity(2 * token::LONGEST));
    input.lock().take(token::LONGEST as u64).read_to_end(&mut raw).map_err(|e| format!("cannot read the key: {e}"))?;
    Ok(Secret::new(&raw))
}
