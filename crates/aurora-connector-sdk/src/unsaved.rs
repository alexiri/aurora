//! Rotated tokens the core has not stored yet, by connection.
//!
//! A connector that renewed a platform token holds the only copy of the new one until the core
//! has stored it. It is therefore kept for the whole host process, not in the open integration: a
//! lost lease, a reconfigured connector or a closed integration keeps it, and the write-back goes
//! on once a replica serves the connection again. What else a connector must remember about a
//! pending token is its own: the item implements [`Unsaved`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::watch;
use uuid::Uuid;

use crate::secret::lock;

/// How a write-back ended: the stored version, or why nothing was stored.
pub type End = Option<Result<u64, String>>;

/// One rotated token on its way to the core.
pub trait Unsaved: Send + Sync + std::fmt::Debug {
    fn connection(&self) -> Uuid;
    /// Told how the write-back ended.
    fn ended(&self) -> &watch::Sender<End>;
}

#[derive(Debug)]
enum Slot<P> {
    /// A rotation is under way: the platform may already have changed.
    Rotating,
    Waiting(Arc<P>),
}

/// The pending tokens of one host process.
#[derive(Debug)]
pub struct UnsavedTokens<P> {
    slots: Mutex<HashMap<Uuid, Slot<P>>>,
    /// Counts the tokens added, so a waiter learns of one.
    added: watch::Sender<u64>,
}

impl<P> Default for UnsavedTokens<P> {
    fn default() -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
            added: watch::channel(0).0,
        }
    }
}

/// The right to rotate one connection's token; released unless it is filled.
#[derive(Debug)]
pub struct Reservation<P: Unsaved> {
    store: Arc<UnsavedTokens<P>>,
    connection: Uuid,
}

impl<P: Unsaved> Reservation<P> {
    /// Keeps the rotated token until it is stored.
    pub fn fill(self, pending: P) {
        lock(&self.store.slots).insert(self.connection, Slot::Waiting(Arc::new(pending)));
        self.store.added.send_modify(|n| *n += 1);
    }
}

impl<P: Unsaved> Drop for Reservation<P> {
    fn drop(&mut self) {
        let mut slots = lock(&self.store.slots);
        if matches!(slots.get(&self.connection), Some(Slot::Rotating)) {
            slots.remove(&self.connection);
        }
    }
}

impl<P: Unsaved> UnsavedTokens<P> {
    /// `None` while the connection is being rotated or has a token to store.
    pub fn reserve(self: &Arc<Self>, connection: Uuid) -> Option<Reservation<P>> {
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

    pub fn pending(&self, connection: Uuid) -> Option<Arc<P>> {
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

    /// The write-back of `pending` ended: stored, or not.
    pub fn finish(&self, pending: &Arc<P>, end: Result<u64, String>) {
        let mut slots = lock(&self.slots);
        if matches!(slots.get(&pending.connection()), Some(Slot::Waiting(p)) if Arc::ptr_eq(p, pending))
        {
            slots.remove(&pending.connection());
        }
        drop(slots);
        pending.ended().send_replace(Some(end));
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.added.subscribe()
    }
}
