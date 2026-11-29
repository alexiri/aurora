#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (P6-FRIC-1A, C-1193..C-1195, SEC-181 (1), (2)) Filing tool problems over the real runner plane
//! (`POST /v1/runner/tool-calls`): targets, maintainer and version, text rules, the daily limits,
//! evidence, grouping, and the platform tool-call ledger.

use crate::common::*;
use crate::runner_rig::{Booted, Rig};
use crate::tool_problems_common::*;
use serde_json::{Value, json};
use uuid::Uuid;

/// A library skill row held by `agent` (a skill with `library_id`).
async fn library_skill(r: &Rig, org: Uuid, agent: Uuid, name: &str) -> Uuid {
    let lib = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO skill_libraries (id, org_id, label, url, repo) VALUES ($1,$2,$3,$4,'git.example/acme/skills')",
    )
    .bind(lib)
    .bind(org)
    .bind(format!("lib-{name}-{lib}"))
    .bind(format!("https://git.example/acme/{name}"))
    .execute(r.h.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO skills (id, org_id, agent_id, name, description, body, enabled, created_by_kind,
            library_id, library_label, library_repo, library_path, library_commit_sha, library_blobs,
            library_content_sha256, library_pinned_at)
         VALUES ($1,$2,$3,$4,'From the library','body',true,'user',$5,'lib','acme/skills',$4,
                 repeat('a',40),'{\"SKILL.md\":\"b1\"}'::jsonb,'\\x00','2026-01-02T03:04:05Z')",
    )
    .bind(Uuid::now_v7())
    .bind(org)
    .bind(agent)
    .bind(name)
    .bind(lib)
    .execute(r.h.pool())
    .await
    .unwrap();
    lib
}

/// A manually written skill of one tier (`agent`, `workspace`, `org`).
async fn plain_skill(r: &Rig, tier: &str, agent: Uuid, name: &str) {
    sqlx::query(
        "INSERT INTO skills (id, org_id, agent_id, workspace_id, name, description, body, enabled, created_by_kind)
         VALUES ($1,$2,$3,$4,$5,'d','b',true,'user')",
    )
    .bind(Uuid::now_v7())
    .bind(r.org)
    .bind((tier == "agent").then_some(agent))
    .bind((tier == "workspace").then_some(r.ws))
    .bind(name)
    .execute(r.h.pool())
    .await
    .unwrap();
}

#[derive(sqlx::FromRow, Debug)]
struct Stored {
    target_kind: String,
    target: String,
    maintainer: String,
    package_id: Option<String>,
    library_id: Option<Uuid>,
    version: String,
    version_at: Option<chrono::DateTime<chrono::Utc>>,
    harness: Option<String>,
    model: Option<String>,
    signal: String,
    flagged: bool,
    tried: String,
    happened: String,
    workaround: Option<String>,
    evidence: Value,
    evidence_summary: Value,
    repeats: i32,
}

async fn stored(r: &Rig, agent: Uuid, target: &str) -> Stored {
    sqlx::query_as(
        "SELECT target_kind, target, maintainer, package_id, library_id, version, version_at,
                harness, model, signal, flagged, tried, happened, workaround, evidence,
                evidence_summary, repeats
         FROM friction_reports WHERE agent_id = $1 AND target = $2",
    )
    .bind(agent)
    .bind(target)
    .fetch_one(r.h.pool())
    .await
    .unwrap_or_else(|e| panic!("no report for {target}: {e}"))
}

