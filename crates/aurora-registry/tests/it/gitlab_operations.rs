//! (FIX-336, D-558, `24 §3.5`, §3.6, §5.4; P6-GL2-5) The GitLab package's operations index as `api.json`
//! shows it: every operation names its route and the route's tool, the gateway's own matcher
//! picks the same route for its request, every old tool id is still a route (or listed in
//! `replaces`), the fallback tools are never advertised, and every body field a write card
//! reads is a field the operation declares.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use aurora_core::limits::{AGENT_OPERATIONS_FILE_MAX, AGENT_OPERATIONS_MAX};
use aurora_registry::app_folder::AppSkills;
use aurora_registry::app_folder::{AppAccount, GrantAccess, render_with_operations};
use aurora_registry::snapshot::{ActivePackage, Snapshot, agent_files, compile_with_agent_files};
use aurora_registry::{Manifest, Package, operations};
use serde_json::{Value, json};

/// The tool ids of 1.20.0: each is a route id of exactly one tool of 2.0.0, or is in a tool's
/// `replaces` (the five that became several routes or split).
const OLD_TOOLS_REPLACED: [&str; 4] =
    ["git_lfs_fetch", "git_lfs_push", "git_push", "create_commit"];

/// The writes the index names, with their card (the route id is the card's key).
const NEW_ENTRIES: [(&str, &str); 7] = [
    ("create_issue_discussion", "comment"),
    ("play_job", "run_pipelines"),
    ("retry_job", "run_pipelines"),
    ("cancel_job", "run_pipelines"),
    ("delete_tag", "delete_or_overwrite"),
    ("create_tag", "change_code"),
    ("create_release", "change_code"),
];

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins/builtin/gitlab")
}

fn package() -> (Manifest, Package) {
    let y = std::fs::read_to_string(root().join("plugin.yaml")).unwrap();
    let m = Manifest::parse(&y, "9.9.9").unwrap();
    let mut pkg = Package::default();
    let ops = "agent/gitlab/operations.json";
    pkg.files
        .insert(ops.to_owned(), std::fs::read(root().join(ops)).unwrap());
    (m, pkg)
}

fn snapshot() -> (Manifest, Snapshot) {
    let (m, pkg) = package();
    let p = ActivePackage {
        digest: "d".into(),
        publisher: "aurora".into(),
        hooks_digest: None,
        manifest: m.clone(),
    };
    let g = std::collections::BTreeMap::from([("gitlab".to_owned(), agent_files(&m, &pkg))]);
    let c = compile_with_agent_files(&[p], &[], &[], 1, &g).unwrap();
    (m, Snapshot::from_slice(&c.json).unwrap())
}

/// Every tool of the app, with its group and whether it is a fallback.
fn tools(m: &Manifest) -> Vec<(String, bool, bool)> {
    let t = m.apps[0].tools.as_ref().unwrap();
    [(&t.read, false), (&t.write, true)]
        .into_iter()
        .flat_map(|(g, w)| {
            g.iter()
                .flat_map(move |g| g.items.iter().map(move |i| (i.id.clone(), w, i.fallback)))
        })
        .collect()
}

/// route id -> tool id.
fn route_tools(m: &Manifest) -> BTreeMap<String, String> {
    let t = m.apps[0].tools.as_ref().unwrap();
    [&t.read, &t.write]
        .into_iter()
        .flatten()
        .flat_map(|g| &g.items)
        .flat_map(|i| {
            i.routes
                .iter()
                .filter_map(|r| r.id.clone().map(|id| (id, i.id.clone())))
        })
        .collect()
}

