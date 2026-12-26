//! Sandbox lifecycle persistence and the due-work claims for arms 1-3
//! (docs/05 §The due-work engine, docs/11 §Lifecycle).
//!
//! Claims follow the `aurora_db::claim` pattern (`UPDATE … WHERE id IN (… FOR UPDATE SKIP
//! LOCKED)` with a lease in `lifecycle_lease_until`) but also set several columns, so they are
//! spelled out here. No network call happens inside a claim.

use crate::DbError;
use crate::repo::sandbox_starts::{self, FinishedStart, Outcome};
use aurora_core::limits;
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgExecutor};
use uuid::Uuid;

/// An agent has a turn that needs its sandbox awake (active turn or `joining` follow-up).
const ACTIVE_TURN: &str = "EXISTS (SELECT 1 FROM turns t WHERE t.agent_id = s.agent_id AND (
        (t.role = 'turn' AND t.status IN ('queued','dispatched','running'))
        OR (t.role = 'followup' AND t.status = 'joining')))";
/// Busy process or armed watch on the current boot (background keep-awake reasons).
const BACKGROUND: &str = "(EXISTS (SELECT 1 FROM processes p WHERE p.sandbox_id = s.id
        AND p.boot_id = s.boot_id AND p.status = 'running' AND p.busy)
    OR EXISTS (SELECT 1 FROM watches w JOIN processes p ON p.id = w.process_id
        WHERE p.sandbox_id = s.id AND p.boot_id = s.boot_id AND w.status = 'armed'))";
/// Seconds since the sandbox last saw engagement or became running, whichever is later (the idle
/// stop's clock); `SandboxView`'s `computer.sleeps_in_secs` reads the same expression
/// (P5-REFINE-4, C-1059).
///
/// (P5-REFINE-20 batch 5, D-416) `greatest`, not `coalesce`: `last_active_at` is stamped when a
/// boot reports `running`, so a computer woken for a session (a terminal open, an SSH channel, a
/// preview: no turn, no engagement) gets the whole idle window to be used. With `coalesce` an old
/// engagement won and the first stop arm after `running` parked the computer again before the
/// session could connect (SSH failed with "did not start in time", the terminal looped). The
/// eviction order (`claim_evict`, longest idle first) reads the same `greatest`.
pub(crate) const ENGAGED_AGE: &str = "extract(epoch from now() - coalesce(greatest(s.last_engaged_at, s.last_active_at), s.created_at))";
const DUE_SCHEDULE: &str = "EXISTS (SELECT 1 FROM schedules sc WHERE sc.agent_id = s.agent_id
        AND sc.enabled AND sc.next_fire_at <= now()
        AND (sc.fire_lease_until IS NULL OR sc.fire_lease_until < now()))";

/// (D-524, C-1192) Whether the `runners` row `{r}` can reach the home of sandbox `s`, which has
/// one recorded. Kubernetes: the same `home_location` (namespace and cluster); where either side
/// does not say, only the runner that holds the home. Any other backend: a volume stays on its
/// host, so only the runner that holds it.
pub(crate) fn reaches_home(r: &str) -> String {
    format!(
        "(s.home_backend = {r}.backend
          AND CASE WHEN s.home_backend = 'kubernetes' AND s.home_location IS NOT NULL
                        AND {r}.capabilities->>'home_location' IS NOT NULL
                   THEN s.home_location = {r}.capabilities->>'home_location'
                   ELSE coalesce(s.home_runner_id = {r}.id, false) END)"
    )
}

/// (D-524) Sandbox `s` is down with a home on record, and no connected runner may start it,
/// reach that home and run the agent's harness (the start arm's conditions): the agent waits.
/// `{online}` and `{harness}` are the placeholders of the replica online window and the default
/// harness id.
pub(crate) fn waits_for_runner(online: &str, harness: &str) -> String {
    format!(
        "(s.home_backend IS NOT NULL AND s.state IN ('unprovisioned','stopped','failed')
          AND NOT EXISTS (SELECT 1 FROM runners hr
              JOIN runner_replicas hp ON hp.runner_id = hr.id AND hp.retired_at IS NULL
                  AND hp.last_seen_at > now() - make_interval(secs => {online})
              WHERE (s.runner_id IS NULL OR s.runner_id = hr.id) AND {reaches}
                AND coalesce(hr.capabilities->'harnesses' ? coalesce(
                    (SELECT ha.harness FROM agents ha WHERE ha.id = s.agent_id), {harness}),
                    false)))",
        reaches = reaches_home("hr"),
    )
}

/// (C-1289) Sandbox `s` is on a boot that typing alone started and nobody has used: no turn was
/// delivered to it and none is waiting, no terminal, SSH, Files or preview session stamped it, and
/// nothing asked for it since it was claimed. The one definition of "unused": the stop arm,
/// eviction, the held give-up, the refresh and the view read it.
pub(crate) fn warm_unused() -> String {
    format!(
        "(s.warm_boot AND NOT {ACTIVE_TURN}
          AND s.terminal_awake_since IS NULL AND s.ssh_awake_since IS NULL
          AND s.files_awake_since IS NULL AND s.preview_awake_since IS NULL
          AND NOT coalesce(s.terminal_wake_at >= s.start_attempt_at, false)
          AND NOT coalesce(s.preview_wake_at >= s.start_attempt_at, false))"
    )
}

/// (C-1289) When an unused warm boot stops: the grace after the last keystroke or after it came
/// up, whichever is later, and at the latest the cap after it came up.
pub(crate) fn warm_unused_until() -> String {
    format!(
        "least(greatest(s.warm_wake_at, s.running_at) + make_interval(secs => {grace}),
               coalesce(s.running_at, now()) + make_interval(secs => {cap}))",
        grace = limits::WARM_GRACE.as_secs(),
        cap = limits::WARM_AWAKE_CAP.as_secs(),
    )
}

/// (C-1289) The keep-awake reason `warm` of sandbox `s`; `idle` is the placeholder of the idle
/// stop's seconds. A computer in use is held only while someone typed within the grace, and no
/// longer than the cap past its idle stop.
pub(crate) fn warm_keep(idle: &str) -> String {
    format!(
        "(CASE WHEN {unused} THEN coalesce(now() < {until}, false)
               ELSE coalesce(now() < s.warm_wake_at + make_interval(secs => {grace}), false)
                    AND {ENGAGED_AGE} < {idle} + {cap}
          END)",
        unused = warm_unused(),
        until = warm_unused_until(),
        grace = limits::WARM_GRACE.as_secs(),
        cap = limits::WARM_AWAKE_CAP.as_secs(),
    )
}

/// Sandbox rows that must exist and may be (re)started by `$1` runner / `$2` replica for the
/// reason `demand`; `$3` is the default harness id. Real starts and warm-ups share it.
/// A claim always names its replica; a NULL `$2` asks about the whole runner ([`pending_start`]).
fn start_eligible(demand: &str) -> String {
    format!(
        "a.kind = 'hosted' AND (s.runner_id IS NULL OR s.runner_id = $1)
         AND (s.home_backend IS NULL
              OR EXISTS (SELECT 1 FROM runners hr WHERE hr.id = $1 AND {reaches}))
         AND ($2::uuid IS NULL OR s.owner_replica_id IS NULL OR s.owner_replica_id = $2)
         AND (s.lifecycle_lease_until IS NULL OR s.lifecycle_lease_until < now())
         AND (s.state IN ('unprovisioned','stopped','starting')
              OR (s.state = 'failed' AND (
                    s.start_failures < 3
                    -- (FIX-025, D-158) after three failures automatic retries stop; a message
                    -- sent after the last failure retries once the backoff has passed.
                    OR EXISTS (SELECT 1 FROM turns t
                        WHERE t.agent_id = s.agent_id AND t.role = 'turn' AND t.status = 'queued'
                          AND coalesce(t.revived_at, t.created_at) > s.updated_at))))
         AND {demand}
         AND NOT {frozen}
         -- (P6-LIM-8, SEC-206) A claimed removal holds the sandbox: its lease is released while a
         -- `pending` order waits, but the claim (the order id) stays until the order is resolved.
         -- A `requested` removal goes first: the start waits for it and then boots an empty home,
         -- but only while some connected runner could carry it out (one that reaches the home and
         -- reports `home_delete`): with none (the API upgraded before the runners), the order
         -- must not stop the agent from starting.
         AND s.home_delete_order_id IS NULL
         AND NOT (s.home_delete_requested_at IS NOT NULL AND s.home_delete_reason = 'requested'
                  AND EXISTS (SELECT 1 FROM runners dr
                      JOIN runner_replicas dp ON dp.runner_id = dr.id AND dp.retired_at IS NULL
                          AND dp.last_seen_at > now() - make_interval(secs => {online})
                      WHERE {deleter_reaches} AND dr.capabilities->>'home_delete' = 'true'))
         AND coalesce((SELECT capabilities->'harnesses' FROM runners WHERE id = $1) ? coalesce(a.harness, $3), false)",
        reaches = reaches_home("hr"),
        deleter_reaches = reaches_home("dr"),
        online = limits::REPLICA_ONLINE_THRESHOLD.as_secs_f64(),
        // (phase 2, RFE-006) Due-work arm 3 skips effectively frozen agents.
        frozen = super::freeze::frozen_agent_sql("a.id"),
    )
}

/// The reasons to start a sandbox: an active turn, a due schedule, a preview or terminal wake
/// demand (`$6` = the wake window in seconds; `a` = the agent, `s` = the sandbox). Shared by the
/// start arm and the removal arm, which yields to a start that is waiting.
pub(crate) fn start_demand() -> String {
    format!(
        "({ACTIVE_TURN} OR {DUE_SCHEDULE} OR {PREVIEW_DEMAND} OR {TERMINAL_DEMAND})",
        // (P4-PRV-1, D-145) a preview request found the sandbox stopped: the demand
        // (`preview_wake_at`, set by the relay resolve) is due work for the wake window. The org
        // must have Port previews on and an active share must exist; a frozen agent never wakes
        // (the start arm's `NOT frozen`) and the hosted check is `a.kind`.
        PREVIEW_DEMAND = "EXISTS (SELECT 1 FROM preview_shares ps
               JOIN organizations po ON po.id = a.org_id
               WHERE ps.agent_id = s.agent_id AND ps.state = 'active'
                 AND s.preview_wake_at > now() - make_interval(secs => $6)
                 AND coalesce((po.settings->'previews_enabled')::bool, false))",
        // (P4-TERM, C-621) a terminal open found the sandbox parked: the demand
        // (`terminal_wake_at`, set by the API route) is due work for the wake window. Hosted
        // agents only (the `a.kind` arm above); a frozen agent never wakes.
        TERMINAL_DEMAND = "s.terminal_wake_at > now() - make_interval(secs => $6)",
    )
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SandboxRow {
    pub id: Uuid,
    pub agent_id: Uuid,
    pub runner_id: Option<Uuid>,
    pub state: String,
    pub owner_replica_id: Option<Uuid>,
    pub channel_replica_id: Option<Uuid>,
    pub boot_id: Option<Uuid>,
    pub home_ref: Option<String>,
    pub stop_reason: Option<String>,
    pub home_applied_generation: i64,
    pub created_at: DateTime<Utc>,
}

