#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! P6-XORG-1 (D-543, D-549, SEC-190): agent links across organizations. Nothing crosses unless
//! both organizations allow it, the person may use both workspaces **in their own right**, and
//! the receiving side's governance gate passes; everything else stays exactly as denied as before.

use crate::common::*;
use aurora_api::domains::peer_tasks::service as peers;
use aurora_api::domains::tools::{ToolCallContext, ToolContext, registry};
use aurora_config::LlmEndpoint;
use aurora_protocol::tools::{ToolContent, ToolResult};
use http::Method;
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

const TEXT: &str = "please reconcile the secret ledger";

struct Person {
    id: Uuid,
    tok: String,
}

struct X {
    h: Harness,
    org_a: Uuid,
    org_b: Uuid,
    ws_a: Uuid,
    ws_b: Uuid,
    /// Daneel (org A) and NightManager (org B).
    a: Uuid,
    b: Uuid,
    /// Approver of both workspaces, member of both organizations.
    u: Person,
    /// Owner of org A and of org B, bound to no workspace (administers, does not use).
    admin: Person,
    /// Plain member of org A with a binding on ws A only.
    only_a: Person,
}

async fn person(h: &Harness, email: &str, orgs: &[(Uuid, &str)], ws: &[(Uuid, &str)]) -> Person {
    let id = h.user(email, false).await;
    for (org, role) in orgs {
        h.member(*org, id, role, "active").await;
    }
    for (w, role) in ws {
        h.bind_ws(*w, id, role).await;
    }
    let (_, tok) = h.good_session(id).await;
    Person { id, tok }
}

async fn x() -> X {
    let h = Harness::with_config(|c| {
        c.llm.endpoints = vec![
            LlmEndpoint {
                id: "anthropic".into(),
                provider: "anthropic".into(),
                ..LlmEndpoint::default()
            },
            LlmEndpoint {
                id: "other".into(),
                provider: "litellm".into(),
                base_url: Some("http://127.0.0.1:1".into()),
                ..LlmEndpoint::default()
            },
        ];
    })
    .await;
    let (org_a, org_b) = (h.org().await, h.org().await);
    sqlx::query("UPDATE organizations SET name = 'Org Alpha' WHERE id = $1")
        .bind(org_a)
        .execute(h.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE organizations SET name = 'Org Bravo' WHERE id = $1")
        .bind(org_b)
        .execute(h.pool())
        .await
        .unwrap();
    let (ws_a, ws_b) = (h.workspace(org_a).await, h.workspace(org_b).await);
    let a = h.hosted_agent(org_a, ws_a, "daneel").await;
    let b = h.hosted_agent(org_b, ws_b, "nightmanager").await;
    let u = person(
        &h,
        "u@x.io",
        &[(org_a, "member"), (org_b, "member")],
        &[(ws_a, "approver"), (ws_b, "approver")],
    )
    .await;
    let admin = person(&h, "admin@x.io", &[(org_a, "owner"), (org_b, "owner")], &[]).await;
    let only_a = person(
        &h,
        "only_a@x.io",
        &[(org_a, "member")],
        &[(ws_a, "approver")],
    )
    .await;
    X {
        h,
        org_a,
        org_b,
        ws_a,
        ws_b,
        a,
        b,
        u,
        admin,
        only_a,
    }
}

impl X {
    /// Both organizations switch it on (the stored form the settings route writes).
    async fn enable(&self, org: Uuid, extra: Value) {
        let mut s = json!({"enabled": true, "partners": null, "governance_gate": true});
        for (k, v) in extra.as_object().cloned().unwrap_or_default() {
            s[k] = v;
        }
        sqlx::query("UPDATE organizations SET settings = jsonb_set(settings, '{agent_links_cross_org}', $2) WHERE id = $1")
            .bind(org)
            .bind(s)
            .execute(self.h.pool())
            .await
            .unwrap();
    }

    async fn enable_both(&self) {
        self.enable(self.org_a, json!({})).await;
        self.enable(self.org_b, json!({})).await;
    }

    async fn call(&self, who: &Person, m: Method, uri: &str, body: Option<Value>) -> (u16, Value) {
        self.h.call_tok(&who.tok, m, uri, body).await
    }

    async fn link(&self, who: &Person, agent: Uuid, peer: Uuid, dir: &str) -> (u16, Value) {
        self.call(
            who,
            Method::POST,
            &format!("/v1/agents/{agent}/links"),
            Some(json!({"peer_agent_id": peer, "direction": dir})),
        )
        .await
    }

    async fn linkable(&self, who: &Person, agent: Uuid) -> Vec<Value> {
        let (s, v) = self
            .call(
                who,
                Method::GET,
                &format!("/v1/agents/{agent}/linkable"),
                None,
            )
            .await;
        assert_eq!(s, 200, "{v}");
        v["items"].as_array().unwrap().clone()
    }

    async fn conversation(&self, agent: Uuid) -> Uuid {
        let id = Uuid::now_v7();
        let ws: Uuid = sqlx::query_scalar("SELECT workspace_id FROM agents WHERE id = $1")
            .bind(agent)
            .fetch_one(self.h.pool())
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO conversations (id, agent_id, workspace_id, kind, external_ref, last_activity_at)
             VALUES ($1,$2,$3,'api',$1::text, now())",
        )
        .bind(id)
        .bind(agent)
        .bind(ws)
        .execute(self.h.pool())
        .await
        .unwrap();
        id
    }

    /// A conversation of `agent` with a running person turn by `user`: `(conv, turn)`.
    async fn person_turn(&self, agent: Uuid, user: Uuid) -> (Uuid, Uuid) {
        let conv = self.conversation(agent).await;
        let turn = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO turns (id, conversation_id, agent_id, role, status, door, speaker_kind,
                speaker_user_id, speaker_label, text)
             VALUES ($1,$2,$3,'turn','running','{\"kind\":\"web\"}','person',$4,'Speaker','hello')",
        )
        .bind(turn)
        .bind(conv)
        .bind(agent)
        .bind(user)
        .execute(self.h.pool())
        .await
        .unwrap();
        (conv, turn)
    }

    async fn tool(
        &self,
        agent: Uuid,
        conv: Uuid,
        turn: Option<Uuid>,
        name: &str,
        args: Value,
    ) -> ToolResult {
        let (ws, org): (Uuid, Uuid) =
            sqlx::query_as("SELECT workspace_id, org_id FROM agents WHERE id = $1")
                .bind(agent)
                .fetch_one(self.h.pool())
                .await
                .unwrap();
        let ctx = ToolCallContext {
            agent: ToolContext {
                pool: self.h.pool().clone(),
                agent_id: agent,
                workspace_id: ws,
                org_id: org,
            },
            conversation_id: conv,
            turn_id: turn,
            call_id: "c1".into(),
            state: self.h.state.clone(),
        };
        registry()
            .call(&ctx, name, args, Duration::from_secs(20))
            .await
    }

    /// `agent` sends `message_agent` to `target` in a fresh conversation where `by` speaks.
    async fn message(&self, agent: Uuid, by: Uuid, target: &str) -> (Uuid, ToolResult) {
        let (conv, turn) = self.person_turn(agent, by).await;
        let res = self
            .tool(
                agent,
                conv,
                Some(turn),
                "message_agent",
                json!({"agent": target, "text": TEXT}),
            )
            .await;
        (conv, res)
    }

    async fn audit(&self, action: &str) -> Vec<(Option<Uuid>, Value)> {
        sqlx::query_as(
            "SELECT org_id, metadata FROM audit_log WHERE action = $1 AND critical ORDER BY created_at, id",
        )
        .bind(action)
        .fetch_all(self.h.pool())
        .await
        .unwrap()
    }

    async fn one<
        T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
    >(
        &self,
        sql: &str,
    ) -> T {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(self.h.pool())
            .await
            .unwrap()
    }

    /// Link a and b as `u` (approver of both: both sides `allow`).
    async fn linked(&self) -> Uuid {
        self.enable_both().await;
        let (s, v) = self.link(&self.u, self.a, self.b, "both").await;
        assert_eq!(s, 201, "{v}");
        v["id"].as_str().unwrap().parse().unwrap()
    }
}

