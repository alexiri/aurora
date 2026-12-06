//! (P6-GL2-2, docs/09 §3.4 Tools as capabilities) Refused paths, the near-miss rule, fallback
//! tools, `default: off`, `approval: always` and `answer_drop`, through the real pipeline: the
//! snapshot is what the registry compiles and every request goes through the proxy.

use super::*;

fn store_tools() -> Value {
    json!({"read": {"items": [
        {"id": "read_things", "name": "Read things", "description": "Things", "host": "127.0.0.1",
         "path": "/api/v4/things/**", "methods": ["GET"]},
        {"id": "other_reads", "name": "Other reads", "description": "Any other read", "host": "127.0.0.1",
         "path": "/api/v4/**", "methods": ["GET"], "default": "off", "fallback": true},
        {"id": "dropper", "name": "Dropper", "description": "Drops", "host": "127.0.0.1",
         "path": "/drop/**", "methods": ["GET"], "answer_drop": ["runners_token", "import_url"]}
    ]}, "write": {"items": [
        {"id": "merge", "name": "Merge", "description": "Merge a thing", "host": "127.0.0.1",
         "path": "/api/v4/things/*/merge", "methods": ["PUT"], "number_segments": [4]},
        {"id": "other_changes", "name": "Other changes", "description": "Any other change",
         "host": "127.0.0.1", "path": "/api/v4/**", "methods": ["POST", "PUT", "PATCH", "DELETE"],
         "approval": "always", "fallback": true}
    ]}})
}

fn store_snapshot() -> Value {
    let mut app = app_json("store", store_tools(), false);
    app["grants"] =
        json!({"custom_only": false, "block_untooled": true, "refuse_format_suffix": true});
    app["refuse"] = json!({"paths": [
        {"methods": ["POST", "PUT", "PATCH", "DELETE"], "path": "/api/v4/settings/**"},
        {"methods": ["POST"], "path": "/api/v4/tokens/*/revoke"}
    ]});
    app["approvals"] = json!({
        "merge": {"title": "Merge a thing", "fields": []},
        "other_changes": {"title": "A request with no description", "fields": [], "raw": true}
    });
    snapshot(
        vec![app],
        vec![host_json(
            "store",
            None,
            json!({"inject": [{"bearer": "{credentials.tok}"}]}),
        )],
    )
}