const COLS: &str = "id, agent_id, runner_id, state, owner_replica_id, channel_replica_id, boot_id,
    home_ref, stop_reason, home_applied_generation, created_at";

pub async fn get(conn: &mut PgConnection, id: Uuid) -> Result<Option<SandboxRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM sandboxes WHERE id = $1"
    )))
    .bind(id)
    .fetch_optional(conn)
    .await?)
}

/// (FIX-334) Take the sandbox row to the end of the transaction: its boot cannot end meanwhile,
/// and the arms of one computer happen one at a time (their bounds are counts).
pub async fn lock_for_arm(conn: &mut PgConnection, id: Uuid) -> Result<(), DbError> {
    sqlx::query("SELECT 1 FROM sandboxes WHERE id = $1 FOR NO KEY UPDATE")
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Arm 1: sandboxes of this runner whose owner replica is not live move to `replica`.
pub async fn take_over(
    conn: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    online_secs: f64,
) -> Result<u64, DbError> {
    Ok(sqlx::query(
        "UPDATE sandboxes s SET owner_replica_id = $2, updated_at = now()
         WHERE s.runner_id = $1 AND s.owner_replica_id IS NOT NULL AND s.owner_replica_id <> $2
           AND NOT EXISTS (SELECT 1 FROM runner_replicas r WHERE r.id = s.owner_replica_id
               AND r.retired_at IS NULL AND r.last_seen_at > now() - make_interval(secs => $3))",
    )
    .bind(runner)
    .bind(replica)
    .bind(online_secs)
    .execute(conn)
    .await?
    .rows_affected())
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct StopClaim {
    pub sandbox_id: Uuid,
    pub boot_id: Option<Uuid>,
    pub reason: String,
    /// (C-1289) A warm boot that is stopped without having been used.
    pub unused_warm: bool,
}

/// (C-1289) Counts the warm-ups among `claims` that nobody used.
async fn count_unused_warm(conn: &mut PgConnection, claims: &[StopClaim]) -> Result<(), DbError> {
    let boots: Vec<Uuid> = claims
        .iter()
        .filter(|c| c.unused_warm)
        .filter_map(|c| c.boot_id)
        .collect();
    if boots.is_empty() {
        return Ok(());
    }
    sandbox_starts::mark_warm_unused(conn, &boots).await
}

/// Arm 2: requested stop/restart, idle park, background cap, and stalled `stopping` re-drives.
/// `awake_cap_secs` is `previews.awake_cap_secs` and `terminal_awake_cap_secs` is
/// `terminal.awake_cap_secs`: the per-boot bounds of the keep-awake reasons `preview` and
/// `terminal` (FIX-116: separate clocks, each from its own key).
#[allow(clippy::too_many_arguments)]
pub async fn claim_stops(
    conn: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    idle_secs: f64,
    cap_secs: f64,
    lease_secs: f64,
    awake_cap_secs: f64,
    terminal_awake_cap_secs: f64,
    files_awake_cap_secs: f64,
    ssh_awake_cap_secs: f64,
    limit: i64,
) -> Result<Vec<StopClaim>, DbError> {
    let sql = format!(
        "WITH cand AS (
           SELECT s.id,
             CASE
               WHEN s.state = 'stopping' THEN coalesce(s.stop_reason, 'idle')
               WHEN {frozen} THEN 'frozen'
               WHEN s.restart_requested_at IS NOT NULL THEN 'restart'
               WHEN s.stop_requested_at IS NOT NULL THEN coalesce(s.stop_reason, 'idle')
               WHEN {ACTIVE_TURN} THEN NULL
               -- (P4-PRV-1, D-145) keep-awake reason `preview`: stream activity refreshes
               -- `preview_active_until`; the cap (`preview_awake_since`) bounds a boot, so an
               -- open WebSocket cannot hold the sandbox awake forever.
               -- (P4-TERM, C-620) keep-awake reason `terminal` in the same shape: byte activity
               -- refreshes `terminal_active_until`, bounded by the same cap clock per boot.
               -- (P5-FILES-1, C-900) keep-awake reason `files`: the API's request stamp, own cap.
               -- (P4-SSH-2, C-796) keep-awake reason `ssh`: the runner's stamp, own cap clock.
               -- (C-1289) keep-awake reason `warm`: someone is typing. When it has ended, a warm
               -- boot nobody used stops at once: it gets no idle window.
               WHEN {PREVIEW_KEEP} OR {TERMINAL_KEEP} OR {FILES_KEEP} OR {SSH_KEEP}
                   OR {warm_keep} THEN NULL
               WHEN {warm_unused} THEN 'idle'
               WHEN {BACKGROUND} THEN CASE WHEN {ENGAGED_AGE} >= $4 THEN 'cap' END
               WHEN {ENGAGED_AGE} >= $3 THEN 'idle'
             END AS reason,
             {warm_unused} AS unused_warm
           FROM sandboxes s
           WHERE s.runner_id = $1 AND s.owner_replica_id = $2
             AND (s.state = 'running' OR (s.state = 'stopping'
                  AND (s.lifecycle_lease_until IS NULL OR s.lifecycle_lease_until < now())))
         ), pick AS (
           SELECT s.id, c.reason, c.unused_warm FROM cand c JOIN sandboxes s ON s.id = c.id
           WHERE c.reason IS NOT NULL ORDER BY s.updated_at LIMIT $5
           FOR UPDATE OF s SKIP LOCKED)
         UPDATE sandboxes s SET state = 'stopping', stop_reason = p.reason,
             -- (C-1289) a keystroke from before the stop does not start it again; one typed
             -- while it stops does.
             warm_wake_at = CASE WHEN s.state = 'running' THEN NULL ELSE s.warm_wake_at END,
             lifecycle_lease_until = now() + make_interval(secs => $6), updated_at = now()
         FROM pick p WHERE s.id = p.id AND s.state IN ('running','stopping')
         RETURNING s.id AS sandbox_id, s.boot_id, p.reason, p.unused_warm",
        // (phase 2, RFE-006) A frozen agent's sandbox is parked regardless of keep-awake reasons.
        frozen = super::freeze::frozen_agent_sql("s.agent_id"),
        warm_keep = warm_keep("$3"),
        warm_unused = warm_unused(),
        // (P4-PRV-1) `preview_active_until > now()` (relay heartbeat) and the boot's cap clock:
        // `preview_awake_since` was set at the boot's first heartbeat and `now() - it` must still
        // be under `PREVIEW_AWAKE_CAP` ($7).
        PREVIEW_KEEP = "s.preview_active_until > now() \
             AND (s.preview_awake_since IS NULL \
                  OR now() - s.preview_awake_since < make_interval(secs => $7))",
        // (P4-TERM, C-620; FIX-116) the terminal's stamp and its own cap clock ($8 =
        // `terminal.awake_cap_secs`, no longer the preview cap).
        TERMINAL_KEEP = "s.terminal_active_until > now() \
             AND (s.terminal_awake_since IS NULL \
                  OR now() - s.terminal_awake_since < make_interval(secs => $8))",
        FILES_KEEP = "s.files_active_until > now() \
             AND (s.files_awake_since IS NULL \
                  OR now() - s.files_awake_since < make_interval(secs => $9))",
        SSH_KEEP = "s.ssh_active_until > now() \
             AND (s.ssh_awake_since IS NULL \
                  OR now() - s.ssh_awake_since < make_interval(secs => $10))",
    );
    let claims: Vec<StopClaim> = sqlx::query_as(sqlx::AssertSqlSafe(&*sql))
        .bind(runner)
        .bind(replica)
        .bind(idle_secs)
        .bind(cap_secs)
        .bind(limit)
        .bind(lease_secs)
        .bind(awake_cap_secs)
        .bind(terminal_awake_cap_secs)
        .bind(files_awake_cap_secs)
        .bind(ssh_awake_cap_secs)
        .fetch_all(&mut *conn)
        .await?;
    count_unused_warm(conn, &claims).await?;
    Ok(claims)
}

/// Arm 2 eviction, at most one computer per call; `free` = the runner's free slots, read under
/// [`lock_runner`]. A warm-up nobody has used goes first ([`claim_evict_warm`]): when a start
/// waits and there is no free slot or the held-awake `ceiling` is exceeded, or a start is already
/// held for room. Otherwise, when a start this replica may claim waits and
/// running-but-not-working sandboxes exceed the ceiling, the longest-idle one stops (`evict`).
#[allow(clippy::too_many_arguments)]
pub async fn claim_evict(
    conn: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    ceiling: i64,
    free: i64,
    default_harness: &str,
    lease_secs: f64,
    wake_window_secs: f64,
) -> Result<Option<StopClaim>, DbError> {
    let held: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM sandboxes s WHERE s.runner_id = $1 AND s.state = 'running'
         AND NOT {ACTIVE_TURN}"
    )))
    .bind(runner)
    .fetch_one(&mut *conn)
    .await?;
    let over = held > ceiling;
    // A start another replica of the runner owns waits for the same slots.
    let waiting = (free == 0 || over)
        && pending_start(conn, runner, None, default_harness, wake_window_secs).await?;
    let warm = claim_evict_warm(conn, runner, replica, waiting, lease_secs).await?;
    if warm.is_some() {
        return Ok(warm);
    }
    if !over
        || !pending_start(
            conn,
            runner,
            Some(replica),
            default_harness,
            wake_window_secs,
        )
        .await?
    {
        return Ok(None);
    }
    // (C-1289) a warm boot nobody used goes before any computer somebody used.
    let claim: Option<StopClaim> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "WITH pick AS (SELECT s.id, {unused} AS unused_warm FROM sandboxes s
             WHERE s.runner_id = $1 AND s.owner_replica_id = $2 AND s.state = 'running'
               AND NOT {ACTIVE_TURN}
             ORDER BY 2 DESC,
                 coalesce(greatest(s.last_engaged_at, s.last_active_at), s.created_at)
             LIMIT 1 FOR UPDATE SKIP LOCKED)
         UPDATE sandboxes s SET state = 'stopping', stop_reason = 'evict', warm_wake_at = NULL,
             lifecycle_lease_until = now() + make_interval(secs => $3), updated_at = now()
         FROM pick p WHERE s.id = p.id
         RETURNING s.id AS sandbox_id, s.boot_id, 'evict'::text AS reason, p.unused_warm",
        unused = warm_unused(),
    )))
    .bind(runner)
    .bind(replica)
    .bind(lease_secs)
    .fetch_optional(&mut *conn)
    .await?;
    count_unused_warm(conn, claim.as_slice()).await?;
    Ok(claim)
}

