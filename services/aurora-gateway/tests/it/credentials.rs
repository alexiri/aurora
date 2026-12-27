#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! DB-backed credential resolver, invalidation and instance tests.

use aurora_db::PgPool;
use aurora_db::bus::{Channel, notify};
use aurora_gateway::auth::{CredentialResolver, RequestIdentity};
use aurora_gateway::invalidation::{Hub, Invalidatable, Invalidate, Scope};
use aurora_gateway::resolver::DbCredentialResolver;
use aurora_testkit::TestDb;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

struct W {
    org: Uuid,
    ws: Uuid,
    agent: Uuid,
    owner: Uuid,
    admin: Uuid,
    bound: Uuid,
    suspended: Uuid,
    unbound: Uuid,
}

async fn user(pool: &PgPool, org: Uuid, role: &str, status: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1,$2,'U')")
        .bind(id)
        .bind(format!("{}@x.io", id.simple()))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO org_members (org_id, user_id, role, status) VALUES ($1,$2,$3,$4)")
        .bind(org)
        .bind(id)
        .bind(role)
        .bind(status)
        .execute(pool)
        .await
        .unwrap();
    id
}

async fn world(pool: &PgPool) -> W {
    let (org, ws, agent) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO organizations (id, slug, name, external_id) VALUES ($1,'o','O','ext')",
    )
    .bind(org)
    .execute(pool)
    .await
    .unwrap();
    let owner = user(pool, org, "owner", "active").await;
    let admin = user(pool, org, "admin", "active").await;
    let bound = user(pool, org, "member", "active").await;
    let suspended = user(pool, org, "member", "suspended").await;
    let unbound = user(pool, org, "member", "active").await;
    sqlx::query("INSERT INTO workspaces (id, org_id, slug, name) VALUES ($1,$2,'w','W')")
        .bind(ws)
        .bind(org)
        .execute(pool)
        .await
        .unwrap();
    for u in [bound, suspended] {
        sqlx::query(
            "INSERT INTO workspace_access (workspace_id, user_id, role) VALUES ($1,$2,'member')",
        )
        .bind(ws)
        .bind(u)
        .execute(pool)
        .await
        .unwrap();
    }
    sqlx::query("INSERT INTO agents (id, org_id, workspace_id, handle, name, kind) VALUES ($1,$2,$3,'a','A','byo')")
        .bind(agent)
        .bind(org)
        .bind(ws)
        .execute(pool)
        .await
        .unwrap();
    W {
        org,
        ws,
        agent,
        owner,
        admin,
        bound,
        suspended,
        unbound,
    }
}

async fn cred(pool: &PgPool, agent: Uuid, token: &str, kind: &str, expires: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO gateway_credentials (id, kind, token_hash, display_prefix, agent_id, expires_at) \
         VALUES ($1,$2,$3,'x',$4, {expires})"
    )))
    .bind(id)
    .bind(kind)
    .bind(aurora_core::token::hash(token).to_vec())
    .bind(agent)
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn live(pool: &PgPool) -> (Arc<DbCredentialResolver>, Arc<Hub>) {
    let r = Arc::new(DbCredentialResolver::with_ttls(
        pool.clone(),
        Duration::from_secs(60),
        Duration::from_millis(10),
    ));
    let hub = Hub::new();
    hub.register(r.cache());
    let (tx, rx) = tokio::sync::watch::channel(false);
    tokio::spawn(hub.clone().run(pool.clone(), rx));
    std::mem::forget(tx);
    while !hub.is_connected() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    (r, hub)
}

async fn resolve(r: &DbCredentialResolver, t: &str) -> Option<RequestIdentity> {
    // (FIX-050) A classified refusal is answered like an unknown credential.
    match r.resolve(t).await {
        Ok(x) => x,
        Err(aurora_gateway::auth::ResolveError::Refused { .. }) => None,
        Err(e) => panic!("{e}"),
    }
}

