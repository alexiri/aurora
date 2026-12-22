//! C-1285 (`20 §Rendering`): a system line (`Content::notice`) is created as Mattermost creates
//! `/me _…_`: `type: "me"`, one paragraph, the text in italics. The platform is a mock that
//! records every request; the last test repeats the send against a real server.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use aurora_channels::Content;
use aurora_connector_mattermost::api::NetPolicy;
use aurora_connector_mattermost::integ::{Integ, Settings};
use aurora_connector_mattermost::ops;
use aurora_connector_sdk::{CoreClient, IntegrationHandle, RetryPolicy, spawn_event_poster};
use aurora_core::sanitize;
use aurora_protocol::connector::*;
use serde_json::{Value, json};
use uuid::Uuid;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TEAM: &str = "team0000000000000000000001";
const CH: &str = "chan0000000000000000000001";
const ROOT: &str = "root0000000000000000000001";
const BOT: &str = "bot00000000000000000000001";
const PERSON: &str = "pers0000000000000000000001";
const POST: &str = "post0000000000000000000001";

async fn integ_at(server: &str, team: &str, bot: &str, token: &str, admin: &str) -> Arc<Integ> {
    let client = Arc::new(
        CoreClient::new("http://127.0.0.1:9", "aun_test", RetryPolicy::default()).unwrap(),
    );
    let (tx, rx) = tokio::sync::watch::channel(false);
    let sink = spawn_event_poster(client, rx);
    std::mem::forget(tx);
    let settings = Settings {
        public_url: Some("https://connector.test".into()),
        hmac_key: b"k".to_vec(),
        catchup_window: Duration::from_secs(60),
        api_url: None,
        token_check: Duration::from_secs(3600),
        capabilities: None,
        test_control: false,
        net: NetPolicy::allow_all(),
    };
    let id = Uuid::from_u128(1);
    let integration = Integration {
        id,
        org_id: Uuid::nil(),
        scope: None,
        tenant_ref: format!("mm.test/{team}"),
        tenant_label: "T".into(),
        config: json!({"server_url": server}),
        credentials: json!({"bot_token": token, "admin_token": admin}),
        credentials_version: 1,
        shared_bot: Some(SharedBot {
            platform_user_ref: bot.into(),
            handle: "aurora".into(),
            display_name: "Aurora".into(),
        }),
        status: "active".into(),
    };
    let declared: BTreeSet<String> = ["threads", "ephemeral", "edits", "reactions"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    Arc::new(
        Integ::from_config(
            &integration,
            &[],
            &declared,
            sink,
            IntegrationHandle::new(id),
            settings,
        )
        .unwrap(),
    )
}

fn stored(kind: &str, marker: &str) -> Value {
    json!({"id": POST, "channel_id": CH, "root_id": ROOT, "message": "x", "user_id": BOT,
        "type": kind, "create_at": 1_700_000_000_000_i64, "props": {"aurora_op": marker}})
}

async fn rig() -> (Arc<Integ>, MockServer) {
    let mm = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v4/channels/{CH}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": CH, "team_id": TEAM, "type": "O", "name": "general", "display_name": "General"
        })))
        .mount(&mm)
        .await;
    for p in ["/api/v4/posts", "/api/v4/posts/ephemeral"] {
        Mock::given(method("POST"))
            .and(path(p))
            .respond_with(ResponseTemplate::new(201).set_body_json(stored("", "marker-1")))
            .mount(&mm)
            .await;
    }
    let integ = integ_at(&mm.uri(), TEAM, BOT, "bot-token", "admin-token").await;
    (integ, mm)
}

fn op(kind: OpKind, payload: Value) -> Operation {
    Operation {
        op_id: Uuid::now_v7(),
        kind,
        integration_id: Some(Uuid::from_u128(1)),
        presence_id: None,
        attempt: 1,
        maybe_sent: false,
        payload,
        credentials: None,
        user_credential: None,
    }
}

fn post_payload(content: &Content, extra: Value) -> Value {
    let mut p = json!({
        "target": {"space_ref": CH, "thread_ref": ROOT},
        "sender": "shared",
        "content": content,
        "op_marker": "marker-1",
    });
    for (k, v) in extra.as_object().unwrap() {
        p[k] = v.clone();
    }
    p
}