/// The `api.json` for an account that allows the reads, asks for the writes and names no fallback.
fn rendered_json(m: &Manifest, snap: &Snapshot, ops: &operations::OperationsFile) -> Value {
    let named = |write: bool| -> BTreeSet<String> {
        tools(m)
            .into_iter()
            .filter(|(_, w, fb)| *w == write && !fb)
            .map(|(id, _, _)| id)
            .collect()
    };
    let account = AppAccount {
        id: "c_1".into(),
        label: "GitLab".into(),
        host: Some("gitlab.example.com".into()),
        base_path: None,
        service: None,
        access: GrantAccess::Custom {
            allow: named(false),
            ask: named(true),
        },
        webhook: None,
    };
    let r = render_with_operations(
        &snap.apps[0],
        &[],
        &[account],
        &m.package.version,
        &AppSkills::default(),
        Some(ops),
    );
    let v: Value = serde_json::from_str(&r.api_json.expect("api.json")).unwrap();
    assert!(
        v.get("truncated").is_none_or(|t| t == false),
        "api.json cut"
    );
    v
}

fn rendered(m: &Manifest, snap: &Snapshot, ops: &operations::OperationsFile) -> Vec<Value> {
    rendered_json(m, snap, ops)["operations"]
        .as_array()
        .unwrap()
        .clone()
}

fn shipped_ops() -> operations::OperationsFile {
    operations::parse(&std::fs::read(root().join("agent/gitlab/operations.json")).unwrap()).unwrap()
}

fn find<'a>(ops: &'a [Value], id: &str) -> &'a Value {
    ops.iter()
        .find(|o| o["id"] == id)
        .unwrap_or_else(|| panic!("{id} missing"))
}

#[test]
fn the_index_is_within_the_limits_and_every_operation_names_a_route() {
    let (m, _) = package();
    let ops = shipped_ops();
    let size = std::fs::metadata(root().join("agent/gitlab/operations.json"))
        .unwrap()
        .len() as usize;
    assert!(ops.operations.len() <= AGENT_OPERATIONS_MAX && size <= AGENT_OPERATIONS_FILE_MAX);
    let routes = route_tools(&m);
    for o in &ops.operations {
        let r = o
            .route
            .as_deref()
            .unwrap_or_else(|| panic!("{} has no route", o.id));
        assert!(routes.contains_key(r), "{}: `{r}` is no route", o.id);
        assert!(
            o.tool.is_none(),
            "{}: the tool follows from the route",
            o.id
        );
        let tool = &routes[r];
        assert!(
            tools(&m).iter().any(|(id, _, fb)| id == tool && !fb),
            "{}: a fallback's route is never advertised",
            o.id
        );
    }
    // About 176 reads in the named read families, plus the writes and the overlay.
    let reads = ops.operations.iter().filter(|o| o.method == "GET").count();
    assert!(reads >= 176, "{reads} reads");
}

#[test]
fn every_tool_of_1_20_0_is_still_a_route_or_replaced() {
    let (m, _) = package();
    let old: Manifest = {
        let y = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/previous/gitlab-1.20.0.yaml"),
        )
        .unwrap();
        Manifest::parse(&y, "9.9.9").unwrap()
    };
    let routes = route_tools(&m);
    let replaced: BTreeSet<String> = m.apps[0]
        .tools
        .as_ref()
        .unwrap()
        .read
        .iter()
        .chain(m.apps[0].tools.as_ref().unwrap().write.iter())
        .flat_map(|g| &g.items)
        .flat_map(|i| i.replaces.clone())
        .collect();
    for (id, _, _) in tools(&old) {
        let new_tools: BTreeSet<&String> = routes.get(&id).into_iter().collect();
        assert!(
            new_tools.len() == 1 || replaced.contains(&id),
            "{id} is neither a route of one tool nor replaced"
        );
        if OLD_TOOLS_REPLACED.contains(&id.as_str()) {
            assert!(replaced.contains(&id), "{id}");
        }
    }
}