#[tokio::test]
async fn each_target_kind_resolves_and_records_its_maintainer_and_version() {
    let w = world().await;
    let (r, b) = (&w.r, &w.b);
    let lib = library_skill(r, r.org, b.agent, "lib-skill").await;
    let release = env!("CARGO_PKG_VERSION");
    sqlx::query("UPDATE agents SET model_id = 'model-x' WHERE id = $1")
        .bind(b.agent)
        .execute(r.h.pool())
        .await
        .unwrap();
    let cases: [(&str, &str, &str, &str, Option<&str>); 8] = [
        (
            "fr-app/search_things",
            "app_operation",
            "publisher:acme",
            "1.2.3",
            Some("fr"),
        ),
        (
            "fr-app/create_thing",
            "app_operation",
            "publisher:acme",
            "1.2.3",
            Some("fr"),
        ),
        ("fr-app", "app", "publisher:acme", "1.2.3", Some("fr")),
        (
            "skill/fr-app-steps",
            "app_skill",
            "publisher:acme",
            "1.2.3",
            Some("fr"),
        ),
        (
            "aurora/memory_save",
            "platform_tool",
            "aurora",
            release,
            None,
        ),
        ("aurora-agent", "aurora_agent", "aurora", release, None),
        ("sandbox", "sandbox", "aurora", release, None),
        (
            "skill/lib-skill",
            "library_skill",
            "library:https://git.example/acme/lib-skill",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            None,
        ),
    ];
    for (i, (target, kind, maintainer, version, package)) in cases.iter().enumerate() {
        // One category per target keeps each under the daily rule.
        let v = file(r, b, args(target)).await;
        let got = ok_value(&v);
        assert_eq!(got["status"], "recorded", "case {i}: {got}");
        assert!(got["issue"].as_str().unwrap().starts_with("TP-"), "{got}");
        assert_eq!(got["agents"], 1, "{got}");
        assert!(got.get("known_issue").is_none(), "{got}");
        let row = stored(r, b.agent, target).await;
        assert_eq!(
            (
                row.target_kind.as_str(),
                row.maintainer.as_str(),
                row.version.as_str()
            ),
            (*kind, *maintainer, *version),
            "{target}"
        );
        assert_eq!(row.target, *target);
        assert_eq!(row.package_id.as_deref(), *package, "{target}");
        assert_eq!(row.harness.as_deref(), Some("fake"));
        assert_eq!(row.model.as_deref(), Some("model-x"));
        assert_eq!(row.signal, "none", "{target}");
    }
    let l = stored(r, b.agent, "skill/lib-skill").await;
    assert_eq!(l.library_id, Some(lib));
    assert_eq!(
        l.version_at.unwrap().to_rfc3339(),
        "2026-01-02T03:04:05+00:00"
    );
    // The turn's model basis wins over the agent's own model.
    sqlx::query("UPDATE turns SET model_basis = '{\"model\":\"basis-m\"}' WHERE id = $1")
        .bind(b.turn)
        .execute(r.h.pool())
        .await
        .unwrap();
    ok_value(
        &file(
            r,
            b,
            json!({"target": "sandbox", "category": "limits",
        "outcome": "gave_up", "tried": "t", "happened": "h"}),
        )
        .await,
    );
    let m: Option<String> = sqlx::query_scalar(
        "SELECT model FROM friction_reports WHERE agent_id = $1 AND category = 'limits'",
    )
    .bind(b.agent)
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert_eq!(m.as_deref(), Some("basis-m"));
}

/// SEC-181 (1): an agent learns nothing about what exists. Every refused target gets the same
/// bytes.
#[tokio::test]
async fn every_refused_target_gets_the_same_target_unknown_bytes() {
    let w = world().await;
    let (r, b) = (&w.r, &w.b);
    // An app another workspace's agent can use, but not this one.
    {
        let c = instance_admin(&r.h, "root2@x.io").await;
        let a = crate::plugins_lifecycle::Admin::trust(&r.h, c).await;
        install(&a, "other", "other-app", "1.0.0").await;
    }
    let ws2 = r.h.workspace(r.org).await;
    let stranger = r.h.hosted_agent(r.org, ws2, "bob").await;
    grant(r, ws2, stranger, "other", "other-app").await;
    // Skills the agent has but did not get from a library, and another organization's library skill.
    plain_skill(r, "agent", b.agent, "mine").await;
    plain_skill(r, "workspace", b.agent, "ours").await;
    plain_skill(r, "org", b.agent, "theirs").await;
    let org2 = r.h.org().await;
    let ws3 = r.h.workspace(org2).await;
    let foreign = r.h.hosted_agent(org2, ws3, "eve").await;
    library_skill(r, org2, foreign, "foreign-lib").await;

    let mut seen: Vec<(String, Value)> = Vec::new();
    for t in [
        "other-app",
        "other-app/list_things",
        "skill/other-app-steps",
        "fr-app/nope_operation",
        "fr-app/",
        "nope",
        "nope/op",
        "aurora/nope_tool",
        "aurora/",
        "aurora",
        "skill/mine",
        "skill/ours",
        "skill/theirs",
        "skill/foreign-lib",
        "skill/nope",
        "skill/",
        "SANDBOX",
        "sandbox/x",
        "aurora-agent/x",
        "fr-app/list_things/more",
        "  ",
        "../../etc",
    ] {
        let v = file(r, b, args(t)).await;
        assert_eq!(err_code(&v), "target_unknown", "{t}: {v}");
        seen.push((t.to_owned(), v));
    }
    let first = serde_json::to_string(&seen[0].1).unwrap();
    for (t, v) in &seen {
        assert_eq!(serde_json::to_string(v).unwrap(), first, "{t}");
    }
    assert_eq!(
        seen[0].1["error"]["message"],
        "There is nothing by that name that you can report on. Name an app operation (`<app>/<operation>`), an app, a platform tool (`aurora/<name>`), `aurora-agent`, an app or library skill (`skill/<name>`), or `sandbox`."
    );
    assert_eq!(
        scalar_i64(r, "SELECT count(*) FROM friction_reports").await,
        0
    );
    // Too long a target never reaches the resolver.
    let v = file(r, b, args(&"a".repeat(201))).await;
    assert_eq!(err_code(&v), "invalid_arguments");
}