fn ok(res: &ToolResult) -> Value {
    assert!(res.ok, "tool failed: {:?}", res.error);
    match &res.content.as_ref().unwrap()[0] {
        ToolContent::Json(j) => j.value.clone(),
        other => panic!("unexpected content {other:?}"),
    }
}

fn err(res: &ToolResult) -> String {
    assert!(!res.ok, "tool unexpectedly succeeded: {:?}", res.content);
    res.error.as_ref().unwrap().message.clone()
}

#[tokio::test]
async fn off_by_default_nothing_is_listed_and_every_refusal_looks_alike() {
    let x = x().await;
    assert!(
        x.linkable(&x.u, x.a)
            .await
            .iter()
            .all(|i| i["cross_org"] == false)
    );
    let (s, off) = x.link(&x.u, x.a, x.b, "both").await;
    let (s2, unknown) = x.link(&x.u, x.a, Uuid::now_v7(), "both").await;
    assert_eq!((s, s2), (404, 404));
    assert_eq!(
        off, unknown,
        "no oracle: a disallowed agent reads as an unknown one"
    );
    // Only one organization on: still nothing.
    x.enable(x.org_a, json!({})).await;
    assert_eq!(x.link(&x.u, x.a, x.b, "both").await.0, 404);
    assert!(x.linkable(&x.u, x.a).await.is_empty());
    assert_eq!(x.one::<i64>("SELECT count(*) FROM agent_links").await, 0);
}

#[tokio::test]
async fn picker_and_create_need_own_right_access_to_both_workspaces() {
    let x = x().await;
    x.enable_both().await;
    // The person who can use both: listed, labelled, linkable.
    let items = x.linkable(&x.u, x.a).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["agent_id"], json!(x.b));
    assert_eq!(items[0]["cross_org"], true);
    assert_eq!(items[0]["organization_name"], "Org Bravo");
    // Seen from the other side.
    assert_eq!(
        x.linkable(&x.u, x.b).await[0]["organization_name"],
        "Org Alpha"
    );
    // An organization owner who uses neither workspace sees nothing and cannot link (404).
    let (s, _) = x
        .call(
            &x.admin,
            Method::GET,
            &format!("/v1/agents/{}/linkable", x.a),
            None,
        )
        .await;
    assert_eq!(
        s, 403,
        "an administrator who is no member of the workspace cannot even ask"
    );
    assert_eq!(x.link(&x.admin, x.a, x.b, "both").await.0, 403);
    // And an administrator who can use the asked agent, but not the other workspace, gets 404.
    sqlx::query(
        "INSERT INTO workspace_access (workspace_id, user_id, role) VALUES ($1,$2,'member')",
    )
    .bind(x.ws_a)
    .bind(x.admin.id)
    .execute(x.h.pool())
    .await
    .unwrap();
    assert!(x.linkable(&x.admin, x.a).await.is_empty());
    assert_eq!(x.link(&x.admin, x.a, x.b, "both").await.0, 404);
    sqlx::query("DELETE FROM workspace_access WHERE workspace_id = $1 AND user_id = $2")
        .bind(x.ws_a)
        .bind(x.admin.id)
        .execute(x.h.pool())
        .await
        .unwrap();
    // A person with ws A only: the other side's agent stays invisible and unlinkable.
    assert!(x.linkable(&x.only_a, x.a).await.is_empty());
    assert_eq!(x.link(&x.only_a, x.a, x.b, "both").await.0, 404);
    // The person who has both links; both approver sides start allow.
    let (s, v) = x.link(&x.u, x.a, x.b, "both").await;
    assert_eq!(s, 201, "{v}");
    assert_eq!(v["cross_org"], true);
    assert_eq!(v["paused"], Value::Null);
    assert_eq!(v["self"]["policy"], "allow");
    assert_eq!(v["peer"]["policy"], "allow");
    assert_eq!(v["peer"]["organization_name"], "Org Bravo");
    assert_eq!(v["peer"]["workspace_name"], "w");
    // A plain member of both starts each side at ask.
    let m = person(
        &x.h,
        "m@x.io",
        &[(x.org_a, "member"), (x.org_b, "member")],
        &[(x.ws_a, "member"), (x.ws_b, "member")],
    )
    .await;
    let a2 = x.h.hosted_agent(x.org_a, x.ws_a, "daneel2").await;
    let b2 = x.h.hosted_agent(x.org_b, x.ws_b, "nightmanager2").await;
    let (s, v) = x.link(&m, a2, b2, "both").await;
    assert_eq!(s, 201, "{v}");
    assert_eq!(
        (v["self"]["policy"].clone(), v["peer"]["policy"].clone()),
        (json!("ask"), json!("ask"))
    );
    // The link is audited in each organization's log, with the other organization's name.
    let rows = x.audit("agent_link.create").await;
    let for_link: Vec<_> = rows
        .iter()
        .filter(|(_, m)| m["cross_organization"] == true)
        .collect();
    assert_eq!(
        for_link.len(),
        4,
        "two links, one row per organization each"
    );
    let a_rows: Vec<_> = for_link
        .iter()
        .filter(|(o, _)| *o == Some(x.org_a))
        .collect();
    assert!(
        a_rows
            .iter()
            .all(|(_, m)| m["other_organization"] == "Org Bravo")
    );
    assert!(
        for_link
            .iter()
            .any(|(o, m)| *o == Some(x.org_b) && m["other_organization"] == "Org Alpha")
    );
}

