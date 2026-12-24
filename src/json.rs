//! Just enough JSON: a writer for the report, and a strict reader for the two
//! small objects the agent gets from outside (the claims of a token and the
//! server's answer).

use crate::text;
use std::fmt::Write as _;

/// Writes one JSON value. Commas are taken care of.
pub struct Writer {
    out: String,
    first: bool,
}

impl Writer {
    /// Starts with room for `size` bytes.
    pub fn new(size: usize) -> Self {
        Self { out: String::with_capacity(size), first: true }
    }

    /// Bytes written so far.
    pub fn len(&self) -> usize {
        self.out.len()
    }

    /// Whether nothing has been written.
    pub fn is_empty(&self) -> bool {
        self.out.is_empty()
    }

    fn separate(&mut self) {
        if !std::mem::replace(&mut self.first, false) {
            self.out.push(',');
        }
    }

    /// Opens an object or a list as an element of a list, or as the whole value.
    pub fn open(&mut self, bracket: char) {
        self.separate();
        self.out.push(bracket);
        self.first = true;
    }

    /// Closes it.
    pub fn close(&mut self, bracket: char) {
        self.out.push(bracket);
        self.first = false;
    }

    /// The name of the next value in an object.
    pub fn key(&mut self, name: &str) {
        self.separate();
        self.quoted(name);
        self.out.push(':');
        self.first = true;
    }

    /// `"name":"value"`
    pub fn text(&mut self, name: &str, value: &str) {
        self.key(name);
        self.quoted(value);
        self.first = false;
    }

    /// `"name":12.3`
    pub fn number(&mut self, name: &str, value: f64, places: u32) {
        self.key(name);
        self.out.push_str(&text::number(value, places));
        self.first = false;
    }

    /// `"name":12`
    pub fn whole(&mut self, name: &str, value: i64) {
        self.key(name);
        self.digits(value);
    }

    /// A whole number as the value of the last key.
    pub fn digits(&mut self, value: i64) {
        self.out.push_str(&value.to_string());
        self.first = false;
    }

    /// The finished text.
    pub fn finish(self) -> String {
        self.out
    }

    fn quoted(&mut self, value: &str) {
        self.out.push('"');
        for c in value.chars() {
            match c {
                '"' | '\\' => self.out.extend(['\\', c]),
                '\0'..='\x1f' | '\x7f' => drop(write!(self.out, "\\u{:04x}", c as u32)),
                _ => self.out.push(c),
            }
        }
        self.out.push('"');
    }
}

/// A value of an object, as far as the agent cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// A text.
    Text(String),
    /// A whole number that fits.
    Whole(i64),
    /// Anything else, checked for its form only.
    Other,
}

/// Reads one JSON object. `None` if it is not exactly that, if a name comes
/// twice (then nobody can say which one counts), or if it is nested too deeply.
pub fn read_object(text: &str) -> Option<Vec<(String, Value)>> {
    let mut reader = Reader { rest: text };
    reader.blank();
    let object = reader.object(0)?;
    reader.blank();
    reader.rest.is_empty().then_some(object)
}

const DEEPEST: u32 = 8;

struct Reader<'a> {
    rest: &'a str,
}

