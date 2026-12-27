//! Hosted-agent due-work queries (docs/05 arms 4-8, docs/10 §Turns / §Failure semantics) and the
//! sandbox/turn facts the report handlers need. Claims never lock turn rows before the
//! conversation row (lock order: conversation, then turn); every transition is fenced.

use crate::DbError;
use crate::repo::sandbox_starts::{self, FinishedStart};
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use uuid::Uuid;

/// Desired home generation: agent + workspace counters, offset by 1 so a fresh boot (applied 0)
/// always syncs once.
const DESIRED: &str = "(a.home_sync_generation + w.home_sync_generation + 1)";

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SandboxFacts {
    pub sandbox_id: Uuid,
    pub agent_id: Uuid,
    pub runner_id: Option<Uuid>,
    pub state: String,
    pub boot_id: Option<Uuid>,
    pub channel_replica_id: Option<Uuid>,
    pub harness_steer: bool,
}

pub async fn sandbox_facts(
    conn: &mut PgConnection,
    sandbox: Uuid,
) -> Result<Option<SandboxFacts>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id AS sandbox_id, agent_id, runner_id, state, boot_id, channel_replica_id,
            coalesce(resource_profile->'harness'->'capabilities' ? 'steer', false) AS harness_steer
         FROM sandboxes WHERE id = $1",
    )
    .bind(sandbox)
    .fetch_optional(conn)
    .await?)
}

/// (FIX-225, C-1155) Whether the agent's sandbox announced the `steer` capability at its last
/// `supervisor.ready`; `None` when no sandbox has announced a harness yet.
pub async fn reported_steer(
    conn: &mut PgConnection,
    agent_id: Uuid,
) -> Result<Option<bool>, DbError> {
    let row: Option<Option<bool>> = sqlx::query_scalar(
        "SELECT CASE WHEN resource_profile->'harness'->'capabilities' IS NULL THEN NULL
                     ELSE coalesce(resource_profile->'harness'->'capabilities' ? 'steer', false) END
         FROM sandboxes WHERE agent_id = $1",
    )
    .bind(agent_id)
    .fetch_optional(conn)
    .await?;
    Ok(row.flatten())
}

/// (P6-MIX-1, C-1208) Whether the agent's current boot reported `capability` in its last `supervisor.ready`
/// (a new boot starts with none until it reports).
pub async fn boot_reports(
    conn: &mut PgConnection,
    agent_id: Uuid,
    capability: &str,
) -> Result<bool, DbError> {
    let has: Option<bool> = sqlx::query_scalar(
        "SELECT coalesce(resource_profile->'harness'->'capabilities' ? $2, false)
         FROM sandboxes WHERE agent_id = $1",
    )
    .bind(agent_id)
    .bind(capability)
    .fetch_optional(conn)
    .await?;
    Ok(has.unwrap_or(false))
}

/// Record the harness announced by `supervisor.ready` (fenced on boot + channel holder). The
/// first one of a boot ends its start: the finished start is returned for the metrics.
pub async fn record_harness(
    conn: &mut PgConnection,
    sandbox: Uuid,
    boot: Uuid,
    replica: Uuid,
    harness: &serde_json::Value,
) -> Result<Option<FinishedStart>, DbError> {
    let applied = sqlx::query(
        // (FIX-025) `ready` ends the start attempt; only now does the failure backoff reset.
        "UPDATE sandboxes SET resource_profile = coalesce(resource_profile, '{}'::jsonb)
                || jsonb_build_object('harness', $4::jsonb),
                start_phase = 'ready', start_failures = 0, updated_at = now()
         WHERE id=$1 AND boot_id=$2 AND channel_replica_id=$3",
    )
    .bind(sandbox)
    .bind(boot)
    .bind(replica)
    .bind(harness)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        > 0;
    if !applied {
        return Ok(None);
    }
    sandbox_starts::finish(conn, boot, sandbox_starts::Outcome::Ready).await
}

/// (FIX-025, D-158, C-582) A queued hosted turn whose sandbox is not ready after the readiness
/// deadline, with everything needed to explain why.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct OverdueTurn {
    pub turn_id: Uuid,
    pub conversation_id: Uuid,
    pub agent_id: Uuid,
    pub sandbox_id: Option<Uuid>,
    pub state: Option<String>,
    pub boot_id: Option<Uuid>,
    pub runner_name: Option<String>,
    /// The sandbox's runner has a live replica.
    pub runner_live: bool,
    /// Any runner has a live replica.
    pub any_runner_live: bool,
    pub bootstrap_used: bool,
    pub channel_held: bool,
    pub harness_ready: bool,
    pub home_synced: bool,
    pub start_phase: Option<String>,
    pub start_detail: Option<String>,
    pub failure_code: Option<String>,
    pub failure_message: Option<String>,
    pub lease_until: Option<chrono::DateTime<chrono::Utc>>,
    pub start_failures: i32,
    pub attempt_secs: Option<f64>,
    /// (D-524) No connected runner may start the sandbox and reach its home.
    pub waiting_for_runner: bool,
}

/// (FIX-025, C-582) Queued hosted turns waiting longer than `secs` (since queued or revived) for
/// a ready sandbox; frozen agents are left to the freeze sweep. No row locks are taken: the caller
/// takes the conversation lock and `lifecycle::fail` is fenced.
pub async fn overdue_turns(
    conn: &mut PgConnection,
    secs: f64,
    online_secs: f64,
    default_harness: &str,
    limit: i64,
) -> Result<Vec<OverdueTurn>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT t.id AS turn_id, t.conversation_id, t.agent_id,
            s.id AS sandbox_id, s.state, s.boot_id, r.name AS runner_name,
            EXISTS (SELECT 1 FROM runner_replicas rr WHERE rr.runner_id = s.runner_id
                AND rr.retired_at IS NULL
                AND rr.last_seen_at > now() - make_interval(secs => $2)) AS runner_live,
            EXISTS (SELECT 1 FROM runner_replicas rr WHERE rr.retired_at IS NULL
                AND rr.last_seen_at > now() - make_interval(secs => $2)) AS any_runner_live,
            coalesce(s.bootstrap_used_at IS NOT NULL, false) AS bootstrap_used,
            coalesce(s.channel_replica_id IS NOT NULL, false) AS channel_held,
            coalesce(s.resource_profile ? 'harness', false) AS harness_ready,
            coalesce(s.home_applied_generation >= {DESIRED}, false) AS home_synced,
            s.start_phase, s.start_detail, s.failure_code, s.failure_message,
            s.lifecycle_lease_until AS lease_until, coalesce(s.start_failures, 0) AS start_failures,
            extract(epoch from now() - s.start_attempt_at)::float8 AS attempt_secs,
            coalesce({waits}, false) AS waiting_for_runner
         FROM turns t JOIN agents a ON a.id = t.agent_id JOIN workspaces w ON w.id = a.workspace_id
           LEFT JOIN sandboxes s ON s.agent_id = t.agent_id
           LEFT JOIN runners r ON r.id = s.runner_id
         WHERE t.role = 'turn' AND t.status = 'queued' AND a.kind = 'hosted'
           AND coalesce(t.revived_at, t.created_at) < now() - make_interval(secs => $1)
           AND NOT {frozen}
         ORDER BY t.created_at LIMIT $3",
        frozen = super::freeze::frozen_agent_sql("t.agent_id"),
        waits = super::sandboxes::waits_for_runner("$2", "$4"),
    )))
    .bind(secs)
    .bind(online_secs)
    .bind(limit)
    .bind(default_harness)
    .fetch_all(conn)
    .await?)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct HomeSyncClaim {
    pub sandbox_id: Uuid,
    pub boot_id: Uuid,
    pub agent_id: Uuid,
    pub generation: i64,
    pub harness_id: Option<String>,
}

/// Arm 5: running sandboxes whose channel this replica holds with desired > applied. The sync is
/// leased (`lifecycle_lease_until`, unused while `running`) and re-sent when the lease lapses.
pub async fn claim_home_syncs(
    conn: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    lease_secs: f64,
    limit: i64,
) -> Result<Vec<HomeSyncClaim>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "WITH cand AS (
           SELECT s.id FROM sandboxes s JOIN agents a ON a.id = s.agent_id
             JOIN workspaces w ON w.id = a.workspace_id
           WHERE s.runner_id = $1 AND s.channel_replica_id = $2 AND s.state = 'running'
             AND s.boot_id IS NOT NULL AND s.home_applied_generation < {DESIRED}
             AND s.resource_profile ? 'harness'
             AND (s.lifecycle_lease_until IS NULL OR s.lifecycle_lease_until < now())
           ORDER BY s.updated_at LIMIT $4 FOR UPDATE OF s SKIP LOCKED)
         UPDATE sandboxes s SET lifecycle_lease_until = now() + make_interval(secs => $3),
             updated_at = now()
         FROM cand, agents a, workspaces w
         WHERE s.id = cand.id AND a.id = s.agent_id AND w.id = a.workspace_id
         RETURNING s.id AS sandbox_id, s.boot_id AS boot_id, s.agent_id, {DESIRED} AS generation,
             s.resource_profile->'harness'->>'id' AS harness_id"
    )))
    .bind(runner)
    .bind(replica)
    .bind(lease_secs)
    .bind(limit)
    .fetch_all(conn)
    .await?)
}

