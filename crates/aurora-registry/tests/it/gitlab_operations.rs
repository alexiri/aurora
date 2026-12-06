//! (FIX-336, D-558, `24 §5.4`) The GitLab package's typed operations as `api.json` shows them: the
//! operations that replaced a URI-pattern catalogue entry keep exactly that entry's tool, method,
//! read/write class and access per account; the entries that stay patterns are still patterns; and
//! every body field a write card reads is a field the operation declares.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::collections::BTreeSet;
use std::path::PathBuf;

use aurora_registry::app_folder::AppSkills;
use aurora_registry::app_folder::{AppAccount, GrantAccess, render_with_operations};
use aurora_registry::snapshot::{ActivePackage, Snapshot, agent_files, compile_with_agent_files};
use aurora_registry::{Manifest, Package, operations};
use serde_json::{Value, json};

/// (tool, write) of every operation that was a pattern entry before the package was 1.11.0.
const REPLACED: [(&str, &str, bool); 17] = [
    ("list_branches", "GET", false),
    ("list_commits", "GET", false),
    ("list_issue_notes", "GET", false),
    ("list_merge_request_notes", "GET", false),
    ("list_groups", "GET", false),
    ("search_projects", "GET", false),
    ("create_merge_request", "POST", true),
    ("update_merge_request", "PUT", true),
    ("merge_merge_request", "PUT", true),
    ("create_merge_request_note", "POST", true),
    ("create_issue_note", "POST", true),
    ("update_issue", "PUT", true),
    ("create_branch", "POST", true),
    ("delete_branch", "DELETE", true),
    ("create_pipeline", "POST", true),
    ("cancel_pipeline", "POST", true),
    ("create_commit", "POST", true),
];

