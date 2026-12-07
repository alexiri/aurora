#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! P3-022 (RFE-022, D-65, SEC-57; C-340..C-343): plugin major upgrades and live connections.

use crate::common::*;
use crate::plugins_lifecycle::{Admin, setup};
use http::Method;
use serde_json::{Value, json};
use sqlx::postgres::PgListener;
use std::future::Future;
use std::time::Duration;
use uuid::Uuid;

/// Package `up` with one app `up_app`; `creds` = `(name, optional)`.
fn yaml(version: &str, creds: &[(&str, bool)], host: &str) -> String {
    let decl: Vec<String> = creds
        .iter()
        .map(|(n, opt)| format!("{{ name: {n}, secret: true, optional: {opt} }}"))
        .collect();
    let fields: Vec<String> = creds
        .iter()
        .filter(|(_, opt)| !opt)
        .map(|(n, _)| {
            format!("{{ name: {n}, label: {n}, type: secret, store: credentials, required: true }}")
        })
        .collect();
    format!(
        "package: {{ id: up, version: {version}, contract: 1, min_core: 0.1.0, publisher: acme, name: P }}\napps:\n  - about: {{ id: up_app, name: A }}\n    credentials: [ {} ]\n    connect:\n      - id: api_key\n        kind: fields\n        fields: [ {} ]\n    hosts:\n      - match: {{ host: \"{host}\" }}\n        inject:\n          - bearer: \"{{credentials.{}}}\"\n",
        decl.join(", "),
        fields.join(", "),
        creds[0].0
    )
}

const HOST: &str = "api.up.example";

async fn seed(
    h: &Harness,
    org: Uuid,
    status: &str,
    keys: Option<&[&str]>,
    app_version: &str,
) -> Uuid {
    let id = Uuid::now_v7();
    let keys: Option<Vec<String>> = keys.map(|k| k.iter().map(|s| (*s).to_owned()).collect());
    sqlx::query("INSERT INTO app_connections (id, org_id, app_id, package_id, app_version, label, status, credentials_ref, credential_keys) VALUES ($1,$2,'up_app','up',$3,'c',$4,'ref',$5)")
        .bind(id)
        .bind(org)
        .bind(app_version)
        .bind(status)
        .bind(keys)
        .execute(h.pool())
        .await
        .unwrap();
    id
}

async fn row(h: &Harness, id: Uuid) -> (String, Option<String>, bool) {
    sqlx::query_as("SELECT status, status_reason, reauth_required_at IS NOT NULL FROM app_connections WHERE id = $1")
        .bind(id)
        .fetch_one(h.pool())
        .await
        .unwrap()
}

/// Install and approve `up` 1.0.0 (required `api_token`).
async fn install_v1(a: &Admin<'_>) {
    let v = a
        .upload(&yaml("1.0.0", &[("api_token", false)], HOST))
        .await;
    assert_eq!(v["status"], "pending_approval");
    let (s, b) = a.act(&v["id"], "approve").await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["connections_reauth"], 0);
}

struct Seeded {
    kept: Uuid,
    reauth: Uuid,
    disabled: Uuid,
    orphaned: Uuid,
    legacy_known: Uuid,
    legacy_unknown: Uuid,
}

/// One connection per status / key-knowledge case.
async fn seed_matrix(h: &Harness) -> Seeded {
    let org = h.org().await;
    Seeded {
        kept: seed(h, org, "active", Some(&["api_token"]), "1.0.0").await,
        reauth: seed(h, org, "reauth_required", Some(&["api_token"]), "1.0.0").await,
        disabled: seed(h, org, "disabled", Some(&["api_token"]), "1.0.0").await,
        orphaned: seed(h, org, "orphaned", Some(&["api_token"]), "1.0.0").await,
        legacy_known: seed(h, org, "active", None, "1.0.0").await,
        legacy_unknown: seed(h, org, "active", None, "0.0.1").await,
    }
}