#[tokio::test]
async fn resolves_without_a_speaker() {
    let db = TestDb::new().await;
    let w = world(db.pool()).await;
    cred(db.pool(), w.agent, "aug_good", "agent", "NULL").await;
    let r = DbCredentialResolver::new(db.pool().clone());
    let id = resolve(&r, "aug_good").await.unwrap();
    assert_eq!(
        (id.org_id, id.workspace_id, id.agent_id),
        (w.org, w.ws, w.agent)
    );
    // RFE-005: the workspace roster is gone; a plain agent credential has no speaker.
    assert_eq!(id.speaker_user_id, None);
    assert!(resolve(&r, "aug_nope").await.is_none());
    // Non-Aurora prefix: no DB call (closed pool would error otherwise).
    db.pool().close().await;
    assert!(resolve(&r, "sk-abc").await.is_none());
    assert!(r.resolve("aug_good").await.is_ok(), "served from cache");
}

#[tokio::test]
async fn rejections() {
    let db = TestDb::new().await;
    let p = db.pool();
    let w = world(p).await;
    let revoked = cred(p, w.agent, "aug_revoked", "agent", "NULL").await;
    sqlx::query("UPDATE gateway_credentials SET revoked_at = now() WHERE id = $1")
        .bind(revoked)
        .execute(p)
        .await
        .unwrap();
    cred(
        p,
        w.agent,
        "auc_expired",
        "context",
        "now() - interval '1 minute'",
    )
    .await;
    cred(
        p,
        w.agent,
        "auc_fresh",
        "context",
        "now() + interval '1 hour'",
    )
    .await;
    let r = DbCredentialResolver::new(p.clone());
    // (FIX-050) A revoked credential is a classified refusal; the answers stay plain 407s.
    let e = r.resolve("aug_revoked").await.unwrap_err();
    assert_eq!(e.reason(), "revoked");
    assert_eq!(e.credential_kind(), Some("agent"));
    let e = r.resolve("auc_expired").await.unwrap_err();
    assert_eq!(e.reason(), "expired");
    assert_eq!(e.credential_kind(), Some("context"));
    assert!(matches!(
        e,
        aurora_gateway::auth::ResolveError::Refused { .. }
    ));
    assert!(resolve(&r, "auc_fresh").await.is_some());
    // Only owner suspended.
    sqlx::query("UPDATE org_members SET status='suspended' WHERE user_id = $1")
        .bind(w.owner)
        .execute(p)
        .await
        .unwrap();
    let r2 = DbCredentialResolver::new(p.clone());
    let e = r2.resolve("auc_fresh").await.unwrap_err();
    assert_eq!(e.reason(), "no_active_owner");
    sqlx::query("UPDATE org_members SET status='active' WHERE user_id = $1")
        .bind(w.owner)
        .execute(p)
        .await
        .unwrap();
    cred(p, w.agent, "aub_boot", "boot", "NULL").await;
    sqlx::query("DELETE FROM agents WHERE id = $1")
        .bind(w.agent)
        .execute(p)
        .await
        .unwrap();
    let r3 = DbCredentialResolver::new(p.clone());
    assert!(resolve(&r3, "aub_boot").await.is_none());
}

// ---- (phase 3, RFE-013, SEC-53) agent-token expiry and use tracking ----------------------------

/// An expired `aug_` token is `ResolveError::Expired` (407 / 28P01 upstream), an unknown one
/// `Ok(None)`; expired context and boot credentials are classified `expired` refusals.
#[tokio::test]
async fn expired_agent_token_is_distinguished_from_unknown_and_revoked() {
    let db = TestDb::new().await;
    let p = db.pool();
    let w = world(p).await;
    cred(
        p,
        w.agent,
        "aug_old",
        "agent",
        "now() - interval '1 second'",
    )
    .await;
    cred(
        p,
        w.agent,
        "auc_old",
        "context",
        "now() - interval '1 second'",
    )
    .await;
    let r = DbCredentialResolver::new(p.clone());
    assert!(matches!(
        r.resolve("aug_old").await,
        Err(aurora_gateway::auth::ResolveError::Expired)
    ));
    // The refusal is answered from the cache for a moment, not by another database read.
    db.pool().close().await;
    assert!(matches!(
        r.resolve("aug_old").await,
        Err(aurora_gateway::auth::ResolveError::Expired)
    ));
}