#[tokio::test]
async fn partners_limit_who_may_link() {
    let x = x().await;
    let c = x.h.org().await;
    x.enable(x.org_a, json!({"partners": [c]})).await;
    x.enable(x.org_b, json!({})).await;
    assert!(x.linkable(&x.u, x.a).await.is_empty());
    assert_eq!(x.link(&x.u, x.a, x.b, "both").await.0, 404);
    // A lists B, B lists nobody in particular: allowed.
    x.enable(x.org_a, json!({"partners": [x.org_b]})).await;
    assert_eq!(x.link(&x.u, x.a, x.b, "both").await.0, 201);
    // B now lists only C: the link pauses (read live) and new tasks are refused.
    x.enable(x.org_b, json!({"partners": [c]})).await;
    let (_, links) = x
        .call(
            &x.u,
            Method::GET,
            &format!("/v1/agents/{}/links", x.a),
            None,
        )
        .await;
    assert_eq!(links["items"][0]["paused"]["reason"], "not_partner");
    let (_, res) = x.message(x.a, x.u.id, "@nightmanager").await;
    assert!(err(&res).contains("not available"), "{res:?}");
}

#[tokio::test]
async fn a_task_opens_reports_and_is_audited_in_both_organizations_without_its_text() {
    let x = x().await;
    let link = x.linked().await;
    // The unlinked-by-name case first: an agent never creates a link by itself.
    let other = x.h.hosted_agent(x.org_b, x.ws_b, "stranger").await;
    let (_, res) = x.message(x.a, x.u.id, &other.to_string()).await;
    assert_eq!(
        err(&res),
        "No such agent. Use list_agents to see who you can message."
    );
    assert_eq!(x.one::<i64>("SELECT count(*) FROM agent_links").await, 1);
    // Linked: by handle, and the task opens in the receiver's own conversation.
    let (origin, res) = x.message(x.a, x.u.id, "@nightmanager").await;
    let v = ok(&res);
    assert_eq!(v["status"], "sent", "{v}");
    let task: Uuid = v["peer_task_id"].as_str().unwrap().parse().unwrap();
    let (tws, tconv): (Uuid, Uuid) = sqlx::query_as(
        "SELECT c.workspace_id, p.task_conversation_id FROM peer_tasks p
           JOIN conversations c ON c.id = p.task_conversation_id WHERE p.id = $1",
    )
    .bind(task)
    .fetch_one(x.h.pool())
    .await
    .unwrap();
    assert_eq!(tws, x.ws_b, "the task runs in the receiver's workspace");
    // Opened rows: one in each log.
    let opened = x.audit("peer_task.cross_org.open").await;
    assert_eq!(opened.len(), 2);
    for (org, m) in &opened {
        let (me, other) = if *org == Some(x.org_a) {
            ("Daneel", "Org Bravo")
        } else {
            ("Agent nightmanager", "Org Alpha")
        };
        assert!(org == &Some(x.org_a) || org == &Some(x.org_b));
        assert_eq!(m["other_organization"], other, "{m}");
        let _ = me;
    }
    // The receiver reports once; the requester's conversation gets the line naming the other side.
    let res = x
        .tool(
            x.b,
            tconv,
            None,
            "complete_task",
            json!({"report": "done: ledger balanced"}),
        )
        .await;
    assert_eq!(ok(&res)["status"], "completed");
    let reports = x.audit("peer_task.cross_org.report").await;
    assert_eq!(reports.len(), 2);
    let line: String = x
        .one(&format!(
            "SELECT payload->>'text' FROM transcript_events WHERE conversation_id = '{origin}' AND type = 'notice' AND payload->>'code' = 'peer_task_report'"
        ))
        .await;
    assert!(line.contains("Org Bravo"), "{line}");
    // No audit row of the link or of its tasks holds any text of the task or its report.
    let all: Vec<String> = sqlx::query_scalar(
        "SELECT metadata::text FROM audit_log WHERE action LIKE 'peer_task.cross_org.%' OR action LIKE 'agent_link.%'",
    )
    .fetch_all(x.h.pool())
    .await
    .unwrap();
    assert!(!all.is_empty());
    assert!(
        all.iter()
            .all(|m| !m.contains("ledger") && !m.contains("secret")),
        "{all:?}"
    );
    let _ = link;
}

#[tokio::test]
async fn a_requester_who_cannot_use_both_workspaces_gets_no_task_and_a_woken_task_is_closed() {
    let x = x().await;
    let link = x.linked().await;
    let (_, res) = x.message(x.a, x.u.id, "@nightmanager").await;
    let task: Uuid = ok(&res)["peer_task_id"].as_str().unwrap().parse().unwrap();
    // The person loses the receiving workspace (the sending one is checked as before).
    sqlx::query("DELETE FROM workspace_access WHERE workspace_id = $1 AND user_id = $2")
        .bind(x.ws_b)
        .bind(x.u.id)
        .execute(x.h.pool())
        .await
        .unwrap();
    // A wake re-checks: the task is closed with a plain line.
    let tconv: Uuid = x
        .one(&format!(
            "SELECT task_conversation_id FROM peer_tasks WHERE id = '{task}'"
        ))
        .await;
    sqlx::query("UPDATE peer_tasks SET status = 'waiting' WHERE id = $1")
        .bind(task)
        .execute(x.h.pool())
        .await
        .unwrap();
    let mut conn = x.h.pool().acquire().await.unwrap();
    let wake = peers::resume_on_wake(&mut conn, tconv).await.unwrap();
    drop(conn);
    assert_eq!(wake, peers::Wake::Cancelled);
    assert_eq!(
        x.one::<String>(&format!(
            "SELECT status FROM peer_tasks WHERE id = '{task}'"
        ))
        .await,
        "cancelled"
    );
    // A new task is refused too, and the link stays.
    let (_, res) = x.message(x.a, x.u.id, "@nightmanager").await;
    assert!(
        err(&res).contains("access to both agents' workspaces"),
        "{res:?}"
    );
    assert_eq!(
        x.one::<i64>(&format!(
            "SELECT count(*) FROM agent_links WHERE id = '{link}'"
        ))
        .await,
        1
    );
    // An organization role is no substitute: the owner of both organizations has no own-right access.
    let (_, res) = x.message(x.a, x.admin.id, "@nightmanager").await;
    assert!(!res.ok);
}