async fn notifications(l: &mut PgListener) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(Ok(Some(n))) =
        tokio::time::timeout(std::time::Duration::from_millis(300), l.try_recv()).await
    {
        if let Ok(v) = serde_json::from_str::<Value>(n.payload()) {
            out.push(v);
        }
    }
    out
}

async fn audit_meta(h: &Harness, action: &str) -> Vec<Value> {
    sqlx::query_scalar("SELECT metadata FROM audit_log WHERE action = $1 ORDER BY id")
        .bind(action)
        .fetch_all(h.pool())
        .await
        .unwrap()
}

/// Poll `f` deadline-bounded until it yields a value. Effects written by the best-effort
/// audit writer (`audit::record` spawns the insert after the change commits) appear
/// asynchronously, so an awaited audit row must be awaited by polling, never read once.
async fn poll_within<T, F: Future<Output = Option<T>>>(
    deadline: Duration,
    what: &str,
    mut f: impl FnMut() -> F,
) -> T {
    let dl = tokio::time::Instant::now() + deadline;
    loop {
        if let Some(v) = f().await {
            return v;
        }
        assert!(
            tokio::time::Instant::now() < dl,
            "{what} did not appear within {deadline:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn renamed_required_field_flips_exactly_the_failing_active_connections() {
    let h = Harness::new().await;
    let a = setup(&h).await;
    install_v1(&a).await;
    let s = seed_matrix(&h).await;

    // v2 renames the required field: the upgrade is held, never activated automatically.
    let v2 = a.upload(&yaml("2.0.0", &[("token_v2", false)], HOST)).await;
    assert_eq!(
        (v2["status"].as_str(), v2["status_reason"].as_str()),
        (Some("pending_approval"), Some("breaks_connections")),
        "{v2}"
    );
    // The list never carries the count; the detail does (C-340).
    let (_, list) = a
        .json(
            Method::GET,
            "/v1/admin/plugins?status=pending_approval",
            None,
        )
        .await;
    assert!(list["items"][0]["impact"].is_null(), "{list}");
    let det = a.status(&v2["id"]).await;
    let imp = &det["impact"];
    assert_eq!(imp["major_upgrade"], true);
    assert_eq!(imp["from_version"], "1.0.0");
    // Live = active + reauth_required: kept, reauth, legacy_known, legacy_unknown.
    assert_eq!(imp["connections_total"], 4, "{imp}");
    assert_eq!(imp["connections_needing_reauth"], 4);
    assert_eq!(
        imp["by_app"],
        json!([{"app_id": "up_app", "connections": 4, "needing_reauth": 4}])
    );
    // Counts only: no tenant identifier anywhere in the response.
    let text = det.to_string();
    for id in [s.kept, s.reauth, s.legacy_known, s.legacy_unknown] {
        assert!(!text.contains(&id.to_string()));
    }
    assert!(!text.contains(&h.org().await.to_string()));

    let mut l = PgListener::connect_with(h.pool()).await.unwrap();
    l.listen("aurora_gateway_invalidate").await.unwrap();
    let (st, ap) = a.act(&v2["id"], "approve").await;
    assert_eq!(st, 200, "{ap}");
    // The already-`reauth_required` row is counted in the impact, not flipped again.
    assert_eq!(ap["connections_reauth"], 3);
    assert_eq!(ap["status"], "active");
    assert!(ap["impact"].is_null());

    let reason = "plugin_major_upgrade: up 1.0.0 -> 2.0.0; missing: token_v2";
    for id in [s.kept, s.legacy_known, s.legacy_unknown] {
        let (status, why, at) = row(&h, id).await;
        assert_eq!(
            (status.as_str(), why.as_deref(), at),
            ("reauth_required", Some(reason), true)
        );
    }
    assert_eq!(row(&h, s.reauth).await.0, "reauth_required");
    assert_eq!(row(&h, s.reauth).await.1, None, "not rewritten");
    assert_eq!(row(&h, s.disabled).await.0, "disabled");
    assert_eq!(row(&h, s.orphaned).await.0, "orphaned");
    assert!(!row(&h, s.disabled).await.2);

    // `connection` invalidation reaches the gateways (delivered at commit).
    let got = notifications(&mut l).await;
    for id in [s.kept, s.legacy_known, s.legacy_unknown] {
        assert!(
            got.iter()
                .any(|n| n["scope"] == "connection" && n["id"] == id.to_string()),
            "no invalidation for {id}: {got:?}"
        );
    }
    // The audit row of the (critical) approval carries the counts, never an identity.
    let meta = audit_meta(&h, "plugin.approve").await;
    let last = meta.last().unwrap();
    assert_eq!(last["connections_reauth"], 3);
    assert_eq!(last["by_app"], json!({"up_app": 3}));
}

/// FIX-167 (09 §10, D-369 step 5): a version held for approval (`breaks_connections`) leaves the
/// active version running: the compiled registry still serves its app and no connection flips,
/// until the approval. (`converts_grants`: `grants_custom_only` asserts the grants stay `full`
/// and the held requests stay held until approval.)
#[tokio::test]
async fn a_held_version_leaves_the_active_version_serving() {
    let h = Harness::new().await;
    let a = setup(&h).await;
    install_v1(&a).await;
    let org = h.org().await;
    let c = seed(&h, org, "active", Some(&["api_token"]), "1.0.0").await;
    let v2 = a.upload(&yaml("2.0.0", &[("token_v2", false)], HOST)).await;
    assert_eq!(
        (v2["status"].as_str(), v2["status_reason"].as_str()),
        (Some("pending_approval"), Some("breaks_connections")),
        "{v2}"
    );
    let (_, active) = a
        .json(Method::GET, "/v1/admin/plugins?status=active", None)
        .await;
    let versions: Vec<&str> = active["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["package_id"] == "up")
        .filter_map(|p| p["version"].as_str())
        .collect();
    assert_eq!(versions, ["1.0.0"], "{active}");
    let (s, snap) = a
        .json(Method::GET, "/v1/admin/registry/snapshot", None)
        .await;
    assert_eq!(s, 200, "{snap}");
    let host = snap["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["app_id"] == "up_app")
        .unwrap_or_else(|| panic!("the active version's app is not served: {snap}"));
    assert_eq!(host["claim_status"], "active", "{host}");
    assert_eq!(
        row(&h, c).await.0,
        "active",
        "no connection flips before approval"
    );
}

/// An upgrade that stops blocking requests outside the app's tools waits for an administrator,
/// and the previous version keeps serving until then.
#[tokio::test]
async fn an_upgrade_that_drops_block_untooled_is_held_and_the_previous_version_keeps_serving() {
    let v = |version: &str, block: bool| {
        format!(
            "{}    grants: {{ block_untooled: {block} }}\n    tools:\n      read:\n        items:\n          - {{ id: list, name: List, host: {HOST}, path: /things, methods: [GET] }}\n",
            yaml(version, &[("api_token", false)], HOST)
        )
    };
    let h = Harness::new().await;
    let a = setup(&h).await;
    let v1 = a.upload(&v("1.0.0", true)).await;
    let (s, b) = a.act(&v1["id"], "approve").await;
    assert_eq!(s, 200, "{b}");

    let v2 = a.upload(&v("1.1.0", false)).await;
    assert_eq!(
        (v2["status"].as_str(), v2["status_reason"].as_str()),
        (Some("pending_approval"), Some("permissions_widened")),
        "{v2}"
    );
    assert_eq!(
        a.status(&v2["id"]).await["widenings"],
        json!([{
            "kind": "untooled",
            "detail": "up_app: the app no longer blocks requests outside its tools"
        }])
    );
    assert_eq!(a.status(&v1["id"]).await["status"], "active");
    let (s, snap) = a
        .json(Method::GET, "/v1/admin/registry/snapshot", None)
        .await;
    assert_eq!(s, 200, "{snap}");
    let app = snap["apps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == "up_app" || x["app_id"] == "up_app")
        .unwrap_or_else(|| panic!("the active version's app is not served: {snap}"));
    assert_eq!(app["grants"]["block_untooled"], true, "{app}");

    let (s, b) = a.act(&v2["id"], "approve").await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(a.status(&v2["id"]).await["status"], "active");
    assert_eq!(a.status(&v1["id"]).await["status"], "superseded");
}

#[tokio::test]
async fn kept_fields_and_optional_additions_flip_nothing_but_unknown_legacy_fails_closed() {
    let h = Harness::new().await;
    let a = setup(&h).await;
    install_v1(&a).await;
    let s = seed_matrix(&h).await;

    // 1.1: an added optional field (minor). Every version is checked (FIX-107, SEC-57), so
    // the legacy row whose keys cannot be derived (no stored manifest for its version) fails
    // closed even here: the version is held for approval; kept and derivable rows are untouched.
    let v11 = a
        .upload(&yaml(
            "1.1.0",
            &[("api_token", false), ("extra", true)],
            HOST,
        ))
        .await;
    assert_eq!(
        (v11["status"].as_str(), v11["status_reason"].as_str()),
        (Some("pending_approval"), Some("breaks_connections")),
        "{v11}"
    );
    let imp = a.status(&v11["id"]).await["impact"].clone();
    assert_eq!(imp["major_upgrade"], false);
    assert_eq!(imp["connections_needing_reauth"], 1, "{imp}");
    let (_, ap) = a.act(&v11["id"], "approve").await;
    assert_eq!(ap["connections_reauth"], 1);
    assert_eq!(row(&h, s.legacy_unknown).await.0, "reauth_required");
    assert!(
        row(&h, s.legacy_unknown)
            .await
            .1
            .unwrap()
            .ends_with("missing: api_token")
    );
    assert_eq!(row(&h, s.legacy_known).await.0, "active");
    assert_eq!(row(&h, s.kept).await.0, "active");
}

#[tokio::test]
async fn added_required_field_flips_and_so_does_a_minor_rename() {
    let h = Harness::new().await;
    let a = setup(&h).await;
    install_v1(&a).await;
    let org = h.org().await;
    let c = seed(&h, org, "active", Some(&["api_token"]), "1.0.0").await;

    // (FIX-107, SEC-57) A minor version that renames a required field breaks its connections
    // too: it is held for approval and flips them in the activation transaction.
    let v11 = a.upload(&yaml("1.1.0", &[("renamed", false)], HOST)).await;
    assert_eq!(v11["status"], "pending_approval", "{v11}");
    assert_eq!(v11["status_reason"], "breaks_connections");
    assert_eq!(row(&h, c).await.0, "active");
    let (_, ap) = a.act(&v11["id"], "approve").await;
    assert_eq!(ap["connections_reauth"], 1, "{ap}");
    let (st, why, _) = row(&h, c).await;
    assert_eq!(st, "reauth_required");
    assert_eq!(
        why.unwrap(),
        "plugin_major_upgrade: up 1.0.0 -> 1.1.0; missing: renamed"
    );

    // A major version adding a required field breaks every connection not holding it.
    let c2 = seed(&h, org, "active", Some(&["renamed"]), "1.1.0").await;
    let v2 = a
        .upload(&yaml(
            "2.0.0",
            &[("renamed", false), ("must_have", false)],
            HOST,
        ))
        .await;
    assert_eq!(v2["status_reason"], "breaks_connections");
    let (_, ap) = a.act(&v2["id"], "approve").await;
    assert_eq!(ap["connections_reauth"], 1);
    let (_, why, _) = row(&h, c2).await;
    assert_eq!(
        why.unwrap(),
        "plugin_major_upgrade: up 1.1.0 -> 2.0.0; missing: must_have"
    );
}

#[tokio::test]
async fn major_without_impact_activates_automatically_with_an_audit_row() {
    let h = Harness::new().await;
    let a = setup(&h).await;
    install_v1(&a).await;
    let org = h.org().await;
    let c = seed(&h, org, "active", Some(&["api_token"]), "1.0.0").await;
    let v2 = a
        .upload(&yaml("2.0.0", &[("api_token", false), ("n", true)], HOST))
        .await;
    assert_eq!(v2["status"], "active", "{v2}");
    assert_eq!(row(&h, c).await.0, "active");
    // The auto-activation audit row is written by the best-effort writer (audit::record
    // spawns the insert after the ingest transaction commits), so it lands after the upload
    // has already responded: poll for this package's row instead of reading once, and scope
    // the read to its target so a row of another activation can never satisfy the assertion.
    let id = v2["id"].as_str().unwrap().to_owned();
    let pool = h.pool().clone();
    let meta = poll_within(
        Duration::from_secs(10),
        "the plugin.activate audit row",
        || {
            let (id, pool) = (id.clone(), pool.clone());
            async move {
                sqlx::query_scalar::<_, serde_json::Value>(
                    "SELECT metadata FROM audit_log \
                     WHERE action = 'plugin.activate' AND target_id = $1 ORDER BY id",
                )
                .bind(&id)
                .fetch_all(&pool)
                .await
                .unwrap()
                .pop()
            }
        },
    )
    .await;
    assert_eq!(meta["connections_reauth"], 0, "{meta}");
    assert_eq!(meta["auto"], true, "{meta}");
}

#[tokio::test]
async fn pending_first_install_has_a_non_major_impact_and_other_statuses_none() {
    let h = Harness::new().await;
    let a = setup(&h).await;
    let v = a
        .upload(&yaml("1.0.0", &[("api_token", false)], HOST))
        .await;
    let imp = a.status(&v["id"]).await["impact"].clone();
    assert_eq!(
        imp,
        json!({"major_upgrade": false, "from_version": null, "connections_total": 0,
            "connections_needing_reauth": 0,
            "by_app": [{"app_id": "up_app", "connections": 0, "needing_reauth": 0}]})
    );
    let (_, ap) = a.act(&v["id"], "approve").await;
    assert!(ap["impact"].is_null());
    assert!(a.status(&v["id"]).await["impact"].is_null());
}

#[tokio::test]
async fn failure_after_the_flips_rolls_back_the_activation_and_every_flip() {
    let h = Harness::new().await;
    let a = setup(&h).await;
    // `other` owns `shared.example`; `up` 2.0 claims it too and renames its required field.
    let other = "package: { id: other, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: acme, name: O }\napps:\n  - about: { id: other_app, name: O }\n    credentials: [ { name: k, secret: true } ]\n    connect:\n      - id: api_key\n        kind: fields\n        fields: [ { name: k, label: k, type: secret, store: credentials, required: true } ]\n    hosts:\n      - match: { host: shared.example }\n        inject:\n          - bearer: \"{credentials.k}\"\n";
    let o = a.upload(other).await;
    assert_eq!(a.act(&o["id"], "approve").await.0, 200);
    install_v1(&a).await;
    let org = h.org().await;
    let c = seed(&h, org, "active", Some(&["api_token"]), "1.0.0").await;
    let v2 = a
        .upload(&yaml("2.0.0", &[("token_v2", false)], "shared.example"))
        .await;
    assert_eq!(v2["status_reason"], "claim_conflict", "{v2}");
    let (s, e) = a.act(&v2["id"], "approve").await;
    assert_eq!(
        (s, e["error"]["code"].as_str()),
        (409, Some("claim_conflict_unresolved")),
        "{e}"
    );
    // The flip was applied before the compile failed: it must be gone with the activation.
    assert_eq!(row(&h, c).await, ("active".to_owned(), None, false));
    let active: Vec<String> = sqlx::query_scalar(
        "SELECT version FROM plugin_packages WHERE package_id = 'up' AND status = 'active'",
    )
    .fetch_all(h.pool())
    .await
    .unwrap();
    assert_eq!(active, ["1.0.0"]);
    let v2s = a.status(&v2["id"]).await;
    assert_eq!(v2s["status"], "pending_approval");
}

#[tokio::test]
async fn approval_needs_an_instance_admin() {
    let h = Harness::new().await;
    let a = setup(&h).await;
    let v = a
        .upload(&yaml("1.0.0", &[("api_token", false)], HOST))
        .await;
    let u = h.user("plain@x.io", false).await;
    let (_, tok) = h.good_session(u).await;
    let c = cookie(&tok);
    let id = v["id"].as_str().unwrap();
    let (s, _, _) = h
        .send(
            Method::POST,
            &format!("/v1/admin/plugins/{id}/approve"),
            &[("cookie", &c), ("origin", ORIGIN)],
            Some(json!({})),
        )
        .await;
    assert_eq!(s, 403);
    let (s, _, _) = h
        .send(
            Method::GET,
            &format!("/v1/admin/plugins/{id}"),
            &[("cookie", &c)],
            None,
        )
        .await;
    assert_eq!(s, 403);
}

/// The real manifests of a built-in package (FIX-133/FIX-136 version bumps): `indico` 1.1.1 is
/// active, the shipped version arrives and — breaking no connection, but (P6-CARD-2) declaring the
/// card lookups, the only thing it widens — is held for an administrator, who sees each read and
/// what it shows; once approved it is the active version and the old one superseded. (The project
/// signing key is not available to tests, so both versions go through the directory source under
/// publisher `acme`; the activation rules for a package that already has an approved version are
/// the same.) `github` 2.0.0 -> 2.1.0 has hooks and is covered at the manifest level in
/// `aurora-registry` (`builtin_versions`).
#[tokio::test]
async fn the_shipped_indico_version_is_held_only_for_its_card_lookups_then_replaces_the_previous() {
    let root = env!("CARGO_MANIFEST_DIR");
    let load = |p: &str| {
        std::fs::read_to_string(format!("{root}/{p}"))
            .unwrap()
            .replace("publisher: aurora", "publisher: acme")
    };
    let previous = load("../../crates/aurora-registry/tests/fixtures/previous/indico-1.1.1.yaml");
    let shipped = load("../../plugins/builtin/indico/plugin.yaml");
    // The shipped package, whatever its patch release; a new major needs a new look here.
    let version = aurora_registry::Manifest::parse(&shipped, "9.9.9")
        .unwrap()
        .package
        .version;
    assert!(version.starts_with("1."), "{version}");
    let h = Harness::new().await;
    let a = setup(&h).await;
    let v1 = a.upload(&previous).await;
    assert_eq!(v1["status"], "pending_approval", "{v1}");
    let (s, b) = a.act(&v1["id"], "approve").await;
    assert_eq!(s, 200, "{b}");
    // (P5-APPSKILL-1) The shipped package carries its skills and operations file in the archive.
    let base = format!("{root}/../../plugins/builtin/indico");
    let files: Vec<(String, Vec<u8>)> = [
        "skills/indico/indico-find-and-book-room/SKILL.md",
        "skills/indico/indico-book-recurring-room/SKILL.md",
        "skills/indico/indico-meeting-prep/SKILL.md",
        "skills/indico/indico-search-talks-and-files/SKILL.md",
        "skills/indico/indico-category-events/SKILL.md",
        "skills/indico/indico-api-families/SKILL.md",
        "agent/indico/operations.json",
    ]
    .iter()
    .map(|f| {
        (
            (*f).to_owned(),
            std::fs::read(format!("{base}/{f}")).unwrap(),
        )
    })
    .collect();
    let refs: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(p, b)| (p.as_str(), b.as_slice()))
        .collect();
    let v2 = a.upload_with(&shipped, &refs).await;
    assert_eq!(v2["package_id"], "indico", "{v2}");
    assert_eq!(v2["version"], version, "{v2}");
    assert_eq!(v2["status"], "pending_approval", "{v2}");
    let widened = a.status(&v2["id"]).await["widenings"].clone();
    let widened = widened.as_array().unwrap();
    assert_eq!(widened.len(), 5, "{widened:?}");
    for w in widened {
        assert_eq!(w["kind"], "lookup", "{w}");
        assert!(
            w["detail"]
                .as_str()
                .unwrap()
                .contains("with the connection and shows"),
            "{w}"
        );
    }
    let (s, b) = a.act(&v2["id"], "approve").await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(a.status(&v2["id"]).await["status"], "active");
    assert_eq!(a.status(&v1["id"]).await["status"], "superseded");
}