/// Is a start waiting for this runner (ignoring capacity)? With a `replica`, only one that
/// replica may claim.
pub async fn pending_start(
    conn: &mut PgConnection,
    runner: Uuid,
    replica: Option<Uuid>,
    default_harness: &str,
    wake_window_secs: f64,
) -> Result<bool, DbError> {
    // `start_eligible()` is shared with `claim_starts`, where `$4`/`$5` are the limit and the
    // lease and `$6` the wake window: bind the unused `$4`/`$5` so `$6` stays the wake window.
    // A warm-up is not a start anyone waits for: it is not in `start_demand`, so it evicts nothing.
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM sandboxes s JOIN agents a ON a.id = s.agent_id
                        WHERE {})",
        start_eligible(&start_demand())
    )))
    .bind(runner)
    .bind(replica)
    .bind(default_harness)
    .bind(0_i64)
    .bind(0_f64)
    .bind(wake_window_secs)
    .fetch_one(conn)
    .await?)
}

/// (P4-TERM, C-620) The keep-awake stamp of reason `terminal`: the runner sends it while a
/// terminal session carries bytes. `now() + TERMINAL_AWAKE_GRACE` on each stamp; the cap clock
/// (`terminal_awake_since`) starts at the boot's first session byte. Never a turn, never an
/// engagement stamp — the same shape as the relay's `keep_preview_awake`.
pub async fn keep_terminal_awake<'e, E: PgExecutor<'e>>(
    exec: E,
    sandbox: Uuid,
    grace_secs: i64,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE sandboxes SET terminal_active_until = now() + make_interval(secs => $2), \
             terminal_awake_since = coalesce(terminal_awake_since, now()), updated_at = now() \
           WHERE id = $1",
    )
    .bind(sandbox)
    .bind(grace_secs)
    .execute(exec)
    .await?;
    Ok(())
}

/// (P4-SSH-2, C-796) The keep-awake stamp of reason `ssh`: the runner stamps it while an SSH
/// channel carries bytes. `now() + grace`; the cap clock (`ssh_awake_since`) starts at the
/// boot's first stamp. Never a turn, never an engagement stamp. `false` when the sandbox is
/// not running.
pub async fn keep_ssh_awake<'e, E: PgExecutor<'e>>(
    exec: E,
    sandbox: Uuid,
    grace_secs: i64,
) -> Result<bool, DbError> {
    Ok(sqlx::query(
        "UPDATE sandboxes SET ssh_active_until = now() + make_interval(secs => $2), \
             ssh_awake_since = coalesce(ssh_awake_since, now()), updated_at = now() \
           WHERE id = $1 AND state = 'running'",
    )
    .bind(sandbox)
    .bind(grace_secs)
    .execute(exec)
    .await?
    .rows_affected()
        == 1)
}

/// (FIX-199, D-434, C-794) The `ssh` stamp of a live client, from the terminator's heartbeat:
/// the same column and cap clock as [`keep_ssh_awake`], for the agent's running sandbox, and
/// only when the current stamp has less than half a grace left. A heartbeat every 30 s per
/// session therefore costs at most one write per half grace per computer. `true` when stamped.
pub async fn keep_ssh_awake_for_agent<'e, E: PgExecutor<'e>>(
    exec: E,
    agent: Uuid,
    grace_secs: i64,
) -> Result<bool, DbError> {
    Ok(sqlx::query(
        "UPDATE sandboxes SET ssh_active_until = now() + make_interval(secs => $2), \
             ssh_awake_since = coalesce(ssh_awake_since, now()), updated_at = now() \
           WHERE agent_id = $1 AND state = 'running' \
             AND (ssh_active_until IS NULL \
                  OR ssh_active_until < now() + make_interval(secs => $2 / 2))",
    )
    .bind(agent)
    .bind(grace_secs)
    .execute(exec)
    .await?
    .rows_affected()
        >= 1)
}

/// (P5-FILES-1, C-900) The keep-awake stamp of reason `files`: the API stamps it on a Files
/// request on a running sandbox. `now() + grace`; the cap clock (`files_awake_since`) starts at
/// the boot's first stamp. Never a turn, never an engagement stamp.
pub async fn keep_files_awake<'e, E: PgExecutor<'e>>(
    exec: E,
    sandbox: Uuid,
    grace_secs: i64,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE sandboxes SET files_active_until = now() + make_interval(secs => $2), \
             files_awake_since = coalesce(files_awake_since, now()), updated_at = now() \
           WHERE id = $1 AND state = 'running'",
    )
    .bind(sandbox)
    .bind(grace_secs)
    .execute(exec)
    .await?;
    Ok(())
}

/// (P4-TERM, C-621) Set the wake demand (`terminal_wake_at`): a terminal open found the
/// sandbox parked; the start arm treats it as due work for `TERMINAL_WAKE_WINDOW`.
pub async fn set_terminal_wake<'e, E: PgExecutor<'e>>(
    exec: E,
    sandbox: Uuid,
) -> Result<(), DbError> {
    sqlx::query("UPDATE sandboxes SET terminal_wake_at = now(), updated_at = now() WHERE id = $1")
        .bind(sandbox)
        .execute(exec)
        .await?;
    Ok(())
}

/// Sandbox rows are created with hosted agents; this heals agents that lack one but need it.
pub async fn ensure_rows(conn: &mut PgConnection) -> Result<u64, DbError> {
    Ok(sqlx::query(
        "INSERT INTO sandboxes (id, agent_id, state)
         SELECT gen_random_uuid(), a.id, 'unprovisioned' FROM agents a
         WHERE a.kind = 'hosted' AND NOT EXISTS (SELECT 1 FROM sandboxes x WHERE x.agent_id = a.id)
           AND (EXISTS (SELECT 1 FROM turns t WHERE t.agent_id = a.id AND (
                  (t.role = 'turn' AND t.status IN ('queued','dispatched','running'))
                  OR (t.role = 'followup' AND t.status = 'joining')))
                OR EXISTS (SELECT 1 FROM schedules sc WHERE sc.agent_id = a.id AND sc.enabled
                  AND sc.next_fire_at <= now()))
         LIMIT 16
         ON CONFLICT (agent_id) DO NOTHING",
    )
    .execute(conn)
    .await?
    .rows_affected())
}

/// Serialise capacity decisions of one runner inside the current transaction.
pub async fn lock_runner(conn: &mut PgConnection, runner: Uuid) -> Result<(), DbError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))")
        .bind(runner)
        .execute(conn)
        .await?;
    Ok(())
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct StartClaim {
    pub sandbox_id: Uuid,
    pub agent_id: Uuid,
    /// (C-1289) Claimed for a keystroke alone.
    pub warm: bool,
}

/// Arm 3: claim up to `limit` sandboxes to start on this runner.
pub async fn claim_starts(
    conn: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    default_harness: &str,
    limit: i64,
    lease_secs: f64,
    wake_window_secs: f64,
) -> Result<Vec<StartClaim>, DbError> {
    claim(
        conn,
        runner,
        replica,
        default_harness,
        limit,
        lease_secs,
        wake_window_secs,
        &start_eligible(&start_demand()),
        "coalesce(s.last_engaged_at, s.created_at)",
        false,
    )
    .await
}

/// (C-1289, SEC-217) Claim up to `limit` sleeping computers someone is typing to. The caller
/// claims the real starts first, under the same runner lock, and leaves one slot of the rest free.
/// Only a computer at rest with no failed start and no removal order of its files; one with a real
/// reason to start is left to [`claim_starts`].
pub async fn claim_warm_starts(
    conn: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    default_harness: &str,
    limit: i64,
    lease_secs: f64,
    wake_window_secs: f64,
) -> Result<Vec<StartClaim>, DbError> {
    let demand = format!(
        "s.warm_wake_at > now() - make_interval(secs => {window})
         -- A wake demand never set is NULL: that is no demand, not an unknown one.
         AND NOT coalesce({real}, false)
         AND s.state IN ('unprovisioned','stopped') AND s.start_failures = 0
         AND s.home_delete_requested_at IS NULL
         -- No warm-up into a runner or cluster that a start somebody wants is waiting for.
         AND NOT {held}
         -- The hourly budget, counted on the starts themselves.
         AND (SELECT count(*) FROM sandbox_starts ws WHERE ws.agent_id = s.agent_id AND ws.warm
                AND ws.claimed_at > now() - interval '1 hour') < {budget}",
        window = limits::WARM_WAKE_WINDOW.as_secs(),
        real = start_demand(),
        held = real_start_held(),
        budget = limits::WARM_STARTS_PER_AGENT_HOUR,
    );
    claim(
        conn,
        runner,
        replica,
        default_harness,
        limit,
        lease_secs,
        wake_window_secs,
        &start_eligible(&demand),
        "s.warm_wake_at",
        true,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn claim(
    conn: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    default_harness: &str,
    limit: i64,
    lease_secs: f64,
    wake_window_secs: f64,
    eligible: &str,
    order: &str,
    warm: bool,
) -> Result<Vec<StartClaim>, DbError> {
    let sql = format!(
        "WITH cand AS (SELECT s.id FROM sandboxes s JOIN agents a ON a.id = s.agent_id
             WHERE {eligible}
             ORDER BY {order}, s.id
             LIMIT $4 FOR UPDATE OF s SKIP LOCKED)
         UPDATE sandboxes s SET state = 'starting', runner_id = $1, owner_replica_id = $2,
             -- (FIX-093) the attempt clock starts at the claim (not at the previous boot's stamp);
             -- a re-claim of a still-`starting` row keeps it, so the deadline cannot be renewed.
             start_attempt_at = CASE WHEN s.state = 'starting' THEN s.start_attempt_at ELSE now() END,
             -- (P6-LIM-8, SEC-206 (1)) A wake wins: an idle removal order no runner has claimed is
             -- cancelled by the start. (A `requested` one is never eligible here; it goes first.)
             home_delete_requested_at = CASE WHEN s.home_delete_reason = 'idle'
                 AND s.home_delete_order_id IS NULL THEN NULL ELSE s.home_delete_requested_at END,
             home_delete_reason = CASE WHEN s.home_delete_reason = 'idle'
                 AND s.home_delete_order_id IS NULL THEN NULL ELSE s.home_delete_reason END,
             lifecycle_lease_until = now() + make_interval(secs => $5), updated_at = now()
         FROM cand WHERE s.id = cand.id
         RETURNING s.id AS sandbox_id, s.agent_id, $7 AS warm"
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(&*sql))
        .bind(runner)
        .bind(replica)
        .bind(default_harness)
        .bind(limit)
        .bind(lease_secs)
        .bind(wake_window_secs)
        .bind(warm)
        .fetch_all(conn)
        .await?)
}

/// (C-1289) What the warm route needs of a computer, its row held to the end of the caller's
/// transaction: two people typing are served one after the other.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct WarmTarget {
    pub sandbox_id: Uuid,
    pub state: String,
    pub start_failures: i32,
    /// A removal of its files is ordered, claimed or not.
    pub removal_ordered: bool,
    /// A keystroke younger than the wake window is already on record.
    pub asked: bool,
}

