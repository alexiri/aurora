//! What the core knows about a space (docs/13 §5.15 *Member counts*, C-1226): the member
//! counts it saw lately, the correlated `space.info` for one it does not hold, and keeping a
//! rule entry's stored kind as the platform now says it.
//!
//! What comes **in** is decided on the count its own event carries ([`SpaceFacts::of`]), never
//! on this cache: a connector that stops sending counts closes the space at once. Bindings and
//! outbound messages read the cache ([`known`]). In process, per API replica.

use super::space_rules::SpaceFacts;
use crate::app::AppState;
use crate::domains::connectors::ops::{self, CORRELATED_WAIT, CorrelatedError, NewOp};
use aurora_core::limits::CHANNEL_SPACE_COUNT_TTL;
use aurora_core::sanitize;
use aurora_db::DbError;
use aurora_db::repo::channel_inbox::InboxRow;
use aurora_db::repo::channel_space_rules as rules;
use aurora_protocol::connector::{Space, SpaceInfoOp, SpaceInfoResult, SpaceKind};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;
use uuid::Uuid;

/// Most counts kept; past it the expired ones go, and if none has expired, all of them.
const MAX_ENTRIES: usize = 10_000;

/// (integration, space).
type Key = (Uuid, String);

/// The member counts seen lately, with the kind of the space each belongs to.
#[derive(Default)]
pub struct SpaceCounts {
    entries: Mutex<HashMap<Key, (Instant, SpaceKind, u32)>>,
}

impl SpaceCounts {
    /// Keeps `space`'s count; `false` when it carries none (nothing is kept or removed).
    pub fn put(&self, integration: Uuid, space: &Space, now: Instant) -> bool {
        let Some(count) = space.member_count else {
            return false;
        };
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let key = (integration, space.reference.clone());
        if entries.len() >= MAX_ENTRIES && !entries.contains_key(&key) {
            entries.retain(|_, (at, _, _)| {
                now.saturating_duration_since(*at) < CHANNEL_SPACE_COUNT_TTL
            });
            if entries.len() >= MAX_ENTRIES {
                entries.clear();
            }
        }
        entries.insert(key, (now, space.kind.clone(), count));
        true
    }

    /// The newest word on a space: its count replaces the kept one, and no count removes it.
    pub fn see(&self, integration: Uuid, space: &Space, now: Instant) {
        if !self.put(integration, space, now) {
            self.entries
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&(integration, space.reference.clone()));
        }
    }

    /// The kind and count still in force at `now`.
    pub fn get(
        &self,
        integration: Uuid,
        space_ref: &str,
        now: Instant,
    ) -> Option<(SpaceKind, u32)> {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let (at, kind, count) = entries.get(&(integration, space_ref.to_owned()))?;
        (now.saturating_duration_since(*at) < CHANNEL_SPACE_COUNT_TTL)
            .then(|| (kind.clone(), *count))
    }
}

impl SpaceFacts {
    /// What a space as the connector sent it says.
    #[must_use]
    pub fn of(space: &Space, open_spaces: bool) -> Self {
        Self {
            space_ref: space.reference.clone(),
            kind: space.kind.clone(),
            member_count: space.member_count,
            open_spaces,
        }
    }
}

/// An event's, or a `space.info` answer's, word on a space: the cache takes its count (or
/// forgets the one it had) and the rule entries naming the space take its kind.
pub async fn observe(s: &AppState, integration: Uuid, space: &Space) -> Result<(), DbError> {
    s.channel_space_counts
        .see(integration, space, Instant::now());
    refresh_kind(s, integration, space).await
}

/// The rule entries naming the space take the kind it has now (the stored kind decides who
/// reads an entry's label).
pub async fn refresh_kind(s: &AppState, integration: Uuid, space: &Space) -> Result<(), DbError> {
    let kind = match space.kind {
        // Not a space a list can name.
        SpaceKind::Dm => return Ok(()),
        SpaceKind::Channel => "channel",
        // Whatever is not a public channel hides its label from non-members.
        _ => "private",
    };
    rules::refresh_space(
        &s.pool,
        integration,
        &space.reference,
        kind,
        &sanitize::label(&space.label),
    )
    .await
}

/// [`observe`] for the space of an inbox event. Tried again, an event describes the space as
/// it was: it brings back no count and makes nothing public. It still makes an entry's kind
/// **more** private (a first attempt that failed must not leave a converted channel's label
/// readable).
pub async fn observe_event(
    s: &AppState,
    row: &InboxRow,
    integration: Uuid,
    space: &Space,
) -> Result<(), DbError> {
    if row.attempts <= 1 {
        return observe(s, integration, space).await;
    }
    if space.kind == SpaceKind::Channel {
        return Ok(());
    }
    refresh_kind(s, integration, space).await
}

