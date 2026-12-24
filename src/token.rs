//! Keys and tokens: reading them, and making a token from a key.
//!
//! The agent never checks a signature, it has nothing to check it with. It looks
//! into a token only to learn which sandbox it is for and to say what is wrong
//! with it in plain words.

use crate::json::{self, Value};
use ring::{digest, hmac};
use std::fmt;
use zeroize::Zeroizing;

/// Longest key or token that is accepted.
pub const LONGEST: usize = 1024;
/// A token may be valid for this many seconds at most.
pub const LONGEST_LIFE: u64 = 31 * 86400;

/// A key or a token. It is wiped from memory when dropped and never shows up in debug output.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    /// Takes over the text, without white space around it.
    pub fn new(raw: &[u8]) -> Self {
        Self(Zeroizing::new(std::str::from_utf8(raw).unwrap_or("\u{fffd}").trim().to_owned()))
    }

    /// The text itself, for the request header and nothing else.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether there is nothing in it.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(…)")
    }
}

/// What a token says about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Claims {
    /// Valid until, in seconds since 1970.
    pub expires: u64,
    /// The one sandbox it is for.
    pub sandbox: Option<String>,
    /// Name of the template.
    pub template: Option<String>,
}

/// What a secret turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// The key itself: works, but belongs on the backend.
    Key,
    /// A token for a sandbox.
    Token(Claims),
}

/// Looks at a secret. The error is a sentence for people and never repeats the secret.
pub fn inspect(secret: &Secret) -> Result<Kind, &'static str> {
    let text = secret.expose();
    if text.len() > LONGEST {
        return Err("The token is too long to be one of WatchFor's.");
    }
    if let Some(rest) = text.strip_prefix("wfsk_") {
        let fine = rest.split_once('_').is_some_and(|(id, secret)| is_id(id) && secret.len() == 43 && decode(secret).is_some());
        return if fine { Ok(Kind::Key) } else { Err("The key is damaged: part of it is missing or was changed.") };
    }
    let Some(rest) = text.strip_prefix("wfs1.") else {
        return Err("This is not a WatchFor token. It starts with wfs1. (a token) or wfsk_ (a key).");
    };
    let damaged = "The token is damaged: part of it is missing or was changed.";
    let mut parts = rest.split('.');
    let (Some(id), Some(claims), Some(signature), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(damaged);
    };
    if !is_id(id) || decode(signature).is_none_or(|s| s.len() != 32) {
        return Err(damaged);
    }
    read_claims(claims).map(Kind::Token).ok_or(damaged)
}

fn is_id(id: &str) -> bool {
    id.len() == 12 && id.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

fn read_claims(encoded: &str) -> Option<Claims> {
    let raw = String::from_utf8(decode(encoded)?).ok()?;
    let mut claims = Claims::default();
    let mut has_end = false;
    for (name, value) in json::read_object(&raw)? {
        match (name.as_str(), value) {
            ("e", Value::Whole(e)) => (claims.expires, has_end) = (u64::try_from(e).ok()?, true),
            ("s", Value::Text(s)) if is_sandbox_id(&s) => claims.sandbox = Some(s),
            ("t", Value::Text(t)) if is_template(&t) => claims.template = Some(t),
            ("e" | "s" | "t", _) => return None,
            _ => {} // a newer kind of token may say more
        }
    }
    has_end.then_some(claims)
}

/// `[A-Za-z0-9._:-]{1,64}`
pub fn is_sandbox_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(is_id_byte)
}

/// Whether this byte may be part of a sandbox id.
pub fn is_id_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b':' | b'-')
}

fn is_template(name: &str) -> bool {
    !name.is_empty() && name.chars().count() <= 64 && !name.chars().any(char::is_control)
}

/// Makes a token from a key, as the protocol page says. No network, no clock: `claims.expires` is up to the caller.
pub fn make(key: &Secret, claims: &Claims) -> Result<Secret, &'static str> {
    match inspect(key) {
        Ok(Kind::Key) => {}
        Ok(Kind::Token(_)) => return Err("This is already a token. Tokens are made from the key, which starts with wfsk_."),
        Err(_) => return Err("This is not a WatchFor key. A key starts with wfsk_ and is shown once, when you make it."),
    }
    if claims.sandbox.as_deref().is_some_and(|s| !is_sandbox_id(s)) {
        return Err("A sandbox id has 1 to 64 letters, digits, dots, colons, dashes and underscores.");
    }
    if claims.template.as_deref().is_some_and(|t| !is_template(t)) {
        return Err("A template name has 1 to 64 characters.");
    }
    let mut json = json::Writer::new(256);
    json.open('{');
    if let Some(sandbox) = &claims.sandbox {
        json.text("s", sandbox);
    }
    json.number("e", claims.expires as f64, 0);
    if let Some(template) = &claims.template {
        json.text("t", template);
    }
    json.close('}');
    sign(key, &json.finish()).ok_or("This key cannot be used.")
}