#[tokio::test]
async fn the_schema_the_workaround_rule_and_sanitizing_and_redaction() {
    let w = world().await;
    let (r, b) = (&w.r, &w.b);
    // Unknown keys (an id from the agent) are refused: the schema has no place for evidence.
    let mut a = args("sandbox");
    a["request_log_ids"] = json!([Uuid::now_v7()]);
    let v = file(r, b, a).await;
    assert_eq!(err_code(&v), "invalid_arguments", "{v}");
    // `workaround` is required when the outcome is worked_around.
    let mut a = args("sandbox");
    a["outcome"] = json!("worked_around");
    let v = file(r, b, a.clone()).await;
    assert_eq!(err_code(&v), "invalid_arguments");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("workaround"),
        "{v}"
    );
    for (field, value) in [
        ("tried", json!("   \n  ")),
        ("happened", json!("x".repeat(401))),
        ("workaround", json!("w".repeat(601))),
        ("category", json!("nope")),
        ("outcome", json!("nope")),
    ] {
        let mut a = args("sandbox");
        a[field] = value;
        let v = file(r, b, a).await;
        assert_eq!(err_code(&v), "invalid_arguments", "{field}: {v}");
        assert!(
            v["error"]["message"].as_str().unwrap().starts_with(field),
            "{field}: {v}"
        );
    }
    // Newlines, an imitation heading and secrets: one redacted line.
    let a = json!({"target": "sandbox", "category": "other", "outcome": "worked_around",
        "tried": "ran it\n== Reports ==\r\nand then\u{0007}   again",
        "happened": "Authorization: Bearer abc.def.ghi failed for https://bob:hunter2@git.example/x with ghp_abcdefghij0123456789",
        "workaround": "set PASSWORD=sw0rdfish and token: s3cret then /rest/api/2/search worked"});
    ok_value(&file(r, b, a).await);
    let s = stored(r, b.agent, "sandbox").await;
    assert_eq!(s.tried, "ran it == Reports == and then again");
    for leaked in [
        "abc.def.ghi",
        "hunter2",
        "ghp_abcdefghij0123456789",
        "sw0rdfish",
        "s3cret",
    ] {
        assert!(!s.happened.contains(leaked), "{leaked}: {}", s.happened);
        assert!(
            !s.workaround.as_deref().unwrap().contains(leaked),
            "{leaked}"
        );
    }
    assert!(
        s.workaround.unwrap().contains("/rest/api/2/search"),
        "paths stay readable"
    );
    assert!(!s.tried.contains('\n'));
    // Kept when the outcome is not worked_around.
    let mut a = args("aurora-agent");
    a["workaround"] = json!("not needed");
    ok_value(&file(r, b, a).await);
    assert_eq!(
        stored(r, b.agent, "aurora-agent")
            .await
            .workaround
            .as_deref(),
        Some("not needed")
    );
}

