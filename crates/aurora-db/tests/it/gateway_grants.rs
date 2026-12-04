#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! FIX-016: the gateway grants (03 §Gateway database role grants) applied to a fresh login role,
//! then the gateway's statements run as that role. The privilege check happens at plan time, so
//! `… WHERE false` statements prove a grant without needing rows.

use aurora_db::grants::{GrantsError, apply_gateway_grants};
use aurora_testkit::TestDb;
use sqlx::{Connection, PgConnection};

/// The SQLSTATE of a failed statement run as the role (`None` when it succeeded).
async fn code(conn: &mut PgConnection, sql: &str) -> Option<String> {
    match sqlx::query(sqlx::AssertSqlSafe(sql)).execute(conn).await {
        Ok(_) => None,
        Err(sqlx::Error::Database(e)) => e.code().map(|c| c.to_string()),
        Err(e) => panic!("{sql}: {e}"),
    }
}

/// (P6-CARD-4 review, D-554) The park and grant statements of `repo::gateway`, run as the role
/// exactly as the gateway runs them: the grant lookup, the consume, the "already parked" check
/// and the park itself, the deny cooldown and the live hold, on real rows. The card, the request
/// line and the decider stay unread.
#[tokio::test]
async fn the_role_parks_and_consumes_grants_and_reads_no_card() {
    use aurora_db::repo::gateway as repo;
    use uuid::Uuid;
    let (_db, pool) = TestDb::with_pool().await;
    let role = format!("aurora_test_gw_{}", Uuid::now_v7().simple());
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE ROLE \"{role}\" LOGIN PASSWORD 'pw' NOSUPERUSER NOCREATEDB NOCREATEROLE"
    )))
    .execute(&pool)
    .await
    .unwrap();
    apply_gateway_grants(&pool, &role).await.unwrap();
    let opts = (*pool.connect_options())
        .clone()
        .username(&role)
        .password("pw");
    let gw = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect_with(opts.clone())
        .await
        .unwrap();
    let (agent, conv, ws) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());

    assert!(
        repo::ready_grants(&gw, agent, conv)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(!repo::consume_grant(&gw, Uuid::now_v7()).await.unwrap());
    assert!(
        repo::parked_answers(&gw, ws, agent, conv, 60.0)
            .await
            .unwrap()
            .is_empty()
    );
    let row = repo::NewApproval {
        id: Uuid::now_v7(),
        org_id: Uuid::now_v7(),
        workspace_id: ws,
        agent_id: agent,
        conversation_id: Some(conv),
        turn_id: None,
        gateway_instance_id: Uuid::now_v7(),
        method: "PUT".into(),
        host: "gitlab.example".into(),
        path: "/api/v4/suggestions/1/apply".into(),
        connection_id: None,
        app_id: Some("gitlab".into()),
        tool_id: Some("apply_suggestion".into()),
        rule_logical_id: None,
        rule_name: None,
        summary: serde_json::json!({"title": "t", "fields": []}),
        batch_id: None,
        batch_label: None,
        batch_total: None,
        context_label: None,
        timeout_secs: 60.0,
    };
    let limits = repo::ParkLimits {
        max_pending_per_agent: 10,
        per_agent_hour: 10,
        deny_cooldown_secs: 60.0,
    };
    let park = || {
        repo::insert_parked(
            &gw,
            &row,
            b"salt",
            b"fingerprint",
            limits,
            &|s, f| s == b"salt" && f == b"fingerprint",
            Some(b"digest".as_slice()),
        )
    };
    assert!(matches!(park().await.unwrap(), repo::ParkOutcome::Parked { id, .. } if id == row.id));
    // The repeat is answered by the waiting row, before and inside the park.
    let waiting = repo::parked_answers(&gw, ws, agent, conv, 60.0)
        .await
        .unwrap();
    assert_eq!(
        (waiting.len(), waiting[0].id, waiting[0].denied),
        (1, row.id, false)
    );
    assert!(matches!(
        park().await.unwrap(),
        repo::ParkOutcome::Existing { id, .. } if id == row.id
    ));
    // Approved by the API (not the role): the grant is found once and consumed once.
    sqlx::query(
        "UPDATE approvals SET status = 'approved', decided_at = now(), resume_state = 'ready', \
         resume_expires_at = now() + interval '1 hour' WHERE id = $1",
    )
    .bind(row.id)
    .execute(&pool)
    .await
    .unwrap();
    let grants = repo::ready_grants(&gw, agent, conv).await.unwrap();
    assert_eq!(grants.len(), 1);
    assert_eq!(
        grants[0].card_lookups.as_deref(),
        Some(b"digest".as_slice())
    );
    assert!(repo::consume_grant(&gw, row.id).await.unwrap());
    assert!(!repo::consume_grant(&gw, row.id).await.unwrap());
    // Denied a moment ago: the cooldown answers.
    let denied = repo::NewApproval {
        id: Uuid::now_v7(),
        ..row.clone()
    };
    repo::insert_parked(&gw, &denied, b"salt2", b"fp2", limits, &|_, _| false, None)
        .await
        .unwrap();
    sqlx::query("UPDATE approvals SET status = 'denied', decided_at = now() WHERE id = $1")
        .bind(denied.id)
        .execute(&pool)
        .await
        .unwrap();
    let answers = repo::parked_answers(&gw, ws, agent, conv, 60.0)
        .await
        .unwrap();
    assert!(answers.iter().any(|a| a.id == denied.id && a.denied));
    // The live hold, as before.
    let held = repo::NewApproval {
        id: Uuid::now_v7(),
        ..row.clone()
    };
    repo::insert_approval(&gw, &held).await.unwrap();
    assert_eq!(
        repo::get_approval_status(&gw, held.id)
            .await
            .unwrap()
            .as_deref(),
        Some("pending")
    );
    gw.close().await;

    let mut c = PgConnection::connect_with(&opts).await.unwrap();
    for sql in [
        "SELECT summary FROM approvals WHERE false",
        "SELECT method, host, path FROM approvals WHERE false",
        "SELECT rule_logical_id FROM approvals WHERE false",
        "SELECT decided_by_user_id FROM approvals WHERE false",
        "SELECT * FROM approvals WHERE false",
    ] {
        assert_eq!(code(&mut c, sql).await.as_deref(), Some("42501"), "{sql}");
    }
    c.close().await.ok();
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP OWNED BY \"{role}\"")))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP ROLE \"{role}\"")))
        .execute(&pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn missing_role_message_names_both_ways_out() {
    let (_db, pool) = TestDb::with_pool().await;
    let err = apply_gateway_grants(&pool, "fix016_no_such_role")
        .await
        .unwrap_err();
    assert!(matches!(err, GrantsError::RoleMissing(_)));
    assert_eq!(
        err.to_string(),
        "gateway role \"fix016_no_such_role\" does not exist: create it (CREATE ROLE fix016_no_such_role LOGIN PASSWORD '…') or unset database.gateway_role"
    );
}

#[tokio::test]
async fn grants_are_idempotent_and_sufficient_for_the_gateway() {
    let (_db, pool) = TestDb::with_pool().await;
    // The DBA's step: a login role with a password and nothing else (cluster-wide, so dropped below).
    let role = format!("aurora_test_gw_{}", uuid::Uuid::now_v7().simple());
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE ROLE \"{role}\" LOGIN PASSWORD 'pw' NOSUPERUSER NOCREATEDB NOCREATEROLE"
    )))
    .execute(&pool)
    .await
    .unwrap();
    // (FIX-106) An earlier release granted `api_keys`: applying the grants takes it back.
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "GRANT SELECT ON api_keys TO \"{role}\""
    )))
    .execute(&pool)
    .await
    .unwrap();
    // `migrate` applies the grants after every upgrade: twice must be fine.
    apply_gateway_grants(&pool, &role).await.unwrap();
    apply_gateway_grants(&pool, &role).await.unwrap();

    let opts = (*pool.connect_options())
        .clone()
        .username(&role)
        .password("pw");
    let mut c = PgConnection::connect_with(&opts).await.unwrap();

    // Reads the gateway performs (tables and the two column-restricted views).
    for t in [
        "organizations",
        "workspaces",
        "workspace_access",
        "org_members",
        "gateway_users",
        "agents",
        "gateway_credentials",
        "secrets",
        "app_connections",
        "app_oauth_clients",
        "app_instances",
        "grants",
        "derived_rules",
        "policy_generations",
        "policy_rules",
        "registry_snapshots",
        "gateway_plugin_packages",
        "host_claim_decisions",
        "org_app_availability",
        "groups",
        "group_members",
        "group_workspace_access",
        "instance_settings",
    ] {
        assert_eq!(
            code(&mut c, &format!("SELECT * FROM {t} WHERE false")).await,
            None,
            "SELECT on {t}"
        );
    }
    // Writes.
    for sql in [
        "INSERT INTO approvals (id) SELECT gen_random_uuid() WHERE false",
        "UPDATE approvals SET id = id WHERE false",
        "INSERT INTO gateway_instances (id) SELECT gen_random_uuid() WHERE false",
        "UPDATE gateway_instances SET id = id WHERE false",
        "INSERT INTO request_log (id) SELECT gen_random_uuid() WHERE false",
        "UPDATE app_connections SET updated_at = now(), status = status, status_reason = status_reason, \
         credentials_ref = credentials_ref, credentials_version = credentials_version, \
         credentials_expires_at = credentials_expires_at, reauth_required_at = reauth_required_at, \
         last_used_at = last_used_at WHERE false",
        "UPDATE secrets SET last_used_at = last_used_at, origin = origin WHERE false",
        "UPDATE gateway_credentials SET last_used_at = last_used_at WHERE false",
        // The gateway's own statements on these two (repo/gateway.rs): WHERE needs SELECT on the columns read.
        "SELECT status FROM approvals WHERE id = gen_random_uuid()",
        "UPDATE approvals SET status = 'expired', decided_at = now(), resolved_at = now(), \
         updated_at = now() WHERE id = gen_random_uuid() AND status = 'pending'",
        "UPDATE approvals SET status = 'abandoned', resolved_at = now(), updated_at = now() \
         WHERE gateway_instance_id = gen_random_uuid() AND status = 'pending'",
        "UPDATE gateway_instances SET last_seen_at = now() WHERE id = gen_random_uuid()",
        "UPDATE gateway_instances SET stopped_at = now(), updated_at = now() WHERE id = gen_random_uuid()",
        "SELECT pg_try_advisory_lock(1), pg_advisory_unlock(1), pg_advisory_unlock_all()",
        "SELECT pg_try_advisory_xact_lock(1, 2)",
    ] {
        assert_eq!(code(&mut c, sql).await, None, "{sql}");
    }
    // Nothing beyond that: the full user/package tables, other writes, DDL (42501 insufficient_privilege).
    for sql in [
        "SELECT * FROM users WHERE false",
        "SELECT * FROM plugin_packages WHERE false",
        "SELECT * FROM audit_log WHERE false",
        // (FIX-106) No gateway query reads the hashed user API keys.
        "SELECT * FROM api_keys WHERE false",
        "SELECT summary FROM approvals WHERE false",
        "SELECT hostname FROM gateway_instances WHERE false",
        "UPDATE users SET id = id WHERE false",
        "DELETE FROM approvals WHERE false",
        "DELETE FROM request_log WHERE false",
        "UPDATE request_log SET id = id WHERE false",
        "UPDATE secrets SET id = id WHERE false",
        "UPDATE app_connections SET id = id WHERE false",
        "INSERT INTO agents (id) SELECT gen_random_uuid() WHERE false",
        // (P4-GRP-1) The gateway reads the group tables and never writes them.
        "INSERT INTO group_members (group_id) SELECT gen_random_uuid() WHERE false",
        "DELETE FROM groups WHERE false",
        "CREATE TABLE gw_scratch (a int)",
    ] {
        assert_eq!(code(&mut c, sql).await.as_deref(), Some("42501"), "{sql}");
    }
    c.close().await.ok();

    sqlx::query(sqlx::AssertSqlSafe(format!("DROP OWNED BY \"{role}\"")))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP ROLE \"{role}\"")))
        .execute(&pool)
        .await
        .unwrap();
}
