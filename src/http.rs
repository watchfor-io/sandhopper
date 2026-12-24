//! Reading the server's answer. The server is trusted by its certificate, and
//! still nothing here believes it: sizes, headers and body are bounded.

use crate::json::{self, Value};

/// Longest head of an answer.
pub const LONGEST_HEAD: usize = 8 * 1024;
/// Longest body that is read to its end. A longer one costs the connection.
pub const LONGEST_BODY: usize = 64 * 1024;
/// Longest wait the server may ask for, in seconds.
const LONGEST_WAIT: u64 = 300;

/// Where the body ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Body {
    /// After this many bytes.
    Length(usize),
    /// In pieces, each with its length in front.
    Chunked,
    /// When the server closes the connection.
    UntilClosed,
}

/// The first lines of an answer, as far as they matter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    /// The status code, 200 to 599.
    pub status: u16,
    /// Where the body ends.
    pub body: Body,
    /// Whether the connection can be used again.
    pub keep: bool,
    /// `X-WatchFor-Reason`
    pub reason: String,
    /// `Retry-After` in seconds.
    pub wait: Option<u64>,
}

/// Looks for a complete head in what has arrived so far. `Ok(None)` means "read on"; the number is where the body
/// starts. Interim answers (1xx) are skipped.
pub fn head(arrived: &[u8]) -> Result<Option<(Head, usize)>, &'static str> {
    let mut start = 0;
    loop {
        let rest = arrived.get(start..).unwrap_or_default();
        let Some(length) = rest.windows(4).position(|w| w == b"\r\n\r\n") else {
            let plausible = rest.iter().zip(b"HTTP/1.").all(|(a, b)| a == b);
            return if plausible { Ok(None) } else { Err("not HTTP") };
        };
        let head = parse(rest.get(..length).unwrap_or_default())?;
        start += length + 4;
        if head.status >= 200 {
            return Ok(Some((head, start)));
        }
    }
}

fn parse(raw: &[u8]) -> Result<Head, &'static str> {
    let text = std::str::from_utf8(raw).map_err(|_| "not HTTP")?;
    let mut lines = text.split("\r\n");
    let first = lines.next().unwrap_or_default();
    let (version, rest) = first.split_once(' ').ok_or("not HTTP")?;
    let code = rest.split(' ').next().unwrap_or_default();
    if !matches!(version, "HTTP/1.1" | "HTTP/1.0") || code.len() != 3 || !code.bytes().all(|c| c.is_ascii_digit()) {
        return Err("not HTTP");
    }
    let status: u16 = code.parse().ok().filter(|s| (100..600).contains(s)).ok_or("not HTTP")?;
    let mut head = Head { status, body: Body::UntilClosed, keep: version == "HTTP/1.1", reason: String::new(), wait: None };
    let mut length = None;
    let mut chunked = false;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or("broken header")?;
        let value = value.trim_matches([' ', '\t']);
        match name.to_ascii_lowercase().as_str() {
            "content-length" => {
                let n = digits(value).ok_or("broken Content-Length")?;
                if length.replace(n).is_some_and(|before| before != n) {
                    return Err("two different Content-Length");
                }
            }
            "transfer-encoding" if value.eq_ignore_ascii_case("chunked") => chunked = true,
            "transfer-encoding" => return Err("unknown Transfer-Encoding"),
            "connection" if value.split(',').any(|v| v.trim().eq_ignore_ascii_case("close")) => head.keep = false,
            "retry-after" => head.wait = digits(value).map(|s| s.clamp(1, LONGEST_WAIT)),
            "x-watchfor-reason" => head.reason = value.chars().filter(|c| c.is_ascii_lowercase() || *c == '_').take(32).collect(),
            _ => {}
        }
    }
    head.body = match length {
        _ if matches!(status, 204 | 304) => Body::Length(0),
        _ if chunked => Body::Chunked,
        Some(n) => Body::Length(usize::try_from(n).unwrap_or(usize::MAX)),
        None => Body::UntilClosed,
    };
    head.keep &= head.body != Body::UntilClosed;
    Ok(head)
}

fn digits(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    // Too long for the type is simply "very large".
    Some(text.parse().unwrap_or(u64::MAX))
}