#[tokio::test]
async fn switching_it_off_ends_open_tasks_pauses_the_link_and_audits_both_logs() {
    let x = x().await;
    let link = x.linked().await;
    let (origin, res) = x.message(x.a, x.u.id, "@nightmanager").await;
    let task: Uuid = ok(&res)["peer_task_id"].as_str().unwrap().parse().unwrap();
    // The owner of B switches it off through the organization settings route.
    let (s, v) = x
        .call(
            &x.admin,
            Method::PATCH,
            &format!("/v1/orgs/{}", x.org_b),
            Some(json!({"settings": {"agent_links_cross_org": {"enabled": false}}})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["settings"]["agent_links_cross_org"]["enabled"], false);
    assert_eq!(
        x.one::<String>(&format!(
            "SELECT status FROM peer_tasks WHERE id = '{task}'"
        ))
        .await,
        "cancelled"
    );
    let line: String = x
        .one(&format!(
            "SELECT payload->>'text' FROM transcript_events WHERE conversation_id = '{origin}' AND type = 'notice' AND payload->>'code' = 'peer_task_closed'"
        ))
        .await;
    assert!(line.contains("was cancelled"), "{line}");
    assert!(
        !line.to_lowercase().contains("setting"),
        "the line names no setting: {line}"
    );
    // The link stays, paused, and reads so.
    let (_, links) = x
        .call(
            &x.u,
            Method::GET,
            &format!("/v1/agents/{}/links", x.a),
            None,
        )
        .await;
    let l = &links["items"][0];
    assert_eq!(l["id"], json!(link));
    assert_eq!(l["paused"]["reason"], "setting_off");
    assert_eq!(
        l["paused"]["line"],
        "Paused: Org Bravo no longer allows links with other organizations"
    );
    // New tasks stop at once.
    let (_, res) = x.message(x.a, x.u.id, "@nightmanager").await;
    assert!(err(&res).contains("not available"), "{res:?}");
    // Audit: the critical setting row, and pause rows in both logs.
    assert_eq!(x.audit("org.agent_links_cross_org.update").await.len(), 1);
    let pauses = x.audit("agent_link.pause").await;
    assert_eq!(pauses.len(), 2);
    assert!(
        pauses.iter().any(|(o, _)| *o == Some(x.org_a))
            && pauses.iter().any(|(o, _)| *o == Some(x.org_b))
    );
    // Switching it on again resumes the link.
    let (s, _) = x
        .call(
            &x.admin,
            Method::PATCH,
            &format!("/v1/orgs/{}", x.org_b),
            Some(json!({"settings": {"agent_links_cross_org": {"enabled": true}}})),
        )
        .await;
    assert_eq!(s, 200);
    assert_eq!(x.audit("agent_link.resume").await.len(), 2);
    let (_, res) = x.message(x.a, x.u.id, "@nightmanager").await;
    assert_eq!(ok(&res)["status"], "sent");
}

#[tokio::test]
async fn the_setting_is_for_owners_and_admins_of_that_organization_only() {
    let x = x().await;
    let uri = format!("/v1/orgs/{}", x.org_a);
    let body =
        json!({"settings": {"agent_links_cross_org": {"enabled": true, "partners": [x.org_b]}}});
    // A plain member of the organization, and a person of the other one.
    assert_eq!(
        x.call(&x.u, Method::PATCH, &uri, Some(body.clone()))
            .await
            .0,
        403
    );
    let outsider = person(&x.h, "o@x.io", &[(x.org_b, "owner")], &[]).await;
    assert_eq!(
        x.call(&outsider, Method::PATCH, &uri, Some(body.clone()))
            .await
            .0,
        404
    );
    // An admin may.
    let adm = person(&x.h, "adm@x.io", &[(x.org_a, "admin")], &[]).await;
    let (s, v) = x.call(&adm, Method::PATCH, &uri, Some(body)).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        v["settings"]["agent_links_cross_org"]["partners"],
        json!([x.org_b])
    );
    assert_eq!(
        v["settings"]["agent_links_cross_org"]["governance_gate"],
        true
    );
    // Itself is no partner.
    let (s, _) = x
        .call(
            &adm,
            Method::PATCH,
            &uri,
            Some(json!({"settings": {"agent_links_cross_org": {"partners": [x.org_a]}}})),
        )
        .await;
    assert_eq!(s, 400);
    let rows = x.audit("org.agent_links_cross_org.update").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1["after"]["enabled"], true);
}

