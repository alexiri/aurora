//! Rotated tokens the core has not stored yet, by connection (docs/26 §Rotation).
//!
//! GitLab makes the old token inactive as it rotates, so a new token is the only working one
//! until the core has it. It is therefore kept for the whole host process, not in the open
//! integration: a lost lease, a reconfigured connector or a closed integration keeps it, and the
//! write-back goes on once a replica serves the connection again.

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use tokio::sync::watch;
use uuid::Uuid;

use crate::api::{Token, lock};

/// How a write-back ended: the stored version, or why nothing was stored.
pub type End = Option<Result<u64, String>>;

/// One rotated token on its way to the core.
#[derive(Debug)]
pub struct Pending {
    pub connection: Uuid,
    pub token: Token,
    /// The stored version the rotation replaced.
    pub expected_version: u64,
    pub expires_at: Option<String>,
    /// The expiry of the token that is stored (and, since the rotation, dead).
    pub stored_expiry: String,
    /// The owners were told that the stored token must be replaced.
    pub told: AtomicBool,
    pub end: watch::Sender<End>,
}

#[derive(Debug)]
enum Slot {
    /// A rotation is under way: GitLab may already have made the old token inactive.
    Rotating,
    Waiting(Arc<Pending>),
}

#[derive(Debug)]
pub struct UnsavedTokens {
    slots: Mutex<HashMap<Uuid, Slot>>,
    /// Counts the tokens added, so a waiter learns of one.
    added: watch::Sender<u64>,
}

impl Default for UnsavedTokens {
    fn default() -> Self {
        Self {
            slots: Mutex::default(),
            added: watch::channel(0).0,
        }
    }
}

/// The right to rotate one connection's token; released unless it is filled.
#[derive(Debug)]
pub struct Reservation {
    store: Arc<UnsavedTokens>,
    connection: Uuid,
}

impl Reservation {
    /// Keeps the rotated token until it is stored.
    pub fn fill(self, pending: Pending) {
        lock(&self.store.slots).insert(self.connection, Slot::Waiting(Arc::new(pending)));
        self.store.added.send_modify(|n| *n += 1);
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut slots = lock(&self.store.slots);
        if matches!(slots.get(&self.connection), Some(Slot::Rotating)) {
            slots.remove(&self.connection);
        }
    }
}

impl UnsavedTokens {
    /// `None` while the connection is being rotated or has a token to store.
    pub fn reserve(self: &Arc<Self>, connection: Uuid) -> Option<Reservation> {
        let mut slots = lock(&self.slots);
        if slots.contains_key(&connection) {
            return None;
        }
        slots.insert(connection, Slot::Rotating);
        Some(Reservation {
            store: self.clone(),
            connection,
        })
    }

    pub fn pending(&self, connection: Uuid) -> Option<Arc<Pending>> {
        match lock(&self.slots).get(&connection) {
            Some(Slot::Waiting(p)) => Some(p.clone()),
            _ => None,
        }
    }

    /// A rotation or an unsaved token: nothing else may rotate.
    pub fn busy(&self, connection: Uuid) -> bool {
        lock(&self.slots).contains_key(&connection)
    }

    /// A rotation whose answer has not arrived.
    pub fn rotating(&self, connection: Uuid) -> bool {
        matches!(lock(&self.slots).get(&connection), Some(Slot::Rotating))
    }

    /// The write-back of `pending` ended: with `200`, or with `409`.
    pub fn finish(&self, pending: &Arc<Pending>, end: Result<u64, String>) {
        let mut slots = lock(&self.slots);
        if matches!(slots.get(&pending.connection), Some(Slot::Waiting(p)) if Arc::ptr_eq(p, pending))
        {
            slots.remove(&pending.connection);
        }
        drop(slots);
        pending.end.send_replace(Some(end));
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.added.subscribe()
    }
}

/// A new pending token, with the receiver of its end.
pub fn pending(
    connection: Uuid,
    token: Token,
    expected_version: u64,
    expires_at: Option<String>,
    stored_expiry: String,
) -> (Pending, watch::Receiver<End>) {
    let (end, receiver) = watch::channel(None);
    (
        Pending {
            connection,
            token,
            expected_version,
            expires_at,
            stored_expiry,
            told: AtomicBool::new(false),
            end,
        },
        receiver,
    )
}