#[tokio::test]
async fn expired_context_boot_unknown_and_revoked_are_plain_refusals() {
    let db = TestDb::new().await;
    let p = db.pool();
    let w = world(p).await;
    cred(
        p,
        w.agent,
        "auc_old",
        "context",
        "now() - interval '1 second'",
    )
    .await;
    cred(p, w.agent, "aub_old", "boot", "now() - interval '1 second'").await;
    let rev = cred(
        p,
        w.agent,
        "aug_rev",
        "agent",
        "now() - interval '1 second'",
    )
    .await;
    sqlx::query("UPDATE gateway_credentials SET revoked_at = now() WHERE id = $1")
        .bind(rev)
        .execute(p)
        .await
        .unwrap();
    let r = DbCredentialResolver::new(p.clone());
    // (FIX-050) Refusals are classified now; none of these is `agent_token_expired`, and a
    // plain miss stays `Ok(None)`.
    for t in ["auc_old", "aub_old", "aug_rev"] {
        assert!(
            r.resolve(t).await.is_err(),
            "{t}: revoked / non-agent expiry is refused"
        );
        assert!(
            !matches!(
                r.resolve(t).await,
                Err(aurora_gateway::auth::ResolveError::Expired)
            ),
            "{t}: is not `agent_token_expired`"
        );
    }
    assert!(r.resolve("aug_nope").await.unwrap().is_none());
}

/// The identity cache honours `expires_at` without waiting for its 60 s TTL: a token valid for
/// 1.5 s is served from the cache and refused as expired right after, though the cache TTL
/// (60 s) has not elapsed and no invalidation arrived.
#[tokio::test]
async fn cache_honours_expires_at_before_the_ttl_boundary() {
    let db = TestDb::new().await;
    let p = db.pool();
    let w = world(p).await;
    cred(
        p,
        w.agent,
        "aug_short",
        "agent",
        "now() + interval '1500 milliseconds'",
    )
    .await;
    let r = DbCredentialResolver::with_ttls(
        p.clone(),
        Duration::from_secs(60),
        Duration::from_millis(10),
    );
    assert!(resolve(&r, "aug_short").await.is_some());
    assert!(r.cache().len() == 1);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(
        resolve(&r, "aug_short").await.is_some(),
        "still valid and served from the cache"
    );
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(matches!(
        r.resolve("aug_short").await,
        Err(aurora_gateway::auth::ResolveError::Expired)
    ));
    assert!(r.cache().is_empty(), "the cached identity is gone");
}

/// An invalidation that arrives while the token is being read keeps the identity out of the
/// cache; the expiry still comes with the admitted identity.
#[tokio::test]
async fn an_agent_tokens_expiry_survives_an_invalidation_during_the_read() {
    let db = TestDb::new().await;
    let p = db.pool();
    let w = world(p).await;
    cred(
        p,
        w.agent,
        "aug_raced",
        "agent",
        "now() + interval '1 hour'",
    )
    .await;
    let r = Arc::new(DbCredentialResolver::new(p.clone()));
    // Holds the read back until the invalidation has arrived.
    let mut lock = p.begin().await.unwrap();
    sqlx::query("LOCK TABLE gateway_credentials IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let read = tokio::spawn({
        let r = r.clone();
        async move { r.resolve_admitted("aug_raced").await }
    });
    let waiting = "SELECT count(*) FROM pg_locks \
                   WHERE NOT granted AND relation = 'gateway_credentials'::regclass";
    while sqlx::query_scalar::<_, i64>(waiting)
        .fetch_one(p)
        .await
        .unwrap()
        == 0
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    r.cache().invalidate(&Invalidate {
        scope: Scope::User(Uuid::now_v7()),
    });
    lock.commit().await.unwrap();
    let (_, deadline) = read.await.unwrap().unwrap().expect("admitted");
    assert!(r.cache().is_empty(), "the raced read is not cached");
    assert!(deadline.is_some(), "no deadline for the admitted token");
}

// The outage rules for expiry (503, never `agent_token_expired`, no `last_used_at` write) are
// tested in `outage.rs`, which owns the process-wide state gauge.

// ---- (FIX-050, C-630) refusal classification ----------------------------------------------------

