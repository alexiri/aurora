//! Channel member counts (docs/20 §Member counts; C-1226): a short-lived cache per channel of
//! what `GET /channels/{id}/stats` answered. The core closes a channel whose count it is not
//! told, so a failure is remembered only briefly, and is logged at most once per channel per
//! [`COUNT_TTL`].

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How long a count is reused: a channel that grows past a limit is reported as grown within
/// this time.
pub const COUNT_TTL: Duration = Duration::from_secs(300);
/// How long a failed read is reused, so a flood of posts cannot repeat a failing call.
pub const FAILURE_TTL: Duration = Duration::from_secs(30);
/// Most channels remembered; past it the expired ones go, and if none has expired, all of them.
pub const CACHE_MAX: usize = 10_000;

#[derive(Debug, Clone, Copy)]
struct Entry {
    at: Instant,
    count: Option<u32>,
}

#[derive(Debug, Default)]
pub struct Counts {
    entries: HashMap<String, Entry>,
    /// When each channel's failure was last logged.
    warned: HashMap<String, Instant>,
}

fn within(at: Instant, ttl: Duration, now: Instant) -> bool {
    now.saturating_duration_since(at) < ttl
}

fn make_room<V>(map: &mut HashMap<String, V>, key: &str, live: impl Fn(&V) -> bool) {
    if map.len() >= CACHE_MAX && !map.contains_key(key) {
        map.retain(|_, v| live(v));
        if map.len() >= CACHE_MAX {
            map.clear();
        }
    }
}

impl Counts {
    /// What is still in force at `now`: `None` when the platform must be asked, `Some(None)`
    /// while a recent failure stands.
    pub fn get(&self, channel: &str, now: Instant) -> Option<Option<u32>> {
        let e = self.entries.get(channel)?;
        let ttl = if e.count.is_some() {
            COUNT_TTL
        } else {
            FAILURE_TTL
        };
        within(e.at, ttl, now).then_some(e.count)
    }

    /// Keeps what the platform answered at `now` (`None`: it did not give a count).
    pub fn put(&mut self, channel: &str, count: Option<u32>, now: Instant) {
        make_room(&mut self.entries, channel, |e| within(e.at, COUNT_TTL, now));
        self.entries
            .insert(channel.to_owned(), Entry { at: now, count });
    }

    /// Whether a failure for this channel should be logged now; records it when `true`.
    pub fn warn_due(&mut self, channel: &str, now: Instant) -> bool {
        if self
            .warned
            .get(channel)
            .is_some_and(|at| within(*at, COUNT_TTL, now))
        {
            return false;
        }
        make_room(&mut self.warned, channel, |at| within(*at, COUNT_TTL, now));
        self.warned.insert(channel.to_owned(), now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn a_count_lasts_five_minutes_and_a_failure_thirty_seconds() {
        let mut c = Counts::default();
        let t = Instant::now();
        assert_eq!(c.get("a", t), None);
        c.put("a", Some(7), t);
        c.put("b", None, t);
        assert_eq!(c.get("a", t + COUNT_TTL - MS), Some(Some(7)));
        assert_eq!(c.get("a", t + COUNT_TTL), None);
        assert_eq!(c.get("b", t + FAILURE_TTL - MS), Some(None));
        assert_eq!(c.get("b", t + FAILURE_TTL), None);
        assert_eq!(c.get("other", t), None);
    }

    #[test]
    fn a_failing_channel_is_logged_once_per_five_minutes() {
        let mut c = Counts::default();
        let t = Instant::now();
        assert!(c.warn_due("a", t));
        assert!(!c.warn_due("a", t + COUNT_TTL - MS));
        assert!(c.warn_due("b", t), "another channel has its own line");
        assert!(c.warn_due("a", t + COUNT_TTL));
    }

    #[test]
    fn the_cache_does_not_grow_without_bound() {
        let mut c = Counts::default();
        let t = Instant::now();
        for i in 0..=CACHE_MAX + 5 {
            c.put(&i.to_string(), Some(1), t);
            assert!(c.warn_due(&i.to_string(), t));
        }
        assert!(c.entries.len() <= CACHE_MAX && c.warned.len() <= CACHE_MAX);
    }
}
