//! Making foreign text harmless, and numbers readable.

use std::fmt::Write;

/// Longest text the agent sends or shows, in characters.
pub const LONGEST: usize = 64;

/// Text from outside (a process name, a variable, a file) as one harmless line of at most
/// [`LONGEST`] characters. Control characters, escape sequences and marks that turn
/// the direction of writing become `_`.
pub fn clean(raw: &[u8]) -> String {
    let raw = raw.trim_ascii();
    // Four bytes are the most that one character needs.
    let part = raw.get(..LONGEST * 4).unwrap_or(raw);
    String::from_utf8_lossy(part).chars().take(LONGEST).map(|c| if is_harmless(c) { c } else { '_' }).collect::<String>().trim().to_owned()
}

fn is_harmless(c: char) -> bool {
    !c.is_control()
        && !matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffd}')
}

/// A decimal number with at most `places` digits after the point, without needless zeros.
/// Not-a-number and infinity, which JSON does not know, become 0.
pub fn number(value: f64, places: u32) -> String {
    let scale = 10_i64.pow(places.min(6));
    let value = if value.is_finite() { value } else { 0.0 };
    let scaled = (value * scale as f64).round() as i64; // a cast from f64 stops at the ends of i64
    let (whole, part) = (scaled.unsigned_abs() / scale.unsigned_abs(), scaled.unsigned_abs() % scale.unsigned_abs());
    let mut out = String::with_capacity(16);
    if scaled < 0 {
        out.push('-');
    }
    let _ = write!(out, "{whole}");
    if part > 0 {
        let _ = write!(out, ".{part:0width$}", width = places.min(6) as usize);
        out.truncate(out.trim_end_matches('0').len());
    }
    out
}

/// `434012160` as `414 MB`.
pub fn bytes(n: u64) -> String {
    let mut value = n as f64;
    let mut unit = "bytes";
    for larger in ["KB", "MB", "GB", "TB"] {
        if value < 1023.5 {
            break;
        }
        value /= 1024.0;
        unit = larger;
    }
    format!("{} {unit}", number(value, u32::from(value < 9.95 && unit != "bytes")))
}

/// Seconds as `45 s`, `12 min`, `1 h 59 min` or `3 days`.
pub fn span(seconds: u64) -> String {
    let (minutes, hours) = (seconds / 60, seconds / 3600);
    match seconds {
        0..100 => format!("{seconds} s"),
        100..6000 => format!("{minutes} min"),
        6000..172_800 if minutes % 60 == 0 => format!("{hours} h"),
        6000..172_800 => format!("{hours} h {} min", minutes % 60),
        _ => format!("{} days", hours / 24),
    }
}

/// Milliseconds as `0.4 ms`, `31 ms` or `2.5 s`.
pub fn milliseconds(ms: f64) -> String {
    if ms >= 1000.0 { format!("{} s", number(ms / 1000.0, 1)) } else { format!("{} ms", number(ms, u32::from(ms < 9.95))) }
}

/// Seconds since 1970 as `2026-12-24 15:03` (UTC).
pub fn date(unix: u64) -> String {
    // Days to a date, after Howard Hinnant's "civil_from_days".
    let (days, rest) = (unix / 86400, unix % 86400);
    let z = days + 719_468;
    let era = z / 146_097;
    let day_of_era = z % 146_097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}", rest / 3600, rest / 60 % 60)
}

/// `1 core`, `2 cores`.
pub fn count(n: f64, one: &str, many: &str) -> String {
    let shown = number(n, 2);
    let word = if shown == "1" { one } else { many };
    format!("{shown} {word}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreign_text_becomes_harmless() {
        assert_eq!(clean(b"python3"), "python3");
        assert_eq!(clean("Žąsis 1".as_bytes()), "Žąsis 1");
        assert_eq!(clean(b"\x1b[31mred\x07\n\0"), "_[31mred___");
        assert_eq!(clean("a\u{202e}b\u{200b}c\u{feff}".as_bytes()), "a_b_c_");
        assert_eq!(clean(b"\xff\xfe"), "__");
        assert_eq!(clean(&[b'x'; 5000]).len(), 64);
        assert_eq!(clean("ą".repeat(5000).as_bytes()).chars().count(), 64);
        assert_eq!(clean(b"  spaces  "), "spaces");
    }

    #[test]
    fn numbers_have_no_needless_digits() {
        for (value, places, text) in [
            (0.0, 2, "0"),
            (41.2, 2, "41.2"),
            (41.0, 2, "41"),
            (0.254, 2, "0.25"),
            (0.25, 3, "0.25"),
            (0.005, 3, "0.005"),
            (99.999, 1, "100"),
            (-1.5, 1, "-1.5"),
            (-0.001, 1, "0"),
            (f64::NAN, 2, "0"),
            (f64::INFINITY, 2, "0"),
            (496_017_408.0, 0, "496017408"),
            (1e30, 0, "9223372036854775807"),
        ] {
            assert_eq!(number(value, places), text, "{value}");
        }
    }

    #[test]
    fn sizes_and_times_read_well() {
        assert_eq!(bytes(0), "0 bytes");
        assert_eq!(bytes(434_012_160), "414 MB");
        assert_eq!(bytes(1 << 30), "1 GB");
        assert_eq!(bytes((1 << 30) - 1), "1 GB");
        assert_eq!(bytes(3_006_477_107), "2.8 GB");
        assert_eq!(bytes(u64::MAX), "16777216 TB");
        assert_eq!([span(5), span(99), span(119), span(7140), span(7200), span(86400 * 31)], ["5 s", "99 s", "1 min", "1 h 59 min", "2 h", "31 days"]);
        assert_eq!([milliseconds(0.42), milliseconds(31.4), milliseconds(2510.0)], ["0.4 ms", "31 ms", "2.5 s"]);
        assert_eq!([count(1.0, "core", "cores"), count(0.25, "core", "cores")], ["1 core", "0.25 cores"]);
    }

    #[test]
    fn dates() {
        assert_eq!(date(0), "1970-01-01 00:00");
        assert_eq!(date(951_782_400), "2000-02-29 00:00");
        assert_eq!(date(1_798_124_679), "2026-12-24 15:04");
        assert_eq!(date(1_800_000_000), "2027-01-15 08:00");
        assert_eq!(date(4_107_542_399), "2100-02-28 23:59");
    }
}