/// A miss is classified: revoked, expired (a non-agent kind), or the organization has no
/// active owner (the FIX-050 incident state). The answers keep their cache behaviour, and a
/// revoked row of an ownerless org says `revoked` (revocation is the stronger fact).
#[tokio::test]
async fn refusals_are_classified_revoked_expired_and_no_active_owner() {
    let db = TestDb::new().await;
    let p = db.pool();
    let w = world(p).await;
    // One live agent credential per agent (the invariant), the other kinds beside it.
    cred(p, w.agent, "aug_live", "agent", "NULL").await;
    cred(p, w.agent, "aub_rev", "boot", "NULL").await;
    cred(
        p,
        w.agent,
        "auc_old",
        "context",
        "now() - interval '1 second'",
    )
    .await;
    let rev_boot = cred(p, w.agent, "aub_rev2", "boot", "NULL").await;
    sqlx::query("UPDATE gateway_credentials SET revoked_at = now() WHERE id = $1")
        .bind(rev_boot)
        .execute(p)
        .await
        .unwrap();
    // The ownerless-org fixture: suspend every owner (the FIX-050 incident state).
    sqlx::query("UPDATE org_members SET status = 'suspended' WHERE org_id = $1 AND role = 'owner'")
        .bind(w.org)
        .execute(p)
        .await
        .unwrap();
    // A negative TTL longer than the whole loop: the replay below must come from the cache,
    // not from a re-read against a closed pool.
    let r = DbCredentialResolver::with_ttls(
        p.clone(),
        Duration::from_secs(60),
        Duration::from_secs(60),
    );
    for (t, reason, kind) in [
        ("aug_live", "no_active_owner", "agent"),
        ("aub_rev2", "revoked", "boot"),
        ("auc_old", "expired", "context"),
        ("aug_nope", "unknown", ""),
    ] {
        let e = match r.resolve(t).await {
            Ok(Some(_)) => panic!("{t} resolved"),
            Ok(None) => {
                assert_eq!(reason, "unknown", "{t}");
                continue;
            }
            Err(e) => e,
        };
        assert_eq!(e.reason(), reason, "{t}: {e}");
        assert_eq!(
            e.credential_kind().unwrap_or(""),
            kind,
            "{t}: credential kind"
        );
        assert!(
            matches!(e, aurora_gateway::auth::ResolveError::Refused { .. }),
            "{t} is a Refused, not an Expired/Frozen: {e:?}"
        );
    }
    // The classification is cached with the negative TTL and replayed without a read.
    p.close().await;
    let e = r.resolve("aug_live").await.unwrap_err();
    assert_eq!(e.reason(), "no_active_owner");
    assert_eq!(e.credential_kind(), Some("agent"));
}

