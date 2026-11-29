//! Small things every connector that holds platform tokens needs: a token that is never shown,
//! a lock that survives a poisoned mutex, and a comparison that does not say where two secrets
//! differ.

use std::sync::{Arc, Mutex};

use aurora_core::Secret;

/// A lock whose poisoning (a panic elsewhere while holding it) is ignored.
pub fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A platform token: never shown, never logged.
#[derive(Clone)]
pub struct Token(Arc<Secret<String>>);

impl Token {
    pub fn new(value: impl Into<String>) -> Self {
        Self(Arc::new(Secret::new(value.into())))
    }

    pub fn expose(&self) -> &str {
        self.0.expose()
    }
}

impl PartialEq for Token {
    fn eq(&self, other: &Self) -> bool {
        self.expose() == other.expose()
    }
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token([redacted])")
    }
}

/// Equality that does not say where two secrets differ.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut differs = u8::from(a.len() != b.len());
    for (i, x) in a.iter().enumerate() {
        differs |= x ^ b.get(i).copied().unwrap_or(0);
    }
    differs == 0
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_redacted() {
        let t = Token::new("pat-canary");
        assert!(!format!("{t:?}").contains("canary"));
    }

    #[test]
    fn secrets_compare_whole() {
        assert!(constant_time_eq(b"abc", b"abc"));
        for other in [&b"abd"[..], b"ab", b"abcd", b""] {
            assert!(!constant_time_eq(b"abc", other));
        }
    }
}