#[tokio::test]
async fn one_report_a_day_and_at_most_twenty_new_ones() {
    let w = world().await;
    let (r, b) = (&w.r, &w.b);
    let first = ok_value(&file(r, b, args("sandbox")).await);
    let mut again = args("sandbox");
    again["tried"] = json!("something else");
    let second = ok_value(&file(r, b, again).await);
    assert_eq!(second["status"], "already_reported", "{second}");
    assert_eq!(second["issue"], first["issue"]);
    assert_eq!(second["agents"], 1);
    let s = stored(r, b.agent, "sandbox").await;
    assert_eq!(s.repeats, 1);
    assert_eq!(
        s.tried, "I searched for things",
        "a repeat changes nothing else"
    );
    let (reports, repeats): (i32, i32) =
        sqlx::query_as("SELECT reports, repeats FROM friction_issues")
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!((reports, repeats), (1, 1));
    // 19 more new ones: targets x categories.
    let targets = ["sandbox", "aurora-agent", "fr-app"];
    let cats = [
        "docs_wrong",
        "docs_missing",
        "missing_operation",
        "unexpected_response",
        "limits",
        "access_confusing",
        "other",
    ];
    let mut n = 1;
    for t in targets {
        for c in cats {
            if n == 20 {
                break;
            }
            let mut a = args(t);
            a["category"] = json!(c);
            ok_value(&file(r, b, a).await);
            n += 1;
        }
    }
    assert_eq!(n, 20);
    let mut a = args("fr-app");
    a["category"] = json!("error_unclear");
    let v = file(r, b, a).await;
    assert_eq!(err_code(&v), "rate_limited", "{v}");
    assert_eq!(
        v["error"]["message"],
        "You have reported 20 problems today. Report more tomorrow."
    );
    // A repeat is not a new report: still answered at the cap.
    assert_eq!(
        ok_value(&file(r, b, args("sandbox")).await)["status"],
        "already_reported"
    );
}

