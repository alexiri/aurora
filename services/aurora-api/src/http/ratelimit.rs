//! In-memory token buckets keyed `(bucket name, key)` (docs/04 §Rate limits (auth)).
//! Per API replica; the key is a client IP or a lower-cased email.

use aurora_core::ApiError;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
pub struct Quota {
    pub capacity: u32,
    pub per: Duration,
}

/// The `04` quotas (phase 1, RFE-004: `OIDC_AUTH_RATE`, 20 / min / IP for each of OIDC `start`
/// and `callback`; there is no password sign-in to limit).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bucket {
    OidcStartIp,
    OidcCallbackIp,
    /// (P6-FRIC-1A, C-1193) An agent's `friction_report` targets that did not resolve.
    FrictionUnknownTarget,
}

impl Bucket {
    pub const fn name(self) -> &'static str {
        match self {
            Self::OidcStartIp => "oidc_start_ip",
            Self::OidcCallbackIp => "oidc_callback_ip",
            Self::FrictionUnknownTarget => "friction_unknown_target",
        }
    }
    pub const fn quota(self) -> Quota {
        match self {
            Self::OidcStartIp | Self::OidcCallbackIp => Quota {
                capacity: 20,
                per: Duration::from_secs(60),
            },
            Self::FrictionUnknownTarget => Quota {
                capacity: aurora_core::limits::FRICTION_UNKNOWN_TARGETS_MAX,
                per: aurora_core::limits::FRICTION_UNKNOWN_TARGETS_WINDOW,
            },
        }
    }
}

struct State {
    tokens: f64,
    last: Instant,
}

const PRUNE_AT: usize = 10_000;

#[derive(Default)]
pub struct RateLimiter {
    buckets: Mutex<HashMap<(&'static str, String), State>>,
}

impl RateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Consume one token from a standard bucket.
    pub fn check(&self, bucket: Bucket, key: &str) -> Result<(), ApiError> {
        self.check_quota(bucket.name(), key, bucket.quota())
    }

    /// Give back the token a shared-store refusal (or a `closed` 503) did not use (P4-CNT).
    pub fn refund(&self, bucket: Bucket, key: &str) {
        let cap = f64::from(bucket.quota().capacity);
        let mut map = self.buckets.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(s) = map.get_mut(&(bucket.name(), key.to_owned())) {
            s.tokens = (s.tokens + 1.0).min(cap);
        }
    }

    /// Consume one token with an explicit quota; 429 + `Retry-After` when empty.
    pub fn check_quota(&self, name: &'static str, key: &str, q: Quota) -> Result<(), ApiError> {
        let now = Instant::now();
        let cap = f64::from(q.capacity);
        let rate = cap / q.per.as_secs_f64();
        let mut map = self.buckets.lock().unwrap_or_else(|p| p.into_inner());
        if map.len() > PRUNE_AT {
            map.retain(|_, s| s.tokens + now.duration_since(s.last).as_secs_f64() * rate < cap);
        }
        let s = map.entry((name, key.to_owned())).or_insert(State {
            tokens: cap,
            last: now,
        });
        s.tokens = (s.tokens + now.duration_since(s.last).as_secs_f64() * rate).min(cap);
        s.last = now;
        if s.tokens >= 1.0 {
            s.tokens -= 1.0;
            Ok(())
        } else {
            let wait = ((1.0 - s.tokens) / rate).ceil().max(1.0) as u64;
            Err(ApiError::rate_limited(
                wait,
                "Too many requests. Try again later.",
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exhausts_and_isolates_keys() {
        let rl = RateLimiter::new();
        let q = Quota {
            capacity: 2,
            per: Duration::from_secs(60),
        };
        assert!(rl.check_quota("t", "a", q).is_ok());
        assert!(rl.check_quota("t", "a", q).is_ok());
        let e = rl.check_quota("t", "a", q).unwrap_err();
        assert_eq!(e.status(), 429);
        assert!(e.retry_after_secs().unwrap() >= 1);
        assert!(rl.check_quota("t", "b", q).is_ok());
    }
}
