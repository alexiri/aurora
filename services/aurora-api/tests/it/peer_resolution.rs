#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! FIX-340 (D-561, C-1258): which agent a handle names. A frozen agent never hides a live one with
//! the same handle, a linked agent of another organization beside a live local one is ambiguous,
//! and `list_agents` shows what there is. Agents, links and freezes are made through the API.

use crate::common::*;
use aurora_api::domains::tools::{ToolCallContext, ToolContext, registry};
use aurora_config::LlmEndpoint;
use aurora_protocol::tools::{ToolContent, ToolResult};
use http::Method;
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

const AMBIGUOUS: &str =
    "That handle names more than one agent; use the agent id from list_agents instead.";
const NO_SUCH: &str = "No such agent. Use list_agents to see who you can message.";
const PAUSED: &str = "NightManager (@nightmanager) is paused by an administrator.";

struct W {
    h: Harness,
    org_a: Uuid,
    org_b: Uuid,
    ws_a: Uuid,
    ws_b: Uuid,
    /// Owner (own right) of every workspace of the test.
    user: Uuid,
    user_tok: String,
    /// Owner of every organization of the test.
    admin_tok: String,
    admin: Uuid,
    /// Daneel, in `ws_a` of org A.
    daneel: Uuid,
}

async fn world() -> W {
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
    let user = h.user("u@x.io", false).await;
    let admin = h.user("admin@x.io", false).await;
    let (_, user_tok) = h.good_session(user).await;
    let (_, admin_tok) = h.good_session(admin).await;
    let mut w = W {
        h,
        org_a: Uuid::nil(),
        org_b: Uuid::nil(),
        ws_a: Uuid::nil(),
        ws_b: Uuid::nil(),
        user,
        user_tok,
        admin,
        admin_tok,
        daneel: Uuid::nil(),
    };
    w.org_a = w.organization("Org Alpha").await;
    w.org_b = w.organization("Org Bravo").await;
    w.ws_a = w.workspace(w.org_a).await;
    w.ws_b = w.workspace(w.org_b).await;
    w.daneel = w.agent(w.ws_a, "Daneel", "daneel").await;
    w
}

impl W {
    /// An organization that allows links with other organizations (set through the settings
    /// route), with the user as a member and the admin as its owner.
    async fn organization(&self, name: &str) -> Uuid {
        let org = self.h.org().await;
        sqlx::query("UPDATE organizations SET name = $2 WHERE id = $1")
            .bind(org)
            .bind(name)
            .execute(self.h.pool())
            .await
            .unwrap();
        self.h.member(org, self.user, "member", "active").await;
        self.h.member(org, self.admin, "owner", "active").await;
        self.cross_org(org, true).await;
        org
    }

    async fn workspace(&self, org: Uuid) -> Uuid {
        self.h.workspace_owned_by(org, self.user).await
    }

    async fn req(&self, tok: &str, m: Method, uri: &str, body: Option<Value>) -> (u16, Value) {
        let out = self.h.call_tok(tok, m, uri, body).await;
        self.h.state.notices.idle().await;
        out
    }

    async fn cross_org(&self, org: Uuid, enabled: bool) {
        let (s, v) = self
            .req(
                &self.admin_tok,
                Method::PATCH,
                &format!("/v1/orgs/{org}"),
                Some(json!({"settings": {"agent_links_cross_org": {"enabled": enabled}}})),
            )
            .await;
        assert_eq!(s, 200, "{v}");
    }

    async fn agent(&self, ws: Uuid, name: &str, handle: &str) -> Uuid {
        let (s, v) = self
            .req(
                &self.user_tok,
                Method::POST,
                &format!("/v1/workspaces/{ws}/agents"),
                Some(json!({"name": name, "handle": handle, "kind": "hosted"})),
            )
            .await;
        assert_eq!(s, 201, "{v}");
        v["agent"]["id"].as_str().unwrap().parse().unwrap()
    }

    async fn nightmanager(&self, ws: Uuid) -> Uuid {
        self.agent(ws, "NightManager", "nightmanager").await
    }

    /// Daneel linked to `peer` (the user may approve on both sides: both start `allow`).
    async fn link(&self, peer: Uuid, direction: &str) -> Value {
        let (s, v) = self
            .req(
                &self.user_tok,
                Method::POST,
                &format!("/v1/agents/{}/links", self.daneel),
                Some(json!({"peer_agent_id": peer, "direction": direction})),
            )
            .await;
        assert_eq!(s, 201, "{v}");
        v
    }

