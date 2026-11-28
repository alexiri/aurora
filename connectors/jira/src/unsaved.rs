//! New tokens the core has not stored yet, by connection (docs/27 §Rotation). The old token
//! stays valid until the new one is stored, so the connector goes on using the stored one; the
//! SDK keeps the new one for the whole host process so the write-back goes on after a lost
//! lease.

use std::sync::atomic::AtomicBool;

pub use aurora_connector_sdk::unsaved::End;
use aurora_connector_sdk::unsaved::Unsaved;
use tokio::sync::watch;
use uuid::Uuid;

use crate::api::Token;

/// One new token on its way to the core.
#[derive(Debug)]
pub struct Pending {
    pub connection: Uuid,
    pub token: Token,
    /// Jira's ids of the new token and of the one it replaces.
    pub new_id: u64,
    pub old_id: u64,
    /// The stored version the new token replaces.
    pub expected_version: u64,
    /// When the new token expires.
    pub expires_at: Option<String>,
    /// When the stored one does.
    pub stored_expiry: String,
    /// The owners were told that the new token cannot be stored.
    pub told: AtomicBool,
    pub end: watch::Sender<End>,
}

impl Unsaved for Pending {
    fn connection(&self) -> Uuid {
        self.connection
    }

    fn ended(&self) -> &watch::Sender<End> {
        &self.end
    }
}

/// The host's pending Jira tokens.
pub type UnsavedTokens = aurora_connector_sdk::unsaved::UnsavedTokens<Pending>;