/// `targets`: how the workspace allows the connection (`{"tools": [...]}` or nothing).
async fn store(tools: Option<Vec<&'static str>>) -> Env {
    let (env, ..) = start(store_snapshot(), &[("c1", r#"{"tok":"T"}"#)], |w| {
        let c = conn(w, "store", "c1", None);
        let mut r = Rows::default();
        r.ws.default_action = "block".into();
        r.ws.derived.push((
            Uuid::now_v7(),
            json!({"name":"d1","enabled":true,"identities":[],"action":"allow",
                   "targets":[{"type":"connection","id":c.id,"tools":tools}]}),
        ));
        r.conns.push(c);
        r
    })
    .await;
    env
}

fn reason(r: &Reply) -> String {
    serde_json::from_str::<Value>(&r.body).map_or(String::new(), |v| {
        v["error"]["details"]["reason"]
            .as_str()
            .unwrap_or("")
            .to_owned()
    })
}

async fn decisions(env: &Env) -> Vec<(String, Option<String>, Option<String>)> {
    env.log.flush().await;
    env.rows
        .lock()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r.decision.to_string(),
                r.tool_id.clone(),
                r.route_id.clone(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_refused_path_is_refused_under_a_full_grant_in_every_spelling() {
    let env = store(None).await;
    for (method, path) in [
        ("POST", "/api/v4/settings/x"),
        ("DELETE", "/api/v4/settings"),
        ("POST", "/api/v4/tokens/3/revoke"),
        // The suffix taken off, an encoded dot, a number with a leading zero.
        ("POST", "/api/v4/tokens/3/revoke.json"),
        ("POST", "/api/v4/tokens/3/revoke%2Ejson"),
        ("POST", "/api/v4/tokens/007/revoke"),
        ("PUT", "/api/v4/settings/a.json"),
    ] {
        let r = send(&env, method, path, "", "{}").await;
        assert_eq!(r.status, 403, "{method} {path}: {}", r.body);
        assert_eq!(r.code(), "blocked_by_policy", "{method} {path}");
        assert_eq!(
            reason(&r),
            "app_path_refused",
            "{method} {path}: {}",
            r.body
        );
        // No id, section or decision number in what the agent reads.
        assert!(
            !r.body.contains("SEC-") && !r.body.contains("D-5"),
            "{}",
            r.body
        );
    }
    // The nearest requests it does not take go to the tools.
    let r = send(&env, "GET", "/api/v4/settings/x", "", "").await;
    assert_ne!(reason(&r), "app_path_refused", "{}", r.body);
    env.log.flush().await;
    let rows = env.rows.lock().unwrap().clone();
    assert!(
        rows.iter()
            .take(7)
            .all(|r| r.decision.as_str() == "app_path_refused")
    );
    // Nothing was injected for any of them.
    assert!(
        rows.iter()
            .take(7)
            .all(|r| r.injected == 0 && r.connection_id.is_none())
    );
}

#[tokio::test]
async fn a_near_miss_is_refused_in_words_and_never_reaches_a_fallback() {
    // Even a grant that names the fallback tools does not let a near miss through.
    let env = store(Some(vec![
        "merge",
        "other_changes",
        "other_reads",
        "read_things",
    ]))
    .await;
    for path in [
        "/api/v4/things/5/merge.json",
        "/api/v4/things/007/merge",
        "/api/v4/things/1%2E5/merge",
        "/api/v4/things/5/merge%2Ejson",
    ] {
        let r = send(&env, "PUT", path, "", "{}").await;
        assert_eq!(r.status, 403, "{path}: {}", r.body);
        assert_eq!(reason(&r), "app_untooled_blocked", "{path}: {}", r.body);
        let v: Value = serde_json::from_str(&r.body).unwrap();
        assert_eq!(
            v["error"]["details"]["near_route"], "Merge a thing",
            "{path}"
        );
        assert!(
            v["error"]["message"]
                .as_str()
                .unwrap()
                .contains("looks like an operation")
        );
        assert!(
            !r.body.contains("merge_merge"),
            "no route id in words: {}",
            r.body
        );
    }
    let d = decisions(&env).await;
    assert!(
        d.iter()
            .all(|(dec, tool, route)| dec == "app_untooled_blocked"
                && tool.is_none()
                // The log's route is the route the request took: a near miss took none.
                && route.is_none()),
        "{d:?}"
    );
}

#[tokio::test]
async fn a_fallback_read_is_off_unless_a_rule_names_it() {
    // A grant of the whole connection does not cover it.
    let env = store(None).await;
    let r = get(&env, "/api/v4/users", "").await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(reason(&r), "tool_default_off", "{}", r.body);
    // The named read next to it works under the same grant.
    assert_eq!(get(&env, "/api/v4/things/5", "").await.status, 200);
    let d = decisions(&env).await;
    assert_eq!(d[0].0, "tool_default_off");
    assert_eq!(d[0].1.as_deref(), Some("other_reads"));
    // A rule that names it turns it on.
    let env = store(Some(vec!["other_reads"])).await;
    let r = get(&env, "/api/v4/users", "").await;
    assert_eq!(r.status, 200, "{}", r.body);
}

#[tokio::test]
async fn a_fallback_change_always_asks_even_under_a_rule_that_names_it() {
    // Without a hold store a request that asks fails closed as the approval path.
    for tools in [None, Some(vec!["other_changes"])] {
        let env = store(tools).await;
        let r = send(&env, "POST", "/api/v4/projects", "", "{}").await;
        assert_eq!(r.code(), "approval_store_unavailable", "{}", r.body);
    }
    // A named change is not asked about when a rule allows it.
    let env = store(Some(vec!["merge"])).await;
    let r = send(&env, "PUT", "/api/v4/things/5/merge", "", "{}").await;
    assert_eq!(r.status, 200, "{}", r.body);
    let d = decisions(&env).await;
    assert_eq!(d[0].1.as_deref(), Some("merge"));
}

#[tokio::test]
async fn answer_drop_removes_the_names_for_every_caller_and_withholds_what_it_cannot_read() {
    let env = store(None).await;
    let r = get(&env, "/drop/ok", "").await;
    assert_eq!(r.status, 200, "{}", r.body);
    let v: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(v, json!({"id": 1, "p": {"k": [{"n": 2}]}}), "{}", r.body);
    assert!(
        !r.body.contains("RT") && !r.body.contains("pw@"),
        "{}",
        r.body
    );
    for path in ["/drop/dup", "/drop/html"] {
        let r = get(&env, path, "").await;
        assert_eq!(r.status, 502, "{path}: {}", r.body);
        assert_eq!(r.code(), "tool_response_unprojectable", "{path}");
        assert!(!r.body.contains("RT"), "{}", r.body);
    }
    // An error answer is withheld, as for a projection.
    let r = get(&env, "/drop/404", "").await;
    assert_eq!(r.code(), "tool_error_withheld", "{}", r.body);
}

/// A successful answer with nothing in it (a 204 after a DELETE) has nothing to drop: it reaches
/// the caller as it is, not as an error reported after the change happened.
#[tokio::test]
async fn answer_drop_passes_an_empty_answer_unchanged() {
    let env = store(None).await;
    let r = get(&env, "/drop/empty", "").await;
    assert_eq!(r.status, 204, "{}", r.body);
    assert!(r.body.is_empty(), "{}", r.body);
}