/// After `home.synced`: release the sync lease (only while running) and report the applied state.
pub async fn clear_sync_lease(conn: &mut PgConnection, sandbox: Uuid) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE sandboxes SET lifecycle_lease_until = NULL
         WHERE id = $1 AND state = 'running' AND lifecycle_lease_until IS NOT NULL",
    )
    .bind(sandbox)
    .execute(conn)
    .await?;
    Ok(())
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DispatchCand {
    pub turn_id: Uuid,
    pub conversation_id: Uuid,
    pub agent_id: Uuid,
    pub sandbox_id: Uuid,
    pub boot_id: Uuid,
}

/// Arm 6 candidates: queued turns whose sandbox is running here, channel live, home synced.
pub async fn dispatch_candidates(
    conn: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    limit: i64,
) -> Result<Vec<DispatchCand>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT t.id AS turn_id, t.conversation_id, t.agent_id, s.id AS sandbox_id, s.boot_id
         FROM turns t JOIN agents a ON a.id = t.agent_id JOIN workspaces w ON w.id = a.workspace_id
           JOIN sandboxes s ON s.agent_id = t.agent_id
         WHERE t.role = 'turn' AND t.status = 'queued'
           AND s.runner_id = $1 AND s.channel_replica_id = $2 AND s.state = 'running'
           AND s.boot_id IS NOT NULL AND s.home_applied_generation >= {DESIRED}
           AND NOT {frozen}
         ORDER BY t.created_at LIMIT $3",
        // (phase 2, RFE-006) Due-work arm 6 skips effectively frozen agents.
        frozen = super::freeze::frozen_agent_sql("t.agent_id"),
    )))
    .bind(runner)
    .bind(replica)
    .bind(limit)
    .fetch_all(conn)
    .await?)
}

/// Takes the sandbox row's lock for a dispatch, before the conversation's: the row comes first
/// in the lock order. `false` when someone else holds it. It never waits, because a poll already
/// holds conversation and turn locks here; the turn stays queued and the
/// caller has the next poll come at once.
pub async fn try_lock_sandbox(conn: &mut PgConnection, sandbox: Uuid) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM sandboxes WHERE id = $1 FOR NO KEY UPDATE SKIP LOCKED",
    )
    .bind(sandbox)
    .fetch_optional(conn)
    .await?
    .is_some())
}

/// Takes the computer rows of these agents before any conversation or turn lock, waiting for
/// them: for a writer that ends their turns and holds none of those locks yet. In id order.
pub async fn lock_sandboxes_of_agents(
    conn: &mut PgConnection,
    agents: &[Uuid],
) -> Result<(), DbError> {
    sqlx::query("SELECT id FROM sandboxes WHERE agent_id = ANY($1) ORDER BY id FOR NO KEY UPDATE")
        .bind(agents)
        .execute(conn)
        .await?;
    Ok(())
}

/// [`lock_sandboxes_of_agents`] for the agents of these turns.
pub async fn lock_sandboxes_of_turns(
    conn: &mut PgConnection,
    turns: &[Uuid],
) -> Result<(), DbError> {
    sqlx::query(
        "SELECT id FROM sandboxes
         WHERE agent_id IN (SELECT agent_id FROM turns WHERE id = ANY($1))
         ORDER BY id FOR NO KEY UPDATE",
    )
    .bind(turns)
    .execute(conn)
    .await?;
    Ok(())
}

/// The same locks for the work poll, which may already hold conversations and so never waits:
/// returns the turns that may end now (computer row taken, or no computer). The others are left
/// as they are for a later poll.
pub async fn try_lock_sandboxes_of_turns(
    conn: &mut PgConnection,
    turns: &[Uuid],
) -> Result<Vec<Uuid>, DbError> {
    Ok(sqlx::query_scalar(
        "WITH want AS (
           SELECT t.id AS turn, s.id AS sandbox
           FROM turns t LEFT JOIN sandboxes s ON s.agent_id = t.agent_id
           WHERE t.id = ANY($1)
         ), locked AS (
           SELECT id FROM sandboxes WHERE id IN (SELECT sandbox FROM want)
           FOR NO KEY UPDATE SKIP LOCKED
         )
         SELECT turn FROM want WHERE sandbox IS NULL OR sandbox IN (SELECT id FROM locked)",
    )
    .bind(turns)
    .fetch_all(conn)
    .await?)
}

/// A delivered turn ended: the computer's idle clock starts now. Only for the boot the turn ran
/// on, and not for a turn a watch started (a watched process would hold its computer up without
/// end by waking its agent). The caller holds the row's lock, so this does not wait.
pub async fn stamp_engaged_at_turn_end(conn: &mut PgConnection, turn: Uuid) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE sandboxes s SET last_engaged_at = greatest(s.last_engaged_at, now())
         FROM turns t
         WHERE t.id = $1 AND s.agent_id = t.agent_id AND s.boot_id = t.boot_id
           AND t.door->>'kind' IS DISTINCT FROM 'watch'",
    )
    .bind(turn)
    .execute(conn)
    .await?;
    Ok(())
}

/// `queued` -> `dispatched` (fenced); stamps the dispatch clock and boot.
pub async fn mark_dispatched(
    conn: &mut PgConnection,
    turn: Uuid,
    boot: Uuid,
) -> Result<bool, DbError> {
    let dispatched = sqlx::query(
        "UPDATE turns SET status = 'dispatched', dispatched_at = now(), boot_id = $2,
             dispatch_lease_until = NULL, updated_at = now()
         WHERE id = $1 AND role = 'turn' AND status = 'queued'",
    )
    .bind(turn)
    .bind(boot)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        > 0;
    if dispatched {
        // (C-1289) A turn reached this boot: it is no warm-up any more, also once the turn's
        // conversation is deleted. The delivery also starts the idle clock, except for a turn a
        // watch started.
        sqlx::query(
            "UPDATE sandboxes s SET warm_boot = false,
                 last_engaged_at = CASE WHEN t.door->>'kind' IS DISTINCT FROM 'watch'
                     THEN greatest(s.last_engaged_at, now()) ELSE s.last_engaged_at END,
                 updated_at = now()
             FROM turns t
             WHERE t.id = $1 AND s.agent_id = t.agent_id AND s.boot_id = $2",
        )
        .bind(turn)
        .bind(boot)
        .execute(conn)
        .await?;
    }
    Ok(dispatched)
}

/// Mint a turn-bound context credential (hash only is stored); previous ones for the turn are
/// revoked first (re-dispatch). Returns the revoked ids for gateway invalidation.
#[allow(clippy::too_many_arguments)]
pub async fn mint_turn_credential(
    conn: &mut PgConnection,
    agent: Uuid,
    conversation: Uuid,
    turn: Uuid,
    token_hash: &[u8],
    display_prefix: &str,
    ttl_secs: f64,
    speaker_user_id: Option<Uuid>,
) -> Result<Vec<Uuid>, DbError> {
    let revoked = sqlx::query_scalar(
        "UPDATE gateway_credentials SET revoked_at = now(), updated_at = now()
         WHERE turn_id = $1 AND kind = 'context' AND revoked_at IS NULL RETURNING id",
    )
    .bind(turn)
    .fetch_all(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO gateway_credentials
            (id, kind, token_hash, display_prefix, agent_id, conversation_id, turn_id,
             context_label, expires_at, speaker_user_id, trace_context, capabilities)
         VALUES ($1,'context',$2,$3,$4,$5,$6,'turn', now() + make_interval(secs => $7), $8,
                 -- (FIX-146) the gateway has no grant on `turns`: the turn's context is copied here.
                 (SELECT trace_context FROM turns WHERE id = $6),
                 -- (P4-EVAL-2, C-868) the same for the conversation's kind: a turn of an `eval`
                 -- conversation carries `eval_read_only`, which the gateway enforces on every write.
                 COALESCE((SELECT ARRAY['eval_read_only']::text[] FROM conversations
                           WHERE id = $5 AND kind = 'eval'), '{}'::text[]))",
    )
    .bind(Uuid::now_v7())
    .bind(token_hash)
    .bind(display_prefix)
    .bind(agent)
    .bind(conversation)
    .bind(turn)
    .bind(ttl_secs)
    .bind(speaker_user_id)
    .execute(conn)
    .await?;
    Ok(revoked)
}

/// At turn end: the turn's context credentials expire `grace_secs` from now (08 §7).
pub async fn expire_turn_credentials(
    conn: &mut PgConnection,
    turn: Uuid,
    grace_secs: f64,
) -> Result<Vec<Uuid>, DbError> {
    Ok(sqlx::query_scalar(
        "UPDATE gateway_credentials SET expires_at = now() + make_interval(secs => $2),
             updated_at = now()
         WHERE turn_id = $1 AND kind = 'context' AND revoked_at IS NULL
           AND (expires_at IS NULL OR expires_at > now() + make_interval(secs => $2))
         RETURNING id",
    )
    .bind(turn)
    .bind(grace_secs)
    .fetch_all(conn)
    .await?)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AttachmentMeta {
    pub id: Uuid,
    pub filename: String,
    pub size_bytes: i64,
}

pub async fn turn_attachments(
    conn: &mut PgConnection,
    turn: Uuid,
) -> Result<Vec<AttachmentMeta>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, filename, size_bytes FROM attachments
         WHERE turn_id = $1 AND direction = 'in' AND purged_at IS NULL ORDER BY created_at, id",
    )
    .bind(turn)
    .fetch_all(conn)
    .await?)
}