#[tokio::test]
async fn the_governance_gate_refuses_a_looser_sender_and_a_missing_reach_fails_closed() {
    let x = x().await;
    x.enable_both().await;
    // A permits both providers with both scopes (the default document); B permits one provider,
    // organization-scoped keys only.
    let (_, gov) = x
        .call(
            &x.admin,
            Method::GET,
            &format!("/v1/orgs/{}/governance", x.org_b),
            None,
        )
        .await;
    let (s, v) = x
        .call(
            &x.admin,
            Method::PUT,
            &format!("/v1/orgs/{}/governance", x.org_b),
            Some(json!({"revision": gov["revision"], "document":
                {"llm": {"endpoints": {"anthropic": {"allowed": true, "key_scopes": ["organization"]}}}}})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    // Both directions: A (looser) would hand B tasks: refused with the rule, no organization named.
    let (s, e) = x.link(&x.u, x.a, x.b, "both").await;
    assert_eq!(s, 422, "{e}");
    assert_eq!(e["error"]["code"], "governance_gate");
    assert!(
        !e["error"]["message"].as_str().unwrap().contains("Org "),
        "{e}"
    );
    assert_eq!(x.one::<i64>("SELECT count(*) FROM agent_links").await, 0);
    // Only B handing A tasks (B is the stricter sender): fine.
    let (s, v) = x.link(&x.u, x.a, x.b, "from_peer").await;
    assert_eq!(s, 201, "{v}");
    // Widening it to both would break the gate.
    let (s, e) = x
        .call(
            &x.u,
            Method::PUT,
            &format!("/v1/agent-links/{}/direction", v["id"].as_str().unwrap()),
            Some(json!({"agent_id": x.a, "direction": "both", "revision": v["revision"]})),
        )
        .await;
    assert_eq!(s, 422, "{e}");
    // B switches its gate off: the wider direction passes.
    x.enable(x.org_b, json!({"governance_gate": false})).await;
    let (s, _) = x
        .call(
            &x.u,
            Method::PUT,
            &format!("/v1/agent-links/{}/direction", v["id"].as_str().unwrap()),
            Some(json!({"agent_id": x.a, "direction": "both", "revision": v["revision"]})),
        )
        .await;
    assert_eq!(s, 200);
    // Gate on again: the link allows both ways and A is looser than B, so the link is paused, and
    // a paused link carries no task in either direction (security review: the task checks use the
    // views' and the settle's one decision, so no task opens that the next settle would end).
    x.enable(x.org_b, json!({"governance_gate": true})).await;
    let (_, res) = x.message(x.a, x.u.id, "@nightmanager").await;
    assert!(err(&res).contains("model governance"), "{res:?}");
    let (_, res) = x.message(x.b, x.u.id, "@daneel").await;
    assert!(err(&res).contains("model governance"), "{res:?}");
    aurora_api::domains::agent_links::settle::settle(x.h.pool(), None)
        .await
        .unwrap();
    let link_id = v["id"].as_str().unwrap().to_owned();
    assert_eq!(
        x.one::<Option<String>>(&format!(
            "SELECT paused_reason FROM agent_links WHERE id = '{link_id}'"
        ))
        .await
        .as_deref(),
        Some("governance_gate")
    );
    // Narrowed back to B handing A tasks only (narrowing needs one side): B's task goes through,
    // and the link resumes at once (no wait for the sweep).
    let (_, l) = x
        .call(
            &x.u,
            Method::GET,
            &format!("/v1/agents/{}/links", x.a),
            None,
        )
        .await;
    let (s, e) = x
        .call(
            &x.u,
            Method::PUT,
            &format!("/v1/agent-links/{}/direction", v["id"].as_str().unwrap()),
            Some(json!({"agent_id": x.a, "direction": "from_peer",
                "revision": l["items"][0]["revision"]})),
        )
        .await;
    assert_eq!(s, 200, "{e}");
    assert_eq!(e["paused"], Value::Null);
    assert_eq!(
        x.one::<Option<String>>(&format!(
            "SELECT paused_reason FROM agent_links WHERE id = '{link_id}'"
        ))
        .await,
        None
    );
    let (_, res) = x.message(x.b, x.u.id, "@daneel").await;
    assert_eq!(ok(&res)["status"], "sent", "{res:?}");
    // An organization whose reach was never computed is not as strict as anyone: fails closed.
    sqlx::query("UPDATE organizations SET llm_reach = NULL WHERE id = $1")
        .bind(x.org_a)
        .execute(x.h.pool())
        .await
        .unwrap();
    let (_, res) = x.message(x.b, x.u.id, "@daneel").await;
    assert!(err(&res).contains("model governance"), "{res:?}");
}

#[tokio::test]
async fn an_organizations_admins_list_its_cross_org_links_and_nobody_else_does() {
    let x = x().await;
    let link = x.linked().await;
    let (_, res) = x.message(x.a, x.u.id, "@nightmanager").await;
    let _ = ok(&res);
    let (s, v) = x
        .call(
            &x.admin,
            Method::GET,
            &format!("/v1/orgs/{}/agent-links", x.org_a),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let l = &v["items"][0];
    assert_eq!(l["id"], json!(link));
    assert_eq!(l["agent"]["handle"], "daneel");
    assert_eq!(l["other_organization_name"], "Org Bravo");
    assert_eq!(l["other_agent"]["handle"], "nightmanager");
    assert_eq!(l["direction"], "both");
    assert_eq!(l["state"], "active");
    assert_eq!(l["created_by"]["kind"], "person");
    assert!(!v.to_string().contains("ledger"), "no task text");
    // The other organization reads it from its side.
    let (_, v) = x
        .call(
            &x.admin,
            Method::GET,
            &format!("/v1/orgs/{}/agent-links", x.org_b),
            None,
        )
        .await;
    assert_eq!(v["items"][0]["agent"]["handle"], "nightmanager");
    // A plain member (even one who linked it) and a stranger: 403 and 404.
    assert_eq!(
        x.call(
            &x.u,
            Method::GET,
            &format!("/v1/orgs/{}/agent-links", x.org_a),
            None
        )
        .await
        .0,
        403
    );
    let stranger = person(&x.h, "s@x.io", &[], &[]).await;
    assert_eq!(
        x.call(
            &stranger,
            Method::GET,
            &format!("/v1/orgs/{}/agent-links", x.org_a),
            None
        )
        .await
        .0,
        404
    );
    // The same-organization links never appear in it.
    let a2 = x.h.hosted_agent(x.org_a, x.ws_a, "daneel2").await;
    assert_eq!(x.link(&x.u, x.a, a2, "both").await.0, 201);
    let (_, v) = x
        .call(
            &x.admin,
            Method::GET,
            &format!("/v1/orgs/{}/agent-links", x.org_a),
            None,
        )
        .await;
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn deleting_the_link_audits_both_logs_and_an_unlinked_agent_stays_unreachable() {
    let x = x().await;
    let link = x.linked().await;
    let (s, _, _) =
        x.h.send(
            Method::DELETE,
            &format!("/v1/agent-links/{link}"),
            &[("cookie", &cookie(&x.u.tok)), ("origin", ORIGIN)],
            None,
        )
        .await;
    assert_eq!(s.as_u16(), 204);
    let rows = x.audit("agent_link.delete").await;
    assert_eq!(rows.len(), 2);
    let (_, res) = x.message(x.a, x.u.id, "@nightmanager").await;
    assert_eq!(
        err(&res),
        "No such agent. Use list_agents to see who you can message."
    );
    // Same-organization behaviour is untouched: an agent of the same organization still resolves.
    let a2 = x.h.hosted_agent(x.org_a, x.ws_a, "daneel2").await;
    let (_, res) = x.message(x.a, x.u.id, "@daneel2").await;
    assert_eq!(ok(&res)["status"], "sent");
    let _ = a2;
}

// ---------------------------------------------------------------- security review (SEC-190)

impl X {
    async fn task_conv(&self, task: Uuid) -> Uuid {
        self.one(&format!(
            "SELECT task_conversation_id FROM peer_tasks WHERE id = '{task}'"
        ))
        .await
    }

    async fn status(&self, task: Uuid) -> String {
        self.one(&format!(
            "SELECT status FROM peer_tasks WHERE id = '{task}'"
        ))
        .await
    }

    /// Notices with `code` in `conv` (their payloads).
    async fn notices(&self, conv: Uuid, code: &str) -> Vec<Value> {
        sqlx::query_scalar(
            "SELECT payload FROM transcript_events
              WHERE conversation_id = $1 AND type = 'notice' AND payload->>'code' = $2
              ORDER BY seq",
        )
        .bind(conv)
        .bind(code)
        .fetch_all(self.h.pool())
        .await
        .unwrap()
    }

    /// A pending gateway approval raised by `agent` (of `org`, `ws`) in `conv`, written to the
    /// transcripts as the bus listener does. Returns its id.
    async fn raise_approval(&self, org: Uuid, ws: Uuid, agent: Uuid, conv: Uuid) -> Uuid {
        let p = self.h.pool();
        let gw = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO gateway_instances (id, hostname, version, started_at, last_seen_at)
             VALUES ($1,'h','0',now(),now())",
        )
        .bind(gw)
        .execute(p)
        .await
        .unwrap();
        let turn: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM turns WHERE conversation_id = $1 AND role = 'turn'
               AND status IN ('queued','dispatched','running') LIMIT 1",
        )
        .bind(conv)
        .fetch_optional(p)
        .await
        .unwrap();
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO approvals (id, org_id, workspace_id, agent_id, conversation_id, turn_id,
                gateway_instance_id, method, host, path, summary, status, deadline)
             VALUES ($1,$2,$3,$4,$5,$6,$7,'POST','api.example.com','/x',
                '{\"title\":\"Push to GitLab\",\"source\":\"generic\"}','pending',
                now() + interval '5 minutes')",
        )
        .bind(id)
        .bind(org)
        .bind(ws)
        .bind(agent)
        .bind(conv)
        .bind(turn)
        .bind(gw)
        .execute(p)
        .await
        .unwrap();
        aurora_api::domains::approvals::transcript::write_current(&self.h.state, id)
            .await
            .unwrap();
        id
    }

    async fn lose_ws_b(&self) {
        sqlx::query("DELETE FROM workspace_access WHERE workspace_id = $1 AND user_id = $2")
            .bind(self.ws_b)
            .bind(self.u.id)
            .execute(self.h.pool())
            .await
            .unwrap();
    }
}

/// (Review, high) The report is what crosses, so `complete_task` meets the whole check at the
/// moment it would cross: a requester who lost one side, or organizations that stopped allowing
/// it before any settle ran, get the close line and never the report.
#[tokio::test]
async fn the_report_is_checked_when_it_would_cross() {
    let x = x().await;
    x.linked().await;
    // The requester loses the receiving workspace; nothing wakes the task before the report.
    let (origin, res) = x.message(x.a, x.u.id, "@nightmanager").await;
    let task: Uuid = ok(&res)["peer_task_id"].as_str().unwrap().parse().unwrap();
    let tconv = x.task_conv(task).await;
    x.lose_ws_b().await;
    let res = x
        .tool(
            x.b,
            tconv,
            None,
            "complete_task",
            json!({"report": "done: ledger balanced"}),
        )
        .await;
    assert!(err(&res).contains("not sent"), "{res:?}");
    assert_eq!(x.status(task).await, "cancelled");
    assert!(x.notices(origin, "peer_task_report").await.is_empty());
    assert_eq!(x.notices(origin, "peer_task_closed").await.len(), 1);
    let everything: Vec<String> = sqlx::query_scalar(
        "SELECT payload::text FROM transcript_events WHERE conversation_id = $1
         UNION ALL SELECT text FROM turns WHERE conversation_id = $1",
    )
    .bind(origin)
    .fetch_all(x.h.pool())
    .await
    .unwrap();
    assert!(
        everything.iter().all(|t| !t.contains("balanced")),
        "the report stayed on the receiver's side: {everything:?}"
    );
    assert!(
        x.one::<Option<String>>(&format!(
            "SELECT report FROM peer_tasks WHERE id = '{task}'"
        ))
        .await
        .is_none()
    );
    // The organizations stop allowing it and no settle has run yet: the report is refused too.
    sqlx::query(
        "INSERT INTO workspace_access (workspace_id, user_id, role) VALUES ($1,$2,'approver')",
    )
    .bind(x.ws_b)
    .bind(x.u.id)
    .execute(x.h.pool())
    .await
    .unwrap();
    let (origin, res) = x.message(x.a, x.u.id, "@nightmanager").await;
    let task: Uuid = ok(&res)["peer_task_id"].as_str().unwrap().parse().unwrap();
    x.enable(x.org_b, json!({"enabled": false})).await;
    let res = x
        .tool(
            x.b,
            x.task_conv(task).await,
            None,
            "complete_task",
            json!({"report": "done: ledger balanced"}),
        )
        .await;
    assert!(err(&res).contains("not sent"), "{res:?}");
    assert!(x.notices(origin, "peer_task_report").await.is_empty());
    // Same organization: the report goes as before.
    x.enable(x.org_b, json!({})).await;
    let a2 = x.h.hosted_agent(x.org_a, x.ws_a, "daneel2").await;
    let (origin, res) = x.message(x.a, x.u.id, "@daneel2").await;
    let task: Uuid = ok(&res)["peer_task_id"].as_str().unwrap().parse().unwrap();
    let res = x
        .tool(
            a2,
            x.task_conv(task).await,
            None,
            "complete_task",
            json!({"report": "done"}),
        )
        .await;
    assert_eq!(ok(&res)["status"], "completed");
    assert_eq!(x.notices(origin, "peer_task_report").await.len(), 1);
}

/// (Review, medium) An approval's card climbs the chain (FIX-288) only through tasks between two
/// organizations that may carry something across now: not when the requester lost a side, not
/// past a hop whose organizations stopped allowing it, never through such a task once closed.
#[tokio::test]
async fn approval_cards_never_climb_past_a_hop_that_may_not_cross() {
    let x = x().await;
    x.linked().await;
    let (origin, res) = x.message(x.a, x.u.id, "@nightmanager").await;
    let task1: Uuid = ok(&res)["peer_task_id"].as_str().unwrap().parse().unwrap();
    let tconv = x.task_conv(task1).await;
    // The card of an approval of this task names the other organization while it may cross.
    x.raise_approval(x.org_b, x.ws_b, x.b, tconv).await;
    let waiting = x.notices(origin, "peer_waiting_for_approval").await;
    assert_eq!(waiting.len(), 1);
    assert!(
        waiting[0]["text"].as_str().unwrap().contains("Org Bravo"),
        "{waiting:?}"
    );
    assert_eq!(waiting[0]["organization"], "Org Bravo");
    // A chain: the person speaks in B's task conversation and B hands its colleague a task.
    let b2 = x.h.hosted_agent(x.org_b, x.ws_b, "nightmanager2").await;
    sqlx::query("UPDATE turns SET status = 'done', finished_at = now() WHERE conversation_id = $1")
        .bind(tconv)
        .execute(x.h.pool())
        .await
        .unwrap();
    let turn = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO turns (id, conversation_id, agent_id, role, status, door, speaker_kind,
            speaker_user_id, speaker_label, text)
         VALUES ($1,$2,$3,'turn','running','{\"kind\":\"web\"}','person',$4,'Speaker','go on')",
    )
    .bind(turn)
    .bind(tconv)
    .bind(x.b)
    .bind(x.u.id)
    .execute(x.h.pool())
    .await
    .unwrap();
    let res = x
        .tool(
            x.b,
            tconv,
            Some(turn),
            "message_agent",
            json!({"agent": "@nightmanager2", "text": "check the ledger"}),
        )
        .await;
    let task2: Uuid = ok(&res)["peer_task_id"].as_str().unwrap().parse().unwrap();
    let t2conv = x.task_conv(task2).await;
    // Every hop may cross: the card of B2's approval stands at the top, in A's conversation.
    let first = x.raise_approval(x.org_b, x.ws_b, b2, t2conv).await;
    let at_top = |v: &Vec<Value>, id: Uuid| v.iter().any(|n| n["approval_id"] == json!(id));
    assert!(at_top(
        &x.notices(origin, "peer_waiting_for_approval").await,
        first
    ));
    // B stops allowing it (no settle yet): the next card stops below the hop, in B's own task
    // conversation, and A's conversation learns nothing of it.
    x.enable(x.org_b, json!({"enabled": false})).await;
    let second = x.raise_approval(x.org_b, x.ws_b, b2, t2conv).await;
    assert!(!at_top(
        &x.notices(origin, "peer_waiting_for_approval").await,
        second
    ));
    assert!(at_top(
        &x.notices(tconv, "peer_waiting_for_approval").await,
        second
    ));
    // Allowed again, but the hop is closed: the walk itself never passes a closed task between
    // two organizations (same-organization chains walk as before).
    x.enable(x.org_b, json!({})).await;
    let home = |t: Uuid| {
        format!(
            "SELECT peer_task_card_home('{t}', {})",
            aurora_core::limits::PEER_CHAIN_DEPTH_MAX
        )
    };
    assert_eq!(x.one::<Uuid>(&home(task2)).await, origin);
    sqlx::query("UPDATE peer_tasks SET status = 'cancelled' WHERE id = $1")
        .bind(task1)
        .execute(x.h.pool())
        .await
        .unwrap();
    assert_eq!(x.one::<Uuid>(&home(task2)).await, tconv);
    // The requester lost the receiving side: a card of the first hop is not posted at all.
    let (origin3, res) = x.message(x.a, x.u.id, "@nightmanager").await;
    let task3: Uuid = ok(&res)["peer_task_id"].as_str().unwrap().parse().unwrap();
    x.lose_ws_b().await;
    x.raise_approval(x.org_b, x.ws_b, x.b, x.task_conv(task3).await)
        .await;
    assert!(
        x.notices(origin3, "peer_waiting_for_approval")
            .await
            .is_empty()
    );
}

