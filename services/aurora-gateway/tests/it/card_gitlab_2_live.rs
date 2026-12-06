#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (P6-GL2-5, D-519(i)) The checks of `docs/26-gitlab-connector.md` §To check on a real GitLab
//! CE, for the GitLab app 2.0.0: the real gateway, the shipped package, a throwaway GitLab CE
//! server (never one anyone uses: it creates accounts, groups and projects). Not a CI job.
//! What GitLab answered is recorded in `docs/tasks/P6-GL2-5.md` (Completion report).
//!
//! ```sh
//! AURORA_GITLAB_CE_URL=http://127.0.0.1:4635 AURORA_GITLAB_CE_ADMIN_TOKEN=… \
//!   scripts/dev/test.sh <lane> rust -p aurora-gateway gitlab2_ce --run-ignored only --no-capture
//! ```
//!
//! Items 3 (every family's GETs, no secret in any answer), 6 (pushes of every kind) and 8 (the
//! import) are run with `curl`, `git` and the import command against the same server; the
//! tests here are the ones that go through the gateway.

use crate::card_gitlab_shapes_live::{Shop, approved, send, shop};
use reqwest::Method;
use serde_json::{Value, json};

/// The shop once GitLab has worked out the new members' access to the project (it does that in
/// the background, so the first requests of a new member answer 404 for a while).
async fn ready() -> Shop {
    let s = shop().await;
    for token in [&s.nm, &s.ann] {
        let mut up = false;
        for _ in 0..60 {
            let (status, _) = s.direct(token, Method::GET, &s.p(""), None).await;
            if status == 200 {
                up = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        assert!(up, "the member never got access to the project");
    }
    s
}

fn code(body: &str) -> String {
    serde_json::from_str::<Value>(body).map_or(String::new(), |v| {
        v["error"]["details"]["reason"]
            .as_str()
            .or_else(|| v["error"]["code"].as_str())
            .unwrap_or("")
            .to_owned()
    })
}

/// (1) As a Maintainer, GitLab answers a project, the lists of projects and a group with
/// `runners_token`; the gateway never lets it through.
#[tokio::test]
#[ignore = "needs a throwaway GitLab CE server (AURORA_GITLAB_CE_URL)"]
async fn gitlab2_ce_1_runners_token_reaches_nobody_through_the_gateway() {
    let s = ready().await;
    let gw = s.full().await;
    for path in [
        s.api(""),
        "/api/v4/projects?membership=true".to_owned(),
        "/api/v4/projects".to_owned(),
    ] {
        let direct = s
            .direct(
                &s.nm,
                Method::GET,
                path.strip_prefix("/api/v4").unwrap(),
                None,
            )
            .await;
        assert_eq!(direct.0, 200, "{path}: {}", direct.1);
        assert!(
            direct.1.contains("runners_token"),
            "{path}: GitLab no longer answers a Maintainer with it"
        );
        let (status, body) = send(&gw, "GET", &path, None).await;
        assert_eq!(status, 200, "{path}: {body}");
        assert!(!body.contains("runners_token"), "{path}: {body}");
        assert!(!body.contains("import_url"), "{path}: {body}");
    }
}

/// (2) Every spelling of a refused path: refused where it is the same endpoint (a trailing
/// slash, `.json`, a double slash, `%2E`); where GitLab answers 404 for it (upper case, `/-/`)
/// the request reaches only a fallback, which is off or asks, and nothing is read.
#[tokio::test]
#[ignore = "needs a throwaway GitLab CE server (AURORA_GITLAB_CE_URL)"]
async fn gitlab2_ce_2_refused_paths_in_every_spelling() {
    let s = ready().await;
    s.g.post(
        &s.ann,
        &s.p("/variables"),
        json!({"key": "SECRETK", "value": "secretvalue1"}),
    )
    .await;
    let gw = s.full().await;
    for tail in [
        "variables",
        "hooks",
        "triggers",
        "pipeline_schedules",
        "access_tokens",
    ] {
        for spelling in [
            format!("{tail}/"),
            format!("{tail}.json"),
            format!("/{tail}"),
            format!("{tail}/%2E"),
        ] {
            let path = format!("/api/v4/projects/{}/{spelling}", s.project);
            let (status, body) = send(&gw, "GET", &path, None).await;
            // An encoded dot is refused as an ambiguous path (400) before any rule is asked.
            let expected = if spelling.ends_with("%2E") { 400 } else { 403 };
            assert_eq!(status, expected, "{path}: {body}");
            assert!(!body.contains("secretvalue1"), "{path}");
        }
        // GitLab itself serves these spellings (recorded in the report); through the gateway
        // they are the same refusal as the plain one.
        if tail == "variables" {
            for spelling in ["variables/", "variables.json"] {
                let (status, _) = s
                    .direct(&s.ann, Method::GET, &s.p(&format!("/{spelling}")), None)
                    .await;
                assert_eq!(status, 200, "{spelling}: GitLab serves it");
            }
        }
        // GitLab answers 404 for upper case and the `/-/` form: nothing is read through the
        // fallback either.
        for path in [
            format!("/api/v4/projects/{}/-/{tail}", s.project),
            format!("/api/v4/projects/{}/{}", s.project, tail.to_uppercase()),
        ] {
            let (direct, _) = s
                .direct(
                    &s.ann,
                    Method::GET,
                    path.strip_prefix("/api/v4").unwrap(),
                    None,
                )
                .await;
            assert_eq!(direct, 404, "{path}: GitLab answers 404");
            let (status, body) = send(&gw, "GET", &path, None).await;
            assert_ne!(status, 200, "{path}: {body}");
            assert!(!body.contains("secretvalue1"), "{path}");
        }
    }
    // The Grape routes `/-/search` do exist on a project.
    let (status, body) = send(
        &gw,
        "GET",
        &s.api("/-/search?scope=blobs&search=widgets"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
}

async fn tree_count(s: &Shop, gw: &crate::card_gitlab_live::Gw, query: &str) -> (usize, usize) {
    let (status, body) = send(
        gw,
        "GET",
        &s.api(&format!("/repository/tree?{query}")),
        None,
    )
    .await;
    assert_eq!(status, 200, "{query}: {body}");
    let through: Vec<Value> = serde_json::from_str(&body).unwrap();
    let (_, direct) = s
        .direct(
            &s.nm,
            Method::GET,
            &s.p(&format!("/repository/tree?{query}")),
            None,
        )
        .await;
    let direct: Vec<Value> = serde_json::from_str(&direct).unwrap();
    (through.len(), direct.len())
}

/// (TP-8) A folder of 11 files, nested folders and more than 100 entries in all: what the
/// gateway lists is what GitLab lists, and GitLab lists what `git ls-tree` does; a list longer
/// than the page is cut at the page size (20 when `per_page` is left out), which the pager says.
#[tokio::test]
#[ignore = "needs a throwaway GitLab CE server (AURORA_GITLAB_CE_URL)"]
async fn gitlab2_ce_tp8_the_tree_listing_is_the_whole_folder() {
    let s = ready().await;
    let mut actions = vec![];
    for i in 1..=11 {
        actions.push(
            json!({"action": "create", "file_path": format!("docs/f{i:02}.md"), "content": "x\n"}),
        );
    }
    for d in 1..=3 {
        for i in 1..=5 {
            actions.push(json!({"action": "create", "file_path": format!("docs/sub{d}/g{i}.md"), "content": "x\n"}));
        }
    }
    for i in 1..=100 {
        actions.push(
            json!({"action": "create", "file_path": format!("src/n{i:03}.txt"), "content": "y\n"}),
        );
    }
    s.g.post(
        &s.g.admin,
        &s.p("/repository/commits"),
        json!({"branch": "main", "commit_message": "tree", "actions": actions}),
    )
    .await;
    let gw = s.full().await;
    // docs: 11 files + 3 folders; recursive adds the 15 nested files.
    for (query, expected) in [
        ("ref=main&path=docs&per_page=100", 14),
        ("ref=main&path=docs&per_page=100&recursive=true", 29),
        ("ref=main&path=docs", 14),
        ("ref=main&path=src&per_page=100", 100),
        ("ref=main&path=docs&per_page=5", 5),
        ("ref=main&recursive=true&per_page=100", 100),
        ("ref=main&recursive=true", 20),
    ] {
        let (through, direct) = tree_count(&s, &gw, query).await;
        assert_eq!(through, direct, "{query}: the gateway changes nothing");
        assert_eq!(through, expected, "{query}");
    }
}

/// (5) GitLab reads `"true"`, `"1"`, `1` and `"yes"` for `force` as true; the package refuses
/// every spelling but a JSON boolean, so a force that a person's card did not show cannot reach
/// a branch.
#[tokio::test]
#[ignore = "needs a throwaway GitLab CE server (AURORA_GITLAB_CE_URL)"]
async fn gitlab2_ce_5_a_force_that_is_not_a_boolean_never_reaches_gitlab() {
    let s = ready().await;
    s.g.post(
        &s.ann,
        &s.p("/repository/branches"),
        json!({"branch": "victim", "ref": "main"}),
    )
    .await;
    let gw = s.full().await;
    for force in [json!("true"), json!("1"), json!(1), json!("yes")] {
        let (status, body) = send(
            &gw,
            "POST",
            &s.api("/repository/commits"),
            Some(
                json!({"branch": "victim", "start_branch": "main", "commit_message": "c",
                "actions": [{"action": "create", "file_path": "z.txt", "content": "1"}],
                "force": force}),
            ),
        )
        .await;
        assert_eq!(status, 403, "{force}: {body}");
        assert_eq!(code(&body), "app_untooled_blocked", "{force}: {body}");
    }
}

/// (9) Creating a project through "Other changes" answers with `runners_token` on GitLab; the
/// person approves the raw request and the agent gets the answer without it.
#[tokio::test]
#[ignore = "needs a throwaway GitLab CE server (AURORA_GITLAB_CE_URL)"]
async fn gitlab2_ce_9_other_changes_answers_hold_no_runners_token() {
    let s = ready().await;
    let gw = s.asking(&["other_changes"]).await;
    let mut seen = vec![];
    let name = format!("made{}", s.nm_name);
    let (_card, (status, body)) = approved(
        &gw,
        "POST",
        "/api/v4/projects".to_owned(),
        json!({"name": name}),
        &mut seen,
    )
    .await;
    assert_eq!(status, 201, "{body}");
    assert!(!body.contains("runners_token"), "{body}");
    assert!(!body.contains("import_url"), "{body}");
    assert!(
        body.contains(&name),
        "the rest of the answer is kept: {body}"
    );
}
