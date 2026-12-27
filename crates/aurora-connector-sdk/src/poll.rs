//! Pacing for a connector that polls its platform: when the next turn is, what a request
//! budget does to the interval, and the report of it.

use std::sync::Arc;
use std::time::Duration;

use aurora_protocol::connector::{PollReport, PollState, PresenceReport};
use serde_json::Value;
use tokio::sync::Notify;
use tokio::time::Instant;
use uuid::Uuid;

use crate::client::CoreClient;

/// A number from a configuration form (a JSON number or its text), kept within `min..=max`.
pub fn number(config: &Value, name: &str, default: i64, min: i64, max: i64) -> i64 {
    config
        .get(name)
        .and_then(|v| v.as_i64().or_else(|| v.as_str()?.trim().parse().ok()))
        .unwrap_or(default)
        .clamp(min, max)
}

/// When the next poll is: after `wait`, which a doorbell may shorten, but never below `floor`
/// (what a rate limit asked for, or a slowed presence's interval).
#[derive(Debug, Clone, Copy)]
pub struct Next {
    pub wait: Duration,
    pub floor: Duration,
}

impl Next {
    /// An ordinary wait: a ring may bring the poll forward (as far as the doorbell gap).
    pub fn after(wait: Duration) -> Self {
        Self {
            wait,
            floor: Duration::ZERO,
        }
    }

    /// A wait no ring shortens.
    pub fn held(wait: Duration) -> Self {
        Self { wait, floor: wait }
    }
}

/// Waits for the turn `next` names. While `blocked`, only a change is waited for; a ring
/// brings the turn forward, at least `gap` after the `last` one.
pub async fn wait_turn(
    next: Next,
    last: Option<Instant>,
    gap: Duration,
    ring: &Notify,
    changed: &Notify,
    blocked: impl Fn() -> bool,
) {
    let planned = Instant::now();
    let due = planned + next.wait;
    loop {
        if blocked() {
            changed.notified().await;
            continue;
        }
        tokio::select! {
            () = tokio::time::sleep_until(due) => break,
            () = ring.notified() => {
                // Sooner, but never more often than the gap, and never before the floor.
                let gap = last.map_or(planned, |at| at + gap);
                let earliest = gap.max(planned + next.floor);
                tokio::time::sleep_until(earliest.min(due)).await;
                break;
            }
            () = changed.notified() => {}
        }
    }
}

/// The budget: `over` it the interval doubles (at most `max`), else it is `base` again.
/// Returns the interval, and the state to report when this changed it.
pub fn pace_step(
    slowed: &mut Option<Duration>,
    over: bool,
    base: Duration,
    max: Duration,
) -> (Duration, Option<PollState>) {
    if over {
        let was = slowed.unwrap_or(base);
        let next = (was * 2).min(max.max(base));
        let first = slowed.is_none();
        *slowed = Some(next);
        (next, (first || next != was).then_some(PollState::Slowed))
    } else {
        (base, slowed.take().map(|_| PollState::Normal))
    }
}

/// Tells the core a presence's polling state; without a core there is nobody to tell.
pub async fn report_poll(
    core: Option<Arc<CoreClient>>,
    presence: Uuid,
    state: PollState,
    interval: Duration,
) {
    let Some(core) = core else {
        return;
    };
    let report = PresenceReport {
        presence_id: presence,
        token: None,
        poll: Some(PollReport {
            state,
            interval_secs: u32::try_from(interval.as_secs()).unwrap_or(u32::MAX),
        }),
    };
    if let Err(e) = core.presence_report(&report).await {
        tracing::warn!(error = %e, "the poll report was not taken");
    }
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn the_interval_doubles_caps_restores_and_reports_changes_only() {
        let (base, max) = (Duration::from_secs(30), Duration::from_secs(100));
        let mut slowed = None;
        let mut step = |over| {
            let (wait, state) = pace_step(&mut slowed, over, base, max);
            (wait.as_secs(), state)
        };
        assert_eq!(step(false), (30, None));
        assert_eq!(step(true), (60, Some(PollState::Slowed)));
        assert_eq!(step(true), (100, Some(PollState::Slowed)));
        assert_eq!(step(true), (100, None));
        assert_eq!(step(false), (30, Some(PollState::Normal)));
        assert_eq!(step(false), (30, None));
    }

    #[test]
    fn a_first_slowing_is_reported_even_at_the_cap() {
        let base = Duration::from_secs(30);
        let mut slowed = None;
        let (wait, state) = pace_step(&mut slowed, true, base, Duration::from_secs(10));
        assert_eq!((wait, state), (base, Some(PollState::Slowed)));
    }
}