/// An owner whose membership returns is served again: the negative cache is cleared by the
/// invalidation the API sends (`user`/`org` scope on the promotion), not by waiting it out.
#[tokio::test]
async fn restoring_an_owner_ends_the_no_active_owner_refusal() {
    let db = TestDb::new().await;
    let p = db.pool();
    let w = world(p).await;
    cred(p, w.agent, "aug_lost", "agent", "NULL").await;
    sqlx::query("UPDATE org_members SET status = 'suspended' WHERE org_id = $1 AND role = 'owner'")
        .bind(w.org)
        .execute(p)
        .await
        .unwrap();
    let (r, hub) = live(p).await;
    let e = r.resolve("aug_lost").await.unwrap_err();
    assert_eq!(e.reason(), "no_active_owner");
    sqlx::query(
        "UPDATE org_members SET status = 'active', role = 'owner' WHERE org_id = $1 AND role = 'owner'",
    )
    .bind(w.org)
    .execute(p)
    .await
    .unwrap();
    notify(
        p,
        Channel::GatewayInvalidate,
        &json!({"scope": "org", "id": w.org}),
    )
    .await
    .unwrap();
    for _ in 0..100 {
        match r.resolve("aug_lost").await {
            Ok(Some(_)) => return,
            Ok(None) => panic!("an owner was restored: not a plain miss"),
            Err(aurora_gateway::auth::ResolveError::Refused { .. }) => {}
            Err(e) => panic!("{e}"),
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    hub.flush_all();
    panic!("the credential stayed refused after the owner was restored");
}

async fn last_used(p: &PgPool, token: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    sqlx::query_scalar("SELECT last_used_at FROM gateway_credentials WHERE token_hash = $1")
        .bind(aurora_core::token::hash(token).to_vec())
        .fetch_one(p)
        .await
        .unwrap()
}

/// `last_used_at` is written in a batch off the request path: nothing is written by `resolve`,
/// one `flush_last_used` writes each used credential once, further uses within the minute queue
/// nothing, and it is skipped while the database is unreachable.
#[tokio::test]
async fn last_used_at_is_batched_and_throttled_to_once_a_minute() {
    let db = TestDb::new().await;
    let p = db.pool();
    let w = world(p).await;
    cred(p, w.agent, "aug_a", "agent", "NULL").await;
    cred(p, w.agent, "auc_b", "context", "now() + interval '1 hour'").await;
    // At most one live agent credential per agent: the unused token belongs to another agent.
    let other = Uuid::now_v7();
    sqlx::query("INSERT INTO agents (id, org_id, workspace_id, handle, name, kind) VALUES ($1,$2,$3,'b','B','byo')")
        .bind(other)
        .bind(w.org)
        .bind(w.ws)
        .execute(p)
        .await
        .unwrap();
    cred(p, other, "aug_unused", "agent", "NULL").await;
    let r = DbCredentialResolver::new(p.clone());
    for _ in 0..5 {
        assert!(resolve(&r, "aug_a").await.is_some());
    }
    assert!(resolve(&r, "auc_b").await.is_some());
    assert_eq!(last_used(p, "aug_a").await, None, "resolve never writes");
    assert_eq!(
        r.flush_last_used().await,
        2,
        "one write per used credential"
    );
    let first = last_used(p, "aug_a").await.expect("written");
    assert!(last_used(p, "auc_b").await.is_some());
    assert_eq!(last_used(p, "aug_unused").await, None);
    // More requests inside the minute queue nothing.
    for _ in 0..5 {
        assert!(resolve(&r, "aug_a").await.is_some());
    }
    assert_eq!(r.flush_last_used().await, 0);
    assert_eq!(last_used(p, "aug_a").await, Some(first));
    // The statement is conditional too: a use queued by another instance within the minute does
    // not rewrite the column.
    let id =
        sqlx::query_scalar::<_, Uuid>("SELECT id FROM gateway_credentials WHERE token_hash = $1")
            .bind(aurora_core::token::hash("aug_a").to_vec())
            .fetch_one(p)
            .await
            .unwrap();
    assert_eq!(
        aurora_db::repo::gateway::touch_last_used(p, &[id])
            .await
            .unwrap(),
        0
    );
    // (Skipped while the database is unreachable: see `outage.rs`.)
    assert_eq!(last_used(p, "aug_unused").await, None);
}

async fn gone_after(
    db: &TestDb,
    r: &DbCredentialResolver,
    token: &str,
    channel: Channel,
    payload: serde_json::Value,
) {
    assert!(resolve(r, token).await.is_some());
    sqlx::query("UPDATE gateway_credentials SET revoked_at = now()")
        .execute(db.pool())
        .await
        .unwrap();
    assert!(
        resolve(r, token).await.is_some(),
        "still cached before notify"
    );
    notify(db.pool(), channel, &payload).await.unwrap();
    for _ in 0..100 {
        if resolve(r, token).await.is_none() {
            sqlx::query("UPDATE gateway_credentials SET revoked_at = NULL")
                .execute(db.pool())
                .await
                .unwrap();
            // Negative entries are dropped by invalidation too; restore for next case.
            tokio::time::sleep(Duration::from_millis(10)).await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("not invalidated: {payload}");
}

#[tokio::test]
async fn notify_invalidates() {
    let db = TestDb::new().await;
    let w = world(db.pool()).await;
    let cid = cred(db.pool(), w.agent, "aug_good", "agent", "NULL").await;
    let (r, _hub) = live(db.pool()).await;
    let g = Channel::GatewayInvalidate;
    let cases = [
        (g, json!({"scope":"credential","id":cid})),
        (g, json!({"scope":"agent","id":w.agent})),
        (g, json!({"scope":"workspace","id":w.ws})),
        (g, json!({"scope":"org","id":w.org})),
        (g, json!({"scope":"all"})),
    ];
    for (c, p) in cases {
        gone_after(&db, &r, "aug_good", c, p).await;
        // Wait out the negative cache clear: invalidation cleared it, and the
        // final resolve re-cached a negative; a restore needs a fresh read.
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

/// A credential of `kind` on `agent` carrying `speaker` in `gateway_credentials.speaker_user_id`.
async fn speaker_cred(pool: &PgPool, agent: Uuid, token: &str, kind: &str, speaker: Uuid) {
    sqlx::query(
        "INSERT INTO gateway_credentials \
         (id, kind, token_hash, display_prefix, agent_id, speaker_user_id) \
         VALUES ($1,$2,$3,'x',$4,$5)",
    )
    .bind(Uuid::now_v7())
    .bind(kind)
    .bind(aurora_core::token::hash(token).to_vec())
    .bind(agent)
    .bind(speaker)
    .execute(pool)
    .await
    .unwrap();
}

/// RFE-005 (D-49, SEC-44): only a hosted context credential carries the speaker, and only while
/// the speaker holds `can_use`; the cached identity follows `user` invalidations.
#[tokio::test]
async fn speaker_binding_follows_can_use() {
    let db = TestDb::new().await;
    let p = db.pool();
    let w = world(p).await;
    let hosted = Uuid::now_v7();
    sqlx::query("INSERT INTO agents (id, org_id, workspace_id, handle, name, kind) VALUES ($1,$2,$3,'h','H','hosted')")
        .bind(hosted)
        .bind(w.org)
        .bind(w.ws)
        .execute(p)
        .await
        .unwrap();
    // An org role grants no workspace right (D-477): the org owner speaks as a workspace owner
    // through an own binding; the org admin has none and so no `can_use`.
    sqlx::query(
        "INSERT INTO workspace_access (workspace_id, user_id, role) VALUES ($1,$2,'owner')",
    )
    .bind(w.ws)
    .bind(w.owner)
    .execute(p)
    .await
    .unwrap();
    speaker_cred(p, hosted, "auc_bound", "context", w.bound).await;
    speaker_cred(p, hosted, "auc_owner", "context", w.owner).await;
    speaker_cred(p, hosted, "auc_admin", "context", w.admin).await;
    speaker_cred(p, hosted, "auc_unbound", "context", w.unbound).await;
    speaker_cred(p, hosted, "auc_suspended", "context", w.suspended).await;
    // Never trusted: a BYO agent mints its own context credentials; other kinds carry none.
    speaker_cred(p, w.agent, "auc_byo", "context", w.bound).await;
    speaker_cred(p, hosted, "aug_agent", "agent", w.bound).await;
    let (r, _hub) = live(p).await;
    let speaker = |t: &'static str| {
        let r = r.clone();
        async move { resolve(&r, t).await.expect(t).speaker_user_id }
    };
    assert_eq!(speaker("auc_bound").await, Some(w.bound));
    assert_eq!(speaker("auc_owner").await, Some(w.owner));
    assert_eq!(
        speaker("auc_admin").await,
        None,
        "an org role is not can_use"
    );
    assert_eq!(speaker("auc_unbound").await, None, "no can_use");
    assert_eq!(speaker("auc_suspended").await, None, "suspended member");
    assert_eq!(speaker("auc_byo").await, None, "BYO context");
    assert_eq!(speaker("aug_agent").await, None, "not a context credential");

    // The speaker loses access mid-turn: the credential stays valid, the speaker is dropped
    // as soon as the `user` invalidation reaches the gateway.
    sqlx::query("DELETE FROM workspace_access WHERE workspace_id = $1 AND user_id = $2")
        .bind(w.ws)
        .bind(w.bound)
        .execute(p)
        .await
        .unwrap();
    notify(
        p,
        Channel::AuthRevoked,
        &json!({"kind":"user","id":w.bound}),
    )
    .await
    .unwrap();
    let mut dropped = false;
    for _ in 0..100 {
        if speaker("auc_bound").await.is_none() {
            dropped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(dropped, "speaker kept after losing can_use");
    assert_eq!(
        speaker("auc_owner").await,
        Some(w.owner),
        "others unaffected"
    );
}

#[tokio::test]
async fn instance_registers_and_heartbeats() {
    let db = TestDb::new().await;
    let id = Uuid::now_v7();
    let (tx, rx) = tokio::sync::watch::channel(false);
    let h = tokio::spawn(aurora_gateway::instance::run(
        db.pool().clone(),
        id,
        Duration::from_millis(100),
        rx,
    ));
    let q = "SELECT last_seen_at FROM gateway_instances WHERE id = $1";
    let mut first = None;
    for _ in 0..50 {
        first = sqlx::query_scalar::<_, chrono_ts>(q)
            .bind(id)
            .fetch_optional(db.pool())
            .await
            .unwrap();
        if first.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let first = first.expect("registered");
    tokio::time::sleep(Duration::from_millis(400)).await;
    let later: chrono_ts = sqlx::query_scalar(q)
        .bind(id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert!(later > first);
    tx.send(true).unwrap();
    h.await.unwrap();
    let stopped: Option<chrono_ts> =
        sqlx::query_scalar("SELECT stopped_at FROM gateway_instances WHERE id = $1")
            .bind(id)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert!(stopped.is_some());
}

/// RFE-006 (SEC-45): a credential of an effectively frozen agent is refused (the broadest flag
/// names the level), the refusal is never cached past an invalidation, and unfreezing restores
/// the very same token at once.
#[tokio::test]
async fn frozen_agents_are_refused_at_every_level_and_unfreeze_is_instant() {
    use aurora_gateway::auth::ResolveError;
    let db = TestDb::new().await;
    let p = db.pool();
    let w = world(p).await;
    let cid = cred(p, w.agent, "aug_f", "agent", "NULL").await;
    cred(p, w.agent, "auc_f", "context", "now() + interval '1 hour'").await;
    let (r, _hub) = live(p).await;
    assert!(resolve(&r, "aug_f").await.is_some());
    let set = |table: &'static str, id: Uuid, on: bool| async move {
        let sql = if on {
            format!(
                "UPDATE {table} SET frozen_at = now(), frozen_reason = 'drill', frozen_authority = 'org_admin' WHERE id = $1"
            )
        } else {
            format!(
                "UPDATE {table} SET frozen_at = NULL, frozen_reason = NULL, frozen_authority = NULL, frozen_by_user_id = NULL WHERE id = $1"
            )
        };
        sqlx::query(sqlx::AssertSqlSafe(&*sql))
            .bind(id)
            .execute(p)
            .await
            .unwrap();
    };
    let wait_frozen = |want: Option<&'static str>| {
        let r = r.clone();
        async move {
            for _ in 0..100 {
                let got = match r.resolve("aug_f").await {
                    Err(ResolveError::Frozen { level }) => Some(level),
                    Ok(Some(_)) => None,
                    other => panic!("{other:?}"),
                };
                if got == want {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("never reached {want:?}");
        }
    };
    for (table, id, level) in [
        ("agents", w.agent, "agent"),
        ("workspaces", w.ws, "workspace"),
        ("organizations", w.org, "org"),
    ] {
        set(table, id, true).await;
        notify(
            p,
            Channel::GatewayInvalidate,
            &json!({"scope": if level == "org" { "org" } else { level }, "id": id}),
        )
        .await
        .unwrap();
        wait_frozen(Some(level)).await;
        // Every credential kind of the agent is refused, also by id (live-tunnel re-checks).
        assert!(matches!(
            r.resolve("auc_f").await,
            Err(ResolveError::Frozen { .. })
        ));
        assert!(matches!(
            r.resolve_credential(cid).await,
            Err(ResolveError::Frozen { .. })
        ));
        set(table, id, false).await;
        notify(
            p,
            Channel::GatewayInvalidate,
            &json!({"scope": level, "id": id}),
        )
        .await
        .unwrap();
        wait_frozen(None).await;
    }
    // Broadest wins: org + agent frozen reports `org`; lifting the org leaves `agent`.
    set("agents", w.agent, true).await;
    set("organizations", w.org, true).await;
    notify(p, Channel::GatewayInvalidate, &json!({"scope": "all"}))
        .await
        .unwrap();
    wait_frozen(Some("org")).await;
    set("organizations", w.org, false).await;
    notify(p, Channel::GatewayInvalidate, &json!({"scope": "all"}))
        .await
        .unwrap();
    wait_frozen(Some("agent")).await;
}

#[allow(non_camel_case_types)]
type chrono_ts = sqlx::types::chrono::DateTime<sqlx::types::chrono::Utc>;