pub async fn session_of(
    conn: &mut PgConnection,
    conversation: Uuid,
) -> Result<(Option<String>, i64), DbError> {
    Ok(sqlx::query_as(
        "SELECT harness_session_ref, harness_session_epoch FROM conversations WHERE id = $1",
    )
    .bind(conversation)
    .fetch_one(conn)
    .await?)
}

/// `session` report: ignored when the epoch is stale or the conversation is another agent's.
/// (FIX-097) A session reference this report replaces is queued for purge in the same
/// transaction: deletion purges only the current reference, so a superseded one would
/// otherwise stay readable in the agent's home (SEC-47).
pub async fn set_session(
    conn: &mut PgConnection,
    conversation: Uuid,
    agent: Uuid,
    session_ref: &str,
    epoch: i64,
) -> Result<bool, DbError> {
    let row: Option<(Option<String>,)> = sqlx::query_as(
        "UPDATE conversations c SET harness_session_ref = $3, harness_session_epoch = $4,
             updated_at = now()
         FROM (SELECT id, harness_session_ref AS old FROM conversations
                WHERE id = $1 AND agent_id = $2 AND harness_session_epoch <= $4 FOR UPDATE) o
         WHERE c.id = o.id RETURNING o.old",
    )
    .bind(conversation)
    .bind(agent)
    .bind(session_ref)
    .bind(epoch)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((old,)) = row else {
        return Ok(false);
    };
    if let Some(old) = old.filter(|o| !o.is_empty() && o != session_ref) {
        super::lifecycle::enqueue_purge(&mut *conn, agent, Some(conversation), &old).await?;
    }
    Ok(true)
}

/// `memory/index.md` lines: `(key, title, description, first content line)`, plus the lock
/// (P6-MEMLOCK, C-1149) that marks the line and the projected file.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct MemoryRow {
    pub key: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub content: String,
    pub locked: bool,
}

pub async fn memories(conn: &mut PgConnection, agent: Uuid) -> Result<Vec<MemoryRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT key, title, description, content, locked FROM memories WHERE agent_id = $1 ORDER BY key",
    )
    .bind(agent)
    .fetch_all(conn)
    .await?)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SkillRow {
    pub id: Uuid,
    pub name: String,
    pub description: String,
    pub body: String,
    /// `agent` | `workspace` | `org`: the tier that won the name (C-1133 needs it for the app skills
    /// it shadows).
    pub tier: String,
}

/// Effective skills of an agent, as projected into its computer: the winners of
/// [`crate::repo::skills::resolve`] (the same rule as the API's effective set), ordered by name.
pub async fn skills(
    conn: &mut PgConnection,
    org: Uuid,
    workspace: Uuid,
    agent: Uuid,
) -> Result<Vec<SkillRow>, DbError> {
    use crate::repo::skills as repo;
    let rows = repo::list_reaching(conn, org, workspace, agent, None).await?;
    Ok(repo::resolve(rows)
        .into_iter()
        .filter_map(|g| g.winner)
        .map(|w| SkillRow {
            tier: match repo::rank(&w.row) {
                0 => "agent",
                1 => "workspace",
                _ => "org",
            }
            .to_owned(),
            id: w.row.id,
            name: w.row.name,
            description: w.row.description,
            body: w.row.body,
        })
        .collect())
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SkillFileRow {
    pub path: String,
    pub content: Vec<u8>,
    pub executable: bool,
}

pub async fn skill_files(
    conn: &mut PgConnection,
    skill: Uuid,
) -> Result<Vec<SkillFileRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT path, content, executable FROM skill_files WHERE skill_id = $1 ORDER BY path",
    )
    .bind(skill)
    .fetch_all(conn)
    .await?)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct HomeInputs {
    pub workspace_name: String,
    pub timezone: String,
    pub memory_language: String,
    pub brief: String,
    pub handle: String,
    pub name: String,
    pub org_id: Uuid,
    pub workspace_id: Uuid,
    pub harness: Option<String>,
}

pub async fn home_inputs(conn: &mut PgConnection, agent: Uuid) -> Result<HomeInputs, DbError> {
    Ok(sqlx::query_as(
        "SELECT w.name AS workspace_name, w.timezone, w.memory_language, a.brief, a.handle,
                a.name, a.org_id, a.workspace_id, a.harness
         FROM agents a JOIN workspaces w ON w.id = a.workspace_id WHERE a.id = $1",
    )
    .bind(agent)
    .fetch_one(conn)
    .await?)
}

// ------------------------------------------------------------------ arms 4, 7, 8

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct TurnSignal {
    pub turn_id: Uuid,
    pub conversation_id: Uuid,
    pub sandbox_id: Uuid,
    pub boot_id: Uuid,
}

const SIGNAL_JOIN: &str = "FROM turns t JOIN sandboxes s ON s.agent_id = t.agent_id
    WHERE t.role = 'turn' AND t.status IN ('dispatched','running')
      AND s.runner_id = $1 AND s.channel_replica_id = $2 AND s.state = 'running'
      AND s.boot_id IS NOT NULL AND t.boot_id = s.boot_id";

/// Arm 4: abort-requested turns; re-sent every `lease_secs` until the turn ends.
pub async fn claim_aborts(
    conn: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    lease_secs: f64,
    limit: i64,
) -> Result<Vec<TurnSignal>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "WITH cand AS (SELECT t.id {SIGNAL_JOIN} AND t.abort_requested_at IS NOT NULL
             AND (t.dispatch_lease_until IS NULL OR t.dispatch_lease_until < now())
             ORDER BY t.created_at LIMIT $4 FOR UPDATE OF t SKIP LOCKED)
         UPDATE turns t SET dispatch_lease_until = now() + make_interval(secs => $3)
         FROM cand, sandboxes s WHERE t.id = cand.id AND s.agent_id = t.agent_id
         RETURNING t.id AS turn_id, t.conversation_id, s.id AS sandbox_id, s.boot_id"
    )))
    .bind(runner)
    .bind(replica)
    .bind(lease_secs)
    .bind(limit)
    .fetch_all(conn)
    .await?)
}

/// Arm 4 (FIX-253, D-490): finished turns whose Stop was requested for their still-running
/// **Background activity**: handed to the supervisor once per lease (FIX-253 review). The abort
/// flag stays until the supervisor's `session.released` report clears it: a release that could
/// not run yet (a turn was running) is retried after the lease, and the **stopped** notice is
/// written only on the acknowledgement. `steer_delivered_at` doubles as the in-flight mark on
/// `turn` rows, where it is otherwise unused (as in [`claim_send_nows`]).
pub async fn claim_background_stops(
    conn: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    lease_secs: f64,
    limit: i64,
) -> Result<Vec<TurnSignal>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(
        "WITH cand AS (SELECT t.id FROM turns t JOIN sandboxes s ON s.agent_id = t.agent_id
             WHERE t.role = 'turn' AND t.status NOT IN ('dispatched','running')
               AND t.abort_requested_at IS NOT NULL
               AND (t.steer_delivered_at IS NULL
                    OR t.steer_delivered_at < now() - make_interval(secs => $3))
               AND s.runner_id = $1 AND s.channel_replica_id = $2 AND s.state = 'running'
               AND s.boot_id IS NOT NULL AND t.boot_id = s.boot_id
               AND EXISTS (SELECT 1 FROM transcript_events e
                 WHERE e.conversation_id = t.conversation_id AND e.turn_id = t.id
                   AND e.type = 'notice' AND e.payload->>'code' = 'background_activity')
             ORDER BY t.created_at LIMIT $4 FOR UPDATE OF t SKIP LOCKED)
         UPDATE turns t SET steer_delivered_at = now(), updated_at = now()
         FROM cand, sandboxes s WHERE t.id = cand.id AND s.agent_id = t.agent_id
         RETURNING t.id AS turn_id, t.conversation_id, s.id AS sandbox_id, s.boot_id"
            .to_owned(),
    ))
    .bind(runner)
    .bind(replica)
    .bind(lease_secs)
    .bind(limit)
    .fetch_all(conn)
    .await?)
}

/// Arm 4: send-now requests, delivered once (`steer_delivered_at` doubles as the delivered mark
/// on `turn` rows, where it is otherwise unused).
pub async fn claim_send_nows(
    conn: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    limit: i64,
) -> Result<Vec<TurnSignal>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "WITH cand AS (SELECT t.id {SIGNAL_JOIN} AND t.send_now_requested_at IS NOT NULL
             AND t.steer_delivered_at IS NULL AND t.abort_requested_at IS NULL
             ORDER BY t.created_at LIMIT $3 FOR UPDATE OF t SKIP LOCKED)
         UPDATE turns t SET steer_delivered_at = now()
         FROM cand, sandboxes s WHERE t.id = cand.id AND s.agent_id = t.agent_id
         RETURNING t.id AS turn_id, t.conversation_id, s.id AS sandbox_id, s.boot_id"
    )))
    .bind(runner)
    .bind(replica)
    .bind(limit)
    .fetch_all(conn)
    .await?)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SteerCand {
    pub followup_id: Uuid,
    pub turn_id: Uuid,
    pub conversation_id: Uuid,
    pub text: String,
    pub speaker_label: String,
    /// (C-725) The event the follow-up quotes.
    pub reply_to_seq: Option<i64>,
    pub sandbox_id: Uuid,
    pub boot_id: Uuid,
}

