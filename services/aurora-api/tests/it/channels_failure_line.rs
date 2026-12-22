//! C-1285, SEC-212 (`13 §5.2`): what a failed turn says in chat. The whole path is the real one:
//! the platform's message arrives through the inbox, the runner takes the turn from the
//! dispatcher (which records the key it runs on) and reports the failure as the supervisor does.

use super::*;
use crate::hosted::{Live, rig};

struct Scene {
    w: W,
    runner_token: String,
    runner_replica: Uuid,
    lv: Live,
    agent: Uuid,
}

/// Where the line may replace a "Working…" comment: no reaction and no native status.
fn placeholder_caps() -> Value {
    let mut caps = all_caps();
    caps["reactions"] = json!(false);
    caps["native_status"] = json!(false);
    caps
}

/// A running agent `rex` on an organization key, its owner's chat account linked, bound to `C1`.
async fn scene(caps: Value) -> Scene {
    let r = rig().await;
    let agent = r.agent("rex", true).await;
    let lv = r.boot_agent(agent).await;
    let turn = r.deliver().await["turn_id"].as_str().unwrap().to_owned();
    r.report(
        &lv,
        json!({"kind": "turn.result", "turn_id": turn, "status": "done"}),
    )
    .await;
    let member: Uuid = sqlx::query_scalar("SELECT direct_user_id FROM conversations WHERE id=$1")
        .bind(lv.conv)
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    let (runner_token, runner_replica) = (r.tok.clone(), r.rep);
    let w = world_for(r.h, json!({}), caps, Some((r.org, r.ws, member))).await;
    w.presence(w.integ, agent, "shared", None).await;
    w.link(w.integ, "U1", member).await;
    w.bind_space(w.integ, "C1", agent, "mentions", false).await;
    Scene {
        w,
        runner_token,
        runner_replica,
        lv,
        agent,
    }
}

impl Scene {
    async fn runner(&self, uri: &str, body: Value) -> Value {
        let auth = bearer(&self.runner_token);
        let replica = self.runner_replica.to_string();
        let (s, _, v) = self
            .w
            .h
            .send(
                Method::POST,
                uri,
                &[
                    ("authorization", auth.as_str()),
                    ("x-aurora-replica", replica.as_str()),
                ],
                Some(body),
            )
            .await;
        assert_eq!(s, 200, "{v}");
        v
    }

    async fn work(&self) -> Vec<Value> {
        let v = self
            .runner(
                "/v1/runner/work",
                json!({"wait_secs": 0, "capacity": {"running": 0, "max": 4}}),
            )
            .await;
        v["items"].as_array().unwrap().clone()
    }

    async fn report(&self, mut body: Value) {
        body["report_id"] = json!(Uuid::now_v7());
        body["sandbox_id"] = json!(self.lv.sb);
        body["boot_id"] = json!(self.lv.boot);
        let v = self
            .runner("/v1/runner/reports", json!({"reports": [body]}))
            .await;
        assert_eq!(v["results"][0]["status"], "applied", "{v}");
    }

    /// The dispatcher hands the waiting turn to the runner.
    async fn dispatched(&self) -> String {
        let items = self.work().await;
        let turn = items
            .iter()
            .find(|i| i["kind"] == "turn.deliver")
            .unwrap_or_else(|| panic!("no turn.deliver in {items:?}"));
        turn["turn_id"].as_str().unwrap().to_owned()
    }

    async fn fail(&self, turn: &str, code: &str, message: &str) {
        self.report(
            json!({"kind": "turn.result", "turn_id": turn, "status": "failed",
                "error_code": code, "error_message": message}),
        )
        .await;
    }

    /// One direct message, failed with `code` and `message`; the line that was posted.
    async fn failed_dm(&self, id: &str, code: &str, message: &str) -> String {
        self.w.post(self.w.integ, id, dm("U1", id, "B1")).await;
        let turn = self.dispatched().await;
        self.fail(&turn, code, message).await;
        self.line().await
    }

    /// The text of the newest post, which must be a system line.
    async fn line(&self) -> String {
        let posts = self.w.ops("message.post").await;
        let content = &posts.last().unwrap()["content"];
        assert_eq!(content["notice"], true, "{content}");
        content["text"].as_str().unwrap().to_owned()
    }