pub async fn warm_target(
    conn: &mut PgConnection,
    agent: Uuid,
) -> Result<Option<WarmTarget>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id AS sandbox_id, state, start_failures,
                (home_delete_requested_at IS NOT NULL OR home_delete_order_id IS NOT NULL)
                    AS removal_ordered,
                coalesce(warm_wake_at > now() - make_interval(secs => $2), false) AS asked
         FROM sandboxes WHERE agent_id = $1 FOR NO KEY UPDATE",
    )
    .bind(agent)
    .bind(limits::WARM_WAKE_WINDOW.as_secs_f64())
    .fetch_optional(conn)
    .await?)
}

/// (C-1289) Record a keystroke for a computer that is down.
pub async fn set_warm_wake(conn: &mut PgConnection, sandbox: Uuid) -> Result<(), DbError> {
    sqlx::query("UPDATE sandboxes SET warm_wake_at = now(), updated_at = now() WHERE id = $1")
        .bind(sandbox)
        .execute(conn)
        .await?;
    Ok(())
}

/// (C-1289) Record a keystroke for a computer that is up, only where it matters: a warm boot
/// nobody has used yet, or one whose idle stop (`idle_secs`) is less than the grace and a window
/// away. Otherwise nothing is written.
pub async fn refresh_warm_wake(
    conn: &mut PgConnection,
    sandbox: Uuid,
    idle_secs: f64,
) -> Result<(), DbError> {
    let near = limits::WARM_GRACE.as_secs() + limits::WARM_WAKE_WINDOW.as_secs();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE sandboxes s SET warm_wake_at = now(), updated_at = now()
         WHERE s.id = $1
           AND ({unused} OR (s.state = 'running' AND {ENGAGED_AGE} > $2 - {near}))",
        unused = warm_unused(),
    )))
    .bind(sandbox)
    .bind(idle_secs)
    .execute(conn)
    .await?;
    Ok(())
}

/// (C-1289) Wake was pressed on a computer that is coming up or up: the person asked for it, so it
/// has the ordinary idle time.
pub async fn keep_warm_boot<'e, E: PgExecutor<'e>>(exec: E, agent: Uuid) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE sandboxes SET warm_boot = false, updated_at = now()
         WHERE agent_id = $1 AND warm_boot AND state IN ('starting','running')",
    )
    .bind(agent)
    .execute(exec)
    .await?;
    Ok(())
}

/// (C-1289) Whether a start that ended with `code` while its last phase was `phase` only found no
/// room: the runner's capacity wait expired, or the start bound was reached while it still waited.
fn found_no_room(code: &str, phase: Option<&str>) -> bool {
    code == "at_capacity"
        || (code == "sandbox_start_failed" && phase == Some(PHASE_WAITING_CAPACITY))
}

/// (C-1289) The end of a warm-up that found no room: counted as unused when nobody wanted it, and
/// the keystroke that asked for it is spent, so it is not tried again by itself.
async fn end_warm_without_room(
    conn: &mut PgConnection,
    sandbox: Uuid,
    boot: Uuid,
) -> Result<(), DbError> {
    let unused: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "UPDATE sandboxes s SET warm_wake_at = NULL, updated_at = now() WHERE s.id = $1
         RETURNING {unused}",
        unused = warm_unused(),
    )))
    .bind(sandbox)
    .fetch_one(&mut *conn)
    .await?;
    if unused {
        sandbox_starts::mark_warm_unused(conn, &[boot]).await?;
    }
    Ok(())
}

/// (C-1289) A start somebody wants is being held for room on runner `$1`.
fn real_start_held() -> String {
    format!(
        "EXISTS (SELECT 1 FROM sandboxes s WHERE s.runner_id = $1 AND s.state = 'starting'
             AND s.start_phase = '{PHASE_WAITING_CAPACITY}' AND NOT {unused})",
        unused = warm_unused(),
    )
}

/// (C-1289, SEC-217) Stops one of this replica's warm-ups nobody has used, `starting` ones
/// included: when a real start is `waiting` for the room, or one is already held for room on the
/// runner. Nothing while a computer of the runner is stopping: its slot is about to be free.
async fn claim_evict_warm(
    conn: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    waiting: bool,
    lease_secs: f64,
) -> Result<Option<StopClaim>, DbError> {
    let claim: Option<StopClaim> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "WITH pick AS (SELECT s.id FROM sandboxes s
             WHERE s.runner_id = $1 AND s.owner_replica_id = $2
               AND s.state IN ('starting','running') AND {unused}
               AND ($4 OR {held})
               AND NOT EXISTS (SELECT 1 FROM sandboxes o
                   WHERE o.runner_id = $1 AND o.state = 'stopping')
             ORDER BY s.warm_wake_at
             LIMIT 1 FOR UPDATE SKIP LOCKED)
         UPDATE sandboxes s SET state = 'stopping', stop_reason = 'evict', warm_wake_at = NULL,
             lifecycle_lease_until = now() + make_interval(secs => $3), updated_at = now()
         FROM pick p WHERE s.id = p.id
         RETURNING s.id AS sandbox_id, s.boot_id, 'evict'::text AS reason, true AS unused_warm",
        unused = warm_unused(),
        held = real_start_held(),
    )))
    .bind(runner)
    .bind(replica)
    .bind(lease_secs)
    .bind(waiting)
    .fetch_optional(&mut *conn)
    .await?;
    count_unused_warm(conn, claim.as_slice()).await?;
    Ok(claim)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct StartAgent {
    pub org_id: Uuid,
    pub workspace_id: Uuid,
    pub handle: String,
    pub name: String,
    pub harness: Option<String>,
    pub resource_overrides: Option<serde_json::Value>,
    pub home_ref: Option<String>,
}

pub async fn start_agent(
    conn: &mut PgConnection,
    sandbox: Uuid,
) -> Result<Option<StartAgent>, DbError> {
    Ok(sqlx::query_as(
        "SELECT a.org_id, a.workspace_id, a.handle, a.name, a.harness, a.resource_overrides, s.home_ref
         FROM sandboxes s JOIN agents a ON a.id = s.agent_id WHERE s.id = $1",
    )
    .bind(sandbox)
    .fetch_optional(conn)
    .await?)
}

/// Stamp the per-boot fields of a freshly claimed start and mint its boot credential.
/// Returns the ids of the previous boot credentials that were revoked, and the previous boot's
/// start if it had not ended (a start claimed again).
#[allow(clippy::too_many_arguments)]
pub async fn begin_boot(
    conn: &mut PgConnection,
    sandbox: Uuid,
    agent: Uuid,
    boot_id: Uuid,
    bootstrap_hash: &[u8],
    home_ref: &str,
    profile: &serde_json::Value,
    boot_hash: &[u8],
    boot_prefix: &str,
    capabilities: &[String],
    warm: bool,
) -> Result<(Vec<Uuid>, Option<FinishedStart>), DbError> {
    let previous: Option<Uuid> =
        sqlx::query_scalar("SELECT boot_id FROM sandboxes WHERE id = $1 FOR UPDATE")
            .bind(sandbox)
            .fetch_one(&mut *conn)
            .await?;
    let superseded = match previous {
        Some(p) => sandbox_starts::finish(conn, p, Outcome::Stopped).await?,
        None => None,
    };
    sqlx::query(
        "UPDATE sandboxes SET boot_id = $2, bootstrap_token_hash = $3, bootstrap_used_at = NULL,
             channel_held_at = NULL, channel_replica_id = NULL, listening_ports = '{}', home_applied_generation = 0,
             stop_reason = NULL, stop_requested_at = NULL, restart_requested_at = NULL,
             failure_code = NULL, failure_message = NULL, container_ref = NULL, home_ref = $4,
             resource_profile = $5::jsonb, warm_boot = $6,
             start_attempt_at = now(), start_phase = 'claimed', start_detail = NULL,
             start_events = '[]'::jsonb, start_progress_at = NULL, running_at = NULL,
             start_log = '[]'::jsonb,
             -- (P4-PRV-1) every new boot restarts the preview keep-awake cap clock.
             preview_awake_since = NULL, preview_start_requested_at = NULL,
             -- (P4-TERM, C-620) and the terminal's.
             terminal_awake_since = NULL, terminal_active_until = NULL,
             files_awake_since = NULL, files_active_until = NULL,
             ssh_awake_since = NULL, ssh_active_until = NULL,
             updated_at = now()
         WHERE id = $1",
    )
    .bind(sandbox)
    .bind(boot_id)
    .bind(bootstrap_hash)
    .bind(home_ref)
    .bind(profile)
    .bind(warm)
    .execute(&mut *conn)
    .await?;
    sandbox_starts::insert(conn, sandbox, boot_id).await?;
    let revoked = revoke_boot_credentials(conn, agent, None).await?;
    sqlx::query(
        "INSERT INTO gateway_credentials (id, kind, token_hash, display_prefix, agent_id, boot_id, capabilities)
         VALUES ($1,'boot',$2,$3,$4,$5,$6)",
    )
    .bind(Uuid::now_v7())
    .bind(boot_hash)
    .bind(boot_prefix)
    .bind(agent)
    .bind(boot_id)
    .bind(capabilities)
    .execute(conn)
    .await?;
    Ok((revoked, superseded))
}

