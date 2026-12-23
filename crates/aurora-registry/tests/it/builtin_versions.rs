#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! FIX-133/FIX-136 package versions: the shipped `github` and `indico` manifests changed after
//! `github` 2.0.0 / `indico` 1.1.1 (verbatim copies in `tests/fixtures/previous/`). Each shipped
//! version is higher than the previous, and each test says exactly what the step widens: most
//! widen nothing; some add card lookups (P6-CARD-2); GitHub to 2.7.0 and Sentry to 2.x change
//! what tools match (FIX-344). A shipped package activates by itself either way (D-381); the
//! same step in an uploaded package that widens would wait for an administrator (09 §10,
//! SEC-15).
use aurora_registry::Manifest;
use aurora_registry::diff::widens;
use aurora_registry::manifest::parse_semver;
use aurora_registry::upgrade::is_major_upgrade;

fn read(path: &str) -> Manifest {
    let y = std::fs::read_to_string(format!("{}/{path}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    Manifest::parse(&y, "9.9.9").unwrap_or_else(|e| panic!("{path}: {e:?}"))
}

/// (P6-GL2-6) GitHub 3.0.0 replaced the tools with fifteen capability tools; the steps up to 2.9.0
/// keep being compared with the kept 2.9.0 manifest, which is the last of the per-endpoint tools.
const GITHUB_2_9_0: &str = "tests/fixtures/previous/github-2.9.0.yaml";

/// (D-565) What a GitHub step to 2.9.0 reports: the new tools of both apps
/// (FIX-344), and nothing else. The apps block untooled requests from 2.9.0 on, so what an
/// earlier step let go of is refused rather than sent without its tool.
fn check_github(previous: &str) {
    let mut added: Vec<(String, String, bool)> =
        check_upgrade_to("github", previous, "2.9.0", GITHUB_2_9_0)
            .into_iter()
            .map(|w| match w {
                aurora_registry::diff::Widening::NewTool { app, tool, write } => (app, tool, write),
                other => panic!("github {previous} widens more than new tools: {other:?}"),
            })
            .collect();
    added.sort();
    let mut want: Vec<(String, String, bool)> = ["github", "github-ghes"]
        .iter()
        .flat_map(|app| {
            GITHUB_NEW_READS
                .iter()
                .map(|t| (t, false))
                .chain(GITHUB_NEW_WRITES.iter().map(|t| (t, true)))
                .map(|(t, w)| ((*app).to_owned(), (*t).to_owned(), w))
        })
        .collect();
    want.sort();
    assert_eq!(added, want, "{previous}");
}

/// The tools GitHub 2.9.0 adds.
const GITHUB_NEW_READS: &[&str] = &[
    "compare_commits",
    "get_check_runs",
    "get_check_suites",
    "get_commit",
    "get_git_objects",
    "get_issue_timeline",
    "get_org",
    "get_pull_merge_status",
    "get_rate_limit",
    "get_readme",
    "get_user",
    "get_workflow_job",
    "git_lfs_fetch",
    "list_artifacts",
    "list_branches",
    "list_issue_events",
    "list_issue_labels",
    "list_labels",
    "list_milestones",
    "list_org_repos",
    "list_pull_commits",
    "list_pull_review_comments",
    "list_pull_reviews",
    "list_releases",
    "list_repo_issue_comments",
    "list_repo_review_comments",
    "list_requested_reviewers",
    "list_tags",
    "list_user_public_repos",
    "list_workflow_runs",
    "list_workflows",
    "search_commits",
    "search_repositories",
    "search_users",
];

const GITHUB_NEW_WRITES: &[&str] = &[
    "add_issue_labels",
    "cancel_workflow_run",
    "create_commit_status",
    "create_pull_review",
    "create_pull_review_comment",
    "create_release",
    "dispatch_workflow",
    "git_lfs_force_unlock",
    "git_lfs_push",
    "remove_issue_label",
    "reply_pull_review_comment",
    "request_reviewers",
    "rerun_failed_jobs",
    "rerun_workflow_run",
    "submit_pull_review",
    "update_pull",
];

/// (D-565) 2.9.0 blocks untooled requests, which widens nothing; going back to 2.8.0 would send
/// them again under a full grant, and that is reported for both apps.
#[test]
fn github_2_9_0_blocks_untooled_requests_and_reports_only_new_tools_over_2_8_0() {
    check_github("2.8.0");
    let new = read(GITHUB_2_9_0);
    assert!(
        new.apps
            .iter()
            .all(|a| a.grants.block_untooled.blocks_all())
    );
    // `full` stays a grant: it means every tool.
    assert!(new.apps.iter().all(|a| !a.grants.custom_only));
    let old = read("tests/fixtures/previous/github-2.8.0.yaml");
    let untooled: Vec<String> = widens(&new, &old)
        .into_iter()
        .filter_map(|w| match w {
            aurora_registry::diff::Widening::Untooled { app } => Some(app),
            _ => None,
        })
        .collect();
    assert_eq!(untooled, ["github", "github-ghes"]);
}

/// A later version that took a body again where a write refuses every one, or showed a
/// workflow name the server reads as another, would be held for an administrator.
#[test]
fn dropping_refuse_body_or_name_or_number_from_github_is_reported() {
    use aurora_registry::diff::Widening;
    use aurora_registry::manifest::Source;
    let shipped = read(GITHUB_2_9_0);
    let mut takes_a_body = shipped.clone();
    let mut no_check = shipped.clone();
    let mut any_name = shipped.clone();
    for a in &mut takes_a_body.apps {
        let write = a.tools.as_mut().unwrap().write.as_mut().unwrap();
        for t in &mut write.items {
            if let Some(c) = t.body_check.as_mut().filter(|c| c.refuse_body) {
                c.refuse_body = false;
                c.empty_ok = true;
            }
        }
    }
    for a in &mut no_check.apps {
        let write = a.tools.as_mut().unwrap().write.as_mut().unwrap();
        for t in &mut write.items {
            if t.body_check.as_ref().is_some_and(|c| c.refuse_body) {
                t.body_check = None;
            }
        }
    }
    for a in &mut any_name.apps {
        for f in &mut a.approvals.get_mut("dispatch_workflow").unwrap().fields {
            if let Source::TailSegment { name_or_number, .. } = &mut f.source {
                *name_or_number = false;
            }
        }
    }
    let bodies = |new: &Manifest| -> Vec<(String, String, bool)> {
        widens(&shipped, new)
            .into_iter()
            .map(|w| match w {
                Widening::BodyCheck { app, tool, dropped } => (app, tool, dropped),
                other => panic!("widens more than a body check: {other:?}"),
            })
            .collect()
    };
    for (new, dropped) in [(&takes_a_body, false), (&no_check, true)] {
        let want: Vec<(String, String, bool)> = ["github", "github-ghes"]
            .iter()
            .flat_map(|a| {
                ["cancel_workflow_run", "remove_issue_label"]
                    .map(|t| ((*a).to_owned(), t.to_owned(), dropped))
            })
            .collect();
        let mut got = bodies(new);
        got.sort();
        assert_eq!(got, want);
    }
    let rows: Vec<(String, Option<String>)> = widens(&shipped, &any_name)
        .into_iter()
        .map(|w| match w {
            Widening::CardRow { app, tool, row } => {
                assert_eq!(tool, "dispatch_workflow");
                (app, row)
            }
            other => panic!("widens more than a card row: {other:?}"),
        })
        .collect();
    let row = |a: &str| (a.to_owned(), Some("Workflow".to_owned()));
    assert_eq!(rows, [row("github"), row("github-ghes")]);
    // The shipped version loses nothing over itself.
    assert!(widens(&shipped, &shipped).is_empty());
}

/// An LFS upload answer without the rule that keeps addresses of other servers from the caller
/// would pass them on: reported, as a filter that keeps more.
#[test]
fn dropping_own_server_actions_from_github_lfs_uploads_is_reported() {
    let shipped = read(GITHUB_2_9_0);
    let mut passes_on = shipped.clone();
    let mut dropped = 0;
    for a in &mut passes_on.apps {
        let write = a.tools.as_mut().unwrap().write.as_mut().unwrap();
        for r in write.items.iter_mut().flat_map(|t| &mut t.routes) {
            dropped += usize::from(r.own_server_actions.take().is_some());
        }
    }
    assert_eq!(dropped, 2);
    let reported: Vec<(String, String)> = widens(&shipped, &passes_on)
        .into_iter()
        .map(|w| match w {
            aurora_registry::diff::Widening::Projection { app, tool } => (app, tool),
            other => panic!("widens more than the answer filter: {other:?}"),
        })
        .collect();
    let push = |a: &str| (a.to_owned(), "git_lfs_push".to_owned());
    assert_eq!(reported, [push("github"), push("github-ghes")]);
}

/// (FIX-342) 2.8.0 added warnings to the file card; an install on 2.7.0 gets them with the
/// shipped version, and going back would drop them, which is reported.
#[test]
fn github_2_8_0_file_warnings_stay_and_going_back_to_2_7_0_reports_them_lost() {
    check_github("2.7.0");
    let new = read(GITHUB_2_9_0);
    let old = read("tests/fixtures/previous/github-2.7.0.yaml");
    assert_eq!(lost_warnings(&widens(&new, &old)), 2 * 5);
}

/// Digits-only numbers and a file name read as sent widen nothing, so an install on 1.16.0
/// takes 1.17.0 by itself; the step back is reported for every tool that asks for digits, and
/// for the file name the card would redact.
#[test]
fn gitlab_1_17_0_asks_for_digits_in_numbers_and_replaces_1_16_0_without_widening() {
    let new = read("tests/fixtures/previous/gitlab-1.17.0.yaml");
    assert_eq!(new.package.version, "1.17.0");
    let old = read("tests/fixtures/previous/gitlab-1.16.0.yaml");
    assert_eq!(old.package.version, "1.16.0");
    assert!(widens(&old, &new).is_empty(), "1.16.0 -> 1.17.0 widens");
    let mut reached = Vec::new();
    let mut rows = Vec::new();
    let mut refusals = Vec::new();
    for w in widens(&new, &old) {
        match w {
            aurora_registry::diff::Widening::ToolReach { tool, .. } => reached.push(tool),
            aurora_registry::diff::Widening::CardRow { tool, row, .. } => rows.push((tool, row)),
            aurora_registry::diff::Widening::Refusal { what, .. } => refusals.push(what),
            other => panic!("gitlab 1.17.0 -> 1.16.0 widens more: {other:?}"),
        }
    }
    assert_eq!(refusals, ["addresses of its tools with a format suffix"]);
    reached.sort();
    assert_eq!(reached, GITLAB_NUMBERED);
    assert_eq!(
        rows,
        [("write_repository_file".to_owned(), Some("File".to_owned()))]
    );
}

/// The GitLab tools whose path holds an issue's, a merge request's or a suggestion's number.
const GITLAB_NUMBERED: [&str; 18] = [
    "apply_suggestion",
    "create_issue_note",
    "create_merge_request_discussion",
    "create_merge_request_note",
    "get_issue",
    "get_merge_request",
    "get_merge_request_diffs",
    "get_merge_request_discussion",
    "list_issue_discussions",
    "list_issue_notes",
    "list_merge_request_discussions",
    "list_merge_request_notes",
    "list_merge_request_versions",
    "merge_merge_request",
    "reply_issue_discussion",
    "reply_merge_request_discussion",
    "update_issue",
    "update_merge_request",
];

/// (FIX-352, D-569) 1.18.0 adds the write tool `approve_merge_request` and nothing else an upgrade
/// reports, as every earlier new tool did.
#[test]
fn gitlab_1_18_0_adds_approve_and_widens_nothing_else_of_1_17_0() {
    let w = check_upgrade_to(
        "gitlab",
        "1.17.0",
        "1.18.0",
        "tests/fixtures/previous/gitlab-1.18.0.yaml",
    );
    assert_eq!(
        w,
        [aurora_registry::diff::Widening::NewTool {
            app: "gitlab".to_owned(),
            tool: "approve_merge_request".to_owned(),
            write: true,
        }]
    );
}

/// (FIX-353, D-570) 1.19.0 adds the write tool `unapprove_merge_request` and nothing else an
/// upgrade reports.
#[test]
fn gitlab_1_19_0_adds_unapprove_and_widens_nothing_else_of_1_18_0() {
    let w = check_upgrade_to(
        "gitlab",
        "1.18.0",
        "1.19.0",
        "tests/fixtures/previous/gitlab-1.19.0.yaml",
    );
    assert_eq!(
        w,
        [aurora_registry::diff::Widening::NewTool {
            app: "gitlab".to_owned(),
            tool: "unapprove_merge_request".to_owned(),
            write: true,
        }]
    );
}

/// (FIX-354, D-571) 1.20.0 adds the read tools `list_group_merge_requests` and `search_group`
/// and nothing else an upgrade reports.
#[test]
fn gitlab_1_20_0_adds_group_merge_requests_and_search_and_widens_nothing_else_of_1_19_0() {
    let mut w = check_upgrade_to(
        "gitlab",
        "1.19.0",
        "1.20.0",
        "tests/fixtures/previous/gitlab-1.20.0.yaml",
    );
    w.sort();
    assert_eq!(
        w,
        [
            aurora_registry::diff::Widening::NewTool {
                app: "gitlab".to_owned(),
                tool: "list_group_merge_requests".to_owned(),
                write: false,
            },
            aurora_registry::diff::Widening::NewTool {
                app: "gitlab".to_owned(),
                tool: "search_group".to_owned(),
                write: false,
            },
        ]
    );
}

/// (FIX-358, D-580) Atlassian 1.8.0 adds the two Jira Data Center reads `get_my_permissions` and
/// `get_create_fields` and nothing else an upgrade reports.
#[test]
fn atlassian_1_8_0_adds_two_jira_dc_permission_reads_and_widens_nothing_else_of_1_7_0() {
    let mut w = check_upgrade_to(
        "atlassian",
        "1.7.0",
        "1.8.0",
        "tests/fixtures/previous/atlassian-1.8.0.yaml",
    );
    w.sort();
    assert_eq!(
        w,
        [
            aurora_registry::diff::Widening::NewTool {
                app: "jira-dc".to_owned(),
                tool: "get_create_fields".to_owned(),
                write: false,
            },
            aurora_registry::diff::Widening::NewTool {
                app: "jira-dc".to_owned(),
                tool: "get_my_permissions".to_owned(),
                write: false,
            },
        ]
    );
}

/// (FIX-359, D-581) Atlassian 1.9.0 refuses an address with a format suffix that a tool would
/// take without it, on all four apps, and takes digits only for the page-id writes. Going
/// forward the conservative diff reports exactly those two narrowed writes as escapes (an app
/// without `block_untooled`; the gateway refuses any other id, see the gateway tests), nothing
/// else; going back to 1.8.0 reports the dropped refusal.
#[test]
fn atlassian_1_9_0_refuses_format_suffixes_and_widens_nothing_of_1_8_0() {
    const SHIPPED_1_9_0: &str = "tests/fixtures/previous/atlassian-1.9.0.yaml";
    let mut w = check_upgrade_to("atlassian", "1.8.0", "1.9.0", SHIPPED_1_9_0);
    w.sort();
    assert_eq!(
        w,
        [
            aurora_registry::diff::Widening::ToolEscape {
                app: "confluence".to_owned(),
                tool: "update_page".to_owned(),
                removed: false,
            },
            aurora_registry::diff::Widening::ToolEscape {
                app: "confluence-dc".to_owned(),
                tool: "update_content".to_owned(),
                removed: false,
            },
        ]
    );
    let new = read(SHIPPED_1_9_0);
    let old = read("tests/fixtures/previous/atlassian-1.8.0.yaml");
    for app in ["jira", "confluence", "jira-dc", "confluence-dc"] {
        let flag = |m: &aurora_registry::Manifest| {
            m.apps
                .iter()
                .find(|a| a.about.id == app)
                .map(|a| a.grants.refuse_format_suffix)
        };
        assert_eq!(flag(&new), Some(true), "{app} 1.9.0");
        assert_eq!(flag(&old), Some(false), "{app} 1.8.0");
        // `block_untooled` stays off: only addresses a tool takes without the suffix are refused.
        assert!(
            new.apps
                .iter()
                .find(|a| a.about.id == app)
                .is_some_and(|a| !a.grants.block_untooled.blocks_all()),
            "{app} must not block untooled requests"
        );
    }
    let back = widens(&new, &old);
    let refusals: Vec<_> = back
        .iter()
        .filter_map(|x| match x {
            aurora_registry::diff::Widening::Refusal { what, .. } => Some(what.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        refusals, ["addresses of its tools with a format suffix"; 4],
        "{back:?}"
    );
}

/// (FIX-365, D-585) Atlassian 1.9.1 changes a skill script and its text only.
#[test]
fn atlassian_1_9_1_widens_nothing_of_1_9_0() {
    let w = check_upgrade_to(
        "atlassian",
        "1.9.0",
        "1.9.1",
        "tests/fixtures/previous/atlassian-1.9.1.yaml",
    );
    assert_eq!(w, []);
}

/// (FIX-370, D-590) Atlassian 1.9.3 changes skill text only.
#[test]
fn atlassian_1_9_3_widens_nothing_of_1_9_2() {
    let w = check_upgrade_to(
        "atlassian",
        "1.9.2",
        "1.9.3",
        "tests/fixtures/previous/atlassian-1.9.3.yaml",
    );
    assert_eq!(w, []);
}

/// (FIX-371, D-591) Atlassian 1.10.0 adds the one Jira Data Center read `list_issue_remote_links`
/// and nothing else an upgrade reports.
#[test]
fn atlassian_1_10_0_adds_issue_remote_links_and_widens_nothing_else_of_1_9_3() {
    let w = check_upgrade_to(
        "atlassian",
        "1.9.3",
        "1.10.0",
        "tests/fixtures/previous/atlassian-1.10.0.yaml",
    );
    assert_eq!(
        w,
        [aurora_registry::diff::Widening::NewTool {
            app: "jira-dc".to_owned(),
            tool: "list_issue_remote_links".to_owned(),
            write: false,
        }]
    );
}

/// (FIX-372, D-592) Atlassian 1.11.0 adds two Jira Data Center reads and two writes on comment
/// properties, and nothing else an upgrade reports.
#[test]
fn atlassian_1_11_0_adds_comment_properties_and_widens_nothing_else_of_1_10_0() {
    let w = check_upgrade_to(
        "atlassian",
        "1.10.0",
        "1.11.0",
        "tests/fixtures/previous/atlassian-1.11.0.yaml",
    );
    let new_tool = |tool: &str, write: bool| aurora_registry::diff::Widening::NewTool {
        app: "jira-dc".to_owned(),
        tool: tool.to_owned(),
        write,
    };
    assert_eq!(w.len(), 4, "{w:?}");
    for expected in [
        new_tool("list_comment_properties", false),
        new_tool("get_comment_property", false),
        new_tool("set_comment_property", true),
        new_tool("delete_comment_property", true),
    ] {
        assert!(w.contains(&expected), "{expected:?} missing from {w:?}");
    }
}

/// (FIX-373, D-594) Atlassian 1.12.0 changes the approval cards of `create_issue`, `edit_issue` and
/// `transition_issue` of both Jira apps (more rows) and gives those tools a body shape. No tool, route
/// or grant is added, and nothing an upgrade reports is widened.
#[test]
fn atlassian_1_12_0_changes_only_jira_cards_of_1_11_0() {
    let w = check_upgrade_to(
        "atlassian",
        "1.11.0",
        "1.12.0",
        "tests/fixtures/previous/atlassian-1.12.0.yaml",
    );
    assert_eq!(w, [], "no tool, route or grant is added or widened");
    const CARDS: [&str; 3] = ["create_issue", "edit_issue", "transition_issue"];
    let old = read("tests/fixtures/previous/atlassian-1.11.0.yaml");
    let new = read("tests/fixtures/previous/atlassian-1.12.0.yaml");
    assert_eq!(old.apps.len(), new.apps.len());
    for (o, n) in old.apps.iter().zip(&new.apps) {
        let app = &o.about.id;
        assert_eq!(app, &n.about.id);
        let jira = app.starts_with("jira");
        // Tools: the same ones in the same groups, with the same address, methods and grant; only the
        // three card tools of a Jira app gain a body shape and refuse a query string (never lose either).
        for (og, ng) in [
            (
                &o.tools.as_ref().unwrap().read,
                &n.tools.as_ref().unwrap().read,
            ),
            (
                &o.tools.as_ref().unwrap().write,
                &n.tools.as_ref().unwrap().write,
            ),
        ] {
            let (og, ng) = (og.as_ref().unwrap(), ng.as_ref().unwrap());
            assert_eq!(og.items.len(), ng.items.len(), "{app}: same tools");
            for (oi, ni) in og.items.iter().zip(&ng.items) {
                assert_eq!(oi.id, ni.id, "{app}: same tools in the same order");
                let (a, mut b) = (oi.clone(), ni.clone());
                let gains = jira && CARDS.contains(&oi.id.as_str());
                if gains {
                    assert!(a.body_check.is_none(), "{app}/{}: had no body shape", oi.id);
                    assert!(
                        b.body_check.is_some(),
                        "{app}/{}: gains a body shape",
                        oi.id
                    );
                    assert!(!a.refuse_query, "{app}/{}: took a query before", oi.id);
                    assert!(b.refuse_query, "{app}/{}: refuses a query now", oi.id);
                    b.body_check = None;
                    b.refuse_query = false;
                }
                assert_eq!(
                    format!("{a:?}"),
                    format!("{b:?}"),
                    "{app}/{}: tool unchanged",
                    oi.id
                );
            }
        }
        // Cards: the same set; every card is as it was, except that the three Jira ones keep their
        // title, link and rows and add rows after them.
        assert_eq!(
            o.approvals.keys().collect::<Vec<_>>(),
            n.approvals.keys().collect::<Vec<_>>(),
            "{app}: same cards"
        );
        for (tool, oa) in &o.approvals {
            let na = &n.approvals[tool];
            if jira && CARDS.contains(&tool.as_str()) {
                assert_eq!(oa.title, na.title);
                assert_eq!(format!("{:?}", oa.link), format!("{:?}", na.link));
                assert!(
                    na.fields.len() > oa.fields.len(),
                    "{app}/{tool}: rows added"
                );
                assert_eq!(
                    format!("{:?}", oa.fields),
                    format!("{:?}", &na.fields[..oa.fields.len()]),
                    "{app}/{tool}: the old rows stay first and as they were"
                );
            } else {
                assert_eq!(
                    format!("{oa:?}"),
                    format!("{na:?}"),
                    "{app}/{tool}: card unchanged"
                );
            }
        }
    }
}

/// (FIX-374, D-595) Atlassian 1.13.0 adds an Other fields row (the `members` decoder, `whole`) to the
/// `create_issue` and `edit_issue` cards of both Jira apps and changes nothing else: no tool, route,
/// grant or body shape, no other card, and every old row stays as it was.
#[test]
fn atlassian_1_13_0_changes_only_jira_cards_of_1_12_0() {
    let w = check_upgrade_to(
        "atlassian",
        "1.12.0",
        "1.13.0",
        "tests/fixtures/previous/atlassian-1.13.0.yaml",
    );
    assert_eq!(w, [], "no tool, route or grant is added or widened");
    const CARDS: [&str; 2] = ["create_issue", "edit_issue"];
    let old = read("tests/fixtures/previous/atlassian-1.12.0.yaml");
    let new = read("tests/fixtures/previous/atlassian-1.13.0.yaml");
    assert_eq!(old.apps.len(), new.apps.len());
    for (o, n) in old.apps.iter().zip(&new.apps) {
        let app = &o.about.id;
        assert_eq!(app, &n.about.id);
        let jira = app.starts_with("jira");
        // Everything but the cards, whole: the same tools (their body shapes and query refusals
        // included), hosts, connect, agent text and the rest.
        let (mut a, mut b) = (o.clone(), n.clone());
        a.approvals.clear();
        b.approvals.clear();
        assert_eq!(
            format!("{a:?}"),
            format!("{b:?}"),
            "{app}: only cards differ"
        );
        assert_eq!(
            o.approvals.keys().collect::<Vec<_>>(),
            n.approvals.keys().collect::<Vec<_>>(),
            "{app}: same cards"
        );
        for (tool, oa) in &o.approvals {
            let na = &n.approvals[tool];
            if jira && CARDS.contains(&tool.as_str()) {
                assert_eq!(oa.title, na.title);
                assert_eq!(format!("{:?}", oa.link), format!("{:?}", na.link));
                // One row more, Other fields; every other row is as it was, in its order.
                assert_eq!(na.fields.len(), oa.fields.len() + 1, "{app}/{tool}");
                let kept: Vec<_> = na
                    .fields
                    .iter()
                    .filter(|f| f.label != "Other fields")
                    .collect();
                assert_eq!(
                    format!("{:?}", oa.fields.iter().collect::<Vec<_>>()),
                    format!("{kept:?}"),
                    "{app}/{tool}: the old rows stay as they were"
                );
                let other = na
                    .fields
                    .iter()
                    .find(|f| f.label == "Other fields")
                    .unwrap();
                assert!(other.whole, "{app}/{tool}: Other fields is whole");
                assert!(
                    matches!(&other.source, aurora_registry::manifest::Source::Body { steps }
                        if matches!(steps.as_slice(), [aurora_registry::manifest::Decoder::Members(_)])),
                    "{app}/{tool}: it reads `members`"
                );
            } else {
                assert_eq!(
                    format!("{oa:?}"),
                    format!("{na:?}"),
                    "{app}/{tool}: card unchanged"
                );
            }
        }
    }
}

/// (FIX-380, D-600, C-1281) Atlassian 1.14.0 adds two Jira Data Center writes on the agent's own
/// comments, with the reads their condition and their cards make, and an address refusal that only
/// tightens. The upgrade review lists exactly the two new write tools and the reads: the condition's
/// `comment` and `me` of each tool and the cards' `current` of each; nothing else is widened.
#[test]
fn atlassian_1_14_0_adds_own_comment_edit_and_delete_and_widens_nothing_else_of_1_13_0() {
    let w = check_upgrade_to(
        "atlassian",
        "1.13.0",
        "1.14.0",
        "tests/fixtures/previous/atlassian-1.14.0.yaml",
    );
    let write = |tool: &str| aurora_registry::diff::Widening::NewTool {
        app: "jira-dc".to_owned(),
        tool: tool.to_owned(),
        write: true,
    };
    let reads: Vec<(String, String)> = w
        .iter()
        .filter_map(|x| match x {
            aurora_registry::diff::Widening::Lookup {
                app, tool, lookup, ..
            } => {
                assert_eq!(app, "jira-dc");
                Some((tool.clone(), lookup.clone()))
            }
            _ => None,
        })
        .collect();
    let mut expected: Vec<(String, String)> = ["edit_issue_comment", "delete_issue_comment"]
        .into_iter()
        .flat_map(|t| {
            ["comment", "me", "current"]
                .into_iter()
                .map(move |l| (t.to_owned(), l.to_owned()))
        })
        .collect();
    expected.sort();
    let mut have = reads;
    have.sort();
    assert_eq!(have, expected, "the reads: {w:?}");
    let others: Vec<_> = w
        .iter()
        .filter(|x| !matches!(x, aurora_registry::diff::Widening::Lookup { .. }))
        .collect();
    assert_eq!(
        others,
        [&write("delete_issue_comment"), &write("edit_issue_comment")],
        "the two new write tools and nothing else: {w:?}"
    );
    // Cloud Jira and Confluence are unchanged, but that the issue edit and the transition of both
    // Jira apps refuse `update.comment` entries other than `add`: the only difference, a tightening.
    let old = read("tests/fixtures/previous/atlassian-1.13.0.yaml");
    let new = read("tests/fixtures/previous/atlassian-1.14.0.yaml");
    for (o, n) in old.apps.iter().zip(&new.apps) {
        let app = &o.about.id;
        if app == "jira-dc" {
            continue;
        }
        let mut n = n.clone();
        if app == "jira" {
            for t in n
                .tools
                .iter_mut()
                .flat_map(|t| t.write.iter_mut())
                .flat_map(|g| g.items.iter_mut())
            {
                if matches!(t.id.as_str(), "edit_issue" | "transition_issue") {
                    let c = t.body_check.as_mut().unwrap();
                    assert_eq!(c.nested_keys.len(), 1, "{app}/{}", t.id);
                    assert_eq!(c.nested_keys[0].at, "/update/comment/*");
                    assert_eq!(c.nested_keys[0].allow_keys, ["add"]);
                    c.nested_keys.clear();
                }
            }
        }
        assert_eq!(
            format!("{o:?}"),
            format!("{n:?}"),
            "{app}: unchanged by 1.14.0"
        );
    }
    // Nothing is lost on jira-dc either: every tool, card and refusal of 1.13.0 is still there,
    // and the only cards that differ are the ones named here.
    let (o, n) = (
        old.apps.iter().find(|a| a.about.id == "jira-dc").unwrap(),
        new.apps.iter().find(|a| a.about.id == "jira-dc").unwrap(),
    );
    for tool in o.approvals.keys() {
        assert!(n.approvals.contains_key(tool), "{tool}: card kept");
        if tool != "add_issue_comment" {
            assert_eq!(
                format!("{:?}", o.approvals[tool]),
                format!("{:?}", n.approvals[tool]),
                "{tool}: card unchanged"
            );
        }
    }
    assert!(o.conditions.is_empty());
    assert_eq!(
        n.conditions.keys().map(String::as_str).collect::<Vec<_>>(),
        ["delete_issue_comment", "edit_issue_comment"]
    );
}

/// (FIX-382, D-602, C-1283) Atlassian 1.15.0 sets `grants.block_untooled: writes` on both Jira apps and
/// changes nothing else: no tool, route, card or body check, Confluence untouched. A tightening only, so the upgrade widens nothing.
#[test]
fn atlassian_1_15_0_blocks_untooled_jira_writes_and_widens_nothing_of_1_14_0() {
    use aurora_registry::manifest::BlockUntooled;
    let w = check_upgrade("atlassian", "1.14.0");
    assert_eq!(w, [], "a tightening: {w:?}");
    let old = read("tests/fixtures/previous/atlassian-1.14.0.yaml");
    let new = read("../../plugins/builtin/atlassian/plugin.yaml");
    assert_eq!(
        new.package.min_core, "0.3.1",
        "a 0.3.0 core refuses `writes`"
    );
    for (o, n) in old.apps.iter().zip(&new.apps) {
        let app = &o.about.id;
        assert_eq!(app, &n.about.id);
        let jira = app.starts_with("jira");
        assert_eq!(o.grants.block_untooled, BlockUntooled::No, "{app}: was off");
        assert_eq!(
            n.grants.block_untooled,
            if jira {
                BlockUntooled::Writes
            } else {
                BlockUntooled::No
            },
            "{app}"
        );
        let mut n = n.clone();
        n.grants.block_untooled = BlockUntooled::No;
        assert_eq!(
            format!("{o:?}"),
            format!("{n:?}"),
            "{app}: unchanged by 1.15.0 but for what is named"
        );
    }
}

/// (FIX-388) Atlassian 1.15.1 changes skill and operation text only.
#[test]
fn atlassian_1_15_1_widens_nothing_of_1_15_0() {
    check("atlassian", "1.15.0");
}

/// (FIX-366, D-586) Each app with web pages says in its notes where an item's link comes from.
/// Notes and skill text only: every bumped package widens nothing.
#[test]
fn web_link_notes_bump_ten_packages_and_widen_nothing() {
    for (id, previous) in [
        ("atlassian", "1.9.1"),
        ("gitlab", "2.0.2"),
        ("github", "3.0.1"),
        ("grafana", "1.10.1"),
        ("sentry", "2.5.0"),
        ("linear", "1.4.0"),
        ("notion", "1.3.0"),
        ("indico", "1.7.1"),
        ("microsoft-365", "1.9.0"),
        ("google-workspace", "1.5.0"),
    ] {
        if id == "atlassian" {
            // 1.10.0 (FIX-371) adds a read of its own; the bump of this test is 1.9.3.
            let w = check_upgrade_to(
                id,
                previous,
                "1.9.3",
                "tests/fixtures/previous/atlassian-1.9.3.yaml",
            );
            assert_eq!(w, []);
        } else {
            check(id, previous);
        }
        let new = read(&format!("../../plugins/builtin/{id}/plugin.yaml"));
        for app in &new.apps {
            let notes = &app.agent.as_ref().expect("agent notes").instructions;
            // Gmail has no stable web address for a message.
            assert_eq!(
                notes.contains("Web links:"),
                app.about.id != "gmail",
                "{id}: app {}",
                app.about.id
            );
        }
    }
}

#[test]
fn gitlab_2_0_0_converts_from_1_20_0() {
    let old = read("tests/fixtures/previous/gitlab-1.20.0.yaml");
    let new = read("../../plugins/builtin/gitlab/plugin.yaml");
    // 2.0.1 (FIX-361), 2.0.2 (FIX-362), 2.0.3 (FIX-366), 2.0.4 (FIX-383) and 2.0.5 (FIX-384) change only skill files, the
    // operations index and the notes: the same tools, routes and roles as 2.0.0.
    // The shipped package, whatever its patch release; a new major needs a new look here.
    assert!(
        new.package.version.starts_with("2."),
        "{}",
        new.package.version
    );
    use aurora_registry::diff::Widening as W;
    let w = widens(&old, &new);
    // Every tool of 2.0.0 is new to a 1.20.0 install (the grants are converted by the upgrade,
    // not diffed): the 14 tools, the 4 roles, and the old tool ids that are now routes.
    let new_tools: Vec<&str> = w
        .iter()
        .filter_map(|x| match x {
            W::NewTool { tool, .. } => Some(tool.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(new_tools.len(), 14, "{new_tools:?}");
    for t in [
        "merge",
        "delete_or_overwrite",
        "other_changes",
        "other_reads",
    ] {
        assert!(new_tools.contains(&t), "{t}");
    }
    let mut roles: Vec<&str> = w
        .iter()
        .filter_map(|x| match x {
            W::RoleAdded { role, .. } => Some(role.as_str()),
            _ => None,
        })
        .collect();
    roles.sort_unstable();
    assert_eq!(roles, ["contributor", "maintainer", "reader", "reviewer"]);
    // The four 1.x tools whose requests are spread over routes of several tools, or are
    // `replaces`, are reported as gone.
    let mut gone: Vec<&str> = w
        .iter()
        .filter_map(|x| match x {
            W::ToolEscape {
                tool,
                removed: true,
                ..
            } => Some(tool.as_str()),
            _ => None,
        })
        .collect();
    gone.sort_unstable();
    assert_eq!(
        gone,
        ["create_commit", "git_lfs_fetch", "git_lfs_push", "git_push"]
    );
    // A route that took an old tool's id is reported with it; one that is new in 2.0.0 sits in
    // a tool that is new, which is what `NewTool` says.
    let routes: Vec<&str> = w
        .iter()
        .filter_map(|x| match x {
            W::RouteAdded { route, from, .. } => {
                assert_eq!(from.as_deref(), Some(route.as_str()));
                Some(route.as_str())
            }
            _ => None,
        })
        .collect();
    for taken in [
        "merge_merge_request",
        "delete_branch",
        "git_lfs_force_unlock",
    ] {
        assert!(routes.contains(&taken), "{taken}");
    }
    let shipped: Vec<&str> = new.apps[0]
        .tools
        .iter()
        .flat_map(|t| [&t.read, &t.write])
        .flatten()
        .flat_map(|g| &g.items)
        .flat_map(|t| &t.routes)
        .filter_map(|r| r.id.as_deref())
        .collect();
    assert_eq!(shipped.len(), 106);
    for added in [
        "create_issue_discussion",
        "play_job",
        "retry_job",
        "cancel_job",
        "delete_tag",
        "create_tag",
        "create_release",
        "git_push_delete",
        "create_commit_force",
    ] {
        assert!(shipped.contains(&added), "{added} is a route of 2.0.0");
        assert!(!routes.contains(&added), "{added} is new, not a renamed id");
    }
    // Nothing else is reported: no hook, egress or reach widening.
    assert_eq!(
        w.len(),
        14 + 4 + routes.len() + 4,
        "unexpected widenings: {w:?}"
    );
}

/// (FIX-342) So does 1.16.0 on the four GitLab writes of files.
#[test]
fn gitlab_1_16_0_adds_file_warnings_and_replaces_1_15_0_without_widening() {
    let new = read("tests/fixtures/previous/gitlab-1.16.0.yaml");
    let old = read("tests/fixtures/previous/gitlab-1.15.0.yaml");
    assert_eq!(new.package.version, "1.16.0");
    assert_eq!(old.package.version, "1.15.0");
    assert!(widens(&old, &new).is_empty(), "1.15.0 -> 1.16.0 widens");
    assert_eq!(lost_warnings(&widens(&new, &old)), 4 * 5);
}

fn lost_warnings(w: &[aurora_registry::diff::Widening]) -> usize {
    w.iter()
        .filter(|x| matches!(x, aurora_registry::diff::Widening::CardWarning { .. }))
        .count()
}

fn check(id: &str, previous: &str) {
    let w = check_upgrade(id, previous);
    assert!(
        w.is_empty(),
        "{id} {previous} -> shipped widens permissions, so it would be held for approval: {w:?}"
    );
}

/// The shared checks of an upgrade to the shipped version, whatever its number (it must be higher
/// than `previous`, in the same major); returns what it widens (the caller says what is allowed).
fn check_upgrade(id: &str, previous: &str) -> Vec<aurora_registry::diff::Widening> {
    let path = format!("../../plugins/builtin/{id}/plugin.yaml");
    let shipped = read(&path).package.version;
    check_upgrade_to(id, previous, &shipped, &path)
}

/// The same, to the manifest at `new_path` (a kept fixture when a step is not the shipped one).
fn check_upgrade_to(
    id: &str,
    previous: &str,
    shipped: &str,
    new_path: &str,
) -> Vec<aurora_registry::diff::Widening> {
    let old = read(&format!("tests/fixtures/previous/{id}-{previous}.yaml"));
    let new = read(new_path);
    assert_eq!(old.package.version, previous);
    assert_eq!(new.package.version, shipped, "{id}: shipped version");
    assert!(
        parse_semver(&new.package.version) > parse_semver(&old.package.version),
        "{id}: the changed manifest needs a higher version than {previous}"
    );
    assert!(
        !is_major_upgrade(&old.package.version, &new.package.version),
        "{id}: additive manifest changes are a minor version"
    );
    assert_eq!(old.package.publisher, new.package.publisher);
    widens(&old, &new)
}

/// (P6-CARD-2) The tools whose card gained a lookup, which is the only thing allowed to widen.
fn lookup_tools(id: &str, w: &[aurora_registry::diff::Widening]) -> Vec<String> {
    let mut tools: Vec<String> = w
        .iter()
        .map(|x| match x {
            aurora_registry::diff::Widening::Lookup { tool, .. } => tool.clone(),
            other => panic!("{id} widens more than card lookups: {other:?}"),
        })
        .collect();
    tools.sort();
    tools
}

#[test]
fn github_2_0_0_upgrades_to_the_shipped_version_widening_only_the_enterprise_git_escape() {
    // 2.1.0 (FIX-133/136) is superseded by 2.2.0 (FIX-135); an install still on 2.0.0 takes the
    // shipped version the same way.
    check_github("2.0.0");
}

/// (FIX-341) The Enterprise git tools never match under `/api/`.
#[test]
fn github_2_7_0_keeps_git_out_of_the_enterprise_api_and_reports_only_that_over_2_6_0() {
    check_github("2.6.0");
    let new = read(GITHUB_2_9_0);
    let app = new
        .apps
        .iter()
        .find(|a| a.about.id == "github-ghes")
        .unwrap();
    let git: Vec<_> = app
        .tools
        .iter()
        .flat_map(|t| [&t.read, &t.write])
        .flatten()
        .flat_map(|g| &g.items)
        .filter(|t| t.git.is_some())
        .collect();
    assert_eq!(git.len(), 2);
    assert!(
        git.iter()
            .all(|t| t.except_path.as_deref() == Some("/api/**"))
    );
}

/// FIX-135 (D-242): the packages that declare app families (presentation only) are a minor bump;
/// `github` widens only what [`check_github`] says, and `atlassian` only the card lookup of the
/// Data Center page update (P6-CARD-2). Every member of a family is in the package, and a family
/// has the same name on all members.
#[test]
fn github_2_2_0_and_atlassian_1_1_0_declare_families_widening_only_the_git_escape_and_a_lookup() {
    check_github("2.1.0");
    let w = check_upgrade_to(
        "atlassian",
        "1.0.3",
        "1.7.0",
        "tests/fixtures/previous/atlassian-1.7.0.yaml",
    );
    assert_eq!(lookup_tools("atlassian", &w), ["update_content"]);
    for (id, fams) in [
        ("github", vec![("github", vec!["github", "github-ghes"])]),
        (
            "atlassian",
            vec![
                ("jira", vec!["jira", "jira-dc"]),
                ("confluence", vec!["confluence", "confluence-dc"]),
            ],
        ),
    ] {
        let m = read(&format!("../../plugins/builtin/{id}/plugin.yaml"));
        for (fam, apps) in fams {
            let members: Vec<&str> = m
                .apps
                .iter()
                .filter(|a| a.about.family.as_ref().is_some_and(|f| f.id == fam))
                .map(|a| a.about.id.as_str())
                .collect();
            assert_eq!(members, apps, "{id}: family {fam}");
        }
        assert!(aurora_registry::validate::manifest(&m).is_empty());
    }
}

/// FIX-134 (D-243): `sentry` 1.0.2 had four apps (sentry.io, US, DE, self-hosted); 2.0.0 is one
/// app with two preset instances. Dropping apps is a major version; it claims no new host (1.0.2
/// claimed them all), widens the tools' hosts and a card lookup, and the shipped version takes
/// over every old app.
#[test]
fn sentry_2_0_0_replaces_1_0_2_widening_the_tool_hosts_and_a_card_lookup_and_takes_over_the_old_apps()
 {
    let old = read("tests/fixtures/previous/sentry-1.0.2.yaml");
    let new = read("../../plugins/builtin/sentry/plugin.yaml");
    assert_eq!(old.package.version, "1.0.2");
    // The shipped package, whatever its patch release; a new major needs a new look here.
    assert!(
        new.package.version.starts_with("2."),
        "{}",
        new.package.version
    );
    assert!(is_major_upgrade(&old.package.version, &new.package.version));
    // (P6-CARD-2) The issue card's lookup widens. (FIX-344) So does that every tool of `sentry`
    // went from the host `sentry.io` to the app's registered servers.
    let (moved, rest): (Vec<_>, Vec<_>) = widens(&old, &new)
        .into_iter()
        .partition(|w| matches!(w, aurora_registry::diff::Widening::ToolReach { .. }));
    assert_eq!(lookup_tools("sentry", &rest), ["update_issue"]);
    assert_eq!(moved.len(), 11);
    for w in &moved {
        let aurora_registry::diff::Widening::ToolReach { app, what, .. } = w else {
            unreachable!()
        };
        assert_eq!(app, "sentry");
        assert_eq!(
            what,
            "now serves whichever servers are registered for the app"
        );
    }
    let old_ids: Vec<&str> = old.apps.iter().map(|a| a.about.id.as_str()).collect();
    assert_eq!(
        old_ids,
        ["sentry", "sentry-us", "sentry-de", "sentry-self-hosted"]
    );
    assert_eq!(new.apps.len(), 1);
    // Every old app but `sentry` itself is taken over by an entry the shipped version satisfies.
    let took: Vec<&str> = aurora_registry::upgrade::supersedes(&new)
        .iter()
        .map(|s| s.old_app)
        .collect();
    assert_eq!(took, ["sentry-us", "sentry-de", "sentry-self-hosted"]);
    // The old manifest satisfies none of them (no presets, no instances on `sentry`).
    assert!(aurora_registry::upgrade::supersedes(&old).is_empty());
}

/// (FIX-273, D-504) microsoft-365 became tools-only. Tightening widens nothing, so the shipped
/// version replaces 1.7.0 by itself: the restriction does not wait for an administrator.
#[test]
fn microsoft_365_1_8_0_is_tools_only_and_replaces_1_7_0_without_widening() {
    // Later versions supersede 1.8.0; an install still on 1.7.0 takes the shipped one the same way.
    check("microsoft-365", "1.7.0");
    let new = read("../../plugins/builtin/microsoft-365/plugin.yaml");
    assert!(
        new.apps
            .iter()
            .all(|a| a.grants.block_untooled.blocks_all())
    );
    // `full` stays a grant: it means every tool.
    assert!(new.apps.iter().all(|a| !a.grants.custom_only));
}

/// (FIX-336) GitLab's typed operations are agent files, not permissions: 1.11.0 replaces 1.10.0
/// without widening anything.
#[test]
fn gitlab_1_11_0_types_operations_and_replaces_1_10_0_without_widening() {
    // Later versions supersede 1.11.0; an install still on 1.10.0 takes the shipped version the
    // same way.
    adds_only_git_lfs("1.10.0");
}

/// (FIX-338) The write cards show everything the writes send, and what they cannot show is
/// refused: tighter checks and fuller cards widen nothing.
#[test]
fn gitlab_1_12_0_shows_whole_writes_and_replaces_1_11_0_without_widening() {
    adds_only_git_lfs("1.11.0");
}

/// (FIX-341) Fuller commit cards, tighter bodies, more refused inputs and blocking what no tool
/// names widen nothing, so an install on 1.13.0 takes 1.14.0 by itself.
#[test]
fn gitlab_1_14_0_blocks_untooled_requests_and_replaces_1_13_0_without_widening() {
    adds_only_git_lfs("1.13.0");
    let new = read("tests/fixtures/previous/gitlab-1.20.0.yaml");
    assert!(
        new.apps
            .iter()
            .all(|a| a.grants.block_untooled.blocks_all())
    );
    // `full` stays a grant: it means every tool.
    assert!(new.apps.iter().all(|a| !a.grants.custom_only));
}

/// What the shipped GitLab version widens of `previous`: the three Git LFS tools (new tools,
/// FIX-344), from 1.18.0 `approve_merge_request` (FIX-352) and from 1.19.0
/// `unapprove_merge_request` (FIX-353), from 1.20.0 `list_group_merge_requests` and
/// `search_group` (FIX-354), and nothing else.
fn adds_only_git_lfs(previous: &str) {
    let mut added: Vec<(String, String, bool)> = check_upgrade_to(
        "gitlab",
        previous,
        "1.20.0",
        "tests/fixtures/previous/gitlab-1.20.0.yaml",
    )
    .into_iter()
    .map(|w| match w {
        aurora_registry::diff::Widening::NewTool { app, tool, write } => (app, tool, write),
        other => panic!("gitlab {previous} widens more than new tools: {other:?}"),
    })
    .collect();
    added.sort();
    assert_eq!(
        added,
        [
            ("gitlab", "approve_merge_request", true),
            ("gitlab", "git_lfs_fetch", false),
            ("gitlab", "git_lfs_force_unlock", true),
            ("gitlab", "git_lfs_push", true),
            ("gitlab", "list_group_merge_requests", false),
            ("gitlab", "search_group", false),
            ("gitlab", "unapprove_merge_request", true),
        ]
        .map(|(a, t, w)| (a.to_owned(), t.to_owned(), w))
    );
}

/// (FIX-343, D-564) 1.15.0 adds the Git LFS tools and changes nothing else an upgrade reports.
#[test]
fn gitlab_1_15_0_adds_the_git_lfs_tools_and_widens_nothing_else_of_1_14_0() {
    adds_only_git_lfs("1.14.0");
}

/// (FIX-339) Refusing the `sudo` scope, header and parameter widens nothing, so an install on
/// 1.12.0 takes 1.13.0 by itself; a later version that dropped any of them would be held for an
/// administrator, each named.
#[test]
fn gitlab_1_13_0_refuses_sudo_and_replaces_1_12_0_without_widening() {
    adds_only_git_lfs("1.12.0");
    let new = read("tests/fixtures/previous/gitlab-1.20.0.yaml");
    let refuse = new.apps[0].refuse.as_ref().expect("gitlab refuses");
    assert_eq!(
        refuse.request_headers,
        ["Sudo", "PRIVATE-TOKEN", "Job-Token", "Deploy-Token"]
    );
    assert_eq!(
        refuse.request_params,
        [
            "sudo",
            "private_token",
            "access_token",
            "job_token",
            "feed_token"
        ]
    );
    let scopes = refuse.token_scopes.as_ref().expect("token scopes");
    assert_eq!(scopes.scopes, ["sudo"]);
    let old = read("tests/fixtures/previous/gitlab-1.12.0.yaml");
    // Going back would also loosen tools and cards (FIX-344 reports those too).
    let dropped: Vec<String> = widens(&new, &old)
        .into_iter()
        .filter_map(|w| match w {
            aurora_registry::diff::Widening::Refusal { what, .. } => Some(what),
            _ => None,
        })
        .collect();
    assert_eq!(
        dropped,
        [
            "addresses of its tools with a format suffix",
            "the `Deploy-Token` request header",
            "the `Job-Token` request header",
            "the `PRIVATE-TOKEN` request header",
            "the `Sudo` request header",
            "the `access_token` request parameter",
            "the `feed_token` request parameter",
            "the `job_token` request parameter",
            "the `private_token` request parameter",
            "the `sudo` request parameter",
            "tokens with the `sudo` scope",
        ]
    );
}

/// (FIX-275) The event cards gained a preview of the invitation's body: more to read on a card
/// widens nothing, so 1.9.0 (and the shipped version after it) replaces 1.8.0 by itself.
#[test]
fn microsoft_365_1_9_0_previews_the_invitation_and_replaces_1_8_0_without_widening() {
    check("microsoft-365", "1.8.0");
}

#[test]
fn the_shipped_indico_replaces_1_1_1_widening_only_its_card_lookups() {
    // (P6-CARD-2) The booking and room cards read the booking or the room by id: a manifest
    // widening (held for an administrator unless the release itself ships the package, D-381),
    // and the only one. Nothing else of the package widens.
    let w = check_upgrade("indico", "1.1.1");
    assert_eq!(
        lookup_tools("indico", &w),
        [
            "add_favorite_room",
            "cancel_booking",
            "cancel_booking_occurrence",
            "create_booking",
            "remove_favorite_room",
        ]
    );
}

/// (P6-GL2-6) GitHub 3.0.0 over the kept 2.9.0: fifteen tools and four roles per app, every
/// 2.9.0 tool id kept as a route id or in `replaces` of some tool of the same app (so no grant
/// or rule loses a tool without the conversion knowing), and the routes the old tools did not
/// have reported as added.
#[test]
fn github_3_0_0_converts_from_2_9_0() {
    use aurora_registry::diff::Widening as W;
    let old = read(GITHUB_2_9_0);
    let new = read("../../plugins/builtin/github/plugin.yaml");
    assert_eq!(old.package.version, "2.9.0");
    // 3.0.1 (FIX-362) changes only the operations index, 3.0.2 (FIX-366) only the notes, 3.0.3 (FIX-384) only a skill.
    assert!(
        new.package.version.starts_with("3."),
        "{}",
        new.package.version
    );
    let w = widens(&old, &new);
    for app in ["github", "github-ghes"] {
        let tools: Vec<&str> = w
            .iter()
            .filter_map(|x| match x {
                W::NewTool { app: a, tool, .. } if a == app => Some(tool.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(tools.len(), 15, "{app}: {tools:?}");
        for t in [
            "merge",
            "delete_or_overwrite",
            "other_changes",
            "other_reads",
        ] {
            assert!(tools.contains(&t), "{app}: {t}");
        }
        let mut roles: Vec<&str> = w
            .iter()
            .filter_map(|x| match x {
                W::RoleAdded { app: a, role } if a == app => Some(role.as_str()),
                _ => None,
            })
            .collect();
        roles.sort_unstable();
        assert_eq!(
            roles,
            ["contributor", "maintainer", "reader", "reviewer"],
            "{app}"
        );
        // Every id of 2.9.0 maps to a tool of 3.0.0 of the same app.
        let side = |m: &Manifest| {
            let mut m = m.clone();
            m.apps.retain(|a| a.about.id == app);
            m
        };
        let (o, n) = (side(&old), side(&new));
        let mapping = aurora_registry::diff::old_tools_of(&n, &o);
        let covered: std::collections::BTreeSet<&String> = mapping.values().flatten().collect();
        let all_old: Vec<String> = o.apps[0]
            .tools
            .iter()
            .flat_map(|t| [&t.read, &t.write])
            .flatten()
            .flat_map(|g| &g.items)
            .map(|t| t.id.clone())
            .collect();
        assert_eq!(all_old.len(), 75, "{app}");
        let unmapped: Vec<&String> = all_old.iter().filter(|t| !covered.contains(t)).collect();
        assert!(unmapped.is_empty(), "{app}: maps to nothing: {unmapped:?}");
        // The GraphQL tool of 2.9.0 is spread over the tools that now hold its mutations.
        let with_gql = mapping
            .iter()
            .filter(|(_, o)| o.contains("graphql_mutation"))
            .count();
        assert_eq!(with_gql, 7, "{app}: {mapping:?}");
    }
    // A route that took an old tool's id is reported with it; one new in 3.0.0 sits in a tool
    // that is new, which is what `NewTool` says.
    let reported: Vec<&str> = w
        .iter()
        .filter_map(|x| match x {
            W::RouteAdded { route, from, .. } => {
                assert_eq!(from.as_deref(), Some(route.as_str()));
                Some(route.as_str())
            }
            _ => None,
        })
        .collect();
    for taken in ["merge_pull", "create_issue", "git_lfs_force_unlock"] {
        assert!(reported.contains(&taken), "{taken}: {reported:?}");
    }
    for app in &new.apps {
        let shipped: Vec<&str> = app
            .tools
            .iter()
            .flat_map(|t| [&t.read, &t.write])
            .flatten()
            .flat_map(|g| &g.items)
            .flat_map(|t| &t.routes)
            .filter_map(|r| r.id.as_deref())
            .collect();
        assert_eq!(
            shipped.len(),
            if app.about.id == "github" { 139 } else { 141 },
            "{}",
            app.about.id
        );
        for added in [
            "update_ref",
            "update_tag_ref",
            "delete_ref",
            "update_ref_force",
            "git_push_delete",
            "gql_merge_pull_request",
            "gql_add_comment",
        ] {
            assert!(shipped.contains(&added), "{added} is a route of 3.0.0");
            assert!(!reported.contains(&added), "{added} is new, not a taken id");
        }
        assert_eq!(
            shipped.iter().filter(|r| r.starts_with("gql_")).count(),
            41,
            "{}",
            app.about.id
        );
    }
    // The apps keep blocking untooled requests, and nothing else widens in a way the
    // conversion does not own: no hook, egress, host or refusal change.
    for x in &w {
        assert!(
            !matches!(
                x,
                W::Hook(_)
                    | W::Egress { .. }
                    | W::HostClaim(_)
                    | W::Untooled { .. }
                    | W::FullGrants { .. }
                    | W::Refusal { .. }
            ),
            "{x:?}"
        );
    }
}
