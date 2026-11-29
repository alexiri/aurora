//! What the connector remembers about a connection's token across every opening of its
//! integration, for the whole host process (docs/27 §Rotation): the id of the token in use,
//! whether creating a successor has been refused, and the old tokens still to be deleted.
//! Keeping it here is what keeps a lost lease from repeating a create or forgetting a delete.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

use aurora_protocol::connector::TokenRenewalReason;
use uuid::Uuid;

use crate::api::{Token, lock};

/// A token to delete in Jira: an old one the new one replaced, or a new one that was not taken.
#[derive(Debug, Clone)]
pub struct Retire {
    pub token_id: u64,
    /// The token to delete it with.
    pub with: Token,
    pub attempts: u32,
    /// When it is tried next.
    pub after: Instant,
}

/// A comment Jira stored with the wrong restriction, still to be deleted.
#[derive(Debug, Clone)]
pub struct Unwanted {
    pub issue: u64,
    pub comment: String,
    pub attempts: u32,
    /// When it is tried next.
    pub after: Instant,
}

#[derive(Debug, Default, Clone)]
struct Entry {
    unwanted: Vec<Unwanted>,
    /// `(the stored version, the id of the token stored at it)`.
    known: Option<(u64, u64)>,
    /// `(the stored version it happened at, why)`: nothing is created until a person stores
    /// another token.
    blocked: Option<(u64, TokenRenewalReason)>,
    /// Creates whose answer never arrived, at the version of `known` or `blocked`.
    unanswered: u32,
    retire: Vec<Retire>,
}

#[derive(Debug, Default)]
pub struct Ledger(Mutex<HashMap<Uuid, Entry>>);

impl Ledger {
    fn with<T>(&self, connection: Uuid, f: impl FnOnce(&mut Entry) -> T) -> T {
        f(lock(&self.0).entry(connection).or_default())
    }

    pub fn known_id(&self, connection: Uuid, version: u64) -> Option<u64> {
        self.with(connection, |e| {
            e.known.filter(|(v, _)| *v == version).map(|(_, id)| id)
        })
    }

    pub fn learn(&self, connection: Uuid, version: u64, id: u64) {
        self.with(connection, |e| e.known = Some((version, id)));
    }

    /// Why nothing is rotated for the token stored at `version`.
    pub fn blocked(&self, connection: Uuid, version: u64) -> Option<TokenRenewalReason> {
        self.with(connection, |e| {
            e.blocked
                .clone()
                .filter(|(v, _)| *v == version)
                .map(|(_, why)| why)
        })
    }

    /// No more creates while the token stored at `version` stays.
    pub fn block(&self, connection: Uuid, version: u64, why: TokenRenewalReason) {
        self.with(connection, |e| e.blocked = Some((version, why)));
    }

    /// The stored version moved on by the connector's own write-back: a block stays.
    pub fn moved(&self, connection: Uuid, from: u64, to: u64) {
        self.with(connection, |e| {
            if let Some((v, _)) = &mut e.blocked
                && *v == from
            {
                *v = to;
            }
        });
    }

    /// Counts a create that was not answered; returns how many in a row.
    pub fn unanswered(&self, connection: Uuid) -> u32 {
        self.with(connection, |e| {
            e.unanswered += 1;
            e.unanswered
        })
    }

    pub fn answered(&self, connection: Uuid) {
        self.with(connection, |e| e.unanswered = 0);
    }

    pub fn retire(&self, connection: Uuid, token_id: u64, with: Token) {
        self.with(connection, |e| {
            e.retire.retain(|r| r.token_id != token_id);
            e.retire.push(Retire {
                token_id,
                with,
                attempts: 0,
                after: Instant::now(),
            });
        });
    }

    /// A comment to delete until it is gone.
    pub fn unwanted(&self, connection: Uuid, issue: u64, comment: &str) {
        self.with(connection, |e| {
            e.unwanted.retain(|u| u.comment != comment);
            e.unwanted.push(Unwanted {
                issue,
                comment: comment.to_owned(),
                attempts: 0,
                after: Instant::now(),
            });
        });
    }

    pub fn unwanted_due(&self, connection: Uuid) -> Vec<Unwanted> {
        let now = Instant::now();
        self.with(connection, |e| {
            e.unwanted
                .iter()
                .filter(|u| u.after <= now)
                .cloned()
                .collect()
        })
    }

    pub fn deleted(&self, connection: Uuid, comment: &str) {
        self.with(connection, |e| e.unwanted.retain(|u| u.comment != comment));
    }

    /// A delete failed; it is tried again after `wait`, doubled with every failure, at most
    /// `longest`.
    pub fn not_deleted(
        &self,
        connection: Uuid,
        comment: &str,
        wait: std::time::Duration,
        longest: std::time::Duration,
    ) {
        self.with(connection, |e| {
            if let Some(u) = e.unwanted.iter_mut().find(|u| u.comment == comment) {
                let delay = wait.saturating_mul(1 << u.attempts.min(16)).min(longest);
                u.attempts = u.attempts.saturating_add(1);
                u.after = Instant::now() + delay;
            }
        });
    }

    /// The deletes due now.
    pub fn due(&self, connection: Uuid) -> Vec<Retire> {
        let now = Instant::now();
        self.with(connection, |e| {
            e.retire
                .iter()
                .filter(|r| r.after <= now)
                .cloned()
                .collect()
        })
    }

    /// When the next delete is due.
    pub fn next_due(&self, connection: Uuid) -> Option<Instant> {
        self.with(connection, |e| e.retire.iter().map(|r| r.after).min())
    }

    pub fn retired(&self, connection: Uuid, token_id: u64) {
        self.with(connection, |e| e.retire.retain(|r| r.token_id != token_id));
    }

    /// A delete failed; it is tried again at `after`. Returns how often it has failed.
    pub fn retire_failed(&self, connection: Uuid, token_id: u64, after: Instant) -> u32 {
        self.with(connection, |e| {
            let Some(r) = e.retire.iter_mut().find(|r| r.token_id == token_id) else {
                return 0;
            };
            r.attempts += 1;
            r.after = after;
            r.attempts
        })
    }
}
