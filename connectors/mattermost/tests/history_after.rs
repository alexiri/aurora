//! (phase 6, P6-PINGS, D-519(e), C-1181; `docs/20 §Operations`) `history.read` with `after`: the
//! thread's posts created after that post, oldest first, at most `limit`; an `after` that is gone
//! answers the newest `limit`. And `author.handle` is the platform username with its sigil.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use aurora_connector_mattermost::api::NetPolicy;
use aurora_connector_mattermost::integ::{Integ, Settings};
use aurora_connector_mattermost::ops;
use aurora_connector_sdk::{CoreClient, IntegrationHandle, RetryPolicy, spawn_event_poster};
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

struct Rig {
    integ: Arc<Integ>,
    mm: MockServer,
    _core: MockServer,
}

async fn rig() -> Rig {
    let core = MockServer::start().await;
    let mm = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v4/users/{PERSON}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"id": PERSON, "username": "ann", "first_name": "Ann", "last_name": "A"}),
        ))
        .mount(&mm)
        .await;
    let client =
        Arc::new(CoreClient::new(&core.uri(), "aun_test", RetryPolicy::default()).unwrap());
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
        tenant_ref: format!("mm.test/{TEAM}"),
        tenant_label: "T".into(),
        config: json!({"server_url": mm.uri()}),
        credentials: json!({"bot_token": "b"}),
        credentials_version: 1,
        shared_bot: Some(SharedBot {
            platform_user_ref: BOT.into(),
            handle: "aurora".into(),
            display_name: "Aurora".into(),
        }),
        status: "active".into(),
    };
    let declared: BTreeSet<String> = ["threads", "history"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let integ = Integ::from_config(
        &integration,
        &[],
        &declared,
        sink,
        IntegrationHandle::new(id),
        settings,
    )
    .unwrap();
    Rig {
        integ: Arc::new(integ),
        mm,
        _core: core,
    }
}

fn post_id(n: u32) -> String {
    format!("post{n:022}")
}

impl Rig {
    /// A thread of posts `1..=n` (post `i` created at `i * 1000`).
    async fn thread(&self, n: u32) {
        let mut posts = serde_json::Map::new();
        for i in 1..=n {
            posts.insert(
                post_id(i),
                json!({"id": post_id(i), "channel_id": CH, "user_id": PERSON,
                    "root_id": ROOT, "message": format!("line {i}"),
                    "create_at": i64::from(i) * 1000, "type": ""}),
            );
        }
        Mock::given(method("GET"))
            .and(path(format!("/api/v4/posts/{ROOT}/thread")))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"order": [], "posts": posts})),
            )
            .mount(&self.mm)
            .await;
    }

    async fn history(&self, limit: u32, after: Option<String>) -> Vec<(String, Value)> {
        let op = Operation {
            op_id: Uuid::now_v7(),
            kind: OpKind::HistoryRead,
            integration_id: Some(self.integ.id),
            presence_id: None,
            attempt: 1,
            maybe_sent: false,
            payload: json!(HistoryReadOp {
                space_ref: CH.into(),
                thread_ref: Some(ROOT.into()),
                limit,
                before: None,
                after,
            }),
            credentials: None,
            user_credential: None,
        };
        let out = ops::execute(&self.integ, None, &op).await.unwrap();
        out["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                (
                    m["message_ref"].as_str().unwrap().to_owned(),
                    m["author"].clone(),
                )
            })
            .collect()
    }
}

#[tokio::test]
async fn after_gives_only_the_posts_created_after_it_oldest_first_up_to_the_limit() {
    let r = rig().await;
    r.thread(6).await;
    let got = r.history(3, Some(post_id(4))).await;
    let refs: Vec<&str> = got.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(
        refs,
        vec![post_id(5), post_id(6)],
        "nothing at or before it"
    );
    // More than `limit` since: the newest ones, still oldest first.
    let got = r.history(3, Some(post_id(1))).await;
    let refs: Vec<&str> = got.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(refs, vec![post_id(4), post_id(5), post_id(6)]);
}

#[tokio::test]
async fn an_after_that_is_gone_answers_the_newest_posts() {
    let r = rig().await;
    r.thread(6).await;
    let got = r.history(2, Some(post_id(99))).await;
    let refs: Vec<&str> = got.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(refs, vec![post_id(5), post_id(6)]);
}

#[tokio::test]
async fn history_authors_carry_the_username_with_its_sigil() {
    let r = rig().await;
    r.thread(1).await;
    let got = r.history(20, None).await;
    assert_eq!(got[0].1["handle"], "@ann");
}
