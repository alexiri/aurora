//! Rotated tokens the core has not stored yet, by connection (docs/26 §Rotation).
//!
//! GitLab makes the old token inactive as it rotates, so a new token is the only working one
//! until the core has it. The SDK keeps it for the whole host process, not in the open
//! integration: a lost lease, a reconfigured connector or a closed integration keeps it, and the
//! write-back goes on once a replica serves the connection again.

use std::sync::atomic::AtomicBool;

pub use aurora_connector_sdk::unsaved::End;
use aurora_connector_sdk::unsaved::Unsaved;
use tokio::sync::watch;
use uuid::Uuid;

use crate::api::Token;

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

impl Unsaved for Pending {
    fn connection(&self) -> Uuid {
        self.connection
    }

    fn ended(&self) -> &watch::Sender<End> {
        &self.end
    }
}

/// The host's pending GitLab tokens.
pub type UnsavedTokens = aurora_connector_sdk::unsaved::UnsavedTokens<Pending>;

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