/// Arm 7: `joining` follow-ups of running turns, for harnesses that declared `steer`.
pub async fn steer_candidates(
    conn: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    limit: i64,
) -> Result<Vec<SteerCand>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT f.id AS followup_id, t.id AS turn_id, t.conversation_id, f.text, f.speaker_label,
                f.reply_to_seq,
                s.id AS sandbox_id, s.boot_id
         FROM turns f JOIN turns t ON t.id = f.parent_turn_id
           JOIN sandboxes s ON s.agent_id = t.agent_id
         WHERE f.role = 'followup' AND f.status = 'joining' AND f.steer_delivered_at IS NULL
           -- (FIX-225, C-1153) A follow-up waits for a person: only one somebody asked to steer, or a
           -- platform-made approval resume (door `system`, C-824), is steered by itself.
           AND (f.steer_requested_at IS NOT NULL OR f.door->>'kind' = 'system')
           -- (P5-SCHED-ONCE, C-1093) A schedule run queued behind a turn is its own turn later,
           -- never steered into the person's turn.
           AND f.door->>'kind' IS DISTINCT FROM 'schedule'
           AND t.role = 'turn' AND t.status = 'running' AND t.boot_id = s.boot_id
           AND s.runner_id = $1 AND s.channel_replica_id = $2 AND s.state = 'running'
           AND coalesce(s.resource_profile->'harness'->'capabilities' ? 'steer', false)
           AND NOT {frozen}
         ORDER BY f.created_at LIMIT $3",
        // (phase 2, RFE-006) Due-work arm 7 skips effectively frozen agents.
        frozen = super::freeze::frozen_agent_sql("t.agent_id"),
    )))
    .bind(runner)
    .bind(replica)
    .bind(limit)
    .fetch_all(conn)
    .await?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum Stale {
    /// Dispatched, never acknowledged within `STALE_DISPATCH`.
    NeverStarted,
    /// Running with no progress for `TURN_STALL`.
    Stalled,
    /// Past `TURN_CEILING`.
    Ceiling,
    /// Past `TURN_CEILING - TURN_CEILING_WARNING`, not yet warned.
    CeilingWarn,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct StaleTurn {
    pub turn_id: Uuid,
    pub conversation_id: Uuid,
    pub revived: bool,
    /// The agent's sandbox is not running the boot the turn was dispatched to.
    pub sandbox_dead: bool,
    pub sandbox_id: Option<Uuid>,
    pub boot_id: Option<Uuid>,
    pub channel_here: bool,
}

/// Arm 8 candidates of one kind for sandboxes placed on `runner`.
pub async fn stale_turns(
    conn: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    kind: Stale,
    secs: f64,
    limit: i64,
) -> Result<Vec<StaleTurn>, DbError> {
    let cond = match kind {
        Stale::NeverStarted => {
            "t.status = 'dispatched' AND t.dispatched_at < now() - make_interval(secs => $3)"
        }
        Stale::Stalled => {
            // (phase 2, RFE-011a, D-56) A turn blocked on a pending gateway hold makes no progress
            // by design: exempt while any hold of the turn is `pending` and inside its deadline,
            // and restart the clock at the latest resolution. `GREATEST` ignores NULLs; action
            // approvals are not holds (the agent continued), so they never exempt.
            "t.status = 'running' \
             AND NOT EXISTS (SELECT 1 FROM approvals ap WHERE ap.turn_id = t.id \
                 AND ap.status = 'pending' AND ap.deadline > now() AND NOT ap.parked) \
             AND GREATEST(coalesce(t.last_progress_at, t.started_at), \
                 (SELECT max(ap.resolved_at) FROM approvals ap WHERE ap.turn_id = t.id)) \
                 < now() - make_interval(secs => $3)"
        }
        Stale::Ceiling => {
            "t.status IN ('dispatched','running') AND t.dispatched_at < now() - make_interval(secs => $3)"
        }
        Stale::CeilingWarn => {
            "t.status = 'running' AND t.ceiling_warned_at IS NULL AND t.dispatched_at < now() - make_interval(secs => $3)"
        }
    };
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT t.id AS turn_id, t.conversation_id, t.revived_at IS NOT NULL AS revived,
            NOT (s.state = 'running' AND s.boot_id IS NOT DISTINCT FROM t.boot_id) AS sandbox_dead,
            s.id AS sandbox_id, s.boot_id,
            coalesce(s.channel_replica_id = $2 AND s.state = 'running', false) AS channel_here
         FROM turns t JOIN sandboxes s ON s.agent_id = t.agent_id
         WHERE t.role = 'turn' AND s.runner_id = $1 AND {cond}
         ORDER BY t.created_at LIMIT $4"
    )))
    .bind(runner)
    .bind(replica)
    .bind(secs)
    .bind(limit)
    .fetch_all(conn)
    .await?)
}

/// `dispatched` -> `queued` once (the `revived_at` fence).
pub async fn revive(conn: &mut PgConnection, turn: Uuid) -> Result<bool, DbError> {
    Ok(sqlx::query(
        "UPDATE turns SET status = 'queued', revived_at = now(), dispatched_at = NULL,
             boot_id = NULL, updated_at = now()
         WHERE id = $1 AND role = 'turn' AND status = 'dispatched' AND revived_at IS NULL",
    )
    .bind(turn)
    .execute(conn)
    .await?
    .rows_affected()
        > 0)
}

pub async fn mark_ceiling_warned(conn: &mut PgConnection, turn: Uuid) -> Result<bool, DbError> {
    Ok(sqlx::query(
        "UPDATE turns SET ceiling_warned_at = now(), updated_at = now()
         WHERE id = $1 AND role = 'turn' AND status IN ('dispatched','running')
           AND ceiling_warned_at IS NULL",
    )
    .bind(turn)
    .execute(conn)
    .await?
    .rows_affected()
        > 0)
}

pub async fn touch_progress(conn: &mut PgConnection, turn: Uuid) -> Result<bool, DbError> {
    Ok(sqlx::query(
        "UPDATE turns SET last_progress_at = now() WHERE id = $1 AND role = 'turn'
            AND status IN ('dispatched','running')",
    )
    .bind(turn)
    .execute(conn)
    .await?
    .rows_affected()
        > 0)
}

/// (FIX-115) Hosted agents with a `queued` turn that has not reached a sandbox yet, oldest first,
/// for the `no_model_key` / harness check before any start: one row per agent
/// `(agent, oldest queued turn's created_at)`, keyset-paged after `after`. Turns are
/// per-agent facts here, so sixteen queued turns of one agent that cannot start no longer hide
/// the turn of another agent behind them.
pub async fn queued_hosted_agents(
    conn: &mut PgConnection,
    after: Option<(DateTime<Utc>, Uuid)>,
    limit: i64,
) -> Result<Vec<(Uuid, DateTime<Utc>)>, DbError> {
    let (ts, agent) = match after {
        Some((t, a)) => (Some(t), Some(a)),
        None => (None, None),
    };
    Ok(sqlx::query_as(
        "SELECT t.agent_id, min(t.created_at) AS first_at
         FROM turns t JOIN agents a ON a.id = t.agent_id
         WHERE t.role = 'turn' AND t.status = 'queued' AND a.kind = 'hosted'
         GROUP BY t.agent_id
         HAVING $1::timestamptz IS NULL OR (min(t.created_at), t.agent_id) > ($1, $2)
         ORDER BY first_at, t.agent_id LIMIT $3",
    )
    .bind(ts)
    .bind(agent)
    .bind(limit)
    .fetch_all(conn)
    .await?)
}

/// Active turns (any status) of an agent as `(turn id, conversation id)`.
pub async fn active_turns_of_agent(
    conn: &mut PgConnection,
    agent: Uuid,
) -> Result<Vec<(Uuid, Uuid)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, conversation_id FROM turns WHERE agent_id = $1 AND role = 'turn'
            AND status IN ('queued','dispatched','running')",
    )
    .bind(agent)
    .fetch_all(conn)
    .await?)
}

