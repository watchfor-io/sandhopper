//! Nothing may pile up in an agent that runs for months: memory of the thread that does the work, counted to the
//! byte, and open files, over thousands of reports, connections, failures and samples.
#![allow(unsafe_code, clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing, missing_docs)]

mod common;

use common::{Act, Certificates, FINE, KEY, Server};
use sandhopper::collect::Collector;
use sandhopper::identity::Identity;
use sandhopper::net::{Answer, Client, Parcel, Timing, Trouble};
use sandhopper::report::Reporter;
use sandhopper::settings::Settings;
use sandhopper::token::Secret;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

struct Counting;

thread_local! {
    /// Bytes that this thread has asked for and not given back.
    static HELD: Cell<isize> = const { Cell::new(0) };
}

fn count(bytes: isize) {
    let _ = HELD.try_with(|held| held.set(held.get() + bytes));
}

// SAFETY: everything is passed on to the system's allocator; the counter never allocates.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size() as isize);
        // SAFETY: the caller's promise is the same.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        count(-(layout.size() as isize));
        // SAFETY: the caller's promise is the same.
        unsafe { System.dealloc(block, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// These tests count the open files of the whole process, so they take turns.
static TURN: Mutex<()> = Mutex::new(());

fn open_files() -> usize {
    std::fs::read_dir("/proc/self/fd").unwrap().count()
}

/// Does it some times to warm up and then `rounds` times, or ROUNDS times as often. Afterwards this thread may hold at most `most` bytes more.
fn holds_no_more(rounds: usize, most: isize, mut once: impl FnMut(usize)) {
    let rounds = rounds * std::env::var("ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(1);
    (0..50).for_each(&mut once);
    let before = HELD.get();
    (50..50 + rounds).for_each(&mut once);
    let more = HELD.get() - before;
    assert!(more <= most, "{more} bytes more after {rounds} rounds");
}

fn client(url: &str) -> Client {
    let settings = Settings::read(None, |name| match name {
        "WATCHFOR_URL" => Some(url.into()),
        "SSL_CERT_FILE" => Some(Certificates::get().authority().to_string_lossy().into_owned()),
        _ => None,
    });
    Client::new(settings.host.unwrap(), settings.proxy, settings.authorities).unwrap()
}

fn send(client: &mut Client) -> Result<Answer, Trouble> {
    let body = br#"{"v":1,"now":0000000000000,"samples":[]}"#.to_vec();
    let mut parcel = Parcel { token: Secret::new(KEY.as_bytes()), body, time_at: 13, limit: Duration::from_secs(5) };
    client.send(&mut parcel, &mut Timing::default())
}

#[test]
fn reports_over_one_connection() {
    let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let server = Server::new(|_, _| FINE);
    let mut client = client(&server.url());
    holds_no_more(10_000, 0, |_| assert_eq!(send(&mut client).unwrap().status, 202));
    assert_eq!(server.connections.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn a_new_connection_for_every_report() {
    let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let server = Server::new(|_, _| Act::Say(202, "Connection: close\r\n", ""));
    let mut client = client(&server.url());
    let mut files = 0;
    holds_no_more(2_000, 0, |n| {
        assert_eq!(send(&mut client).unwrap().status, 202);
        if n == 49 {
            files = open_files();
        }
    });
    // The server is in this process, too, and lets go of its end a moment later.
    std::thread::sleep(Duration::from_millis(200));
    assert!(open_files() <= files + 2, "{files} open files before, {} after", open_files());
}

#[test]
fn a_server_that_always_fails() {
    let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let acts = [Act::Drop, Act::Raw(b"nonsense\r\n\r\n".to_vec()), Act::RawClose(b"HTTP/1.1 202 Acc".to_vec()), Act::Say(500, "", "{}")];
    let server = Server::new(move |n, _| acts[n % 4].clone());
    let mut client = client(&server.url());
    holds_no_more(500, 0, |_| {
        // Up to a failure, so that no connection is open when it counts. Four in a row, one of each kind, are not all fine.
        (0..4).for_each(|_| drop(send(&mut client)));
        while send(&mut client).is_ok() {}
    });
}

#[test]
fn samples_of_this_machine() {
    let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let settings = Settings::read(None, |_| None);
    let mut collector = Collector::new(Path::new("/"), settings.stated);
    let files = open_files();
    // Processes come and go here, so what is kept about them differs a little.
    holds_no_more(200, 100_000, |n| {
        collector.sample(Duration::from_secs(n as u64), 1_800_000_000 + n as i64, &Timing::default());
    });
    // The test before may let go of its server only now, and another one reads files beside: a leak would be 200 of them.
    assert!(open_files() <= files + 2, "{files} open files before, {} after", open_files());
}

#[test]
fn months_without_a_server() {
    let settings = Settings::read(None, |_| None);
    let mut collector = Collector::new(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/e2b"), settings.stated);
    let mut reporter = Reporter::new(Identity::new(None, &settings, &sandhopper::provider::Provider::default()), None, None);
    let mut largest = 0;
    let mut now = Duration::ZERO;
    let mut round = |_| {
        now += Duration::from_secs(15);
        let taken = collector.sample(now, 1_800_000_000 + now.as_secs() as i64, &Timing::default());
        reporter.add_sample(taken.sample);
        reporter.add_event(sandhopper::sample::Event::new(1_800_000_000, "clock"));
        if now >= reporter.due() {
            largest = largest.max(reporter.request(now).body.len());
            reporter.answered(Ok(Answer { status: 500, ..Answer::default() }), now, 1.0);
        }
    };
    (0..500).for_each(&mut round); // until the buffer is full
    holds_no_more(20_000, 20_000, round);
    assert!(largest <= 64 * 1024, "{largest}");
}
