//! Handler registry keyed by `action_key`. Phase 0: `message_agent` (BE-065); `send_message`
//! is registered by the M6 messaging task by adding one entry to [`REGISTRY`].

use crate::app::AppState;
use crate::domains::channels::space_rules::SpaceFacts;
use aurora_db::repo::action_approvals::ActionApprovalRow;
use sqlx::PgConnection;
use uuid::Uuid;

/// What a handler sees: the row (with its frozen `payload`) and who approved.
pub struct ActionContext<'a> {
    pub approval: &'a ActionApprovalRow,
    pub decided_by: Uuid,
    /// The application state, for a handler that needs the secret vault (P4-UTOK `send_as_me`).
    pub state: &'a AppState,
    /// What [`ActionHandler::prepare`] learnt about the space the action posts into.
    pub space: Option<SpaceFacts>,
}

/// Result of a successful execution.
pub struct ActionOutcome {
    /// Platform-composed line appended to the origin conversation as a `notice`.
    pub line: String,
    /// Queue a system follow-up turn (when the origin turn finished) so the agent learns it.
    pub notify_agent: bool,
}

/// Execution failure: the row becomes `failed` with this (platform-composed) message.
#[derive(Debug)]
pub struct ActionError(pub String);

#[async_trait::async_trait]
pub trait ActionHandler: Send + Sync {
    fn key(&self) -> &'static str;
    /// What the approved action has to ask somebody about before it runs. Called **before** the
    /// approval is locked for execution, because it may wait for a platform; `execute` gets it
    /// as [`ActionContext::space`]. `None` (nothing to ask, or no answer) must make a handler
    /// that needs it refuse.
    async fn prepare(
        &self,
        _state: &AppState,
        _approval: &ActionApprovalRow,
    ) -> Option<SpaceFacts> {
        None
    }
    /// Run the frozen payload inside `tx` (a savepoint: dropped on `Err`).
    async fn execute(
        &self,
        tx: &mut PgConnection,
        ctx: &ActionContext<'_>,
    ) -> Result<ActionOutcome, ActionError>;
}

static REGISTRY: &[&dyn ActionHandler] = &[
    &crate::domains::agent_links::handler::MessageAgent,
    &crate::domains::channels::messaging::SendMessage,
    // (phase 5, P4-UTOK, D-283(b), C-856) a held post as a person; decided by its owner only.
    &crate::domains::user_tokens::send::SendAsMe,
];

/// The handler for `key`, if registered.
pub fn handler(key: &str) -> Option<&'static dyn ActionHandler> {
    REGISTRY.iter().copied().find(|h| h.key() == key)
}

/// Registered keys (tests, diagnostics).
pub fn keys() -> Vec<&'static str> {
    REGISTRY.iter().map(|h| h.key()).collect()
}
