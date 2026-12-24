//! The agent against servers and networks of every kind. Each test has a server and an agent of its own.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing, missing_docs)]

mod common;
use common::{Act, Agent, FINE, Server, token, write_whole};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const fn s(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn say(status: u16, headers: &'static str) -> Act {
    Act::Say(status, headers, "")
}

#[test]
fn a_usual_life() {
    let server = Server::new(|_, _| FINE);
    let agent = Agent::start(&server.url(), &[("WATCHFOR_TOKEN", &token("box-1")), ("WATCHFOR_TAGS", "team=agents")]);
    let all = server.wait_for(3, s(12));
    let took = agent.stop();
    assert!(took < s(1), "{took:?}");
    let last = server.wait_for(4, s(1));
    // Something else on this machine may be killed for memory while the test runs. That is news, too.
    let elsewhere = |r: &common::Seen| r.text("why") == "event" && r.body.contains("oom_kill");
    let whys: Vec<String> = last.iter().map(|r| if elsewhere(r) { "tick".into() } else { r.text("why") }).collect();
    assert_eq!(whys, ["start", "tick", "tick", "end"]);
    for (i, r) in last.iter().enumerate() {
        assert_eq!((r.number("seq"), r.text("id"), r.connection), (i as i64 + 1, "box-1".into(), 0), "one connection for all");
        assert_eq!(r.text("boot"), last[0].text("boot"));
        assert_eq!(r.token(), token_of(&last[0]));
        assert!(r.head.starts_with("POST /v1/sandbox HTTP/1.1\r\n") && r.head.contains("Content-Type: application/json\r\n"));
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        assert!((now - r.number("now")).abs() < 20_000);
    }
    assert!(all[0].body.contains(r#""tags":{"team":"agents"}"#) && !all[1].body.contains("\"info\""));
    let gap = all[1].at - all[0].at;
    assert!((s(4)..s(6)).contains(&gap) || elsewhere(&all[1]), "the second report after 5 s, not {gap:?}");
}

fn token_of(r: &common::Seen) -> String {
    r.token()
}

/// The first answer is bad in some way. The agent has to come back within `patience` with what it had to say.
fn recovers(name: &str, bad: Act, patience: Duration) {
    let server = Server::new(move |n, _| if n == 0 { bad.clone() } else { FINE });
    let agent = Agent::start(&server.url(), &[("WATCHFOR_TOKEN", &token("box"))]);
    let all = server.wait_for(3, patience + s(8));
    assert_eq!((all[1].text("why"), all[1].number("seq"), all[1].text("boot")), ("start".into(), 1, all[0].text("boot")), "{name}: the same request again");
    assert_eq!(all[1].times(), all[0].times(), "{name}");
    assert!(all[1].at - all[0].at < patience, "{name}: {:?}", all[1].at - all[0].at);
    assert_eq!(all[2].number("seq"), 2, "{name}");
    assert!(all[2].times().len() >= 3, "{name}: it went on measuring, {:?}", all[2].times());
    agent.stop();
}

#[test]
fn server_errors() {
    recovers("500", say(500, ""), s(3));
}

#[test]
fn strange_status() {
    recovers("404", say(404, ""), s(3));
}

#[test]
fn asked_to_wait() {
    let server = Server::new(|n, _| match n {
        0 => say(429, "Retry-After: 3\r\n"),
        1 => say(503, "Retry-After: 2\r\n"),
        _ => FINE,
    });
    let agent = Agent::start(&server.url(), &[("WATCHFOR_TOKEN", &token("box"))]);
    let all = server.wait_for(3, s(10));
    let gaps = [all[1].at - all[0].at, all[2].at - all[1].at];
    let early = Duration::from_millis(100);
    assert!((s(3)..s(4)).contains(&(gaps[0] + early)) && (s(2)..s(3)).contains(&(gaps[1] + early)), "{gaps:?}");
    agent.stop();
}

#[test]
fn no_room_in_the_plan() {
    let server = Server::new(|n, _| if n == 0 { say(403, "X-WatchFor-Reason: limit_reached\r\nRetry-After: 5\r\n") } else { FINE });
    let agent = Agent::start(&server.url(), &[("WATCHFOR_TOKEN", &token("box"))]);
    let all = server.wait_for(2, s(10));
    let gap = all[1].at - all[0].at;
    assert!((Duration::from_millis(4900)..s(6)).contains(&gap), "{gap:?}"); // it may be a tenth of a second early
    assert_eq!((all[1].number("seq"), all[1].number("every")), (1, 15), "the same request again");
    assert_eq!(server.wait_for(3, s(10))[2].number("every"), 5, "from now on as the server wishes");
    agent.stop();
}

#[test]
fn never_answers() {
    recovers("hang", Act::Hang, s(13));
}

#[test]
fn hangs_up_without_an_answer() {
    recovers("drop", Act::Drop, s(3));
}

#[test]
fn one_byte_a_second() {
    recovers("trickle", Act::Trickle(b"HTTP/1.1 202 Accepted\r\nContent-Length: 2\r\n\r\n{}".to_vec()), s(13));
}

#[test]
fn headers_without_end() {
    recovers("headers", Act::Endless(b"HTTP/1.1 202 Accepted\r\nX: ".to_vec()), s(3));
}

#[test]
fn not_http() {
    recovers("noise", Act::Raw(b"220 mail.example ESMTP\r\n\r\n".to_vec()), s(3));
}

#[test]
fn half_an_answer() {
    recovers("half", Act::RawClose(b"HTTP/1.1 202 Acc".to_vec()), s(3));
}

/// The status has arrived, so the report counts, whatever the body does. But that connection is not used again.
#[test]
fn a_body_without_end() {
    let server = Server::new(|n, _| if n == 0 { Act::Endless(b"HTTP/1.1 202 Accepted\r\nConnection: keep-alive\r\n\r\n".to_vec()) } else { FINE });
    let agent = Agent::start(&server.url(), &[("WATCHFOR_TOKEN", &token("box"))]);
    let all = server.wait_for(2, s(9));
    assert_eq!((all[1].number("seq"), all[1].connection), (2, 1));
    agent.stop();
}

#[test]
fn a_body_that_stops_half_way() {
    let server = Server::new(|n, _| if n == 0 { Act::RawClose(b"HTTP/1.1 202 Accepted\r\nContent-Length: 500\r\n\r\n{\"every\":300".to_vec()) } else { FINE });
    let agent = Agent::start(&server.url(), &[("WATCHFOR_TOKEN", &token("box"))]);
    assert_eq!(server.wait_for(2, s(8))[1].number("seq"), 2);
    agent.stop();
}

#[test]
fn a_connection_that_closes_after_every_answer() {
    let server = Server::new(|_, _| Act::RawClose(b"HTTP/1.1 202 Accepted\r\nContent-Length: 11\r\n\r\n{\"every\":5}".to_vec()));
    let agent = Agent::start(&server.url(), &[("WATCHFOR_TOKEN", &token("box"))]);
    let all = server.wait_for(3, s(13));
    let seen: Vec<(i64, usize)> = all.iter().map(|r| (r.number("seq"), r.connection)).collect();
    assert_eq!(seen, [(1, 0), (2, 1), (3, 2)], "each once, each on a new connection");
    agent.stop();
}

#[test]
fn rejected_reports_are_not_repeated() {
    let server = Server::new(|n, _| if n == 0 { say(400, "") } else { FINE });
    let agent = Agent::start(&server.url(), &[("WATCHFOR_TOKEN", &token("box"))]);
    std::thread::sleep(s(4));
    assert_eq!(server.all().len(), 1);
    agent.stop();
    let all = server.wait_for(2, s(1));
    assert_eq!((all[1].number("seq"), all[1].text("why")), (2, "end".into()));
    assert!(!all[1].times().contains(&all[0].times()[0]) || all[1].times().len() > 1);
}

/// Before TLS even begins.
fn unreachable(name: &str, server: &Server, more: &[(&str, &str)]) {
    let token = token("box");
    let mut settings = vec![("WATCHFOR_TOKEN", token.as_str())];
    settings.extend_from_slice(more);
    let agent = Agent::start(&server.url(), &settings);
    std::thread::sleep(s(3));
    assert!(server.connections.load(Ordering::SeqCst) >= 1, "{name}");
    let took = agent.stop();
    assert!(took < Duration::from_millis(2300), "{name}: stopping took {took:?}");
}

#[test]
fn a_network_that_swallows_everything() {
    unreachable(
        "silent",
        &Server::plain(|socket| {
            std::thread::sleep(s(30));
            drop(socket);
        }),
        &[],
    );
}

#[test]
fn a_network_that_cuts_at_once() {
    unreachable("cut", &Server::plain(drop), &[]);
}

#[test]
fn a_network_that_cuts_during_the_handshake() {
    unreachable(
        "reset",
        &Server::plain(|mut socket| {
            let _ = socket.read(&mut [0; 100]);
        }),
        &[],
    );
}

#[test]
fn a_server_that_talks_first() {
    let endless = |mut socket: TcpStream| while socket.write_all(&[b'x'; 4096]).is_ok() {};
    unreachable("noise", &Server::plain(endless), &[]);
}

#[test]
fn stopping_while_the_server_hangs() {
    let server = Server::new(|_, _| Act::Hang);
    let agent = Agent::start(&server.url(), &[("WATCHFOR_TOKEN", &token("box"))]);
    server.wait_for(1, s(3));
    let took = agent.stop();
    assert!((s(1)..Duration::from_millis(2300)).contains(&took), "{took:?}");
}

#[test]
fn a_clock_three_days_behind_or_ahead() {
    // The other way round: the certificate is three days ahead of the clock here.
    let early = Server::with("early", |_, _| FINE);
    let late = Server::with("late", |_, _| FINE);
    let agents = [Agent::start(&early.url(), &[("WATCHFOR_TOKEN", &token("box"))]), Agent::start(&late.url(), &[("WATCHFOR_TOKEN", &token("box"))])];
    early.wait_for(1, s(3));
    std::thread::sleep(s(1));
    assert!(late.all().is_empty(), "an expired certificate stays refused");
    assert!(agents[1].said().iter().any(|l| l.contains("expired")), "{:?}", agents[1].said());
    agents.into_iter().for_each(|a| {
        a.stop();
    });
}

#[test]
fn a_certificate_for_another_host() {
    let server = Server::with("wrong", |_, _| FINE);
    let agent = Agent::start(&server.url(), &[("WATCHFOR_TOKEN", &token("box"))]);
    std::thread::sleep(s(2));
    assert!(server.all().is_empty());
    assert!(agent.said().iter().any(|l| l.contains("not for localhost")), "{:?}", agent.said());
    agent.stop();
}

#[test]
fn a_refused_token_is_read_again() {
    let folder = std::env::temp_dir().join(format!("sandhopper-refused-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("token");
    let (old, other) = (token("box"), common::KEY.to_owned());
    write_whole(&file, &old);
    let allowed = Arc::new(AtomicBool::new(false));
    let open = allowed.clone();
    let server = Server::new(move |_, _| if open.load(Ordering::SeqCst) { FINE } else { say(401, "X-WatchFor-Reason: token_expired\r\n") });
    let agent = Agent::start(&server.url(), &[("WATCHFOR_TOKEN_FILE", file.to_str().unwrap())]);
    server.wait_for(1, s(3));
    std::thread::sleep(s(3));
    assert_eq!(server.all().len(), 1, "it does not knock again and again");
    allowed.store(true, Ordering::SeqCst);
    // The same token again changes nothing, another one is tried at once.
    write_whole(&file, &(old.clone() + "\n"));
    std::thread::sleep(s(2));
    assert_eq!(server.all().len(), 1);
    write_whole(&file, &other);
    let all = server.wait_for(2, s(3));
    assert_eq!((all[1].token(), all[1].number("seq")), (other, 1));
    assert!(agent.said().iter().any(|l| l.contains("expired")));
    agent.stop();
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn a_token_that_comes_late() {
    let folder = std::env::temp_dir().join(format!("sandhopper-late-{}", std::process::id()));
    let file = folder.join("deep/er/token");
    let server = Server::new(|_, _| FINE);
    let agent = Agent::start(&server.url(), &[("WATCHFOR_TOKEN_FILE", file.to_str().unwrap())]);
    std::thread::sleep(s(1));
    assert_eq!(server.connections.load(Ordering::SeqCst), 0, "not even a connection without a token");
    assert!(agent.said()[0].contains("Waiting for a token"), "{:?}", agent.said());
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "half").unwrap();
    std::thread::sleep(s(1));
    let written = std::time::Instant::now();
    write_whole(&file, &token("late-1"));
    let all = server.wait_for(1, s(4));
    assert!(all[0].at - written < Duration::from_millis(2500), "{:?}", all[0].at - written);
    assert_eq!((all[0].text("why"), all[0].text("id"), all[0].field("from")), ("start".into(), "late-1".into(), None));

    // A token for another sandbox: another story begins.
    write_whole(&file, &token("late-2"));
    let all = server.wait_until(s(4), |all| all.last().is_some_and(|r| r.text("id") == "late-2"));
    let last = all.last().unwrap();
    assert_eq!((last.text("why"), last.text("from"), last.number("seq")), ("restore".into(), "late-1".into(), 1));
    assert_ne!(last.text("boot"), all[0].text("boot"));
    agent.stop();
    std::fs::remove_dir_all(&folder).unwrap();
}

/// A proxy that answers `answer` to CONNECT and, if that is a yes, passes everything on.
fn proxy(answer: &'static str) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let all = asked.clone();
    std::thread::spawn(move || {
        for mut client in listener.incoming().flatten() {
            let all = all.clone();
            std::thread::spawn(move || {
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    let mut one = [0];
                    if client.read(&mut one).unwrap() == 0 {
                        return;
                    }
                    head.push(one[0]);
                }
                let head = String::from_utf8(head).unwrap();
                let target = head.split(' ').nth(1).unwrap().to_owned();
                all.lock().unwrap().push(head);
                client.write_all(answer.as_bytes()).unwrap();
                if !answer.contains(" 200 ") {
                    return;
                }
                let mut server = TcpStream::connect(target).unwrap();
                let (mut c, mut s) = (client.try_clone().unwrap(), server.try_clone().unwrap());
                std::thread::spawn(move || std::io::copy(&mut c, &mut s));
                let _ = std::io::copy(&mut server, &mut client);
            });
        }
    });
    (port, asked)
}

#[test]
fn through_a_proxy() {
    let server = Server::new(|_, _| FINE);
    let (port, asked) = proxy("HTTP/1.1 200 Connection established\r\n\r\n");
    let agent = Agent::start(&server.url(), &[("WATCHFOR_TOKEN", &token("box")), ("HTTPS_PROXY", &format!("http://me:secret@127.0.0.1:{port}"))]);
    server.wait_for(1, s(3));
    let asked = asked.lock().unwrap().clone();
    assert!(asked[0].starts_with(&format!("CONNECT localhost:{} HTTP/1.1\r\n", server.port)), "{asked:?}");
    assert!(asked[0].contains("Proxy-Authorization: Basic bWU6c2VjcmV0\r\n") && !asked[0].contains("Bearer"));
    agent.stop();
}

#[test]
fn a_proxy_that_says_no() {
    let server = Server::new(|_, _| FINE);
    let (port, _) = proxy("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
    let agent = Agent::start(&server.url(), &[("WATCHFOR_TOKEN", &token("box")), ("HTTPS_PROXY", &format!("http://127.0.0.1:{port}"))]);
    std::thread::sleep(s(1));
    assert!(server.all().is_empty() && agent.said().iter().any(|l| l.contains("proxy")), "{:?}", agent.said());
    agent.stop();
    let agent =
        Agent::start(&server.url(), &[("WATCHFOR_TOKEN", &token("box")), ("HTTPS_PROXY", &format!("http://127.0.0.1:{port}")), ("NO_PROXY", "localhost")]);
    server.wait_for(1, s(3));
    agent.stop();
}

/// Memory of this machine in use, in MB.
fn memory_in_use() -> u64 {
    let file = std::fs::read_to_string("/proc/meminfo").unwrap();
    let kb = |key: &str| file.lines().find_map(|l| l.strip_prefix(key)).unwrap().trim().trim_end_matches(" kB").parse::<u64>().unwrap();
    (kb("MemTotal:") - kb("MemAvailable:")) / 1024
}

#[test]
fn high_memory_is_told_once_and_only_with_a_limit() {
    let high = |r: &common::Seen| r.body.contains(r#""k":"mem_high""#);
    let used = memory_in_use();
    for (stated, times) in [(used * 100 / 95, 1), (used * 2, 0)] {
        let server = Server::new(|_, _| FINE);
        let agent = Agent::start(&server.url(), &[("WATCHFOR_TOKEN", &token("box")), ("WATCHFOR_MEMORY_MB", &stated.to_string())]);
        let all = server.wait_for(3, s(12));
        agent.stop();
        assert_eq!(all.iter().filter(|r| high(r)).count(), times, "{all:#?}");
        assert!(times == 0 || high(&all[0]), "the first report tells it");
    }
}