/// Request a restart of a starting/running sandbox; false when nothing to restart.
pub async fn request_restart(conn: &mut PgConnection, agent: Uuid) -> Result<bool, DbError> {
    Ok(sqlx::query(
        "UPDATE sandboxes SET restart_requested_at = coalesce(restart_requested_at, now()),
             updated_at = now()
         WHERE agent_id = $1 AND state IN ('starting','running')",
    )
    .bind(agent)
    .execute(conn)
    .await?
    .rows_affected()
        > 0)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SandboxViewRow {
    pub id: Uuid,
    pub state: String,
    pub boot_id: Option<Uuid>,
    pub runner_id: Option<Uuid>,
    pub started_at: Option<DateTime<Utc>>,
    pub failure_code: Option<String>,
    pub failure_message: Option<String>,
    pub listening_ports: Vec<i32>,
    /// (FIX-025, C-584) The last start attempt: when it was claimed, its phase, detail, the pod's
    /// Warning events and the runner's last progress report (Computer tab).
    pub start_attempt_at: Option<DateTime<Utc>>,
    pub start_phase: Option<String>,
    pub start_detail: Option<String>,
    pub start_events: serde_json::Value,
    pub start_progress_at: Option<DateTime<Utc>>,
    /// (FIX-029, C-611) The boot's start log, newest first (Computer tab).
    pub start_log: serde_json::Value,
    pub active_turn: bool,
    pub busy_process: bool,
    pub armed_watch: bool,
    /// (P4-PRV-1, D-145) Keep-awake reason `preview` is live right now ("Preview in use").
    pub preview_in_use: bool,
    /// (P4-TERM, C-621) Keep-awake reason `terminal` is live right now ("Terminal in use").
    pub terminal_in_use: bool,
    /// (P5-FILES-1, C-900) keep-awake reason `files` is live now.
    pub files_in_use: bool,
    /// (P4-SSH-2, C-796) keep-awake reason `ssh` is live now.
    pub ssh_in_use: bool,
    /// (C-1289) keep-awake reason `warm` is live now.
    pub warm_in_use: bool,
    /// (C-1289) For a warm boot nobody has used: seconds until it stops.
    pub warm_stops_in: Option<i64>,
    /// (D-524) No connected runner may start the sandbox and reach its home.
    pub waiting_for_runner: bool,
    /// (P4-PRV-1) Ports of the current boot that carry an active preview share.
    pub shared_ports: Vec<i32>,
    /// (P4-PRV-1) Share ids for `shared_ports` (same order; empty when none).
    pub shared_share_ids: Vec<Uuid>,
    /// (P5-REFINE-4, C-1059) Seconds since the last engagement or the boot's `running`, whichever
    /// is later: the idle stop's clock (`now − coalesce(greatest(last_engaged_at, last_active_at),
    /// created_at)`, the stop arm's own expression). `computer.sleeps_in_secs` is derived from it.
    pub quiet_secs: i64,
}

/// (P5-REFINE-4) The keep-awake reasons that are work (`turn`, `process`, `watch`) over a sandbox
/// row aliased `s`: one definition read by the sandbox view and by Sleep now.
const ACTIVE_TURN_SQL: &str = "EXISTS (SELECT 1 FROM turns t WHERE t.agent_id = s.agent_id AND (
                (t.role = 'turn' AND t.status IN ('queued','dispatched','running'))
                OR (t.role = 'followup' AND t.status = 'joining')))";
const BUSY_PROCESS_SQL: &str = "EXISTS (SELECT 1 FROM processes p WHERE p.sandbox_id = s.id
                AND p.boot_id = s.boot_id AND p.status = 'running' AND p.busy)";
const ARMED_WATCH_SQL: &str =
    "EXISTS (SELECT 1 FROM watches w JOIN processes p ON p.id = w.process_id
                WHERE p.sandbox_id = s.id AND p.boot_id = s.boot_id AND w.status = 'armed')";

/// (P5-REFINE-4, C-1060) What `POST …/sandbox/sleep` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SleepOutcome {
    /// The stop was requested (`stop_requested_at`, reason `idle`); the stop arm stops it.
    Requested,
    /// Already `stopping`, `stopped` or `unprovisioned` (or no row): nothing written.
    AlreadyStopped,
    /// Work holds it awake: the reasons among `turn`, `process`, `watch`.
    Busy(Vec<String>),
    /// The last start failed (retry is the way out).
    Failed,
}

/// (P5-REFINE-4, C-1060) Sleep now: under the sandbox row lock, in one statement, request the stop
/// (`stop_requested_at = now()`, `stop_reason = 'idle'`) of a `starting` or `running` sandbox that
/// no work holds awake. A message that arrives after this makes the start arm bring the computer
/// back (acceptable: the person asked for sleep before it).
pub async fn request_sleep(conn: &mut PgConnection, agent: Uuid) -> Result<SleepOutcome, DbError> {
    // (C-1289) Sleep wins over typing: an earlier keystroke neither holds the computer nor
    // starts it again.
    sqlx::query(
        "UPDATE sandboxes SET warm_wake_at = NULL, updated_at = now()
         WHERE agent_id = $1 AND warm_wake_at IS NOT NULL",
    )
    .bind(agent)
    .execute(&mut *conn)
    .await?;
    let sql = format!(
        "WITH s AS (
           SELECT id, agent_id, boot_id, state, stop_requested_at FROM sandboxes
           WHERE agent_id = $1 FOR UPDATE
         ), r AS (
           SELECT s.id, s.state, s.stop_requested_at IS NOT NULL AS pending,
                  {ACTIVE_TURN_SQL} AS active_turn,
                  {BUSY_PROCESS_SQL} AS busy_process, {ARMED_WATCH_SQL} AS armed_watch
           FROM s
         ), u AS (
           UPDATE sandboxes x SET stop_requested_at = now(), stop_reason = 'idle', updated_at = now()
           FROM r WHERE x.id = r.id AND r.state IN ('starting', 'running') AND NOT r.pending
             AND NOT (r.active_turn OR r.busy_process OR r.armed_watch)
           RETURNING x.id
         )
         SELECT r.state, r.pending, r.active_turn, r.busy_process, r.armed_watch,
                EXISTS (SELECT 1 FROM u) AS requested
         FROM r"
    );
    let row: Option<(String, bool, bool, bool, bool, bool)> =
        sqlx::query_as(sqlx::AssertSqlSafe(&*sql))
            .bind(agent)
            .fetch_optional(conn)
            .await?;
    let Some((state, pending, turn, process, watch, requested)) = row else {
        return Ok(SleepOutcome::AlreadyStopped);
    };
    Ok(sleep_outcome(
        &state, pending, turn, process, watch, requested,
    ))
}

/// The outcome of [`request_sleep`] from what the statement read (unit-tested).
fn sleep_outcome(
    state: &str,
    pending: bool,
    turn: bool,
    process: bool,
    watch: bool,
    requested: bool,
) -> SleepOutcome {
    match state {
        "failed" => SleepOutcome::Failed,
        // A stop is already ordered (an earlier Sleep now): idempotent, nothing written.
        "starting" | "running" if pending => SleepOutcome::AlreadyStopped,
        "starting" | "running" if requested => SleepOutcome::Requested,
        "starting" | "running" => SleepOutcome::Busy(
            [("turn", turn), ("process", process), ("watch", watch)]
                .into_iter()
                .filter(|(_, on)| *on)
                .map(|(n, _)| n.to_owned())
                .collect(),
        ),
        _ => SleepOutcome::AlreadyStopped,
    }
}

/// The env/files hash recorded when the agent's current boot started (`resource_profile`).
pub async fn boot_app_inputs_hash(
    conn: &mut PgConnection,
    agent: Uuid,
) -> Result<Option<String>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT resource_profile->>'app_inputs_hash' FROM sandboxes WHERE agent_id = $1",
    )
    .bind(agent)
    .fetch_optional(conn)
    .await?
    .flatten())
}

/// The capabilities the agent's current boot was started with (`resource_profile`); empty for
/// boots recorded before capabilities existed (RFE-003).
pub async fn boot_capabilities(
    conn: &mut PgConnection,
    agent: Uuid,
) -> Result<Vec<String>, DbError> {
    let v: Option<Option<serde_json::Value>> = sqlx::query_scalar(
        "SELECT resource_profile->'capabilities' FROM sandboxes WHERE agent_id = $1",
    )
    .bind(agent)
    .fetch_optional(conn)
    .await?;
    Ok(v.flatten()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

/// The image the agent's current boot used, recorded in `resource_profile` at boot (absent for
/// boots recorded before it was).
pub async fn boot_image(conn: &mut PgConnection, agent: Uuid) -> Result<Option<String>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT resource_profile->>'boot_image' FROM sandboxes WHERE agent_id = $1",
    )
    .bind(agent)
    .fetch_optional(conn)
    .await?
    .flatten())
}

/// Boots started before `boot_image` was recorded: when their runner starts advertising a different
/// image, pin them to the image it advertised until now (what they booted with), so the new image
/// is known to differ and `restart_to_update` flags.
pub async fn backfill_boot_image(
    conn: &mut PgConnection,
    runner: Uuid,
    previous_image: &str,
) -> Result<u64, DbError> {
    Ok(sqlx::query(
        "UPDATE sandboxes SET resource_profile = COALESCE(resource_profile, '{}'::jsonb)
                                                 || jsonb_build_object('boot_image', $2::text)
         WHERE runner_id = $1 AND state IN ('starting', 'running')
           AND COALESCE(resource_profile, '{}'::jsonb) ? 'boot_image' IS FALSE",
    )
    .bind(runner)
    .bind(previous_image)
    .execute(conn)
    .await?
    .rows_affected())
}