/// Takes a chunked body apart, a few bytes at a time.
#[derive(Default)]
pub struct Chunks {
    state: Chunk,
    line: usize,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Chunk {
    #[default]
    Start,
    Size(usize),
    Extension(usize),
    SizeEnd(usize),
    Data(usize),
    DataEnd,
    DataEnd2,
    Trailer,
    TrailerLine,
    TrailerEnd,
    LastEnd,
    Done,
}

impl Chunks {
    /// Takes the next byte. Gives back a byte of the content if this was one.
    pub fn take(&mut self, c: u8) -> Result<Option<u8>, &'static str> {
        const BROKEN: &str = "broken chunk";
        self.line += 1;
        if self.line > 1024 && !matches!(self.state, Chunk::Data(_)) {
            return Err(BROKEN); // endless extensions or trailers
        }
        let hex = |c: u8| char::from(c).to_digit(16).map(|d| d as usize);
        self.state = match (self.state, c) {
            (Chunk::Start, _) => Chunk::Size(hex(c).ok_or(BROKEN)?),
            (Chunk::Size(n), b'\r') => Chunk::SizeEnd(n),
            (Chunk::Size(n), b';' | b' ' | b'\t') => Chunk::Extension(n),
            (Chunk::Size(n), _) => Chunk::Size(n.checked_mul(16).and_then(|n| n.checked_add(hex(c)?)).filter(|&n| n <= LONGEST_BODY).ok_or(BROKEN)?),
            (Chunk::Extension(n), b'\r') => Chunk::SizeEnd(n),
            (Chunk::Extension(n), _) => Chunk::Extension(n),
            (Chunk::SizeEnd(0), b'\n') => Chunk::Trailer,
            (Chunk::SizeEnd(n), b'\n') => Chunk::Data(n),
            (Chunk::Data(n), _) => {
                self.state = if n == 1 { Chunk::DataEnd } else { Chunk::Data(n - 1) };
                self.line = 0;
                return Ok(Some(c));
            }
            (Chunk::DataEnd, b'\r') => Chunk::DataEnd2,
            (Chunk::DataEnd2, b'\n') => Chunk::Start,
            (Chunk::Trailer, b'\r') => Chunk::LastEnd,
            (Chunk::LastEnd, b'\n') => Chunk::Done,
            (Chunk::Trailer | Chunk::TrailerLine, _) if c != b'\r' => Chunk::TrailerLine,
            (Chunk::TrailerLine, b'\r') => Chunk::TrailerEnd,
            (Chunk::TrailerEnd, b'\n') => Chunk::Trailer,
            _ => return Err(BROKEN),
        };
        Ok(None)
    }

    /// Whether the body is complete.
    pub fn done(&self) -> bool {
        self.state == Chunk::Done
    }
}

/// Longest address of a page.
const LONGEST_PAGE: usize = 200;

/// What the body of an answer says: the seconds between reports, and the page where this sandbox can be seen.
/// The page is only shown to people, so it has to look like an address and nothing else.
pub fn wishes(body: &[u8]) -> (Option<u64>, Option<String>) {
    let (mut every, mut page) = (None, None);
    for (name, value) in std::str::from_utf8(body).ok().and_then(json::read_object).unwrap_or_default() {
        match (name.as_str(), value) {
            ("every", Value::Whole(n)) => every = u64::try_from(n).ok().map(|n| n.clamp(5, 300)),
            ("page", Value::Text(address)) => page = Some(address).filter(|a| is_page(a)),
            _ => {}
        }
    }
    (every, page)
}

