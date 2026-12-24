//! Last words: notices that memory is about to run out, while there is still time to say so.
//!
//! Some providers take the whole sandbox away when its memory is full, and some kernels are told to kill everything
//! in a container at once. Nobody inside can report that afterwards. So the agent looks at the memory more often than
//! it reports, and tells at once when it gets high, or when it grows so fast that it will be full in a moment. No clock
//! and no files here: the caller brings both.

use std::time::Duration;

/// From this share of the limit on it is told, once.
const HIGH: f64 = 0.9;
/// Below this it may be told again.
const LOW: f64 = 0.8;
/// It is told earlier if it would be full in so many seconds at the pace it grows. That is what one report needs, on a
/// slow connection too.
const AHEAD: f64 = 3.0;
/// But not below this share. Many programs start with a jump, and most of them stop long before the end.
const HALF: f64 = 0.5;
/// And not again before this time: a program that takes memory and gives it back all the time is one piece of news.
const AGAIN: Duration = Duration::from_secs(60);
/// Two looks closer to each other than this tell nothing about the pace.
const TOO_CLOSE: f64 = 0.1;
/// Longest pause between two looks. One costs about 20 microseconds, waking up included.
const SLOWEST: f64 = 5.0;
/// Shortest pause as long as nothing grows, however little is left.
const CALM: f64 = 1.0;
/// Shortest pause of all.
const QUICKEST: f64 = 0.25;
/// What does not grow now may begin to. A program that fills the whole memory in so many seconds should be noticed.
const SUDDEN: f64 = 4.0;

/// Follows the use of memory.
#[derive(Debug, Default)]
pub struct Climb {
    limit: u64,
    last: Option<(Duration, u64)>,
    next: Option<Duration>,
    high: bool,
    warned: Option<Duration>,
}

impl Climb {
    /// Takes note of the memory in use. `true` if that is news: it has just become high, or is about to be full.
    pub fn seen(&mut self, now: Duration, used: u64, limit: u64) -> bool {
        if limit == 0 {
            self.lose_sight();
            return false;
        }
        let share = used as f64 / limit as f64;
        let news = self.is_news(now, used, limit);
        if news && share < HIGH {
            self.warned = Some(now);
        }
        self.high = share >= HIGH || (self.high && share >= LOW);
        let grown = self.pace(now, used);
        let left = (HIGH * limit as f64 - used as f64).max(0.0);
        // Half of the time that is left, so that the look after the next one is still in time.
        let pause = if self.high {
            SLOWEST
        } else {
            let calm = (left / limit as f64 * SUDDEN / 2.0).max(CALM);
            let climbing = if grown > 0.0 { (left / grown / 2.0).max(QUICKEST) } else { SLOWEST };
            calm.min(climbing).min(SLOWEST)
        };
        (self.limit, self.last, self.next) = (limit, Some((now, used)), Some(now + Duration::from_secs_f64(pause)));
        news
    }

    /// Bytes more every second since the last look.
    fn pace(&self, now: Duration, used: u64) -> f64 {
        self.last.map_or(0.0, |(at, before)| {
            let past = now.saturating_sub(at).as_secs_f64();
            if past >= TOO_CLOSE { used.saturating_sub(before) as f64 / past } else { 0.0 }
        })
    }

    fn is_news(&self, now: Duration, used: u64, limit: u64) -> bool {
        let (used_f, limit_f) = (used as f64, limit as f64);
        if self.high || limit == 0 || used_f < HALF * limit_f {
            return false;
        }
        let soon_full = || limit_f - used_f <= AHEAD * self.pace(now, used);
        used_f >= HIGH * limit_f || (self.warned.is_none_or(|at| now >= at + AGAIN) && soon_full())
    }

    /// Without a known limit there is nothing to compare with, and nothing to look for.
    pub fn lose_sight(&mut self) {
        *self = Self { high: self.high, warned: self.warned, ..Self::default() };
    }

    /// Whether so much memory in use would be news.
    pub fn would_tell(&self, now: Duration, used: u64) -> bool {
        self.is_news(now, used, self.limit)
    }

    /// When to look again. `None` if there is no reason to.
    pub fn next(&self) -> Option<Duration> {
        self.next
    }