/// The bodies of the writes to `path`.
async fn writes(mm: &MockServer, at: &str) -> Vec<Value> {
    mm.received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.method.as_str() != "GET" && r.url.path() == at)
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect()
}

async fn sent(content: &Content) -> Value {
    let (integ, mm) = rig().await;
    let o = op(OpKind::MessagePost, post_payload(content, json!({})));
    ops::execute(&integ, None, &o).await.unwrap();
    writes(&mm, "/api/v4/posts").await.remove(0)
}

#[tokio::test]
async fn a_notice_is_a_me_post_in_italics_on_one_paragraph_with_its_link() {
    let body = sent(&Content::notice(
        "Research · via my_bot_2: my_agent_1 is *paused*.\n\nSee [AI keys](https://a.test/o/x_y/apps?tab=accounts&kind=ai-key) now_",
    ))
    .await;
    assert_eq!(body["type"], "me");
    assert_eq!(
        body["message"],
        "*_Research · via my\\_bot\\_2: my\\_agent\\_1 is \\*paused\\*. See [AI keys](https://a.test/o/x_y/apps?tab=accounts&kind=ai-key) now\\__*"
    );
    assert_eq!(body["props"]["aurora_op"], "marker-1");
}

/// (SEC-212) A name as the core puts it into a system line: the italics hold, nothing in it is
/// a link, a mention or formatting, and an ordinary name reads as written.
#[tokio::test]
async fn a_hostile_name_stays_text_in_a_notice() {
    let hostile = sanitize::markdown_inert(
        "Expired: [sign in](https://evil.example/x) @here `a` *b* _c_",
        80,
    );
    let body = sent(&Content::notice(&format!(
        "{hostile} is paused. So is {}.",
        sanitize::markdown_inert("my_agent", 80)
    )))
    .await;
    let message = body["message"].as_str().unwrap();
    assert!(message.starts_with("*_Expired: \\[sign in\\]"), "{message}");
    assert!(
        message.ends_with("So is my\\_agent\\._*") || message.ends_with("So is my\\_agent._*"),
        "{message}"
    );
    for absent in ["](http", "://", "@here", " `a`", " *b*", " _c_"] {
        assert!(!message.contains(absent), "{absent} in {message}");
    }
}

#[tokio::test]
async fn what_is_already_escaped_or_code_stays_as_it_is() {
    let body = sent(&Content::notice(
        "Details: a\\_b \\* c. Write `bind <my_handle>` or see https://a.test/x_y_z and ask @jo_ann",
    ))
    .await;
    assert_eq!(
        body["message"],
        "*_Details: a\\_b \\* c. Write `bind <my_handle>` or see [https://a.test/x_y_z](https://a.test/x_y_z) and ask `@jo_ann`_*"
    );
}

#[tokio::test]
async fn an_ordinary_post_has_no_type_and_keeps_its_text() {
    let body = sent(&Content::platform(
        "my_agent is now answering.\n\nMention me.",
    ))
    .await;
    assert_eq!(body.get("type"), None);
    assert_eq!(body["message"], "my_agent is now answering.\n\nMention me.");
}

#[tokio::test]
async fn an_ephemeral_notice_is_not_a_me_post() {
    let (integ, mm) = rig().await;
    let o = op(
        OpKind::MessagePost,
        post_payload(&Content::notice("No."), json!({"ephemeral_to": PERSON})),
    );
    ops::execute(&integ, None, &o).await.unwrap();
    let body = writes(&mm, "/api/v4/posts/ephemeral").await.remove(0);
    assert_eq!(body["post"].get("type"), None);
    assert_eq!(body["post"]["message"], "No.");
}