/// Correlated `space.info`. An answer about another space is no answer.
pub async fn info(
    s: &AppState,
    integration: Uuid,
    space_ref: &str,
    posting: Option<Uuid>,
) -> Result<Space, CorrelatedError> {
    let value = ops::call_correlated(
        s,
        NewOp {
            kind: "space.info".to_owned(),
            connector_id: None,
            integration_id: Some(integration),
            presence_id: None,
            payload: json!(SpaceInfoOp {
                space_ref: space_ref.to_owned(),
                presence_id: posting,
            }),
            dedupe_key: None,
        },
        CORRELATED_WAIT,
    )
    .await?;
    serde_json::from_value::<SpaceInfoResult>(value)
        .ok()
        .map(|r| r.space)
        .filter(|space| space.reference == space_ref)
        .ok_or_else(|| CorrelatedError::Failed {
            code: "invalid".to_owned(),
            message: "The connector returned an invalid result.".to_owned(),
        })
}

/// A space nothing can be said about: taken as a channel of unknown size, which the rules
/// close on a chat platform.
#[must_use]
pub fn unknown(space_ref: &str, open_spaces: bool) -> SpaceFacts {
    SpaceFacts {
        space_ref: space_ref.to_owned(),
        kind: SpaceKind::Channel,
        member_count: None,
        open_spaces,
    }
}

/// What the core can say of a space without asking anybody.
#[must_use]
pub fn cached(
    s: &AppState,
    integration: Uuid,
    space_ref: &str,
    open_spaces: bool,
) -> Option<SpaceFacts> {
    // An issue tracker's projects have no member limit: there is nothing to ask.
    if open_spaces {
        return Some(unknown(space_ref, open_spaces));
    }
    let (kind, count) = s
        .channel_space_counts
        .get(integration, space_ref, Instant::now())?;
    Some(SpaceFacts {
        kind,
        member_count: Some(count),
        ..unknown(space_ref, open_spaces)
    })
}

/// What is known of a space nothing has just described: the cached count, else `space.info`.
/// When the platform cannot say, it is [`unknown`]. The second value is `false` when the
/// connector did not answer at all. No transaction may be open: this waits for the platform.
pub async fn known(
    s: &AppState,
    integration: Uuid,
    space_ref: &str,
    open_spaces: bool,
    // (C-1233) The dedicated presence whose own post this is asked for.
    posting: Option<Uuid>,
) -> Result<(SpaceFacts, bool), DbError> {
    if let Some(facts) = cached(s, integration, space_ref, open_spaces) {
        return Ok((facts, true));
    }
    match info(s, integration, space_ref, posting).await {
        Ok(space) => {
            observe(s, integration, &space).await?;
            Ok((SpaceFacts::of(&space, open_spaces), true))
        }
        Err(e) => {
            let answered = !matches!(e, CorrelatedError::Unavailable);
            Ok((unknown(space_ref, open_spaces), answered))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn space(reference: &str, member_count: Option<u32>) -> Space {
        Space {
            reference: reference.into(),
            kind: SpaceKind::Private,
            label: String::new(),
            member_count,
        }
    }

    #[test]
    fn a_count_lasts_five_minutes_for_its_integration_and_space() {
        let cache = SpaceCounts::default();
        let integ = Uuid::now_v7();
        let at = Instant::now();
        cache.see(integ, &space("C1", Some(7)), at);
        let almost = at + CHANNEL_SPACE_COUNT_TTL - Duration::from_millis(1);
        assert_eq!(
            cache.get(integ, "C1", almost),
            Some((SpaceKind::Private, 7))
        );
        assert_eq!(cache.get(integ, "C1", at + CHANNEL_SPACE_COUNT_TTL), None);
        assert_eq!(cache.get(integ, "C2", at), None);
        assert_eq!(cache.get(Uuid::now_v7(), "C1", at), None);
    }

    #[test]
    fn an_event_without_a_count_forgets_it_and_a_list_without_one_does_not() {
        let cache = SpaceCounts::default();
        let integ = Uuid::now_v7();
        let at = Instant::now();
        cache.see(integ, &space("C1", Some(7)), at);
        assert!(!cache.put(integ, &space("C1", None), at));
        assert!(cache.get(integ, "C1", at).is_some());
        cache.see(integ, &space("C1", None), at);
        assert_eq!(cache.get(integ, "C1", at), None);
    }

    #[test]
    fn the_cache_does_not_grow_without_bound() {
        let cache = SpaceCounts::default();
        let integ = Uuid::now_v7();
        let at = Instant::now();
        for n in 0..=MAX_ENTRIES {
            cache.see(integ, &space(&n.to_string(), Some(1)), at);
        }
        let kept = cache
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        assert!(kept <= MAX_ENTRIES, "{kept}");
    }
}