    async fn freeze(&self, uri: &str) {
        let (s, v) = self
            .req(
                &self.admin_tok,
                Method::POST,
                &format!("{uri}/freeze"),
                Some(json!({"reason": "moved"})),
            )
            .await;
        assert_eq!(s, 200, "{v}");
    }

    async fn freeze_agent(&self, agent: Uuid) {
        self.freeze(&format!("/v1/agents/{agent}")).await;
    }

    /// Daneel calls `name` in a fresh conversation where the user speaks.
    async fn tool(&self, name: &str, args: Value) -> ToolResult {
        let conv = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO conversations (id, agent_id, workspace_id, kind, external_ref, last_activity_at)
             VALUES ($1,$2,$3,'api',$1::text, now())",
        )
        .bind(conv)
        .bind(self.daneel)
        .bind(self.ws_a)
        .execute(self.h.pool())
        .await
        .unwrap();
        let turn = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO turns (id, conversation_id, agent_id, role, status, door, speaker_kind,
                speaker_user_id, speaker_label, text)
             VALUES ($1,$2,$3,'turn','running','{\"kind\":\"web\"}','person',$4,'Speaker','hello')",
        )
        .bind(turn)
        .bind(conv)
        .bind(self.daneel)
        .bind(self.user)
        .execute(self.h.pool())
        .await
        .unwrap();
        let daneel = (self.daneel, self.org_a, self.ws_a);
        self.call(daneel, conv, Some(turn), name, args).await
    }

    /// The agent `(id, organization, workspace)` calls `name` in `conv`.
    async fn call(
        &self,
        (agent_id, org_id, workspace_id): (Uuid, Uuid, Uuid),
        conv: Uuid,
        turn: Option<Uuid>,
        name: &str,
        args: Value,
    ) -> ToolResult {
        let ctx = ToolCallContext {
            agent: ToolContext {
                pool: self.h.pool().clone(),
                agent_id,
                workspace_id,
                org_id,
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

    /// The text of the latest turn of `conv` that an agent speaks.
    async fn turn_text(&self, conv: Uuid) -> String {
        sqlx::query_scalar(
            "SELECT text FROM turns WHERE conversation_id = $1 AND speaker_kind = 'agent'
              ORDER BY created_at DESC, id DESC LIMIT 1",
        )
        .bind(conv)
        .fetch_one(self.h.pool())
        .await
        .unwrap()
    }

    async fn message(&self, target: &str) -> ToolResult {
        self.tool(
            "message_agent",
            json!({"agent": target, "text": "please look"}),
        )
        .await
    }

    /// `message` asked for approval to reach `agent` (another workspace of the organization):
    /// the only link of the test is with it.
    async fn asked(&self, res: &ToolResult, agent: Uuid) {
        let v = ok(res);
        assert_eq!(v["status"], "pending_approval", "{v}");
        let peers: Vec<(Uuid, Uuid)> =
            sqlx::query_as("SELECT agent_a_id, agent_b_id FROM agent_links")
                .fetch_all(self.h.pool())
                .await
                .unwrap();
        assert_eq!(peers.len(), 1);
        assert!(
            [peers[0].0, peers[0].1].contains(&agent),
            "the request names the wrong agent"
        );
    }

    /// The task `message` opened went to `agent`.
    async fn sent_to(&self, res: &ToolResult, agent: Uuid) {
        let v = ok(res);
        assert_eq!(v["status"], "sent", "{v}");
        let task: Uuid = v["peer_task_id"].as_str().unwrap().parse().unwrap();
        let to: Uuid = sqlx::query_scalar("SELECT to_agent_id FROM peer_tasks WHERE id = $1")
            .bind(task)
            .fetch_one(self.h.pool())
            .await
            .unwrap();
        assert_eq!(to, agent, "the task went to the wrong agent");
    }

    /// `message` was refused with `line` and nothing was created (`links` links exist).
    async fn refused(&self, res: &ToolResult, line: &str, links: i64) {
        assert_eq!(err(res), line);
        let (tasks, approvals, l): (i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM peer_tasks), (SELECT count(*) FROM action_approvals),
                    (SELECT count(*) FROM agent_links)",
        )
        .fetch_one(self.h.pool())
        .await
        .unwrap();
        assert_eq!((tasks, approvals, l), (0, 0, links));
    }

    /// Change a link through its route (`policy` or `direction`), at its current revision.
    async fn set_link(&self, id: &str, what: &str, mut body: Value) {
        let revision: i64 = sqlx::query_scalar("SELECT revision FROM agent_links WHERE id = $1")
            .bind(Uuid::parse_str(id).unwrap())
            .fetch_one(self.h.pool())
            .await
            .unwrap();
        body["revision"] = json!(revision);
        let (s, v) = self
            .req(
                &self.user_tok,
                Method::PUT,
                &format!("/v1/agent-links/{id}/{what}"),
                Some(body),
            )
            .await;
        assert_eq!(s, 200, "{v}");
    }

    async fn listed(&self) -> Vec<Value> {
        ok(&self.tool("list_agents", json!({})).await)["agents"]
            .as_array()
            .unwrap()
            .clone()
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

fn entry(list: &[Value], id: Uuid) -> Option<&Value> {
    list.iter().find(|a| a["id"] == json!(id))
}

/// The owner's case: the frozen original in Daneel's workspace, the live copy in the other
/// organization.
#[tokio::test]
async fn a_frozen_local_agent_does_not_hide_the_linked_one_of_another_organization() {
    let w = world().await;
    let old = w.nightmanager(w.ws_a).await;
    let new = w.nightmanager(w.ws_b).await;
    w.link(new, "both").await;
    w.freeze_agent(old).await;
    let res = w.message("@nightmanager").await;
    w.sent_to(&res, new).await;
}

#[tokio::test]
async fn a_live_local_agent_and_a_linked_one_are_ambiguous() {
    let w = world().await;
    w.nightmanager(w.ws_a).await;
    let new = w.nightmanager(w.ws_b).await;
    w.link(new, "both").await;
    let res = w.message("@nightmanager").await;
    w.refused(&res, AMBIGUOUS, 1).await;
}

/// The same with the local one in another workspace of the sender's organization.
#[tokio::test]
async fn a_live_agent_elsewhere_in_the_organization_and_a_linked_one_are_ambiguous() {
    let w = world().await;
    let ws = w.workspace(w.org_a).await;
    w.nightmanager(ws).await;
    let new = w.nightmanager(w.ws_b).await;
    w.link(new, "both").await;
    let res = w.message("nightmanager").await;
    w.refused(&res, AMBIGUOUS, 1).await;
}

#[tokio::test]
async fn only_a_frozen_agent_is_still_paused() {
    let w = world().await;
    let old = w.nightmanager(w.ws_a).await;
    // A live one elsewhere, without a link, is not a candidate.
    w.nightmanager(w.ws_b).await;
    w.freeze_agent(old).await;
    let res = w.message("@nightmanager").await;
    w.refused(&res, PAUSED, 0).await;
}

/// Frozen candidates only: today's order picks the own workspace's, else the organization's.
#[tokio::test]
async fn several_frozen_candidates_keep_the_earlier_order() {
    let w = world().await;
    let own = w.nightmanager(w.ws_a).await;
    let new = w.nightmanager(w.ws_b).await;
    w.link(new, "both").await;
    w.freeze_agent(own).await;
    w.freeze_agent(new).await;
    let res = w.message("@nightmanager").await;
    w.refused(&res, PAUSED, 1).await;
    // Two frozen ones in the rest of the organization, none in the own workspace: ambiguous.
    let w = world().await;
    for _ in 0..2 {
        let ws = w.workspace(w.org_a).await;
        let a = w.nightmanager(ws).await;
        w.freeze_agent(a).await;
    }
    let res = w.message("@nightmanager").await;
    w.refused(&res, AMBIGUOUS, 0).await;
}

/// Frozen agents never crowd a live one out of a source.
#[tokio::test]
async fn frozen_agents_never_crowd_out_the_live_one() {
    let w = world().await;
    let own = w.nightmanager(w.ws_a).await;
    w.freeze_agent(own).await;
    for _ in 0..2 {
        let ws = w.workspace(w.org_a).await;
        let a = w.nightmanager(ws).await;
        w.freeze_agent(a).await;
    }
    let ws = w.workspace(w.org_a).await;
    let live = w.nightmanager(ws).await;
    let res = w.message("@nightmanager").await;
    w.asked(&res, live).await;
    // The same among linked agents of other organizations.
    let w = world().await;
    for _ in 0..2 {
        let ws = w.workspace(w.org_b).await;
        let a = w.nightmanager(ws).await;
        w.link(a, "both").await;
        w.freeze_agent(a).await;
    }
    let live = w.nightmanager(w.ws_b).await;
    w.link(live, "both").await;
    let res = w.message("@nightmanager").await;
    w.sent_to(&res, live).await;
}

#[tokio::test]
async fn a_live_local_agent_wins_over_a_frozen_linked_one() {
    let w = world().await;
    let local = w.nightmanager(w.ws_a).await;
    let far = w.nightmanager(w.ws_b).await;
    w.link(far, "both").await;
    w.freeze_agent(far).await;
    let list = w.listed().await;
    assert_eq!(entry(&list, far).unwrap()["frozen"], true, "{list:?}");
    assert_eq!(entry(&list, local).unwrap()["frozen"], false);
    let res = w.message("@nightmanager").await;
    w.sent_to(&res, local).await;
}

#[tokio::test]
async fn an_id_resolves_as_before() {
    let w = world().await;
    w.nightmanager(w.ws_a).await;
    let far = w.nightmanager(w.ws_b).await;
    let ws = w.workspace(w.org_b).await;
    let unlinked = w.nightmanager(ws).await;
    w.link(far, "both").await;
    let res = w.message(&unlinked.to_string()).await;
    w.refused(&res, NO_SUCH, 1).await;
    let res = w.message(&far.to_string()).await;
    w.sent_to(&res, far).await;
}

/// Naming a frozen agent by its id reaches no further than naming it by handle.
#[tokio::test]
async fn a_frozen_agent_addressed_by_id_is_paused() {
    let w = world().await;
    let local = w.nightmanager(w.ws_a).await;
    let far = w.nightmanager(w.ws_b).await;
    w.freeze_agent(local).await;
    let res = w.message(&local.to_string()).await;
    w.refused(&res, PAUSED, 0).await;
    w.link(far, "both").await;
    w.freeze_agent(far).await;
    let res = w.message(&far.to_string()).await;
    w.refused(&res, PAUSED, 1).await;
}

/// Resolution counts every linked agent, also one whose link carries no task right now: beside a
/// live local one the handle stays ambiguous.
#[tokio::test]
async fn a_blocked_or_paused_linked_agent_still_makes_the_handle_ambiguous() {
    let w = world().await;
    let local = w.nightmanager(w.ws_a).await;
    let far = w.nightmanager(w.ws_b).await;
    let link = w.link(far, "both").await;
    let id = link["id"].as_str().unwrap();
    w.set_link(id, "policy", json!({"agent_id": far, "policy": "blocked"}))
        .await;
    assert!(entry(&w.listed().await, far).is_none());
    let res = w.message("@nightmanager").await;
    w.refused(&res, AMBIGUOUS, 1).await;
    w.set_link(id, "policy", json!({"agent_id": far, "policy": "allow"}))
        .await;
    w.cross_org(w.org_b, false).await;
    assert!(entry(&w.listed().await, far).is_none());
    assert!(entry(&w.listed().await, local).is_some());
    let res = w.message("@nightmanager").await;
    w.refused(&res, AMBIGUOUS, 1).await;
}

/// With only frozen local ones, the live linked agent is the one named, and a paused link refuses
/// it for what it is.
#[tokio::test]
async fn a_paused_link_beside_a_frozen_local_agent_gives_the_organizations_refusal() {
    let w = world().await;
    let local = w.nightmanager(w.ws_a).await;
    let far = w.nightmanager(w.ws_b).await;
    w.link(far, "both").await;
    w.freeze_agent(local).await;
    w.cross_org(w.org_b, false).await;
    let res = w.message("@nightmanager").await;
    w.refused(
        &res,
        "Links between agents of different organizations are not available between these two \
         agents right now.",
        1,
    )
    .await;
}

/// The receiver of a one-way task has the requester in no list of its own: the task text gives it
/// the id, which it needs when the handle names two agents. Its reply names it by id too.
#[tokio::test]
async fn a_task_gives_its_receiver_the_requesters_id() {
    let w = world().await;
    let far = w.nightmanager(w.ws_b).await;
    // The receiver's organization has an agent by the requester's handle.
    w.agent(w.ws_b, "Daneel", "daneel").await;
    w.link(far, "to_peer").await;
    let v = ok(&w.message(&far.to_string()).await);
    let task: Uuid = v["peer_task_id"].as_str().unwrap().parse().unwrap();
    let (conv, origin): (Uuid, Uuid) = sqlx::query_as(
        "SELECT task_conversation_id, origin_conversation_id FROM peer_tasks WHERE id = $1",
    )
    .bind(task)
    .fetch_one(w.h.pool())
    .await
    .unwrap();
    let text = w.turn_text(conv).await;
    assert!(
        text.contains(&format!("from agent Daneel (@daneel), id {}.", w.daneel)),
        "{text}"
    );
    let reply = |target: String| {
        w.call(
            (far, w.org_b, w.ws_b),
            conv,
            None,
            "message_agent",
            json!({"agent": target, "text": "which ledger?"}),
        )
    };
    assert_eq!(err(&reply("@daneel".into()).await), AMBIGUOUS);
    let v = ok(&reply(w.daneel.to_string()).await);
    assert_eq!(v["status"], "delivered", "{v}");
    let text = w.turn_text(origin).await;
    assert!(
        text.contains(&format!(
            "Message from agent NightManager (@nightmanager), id {far}, inside peer task {task}."
        )),
        "{text}"
    );
}

/// A freeze of the workspace or of the organization counts like the agent's own flag.
#[tokio::test]
async fn a_frozen_workspace_or_organization_sets_its_agents_aside() {
    let w = world().await;
    let ws = w.workspace(w.org_a).await;
    let old = w.nightmanager(ws).await;
    let new = w.nightmanager(w.ws_b).await;
    w.link(new, "both").await;
    w.freeze(&format!("/v1/workspaces/{ws}")).await;
    let list = w.listed().await;
    assert!(entry(&list, old).is_none(), "another workspace: {list:?}");
    let res = w.message("@nightmanager").await;
    w.sent_to(&res, new).await;
    // Two linked organizations; one of them frozen as a whole.
    let w = world().await;
    let org_c = w.organization("Org Charlie").await;
    let ws_c = w.workspace(org_c).await;
    let b = w.nightmanager(w.ws_b).await;
    let c = w.nightmanager(ws_c).await;
    w.link(b, "both").await;
    w.link(c, "both").await;
    w.freeze(&format!("/v1/orgs/{org_c}")).await;
    let list = w.listed().await;
    assert_eq!(entry(&list, c).unwrap()["frozen"], true, "{list:?}");
    assert_eq!(entry(&list, b).unwrap()["frozen"], false);
    let res = w.message("@nightmanager").await;
    w.sent_to(&res, b).await;
}

#[tokio::test]
async fn list_agents_marks_frozen_ones_and_lists_usable_linked_agents() {
    let w = world().await;
    let old = w.nightmanager(w.ws_a).await;
    let new = w.nightmanager(w.ws_b).await;
    let ws = w.workspace(w.org_b).await;
    let unlinked = w.agent(ws, "Stranger", "stranger").await;
    let link = w.link(new, "both").await;
    w.freeze_agent(old).await;
    let list = w.listed().await;
    assert_eq!(list.len(), 3, "{list:?}");
    assert!(entry(&list, unlinked).is_none());
    assert_eq!(
        entry(&list, old).unwrap(),
        &json!({"id": old, "handle": "nightmanager", "name": "NightManager", "kind": "hosted",
                "is_self": false, "frozen": true})
    );
    assert_eq!(entry(&list, w.daneel).unwrap()["is_self"], true);
    assert_eq!(entry(&list, w.daneel).unwrap()["frozen"], false);
    // The linked one comes after the own workspace's agents, with its organization's name.
    assert_eq!(
        list.last().unwrap(),
        &json!({"id": new, "handle": "nightmanager", "name": "NightManager", "kind": "hosted",
                "is_self": false, "frozen": false, "organization": "Org Bravo"})
    );
    let id = link["id"].as_str().unwrap();
    // Blocked on either side.
    for side in [w.daneel, new] {
        w.set_link(id, "policy", json!({"agent_id": side, "policy": "blocked"}))
            .await;
        assert!(entry(&w.listed().await, new).is_none(), "blocked");
        w.set_link(id, "policy", json!({"agent_id": side, "policy": "allow"}))
            .await;
        assert!(entry(&w.listed().await, new).is_some());
    }
    // One way, against this agent.
    w.set_link(
        id,
        "direction",
        json!({"agent_id": w.daneel, "direction": "from_peer"}),
    )
    .await;
    assert!(entry(&w.listed().await, new).is_none(), "one-way");
    w.set_link(
        id,
        "direction",
        json!({"agent_id": w.daneel, "direction": "both"}),
    )
    .await;
    assert!(entry(&w.listed().await, new).is_some());
    // Either organization no longer allows it.
    for org in [w.org_a, w.org_b] {
        w.cross_org(org, false).await;
        assert!(entry(&w.listed().await, new).is_none(), "not allowed");
        w.cross_org(org, true).await;
        assert!(entry(&w.listed().await, new).is_some());
    }
    // Paused by the receiving side's governance gate.
    let (_, gov) = w
        .req(
            &w.admin_tok,
            Method::GET,
            &format!("/v1/orgs/{}/governance", w.org_b),
            None,
        )
        .await;
    let (s, v) = w
        .req(
            &w.admin_tok,
            Method::PUT,
            &format!("/v1/orgs/{}/governance", w.org_b),
            Some(json!({"revision": gov["revision"], "document":
                {"llm": {"endpoints": {"anthropic": {"allowed": true, "key_scopes": ["organization"]}}}}})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert!(entry(&w.listed().await, new).is_none(), "paused");
}