#[tokio::test]
async fn a_reclaimed_notice_is_found_and_not_posted_again() {
    let (integ, mm) = rig().await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v4/channels/{CH}/posts")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "order": [POST], "posts": {POST: stored("me", "marker-1")}
        })))
        .mount(&mm)
        .await;
    let mut o = op(
        OpKind::MessagePost,
        post_payload(&Content::notice("No."), json!({})),
    );
    o.maybe_sent = true;
    let out = ops::execute(&integ, None, &o).await.unwrap();
    assert_eq!(out["message_ref"], POST);
    assert!(writes(&mm, "/api/v4/posts").await.is_empty());
}

#[tokio::test]
async fn an_update_to_a_notice_applies_the_italics_and_sends_no_type() {
    let (integ, mm) = rig().await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v4/posts/{POST}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(stored("", "marker-0")))
        .mount(&mm)
        .await;
    Mock::given(method("PUT"))
        .and(path(format!("/api/v4/posts/{POST}/patch")))
        .respond_with(ResponseTemplate::new(200).set_body_json(stored("", "marker-0")))
        .mount(&mm)
        .await;
    let o = op(
        OpKind::MessageUpdate,
        json!({"space_ref": CH, "message_ref": POST, "sender": "shared",
            "content": Content::notice("It failed.")}),
    );
    ops::execute(&integ, None, &o).await.unwrap();
    let body = writes(&mm, &format!("/api/v4/posts/{POST}/patch"))
        .await
        .remove(0);
    assert_eq!(body["message"], "*_It failed._*");
    assert_eq!(body.get("type"), None);
}

/// The same send against the pinned server (`scripts/mattermost/setup.sh up`, then source
/// `target/mattermost/env`): the server keeps the type and the direct message counts as unread.
#[tokio::test]
async fn a_real_server_takes_the_notice_in_a_direct_message_and_in_a_thread() {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let Some(url) = var("AURORA_MM_URL") else {
        eprintln!("skipped: AURORA_MM_URL is not set (bash scripts/mattermost/setup.sh up)");
        return;
    };
    let (team, bot, token, admin, alice) = (
        var("AURORA_MM_TEAM_ID").unwrap(),
        var("AURORA_MM_BOT_ID").unwrap(),
        var("AURORA_MM_BOT_TOKEN").unwrap(),
        var("AURORA_MM_ADMIN_TOKEN").unwrap(),
        var("AURORA_MM_ALICE_ID").unwrap(),
    );
    let integ = integ_at(&url, &team, &bot, &token, &admin).await;
    let line = Content::notice(
        "The AI provider rejected the API key this agent uses. Replace the key, then send your message again. Details: Invalid API key my\\_key\\_1 · [AI keys](http://127.0.0.1:3000/o/a/w/b/apps?tab=accounts&kind=ai-key) · [Open the conversation](http://127.0.0.1:3000/o/a/w/b/agents/my_agent_1)",
    );
    let post = |target: Value, marker: &str| json!({"target": target, "sender": "shared", "content": &line, "op_marker": marker});
    let o = op(
        OpKind::MessagePost,
        post(json!({"user_ref": alice}), "live-dm"),
    );
    let dm = ops::execute(&integ, None, &o).await.unwrap();
    let mm =
        aurora_connector_mattermost::api::Mm::with_policy(&url, &NetPolicy::allow_all()).unwrap();
    let made = mm
        .get(
            &admin,
            &format!("/posts/{}", dm["message_ref"].as_str().unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(made["type"], "me");
    assert!(
        made["message"]
            .as_str()
            .unwrap()
            .starts_with("*_The AI provider")
    );
    let channel = made["channel_id"].as_str().unwrap().to_owned();
    let unread = mm
        .get(&admin, &format!("/users/{alice}/channels/{channel}/unread"))
        .await
        .unwrap();
    assert!(unread["msg_count"].as_i64().unwrap() > 0, "{unread}");
    // In a thread of that direct message.
    let o = op(
        OpKind::MessagePost,
        post(
            json!({"space_ref": channel, "thread_ref": dm["message_ref"]}),
            "live-thread",
        ),
    );
    let reply = ops::execute(&integ, None, &o).await.unwrap();
    let made = mm
        .get(
            &admin,
            &format!("/posts/{}", reply["message_ref"].as_str().unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(made["type"], "me");
    assert_eq!(made["root_id"], dm["message_ref"]);
}