/// Revoke live boot credentials of the agent (optionally only those of `boot`).
pub async fn revoke_boot_credentials(
    conn: &mut PgConnection,
    agent: Uuid,
    boot: Option<Uuid>,
) -> Result<Vec<Uuid>, DbError> {
    Ok(sqlx::query_scalar(
        "UPDATE gateway_credentials SET revoked_at = now(), updated_at = now()
         WHERE agent_id = $1 AND kind = 'boot' AND revoked_at IS NULL
           AND ($2::uuid IS NULL OR boot_id = $2)
         RETURNING id",
    )
    .bind(agent)
    .bind(boot)
    .fetch_all(conn)
    .await?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    Applied,
    Duplicate,
    Fenced,
}

#[derive(Debug, Clone)]
pub struct StatusUpdate<'a> {
    /// `running`, `stopped`, `failed`, `held` or (FIX-025) `starting`.
    pub state: &'a str,
    pub container_ref: Option<&'a str>,
    pub reason_code: Option<&'a str>,
    pub message: Option<&'a str>,
    /// (FIX-025, C-580) Substrate warning events (already bounded by the protocol).
    pub events: &'a [String],
    /// (FIX-025, D-158) A `starting`/`held` progress report renews the start lease to at least
    /// `now() + lease_secs`.
    pub lease_secs: f64,
}

/// (FIX-025) Phase recorded for a `held` report (the runner waits for capacity).
pub const PHASE_WAITING_CAPACITY: &str = "waiting_capacity";
/// (FIX-025) Phase after the runner reported the container running: the supervisor must connect.
pub const PHASE_WAITING_SUPERVISOR: &str = "waiting_supervisor";
/// (FIX-025) Phase before any runner progress: the start item is claimed, not yet acknowledged.
pub const PHASE_CLAIMED: &str = "claimed";

/// Phase vocabulary accepted from a runner; anything else is stored as `starting`.
const RUNNER_PHASES: [&str; 8] = [
    "queued",
    "provisioning",
    "waiting_capacity",
    "scheduling",
    "pulling",
    "creating",
    "pending",
    "starting",
];

/// (FIX-025, C-583) Running sandboxes whose supervisor never connected (`bootstrap_used_at`
/// unset) within `secs` of the runner's `running` report: `(sandbox, boot, start_detail)`.
pub async fn hello_overdue(
    conn: &mut PgConnection,
    secs: f64,
    limit: i64,
) -> Result<Vec<(Uuid, Uuid, Option<String>)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, boot_id, start_detail FROM sandboxes
         WHERE state = 'running' AND bootstrap_used_at IS NULL AND boot_id IS NOT NULL
           AND running_at < now() - make_interval(secs => $1)
         ORDER BY running_at LIMIT $2",
    )
    .bind(secs)
    .bind(limit)
    .fetch_all(conn)
    .await?)
}

/// (FIX-093, C-580) A `starting` attempt with no waiting turn needs a deadline too (due schedules,
/// preview and terminal demand claim starts as well).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct StaleStart {
    pub sandbox_id: Uuid,
    pub boot_id: Uuid,
    pub runner_live: bool,
    pub start_phase: Option<String>,
    pub start_detail: Option<String>,
}

/// (FIX-093, C-580) `starting` sandboxes whose attempt is older than `secs` (the readiness
/// deadline), or whose lifecycle lease lapsed while the runner holding them is no longer live
/// (replica seen within `online_secs`). No locks: `fail_attempt` fences.
pub async fn stale_starts(
    conn: &mut PgConnection,
    secs: f64,
    online_secs: f64,
    limit: i64,
) -> Result<Vec<StaleStart>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id AS sandbox_id, boot_id, runner_live, start_phase, start_detail FROM (
             SELECT s.id, s.boot_id, s.start_phase, s.start_detail, s.start_attempt_at,
                    s.lifecycle_lease_until,
                    EXISTS (SELECT 1 FROM runner_replicas rr WHERE rr.runner_id = s.runner_id
                        AND rr.retired_at IS NULL
                        AND rr.last_seen_at > now() - make_interval(secs => $2)) AS runner_live
             FROM sandboxes s WHERE s.state = 'starting' AND s.boot_id IS NOT NULL) x
         WHERE (start_attempt_at < now() - make_interval(secs => $1))
            OR (NOT runner_live AND (lifecycle_lease_until IS NULL OR lifecycle_lease_until < now()))
         ORDER BY start_attempt_at NULLS FIRST LIMIT $3",
    )
    .bind(secs)
    .bind(online_secs)
    .bind(limit)
    .fetch_all(conn)
    .await?)
}

/// (FIX-093) Whether the sandbox is ready for dispatch right now (supervisor connected, channel
/// held, harness ready, home synced) — the predicate `fail_attempt` fences on. Call inside the
/// transaction that holds the sandbox row.
pub async fn is_ready(conn: &mut PgConnection, sandbox: Uuid) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT coalesce(bool_or(s.state = 'running' AND s.bootstrap_used_at IS NOT NULL
                AND s.channel_replica_id IS NOT NULL AND s.resource_profile ? 'harness'
                AND s.home_applied_generation >=
                    (a.home_sync_generation + w.home_sync_generation + 1)), false)
         FROM sandboxes s JOIN agents a ON a.id = s.agent_id JOIN workspaces w ON w.id = a.workspace_id
         WHERE s.id = $1",
    )
    .bind(sandbox)
    .fetch_one(conn)
    .await?)
}

/// (FIX-071) The hello-overdue give-up: `fail_attempt`, additionally fenced on the supervisor
/// still not having connected — the predicate `hello_overdue` selects on (`running`,
/// `bootstrap_used_at IS NULL`). The row is locked first (held to the end of the caller's
/// transaction), so a supervisor that connected between the selection and this update leaves the
/// sandbox to the ordinary readiness deadline, which names the correct later-phase reason.
/// Call inside a transaction.
pub async fn fail_attempt_unconnected(
    conn: &mut PgConnection,
    sandbox: Uuid,
    boot: Uuid,
    code: &str,
    message: &str,
) -> Result<Option<GaveUp>, DbError> {
    fail_attempt_unconnected_detail(conn, sandbox, boot, code, message, message).await
}

/// [`fail_attempt_unconnected`] with a separate `admin_message` for the start log and the admin
/// start-failure rows (FIX-093: it may name the runner endpoint, the member text never does).
pub async fn fail_attempt_unconnected_detail(
    conn: &mut PgConnection,
    sandbox: Uuid,
    boot: Uuid,
    code: &str,
    message: &str,
    admin_message: &str,
) -> Result<Option<GaveUp>, DbError> {
    let still: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM sandboxes
         WHERE id = $1 AND boot_id = $2 AND state = 'running' AND bootstrap_used_at IS NULL
         FOR UPDATE",
    )
    .bind(sandbox)
    .bind(boot)
    .fetch_optional(&mut *conn)
    .await?;
    if still.is_none() {
        return Ok(None);
    }
    fail_attempt_detail(conn, sandbox, boot, code, message, false, admin_message).await
}

/// (FIX-025, D-158) The API gives up on the current start attempt of `boot`: the sandbox moves to
/// `stopping` (reason `failure`, lease cleared so arm 2 sends the stop at the next poll) with the
/// failure recorded; the `stopped` report then lands it in `failed` with the backoff. Fenced on
/// state `starting`/`running` and the boot, and (FIX-058) on "still not ready": a sandbox that
/// became ready between the sweep's snapshot and this update (supervisor connected, channel held,
/// harness ready, home synced) is left alone.
///
/// (FIX-058) With `runner_gone` — no live runner holds the sandbox, so nothing would ever send the
/// stop — the attempt ends terminally instead: the sandbox goes straight to `failed` with the
/// backoff `apply_status` uses for a `failed` report (the boot ends, its credentials are
/// revoked), and a `stopping` row is resolved the same way instead of wedging. Returns `None`
/// when nothing changed.
pub async fn fail_attempt(
    conn: &mut PgConnection,
    sandbox: Uuid,
    boot: Uuid,
    code: &str,
    message: &str,
    runner_gone: bool,
) -> Result<Option<GaveUp>, DbError> {
    fail_attempt_detail(conn, sandbox, boot, code, message, runner_gone, message).await
}

/// What giving up a start attempt left for the caller to do after its commit.
#[derive(Debug)]
pub struct GaveUp {
    /// Boot-credential ids revoked (empty unless the runner was gone): notify the gateway.
    pub revoked: Vec<Uuid>,
    /// The start this ended, for the metrics.
    pub start: Option<FinishedStart>,
    /// (C-1289) A warm-up that found no room: nothing failed, so no queued turn is to be failed.
    pub no_room: bool,
}

/// [`fail_attempt`] with a separate `admin_message` for the start log and the admin
/// start-failure rows (FIX-093: it may name the runner endpoint; `message` is member-facing and
/// never carries an address).
pub async fn fail_attempt_detail(
    conn: &mut PgConnection,
    sandbox: Uuid,
    boot: Uuid,
    code: &str,
    message: &str,
    runner_gone: bool,
    admin_message: &str,
) -> Result<Option<GaveUp>, DbError> {
    let row: Option<(Uuid, i32, bool, Option<String>)> = sqlx::query_as(
        "SELECT s.agent_id, s.start_failures,
                s.state = 'starting' AND s.warm_boot AND s.running_at IS NULL, s.start_phase
           FROM sandboxes s
           JOIN agents a ON a.id = s.agent_id JOIN workspaces w ON w.id = a.workspace_id
         WHERE s.id = $1 AND s.boot_id = $2
           AND (s.state IN ('starting','running') OR ($3 AND s.state = 'stopping'))
           AND NOT (s.state = 'running' AND s.bootstrap_used_at IS NOT NULL
                AND s.channel_replica_id IS NOT NULL AND s.resource_profile ? 'harness'
                AND s.home_applied_generation >=
                    (a.home_sync_generation + w.home_sync_generation + 1))
         FOR UPDATE OF s",
    )
    .bind(sandbox)
    .bind(boot)
    .bind(runner_gone)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((agent, failures, warming, phase)) = row else {
        return Ok(None);
    };
    // (C-1289) The deadline of a warm-up still waiting for room: the stop is ordered, and that
    // is all.
    if warming && !runner_gone && found_no_room(code, phase.as_deref()) {
        end_warm_without_room(conn, sandbox, boot).await?;
        let start = sandbox_starts::finish(conn, boot, Outcome::Stopped).await?;
        sqlx::query(
            "UPDATE sandboxes SET state = 'stopping', stop_reason = 'idle',
                 lifecycle_lease_until = NULL, updated_at = now()
             WHERE id = $1",
        )
        .bind(sandbox)
        .execute(&mut *conn)
        .await?;
        return Ok(Some(GaveUp {
            revoked: vec![],
            start,
            no_room: true,
        }));
    }
    let mut revoked = Vec::new();
    let start = sandbox_starts::finish(conn, boot, Outcome::Failed(code)).await?;
    if runner_gone {
        sqlx::query(
            "UPDATE sandboxes SET state = 'failed', stop_reason = 'failure',
                 failure_code = $2, failure_message = $3, start_failures = $4,
                 lifecycle_lease_until = now() + make_interval(secs => $5),
                 -- (FIX-093) no runner holds it: the next attempt may go to any runner.
                 runner_id = NULL, owner_replica_id = NULL,
                 channel_replica_id = NULL, listening_ports = '{}', container_ref = NULL,
                 stop_requested_at = NULL, restart_requested_at = NULL, updated_at = now()
             WHERE id = $1",
        )
        .bind(sandbox)
        .bind(code)
        .bind(message)
        .bind(failures + 1)
        .bind(backoff_secs(failures + 1))
        .execute(&mut *conn)
        .await?;
        end_boot(conn, sandbox, boot, "failure", "parked").await?;
        revoked = revoke_boot_credentials(conn, agent, Some(boot)).await?;
    } else {
        sqlx::query(
            "UPDATE sandboxes SET state = 'stopping', stop_reason = 'failure',
                 failure_code = $2, failure_message = $3, start_failures = start_failures + 1,
                 lifecycle_lease_until = NULL, updated_at = now()
             WHERE id = $1",
        )
        .bind(sandbox)
        .bind(code)
        .bind(message)
        .execute(&mut *conn)
        .await?;
    }
    // (FIX-029, C-612) The readiness sweep's verdict enters the boot's start log.
    append_start_log(conn, sandbox, "phase", Some("failed"), Some(admin_message)).await?;
    record_start_failure(
        conn,
        sandbox,
        Some(boot),
        code,
        admin_message,
        &serde_json::json!([]),
    )
    .await?;
    Ok(Some(GaveUp {
        revoked,
        start,
        no_room: false,
    }))
}

