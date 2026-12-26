//! `WATCHFOR_REACH`: addresses of every kind, and an agent that is not held up by any of them.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing, missing_docs)]

mod common;
use common::{Agent, FINE, Server, command, token};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

const fn s(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// The part of a report about the addresses.
fn reach(body: &str) -> Option<&str> {
    let (_, rest) = body.split_once(r#""reach":{"t":"#)?;
    let (_, list) = rest.split_once(r#""list":["#)?;
    Some(list.split("]}").next().unwrap())
}

fn entry<'a>(list: &'a str, address: &str) -> &'a str {
    let start = list.find(&format!(r#"{{"a":"{address}""#)).unwrap_or_else(|| panic!("no {address} in {list}"));
    list[start..].split_inclusive('}').next().unwrap()
}

#[test]
fn every_kind_of_address() {
    let server = Server::new(|_, _| FINE);
    let good = Server::new(|_, _| FINE);
    let wrong = Server::with("wrong", |_, _| FINE);
    let mute = Server::plain(|_socket| std::thread::sleep(s(60)));
    let cutting = Server::plain(drop);
    // "Your version of TLS is not mine": somebody is there.
    let old = Server::plain(|mut socket| {
        let _ = socket.read(&mut [0; 2048]);
        let _ = socket.write_all(&[21, 3, 3, 0, 2, 2, 70]);
        std::thread::sleep(s(1));
    });
    let closed = free_port();
    // The same address counts once, so the mute one is asked for encryption by its number.
    let list = format!(
        "https://localhost:{}/v1, localhost:{m}, localhost:{closed}, nowhere.invalid, https://localhost:{}, https://127.0.0.1:{m}, https://localhost:{}, https://localhost:{}",
        good.port,
        wrong.port,
        cutting.port,
        old.port,
        m = mute.port
    );
    let agent = Agent::start(&server.url(), &[("WATCHFOR_TOKEN", &token("box")), ("WATCHFOR_REACH", &list)]);
    let all = server.wait_until(s(15), |all| all.iter().any(|r| reach(&r.body).is_some()));
    assert!(reach(&all[0].body).is_none(), "the first report does not wait");
    assert!(all[1].at - all[0].at < s(7), "one that never answers takes 5 s, no more");
    let body = all.iter().find_map(|r| reach(&r.body)).unwrap().to_owned();
    let address = |port: u16| format!("localhost:{port}");
    for port in [good.port, mute.port, old.port] {
        assert!(entry(&body, &address(port)).contains(r#""ms":"#), "{body}");
    }
    for (name, at, why) in [
        (address(closed), "connect", "refused"),
        ("nowhere.invalid".into(), "lookup", "no_address"),
        (address(wrong.port), "tls", "certificate"),
        (format!("127.0.0.1:{}", mute.port), "tls", "silent"),
        (address(cutting.port), "tls", "cut"),
    ] {
        assert!(entry(&body, &name).starts_with(&format!(r#"{{"a":"{name}","at":"{at}","no":"{why}","since":1"#)), "{body}");
    }
    assert!(good.all().is_empty(), "nothing is asked for");
    let took = agent.stop();
    assert!(took < s(1), "{took:?}");
}

#[test]
fn it_tells_when_the_way_is_open_again() {
    let server = Server::new(|_, _| FINE);
    let port = free_port();
    let list = format!("localhost:{port}");
    let agent = Agent::start(&server.url(), &[("WATCHFOR_TOKEN", &token("box")), ("WATCHFOR_REACH", &list)]);
    let told = |good: bool| move |all: &[common::Seen]| all.iter().any(|r| reach(&r.body).is_some_and(|l| l.contains(r#""ms":"#) == good));
    server.wait_until(s(8), told(false));
    // Looked at again after 5 s, and told that nothing has changed.
    let twice = |all: &[common::Seen]| all.iter().filter(|r| reach(&r.body).is_some()).count() > 1;
    let all = server.wait_until(s(12), twice);
    let since: Vec<&str> = all.iter().filter_map(|r| reach(&r.body)).map(|l| l.split(r#""since":"#).nth(1).unwrap()).collect();
    assert_eq!(since[0], since[1]);
    let _open = TcpListener::bind(("127.0.0.1", port)).unwrap();
    server.wait_until(s(75), told(true)); // the third look comes a minute later
    agent.stop();
}

#[test]
fn a_look_on_its_way_holds_nobody_up() {
    let server = Server::new(|_, _| FINE);
    let mute = Server::plain(|_socket| std::thread::sleep(s(60)));
    let list = format!("https://localhost:{}", mute.port);
    let agent = Agent::start(&server.url(), &[("WATCHFOR_TOKEN", &token("box")), ("WATCHFOR_REACH", &list)]);
    server.wait_for(1, s(3));
    std::thread::sleep(Duration::from_millis(300));
    let took = agent.stop();
    assert!(took < s(1), "{took:?}");
    assert_eq!(server.wait_for(2, s(1))[1].text("why"), "end");
}

#[test]
fn a_command_of_two_seconds_tells_it_too() {
    let server = Server::new(|_, _| FINE);
    let list = format!("localhost:{}", free_port());
    let run = command(&server.url(), &["run", "--", "sleep", "2"]).env("WATCHFOR_TOKEN", token("short")).env("WATCHFOR_REACH", &list).output().unwrap();
    assert!(run.status.success(), "{run:?}");
    let all = server.wait_until(s(3), |all| all.last().is_some_and(|r| r.text("why") == "end"));
    assert!(all.iter().any(|r| reach(&r.body).is_some_and(|l| l.contains("refused"))), "{all:#?}");
}

#[test]
fn check_shows_them() {
    let server = Server::new(|_, _| FINE);
    let (good, closed) = (Server::new(|_, _| FINE), free_port());
    let list = format!("https://localhost:{},127.0.0.1:{closed}", good.port);
    let shown = command(&server.url(), &["check"]).env("WATCHFOR_TOKEN", token("box")).env("WATCHFOR_REACH", &list).output().unwrap();
    let text = String::from_utf8(shown.stdout).unwrap();
    assert!(shown.status.success(), "reports arrive all the same: {text}");
    assert!(text.contains(&format!("✓ Addresses    localhost:{}, ", good.port)), "{text}");
    assert!(text.contains(&format!("✗              127.0.0.1:{closed} refuses the connection")), "{text}");
}