impl Reader<'_> {
    fn blank(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\t', '\r', '\n']);
    }

    fn take(&mut self, word: &str) -> Option<()> {
        self.rest = self.rest.strip_prefix(word)?;
        Some(())
    }

    fn next(&mut self) -> Option<char> {
        let mut chars = self.rest.chars();
        let c = chars.next()?;
        self.rest = chars.as_str();
        Some(c)
    }

    fn object(&mut self, depth: u32) -> Option<Vec<(String, Value)>> {
        let mut found: Vec<(String, Value)> = Vec::new();
        self.take("{")?;
        self.blank();
        if self.take("}").is_some() {
            return Some(found);
        }
        loop {
            self.blank();
            let name = self.string()?;
            self.blank();
            self.take(":")?;
            let value = self.value(depth)?;
            if found.iter().any(|(known, _)| *known == name) {
                return None;
            }
            found.push((name, value));
            self.blank();
            if self.take(",").is_none() {
                self.take("}")?;
                return Some(found);
            }
        }
    }

    fn list(&mut self, depth: u32) -> Option<()> {
        self.take("[")?;
        self.blank();
        if self.take("]").is_some() {
            return Some(());
        }
        loop {
            self.value(depth)?;
            self.blank();
            if self.take(",").is_none() {
                return self.take("]");
            }
        }
    }

    fn value(&mut self, depth: u32) -> Option<Value> {
        self.blank();
        match self.rest.chars().next()? {
            '"' => self.string().map(Value::Text),
            '{' if depth < DEEPEST => self.object(depth + 1).map(|_| Value::Other),
            '[' if depth < DEEPEST => self.list(depth + 1).map(|()| Value::Other),
            '-' | '0'..='9' => self.numeric(),
            _ => ["true", "false", "null"].iter().find_map(|word| self.take(word)).map(|()| Value::Other),
        }
    }

    fn numeric(&mut self) -> Option<Value> {
        let end = self.rest.find(|c: char| !matches!(c, '0'..='9' | '-' | '+' | '.' | 'e' | 'E')).unwrap_or(self.rest.len());
        let (word, rest) = self.rest.split_at_checked(end)?;
        self.rest = rest;
        let digits = word.strip_prefix('-').unwrap_or(word);
        let whole = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
        let (whole, tail) = digits.split_at_checked(whole)?;
        if whole.is_empty() || (whole.len() > 1 && whole.starts_with('0')) {
            return None;
        }
        if tail.is_empty() {
            return Some(word.parse().map_or(Value::Other, Value::Whole));
        }
        let (fraction, exponent) = match tail.split_once(['e', 'E']) {
            Some((fraction, exponent)) => (fraction, Some(exponent)),
            None => (tail, None),
        };
        let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
        let fraction_fine = fraction.is_empty() || fraction.strip_prefix('.').is_some_and(all_digits);
        let exponent_fine = exponent.is_none_or(|e| all_digits(e.strip_prefix(['+', '-']).unwrap_or(e)));
        (fraction_fine && exponent_fine).then_some(Value::Other)
    }

    fn string(&mut self) -> Option<String> {
        self.take("\"")?;
        let mut out = String::new();
        loop {
            match self.next()? {
                '"' => return Some(out),
                '\\' => out.push(self.escape()?),
                '\0'..='\x1f' => return None,
                c => out.push(c),
            }
        }
    }

    fn escape(&mut self) -> Option<char> {
        Some(match self.next()? {
            c @ ('"' | '\\' | '/') => c,
            'b' => '\u{8}',
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'u' => {
                let high = self.hex()?;
                if !(0xd800..0xdc00).contains(&high) {
                    return char::from_u32(high);
                }
                self.take("\\u")?;
                let low = self.hex()?.checked_sub(0xdc00).filter(|&low| low < 0x400)?;
                char::from_u32(0x10000 + ((high - 0xd800) << 10) + low)?
            }
            _ => return None,
        })
    }

    fn hex(&mut self) -> Option<u32> {
        let (digits, rest) = self.rest.split_at_checked(4)?;
        if !digits.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        self.rest = rest;
        u32::from_str_radix(digits, 16).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_what_it_reads() {
        let mut w = Writer::new(64);
        w.open('{');
        w.whole("v", 1);
        w.text("n", "a \"b\" \\ \n\u{1b} ž");
        w.key("list");
        w.open('[');
        w.open('{');
        w.number("x", 1.25, 1);
        w.close('}');
        w.open('{');
        w.close('}');
        w.close(']');
        w.whole("end", -5);
        w.close('}');
        let text = w.finish();
        assert_eq!(text, r#"{"v":1,"n":"a \"b\" \\ \u000a\u001b ž","list":[{"x":1.3},{}],"end":-5}"#);
        let read = read_object(&text).unwrap();
        assert_eq!(read[1], ("n".into(), Value::Text("a \"b\" \\ \n\u{1b} ž".into())));
        assert_eq!(read[2].1, Value::Other);
        assert_eq!(read[3], ("end".into(), Value::Whole(-5)));
    }

    #[test]
    fn reads_only_json() {
        for good in
            ["{}", " { } ", r#"{"a":[1,2,{"b":null}],"c":1.5e-3,"d":true,"e":"\ud83d\ude00\/"}"#, r#"{"big":99999999999999999999}"#, r#"{"a":0,"b":-0.0}"#]
        {
            assert!(read_object(good).is_some(), "{good}");
        }
        for bad in [
            "",
            "[]",
            "1",
            "{",
            "}",
            "{}{}",
            "{,}",
            r#"{"a"}"#,
            r#"{"a":}"#,
            r#"{"a":1,}"#,
            r"{a:1}",
            r#"{"a":01}"#,
            r#"{"a":1.}"#,
            r#"{"a":+1}"#,
            r#"{"a":1e}"#,
            r#"{"a":--1}"#,
            r#"{"a":"\x"}"#,
            r#"{"a":"\ud800"}"#,
            r#"{"a":"\ud800\u0041"}"#,
            r#"{"a":"\u12"}"#,
            r#"{"a":"\u+123"}"#,
            "{\"a\":\"\n\"}",
            r#"{"a":1,"a":2}"#,
            r#"{"a":nul}"#,
            r#"{"a":"b}"#,
            "{\"a\":1}\0",
        ] {
            assert_eq!(read_object(bad), None, "{bad}");
        }
    }

    #[test]
    fn deep_nesting_does_not_reach_the_stack() {
        assert_eq!(read_object(&format!("{{\"a\":{}", "[".repeat(100_000))), None);
        assert_eq!(read_object(&"{\"a\":".repeat(100_000)), None);
    }
}