fn events_json(events: &[String]) -> serde_json::Value {
    serde_json::Value::from(events.to_vec())
}

/// Record a start failure for the admin view (FIX-025, C-586) and prune rows older than 30 days.
#[allow(clippy::too_many_arguments)]
pub async fn record_start_failure(
    conn: &mut PgConnection,
    sandbox: Uuid,
    boot: Option<Uuid>,
    code: &str,
    message: &str,
    events: &serde_json::Value,
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO sandbox_start_failures
             (id, runner_id, sandbox_id, agent_id, boot_id, code, message, phase, events, elapsed_secs)
         SELECT $1, s.runner_id, s.id, s.agent_id, $3, $4, $5,
                CASE WHEN s.boot_id IS NOT DISTINCT FROM $3 THEN s.start_phase END, $6,
                CASE WHEN s.boot_id IS NOT DISTINCT FROM $3 AND s.start_attempt_at IS NOT NULL
                     THEN extract(epoch from now() - s.start_attempt_at)::int END
         FROM sandboxes s WHERE s.id = $2",
    )
    .bind(Uuid::now_v7())
    .bind(sandbox)
    .bind(boot)
    .bind(code)
    .bind(message)
    .bind(events)
    .execute(&mut *conn)
    .await?;
    sqlx::query("DELETE FROM sandbox_start_failures WHERE created_at < now() - interval '30 days'")
        .execute(conn)
        .await?;
    Ok(())
}

/// Failure backoff after the n-th consecutive start failure: 30 s, 2 min, 10 min.
pub fn backoff_secs(failures: i32) -> f64 {
    match failures {
        ..=1 => 30.0,
        2 => 120.0,
        _ => 600.0,
    }
}

/// (FIX-029, D-160, C-612) One entry of a boot's start log (`sandboxes.start_log`).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct StartLogEntry {
    pub ts: DateTime<Utc>,
    /// `phase` (a runner report or a failure verdict) or `note` (a retry).
    pub kind: String,
    pub phase: Option<String>,
    pub detail: Option<String>,
}

/// (FIX-029, C-612) Append one entry to a sandbox's start log: newest first, `detail` sanitised
/// and clamped, bounded to [`limits::SANDBOX_START_LOG_MAX`] entries and
/// [`limits::SANDBOX_START_LOG_BYTES`] total (oldest dropped).
pub async fn append_start_log(
    conn: &mut PgConnection,
    sandbox: Uuid,
    kind: &str,
    phase: Option<&str>,
    detail: Option<&str>,
) -> Result<(), DbError> {
    let detail = detail.map(|d| aurora_core::sanitize::reason(d, limits::SANDBOX_START_LOG_DETAIL));
    let entry = serde_json::json!({
        "ts": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "kind": kind,
        "phase": phase,
        "detail": detail,
    });
    // Read-modify-write the newest-first ring: prepend, then drop the oldest entries until
    // both the entry cap and the total byte budget hold.
    let current: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT start_log FROM sandboxes WHERE id = $1")
            .bind(sandbox)
            .fetch_optional(&mut *conn)
            .await?;
    let mut entries: Vec<serde_json::Value> = match current {
        Some(serde_json::Value::Array(entries)) => entries,
        _ => Vec::new(),
    };
    entries.insert(0, entry);
    entries.truncate(limits::SANDBOX_START_LOG_MAX);
    while serde_json::to_vec(&entries).is_ok_and(|b| b.len() > limits::SANDBOX_START_LOG_BYTES)
        && !entries.is_empty()
    {
        entries.pop();
    }
    sqlx::query("UPDATE sandboxes SET start_log = $2, updated_at = now() WHERE id = $1")
        .bind(sandbox)
        .bind(serde_json::Value::Array(entries))
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// (FIX-029, C-610) Retry a failed start from `failed`: clear the failure fields, reset
/// `start_failures`, park the sandbox back in `stopped` and clear the backoff lease — all in the
/// caller's transaction. The ordinary due-work start arm (`claim_starts`, notified right after)
/// then claims the sandbox with a fresh `boot_id` and the ordinary `lifecycle_lease_until` —
/// the retry itself never sets a lease, because a live lease would block that claim (and the
/// readiness deadline is shorter than a start lease). (FIX-049, D-164) An explicit retry overrides
/// the failure-backoff lease (it stops only *automatic* storms, C-583; a live lease on a `failed`
/// row fences no in-flight start, which would leave the row `starting`). Returns `false` when
/// nothing was retried (the state is not `failed`) so the caller answers 409
/// `sandbox_not_failed`; the conditional UPDATE also fences concurrent retries.
pub async fn retry_failed_start(
    conn: &mut PgConnection,
    agent: Uuid,
    note: &str,
) -> Result<bool, DbError> {
    let n = sqlx::query(
        "UPDATE sandboxes SET
             state = 'stopped', failure_code = NULL, failure_message = NULL,
             start_failures = 0, lifecycle_lease_until = NULL,
             stop_reason = NULL, stop_requested_at = NULL, restart_requested_at = NULL,
             updated_at = now()
         WHERE agent_id = $1 AND state = 'failed'",
    )
    .bind(agent)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if n == 0 {
        // Another caller won, or the state is not `failed`: 409 `sandbox_not_failed`.
        return Ok(false);
    }
    let sandbox: Uuid = sqlx::query_scalar("SELECT id FROM sandboxes WHERE agent_id = $1")
        .bind(agent)
        .fetch_one(&mut *conn)
        .await?;
    append_start_log(conn, sandbox, "note", Some("retry"), Some(note)).await?;
    Ok(true)
}

/// (FIX-029, C-613) The agent's recent start failures (newest first, ≤ `limit`) with the runner
/// named, read from `sandbox_start_failures` — the same rows Admin › Runners lists per runner
/// (C-586, C-613, C-614).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AgentStartFailureRow {
    pub id: Uuid,
    pub sandbox_id: Uuid,
    pub runner_id: Option<Uuid>,
    pub agent_id: Uuid,
    pub boot_id: Option<Uuid>,
    pub code: String,
    pub message: String,
    pub phase: Option<String>,
    pub events: serde_json::Value,
    pub elapsed_secs: Option<i32>,
    pub created_at: DateTime<Utc>,
}

/// (FIX-029, C-613) Typed query for [`AgentStartFailureRow`].
pub async fn agent_start_failures(
    conn: &mut PgConnection,
    agent: Uuid,
    limit: i64,
) -> Result<Vec<AgentStartFailureRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, sandbox_id, runner_id, agent_id, boot_id, code, message, phase, events,
                elapsed_secs, created_at
         FROM sandbox_start_failures WHERE agent_id = $1
         ORDER BY created_at DESC, id DESC LIMIT $2",
    )
    .bind(agent)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await?)
}

/// (D-524) A boot that runs is on its home, which from now on holds the agent's files: records
/// where it is, from what its runner registered. A holder that no longer says where it is may
/// have moved, so an earlier location is not kept: only the holder may start the sandbox until
/// it reports one again.
async fn record_home(conn: &mut PgConnection, sandbox: Uuid) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE sandboxes s SET home_backend = r.backend,
             home_location = CASE WHEN r.backend = 'kubernetes'
                 THEN r.capabilities->>'home_location' END,
             home_runner_id = r.id
         FROM runners r WHERE s.id = $1 AND r.id = s.runner_id AND r.backend IS NOT NULL",
    )
    .bind(sandbox)
    .execute(conn)
    .await?;
    Ok(())
}

/// (D-524) A Kubernetes runner that now says where its homes are: fills it in for the homes it
/// holds with no location on record (made before it said one).
pub async fn backfill_home_location(
    conn: &mut PgConnection,
    runner: Uuid,
    location: &str,
) -> Result<u64, DbError> {
    Ok(sqlx::query(
        "UPDATE sandboxes SET home_location = $2
         WHERE home_runner_id = $1 AND home_backend = 'kubernetes' AND home_location IS NULL",
    )
    .bind(runner)
    .bind(location)
    .execute(conn)
    .await?
    .rows_affected())
}

/// `(state, boot, owner, agent, stop_reason, start_failures, failure_code, warm boot that never
/// ran, start phase)`.
type StatusRow = (
    String,
    Option<Uuid>,
    Option<Uuid>,
    Uuid,
    Option<String>,
    i32,
    Option<String>,
    bool,
    Option<String>,
);

/// What a `sandbox.status` report did.
#[derive(Debug)]
pub struct StatusApplied {
    pub applied: Applied,
    /// Boot-credential ids revoked (for gateway invalidation).
    pub revoked: Vec<Uuid>,
    /// The start this report ended (for the metrics, after the commit).
    pub ended: Option<FinishedStart>,
    /// The computer landed in `failed`. Not the same as a `failed` report: the end of a warm-up
    /// that was given up lands as `stopped`.
    pub failed: bool,
}

impl From<Applied> for StatusApplied {
    fn from(applied: Applied) -> Self {
        StatusApplied {
            applied,
            revoked: vec![],
            ended: None,
            failed: false,
        }
    }
}