    async fn every_payload(&self) -> String {
        sqlx::query_scalar("SELECT coalesce(string_agg(payload::text, ' '), '') FROM channel_ops")
            .fetch_one(self.w.h.pool())
            .await
            .unwrap()
    }

    async fn workspace_page(&self, page: &str) -> String {
        let (org, ws): (String, String) = sqlx::query_as(
            "SELECT o.slug, w.slug FROM workspaces w JOIN organizations o ON o.id = w.org_id WHERE w.id=$1",
        )
        .bind(self.w.ws)
        .fetch_one(self.w.h.pool())
        .await
        .unwrap();
        format!("/o/{org}/w/{ws}/{page}")
    }
}

const HOSTILE: &str = "Invalid API key sk-ant-api03-SECRETSECRET1234 for Bearer abc.def-SECRET \
    at [the console](http://evil.example/x) @here";

#[tokio::test]
async fn a_direct_message_gets_the_sentence_the_providers_words_and_who_fixes_it() {
    let s = scene(all_caps()).await;
    let agent_page = s.workspace_page("agents/rex").await;
    let keys = s.workspace_page("apps?tab=accounts&kind=ai-key").await;

    // An organization key: ask an administrator; no link to the workspace's keys.
    let t = s.failed_dm("org", "provider_auth", HOSTILE).await;
    assert!(
        t.starts_with("The AI provider rejected the API key this agent uses. The key belongs to your organization: ask an administrator to replace it. Details: Invalid API key"),
        "{t}"
    );
    assert!(t.contains("[Open the conversation]("), "{t}");
    assert!(t.contains(&agent_page), "{t}");
    for absent in [
        "provider_auth",
        "SECRETSECRET1234",
        "abc.def",
        "@here",
        "http://evil",
        "](http://evil",
        "[AI keys]",
        "\n",
    ] {
        assert!(!t.contains(absent), "{absent:?} in {t}");
    }
    assert!(t.contains("sk\\-\\*\\*\\*"), "{t}");
    assert!(t.contains("\\[the console\\]"), "{t}");
    // Nor anywhere else in what was queued.
    let all = s.every_payload().await;
    for absent in ["SECRETSECRET1234", "abc.def"] {
        assert!(!all.contains(absent), "{absent} in {all}");
    }

    // The starter key is the organization's too.
    let key: Uuid = sqlx::query_scalar(
        "SELECT (model_basis->>'key_id')::uuid FROM turns WHERE model_basis IS NOT NULL LIMIT 1",
    )
    .fetch_one(s.w.h.pool())
    .await
    .unwrap();
    sqlx::query("INSERT INTO instance_placement (mode, default_org_id, personal_enabled, starter_grants) VALUES ('shared_org', $1, true, $2)")
        .bind(s.w.org)
        .bind(json!([{"kind": "secret", "id": key}]))
        .execute(s.w.h.pool())
        .await
        .unwrap();
    let t = s.failed_dm("starter", "provider_quota", "").await;
    assert!(
        t.starts_with("The AI key this agent uses has run out of credit or quota. The key belongs to your organization: ask an administrator to replace it. [Open the conversation]("),
        "{t}"
    );

    // A key of the workspace: replace it, with the link.
    sqlx::query("UPDATE secrets SET workspace_id = $2 WHERE id = $1")
        .bind(key)
        .bind(s.w.ws)
        .execute(s.w.h.pool())
        .await
        .unwrap();
    let t = s.failed_dm("ws", "provider_auth", "Invalid API key").await;
    assert!(
        t.starts_with("The AI provider rejected the API key this agent uses. Replace the key, then send your message again. Details: Invalid API key · [AI keys]("),
        "{t}"
    );
    assert!(
        t.contains(&format!("{keys}) · [Open the conversation](")),
        "{t}"
    );

    // A code nobody wrote a sentence for, and one whose message is not the provider's.
    let t = s
        .failed_dm("unknown", "brand_new_code", "internal thing")
        .await;
    assert!(
        t.starts_with("Something went wrong while working on that. [Open the conversation]("),
        "{t}"
    );
    assert!(!t.contains("brand_new_code") && !t.contains("internal thing"));
    let t = s
        .failed_dm("harness", "harness_failed", "the CLI exited")
        .await;
    assert!(
        t.starts_with("Something went wrong while working on that. Details: the CLI exited · "),
        "{t}"
    );
}