/// Signs claims that are already JSON.
pub fn sign(key: &Secret, claims: &str) -> Option<Secret> {
    let id = key.expose().strip_prefix("wfsk_")?.get(..12)?;
    let signed = format!("wfs1.{id}.{}", encode(claims.as_bytes()));
    let hashed = digest::digest(&digest::SHA256, key.expose().as_bytes());
    let signature = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, hashed.as_ref()), signed.as_bytes());
    Some(Secret::new(format!("{signed}.{}", encode(signature.as_ref())).as_bytes()))
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64 with `-` and `_`, no padding.
pub fn encode(raw: &[u8]) -> String {
    let mut out = String::with_capacity(raw.len().div_ceil(3) * 4);
    for chunk in raw.chunks(3) {
        let bits = chunk.iter().fold(0_u32, |bits, &b| bits << 8 | u32::from(b)) << (8 * (3 - chunk.len()));
        for place in 0..=chunk.len() {
            let index = (bits >> (18 - 6 * place) & 63) as usize;
            out.push(ALPHABET.get(index).copied().map_or('A', char::from));
        }
    }
    out
}

/// The reverse, for exactly what [`encode`] writes: anything else, unused bits included, is refused.
pub fn decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3 + 2);
    for chunk in text.as_bytes().chunks(4) {
        let mut bits = 0_u32;
        for &c in chunk {
            bits = bits << 6 | u32::try_from(ALPHABET.iter().position(|&a| a == c)?).ok()?;
        }
        bits <<= 6 * (4 - chunk.len());
        let [_, a, b, c] = bits.to_be_bytes();
        match chunk.len() {
            4 => out.extend([a, b, c]),
            3 if c == 0 => out.extend([a, b]),
            2 if b == 0 && c == 0 => out.push(a),
            _ => return None,
        }
    }
    Some(out)
}