/// (Review, medium) An API key is confined to its organization: the picker lists no other
/// organization's agent through it, and it cannot link one, whatever its owner may use.
#[tokio::test]
async fn an_api_key_never_reaches_another_organization() {
    let x = x().await;
    x.enable_both().await;
    let (_, key) = x.h.api_key(x.u.id, x.org_a, None, false).await;
    let auth = bearer(&key);
    let (s, _, v) =
        x.h.send(
            Method::GET,
            &format!("/v1/agents/{}/linkable", x.a),
            &[("authorization", &auth)],
            None,
        )
        .await;
    assert_eq!(s.as_u16(), 200, "{v}");
    assert!(
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["cross_org"] == false),
        "{v}"
    );
    let (s, _, v) =
        x.h.send(
            Method::POST,
            &format!("/v1/agents/{}/links", x.a),
            &[("authorization", &auth)],
            Some(json!({"peer_agent_id": x.b, "direction": "both"})),
        )
        .await;
    assert_eq!(s.as_u16(), 404, "{v}");
    // The same person in a session sees and links it.
    assert_eq!(x.linkable(&x.u, x.a).await.len(), 1);
}

/// (Review) The stored reach is at most a minute old: the refresh recomputes it from the stored
/// document under the instance ceiling in force and settles the links of an organization whose
/// reach moved, so a stale (looser) reach stops passing the gate.
#[tokio::test]
async fn a_stale_reach_is_refreshed_and_the_link_settled() {
    let x = x().await;
    x.linked().await;
    let gov = format!("/v1/orgs/{}/governance", x.org_b);
    let (_, g) = x.call(&x.admin, Method::GET, &gov, None).await;
    let (s, v) = x
        .call(
            &x.admin,
            Method::PUT,
            &gov,
            Some(json!({"revision": g["revision"], "document":
                {"llm": {"endpoints": {"anthropic": {"allowed": true, "key_scopes": ["organization"]}}}}})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    // The governance change settled the link at once.
    assert_eq!(
        x.one::<Option<String>>("SELECT paused_reason FROM agent_links")
            .await
            .as_deref(),
        Some("governance_gate")
    );
    // A stale reach, as after an instance change the re-evaluation has not reached yet.
    sqlx::query(
        "UPDATE organizations SET llm_reach = (SELECT llm_reach FROM organizations WHERE id = $2)
          WHERE id = $1",
    )
    .bind(x.org_b)
    .bind(x.org_a)
    .execute(x.h.pool())
    .await
    .unwrap();
    sqlx::query("UPDATE agent_links SET paused_reason = NULL")
        .execute(x.h.pool())
        .await
        .unwrap();
    let (_, res) = x.message(x.a, x.u.id, "@nightmanager").await;
    let task: Uuid = ok(&res)["peer_task_id"].as_str().unwrap().parse().unwrap();
    let changed = aurora_api::domains::governance::service::refresh_cross_org_reaches(&x.h.state)
        .await
        .unwrap();
    assert_eq!(changed, vec![x.org_b]);
    assert_eq!(x.status(task).await, "cancelled");
    assert_eq!(
        x.one::<Option<String>>("SELECT paused_reason FROM agent_links")
            .await
            .as_deref(),
        Some("governance_gate")
    );
    // Idempotent, and never over a document changed meanwhile.
    assert!(
        aurora_api::domains::governance::service::refresh_cross_org_reaches(&x.h.state)
            .await
            .unwrap()
            .is_empty()
    );
    let rev: i64 = x
        .one(&format!(
            "SELECT governance_revision FROM organizations WHERE id = '{}'",
            x.org_b
        ))
        .await;
    assert!(
        !aurora_db::repo::cross_org::store_reach_at(
            x.h.pool(),
            x.org_b,
            rev - 1,
            &Default::default()
        )
        .await
        .unwrap()
    );
}

// ---- (P6-XORG-3, D-552) choosing partners by name ----

impl X {
    async fn named_org(&self, name: &str) -> Uuid {
        let id = self.h.org().await;
        sqlx::query("UPDATE organizations SET name = $2 WHERE id = $1")
            .bind(id)
            .bind(name)
            .execute(self.h.pool())
            .await
            .unwrap();
        id
    }

    async fn partners(&self, who: &Person, org: Uuid, query: &str) -> (u16, Value) {
        self.call(
            who,
            Method::GET,
            &format!("/v1/orgs/{org}/partner-organizations{query}"),
            None,
        )
        .await
    }
}

fn names(list: &Value) -> Vec<String> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn an_admin_finds_every_other_organization_by_name_and_learns_only_ids_and_names() {
    let x = x().await;
    // Neither switched anything on, and the reader belongs to neither of these two.
    let zulu = x.named_org("zulu 100% Lab").await;
    let charlie = x.named_org("Charlie_Works").await;
    let boss = person(&x.h, "boss@x.io", &[(x.org_a, "admin")], &[]).await;
    let (s, v) = x.partners(&boss, x.org_a, "").await;
    assert_eq!(s, 200, "{v}");
    // Name order, without the organization itself.
    assert_eq!(
        names(&v["items"]),
        ["Charlie_Works", "Org Bravo", "zulu 100% Lab"]
    );
    assert_eq!(v["partners"], json!([]));
    assert_eq!(v["next_cursor"], Value::Null);
    let mut top: Vec<&String> = v.as_object().unwrap().keys().collect();
    top.sort();
    assert_eq!(top, ["items", "next_cursor", "partners"]);
    for i in v["items"].as_array().unwrap() {
        let mut keys: Vec<&String> = i.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(keys, ["id", "name"], "id and name, nothing else");
    }
    // Part of a name, whatever the case; `%` and `_` are only themselves.
    for (q, want) in [
        ("brAVO", vec!["Org Bravo"]),
        ("%20%20lab%20", vec!["zulu 100% Lab"]),
        ("%25", vec!["zulu 100% Lab"]),
        ("_", vec!["Charlie_Works"]),
        ("Alpha", vec![]),
        ("nothing", vec![]),
    ] {
        let (s, v) = x.partners(&boss, x.org_a, &format!("?q={q}")).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(names(&v["items"]), want, "q={q}");
    }
    // The slug is no search key.
    let slug: String = x
        .one(&format!(
            "SELECT slug FROM organizations WHERE id = '{charlie}'"
        ))
        .await;
    let (_, v) = x.partners(&boss, x.org_a, &format!("?q={slug}")).await;
    assert_eq!(v["items"], json!([]));
    // The listed partners are named whatever is searched.
    x.enable(x.org_a, json!({"partners": [zulu, x.org_b]}))
        .await;
    let (_, v) = x.partners(&boss, x.org_a, "?q=charlie").await;
    assert_eq!(names(&v["items"]), ["Charlie_Works"]);
    assert_eq!(names(&v["partners"]), ["Org Bravo", "zulu 100% Lab"]);
    // A deleted organization is gone from both: its stored id has no name any more.
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(zulu)
        .execute(x.h.pool())
        .await
        .unwrap();
    let (_, v) = x.partners(&boss, x.org_a, "").await;
    assert_eq!(names(&v["items"]), ["Charlie_Works", "Org Bravo"]);
    assert_eq!(v["partners"], json!([{"id": x.org_b, "name": "Org Bravo"}]));
}

#[tokio::test]
async fn the_partner_search_pages_by_name_and_refuses_bad_input() {
    let x = x().await;
    // Two of one name, and names that differ only in case.
    for name in ["delta", "Delta", "Echo", "Echo"] {
        x.named_org(name).await;
    }
    let (mut seen, mut cursor) = (Vec::new(), None::<String>);
    loop {
        let q = cursor.map(|c| format!("&cursor={c}")).unwrap_or_default();
        let (s, v) = x.partners(&x.admin, x.org_a, &format!("?limit=2{q}")).await;
        assert_eq!(s, 200, "{v}");
        let items = v["items"].as_array().unwrap();
        assert!(items.len() <= 2);
        seen.extend(items.iter().map(|i| i["id"].as_str().unwrap().to_owned()));
        let Some(next) = v["next_cursor"].as_str() else {
            break;
        };
        // The cursor says no more of an organization than the page did.
        let raw = base64::Engine::decode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, next)
            .unwrap();
        let raw: Value = serde_json::from_slice(&raw).unwrap();
        let last = items.last().unwrap();
        assert_eq!(raw, json!({"n": last["name"], "id": last["id"]}));
        cursor = Some(next.to_owned());
    }
    assert_eq!(seen.len(), 5);
    let mut unique = seen.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 5, "every organization once");
    let long = "x".repeat(81);
    for bad in [
        "?limit=0".to_owned(),
        "?limit=201".to_owned(),
        "?cursor=nonsense".to_owned(),
        "?q=a%00b".to_owned(),
        format!("?q={long}"),
    ] {
        let (s, v) = x.partners(&x.admin, x.org_a, &bad).await;
        assert_eq!(s, 400, "{bad}: {v}");
    }
}