pub async fn sandbox_view(
    conn: &mut PgConnection,
    agent: Uuid,
    default_harness: &str,
    idle_secs: f64,
) -> Result<Option<SandboxViewRow>, DbError> {
    let sql = format!(
        "SELECT s.id, s.state, s.boot_id, s.runner_id,
            (SELECT ri.started_at FROM runtime_intervals ri WHERE ri.boot_id = s.boot_id) AS started_at,
            s.failure_code, s.failure_message, s.listening_ports,
            s.start_attempt_at, s.start_phase, s.start_detail, s.start_events, s.start_progress_at,
            coalesce(s.start_log, '[]'::jsonb) AS start_log,
            {ACTIVE_TURN_SQL} AS active_turn,
            {BUSY_PROCESS_SQL} AS busy_process,
            {ARMED_WATCH_SQL} AS armed_watch,
            -- (P5-REFINE-4, C-1059) the idle stop's clock, for `computer.sleeps_in_secs`
            floor({engaged_age})::bigint AS quiet_secs,
            -- (P4-PRV-1) keep-awake reason `preview` is live now (NULL when never awake).
            coalesce(s.preview_active_until > now(), false) AS preview_in_use,
            -- (P4-TERM, C-621) keep-awake reason `terminal` is live now (NULL when never awake).
            coalesce(s.terminal_active_until > now(), false) AS terminal_in_use,
            -- (P5-FILES-1, C-900) keep-awake reason `files` is live now.
            coalesce(s.files_active_until > now(), false) AS files_in_use,
            -- (P4-SSH-2, C-796) keep-awake reason `ssh` is live now.
            coalesce(s.ssh_active_until > now(), false) AS ssh_in_use,
            -- (C-1289) keep-awake reason `warm`, and an unused warm boot's own countdown.
            coalesce(s.state IN ('starting','running') AND {warm_keep}, false) AS warm_in_use,
            CASE WHEN s.state = 'running' AND {warm_unused} THEN
                greatest(0, ceil(extract(epoch FROM {warm_until} - now())))::bigint
            END AS warm_stops_in,
            {waits} AS waiting_for_runner,
            -- ports of the current boot with an active share (parallel arrays for the API view)
            coalesce((SELECT array_agg(x.port ORDER BY x.port) FROM preview_shares x
                WHERE x.agent_id = s.agent_id AND x.state = 'active'
                  AND s.listening_ports @> ARRAY[x.port]
                  AND x.port BETWEEN 1024 AND 65535), '{{}}') AS shared_ports,
            coalesce((SELECT array_agg(x.id ORDER BY x.port) FROM preview_shares x
                WHERE x.agent_id = s.agent_id AND x.state = 'active'
                  AND s.listening_ports @> ARRAY[x.port]
                  AND x.port BETWEEN 1024 AND 65535), '{{}}') AS shared_share_ids
         FROM sandboxes s WHERE s.agent_id = $1",
        engaged_age = super::sandboxes::ENGAGED_AGE,
        waits = super::sandboxes::waits_for_runner("$2", "$3"),
        warm_keep = super::sandboxes::warm_keep("$4"),
        warm_unused = super::sandboxes::warm_unused(),
        warm_until = super::sandboxes::warm_unused_until(),
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(&*sql))
        .bind(agent)
        .bind(aurora_core::limits::REPLICA_ONLINE_THRESHOLD.as_secs_f64())
        .bind(default_harness)
        .bind(idle_secs)
        .fetch_optional(conn)
        .await?)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ProcessViewRow {
    pub id: Uuid,
    pub name: String,
    pub status: String,
    pub busy: bool,
    pub started_at: DateTime<Utc>,
}

pub async fn processes_of_boot(
    conn: &mut PgConnection,
    sandbox: Uuid,
    boot: Uuid,
) -> Result<Vec<ProcessViewRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, name, status, busy, started_at FROM processes
         WHERE sandbox_id = $1 AND boot_id = $2 ORDER BY started_at, id LIMIT 100",
    )
    .bind(sandbox)
    .bind(boot)
    .fetch_all(conn)
    .await?)
}

#[derive(Debug, Clone)]
pub struct ProcessUpsert<'a> {
    pub id: Uuid,
    pub agent_id: Uuid,
    pub sandbox_id: Uuid,
    pub boot_id: Uuid,
    pub name: &'a str,
    pub command: &'a str,
    pub status: &'a str,
    pub busy: bool,
    pub exit_code: Option<i32>,
    pub tail: Option<&'a str>,
}

/// `process.state` upsert; an id owned by another sandbox is left untouched (false).
pub async fn upsert_process(
    conn: &mut PgConnection,
    p: &ProcessUpsert<'_>,
) -> Result<bool, DbError> {
    Ok(sqlx::query(
        "INSERT INTO processes (id, agent_id, sandbox_id, boot_id, name, command, status, busy,
                exit_code, tail, last_output_at, started_at, ended_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,coalesce($10,''), CASE WHEN $10 IS NULL THEN NULL ELSE now() END,
                 now(), CASE WHEN $7 = 'running' THEN NULL ELSE now() END)
         ON CONFLICT (id) DO UPDATE SET status = EXCLUDED.status, busy = EXCLUDED.busy,
             exit_code = coalesce(EXCLUDED.exit_code, processes.exit_code),
             tail = CASE WHEN $10 IS NULL THEN processes.tail ELSE EXCLUDED.tail END,
             last_output_at = CASE WHEN $10 IS NULL THEN processes.last_output_at ELSE now() END,
             ended_at = CASE WHEN EXCLUDED.status = 'running' THEN NULL
                             ELSE coalesce(processes.ended_at, now()) END,
             updated_at = now()
         WHERE processes.sandbox_id = EXCLUDED.sandbox_id AND processes.boot_id = EXCLUDED.boot_id",
    )
    .bind(p.id)
    .bind(p.agent_id)
    .bind(p.sandbox_id)
    .bind(p.boot_id)
    .bind(p.name)
    .bind(p.command)
    .bind(p.status)
    .bind(p.busy)
    .bind(p.exit_code)
    .bind(p.tail)
    .execute(conn)
    .await?
    .rows_affected()
        > 0)
}

/// (FIX-334) The arm's transaction gives up on a lock or a statement after `ms`.
pub async fn bound_waits(conn: &mut PgConnection, ms: u32) -> Result<(), DbError> {
    for setting in ["lock_timeout", "statement_timeout"] {
        sqlx::query(sqlx::AssertSqlSafe(format!("SET LOCAL {setting} = {ms}")))
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// (FIX-334, D-560) Whether arming `process` would add a `processes` row, and how many processes
/// of the boot already have a watch.
pub async fn watched_processes(
    conn: &mut PgConnection,
    sandbox: Uuid,
    boot: Uuid,
    process: Uuid,
) -> Result<(bool, i64), DbError> {
    Ok(sqlx::query_as(
        "SELECT NOT EXISTS (SELECT 1 FROM processes WHERE id = $3),
                (SELECT count(*) FROM processes p WHERE p.sandbox_id = $1 AND p.boot_id = $2
                    AND EXISTS (SELECT 1 FROM watches w WHERE w.process_id = p.id))",
    )
    .bind(sandbox)
    .bind(boot)
    .bind(process)
    .fetch_one(conn)
    .await?)
}

/// (FIX-334, C-1257) The `processes` row of a watched process: created from the state the arm
/// carried when the debounced `process.state` has not made it yet, never rewritten (a report is
/// newer than the carried state). The row is locked, which orders the arms of one process;
/// `false` when it belongs to another sandbox, boot or agent.
pub async fn claim_watched_process(
    conn: &mut PgConnection,
    p: &ProcessUpsert<'_>,
) -> Result<bool, DbError> {
    sqlx::query(
        "INSERT INTO processes (id, agent_id, sandbox_id, boot_id, name, command, status, busy,
                exit_code, tail, started_at, ended_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,coalesce($10,''), now(),
                 CASE WHEN $7 = 'running' THEN NULL ELSE now() END)
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(p.id)
    .bind(p.agent_id)
    .bind(p.sandbox_id)
    .bind(p.boot_id)
    .bind(p.name)
    .bind(p.command)
    .bind(p.status)
    .bind(p.busy)
    .bind(p.exit_code)
    .bind(p.tail)
    .execute(&mut *conn)
    .await?;
    let mine: Option<bool> = sqlx::query_scalar(
        "SELECT agent_id = $2 AND sandbox_id = $3 AND boot_id = $4 FROM processes
         WHERE id = $1 FOR UPDATE",
    )
    .bind(p.id)
    .bind(p.agent_id)
    .bind(p.sandbox_id)
    .bind(p.boot_id)
    .fetch_optional(conn)
    .await?;
    Ok(mine == Some(true))
}

#[derive(Debug, Clone)]
pub struct NewWatch<'a> {
    pub id: Uuid,
    pub process_id: Uuid,
    pub agent_id: Uuid,
    pub conversation_id: Uuid,
    /// `exit` | `output` | `silence`.
    pub kind: &'a str,
    pub pattern: Option<&'a str>,
    pub silence_secs: Option<i32>,
}

/// Whether watch `w.id` exists, and if so whether it is this very watch (a repeated arm).
pub async fn existing_watch(
    conn: &mut PgConnection,
    w: &NewWatch<'_>,
) -> Result<Option<bool>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT process_id = $2 AND agent_id = $3 AND conversation_id = $4 AND kind = $5
                AND pattern IS NOT DISTINCT FROM $6 AND silence_secs IS NOT DISTINCT FROM $7
         FROM watches WHERE id = $1",
    )
    .bind(w.id)
    .bind(w.process_id)
    .bind(w.agent_id)
    .bind(w.conversation_id)
    .bind(w.kind)
    .bind(w.pattern)
    .bind(w.silence_secs)
    .fetch_optional(conn)
    .await?)
}