/// The overlay's operations keep their ids; the gateway's matcher, told nothing, picks the same
/// route for each (a commit's route is told by its body, so the index names it).
#[test]
fn the_gateways_matcher_picks_the_route_an_operation_names() {
    let (m, snap) = snapshot();
    let shipped = shipped_ops();
    let mut unstated = shipped.clone();
    for o in &mut unstated.operations {
        o.tool = None;
        o.route = None;
    }
    let now = rendered(&m, &snap, &shipped);
    let matched = rendered(&m, &snap, &unstated);
    for o in &shipped.operations {
        let stated = find(&now, &o.id);
        assert_eq!(stated["route"], json!(o.route), "{}", o.id);
        assert_eq!(stated["source"], "package", "{}", o.id);
        let got = find(&matched, &o.id);
        if o.id == "create_commit" {
            assert_eq!(got["route"], Value::Null);
            continue;
        }
        assert_eq!(
            got["route"], stated["route"],
            "{}: another route takes it",
            o.id
        );
        assert_eq!(got["tool"], stated["tool"], "{}", o.id);
    }
}

#[test]
fn the_new_writes_are_named_with_their_tool_and_ask() {
    let (m, snap) = snapshot();
    let now = rendered(&m, &snap, &shipped_ops());
    let routes = route_tools(&m);
    for (id, tool) in NEW_ENTRIES {
        let op = find(&now, id);
        assert_eq!(op["tool"], tool, "{id}");
        assert_eq!(op["route"], id, "{id}");
        assert_eq!(routes[id], tool);
        assert_eq!(op["access"], json!({"A": "approval"}), "{id}");
        assert!(m.apps[0].approvals.contains_key(id), "{id} has no card");
    }
    // The old reads keep their ids under the new tools, allowed with the other reads.
    for (id, tool) in [
        ("list_branches", "read_code"),
        ("list_group_merge_requests", "read_issues_mrs"),
        ("search_group", "read_issues_mrs"),
        ("get_job_log", "read_pipelines"),
        ("get_current_user", "look_up"),
    ] {
        let op = find(&now, id);
        assert_eq!(
            (op["tool"].as_str(), op["method"].as_str()),
            (Some(tool), Some("GET")),
            "{id}"
        );
        assert_eq!(op["access"], json!({"A": "allowed"}), "{id}");
    }
    assert_eq!(find(&now, "approve_merge_request")["tool"], "review");
    assert_eq!(find(&now, "unapprove_merge_request")["tool"], "review");
    assert_eq!(find(&now, "merge_merge_request")["tool"], "merge");
    assert_eq!(find(&now, "delete_branch")["tool"], "delete_or_overwrite");
}

#[test]
fn unnamed_routes_are_listed_once_and_the_fallbacks_never() {
    let (m, snap) = snapshot();
    let v = rendered_json(&m, &snap, &shipped_ops());
    let list = v["operations"].as_array().unwrap();
    let ids: BTreeSet<&str> = list.iter().map(|o| o["id"].as_str().unwrap()).collect();
    assert_eq!(ids.len(), list.len(), "an id twice");
    // A route is reached by an operation that names it, else it has one catalogue entry.
    let named: BTreeSet<&str> = list.iter().filter_map(|o| o["route"].as_str()).collect();
    for (id, tool) in &route_tools(&m) {
        let fallback = tools(&m).iter().any(|(t, _, fb)| t == tool && *fb);
        assert_eq!(named.contains(id.as_str()), !fallback, "{id} of {tool}");
        let entry = list
            .iter()
            .any(|o| o["id"] == id.as_str() && o["source"] == "catalogue");
        let operation = list
            .iter()
            .any(|o| o["route"] == id.as_str() && o["source"] == "package");
        assert_eq!(entry || operation, !fallback, "{id} of {tool}");
        assert!(!(entry && operation), "{id} listed twice");
    }
    // A git route is a catalogue entry, called with an explicit path.
    assert_eq!(find(list, "git_fetch")["source"], "catalogue");
    assert_eq!(find(list, "git_push")["methods"], json!(["GET", "POST"]));
    assert_eq!(find(list, "git_push")["tool"], "change_code");
    assert_eq!(find(list, "git_push_delete")["tool"], "delete_or_overwrite");
    // What a request without an operation would meet: switched off, held.
    assert_eq!(v["fallbacks"]["other_reads"]["A"], "blocked");
    assert_eq!(v["fallbacks"]["other_changes"]["A"], "blocked");
    assert_eq!(v["untooled"]["A"], "blocked");
}