#[tokio::test]
async fn only_the_organizations_owners_and_admins_may_search_organization_names() {
    let x = x().await;
    let uri = format!("/v1/orgs/{}/partner-organizations", x.org_a);
    let get = async |auth: Option<&str>| {
        let headers: Vec<(&str, &str)> = auth.map(|a| ("authorization", a)).into_iter().collect();
        x.h.send(Method::GET, &uri, &headers, None).await.0.as_u16()
    };
    // The owner and an admin may; a member is 403 whatever they use.
    assert_eq!(x.partners(&x.admin, x.org_a, "").await.0, 200);
    let boss = person(&x.h, "boss@x.io", &[(x.org_a, "admin")], &[]).await;
    assert_eq!(x.partners(&boss, x.org_a, "").await.0, 200);
    for who in [&x.u, &x.only_a] {
        let (s, v) = x.partners(who, x.org_a, "").await;
        assert_eq!(s, 403, "{v}");
        assert!(!v.to_string().contains("Org Bravo"), "{v}");
    }
    // An owner of another organization, a suspended admin, an instance administrator who is no
    // member, and nobody at all.
    let other = person(&x.h, "other@x.io", &[(x.org_b, "owner")], &[]).await;
    assert_eq!(x.partners(&other, x.org_a, "").await.0, 404);
    let gone = person(&x.h, "gone@x.io", &[], &[]).await;
    x.h.member(x.org_a, gone.id, "admin", "suspended").await;
    assert_eq!(x.partners(&gone, x.org_a, "").await.0, 404);
    let root = x.h.user("root@x.io", true).await;
    let (_, tok) = x.h.good_session(root).await;
    assert_eq!(
        x.call(&Person { id: root, tok }, Method::GET, &uri, None)
            .await
            .0,
        404
    );
    assert_eq!(get(None).await, 401);
    // Keys: the organization's own, of an admin, as for its other settings; never a workspace
    // key, a member's key or another organization's.
    let (_, key) = x.h.api_key(boss.id, x.org_a, None, false).await;
    assert_eq!(get(Some(&bearer(&key))).await, 200);
    let (_, key) = x.h.api_key(boss.id, x.org_a, Some(x.ws_a), false).await;
    assert_eq!(get(Some(&bearer(&key))).await, 403);
    let (_, key) = x.h.api_key(x.u.id, x.org_a, None, false).await;
    assert_eq!(get(Some(&bearer(&key))).await, 403);
    let (_, key) = x.h.api_key(x.admin.id, x.org_b, None, false).await;
    assert_eq!(get(Some(&bearer(&key))).await, 404);
    // Knowing the names changes nothing else: nothing is allowed yet, so nothing is linkable.
    assert!(
        x.linkable(&x.u, x.a)
            .await
            .iter()
            .all(|i| i["cross_org"] == false)
    );
    assert_eq!(x.link(&x.u, x.a, x.b, "both").await.0, 404);
    assert_eq!(
        x.call(&boss, Method::GET, &format!("/v1/orgs/{}", x.org_b), None)
            .await
            .0,
        404
    );
}