fn is_page(address: &str) -> bool {
    let plain = |c: u8| c.is_ascii_alphanumeric() || b"-._~/?#=&%:".contains(&c);
    address.len() <= LONGEST_PAGE
        && address.strip_prefix("https://").is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_alphanumeric()) && rest.bytes().all(plain))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Dice;

    fn seconds(body: &[u8]) -> Option<u64> {
        wishes(body).0
    }

    #[test]
    fn pages_are_addresses_and_nothing_else() {
        let page = |address: &str| wishes(format!("{{\"ok\":true,\"page\":\"{address}\",\"every\":30}}").as_bytes());
        let good = "https://watchfor.io/dashboard/organization/monitors/c1?sandbox=run-1%2F9f2c61d0";
        assert_eq!(page(good), (Some(30), Some(good.into())));
        let long = format!("https://watchfor.io/{}", "a".repeat(200));
        for bad in [
            "http://watchfor.io/",
            "https://",
            "https:///x",
            "https://a b",
            "https://a.b/\\u001b[31m",
            "javascript:alert(1)",
            "https://user@evil",
            "https://a.b/\\n",
            "https://ą.lt",
            "",
            &long,
        ] {
            assert_eq!(page(bad), (Some(30), None), "{bad}");
        }
        assert_eq!(wishes(b"{\"page\":5}"), (None, None));
    }

    fn whole(raw: &str) -> Result<Option<(Head, usize)>, &'static str> {
        head(raw.as_bytes())
    }

    #[test]
    fn ordinary_answers() {
        let raw = "HTTP/1.1 202 Accepted\r\nContent-Type: application/json\r\nContent-Length: 24\r\n\r\n{}";
        let (h, at) = whole(raw).unwrap().unwrap();
        assert_eq!((h.status, h.body, h.keep, &raw[at..]), (202, Body::Length(24), true, "{}"));
        let (h, _) = whole("HTTP/1.1 401 Unauthorized\r\nx-watchfor-reason: token_expired\r\nTransfer-Encoding: Chunked\r\nConnection: x, Close\r\n\r\n")
            .unwrap()
            .unwrap();
        assert_eq!((h.reason.as_str(), h.body, h.keep), ("token_expired", Body::Chunked, false));
        let raw = "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 429 \r\nRetry-After: 7\r\nContent-Length: 0\r\n\r\n";
        let (h, at) = whole(raw).unwrap().unwrap();
        assert_eq!((h.status, h.wait, at), (429, Some(7), raw.len()));
        assert_eq!(whole("HTTP/1.1 503 x\r\nRetry-After: 99999999999999999999999\r\nContent-Length: 0\r\n\r\n").unwrap().unwrap().0.wait, Some(300));
        assert_eq!(whole("HTTP/1.1 503 x\r\nRetry-After: Fri, 31 Dec 1999 23:59:59 GMT\r\nContent-Length: 0\r\n\r\n").unwrap().unwrap().0.wait, None);
        assert!(!whole("HTTP/1.1 200\r\n\r\n").unwrap().unwrap().0.keep);
        assert_eq!(whole("HTTP/1.0 204 No\r\n\r\n").unwrap().unwrap().0.body, Body::Length(0));
        for part in ["", "H", "HTTP/1.1 2", "HTTP/1.1 202 Accepted\r\nContent-Length: 2\r\n"] {
            assert_eq!(whole(part), Ok(None), "{part}");
        }
    }

    #[test]
    fn strange_answers_are_refused() {
        for bad in [
            "SSH-2.0-OpenSSH_9\r\n",
            "HTTP/2 200\r\n\r\n",
            "HTTP/1.1 20\r\n\r\n",
            "HTTP/1.1 2000 x\r\n\r\n",
            "HTTP/1.1 -20 x\r\n\r\n",
            "HTTP/1.1 999 x\r\n\r\n",
            "HTTP/1.1\r\n\r\n",
            "<html>",
            "HTTP/1.1 200 x\r\nContent-Length: -1\r\n\r\n",
            "HTTP/1.1 200 x\r\nContent-Length: +5\r\n\r\n",
            "HTTP/1.1 200 x\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\n",
            "HTTP/1.1 200 x\r\nTransfer-Encoding: gzip\r\n\r\n",
            "HTTP/1.1 200 x\r\nno colon\r\n\r\n",
        ] {
            assert!(whole(bad).is_err(), "{bad}");
        }
        assert!(head(b"HTTP/1.1 200 \xff\r\n\r\n").is_err());
    }

    fn unchunk(raw: &[u8]) -> Result<(Vec<u8>, bool), &'static str> {
        let mut chunks = Chunks::default();
        let mut out = Vec::new();
        for &c in raw {
            out.extend(chunks.take(c)?);
            if chunks.done() {
                break;
            }
        }
        Ok((out, chunks.done()))
    }

    #[test]
    fn chunked_bodies() {
        assert_eq!(unchunk(b"4\r\nWiki\r\n6;x=y\r\npedia \r\n0\r\n\r\n").unwrap(), (b"Wikipedia ".to_vec(), true));
        assert_eq!(unchunk(b"1A \r\n01234567890123456789012345\r\n0\r\nX: y\r\nZ: 1\r\n\r\n").unwrap().0.len(), 26);
        assert!(!unchunk(b"4\r\nWik").unwrap().1);
        for bad in [&b"\r\n"[..], b"x\r\n", b"4\nWiki", b"4\r\nWikiX", b"fffffffffffffffffffff\r\n", b"20000\r\n", b"-4\r\n"] {
            assert!(unchunk(bad).is_err(), "{bad:?}");
        }
        let endless = [&b"4;"[..], &[b'x'; 5000]].concat();
        assert!(unchunk(&endless).is_err());
    }

    #[test]
    fn the_interval() {
        assert_eq!(seconds(br#"{"ok":true,"every":15}"#), Some(15));
        assert_eq!([seconds(br#"{"every":1}"#), seconds(br#"{"every":99999}"#)], [Some(5), Some(300)]);
        assert_eq!([seconds(br#"{"every":-1}"#), seconds(br#"{"every":"15"}"#), seconds(b"{}"), seconds(b""), seconds(b"\xff")], [None; 5]);
    }

    #[test]
    fn hostile_answers_do_no_harm() {
        let mut dice = Dice::new(7);
        let good: [&[u8]; 2] = [
            b"HTTP/1.1 202 Accepted\r\nContent-Length: 24\r\nConnection: keep-alive\r\nRetry-After: 5\r\n\r\n{\"ok\":true,\"every\":15}",
            b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nX-WatchFor-Reason: paused\r\n\r\n4\r\nWiki\r\n0\r\n\r\n",
        ];
        for _ in 0..60_000 {
            let mut raw = good[dice.below(2)].to_vec();
            dice.spoil(&mut raw);
            let _ = head(&raw);
            let _ = unchunk(&raw);
            let _ = seconds(&raw);
            let noise = dice.bytes(200);
            let _ = (head(&noise), unchunk(&noise), seconds(&noise));
        }
    }
}
