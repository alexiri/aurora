//! The platform's answer to "is this person in this private channel", kept for a short while so
//! that reading a rule list again does not ask the platform again. It decides only whether a
//! reader sees a channel's **label** (docs/13 §5.15 *Who sees what*): choosing a channel for an
//! entry or a binding always asks. In process, per API replica; a membership that changes shows
//! within `CHANNEL_LABEL_CHECK_TTL`.

use aurora_core::limits::CHANNEL_LABEL_CHECK_TTL;
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;
use uuid::Uuid;

/// Most answers kept; past it the expired ones go, and if none has expired, all of them.
const MAX_ENTRIES: usize = 10_000;

/// (integration, space, user).
type Key = (Uuid, String, Uuid);

#[derive(Default)]
pub struct LabelMembership {
    answers: Mutex<HashMap<Key, (Instant, bool)>>,
}

impl LabelMembership {
    /// The answer still in force at `now`, if any.
    pub fn get(
        &self,
        integration: Uuid,
        space_ref: &str,
        user: Uuid,
        now: Instant,
    ) -> Option<bool> {
        let answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        let (at, member) = answers.get(&(integration, space_ref.to_owned(), user))?;
        (now.saturating_duration_since(*at) < CHANNEL_LABEL_CHECK_TTL).then_some(*member)
    }

    /// Keeps an answer the platform gave at `now`. A question it did not answer is never kept.
    pub fn put(&self, integration: Uuid, space_ref: &str, user: Uuid, member: bool, now: Instant) {
        let mut answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        if answers.len() >= MAX_ENTRIES {
            answers
                .retain(|_, (at, _)| now.saturating_duration_since(*at) < CHANNEL_LABEL_CHECK_TTL);
            if answers.len() >= MAX_ENTRIES {
                answers.clear();
            }
        }
        answers.insert((integration, space_ref.to_owned(), user), (now, member));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn an_answer_is_for_one_integration_space_and_person_until_it_expires() {
        let cache = LabelMembership::default();
        let (integ, user) = (Uuid::now_v7(), Uuid::now_v7());
        let at = Instant::now();
        cache.put(integ, "P1", user, true, at);
        let almost = at + CHANNEL_LABEL_CHECK_TTL - Duration::from_millis(1);
        assert_eq!(cache.get(integ, "P1", user, almost), Some(true));
        assert_eq!(
            cache.get(integ, "P1", user, at + CHANNEL_LABEL_CHECK_TTL),
            None
        );
        assert_eq!(cache.get(integ, "P2", user, at), None);
        assert_eq!(cache.get(integ, "P1", Uuid::now_v7(), at), None);
        assert_eq!(cache.get(Uuid::now_v7(), "P1", user, at), None);
        cache.put(integ, "P1", user, false, at);
        assert_eq!(cache.get(integ, "P1", user, at), Some(false));
    }

    #[test]
    fn the_cache_does_not_grow_without_bound() {
        let cache = LabelMembership::default();
        let integ = Uuid::now_v7();
        let at = Instant::now();
        for n in 0..=MAX_ENTRIES {
            cache.put(integ, &n.to_string(), integ, true, at);
        }
        let kept = cache
            .answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        assert!(kept <= MAX_ENTRIES, "{kept}");
    }
}
