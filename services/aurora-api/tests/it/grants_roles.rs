//! (P6-GL2-4A, C-1260..C-1267, SEC-202, SEC-203) Role grants, the levels and `default: off`, the
//! organization's limit by role, the effective view. The package is the Phase 6 fixture
//! `plugins/fixtures/fixture-fallbacks`: a read family, an "Other reads" tool that is off by
//! default, a merge and a note, and "Other changes" that always asks; roles `reader` and `changer`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common::*;
use crate::plugins_lifecycle::setup;
use http::Method;
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) const YAML: &str =
    include_str!("../../../../plugins/fixtures/fixture-fallbacks/plugin.yaml");
pub(crate) const FALLBACK_TESTS: &[u8] =
    include_bytes!("../../../../plugins/fixtures/fixture-fallbacks/tests/fallbacks.yaml");
pub(crate) const SETUP_DOC: &[u8] =
    include_bytes!("../../../../plugins/fixtures/fixture-fallbacks/docs/setup.md");

pub(crate) const HOST: &str = "api.store.example.test";

pub(crate) struct W {
    pub(crate) h: Harness,
    pub(crate) org: Uuid,
    pub(crate) ws: Uuid,
    pub(crate) owner: String,
    pub(crate) agent: Uuid,
}

/// An organization with an owner, a workspace, one BYO agent and the fixture package installed.
pub(crate) async fn world() -> W {
    let w = world_without_package().await;
    {
        let a = setup(&w.h).await;
        // The harness trusts the signing key as publisher `acme`.
        let yaml = YAML.replace("publisher: fixtures", "publisher: acme");
        a.install_with(
            &yaml,
            &[
                ("tests/fallbacks.yaml", FALLBACK_TESTS),
                ("docs/setup.md", SETUP_DOC),
            ],
        )
        .await;
    }
    w
}

/// The same world, nothing installed.
pub(crate) async fn world_without_package() -> W {
    let h = Harness::new().await;
    let org = h.org().await;
    let ws = h.workspace(org).await;
    let o = h.user("owner@x.io", false).await;
    h.member(org, o, "owner", "active").await;
    h.bind_ws(ws, o, "owner").await;
    let (_, ot) = h.good_session(o).await;
    let agent = h.byo_agent(org, ws, "bot", "Bot").await;
    W {
        h,
        org,
        ws,
        owner: cookie(&ot),
        agent,
    }
}

impl W {
    pub(crate) async fn call(&self, m: Method, uri: &str, body: Option<Value>) -> (u16, Value) {
        self.h.call(&self.owner, m, uri, body).await
    }

    /// An organization-level account of the app.
    pub(crate) async fn conn(&self) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO app_connections (id, org_id, workspace_id, app_id, package_id, app_version, label, status, credentials_ref, access) VALUES ($1,$2,NULL,'store-demo','fixture-fallbacks','1.0.0','Store','active','x','write')")
            .bind(id).bind(self.org).execute(self.h.pool()).await.unwrap();
        id
    }

    pub(crate) fn gurl(&self, conn: Uuid) -> String {
        format!("/v1/agents/{}/grants/connections/{conn}", self.agent)
    }

    pub(crate) async fn put_grant(&self, conn: Uuid, body: Value) -> (u16, Value) {
        self.call(Method::PUT, &self.gurl(conn), Some(body)).await
    }

    pub(crate) async fn sim(&self, method: &str, path: &str) -> Value {
        let (s, v) = self
            .call(
                Method::POST,
                &format!("/v1/workspaces/{}/policy/simulate", self.ws),
                Some(json!({
                    "agent_id": self.agent,
                    "method": method,
                    "url": format!("https://{HOST}{path}"),
                    "body": null,
                })),
            )
            .await;
        assert_eq!(s, 200, "{v}");
        v
    }
}

/// The request "Other reads" takes: a read no named route reaches.
const OTHER_READ: &str = "/api/v4/users";

#[tokio::test]
async fn no_level_switches_other_reads_on() {
    let w = world().await;
    let c = w.conn().await;
    for level in ["read", "ask", "act"] {
        let (s, v) = w.put_grant(c, json!({"level": level})).await;
        assert_eq!(s, 200, "{level}: {v}");
        // The tool is never named by a level, so nothing allows it.
        let stored = sqlx::query_as::<_, (Vec<String>, Vec<String>)>(
            "SELECT allow_tools, ask_tools FROM grants WHERE agent_id = $1 AND connection_id = $2",
        )
        .bind(w.agent)
        .bind(c)
        .fetch_one(w.h.pool())
        .await
        .unwrap();
        for list in [&stored.0, &stored.1] {
            assert!(
                !list.contains(&"other_reads".to_owned()),
                "{level}: {stored:?}"
            );
        }
        // A tool that always asks is never in the allow list.
        assert!(
            !stored.0.contains(&"other_changes".to_owned()),
            "{level}: {stored:?}"
        );
        let v = w.sim("GET", OTHER_READ).await;
        assert_eq!(v["verdict"], "block", "{level}: {v}");
        assert_eq!(v["app"]["tool_id"], "other_reads", "{level}: {v}");
        // Under a full grant nothing else blocks it, so the default decides; under a level the
        // grant's own "block rest" rule blocks what it does not name.
        if level == "act" {
            assert!(
                v["trace"]["workspace"]["considered"]
                    .to_string()
                    .contains("tool_default_off"),
                "{level}: {v}"
            );
        }
    }
}
