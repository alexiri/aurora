#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! P6-MIX-1 (D-528(b), SEC-182): `20261201000303` rewrites every v1 `agents.model_roles` row
//! (`{ endpoint_id, large?, medium?, small? }`) to v2 (`{ <level>: { secret_id, model } }`) with
//! the key the gateway would have injected for that agent on that endpoint: a granted LLM key, an
//! active one first, then workspace scope before organization scope, then the oldest. A row with no
//! granted key there becomes
//! null. Never a key of another agent, workspace or organization. `subagent_model` is untouched,
//! and the new CHECK refuses every malformed v2 shape.
use aurora_db::PgPool;
use aurora_testkit::TestDb;
use serde_json::{Value, json};
use sqlx::migrate::Migrator;
use uuid::Uuid;

const VERSION: i64 = 20_261_201_000_303;

struct Seed {
    pool: PgPool,
    org: Uuid,
    ws: Uuid,
}

impl Seed {
    async fn org_ws(pool: &PgPool, slug: &str) -> (Uuid, Uuid) {
        let (org, ws) = (Uuid::now_v7(), Uuid::now_v7());
        sqlx::query(
            "INSERT INTO organizations (id, slug, name, external_id) VALUES ($1, $2, $2, $2)",
        )
        .bind(org)
        .bind(slug)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO workspaces (id, org_id, slug, name) VALUES ($1, $2, $3, $3)")
            .bind(ws)
            .bind(org)
            .bind(slug)
            .execute(pool)
            .await
            .unwrap();
        (org, ws)
    }

    async fn workspace(&self, slug: &str) -> Uuid {
        let ws = Uuid::now_v7();
        sqlx::query("INSERT INTO workspaces (id, org_id, slug, name) VALUES ($1, $2, $3, $3)")
            .bind(ws)
            .bind(self.org)
            .bind(slug)
            .execute(&self.pool)
            .await
            .unwrap();
        ws
    }