/// Apply a lifecycle `sandbox.status` report, fenced on `(sandbox, boot, owner replica)`.
pub async fn apply_status(
    conn: &mut PgConnection,
    sandbox: Uuid,
    boot: Uuid,
    replica: Uuid,
    u: &StatusUpdate<'_>,
) -> Result<StatusApplied, DbError> {
    let row: Option<StatusRow> = sqlx::query_as(
        "SELECT s.state, s.boot_id, s.owner_replica_id, s.agent_id, s.stop_reason,
                    s.start_failures, s.failure_code, s.warm_boot AND s.running_at IS NULL,
                    s.start_phase
             FROM sandboxes s WHERE s.id = $1 FOR UPDATE",
    )
    .bind(sandbox)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        return Ok(Applied::Fenced.into());
    };
    let (
        state,
        cur_boot,
        owner,
        agent,
        stop_reason,
        failures,
        failure_code,
        unrun_warm,
        phase_then,
    ) = row;
    if cur_boot != Some(boot) || owner != Some(replica) {
        // (FIX-025) A start failure of a superseded boot is still kept for operators.
        if u.state == "failed" && u.reason_code != Some("agent_stop_failed") {
            record_start_failure(
                conn,
                sandbox,
                Some(boot),
                u.reason_code.unwrap_or("failed"),
                u.message.unwrap_or(""),
                &events_json(u.events),
            )
            .await?;
        }
        return Ok(Applied::Fenced.into());
    }
    // (C-1289) A warm-up that found no room is no failure: the computer is simply asleep again.
    // That holds on a row already stopping too (evicted, and the runner did not cancel the
    // start); a boot the API itself failed keeps its failure.
    let no_room = u.state == "failed"
        && unrun_warm
        && matches!(state.as_str(), "starting" | "stopping")
        && stop_reason.as_deref() != Some("failure")
        && u.reason_code
            .is_some_and(|c| found_no_room(c, phase_then.as_deref()));
    if no_room {
        end_warm_without_room(conn, sandbox, boot).await?;
    }
    let reported = if no_room { "stopped" } else { u.state };
    match reported {
        // (FIX-025, D-158) Progress of the current start: renew the lease, record the phase.
        "starting" | "held" => {
            if state != "starting" {
                return Ok(Applied::Duplicate.into());
            }
            let phase = if u.state == "held" {
                PHASE_WAITING_CAPACITY
            } else {
                u.reason_code
                    .filter(|p| RUNNER_PHASES.contains(p))
                    .unwrap_or("starting")
            };
            sqlx::query(
                "UPDATE sandboxes SET
                     lifecycle_lease_until = greatest(coalesce(lifecycle_lease_until, now()),
                                                      now() + make_interval(secs => $2)),
                     start_phase = $3, start_detail = coalesce($4, start_detail),
                     start_events = CASE WHEN jsonb_array_length($5) > 0 THEN $5 ELSE start_events END,
                     start_progress_at = now(), updated_at = now()
                 WHERE id = $1",
            )
            .bind(sandbox)
            .bind(u.lease_secs)
            .bind(phase)
            .bind(u.message)
            .bind(events_json(u.events))
            .execute(&mut *conn)
            .await?;
            // (FIX-029, C-612) The phase report enters the boot's start log.
            append_start_log(conn, sandbox, "phase", Some(phase), u.message).await?;
            sandbox_starts::mark_phase(conn, boot, phase).await?;
            Ok(Applied::Applied.into())
        }
        "running" => match state.as_str() {
            "running" => Ok(Applied::Duplicate.into()),
            "starting" => {
                let phase: String = sqlx::query_scalar(
                    // (P5-REFINE-4, C-1059) Never move the phase backwards: the supervisor can
                    // connect (`booting`) and the harness report `ready` before this report is
                    // applied; `waiting_supervisor` only replaces an earlier phase.
                    // (P6-LIM-8, SEC-206 (1)) The same statement that stamps `last_active_at`
                    // clears the removal cycle: due date, both notices, an unclaimed idle order.
                    // (A claimed order cannot meet a boot: the start arm waits for it.)
                    "UPDATE sandboxes SET state='running', container_ref=$2, lifecycle_lease_until=NULL,
                         last_active_at=now(),
                         home_removal_due_at = NULL, home_notice_week_at = NULL,
                         home_notice_day_at = NULL, home_delete_failed_at = NULL,
                         home_delete_failure = NULL, home_delete_refusals = 0,
                         home_delete_retry_at = NULL,
                         home_delete_requested_at = CASE WHEN home_delete_reason = 'idle'
                             AND home_delete_order_id IS NULL THEN NULL ELSE home_delete_requested_at END,
                         home_delete_reason = CASE WHEN home_delete_reason = 'idle'
                             AND home_delete_order_id IS NULL THEN NULL ELSE home_delete_reason END,
                         running_at = now(),
                         start_phase = CASE WHEN start_phase IN ('booting', 'ready')
                                            THEN start_phase ELSE $3 END,
                         start_detail = coalesce($4, start_detail), start_progress_at = now(),
                         updated_at=now() WHERE id=$1
                     RETURNING start_phase",
                )
                .bind(sandbox)
                .bind(u.container_ref)
                .bind(PHASE_WAITING_SUPERVISOR)
                .bind(u.message)
                .fetch_one(&mut *conn)
                .await?;
                // Not seen when the supervisor connected before this report was applied.
                if phase == PHASE_WAITING_SUPERVISOR {
                    sandbox_starts::mark_phase(conn, boot, &phase).await?;
                }
                record_home(conn, sandbox).await?;
                sqlx::query(
                    "INSERT INTO runtime_intervals (id, org_id, workspace_id, agent_id, sandbox_id, boot_id, started_at)
                     SELECT $1, a.org_id, a.workspace_id, a.id, $2, $3, now() FROM agents a WHERE a.id = $4
                     ON CONFLICT DO NOTHING",
                )
                .bind(Uuid::now_v7())
                .bind(sandbox)
                .bind(boot)
                .bind(agent)
                .execute(&mut *conn)
                .await?;
                Ok(Applied::Applied.into())
            }
            _ => Ok(Applied::Fenced.into()),
        },
        "stopped" => {
            if state == "stopped" {
                return Ok(Applied::Duplicate.into());
            }
            if state == "failed" {
                return Ok(Applied::Fenced.into());
            }
            // (FIX-025, D-158) A stop the API ordered because the start failed (readiness
            // deadline, supervisor never connected) ends in `failed` with the start backoff.
            let failed_start = stop_reason.as_deref() == Some("failure");
            sqlx::query(
                "UPDATE sandboxes SET state = CASE WHEN $2 THEN 'failed' ELSE 'stopped' END,
                     lifecycle_lease_until = CASE WHEN $2 THEN now() + make_interval(secs => $3) END,
                     channel_replica_id=NULL,
                     listening_ports='{}', container_ref=NULL, stop_requested_at=NULL,
                     restart_requested_at=NULL, updated_at=now() WHERE id=$1",
            )
            .bind(sandbox)
            .bind(failed_start)
            .bind(backoff_secs(failures))
            .execute(&mut *conn)
            .await?;
            let ended = end_boot(
                conn,
                sandbox,
                boot,
                stop_reason.as_deref().unwrap_or("stopped"),
                "parked",
            )
            .await?;
            let revoked = revoke_boot_credentials(conn, agent, Some(boot)).await?;
            Ok(StatusApplied {
                applied: Applied::Applied,
                revoked,
                ended,
                failed: false,
            })
        }
        "failed" => {
            if state == "failed" || state == "stopped" {
                return Ok(Applied::Duplicate.into());
            }
            // (FIX-093) The API already gave this boot up (`fail_attempt`: `stopping`, reason
            // `failure`, code recorded, failure counted once): the runner's late `failed` for the
            // same boot only lands the sandbox in `failed`: no second count, the code and message
            // the API recorded stay.
            let late = state == "stopping"
                && stop_reason.as_deref() == Some("failure")
                && failure_code.is_some();
            let n = if late { failures } else { failures + 1 };
            sqlx::query(
                "UPDATE sandboxes SET state='failed',
                     failure_code = CASE WHEN $6 THEN failure_code ELSE $2 END,
                     failure_message = CASE WHEN $6 THEN failure_message ELSE $3 END,
                     channel_replica_id=NULL, listening_ports='{}', container_ref=NULL,
                     lifecycle_lease_until = now() + make_interval(secs => $5),
                     start_failures = $4,
                     updated_at=now() WHERE id=$1",
            )
            .bind(sandbox)
            .bind(u.reason_code.unwrap_or("failed"))
            .bind(u.message)
            .bind(n)
            .bind(backoff_secs(n))
            .bind(late)
            .execute(&mut *conn)
            .await?;
            let mut failed_start = None;
            // (FIX-025) A start failure keeps its events on the attempt and in the history.
            if matches!(state.as_str(), "starting" | "running")
                && u.reason_code != Some("agent_stop_failed")
            {
                if !u.events.is_empty() {
                    sqlx::query("UPDATE sandboxes SET start_events = $2 WHERE id = $1")
                        .bind(sandbox)
                        .bind(events_json(u.events))
                        .execute(&mut *conn)
                        .await?;
                }
                record_start_failure(
                    conn,
                    sandbox,
                    Some(boot),
                    u.reason_code.unwrap_or("failed"),
                    u.message.unwrap_or(""),
                    &events_json(u.events),
                )
                .await?;
                // (FIX-029, C-612) The failure verdict enters the boot's start log.
                append_start_log(
                    conn,
                    sandbox,
                    "phase",
                    Some("failed"),
                    u.message.or(Some(u.reason_code.unwrap_or("failed"))),
                )
                .await?;
                failed_start = sandbox_starts::finish(
                    conn,
                    boot,
                    Outcome::Failed(u.reason_code.unwrap_or("failed")),
                )
                .await?;
            }
            let ended = end_boot(conn, sandbox, boot, "failure", "lost").await?;
            let revoked = revoke_boot_credentials(conn, agent, Some(boot)).await?;
            Ok(StatusApplied {
                applied: Applied::Applied,
                revoked,
                ended: failed_start.or(ended),
                failed: true,
            })
        }
        // `held` carries no lifecycle transition here.
        _ => Ok(Applied::Applied.into()),
    }
}