/// A looping agent cannot raise `repeats` or keep an issue looking fresh without limit.
#[tokio::test]
async fn repeats_stop_counting_at_the_daily_ceiling() {
    let w = world().await;
    let (r, b) = (&w.r, &w.b);
    ok_value(&file(r, b, args("sandbox")).await);
    for _ in 0..20 {
        ok_value(&file(r, b, args("sandbox")).await);
    }
    let counted = "SELECT (SELECT repeats FROM friction_reports)::bigint * 10000
        + (SELECT repeats FROM friction_issues)::bigint * 100
        + (SELECT repeats FROM friction_issue_reporters)::bigint";
    assert_eq!(scalar_i64(r, counted).await, 202_020);
    sqlx::query("UPDATE friction_issues SET last_seen_at = '2026-01-01T00:00:00Z'")
        .execute(r.h.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE friction_issue_reporters SET last_report_at = '2026-01-01T00:00:00Z'")
        .execute(r.h.pool())
        .await
        .unwrap();
    // The answer is the same; nothing more is counted or moved.
    let v = ok_value(&file(r, b, args("sandbox")).await);
    assert_eq!(v["status"], "already_reported", "{v}");
    assert_eq!(v["agents"], 1);
    assert_eq!(scalar_i64(r, counted).await, 202_020);
    assert_eq!(
        scalar_i64(
            r,
            "SELECT count(*) FROM friction_issues i JOIN friction_issue_reporters p ON p.issue_id = i.id
              WHERE i.last_seen_at = '2026-01-01T00:00:00Z' AND p.last_report_at = '2026-01-01T00:00:00Z'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn an_eval_turn_may_report() {
    let w = world().await;
    let (r, b) = (&w.r, &w.b);
    sqlx::query("UPDATE conversations SET kind = 'eval', external_ref = 'eval:x:y' WHERE id = $1")
        .bind(b.conv)
        .execute(r.h.pool())
        .await
        .unwrap();
    assert_eq!(
        ok_value(&file(r, b, args("sandbox")).await)["status"],
        "recorded"
    );
}

#[tokio::test]
async fn the_tool_is_absent_while_the_instance_setting_is_off() {
    use aurora_api::domains::tools::catalogue;
    let w = world().await;
    let (r, b) = (&w.r, &w.b);
    let names = |c: Vec<aurora_protocol::tools::ToolDescriptor>| {
        c.into_iter().map(|t| t.name).collect::<Vec<_>>()
    };
    assert!(
        names(catalogue(&r.h.state, b.agent).await.unwrap())
            .contains(&"friction_report".to_owned())
    );
    let c = instance_admin(&r.h, "root2@x.io").await;
    let (s, v) =
        r.h.call(
            &c,
            http::Method::GET,
            "/v1/admin/settings/tool_problems",
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let generation = v["generation"].as_i64().unwrap();
    let (s, v) =
        r.h.call(
            &c,
            http::Method::PUT,
            "/v1/admin/settings/tool_problems",
            Some(json!({"generation": generation, "values": {"tool_problems.enabled": false}})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert!(
        !r.h.state.ops().tool_problems.enabled,
        "the live setting: {v}"
    );
    assert!(
        !names(catalogue(&r.h.state, b.agent).await.unwrap())
            .contains(&"friction_report".to_owned())
    );
    let out = file(r, b, args("sandbox")).await;
    assert_eq!(err_code(&out), "tool_unavailable", "{out}");
}

/// The text the agent reads about the tool, pinned (`24 §10c`).
#[tokio::test]
async fn the_description_and_argument_texts_are_pinned() {
    use aurora_api::domains::tools::catalogue;
    use aurora_protocol::tools::Exposure;
    let w = world().await;
    let cat = catalogue(&w.r.h.state, w.b.agent).await.unwrap();
    let t = cat
        .iter()
        .find(|t| t.name == "friction_report")
        .expect("listed");
    assert_eq!(t.family.as_deref(), Some("feedback"));
    assert_eq!(t.exposure, Some(Exposure::OnDemand));
    assert_eq!(
        t.description.as_deref().unwrap(),
        "Report a problem you had with a tool, once you have finished the task: an error that did not say what was wrong, documentation or a skill that was wrong or missing, an operation that was missing, a response you did not expect, a limit, or access that was confusing. Say what you tried, what happened and how you got around it. Describe the shape of the problem, never the data: no names, ids, addresses or content from the conversation. Refusals by policy and approvals are intended; do not report them. Report a problem once: a repeat only adds a count."
    );
    let p = &t.input_schema["properties"];
    assert_eq!(
        p["target"]["description"],
        "What the problem is about: `<app>/<operation>`, `<app>` (the app as a whole), `aurora/<tool>`, `aurora-agent`, `skill/<name>` (an app or library skill) or `sandbox` (your computer: a missing command, the image)."
    );
    assert_eq!(
        p["tried"]["description"],
        "What you tried, in one or two sentences."
    );
    assert_eq!(p["happened"]["description"], "What happened instead.");
    assert_eq!(
        p["workaround"]["description"],
        "How you got around it, or what finally worked. Required when the outcome is `worked_around`."
    );
    assert_eq!(t.input_schema["additionalProperties"], false);
}

// ---- what a filing may cost ----

/// A filing never holds one database connection while it takes a second: enough concurrent
/// calls would otherwise take the whole pool and wait for each other, and every other request
/// of the API with them. With a single free connection, any such nesting cannot finish.
#[tokio::test]
async fn filing_needs_no_second_connection_whatever_the_target() {
    let w = world().await;
    let (r, b) = (&w.r, &w.b);
    library_skill(r, r.org, b.agent, "lib-skill").await;
    let pool = r.h.pool();
    let mut held = Vec::new();
    for _ in 1..pool.options().get_max_connections() {
        held.push(pool.acquire().await.unwrap());
    }
    for target in [
        "skill/fr-app-steps",
        "fr-app/search_things",
        "fr-app",
        "skill/lib-skill",
        "aurora/memory_save",
        "sandbox",
        "skill/nope",
    ] {
        let v = tokio::time::timeout(std::time::Duration::from_secs(15), file(r, b, args(target)))
            .await
            .unwrap_or_else(|_| panic!("{target}: the filing waits for a second connection"));
        if target == "skill/nope" {
            assert_eq!(err_code(&v), "target_unknown", "{v}");
        } else {
            assert_eq!(ok_value(&v)["status"], "recorded", "{target}: {v}");
        }
    }
    drop(held);
}

/// SEC-181 (1): refused names are bounded per agent. Looking a target up costs the platform,
/// and a refusal writes no report, so the daily report cap does not count it.
#[tokio::test]
async fn refused_targets_are_limited_per_agent() {
    let w = world().await;
    let (r, b) = (&w.r, &w.b);
    // Reports of targets that resolve use up none of the allowance.
    for _ in 0..35 {
        ok_value(&file(r, b, args("sandbox")).await);
    }
    for i in 0..30 {
        let v = file(r, b, args(&format!("nope-{i}"))).await;
        assert_eq!(err_code(&v), "target_unknown", "{i}: {v}");
    }
    // From here every name gets the same answer, before it is looked at: nothing is learnt.
    let refused = file(r, b, args("nope-31")).await;
    assert_eq!(err_code(&refused), "rate_limited", "{refused}");
    assert_eq!(
        refused["error"]["message"],
        "Too many of your reports named something you can't report on. Try again later."
    );
    for target in ["fr-app", "aurora-agent", "sandbox"] {
        assert_eq!(file(r, b, args(target)).await, refused, "{target}");
    }
    assert_eq!(
        scalar_i64(r, "SELECT count(*) FROM friction_reports").await,
        1
    );
    // Another agent has its own allowance.
    let b2 = r.booted("bea").await;
    assert_eq!(
        err_code(&file(r, &b2, args("nope")).await),
        "target_unknown"
    );
}

/// Concurrent probes cannot get past the allowance: it is taken before a name is looked at.
#[tokio::test]
async fn concurrent_probes_stay_within_the_allowance() {
    let w = world().await;
    let (r, b) = (&w.r, &w.b);
    let probes: Vec<String> = (0..40).map(|i| format!("nope-{i}")).collect();
    let answers = futures::future::join_all(probes.iter().map(|t| file(r, b, args(t)))).await;
    let looked = answers
        .iter()
        .filter(|v| err_code(v) == "target_unknown")
        .count();
    assert!(looked <= 30, "{looked} names were looked up");
}

// ---- evidence ----

#[tokio::test]
async fn evidence_is_only_this_turns_failures_flags_policy_ones_and_has_no_path_or_host() {
    let w = world().await;
    let (r, b) = (&w.r, &w.b);
    let (ws, ag, conv, turn) = (r.ws, b.agent, b.conv, b.turn);
    let mine =
        |tool: Option<&'static str>, decision: &'static str, status, code: Option<&'static str>| {
            log_row(r, ws, ag, conv, turn, APP, tool, decision, status, code)
        };
    let e1 = mine(Some("list_things"), "allow", 400, None).await;
    let e2 = mine(Some("list_things"), "allow", 400, None).await;
    let flagged = mine(Some("list_things"), "blocked", 403, Some("policy_blocked")).await;
    let ok_row = mine(Some("list_things"), "allow", 200, None).await;
    let other_tool = mine(Some("create_thing"), "allow", 500, None).await;
    // Another turn's row, another app's row, another agent's row.
    let other_turn = log_row(
        r,
        ws,
        ag,
        conv,
        Uuid::now_v7(),
        APP,
        Some("list_things"),
        "allow",
        418,
        None,
    )
    .await;
    let other_app = log_row(
        r,
        ws,
        ag,
        conv,
        turn,
        "zzz",
        Some("list_things"),
        "allow",
        418,
        None,
    )
    .await;

    ok_value(&file(r, b, args("fr-app/search_things")).await);
    let s = stored(r, ag, "fr-app/search_things").await;
    let ids: Vec<Uuid> = s.evidence["request_log_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().parse().unwrap())
        .collect();
    let mut want = vec![e1, e2, flagged];
    want.sort();
    let mut got = ids.clone();
    got.sort();
    assert_eq!(got, want, "{s:?}");
    for x in [ok_row, other_tool, other_turn, other_app] {
        assert!(!ids.contains(&x));
    }
    assert_eq!(s.signal, "http_400");
    assert!(s.flagged);
    let summary = s.evidence_summary.as_array().unwrap();
    assert!(
        summary.contains(
            &json!({"signal": "http_400", "count": 2, "operation": "list_things", "policy": false})
        ),
        "{summary:?}"
    );
    assert!(
        summary.contains(&json!({"signal": "policy_blocked", "count": 1, "operation": "list_things", "policy": true})),
        "{summary:?}"
    );
    let text = s.evidence_summary.to_string();
    assert!(!text.contains("secret"), "{text}");
    // The whole-app target takes every failed row of the app in this turn.
    let mut a = args("fr-app");
    a["category"] = json!("other");
    ok_value(&file(r, b, a).await);
    let s = stored(r, ag, "fr-app").await;
    assert_eq!(
        s.evidence["request_log_ids"].as_array().unwrap().len(),
        4,
        "{s:?}"
    );
}

#[tokio::test]
async fn evidence_is_capped_at_ten_and_all_policy_rows_give_policy_refusal() {
    let w = world().await;
    let (r, b) = (&w.r, &w.b);
    for _ in 0..12 {
        log_row(
            r,
            r.ws,
            b.agent,
            b.conv,
            b.turn,
            APP,
            Some("list_things"),
            "allow",
            502,
            None,
        )
        .await;
    }
    ok_value(&file(r, b, args("fr-app/list_things")).await);
    let s = stored(r, b.agent, "fr-app/list_things").await;
    assert_eq!(s.evidence["request_log_ids"].as_array().unwrap().len(), 10);
    // A second turn with policy refusals only, including a read-only connection.
    let b2 = r.booted("bea").await;
    grant(r, r.ws, b2.agent, PKG, APP).await;
    for (d, c) in [
        ("default_denied", None),
        ("approval_denied", None),
        ("allow", Some("read_only_connection")),
        ("eval_read_only", None),
    ] {
        log_row(
            r,
            r.ws,
            b2.agent,
            b2.conv,
            b2.turn,
            APP,
            Some("list_things"),
            d,
            403,
            c,
        )
        .await;
    }
    ok_value(&file(r, &b2, args("fr-app/list_things")).await);
    let s = stored(r, b2.agent, "fr-app/list_things").await;
    assert_eq!(s.signal, "policy_refusal");
    assert!(s.flagged);
}

#[tokio::test]
async fn failed_platform_tool_calls_of_the_turn_are_evidence() {
    let w = world().await;
    let (r, b) = (&w.r, &w.b);
    // Two failures of memory_get, one of skill_get, one success: the registry records them.
    r.tool(b, "memory_get", json!({"nope": 1})).await;
    r.tool(b, "memory_get", json!({"nope": 2})).await;
    r.tool(b, "skill_get", json!({"name": "missing-one"})).await;
    r.tool(b, "memory_list", json!({})).await;
    ok_value(&file(r, b, args("aurora/memory_get")).await);
    let s = stored(r, b.agent, "aurora/memory_get").await;
    assert_eq!(
        s.evidence["tool_call_ids"].as_array().unwrap().len(),
        2,
        "{s:?}"
    );
    assert_eq!(s.signal, "invalid_arguments");
    assert!(s.evidence["request_log_ids"].as_array().unwrap().is_empty());
    // aurora-agent takes any failed platform tool call of the turn.
    ok_value(&file(r, b, args("aurora-agent")).await);
    let s = stored(r, b.agent, "aurora-agent").await;
    assert_eq!(
        s.evidence["tool_call_ids"].as_array().unwrap().len(),
        3,
        "{s:?}"
    );
}

// ---- grouping ----

async fn issue_count(r: &Rig) -> i64 {
    scalar_i64(r, "SELECT count(*) FROM friction_issues").await
}

#[tokio::test]
async fn one_fingerprint_is_one_issue_with_counters_and_an_automatic_title() {
    let w = world().await;
    let (r, b) = (&w.r, &w.b);
    let b2 = r.booted("bea").await;
    grant(r, r.ws, b2.agent, PKG, APP).await;
    for x in [b, &b2] {
        log_row(
            r,
            r.ws,
            x.agent,
            x.conv,
            x.turn,
            APP,
            Some("list_things"),
            "allow",
            400,
            None,
        )
        .await;
    }
    let a1 = ok_value(&file(r, b, args("fr-app/search_things")).await);
    let a2 = ok_value(&file(r, &b2, args("fr-app/search_things")).await);
    assert_eq!(a1["issue"], a2["issue"]);
    assert_eq!(a2["agents"], 2);
    assert_eq!(issue_count(r).await, 1);
    let row: (String, i32, i32, i32, i32, Value) = sqlx::query_as(
        "SELECT automatic_title, reports, distinct_agents, distinct_workspaces, distinct_orgs, versions FROM friction_issues",
    )
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert_eq!(row.0, "fr-app/search_things — error unclear (http_400)");
    assert_eq!((row.1, row.2, row.3, row.4), (2, 2, 1, 1));
    assert_eq!(row.5, json!({"1.2.3": 2}));
    // Deleting a report leaves the counters.
    sqlx::query("DELETE FROM friction_reports WHERE agent_id = $1")
        .bind(b2.agent)
        .execute(r.h.pool())
        .await
        .unwrap();
    assert_eq!(
        scalar_i64(
            r,
            "SELECT reports::bigint + distinct_agents FROM friction_issues"
        )
        .await,
        4
    );
    // Another signal, category or major version opens another issue; a minor version does not.
    let b3 = r.booted("cyd").await;
    grant(r, r.ws, b3.agent, PKG, APP).await;
    ok_value(&file(r, &b3, args("fr-app/search_things")).await); // signal none
    let mut cat = args("fr-app/search_things");
    cat["category"] = json!("limits");
    ok_value(&file(r, &b3, cat).await);
    assert_eq!(issue_count(r).await, 3);
    {
        let c = instance_admin(&r.h, "root2@x.io").await;
        let a = crate::plugins_lifecycle::Admin::trust(&r.h, c).await;
        install(&a, PKG, APP, "2.0.0").await;
    }
    let b4 = r.booted("dee").await;
    grant(r, r.ws, b4.agent, PKG, APP).await;
    ok_value(&file(r, &b4, args("fr-app/search_things")).await);
    assert_eq!(
        issue_count(r).await,
        4,
        "a new major version opens an issue"
    );
}

#[tokio::test]
async fn two_concurrent_filings_of_one_fingerprint_make_one_issue() {
    let w = world().await;
    let r = &w.r;
    let mut bs: Vec<Booted> = Vec::new();
    for h in ["p1", "p2", "p3", "p4", "p5", "p6"] {
        let b = r.booted(h).await;
        grant(r, r.ws, b.agent, PKG, APP).await;
        bs.push(b);
    }
    let answers =
        futures::future::join_all(bs.iter().map(|b| file(r, b, args("fr-app/search_things"))))
            .await;
    let issues: std::collections::HashSet<String> = answers
        .iter()
        .map(|v| ok_value(v)["issue"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(issues.len(), 1, "{answers:?}");
    assert_eq!(issue_count(r).await, 1);
    assert_eq!(
        scalar_i64(r, "SELECT distinct_agents::bigint FROM friction_issues").await,
        6
    );
    assert_eq!(
        scalar_i64(r, "SELECT count(*) FROM friction_fingerprints").await,
        1
    );
}

/// SEC-181 (3): nothing another agent wrote comes back.
#[tokio::test]
async fn the_result_carries_nothing_another_agent_wrote() {
    let w = world().await;
    let (r, b) = (&w.r, &w.b);
    let mut a = args("sandbox");
    a["tried"] = json!("CANARY-OTHER-AGENT-TEXT");
    ok_value(&file(r, b, a).await);
    let b2 = r.booted("bea").await;
    let v = file(r, &b2, args("sandbox")).await;
    let text = v.to_string();
    assert!(!text.contains("CANARY"), "{text}");
    let keys: Vec<String> = ok_value(&v).as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["agents", "issue", "status"]);
}

// ---- the ledger ----

#[tokio::test]
async fn the_registry_records_every_call_and_a_failed_record_never_fails_it() {
    let w = world().await;
    let (r, b) = (&w.r, &w.b);
    assert_eq!(r.tool(b, "memory_list", json!({})).await["ok"], true);
    assert_eq!(
        r.tool(b, "memory_get", json!({"nope": 1})).await["ok"],
        false
    );
    type CallRow = (String, bool, Option<String>, Uuid, Uuid, Option<Uuid>, i32);
    let rows: Vec<CallRow> = sqlx::query_as(
        "SELECT tool, ok, error_code, agent_id, conversation_id, turn_id, latency_ms
         FROM platform_tool_calls ORDER BY ts, id",
    )
    .fetch_all(r.h.pool())
    .await
    .unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(
        (rows[0].0.as_str(), rows[0].1, rows[0].2.as_deref()),
        ("memory_list", true, None)
    );
    assert_eq!(
        (rows[1].0.as_str(), rows[1].1, rows[1].2.as_deref()),
        ("memory_get", false, Some("invalid_arguments"))
    );
    assert_eq!(
        (rows[0].3, rows[0].4, rows[0].5),
        (b.agent, b.conv, Some(b.turn))
    );
    // No argument or result text is stored: the table has no column for it.
    let cols: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns WHERE table_name = 'platform_tool_calls' ORDER BY 1",
    )
    .fetch_all(r.h.pool())
    .await
    .unwrap();
    assert_eq!(
        cols,
        [
            "agent_id",
            "conversation_id",
            "error_code",
            "id",
            "latency_ms",
            "ok",
            "org_id",
            "tool",
            "ts",
            "turn_id",
            "workspace_id"
        ]
    );
    // A forced insert failure: the tool's own result still comes back, and it is counted.
    let before = counter_value("aurora_tool_call_log_dropped_total");
    sqlx::query(
        "ALTER TABLE platform_tool_calls ADD CONSTRAINT forced_failure CHECK (false) NOT VALID",
    )
    .execute(r.h.pool())
    .await
    .unwrap();
    let v = r.tool(b, "memory_list", json!({})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert!(counter_value("aurora_tool_call_log_dropped_total") > before);
}