    /// The limit it was told last.
    pub fn limit(&self) -> u64 {
        self.limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    fn at(seconds: f64) -> Duration {
        Duration::from_secs_f64(seconds)
    }

    fn pause(climb: &Climb, now: f64) -> f64 {
        (climb.next().unwrap().as_secs_f64() - now).clamp(0.0, 1e9)
    }

    #[test]
    fn told_once_until_it_was_low_again() {
        let mut climb = Climb::default();
        let steps = [
            (50, false),
            (89, false),
            (90, true),
            (97, false),
            (100, false),
            (85, false),
            (91, false),
            (80, false),
            (95, false),
            (79, false),
            (89, false),
            (90, true),
            (120, false),
        ];
        for (i, (percent, crossed)) in steps.into_iter().enumerate() {
            assert_eq!(climb.seen(at(100.0 * i as f64), percent * MB, 100 * MB), crossed, "step {i}, {percent} %");
        }
    }

    #[test]
    fn nothing_without_a_limit() {
        let mut climb = Climb::default();
        assert_eq!(climb.next(), None);
        assert!(!climb.seen(at(1.0), 500 * MB, 0));
        assert!(climb.next().is_none() && !climb.would_tell(at(1.5), 1 << 40));
        // It was high, the limit is out of sight for a moment: that is no reason to tell it again.
        assert!(climb.seen(at(2.0), 95, 100));
        climb.lose_sight();
        assert_eq!(climb.next(), None);
        assert!(!climb.seen(at(3.0), 95, 100));
    }

    #[test]
    fn looks_seldom_when_calm_and_often_when_it_matters() {
        let mut climb = Climb::default();
        let mut pauses = Vec::new();
        for (i, percent) in [10, 10, 60, 60, 60, 80, 80, 88, 88, 89, 89].into_iter().enumerate() {
            let now = 100.0 * i as f64; // so slow that the growth does not matter
            climb.seen(at(now), percent * MB, 100 * MB);
            pauses.push((pause(&climb, now) * 100.0).round() / 100.0);
        }
        assert_eq!(pauses, [1.6, 1.6, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0]);
        // High already: there is nothing new to say, only to see when it is low again.
        climb.seen(at(2000.0), 95 * MB, 100 * MB);
        assert_eq!(pause(&climb, 2000.0), 5.0);
        // Freed memory, or two looks at the same moment, are not growth.
        climb.seen(at(2001.0), 10 * MB, 100 * MB);
        climb.seen(at(2001.0), 50 * MB, 100 * MB);
        assert!((pause(&climb, 2001.0) - 1.0).abs() < 1e-6);
    }

    /// A program that grows evenly: from which percentage is it told, and after how many looks?
    fn grow(limit: u64, per_second: u64, reports: f64) -> (f64, u32) {
        let mut climb = Climb::default();
        let (mut now, mut looks, mut next_report) = (0.0, 0, reports);
        loop {
            let used = (per_second as f64 * now) as u64;
            looks += 1;
            if climb.seen(at(now), used, limit) {
                return (100.0 * used as f64 / limit as f64, looks);
            }
            now = climb.next().unwrap().as_secs_f64().min(next_report);
            if now >= next_report {
                next_report += reports;
            }
            assert!(used < 2 * limit, "never told");
        }
    }

    /// Calm at 5 %, then something fills the rest evenly in `seconds`, beginning `after` a look. When is it told,
    /// in seconds before the end? `None`: too late.
    fn warning(seconds: f64, after: f64) -> Option<f64> {
        let limit = 256.0 * MB as f64;
        let mut climb = Climb::default();
        let start = 30.0 + after;
        let mut now = 30.0;
        while now < start + seconds {
            let grown = ((now - start) / seconds).max(0.0);
            if climb.seen(at(now), ((0.05 + 0.95 * grown) * limit) as u64, limit as u64) {
                return Some(start + seconds - now);
            }
            now = climb.next().unwrap().as_secs_f64();
        }
        None
    }

    #[test]
    fn warns_before_a_fast_one_is_full() {
        for step in 0..18 {
            let after = f64::from(step) / 10.0;
            for seconds in [3.0, 4.0, 6.5, 8.0, 12.0, 30.0] {
                let left = warning(seconds, after).unwrap_or_else(|| panic!("full after {seconds} s, {after} s after a look: never told"));
                assert!(left >= seconds.min(5.0) / 6.0, "full after {seconds} s, {after} s after a look: told only {left} s before");
                assert!(left <= AHEAD.max(seconds / 9.0) + 0.1, "full after {seconds} s: told {left} s before, too early to mean anything");
            }
        }
    }

    #[test]
    fn a_jump_is_not_a_climb() {
        // To 60 % at once, and there it stays.
        let mut climb = Climb::default();
        assert!(!climb.seen(at(0.0), 5 * MB, 100 * MB));
        assert!(!climb.seen(at(1.0), 30 * MB, 100 * MB), "fast, but far from full");
        assert!(climb.seen(at(2.0), 60 * MB, 100 * MB), "full in 1.3 s");
        assert!(!climb.seen(at(3.0), 60 * MB, 100 * MB));
        // Up and down like a garbage collector does: told once a minute, not every time.
        let mut told = 0;
        for i in 0..240_u32 {
            let used = if i % 2 == 0 { 40 } else { 75 };
            told += u32::from(climb.seen(at(4.0 + f64::from(i)), used * MB, 100 * MB));
        }
        assert!((3..=4).contains(&told), "told {told} times in four minutes");
        // Told early does not mean that it is not told when it is really high.
        assert!(climb.seen(at(245.0), 95 * MB, 100 * MB));
    }

    #[test]
    fn two_looks_at_once_tell_no_pace() {
        let mut climb = Climb::default();
        climb.seen(at(1.0), 50 * MB, 100 * MB);
        assert!(!climb.would_tell(at(1.01), 60 * MB) && !climb.seen(at(1.01), 60 * MB, 100 * MB));
    }

    #[test]
    fn in_time() {
        // The case that this is made for: 512 MB, 9 MB more every second, a report every 15 seconds.
        let (told, looks) = grow(512 * MB, 9 * MB, 15.0);
        assert!(told < 91.0 && looks < 60, "told at {told} % after {looks} looks");
        for seconds in [8, 20, 60, 600] {
            let (told, looks) = grow(1024 * MB, 1024 * MB / seconds, 15.0);
            assert!(told < 95.0, "full after {seconds} s: told at {told} % after {looks} looks");
        }
        // A leak that takes hours costs next to nothing.
        let (told, looks) = grow(1024 * MB, 1024 * MB / 36_000, 15.0);
        assert!(told < 90.1 && looks < 36_500, "told at {told} % after {looks} looks");
    }
}