/// The top-level JSON body keys a card entry reads (`json: /title`, `json_count: /ids`, …).
fn card_keys(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::Object(o) => {
            for (k, x) in o {
                if matches!(k.as_str(), "json" | "json_count" | "variables")
                    && let Some(p) = x.as_str()
                {
                    out.insert(p.split('/').nth(1).unwrap_or_default().to_owned());
                }
                card_keys(x, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| card_keys(x, out)),
        _ => {}
    }
}

#[test]
fn every_body_key_a_write_card_reads_is_a_field_of_its_operation() {
    let (m, _) = package();
    let ops = shipped_ops();
    let mut checked = 0;
    // The hand-kept entries (the overlay): the generated ones follow the vendor's description.
    let overlay: BTreeSet<String> =
        operations::parse(&std::fs::read(root().join("overlay/operations.overlay.json")).unwrap())
            .unwrap()
            .operations
            .into_iter()
            .map(|o| o.id)
            .collect();
    // A DELETE of a file shares its route's card with the POST and the PUT, which read `content`
    // and `encoding`: members a delete never sends and so does not declare.
    for o in ops
        .operations
        .iter()
        .filter(|o| o.method != "GET" && overlay.contains(&o.id))
        .filter(|o| o.method != "DELETE" || o.route.as_deref() != Some("write_repository_file"))
    {
        let id = o.route.as_deref().unwrap();
        let Some(card) = m.apps[0].approvals.get(id) else {
            continue;
        };
        let declared: BTreeSet<&str> = o
            .body
            .iter()
            .flat_map(|b| b.fields.iter().map(|f| f.name.as_str()))
            .collect();
        // A commit's `actions` are nested: the whole body is passed with `--body @file`.
        if declared.is_empty() && o.body.is_some() {
            // Nested or long bodies (a commit's actions, a position) go with `--body @file`.
            continue;
        }
        let mut read = BTreeSet::new();
        card_keys(&serde_json::to_value(card).unwrap(), &mut read);
        for k in read {
            assert!(
                declared.contains(k.as_str()),
                "{id}: the card reads /{k}, which the operation does not declare"
            );
            checked += 1;
        }
    }
    assert!(checked >= 12, "only {checked} card keys seen");
    // A merge request into another project must not look like one into this project.
    let mr = ops
        .operations
        .iter()
        .find(|o| o.id == "create_merge_request")
        .unwrap();
    assert!(
        mr.body
            .as_ref()
            .unwrap()
            .fields
            .iter()
            .all(|f| f.name != "target_project_id")
    );
}

/// Withdrawing an approval sends nothing, and approving reads only `sha`.
#[test]
fn approving_reads_only_sha_and_withdrawing_nothing() {
    let (m, _) = package();
    let shipped = shipped_ops();
    let key = |id: &str| -> BTreeSet<String> {
        let mut read = BTreeSet::new();
        card_keys(
            &serde_json::to_value(m.apps[0].approvals.get(id).expect("a card")).unwrap(),
            &mut read,
        );
        read
    };
    let un = shipped
        .operations
        .iter()
        .find(|o| o.id == "unapprove_merge_request")
        .unwrap();
    assert!(un.body.is_none());
    assert!(key("unapprove_merge_request").is_empty());
    let ap = shipped
        .operations
        .iter()
        .find(|o| o.id == "approve_merge_request")
        .unwrap();
    let declared: BTreeSet<&str> = ap
        .body
        .iter()
        .flat_map(|b| b.fields.iter().map(|f| f.name.as_str()))
        .collect();
    assert_eq!(declared, BTreeSet::from(["sha"]));
    assert_eq!(
        key("approve_merge_request"),
        BTreeSet::from(["sha".to_owned()])
    );
}