#[tokio::test]
async fn a_channel_gets_the_sentence_and_nothing_the_provider_said() {
    let s = scene(all_caps()).await;
    for (id, kind, label) in [("c", "channel", "general"), ("g", "group_dm", "ann, bob")] {
        let mut m = chan("U1", id, Some(id), true);
        m["space"] = json!({"ref": "C1", "kind": kind, "label": label, "member_count": 3});
        s.w.post(s.w.integ, id, m).await;
        let turn = s.dispatched().await;
        s.fail(
            &turn,
            "provider_auth",
            "Invalid API key of acct-zebra at llm.internal.example",
        )
        .await;
        let t = s.line().await;
        assert!(
            t.starts_with("rex · via Daneel: The AI provider rejected the API key this agent uses. The key belongs to your organization"),
            "{t}"
        );
        assert!(!t.contains("Details:") && !t.contains("[AI keys]"), "{t}");
    }
    let all = s.every_payload().await;
    for absent in ["zebra", "internal.example", "Invalid API key"] {
        assert!(!all.contains(absent), "{absent} in {all}");
    }
}

/// The line that replaces a "Working…" comment is the same line, with the same rule.
#[tokio::test]
async fn the_edited_placeholder_keeps_the_providers_words_to_direct_messages() {
    let mut caps = placeholder_caps();
    caps["history"] = json!(false);
    let s = scene(caps).await;
    let delivered = |id: &'static str| {
        move |_: &Value| {
            let data = json!({"message_ref": id, "thread_ref": ""});
            (None, json!({"outcome": "ok", "data": data}))
        }
    };
    s.w.post(s.w.integ, "c", chan("U1", "c", Some("T"), true))
        .await;
    s.w.serve(1, delivered("PH-c")).await;
    let turn = s.dispatched().await;
    s.fail(&turn, "provider_auth", "Invalid API key of acct-zebra")
        .await;
    let updates = s.w.ops("message.update").await;
    let content = &updates.last().unwrap()["content"];
    assert_eq!(content["notice"], true, "{content}");
    assert!(
        content["text"]
            .as_str()
            .unwrap()
            .contains("rejected the API key")
    );
    let all = s.every_payload().await;
    assert!(!all.contains("zebra"), "{all}");

    s.w.post(s.w.integ, "d", dm("U1", "d", "B1")).await;
    // The new comment, and the channel's edit still queued.
    s.w.serve(2, delivered("PH-d")).await;
    let turn = s.dispatched().await;
    s.fail(&turn, "provider_auth", "Invalid API key of acct-zebra")
        .await;
    let updates = s.w.ops("message.update").await;
    let text = updates.last().unwrap()["content"]["text"].as_str().unwrap();
    assert!(
        text.contains("Details: Invalid API key of acct\\-zebra"),
        "{text}"
    );
}

#[tokio::test]
async fn an_agent_without_a_key_says_so_with_the_link() {
    let r = rig().await;
    let agent = r.agent("bare", false).await;
    let member = r.h.user("ann@x.io", false).await;
    r.h.member(r.org, member, "member", "active").await;
    r.h.bind_ws(r.ws, member, "member").await;
    let (runner_token, runner_replica) = (r.tok.clone(), r.rep);
    let w = world_for(r.h, json!({}), all_caps(), Some((r.org, r.ws, member))).await;
    w.presence(w.integ, agent, "shared", None).await;
    w.link(w.integ, "U1", member).await;
    let s = Scene {
        w,
        runner_token,
        runner_replica,
        lv: Live {
            agent,
            conv: Uuid::nil(),
            sb: String::new(),
            boot: String::new(),
        },
        agent,
    };
    s.w.post(s.w.integ, "k", dm("U1", "k", "B1")).await;
    s.work().await;
    let t = s.line().await;
    let keys = s.workspace_page("apps?tab=accounts&kind=ai-key").await;
    assert!(
        t.starts_with("This agent has no usable AI key. [AI keys]("),
        "{t}"
    );
    assert!(t.contains(&keys), "{t}");
    assert_eq!(s.agent, agent);
}
