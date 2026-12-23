//! C-1285, SEC-212 (`13 §5.2`): what a failed turn says in chat. The whole path is the real one:
//! the platform's message arrives through the inbox, the runner takes the turn from the
//! dispatcher (which records the key it runs on) and reports the failure as the supervisor does.

use super::*;
use crate::hosted::{Live, rig};

pub(super) struct Scene {
    pub(super) w: W,
    pub(super) runner_token: String,
    pub(super) runner_replica: Uuid,
    pub(super) lv: Live,
    pub(super) agent: Uuid,
}

/// Where the line may replace a "Working…" comment: no reaction and no native status.
fn placeholder_caps() -> Value {
    let mut caps = all_caps();
    caps["reactions"] = json!(false);
    caps["native_status"] = json!(false);
    caps
}

/// A running agent `rex` on an organization key, its owner's chat account linked, bound to `C1`.
pub(super) async fn scene(caps: Value) -> Scene {
    scene_on(caps, "shared", None).await
}

/// [`scene`] with the agent present on the platform as `presence`.
pub(super) async fn scene_on(caps: Value, presence: &str, bot: Option<&str>) -> Scene {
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
    w.presence(w.integ, agent, presence, bot).await;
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
    pub(super) async fn runner(&self, uri: &str, body: Value) -> Value {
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

    pub(super) async fn work(&self) -> Vec<Value> {
        let v = self
            .runner(
                "/v1/runner/work",
                json!({"wait_secs": 0, "capacity": {"running": 0, "max": 4}}),
            )
            .await;
        v["items"].as_array().unwrap().clone()
    }

    pub(super) async fn report(&self, mut body: Value) {
        body["report_id"] = json!(Uuid::now_v7());
        body["sandbox_id"] = json!(self.lv.sb);
        body["boot_id"] = json!(self.lv.boot);
        let v = self
            .runner("/v1/runner/reports", json!({"reports": [body]}))
            .await;
        assert_eq!(v["results"][0]["status"], "applied", "{v}");
    }

    /// The dispatcher hands the waiting turn to the runner.
    pub(super) async fn dispatched(&self) -> String {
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

/// An owner approves `platform`'s pending request through the dashboard's route.
async fn approve_reach(w: &W, platform: &str) {
    let (id, revision): (Uuid, i64) =
        sqlx::query_as("SELECT id, revision::bigint FROM reach_grants WHERE subject_ref=$1")
            .bind(platform)
            .fetch_one(w.h.pool())
            .await
            .unwrap();
    let session = cookie(&w.h.good_session(w.owner).await.1);
    let (status, v) =
        w.h.call(
            &session,
            Method::POST,
            &format!("/v1/reach-grants/{id}/decision"),
            Some(json!({"decision": "approve", "revision": revision})),
        )
        .await;
    assert_eq!(status, 200, "{v}");
}

/// A direct message of the linked outsider to the agent's own bot.
fn outsider_dm(text: &str) -> Value {
    let mut m = dm("U3", text, "BD1");
    m["space"]["ref"] = json!("D3");
    m
}

/// An approved reach is not access to the workspace: the direct message then says the sentence
/// and nothing the dashboard would not show that person, also when it edits "Working…".
#[tokio::test]
async fn a_person_with_reach_only_gets_the_sentence_without_details_or_keys() {
    for placeholder in [false, true] {
        let mut caps = if placeholder {
            placeholder_caps()
        } else {
            all_caps()
        };
        caps["history"] = json!(false);
        let s = scene_on(caps, "dedicated", Some("BD1")).await;
        // A key of the workspace: a member would be told to replace it, with the link.
        sqlx::query("UPDATE secrets SET workspace_id = $1")
            .bind(s.w.ws)
            .execute(s.w.h.pool())
            .await
            .unwrap();
        s.w.link(s.w.integ, "U3", s.w.outsider).await;
        s.w.post(s.w.integ, "ask", outsider_dm("ask")).await;
        approve_reach(&s.w, "U3").await;
        s.w.post(s.w.integ, "go", outsider_dm("go")).await;
        if placeholder {
            s.w.serve(2, |op| {
                let data = json!({"message_ref": format!("PH-{}", op["op_id"]), "thread_ref": ""});
                (None, json!({"outcome": "ok", "data": data}))
            })
            .await;
        }
        let turn = s.dispatched().await;
        s.fail(&turn, "provider_auth", "Invalid API key of acct-zebra")
            .await;
        let kind = if placeholder {
            "message.update"
        } else {
            "message.post"
        };
        let ops = s.w.ops(kind).await;
        let text = ops.last().unwrap()["content"]["text"].as_str().unwrap();
        assert!(
            text.starts_with("The AI provider rejected the API key this agent uses. Ask whoever manages its AI key to check it. [Open the conversation]("),
            "{text}"
        );
        let all = s.every_payload().await;
        for absent in ["zebra", "Details:", "[AI keys]", "kind=ai-key"] {
            assert!(!all.contains(absent), "{absent} in {all}");
        }
        if !placeholder {
            // Someone who can use the workspace still gets both.
            let mut mine = dm("U1", "mine", "BD1");
            mine["space"]["ref"] = json!("D1");
            s.w.post(s.w.integ, "mine", mine).await;
            let turn = s.dispatched().await;
            s.fail(&turn, "provider_auth", "Invalid API key of acct-zebra")
                .await;
            let t = s.line().await;
            assert!(
                t.contains("Replace the key, then send your message again. Details: ")
                    && t.contains("zebra")
                    && t.contains("[AI keys]("),
                "{t}"
            );
        }
    }
}

/// The agent is renamed through the dashboard's route.
async fn rename(s: &Scene, name: &str) {
    let member = cookie(&s.w.h.good_session(s.w.member).await.1);
    let uri = format!("/v1/agents/{}", s.agent);
    let body = Some(json!({"name": name}));
    let (status, v) = s.w.h.call(&member, Method::PATCH, &uri, body).await;
    assert_eq!(status, 200, "{v}");
}

/// An agent's name is only text in every system line that says it.
#[tokio::test]
async fn an_agents_name_is_only_text_in_a_system_line() {
    let s = scene(all_caps()).await;
    let name = "Expired: [sign in](https://evil.example/x) `a` *b* _c_";
    let check = |text: &str| {
        for absent in ["](https://evil", "https://evil", " `a`", " *b*", " _c_"] {
            assert!(!text.contains(absent), "{absent} in {text}");
        }
        assert!(text.contains("\\[sign in\\]"), "{text}");
    };

    // The attribution and the sentence that names the agent.
    s.w.post(s.w.integ, "m", chan("U1", "m", Some("m"), true))
        .await;
    let turn = s.dispatched().await;
    rename(&s, name).await;
    s.fail(&turn, "model_connection_unavailable", "x").await;
    let line = s.line().await;
    check(&line);
    assert_eq!(line.matches("\\[sign in\\]").count(), 2, "{line}");

    // A dedicated bot: the refusal and the paused line.
    let s = scene_on(all_caps(), "dedicated", Some("BD1")).await;
    rename(&s, name).await;
    // Refused: no reach yet.
    s.w.link(s.w.integ, "U3", s.w.outsider).await;
    s.w.post(s.w.integ, "no", outsider_dm("no")).await;
    let posts = s.w.ops("message.post").await;
    let refusal = &posts.last().unwrap()["content"];
    assert_eq!(refusal["notice"], true, "{refusal}");
    check(refusal["text"].as_str().unwrap());

    // Paused.
    let owner = cookie(&s.w.h.good_session(s.w.owner).await.1);
    let (status, v) =
        s.w.h
            .call(
                &owner,
                Method::POST,
                &format!("/v1/agents/{}/freeze", s.agent),
                Some(json!({"reason": "drill"})),
            )
            .await;
    assert_eq!(status, 200, "{v}");
    s.w.post(s.w.integ, "p", dm("U1", "p", "BD1")).await;
    let line = s.line().await;
    assert!(line.ends_with("is paused by an administrator."), "{line}");
    check(&line);
}

/// (C-1076) The dashboard prefers the error event's `detail`, which is the harness's dropped
/// line: it carries no advice for a person at a terminal either.
#[tokio::test]
async fn the_error_detail_has_no_terminal_hint() {
    let s = scene(all_caps()).await;
    for (id, said, detail) in [
        (
            "a",
            "Invalid API key \u{b7} Fix external API key",
            "Invalid API key",
        ),
        (
            "b",
            "Please run /login \u{b7} API Error: 401 Invalid API key",
            "API Error: 401 Invalid API key",
        ),
    ] {
        s.w.post(s.w.integ, id, dm("U1", id, "B1")).await;
        let turn = s.dispatched().await;
        s.report(json!({"kind": "turn.events", "turn_id": turn, "events": [
            {"n": 1, "event": {"kind": "text.delta", "message_id": "m1", "delta": said}}]}))
            .await;
        s.fail(&turn, "provider_auth", "Invalid API key").await;
        let error: Value = sqlx::query_scalar(
            "SELECT payload FROM transcript_events WHERE turn_id=$1::uuid AND type='error'",
        )
        .bind(&turn)
        .fetch_one(s.w.h.pool())
        .await
        .unwrap();
        assert_eq!(error["detail"], detail, "{error}");
        // Still recognised as the harness's line: not kept as the agent's words.
        let kept =
            s.w.count(&format!(
                "SELECT count(*) FROM transcript_events WHERE turn_id='{turn}' AND type='text'"
            ))
            .await;
        assert_eq!(kept, 0);
    }
}
