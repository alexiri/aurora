#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! The shipped built-in packages against the versions an installation may still hold (verbatim
//! copies in `tests/fixtures/previous/`): each shipped version is higher, and each test says
//! exactly what the upgrade widens. A shipped package activates by itself either way (D-381); the
//! same step in an uploaded package that widens would wait for an administrator (09 §10, SEC-15).
use aurora_registry::Manifest;
use aurora_registry::diff::widens;
use aurora_registry::manifest::parse_semver;
use aurora_registry::upgrade::is_major_upgrade;

fn read(path: &str) -> Manifest {
    let y = std::fs::read_to_string(format!("{}/{path}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    Manifest::parse(&y, "9.9.9").unwrap_or_else(|e| panic!("{path}: {e:?}"))
}

/// The last GitHub package with per-endpoint tools; 3.0.0 replaced them with capability tools.
const GITHUB_2_9_0: &str = "tests/fixtures/previous/github-2.9.0.yaml";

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
        // Atlassian's upgrades from 1.14.0 and 1.15.0 are compared below in tests of their own.
        ("atlassian", None),
        ("gitlab", Some("2.0.2")),
        ("github", Some("3.0.1")),
        ("grafana", Some("1.10.1")),
        ("sentry", Some("2.5.0")),
        ("linear", Some("1.4.0")),
        ("notion", Some("1.3.0")),
        ("indico", Some("1.7.1")),
        ("microsoft-365", Some("1.9.0")),
        ("google-workspace", Some("1.5.0")),
    ] {
        if let Some(previous) = previous {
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
fn the_shipped_github_and_atlassian_packages_declare_their_families() {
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