pub async fn armed_watches_of_process(
    conn: &mut PgConnection,
    process: Uuid,
) -> Result<i64, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM watches WHERE process_id = $1 AND status = 'armed'",
    )
    .bind(process)
    .fetch_one(conn)
    .await?)
}

pub async fn armed_watches_of_agent(conn: &mut PgConnection, agent: Uuid) -> Result<i64, DbError> {
    Ok(
        sqlx::query_scalar("SELECT count(*) FROM watches WHERE agent_id = $1 AND status = 'armed'")
            .bind(agent)
            .fetch_one(conn)
            .await?,
    )
}

/// Record an armed watch that ends by itself after `ttl_secs`.
pub async fn insert_watch(
    conn: &mut PgConnection,
    w: &NewWatch<'_>,
    ttl_secs: f64,
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO watches (id, process_id, agent_id, conversation_id, kind, pattern,
                silence_secs, status, expires_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,'armed', now() + make_interval(secs => $8))",
    )
    .bind(w.id)
    .bind(w.process_id)
    .bind(w.agent_id)
    .bind(w.conversation_id)
    .bind(w.kind)
    .bind(w.pattern)
    .bind(w.silence_secs)
    .bind(ttl_secs)
    .execute(conn)
    .await?;
    Ok(())
}

/// The status of a watch of this agent.
pub async fn watch_status(
    conn: &mut PgConnection,
    watch: Uuid,
    agent: Uuid,
) -> Result<Option<String>, DbError> {
    Ok(
        sqlx::query_scalar("SELECT status FROM watches WHERE id = $1 AND agent_id = $2")
            .bind(watch)
            .bind(agent)
            .fetch_optional(conn)
            .await?,
    )
}

/// End up to `limit` armed watches past `expires_at` (a frozen agent's are kept); returns
/// `(conversation, process name)` of each.
pub async fn expire_watches(
    conn: &mut PgConnection,
    limit: i64,
) -> Result<Vec<(Uuid, String)>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE watches w SET status = 'expired', updated_at = now()
         FROM processes p
         WHERE p.id = w.process_id AND w.id IN (
             SELECT x.id FROM watches x
             WHERE x.status = 'armed' AND x.expires_at <= now() AND NOT {}
             ORDER BY x.expires_at LIMIT $1 FOR UPDATE SKIP LOCKED)
         RETURNING w.conversation_id, p.name",
        crate::repo::freeze::frozen_agent_sql("x.agent_id")
    )))
    .bind(limit)
    .fetch_all(conn)
    .await?)
}

/// `watch.fired`: arm -> fired for a watch of this agent; returns its conversation.
pub async fn fire_watch(
    conn: &mut PgConnection,
    watch: Uuid,
    agent: Uuid,
) -> Result<Option<Uuid>, DbError> {
    Ok(sqlx::query_scalar(
        "UPDATE watches SET status = 'fired', updated_at = now()
         WHERE id = $1 AND agent_id = $2 AND status = 'armed' RETURNING conversation_id",
    )
    .bind(watch)
    .bind(agent)
    .fetch_optional(conn)
    .await?)
}

pub async fn set_watch_turn(
    conn: &mut PgConnection,
    watch: Uuid,
    turn: Uuid,
) -> Result<(), DbError> {
    sqlx::query("UPDATE watches SET fired_turn_id = $2 WHERE id = $1")
        .bind(watch)
        .bind(turn)
        .execute(conn)
        .await?;
    Ok(())
}

/// Lock a turn row and return `(agent_id, status, last_event_n)`.
pub async fn lock_turn_events(
    conn: &mut PgConnection,
    turn: Uuid,
) -> Result<Option<(Uuid, Uuid, String, i32)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT agent_id, conversation_id, status, last_event_n FROM turns
         WHERE id = $1 AND role = 'turn' FOR UPDATE",
    )
    .bind(turn)
    .fetch_optional(conn)
    .await?)
}

pub async fn set_last_event_n(conn: &mut PgConnection, turn: Uuid, n: i32) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE turns SET last_event_n = $2, last_progress_at = now(), updated_at = now()
         WHERE id = $1",
    )
    .bind(turn)
    .bind(n)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn set_usage(
    conn: &mut PgConnection,
    turn: Uuid,
    usage: &serde_json::Value,
) -> Result<(), DbError> {
    sqlx::query("UPDATE turns SET usage = $2 WHERE id = $1 AND role = 'turn'")
        .bind(turn)
        .bind(usage)
        .execute(conn)
        .await?;
    Ok(())
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct LlmCandidate {
    pub id: Uuid,
    /// Shown to owners by the readiness route only; never in transcripts or logs.
    pub name: String,
    /// `active` | `proposed` | `rejected`; only `active` keys are usable (D-136 `not_active`).
    pub status: String,
    pub workspace_id: Option<Uuid>,
    pub llm_provider: String,
    pub llm_endpoint_id: String,
    /// (P4-LLM-1) The key's own auth mode (`api_key`, …); `None` on rows from before the column was used.
    pub llm_auth_mode: Option<String>,
    pub origin: Option<serde_json::Value>,
    pub value_version: i32,
}

/// LLM secrets granted to the agent (org- or workspace-scoped), of any status, oldest first.
/// Readiness (D-136) decides which are usable and why the others are not.
pub async fn granted_llm_secrets(
    conn: &mut PgConnection,
    agent: Uuid,
    org: Uuid,
    workspace: Uuid,
) -> Result<Vec<LlmCandidate>, DbError> {
    Ok(sqlx::query_as(
        "SELECT s.id, s.name, s.status, s.workspace_id, s.llm_provider, s.llm_endpoint_id,
                s.llm_auth_mode, s.origin, s.value_version
         FROM secrets s JOIN grants g ON g.secret_id = s.id AND g.agent_id = $1
         WHERE s.kind = 'llm' AND s.org_id = $2
           AND (s.workspace_id IS NULL OR s.workspace_id = $3)
           AND s.llm_provider IS NOT NULL AND s.llm_endpoint_id IS NOT NULL
         ORDER BY s.created_at, s.id",
    )
    .bind(agent)
    .bind(org)
    .bind(workspace)
    .fetch_all(conn)
    .await?)
}

/// (P6-MIX-1, C-1208) The name of an LLM key the agent's workspace could use, granted or not: the notice
/// about a dropped model size names its key even after the grant went. Never a key of another
/// organization or workspace; `None` when it is gone.
pub async fn llm_key_name(
    conn: &mut PgConnection,
    secret: Uuid,
    org: Uuid,
    workspace: Uuid,
) -> Result<Option<String>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT name FROM secrets WHERE id = $1 AND kind = 'llm' AND org_id = $2
             AND (workspace_id IS NULL OR workspace_id = $3)",
    )
    .bind(secret)
    .bind(org)
    .bind(workspace)
    .fetch_optional(conn)
    .await?)
}

/// Agent model override and effort.
pub async fn model_prefs(
    conn: &mut PgConnection,
    agent: Uuid,
) -> Result<
    (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ),
    DbError,
> {
    Ok(sqlx::query_as(
        "SELECT model_provider, model_endpoint_id, model_id, effort FROM agents WHERE id = $1",
    )
    .bind(agent)
    .fetch_one(conn)
    .await?)
}

/// (P5-MODELS-1, C-876) The agent's `model_roles` and `subagent_model`.
pub async fn model_role_prefs(
    conn: &mut PgConnection,
    agent: Uuid,
) -> Result<(Option<serde_json::Value>, String), DbError> {
    Ok(
        sqlx::query_as("SELECT model_roles, subagent_model FROM agents WHERE id = $1")
            .bind(agent)
            .fetch_one(conn)
            .await?,
    )
}

/// (P5-MODELS-1, `08 §Model roles` drop rule) Replace the agent's stored roles (null clears). This does not
/// touch `updated_at`: the drop is the platform's, not an edit.
pub async fn set_model_roles(
    conn: &mut PgConnection,
    agent: Uuid,
    roles: Option<&serde_json::Value>,
) -> Result<(), DbError> {
    sqlx::query("UPDATE agents SET model_roles = $2 WHERE id = $1")
        .bind(agent)
        .bind(roles)
        .execute(conn)
        .await?;
    Ok(())
}

/// (P5-MODELS-2, D-304) Records what the dispatcher chose for the turn: `{ provider, endpoint_id, model,
/// roles? }`. A re-dispatch overwrites it.
pub async fn set_model_basis(
    conn: &mut PgConnection,
    turn: Uuid,
    basis: &serde_json::Value,
) -> Result<(), DbError> {
    sqlx::query("UPDATE turns SET model_basis = $2 WHERE id = $1 AND role = 'turn'")
        .bind(turn)
        .bind(basis)
        .execute(conn)
        .await?;
    Ok(())
}

/// The turn's agent's organization and its recorded model basis (`None` for a turn dispatched before it was
/// recorded, or never).
pub async fn model_basis(
    conn: &mut PgConnection,
    turn: Uuid,
) -> Result<Option<(Uuid, Option<serde_json::Value>)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT a.org_id, t.model_basis FROM turns t JOIN agents a ON a.id = t.agent_id
         WHERE t.id = $1",
    )
    .bind(turn)
    .fetch_optional(conn)
    .await?)
}