/// Tools that stay URI patterns.
const PATTERNS: [&str; 7] = [
    "get_repository_file",
    "git_fetch",
    "git_lfs_fetch",
    "git_lfs_force_unlock",
    "git_lfs_push",
    "git_push",
    "write_repository_file",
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

fn tool_ids(m: &Manifest, write: bool) -> BTreeSet<String> {
    let t = m.apps[0].tools.as_ref().unwrap();
    let g = if write { &t.write } else { &t.read };
    g.iter()
        .flat_map(|g| g.items.iter().map(|i| i.id.clone()))
        .collect()
}

/// The `api.json` operations for an account whose grant allows every read tool and asks for every
/// write tool.
fn rendered(m: &Manifest, snap: &Snapshot, ops: &operations::OperationsFile) -> Vec<Value> {
    let account = AppAccount {
        id: "c_1".into(),
        label: "GitLab".into(),
        host: Some("gitlab.example.com".into()),
        base_path: None,
        service: None,
        access: GrantAccess::Custom {
            allow: tool_ids(m, false),
            ask: tool_ids(m, true),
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
    v["operations"].as_array().unwrap().clone()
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
fn the_merge_request_workflow_is_typed_and_keeps_its_tool_class_and_access() {
    let (m, snap) = snapshot();
    let shipped = shipped_ops();
    let now = rendered(&m, &snap, &shipped);
    // Before: with no typed operation, every tool is its catalogue pattern entry.
    let none = operations::parse(br#"{"format":"aurora.operations/1","operations":[]}"#).unwrap();
    let before = rendered(&m, &snap, &none);
    // The gateway's own matcher, told nothing about the tool the file states.
    let mut unstated = shipped.clone();
    for o in &mut unstated.operations {
        o.tool = None;
    }
    let matched = rendered(&m, &snap, &unstated);
    let (reads, writes) = (tool_ids(&m, false), tool_ids(&m, true));
    for (id, method, write) in REPLACED {
        let old = find(&before, id);
        assert_eq!(old["source"], "catalogue", "{id}");
        let new = find(&now, id);
        assert_eq!(new["source"], "package", "{id}");
        assert_eq!(new["tool"], id, "{id}");
        assert_eq!(new["method"], method, "{id}");
        assert_eq!(old["method"], method, "{id}");
        assert_eq!(new["access"], old["access"], "{id}: access changed");
        assert_eq!(
            new["access"],
            json!({"A": if write { "approval" } else { "allowed" }}),
            "{id}"
        );
        assert_eq!(writes.contains(id), write, "{id}");
        assert_eq!(reads.contains(id), !write, "{id}");
        assert_eq!(
            find(&matched, id)["tool"],
            id,
            "{id}: the gateway classifies this request as another tool"
        );
    }
    // Every operation of the file is the tool the gateway would pick for its request.
    for o in &shipped.operations {
        assert_eq!(
            find(&matched, &o.id)["tool"],
            o.tool.as_deref().unwrap(),
            "{}",
            o.id
        );
    }
    // What stays a pattern, and nothing else.
    let left: BTreeSet<&str> = now
        .iter()
        .filter(|o| o["source"] == "catalogue")
        .map(|o| o["id"].as_str().unwrap())
        .collect();
    assert_eq!(left, BTreeSet::from(PATTERNS));
    // A pattern entry with several methods names them all; any other entry carries no list.
    assert_eq!(
        find(&now, "write_repository_file")["methods"],
        json!(["POST", "PUT", "DELETE"])
    );
    assert_eq!(find(&now, "git_push")["methods"], json!(["GET", "POST"]));
    assert!(find(&now, "get_repository_file").get("methods").is_none());
    assert!(find(&now, "create_merge_request").get("methods").is_none());
}

/// The top-level JSON body keys a card entry reads (`json: /title`, `json_count: /ids`, …).
fn card_keys(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::Object(o) => {
            for (k, x) in o {
                if matches!(k.as_str(), "json" | "json_count")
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
    for (id, _, write) in REPLACED {
        let o = ops
            .operations
            .iter()
            .find(|o| o.id == id)
            .unwrap_or_else(|| panic!("{id} missing"));
        let declared: BTreeSet<&str> = o
            .body
            .iter()
            .flat_map(|b| b.fields.iter().map(|f| f.name.as_str()))
            .collect();
        // A commit's `actions` are nested: the whole body is passed with `--body @file`.
        if id == "create_commit" {
            assert!(o.body.is_some() && declared.is_empty());
            continue;
        }
        if !write {
            assert!(o.body.is_none(), "{id}");
            continue;
        }
        let Some(card) = m.apps[0].approvals.get(id) else {
            panic!("{id} has no card");
        };
        let mut read = BTreeSet::new();
        card_keys(&serde_json::to_value(card).unwrap(), &mut read);
        for k in read {
            // `create_pipeline`'s card also reads `ref` from the address; the body field is it.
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

/// (FIX-354) The two group-wide reads are typed reads with their own tool, allowed with the
/// other reads, declare a path `group` and no body, and the search needs a scope and a term.
#[test]
fn the_group_wide_reads_are_typed_reads_with_their_own_tool() {
    let (m, snap) = snapshot();
    let shipped = shipped_ops();
    let mut unstated = shipped.clone();
    for o in &mut unstated.operations {
        o.tool = None;
    }
    let now = rendered(&m, &snap, &shipped);
    let matched = rendered(&m, &snap, &unstated);
    for id in ["list_group_merge_requests", "search_group"] {
        let op = find(&now, id);
        assert_eq!(op["source"], "package", "{id}");
        assert_eq!(op["tool"], id, "{id}");
        assert_eq!(op["method"], "GET", "{id}");
        assert_eq!(op["access"], json!({"A": "allowed"}), "{id}");
        assert_eq!(find(&matched, id)["tool"], id, "{id}");
        assert!(tool_ids(&m, false).contains(id) && !tool_ids(&m, true).contains(id));
        let o = shipped.operations.iter().find(|o| o.id == id).unwrap();
        assert!(o.body.is_none(), "{id} declares a body");
    }
    let o = shipped
        .operations
        .iter()
        .find(|o| o.id == "search_group")
        .unwrap();
    let required: BTreeSet<&str> = o
        .params
        .iter()
        .filter(|p| p.required == Some(true))
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(required, BTreeSet::from(["group", "scope", "search"]));
}

/// (FIX-353) Withdrawing an approval is a typed write that sends nothing: no body fields, and a
/// card that reads no body.
#[test]
fn withdrawing_an_approval_is_a_typed_write_without_a_body() {
    let (m, snap) = snapshot();
    let shipped = shipped_ops();
    let mut unstated = shipped.clone();
    for o in &mut unstated.operations {
        o.tool = None;
    }
    let now = rendered(&m, &snap, &shipped);
    let matched = rendered(&m, &snap, &unstated);
    let id = "unapprove_merge_request";
    let op = find(&now, id);
    assert_eq!(op["source"], "package");
    assert_eq!(op["tool"], id);
    assert_eq!(op["method"], "POST");
    assert_eq!(op["access"], json!({"A": "approval"}));
    assert_eq!(find(&matched, id)["tool"], id);
    assert!(tool_ids(&m, true).contains(id) && !tool_ids(&m, false).contains(id));
    let o = shipped.operations.iter().find(|o| o.id == id).unwrap();
    assert!(o.body.is_none(), "{id} declares a body");
    let mut read = BTreeSet::new();
    card_keys(
        &serde_json::to_value(m.apps[0].approvals.get(id).expect("a card")).unwrap(),
        &mut read,
    );
    assert!(read.is_empty(), "{read:?}");
}

/// (FIX-352) Approving a merge request is a typed write like the merge: the gateway picks its tool
/// from the request, a grant that asks for writes asks for it, and its card reads only `sha`, a
/// field the operation declares.
#[test]
fn approving_a_merge_request_is_a_typed_write_with_its_own_card() {
    let (m, snap) = snapshot();
    let shipped = shipped_ops();
    let mut unstated = shipped.clone();
    for o in &mut unstated.operations {
        o.tool = None;
    }
    let now = rendered(&m, &snap, &shipped);
    let matched = rendered(&m, &snap, &unstated);
    let id = "approve_merge_request";
    let op = find(&now, id);
    assert_eq!(op["source"], "package");
    assert_eq!(op["tool"], id);
    assert_eq!(op["method"], "POST");
    assert_eq!(op["access"], json!({"A": "approval"}));
    assert_eq!(find(&matched, id)["tool"], id);
    assert!(tool_ids(&m, true).contains(id) && !tool_ids(&m, false).contains(id));
    let o = shipped.operations.iter().find(|o| o.id == id).unwrap();
    let declared: BTreeSet<&str> = o
        .body
        .iter()
        .flat_map(|b| b.fields.iter().map(|f| f.name.as_str()))
        .collect();
    assert_eq!(declared, BTreeSet::from(["sha"]));
    let mut read = BTreeSet::new();
    card_keys(
        &serde_json::to_value(m.apps[0].approvals.get(id).expect("a card")).unwrap(),
        &mut read,
    );
    assert_eq!(read, BTreeSet::from(["sha".to_owned()]));
}