    /// A v1 row; `roles` is the stored v1 JSON.
    async fn agent(&self, handle: &str, roles: Option<Value>, sub: &str) -> Uuid {
        let a = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO agents (id, org_id, workspace_id, handle, name, kind, harness, model_roles,
                 subagent_model)
             VALUES ($1, $2, $3, $4, $4, 'hosted', 'claude-code', $5, $6)",
        )
        .bind(a)
        .bind(self.org)
        .bind(self.ws)
        .bind(handle)
        .bind(roles)
        .bind(sub)
        .execute(&self.pool)
        .await
        .unwrap();
        a
    }

    /// An LLM key on `endpoint`, `age` minutes old.
    async fn key(
        &self,
        org: Uuid,
        ws: Option<Uuid>,
        endpoint: &str,
        status: &str,
        age: i32,
    ) -> Uuid {
        let s = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO secrets (id, org_id, workspace_id, name, kind, llm_provider, llm_auth_mode,
                 llm_endpoint_id, host_pattern, injection, value_source, value_ref, status, created_at)
             VALUES ($1, $2, $3, $4, 'llm', 'litellm', 'api_key', $5, 'h', '{}', 'managed', 'x', $6,
                 now() - make_interval(mins => $7))",
        )
        .bind(s)
        .bind(org)
        .bind(ws)
        .bind(format!("k-{s}"))
        .bind(endpoint)
        .bind(status)
        .bind(age)
        .execute(&self.pool)
        .await
        .unwrap();
        s
    }

    async fn grant(&self, agent: Uuid, secret: Uuid) {
        sqlx::query(
            "INSERT INTO grants (id, workspace_id, agent_id, secret_id) VALUES ($1, $2, $3, $4)",
        )
        .bind(Uuid::now_v7())
        .bind(self.ws)
        .bind(agent)
        .bind(secret)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn row(&self, agent: Uuid) -> (Option<Value>, String) {
        sqlx::query_as("SELECT model_roles, subagent_model FROM agents WHERE id = $1")
            .bind(agent)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

fn v1(endpoint: &str) -> Value {
    json!({"endpoint_id": endpoint, "large": "m-big", "small": "m-small"})
}

fn v2(secret: Uuid) -> Value {
    json!({"large": {"secret_id": secret, "model": "m-big"},
           "small": {"secret_id": secret, "model": "m-small"}})
}

#[tokio::test]
async fn v1_rows_take_the_key_the_gateway_would_inject() {
    let (_db, pool) = TestDb::unmigrated_with_pool().await;
    assert!(
        aurora_db::MIGRATOR.iter().any(|m| m.version == VERSION),
        "the migration exists"
    );
    let before: Vec<_> = aurora_db::MIGRATOR
        .iter()
        .filter(|m| m.version < VERSION)
        .cloned()
        .collect();
    Migrator::with_migrations(before).run(&pool).await.unwrap();
    let (org, ws) = Seed::org_ws(&pool, "o").await;
    let (other_org, _) = Seed::org_ws(&pool, "x").await;
    let s = Seed {
        pool: pool.clone(),
        org,
        ws,
    };
    let other_ws = s.workspace("other").await;

    // A workspace key beats an older organization key.
    let both = s.agent("both", Some(v1("ep")), "small").await;
    let org_old = s.key(org, None, "ep", "active", 100).await;
    let ws_new = s.key(org, Some(ws), "ep", "active", 1).await;
    s.grant(both, org_old).await;
    s.grant(both, ws_new).await;

    // Two organization keys that both work: the oldest.
    let two = s.agent("two", Some(v1("ep")), "inherit").await;
    let newer = s.key(org, None, "ep", "active", 5).await;
    let older = s.key(org, None, "ep", "active", 50).await;
    s.grant(two, newer).await;
    s.grant(two, older).await;

    // A key that works comes before one that does not, whatever its scope and age: under v1 the
    // sizes ran on it, and the first turn would drop them all from a dead one.
    let dead_ws = s.agent("deadws", Some(v1("ep")), "inherit").await;
    let revoked = s.key(org, Some(ws), "ep", "rejected", 100).await;
    let working = s.key(org, None, "ep", "active", 1).await;
    s.grant(dead_ws, revoked).await;
    s.grant(dead_ws, working).await;

    // No key works: the usual order among them (the drop rule then names the key).
    let all_dead = s.agent("alldead", Some(v1("ep")), "inherit").await;
    let dead_org = s.key(org, None, "ep", "rejected", 100).await;
    let proposed_ws = s.key(org, Some(ws), "ep", "proposed", 1).await;
    s.grant(all_dead, dead_org).await;
    s.grant(all_dead, proposed_ws).await;

    // No key on the endpoint: null. Keys that are not this agent's to use never count: one
    // granted to another agent, one of another workspace, one of another organization, one on
    // another endpoint.
    let none = s.agent("none", Some(v1("ep")), "large").await;
    let others = s.agent("others", None, "inherit").await;
    let someone_elses = s.key(org, None, "ep", "active", 200).await;
    s.grant(others, someone_elses).await;
    let foreign_ws = s.key(org, Some(other_ws), "ep", "active", 200).await;
    s.grant(none, foreign_ws).await;
    let foreign_org = s.key(other_org, None, "ep", "active", 200).await;
    s.grant(none, foreign_org).await;
    let elsewhere = s.key(org, None, "ep-two", "active", 200).await;
    s.grant(none, elsewhere).await;

    aurora_db::migrate(&pool).await.unwrap();

    assert_eq!(s.row(both).await, (Some(v2(ws_new)), "small".to_owned()));
    assert_eq!(s.row(two).await, (Some(v2(older)), "inherit".to_owned()));
    assert_eq!(
        s.row(dead_ws).await,
        (Some(v2(working)), "inherit".to_owned())
    );
    assert_eq!(
        s.row(all_dead).await,
        (Some(v2(proposed_ws)), "inherit".to_owned())
    );
    assert_eq!(s.row(none).await, (None, "large".to_owned()));
    assert_eq!(s.row(others).await, (None, "inherit".to_owned()));
}

#[tokio::test]
async fn the_check_refuses_each_malformed_v2_shape() {
    let (_db, pool) = TestDb::with_pool().await;
    let (org, ws) = Seed::org_ws(&pool, "o").await;
    let s = Seed {
        pool: pool.clone(),
        org,
        ws,
    };
    let a = s.agent("a", None, "inherit").await;
    let id = Uuid::now_v7();
    let set = |v: Value| {
        let pool = pool.clone();
        async move {
            sqlx::query("UPDATE agents SET model_roles = $2 WHERE id = $1")
                .bind(a)
                .bind(v)
                .execute(&pool)
                .await
        }
    };
    let good = json!({"secret_id": id, "model": "m"});
    set(json!({"large": good})).await.unwrap();
    set(json!({"large": good, "medium": good, "small": good}))
        .await
        .unwrap();
    for bad in [
        json!({}),
        json!([]),
        json!("m"),
        json!({"large": "m"}),
        json!({"large": null}),
        json!({"large": {}}),
        json!({"large": {"model": "m"}}),
        json!({"large": {"secret_id": id}}),
        json!({"large": {"secret_id": id, "model": "m", "extra": 1}}),
        json!({"large": {"secret_id": "not-a-uuid", "model": "m"}}),
        json!({"large": {"secret_id": 1, "model": "m"}}),
        json!({"large": {"secret_id": id, "model": "a b"}}),
        json!({"large": {"secret_id": id, "model": "$(id)"}}),
        json!({"large": {"secret_id": id, "model": 1}}),
        json!({"large": {"secret_id": id, "model": "a".repeat(201)}}),
        json!({"subagent": good}),
        json!({"large": good, "subagent": good}),
        json!({"endpoint_id": "ep", "large": "m"}),
    ] {
        assert!(set(bad.clone()).await.is_err(), "{bad} must be refused");
    }
    // The subagent default stays a pointer to a size (no new value).
    for (value, ok) in [("inherit", true), ("small", true), ("custom", false)] {
        let r = sqlx::query("UPDATE agents SET subagent_model = $2 WHERE id = $1")
            .bind(a)
            .bind(value)
            .execute(&pool)
            .await;
        assert_eq!(r.is_ok(), ok, "{value}");
    }
}