/// (C-1100) Whether the secret is a workspace key (`Some(true)`), an organization key (`Some(false)`), or gone (`None`).
pub async fn secret_is_workspace_key(
    conn: &mut PgConnection,
    secret: Uuid,
) -> Result<Option<bool>, DbError> {
    Ok(
        sqlx::query_scalar("SELECT workspace_id IS NOT NULL FROM secrets WHERE id = $1")
            .bind(secret)
            .fetch_optional(conn)
            .await?,
    )
}

/// Queued turns of an agent as `(turn id, conversation id)`.
pub async fn queued_turns_of_agent(
    conn: &mut PgConnection,
    agent: Uuid,
) -> Result<Vec<(Uuid, Uuid)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, conversation_id FROM turns WHERE agent_id = $1 AND role = 'turn'
            AND status = 'queued'",
    )
    .bind(agent)
    .fetch_all(conn)
    .await?)
}

/// Boot a turn was dispatched to.
pub async fn turn_boot(conn: &mut PgConnection, turn: Uuid) -> Result<Option<Uuid>, DbError> {
    Ok(
        sqlx::query_scalar("SELECT boot_id FROM turns WHERE id = $1")
            .bind(turn)
            .fetch_optional(conn)
            .await?
            .flatten(),
    )
}

/// The turn's durable answer buffer (`[{id,text,reply_to?}]`), if any (FUP-M4.1).
pub async fn answer_buffer_get(
    conn: &mut PgConnection,
    turn: Uuid,
) -> Result<Option<serde_json::Value>, DbError> {
    Ok(
        sqlx::query_scalar("SELECT msgs FROM turn_answer_buffers WHERE turn_id = $1")
            .bind(turn)
            .fetch_optional(conn)
            .await?,
    )
}

pub async fn answer_buffer_set(
    conn: &mut PgConnection,
    turn: Uuid,
    msgs: &serde_json::Value,
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO turn_answer_buffers (turn_id, msgs) VALUES ($1, $2)
         ON CONFLICT (turn_id) DO UPDATE SET msgs = EXCLUDED.msgs, updated_at = now()",
    )
    .bind(turn)
    .bind(msgs)
    .execute(conn)
    .await?;
    Ok(())
}

/// Remove and return the turn's answer buffer.
pub async fn answer_buffer_take(
    conn: &mut PgConnection,
    turn: Uuid,
) -> Result<Option<serde_json::Value>, DbError> {
    Ok(
        sqlx::query_scalar("DELETE FROM turn_answer_buffers WHERE turn_id = $1 RETURNING msgs")
            .bind(turn)
            .fetch_optional(conn)
            .await?,
    )
}

// ------------------------------------------------------------------ render inputs (FUP-M4.5)

/// An agent's usable connection grant (active connection), for the rendered instructions.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct HomeAppConn {
    pub connection_id: Uuid,
    pub app_id: String,
    pub label: String,
    /// The registered instance's host when the connection is bound to one (D-74).
    pub instance_host: Option<String>,
    /// (FIX-145, D-231) The registered instance's base path.
    pub instance_base_path: Option<String>,
    /// (P5-GUIDE-2, D-171(d)) The grant row the app folder's access lines are read from:
    /// `full` or `custom`, and the custom lists.
    pub grant_mode: String,
    pub allow_tools: Vec<String>,
    pub ask_tools: Vec<String>,
    /// (P6-GL2-4A) A role grant's role and choice; its tool lists are compiled from them.
    pub role_id: Option<String>,
    pub ask_changes: Option<bool>,
    /// The tenant host a tenant-bound connection stores.
    pub tenant_host: Option<String>,
    /// (P5-CALDAV, D-275) The non-secret metadata `url` (an `own_server` connection's discovered
    /// calendar home); other apps ignore it.
    pub server_url: Option<String>,
    /// (P5-WEBHOOK-3, C-911) The core-owned configuration of a send-mode secret-link connection
    /// (an outgoing webhook): non-secret (template, slots, headers with secret *names*); only its
    /// name, note, method and slots are rendered for the agent.
    pub config: Option<serde_json::Value>,
}

/// Active connections the agent holds a grant on, stable order.
pub async fn home_app_connections(
    conn: &mut PgConnection,
    agent: Uuid,
) -> Result<Vec<HomeAppConn>, DbError> {
    Ok(sqlx::query_as(
        "SELECT c.id AS connection_id, c.app_id, c.label, ai.host AS instance_host,
                ai.base_path AS instance_base_path, g.mode AS grant_mode,
                g.allow_tools, g.ask_tools, g.role_id, g.ask_changes, c.tenant_host,
                c.metadata->>'url' AS server_url,
                c.config
         FROM grants g JOIN app_connections c ON c.id = g.connection_id
         LEFT JOIN app_instances ai ON ai.id = c.instance_id
         WHERE g.agent_id = $1 AND c.status = 'active'
         ORDER BY c.app_id, g.created_at, g.id",
    )
    .bind(agent)
    .fetch_all(conn)
    .await?)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct HomePresence {
    pub platform: String,
    pub tenant_label: String,
    pub mode: String,
    pub handle: Option<String>,
    /// The integration's tenant: for a tracker, its server's address.
    pub tenant_ref: String,
}

/// The agent's active presences on usable integrations.
pub async fn home_presences(
    conn: &mut PgConnection,
    agent: Uuid,
) -> Result<Vec<HomePresence>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT i.connector_id AS platform, i.tenant_label, p.mode,
                COALESCE(p.handle, i.shared_bot->>'handle') AS handle, i.tenant_ref
         FROM channel_presences p JOIN channel_integrations i ON i.id = p.integration_id
         JOIN agents a ON a.id = p.agent_id
         WHERE p.agent_id = $1 AND i.status = 'active' AND {served}
           AND (p.status = 'active'
                OR (p.connection_id IS NOT NULL AND p.status = 'needs_attention'
                    AND p.status_reason = 'poll_slowed'))
         ORDER BY i.connector_id, i.tenant_label, p.id",
        served = crate::repo::channel_integrations::served_sql("i", "a.org_id"),
    )))
    .bind(agent)
    .fetch_all(conn)
    .await?)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct HomePeer {
    pub handle: String,
    pub name: String,
    pub own_policy: String,
    pub peer_policy: String,
}

/// Linked agents with the policy of each side.
pub async fn home_peers(conn: &mut PgConnection, agent: Uuid) -> Result<Vec<HomePeer>, DbError> {
    Ok(sqlx::query_as(
        "SELECT o.handle, o.name,
                CASE WHEN l.agent_a_id = $1 THEN l.policy_a ELSE l.policy_b END AS own_policy,
                CASE WHEN l.agent_a_id = $1 THEN l.policy_b ELSE l.policy_a END AS peer_policy
         FROM agent_links l
         JOIN agents o ON o.id = CASE WHEN l.agent_a_id = $1 THEN l.agent_b_id ELSE l.agent_a_id END
         WHERE (l.agent_a_id = $1 OR l.agent_b_id = $1)
           AND l.paused_reason IS NULL
         ORDER BY o.handle, o.id",
    )
    .bind(agent)
    .fetch_all(conn)
    .await?)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct HomeSchedule {
    pub name: String,
    /// `None` for a one-time schedule (P5-SCHED-ONCE).
    pub cron: Option<String>,
    /// (P5-SCHED-ONCE) A pending one-time schedule's instant.
    pub run_at: Option<chrono::DateTime<chrono::Utc>>,
    pub timezone: String,
    pub enabled: bool,
}

pub async fn home_schedules(
    conn: &mut PgConnection,
    agent: Uuid,
) -> Result<Vec<HomeSchedule>, DbError> {
    Ok(sqlx::query_as(
        "SELECT name, cron, run_at, timezone, enabled FROM schedules
         WHERE agent_id = $1 AND completed_at IS NULL
         ORDER BY name, id",
    )
    .bind(agent)
    .fetch_all(conn)
    .await?)
}

#[cfg(test)]
mod sleep_tests {
    use super::*;

    #[test]
    fn outcomes() {
        assert_eq!(
            sleep_outcome("running", false, false, false, false, true),
            SleepOutcome::Requested
        );
        assert_eq!(
            sleep_outcome("starting", false, false, false, false, true),
            SleepOutcome::Requested
        );
        assert_eq!(
            sleep_outcome("running", false, true, false, true, false),
            SleepOutcome::Busy(vec!["turn".into(), "watch".into()])
        );
        assert_eq!(
            sleep_outcome("running", false, false, true, false, false),
            SleepOutcome::Busy(vec!["process".into()])
        );
        assert_eq!(
            sleep_outcome("running", true, true, false, false, false),
            SleepOutcome::AlreadyStopped,
            "a stop already ordered"
        );
        for s in ["stopping", "stopped", "unprovisioned"] {
            assert_eq!(
                sleep_outcome(s, false, false, false, false, false),
                SleepOutcome::AlreadyStopped
            );
        }
        assert_eq!(
            sleep_outcome("failed", false, false, false, false, false),
            SleepOutcome::Failed
        );
    }
}