async fn end_boot(
    conn: &mut PgConnection,
    sandbox: Uuid,
    boot: Uuid,
    reason: &str,
    process_status: &str,
) -> Result<Option<FinishedStart>, DbError> {
    let start = sandbox_starts::finish(conn, boot, Outcome::Stopped).await?;
    sqlx::query(
        "UPDATE runtime_intervals SET ended_at = now(), end_reason = $2, updated_at = now()
         WHERE boot_id = $1 AND ended_at IS NULL",
    )
    .bind(boot)
    .bind(reason)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "UPDATE processes SET status = $3, ended_at = coalesce(ended_at, now()), updated_at = now()
         WHERE sandbox_id = $1 AND boot_id = $2 AND status = 'running'",
    )
    .bind(sandbox)
    .bind(boot)
    .bind(process_status)
    .execute(&mut *conn)
    .await?;
    // docs/10 §Processes and watches: armed watches of the ended boot convert likewise and
    // post a notice to the arming conversation.
    let converted: Vec<(Uuid, String)> = sqlx::query_as(
        "UPDATE watches w SET status = $3, updated_at = now()
         FROM processes p
         WHERE p.id = w.process_id AND p.sandbox_id = $1 AND p.boot_id = $2 AND w.status = 'armed'
         RETURNING w.conversation_id, p.name",
    )
    .bind(sandbox)
    .bind(boot)
    .bind(process_status)
    .fetch_all(&mut *conn)
    .await?;
    for (conversation, name) in converted {
        crate::repo::transcript::append_durable_event(
            conn,
            conversation,
            None,
            "notice",
            &serde_json::json!({
                "code": format!("watch_{process_status}"),
                "text": format!("The process \"{name}\" was {process_status}; its watch was cancelled."),
            }),
        )
        .await?;
    }
    Ok(start)
}

/// `home.synced`: fenced on the channel holder.
pub async fn apply_home_synced(
    conn: &mut PgConnection,
    sandbox: Uuid,
    boot: Uuid,
    replica: Uuid,
    generation: i64,
) -> Result<Applied, DbError> {
    let r = sqlx::query(
        "UPDATE sandboxes SET home_applied_generation = greatest(home_applied_generation, $4),
             updated_at = now()
         WHERE id=$1 AND boot_id=$2 AND channel_replica_id=$3",
    )
    .bind(sandbox)
    .bind(boot)
    .bind(replica)
    .bind(generation)
    .execute(conn)
    .await?;
    Ok(if r.rows_affected() > 0 {
        Applied::Applied
    } else {
        Applied::Fenced
    })
}

pub async fn apply_ports(
    conn: &mut PgConnection,
    sandbox: Uuid,
    boot: Uuid,
    replica: Uuid,
    ports: &[i32],
) -> Result<Applied, DbError> {
    let r = sqlx::query(
        "UPDATE sandboxes SET listening_ports = $4, updated_at = now()
         WHERE id=$1 AND boot_id=$2 AND channel_replica_id=$3",
    )
    .bind(sandbox)
    .bind(boot)
    .bind(replica)
    .bind(ports)
    .execute(conn)
    .await?;
    Ok(if r.rows_affected() > 0 {
        Applied::Applied
    } else {
        Applied::Fenced
    })
}

/// The shortest time between two stored measurements of one computer's files.
pub const HOME_USAGE_MIN_GAP_SECS: i64 = 300;

/// What the supervisor measured of a computer's files (FIX-376, D-597). **For display only**: the
/// reporter is the agent's own uid, so nothing may decide on these numbers.
#[derive(Debug, Clone, Copy)]
pub struct HomeUsageUpdate<'a> {
    pub used_bytes: u64,
    pub capacity_bytes: Option<u64>,
    pub method: &'a str,
    pub complete: bool,
}

/// Stores a measurement for the sandbox's current boot, on the channel holder. Numbers are clamped
/// into `0..=i64::MAX`; the time stored is the API's own (`now()`), and a report less than
/// [`HOME_USAGE_MIN_GAP_SECS`] after the stored one is ignored (`Duplicate`), so a hostile
/// supervisor cannot make the API write a row more often than that.
pub async fn apply_home_usage(
    conn: &mut PgConnection,
    sandbox: Uuid,
    boot: Uuid,
    replica: Uuid,
    u: &HomeUsageUpdate<'_>,
) -> Result<Applied, DbError> {
    let clamp = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
    let r = sqlx::query(
        "UPDATE sandboxes SET home_used_bytes = $4, home_capacity_bytes = $5,
             home_used_method = $6, home_used_complete = $7, home_used_measured_at = now()
         WHERE id=$1 AND boot_id=$2 AND channel_replica_id=$3
           AND (home_used_measured_at IS NULL
                OR home_used_measured_at <= now() - make_interval(secs => $8))",
    )
    .bind(sandbox)
    .bind(boot)
    .bind(replica)
    .bind(clamp(u.used_bytes))
    .bind(u.capacity_bytes.map(clamp))
    .bind(u.method)
    .bind(u.complete)
    .bind(HOME_USAGE_MIN_GAP_SECS as f64)
    .execute(&mut *conn)
    .await?;
    if r.rows_affected() > 0 {
        return Ok(Applied::Applied);
    }
    let held: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sandboxes WHERE id=$1 AND boot_id=$2 AND channel_replica_id=$3)",
    )
    .bind(sandbox)
    .bind(boot)
    .bind(replica)
    .fetch_one(conn)
    .await?;
    Ok(if held {
        Applied::Duplicate
    } else {
        Applied::Fenced
    })
}

/// Channel claim: consume the bootstrap token. `Ok(None)` => unknown token. The claim is
/// idempotent while the boot has never held a channel (`channel_held_at IS NULL`, FIX-094,
/// SEC-25): a claim whose response was lost, or whose `channel/hold` then failed, is answered
/// again with the same `(sandbox, boot)`; once a channel was held the token is spent.
pub async fn claim_bootstrap(
    conn: &mut PgConnection,
    runner: Uuid,
    hash: &[u8],
) -> Result<Option<Result<(Uuid, Uuid), ()>>, DbError> {
    let won: Option<(Uuid, Uuid)> = sqlx::query_as(
        "UPDATE sandboxes SET bootstrap_used_at = coalesce(bootstrap_used_at, now()), updated_at = now()
         WHERE bootstrap_token_hash = $1 AND runner_id = $2
           AND (bootstrap_used_at IS NULL OR channel_held_at IS NULL)
           AND state IN ('starting','running') AND boot_id IS NOT NULL
         RETURNING id, boot_id",
    )
    .bind(hash)
    .bind(runner)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(w) = won {
        return Ok(Some(Ok(w)));
    }
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sandboxes WHERE bootstrap_token_hash = $1 AND runner_id = $2)",
    )
    .bind(hash)
    .bind(runner)
    .fetch_one(conn)
    .await?;
    Ok(exists.then_some(Err(())))
}

/// `/channel/hold`: record the replica holding the supervisor socket.
pub async fn hold_channel(
    conn: &mut PgConnection,
    runner: Uuid,
    sandbox: Uuid,
    boot: Uuid,
    replica: Uuid,
) -> Result<bool, DbError> {
    let phase: Option<Option<String>> = sqlx::query_scalar(
        // (FIX-025) The supervisor connected: the attempt moves on to `booting` until `ready`.
        "UPDATE sandboxes SET channel_replica_id = $4,
             channel_held_at = coalesce(channel_held_at, now()),
             start_phase = CASE WHEN start_phase = 'ready' THEN start_phase ELSE 'booting' END,
             updated_at = now()
         WHERE id=$1 AND boot_id=$2 AND runner_id=$3 AND state IN ('starting','running')
         RETURNING start_phase",
    )
    .bind(sandbox)
    .bind(boot)
    .bind(runner)
    .bind(replica)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(phase) = phase else {
        return Ok(false);
    };
    if phase.as_deref() == Some("booting") {
        sandbox_starts::mark_phase(conn, boot, "booting").await?;
    }
    Ok(true)
}

pub async fn release_channel(
    conn: &mut PgConnection,
    runner: Uuid,
    sandbox: Uuid,
    boot: Uuid,
    replica: Uuid,
) -> Result<bool, DbError> {
    Ok(sqlx::query(
        "UPDATE sandboxes SET channel_replica_id = NULL, updated_at = now()
         WHERE id=$1 AND boot_id=$2 AND runner_id=$3 AND channel_replica_id=$4",
    )
    .bind(sandbox)
    .bind(boot)
    .bind(runner)
    .bind(replica)
    .execute(conn)
    .await?
    .rows_affected()
        > 0)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Assignment {
    pub sandbox_id: Uuid,
    pub agent_id: Uuid,
    pub boot_id: Option<Uuid>,
    pub desired: String,
    pub home_ref: Option<String>,
}

/// Reconcile: the control plane's expected set for a runner. `desired` is `running` while the
/// sandbox is starting/running, otherwise `stopped`.
pub async fn assignments(
    conn: &mut PgConnection,
    runner: Uuid,
) -> Result<Vec<Assignment>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id AS sandbox_id, agent_id, boot_id,
                CASE WHEN state IN ('starting','running') THEN 'running' ELSE 'stopped' END AS desired,
                home_ref
         FROM sandboxes WHERE runner_id = $1 ORDER BY id",
    )
    .bind(runner)
    .fetch_all(conn)
    .await?)
}

/// Which of `ids` are sandboxes of `runner` (FIX-094: another runner's ids are not "known" —
/// `sandboxes/check` decides what a runner may reap).
pub async fn known_ids(
    conn: &mut PgConnection,
    runner: Uuid,
    ids: &[Uuid],
) -> Result<Vec<Uuid>, DbError> {
    Ok(
        sqlx::query_scalar("SELECT id FROM sandboxes WHERE id = ANY($1) AND runner_id = $2")
            .bind(ids)
            .bind(runner)
            .fetch_all(conn)
            .await?,
    )
}

/// Which of `ids` have a sandbox row at all, whichever runner holds it, or none. A row goes only
/// with its agent, so this (not [`known_ids`]) decides whether a home may be removed: a sandbox
/// whose runner was lost has `runner_id` NULL while its agent and files still exist.
pub async fn existing_ids(conn: &mut PgConnection, ids: &[Uuid]) -> Result<Vec<Uuid>, DbError> {
    Ok(
        sqlx::query_scalar("SELECT id FROM sandboxes WHERE id = ANY($1)")
            .bind(ids)
            .fetch_all(conn)
            .await?,
    )
}

/// Sandboxes of the runner that are occupying slots.
pub async fn occupied(conn: &mut PgConnection, runner: Uuid) -> Result<i64, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM sandboxes WHERE runner_id=$1 AND state IN ('starting','running','stopping')",
    )
    .bind(runner)
    .fetch_one(conn)
    .await?)
}

/// Recompute-once wait helper: does any sandbox of the runner have a stop/start in flight?
/// (kept for diagnostics and tests)
pub async fn lifecycle_in_flight(conn: &mut PgConnection, runner: Uuid) -> Result<i64, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM sandboxes WHERE runner_id=$1 AND state IN ('starting','stopping')",
    )
    .bind(runner)
    .fetch_one(conn)
    .await?)
}