/// Reads `90s`, `30m`, `2h`, `7d` or plain seconds.
pub fn read_life(text: &str) -> Option<u64> {
    let (digits, unit) = match text.as_bytes().last()? {
        b's' => (text.strip_suffix('s')?, 1),
        b'm' => (text.strip_suffix('m')?, 60),
        b'h' => (text.strip_suffix('h')?, 3600),
        b'd' => (text.strip_suffix('d')?, 86400),
        _ => (text, 1),
    };
    if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok()?.checked_mul(unit).filter(|s| (1..=LONGEST_LIFE).contains(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "wfsk_abcdefghijkl_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    #[test]
    fn base64_both_ways() {
        for (raw, text) in [(&b""[..], ""), (b"f", "Zg"), (b"fo", "Zm8"), (b"foo", "Zm9v"), (b"\xfb\xff\xfe", "-__-"), (b"\xff", "_w")] {
            assert_eq!(encode(raw), text);
            assert_eq!(decode(text).unwrap(), raw);
        }
        for bad in ["Z", "Zh", "Zm9v=", "Zg==", "Zm 8", "Z+8", "Zm9vZ", "Zmm"] {
            assert_eq!(decode(bad), None, "{bad}");
        }
        let long: Vec<u8> = (0..=255).cycle().take(1000).collect();
        assert_eq!(decode(&encode(&long)).unwrap(), long);
    }

    #[test]
    fn a_token_tells_what_it_is_for() {
        let key = Secret::new(KEY.as_bytes());
        assert_eq!(inspect(&key), Ok(Kind::Key));
        let claims = Claims { expires: 1_800_000_000, sandbox: Some("run-1".into()), template: Some("py \"3\" ž".into()) };
        let token = make(&key, &claims).unwrap();
        assert_eq!(inspect(&token), Ok(Kind::Token(claims)));
        assert!(token.expose().starts_with("wfs1.abcdefghijkl."));
    }

    #[test]
    fn damaged_secrets_are_named_and_never_repeated() {
        let good = make(&Secret::new(KEY.as_bytes()), &Claims { expires: 1, ..Claims::default() }).unwrap();
        let good = good.expose();
        let more = format!("{good}.x");
        let long = format!("wfs1.{}", "a".repeat(5000));
        let bad_claims = format!("wfs1.abcdefghijkl.{}.{}", encode(b"{\"e\":-5}"), "A".repeat(43));
        let no_end = format!("wfs1.abcdefghijkl.{}.{}", encode(b"{\"s\":\"x\"}"), "A".repeat(43));
        let slash = format!("wfs1.abcdefghijkl.{}.{}", encode(b"{\"e\":5,\"s\":\"a/b\"}"), "A".repeat(43));
        for bad in [
            "",
            "x",
            "wfs1.",
            "wfs1.abc",
            "wfsk_",
            "wfsk_abcdefghijkl_AAAA",
            &good[..good.len() - 1],
            &more,
            &long,
            &bad_claims,
            &no_end,
            &slash,
            "wfs1.ABCDEFGHIJKL.e30.AAAA",
            "Bearer x\r\nX: y",
        ] {
            let words = inspect(&Secret::new(bad.as_bytes())).unwrap_err();
            assert!(bad.len() < 6 || !words.contains(bad), "{words}");
        }
        assert!(inspect(&Secret::new(b"\xff\xfe")).is_err());
        assert_eq!(format!("{:?}", Secret::new(KEY.as_bytes())), "Secret(…)");
    }

    #[test]
    fn makes_tokens_only_from_keys_and_good_names() {
        let key = Secret::new(KEY.as_bytes());
        let token = make(&key, &Claims::default()).unwrap();
        assert!(make(&token, &Claims::default()).unwrap_err().contains("already a token"));
        assert!(make(&Secret::new(b"nonsense"), &Claims::default()).is_err());
        assert!(make(&key, &Claims { sandbox: Some("a/b".into()), ..Claims::default() }).is_err());
        assert!(make(&key, &Claims { template: Some(String::new()), ..Claims::default() }).is_err());
        assert!(make(&key, &Claims { template: Some("x".repeat(65)), ..Claims::default() }).is_err());
    }

    #[test]
    fn lifetimes() {
        assert_eq!(
            [read_life("90"), read_life("90s"), read_life("30m"), read_life("2h"), read_life("31d")],
            [Some(90), Some(90), Some(1800), Some(7200), Some(2_678_400)]
        );
        for bad in ["", "h", "0", "-1h", "32d", "2 h", "1.5h", "2w", "99999999999999999999d", "+5m"] {
            assert_eq!(read_life(bad), None, "{bad}");
        }
    }

    /// The same file is there for whoever writes a server or makes tokens in another language.
    #[test]
    fn the_vectors_for_others_are_right() {
        let file = include_str!("../tests/vectors.json");
        let (valid, refused) = file.split_once("\"refused\"").unwrap();
        let entries = |part: &str| -> Vec<Vec<(String, json::Value)>> {
            part.split("\n    {").skip(1).map(|e| json::read_object(&format!("{{{}}}", e.split("\n    }").next().unwrap())).unwrap()).collect()
        };
        let text = |entry: &[(String, json::Value)], name: &str| match entry.iter().find(|(n, _)| n == name) {
            Some((_, json::Value::Text(text))) => text.clone(),
            other => panic!("{name}: {other:?}"),
        };
        let (valid, refused) = (entries(valid), entries(refused));
        assert!(valid.len() >= 6 && refused.len() >= 8);
        for entry in valid {
            let signed = sign(&Secret::new(text(&entry, "key").as_bytes()), &text(&entry, "claims")).unwrap();
            assert_eq!(signed.expose(), text(&entry, "token"), "{}", text(&entry, "name"));
            assert!(matches!(inspect(&signed), Ok(Kind::Token(_))), "{}", text(&entry, "name"));
        }
        for entry in refused {
            // Either the agent sees it, or only the signature is wrong, which the key shows.
            let (key, token) = (Secret::new(text(&entry, "key").as_bytes()), text(&entry, "token"));
            let claims = String::from_utf8(decode(token.split('.').nth(2).unwrap()).unwrap()).unwrap();
            let seen = inspect(&Secret::new(token.as_bytes())).is_err();
            assert!(seen || sign(&key, &claims).unwrap().expose() != token, "{}", text(&entry, "name"));
        }
    }
}
