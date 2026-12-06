//! (P6-GL2-5, `docs/24 §3.5`, §3.6, §5.4) Operations of an app whose tools have routes: the
//! `route` key (known, of its tool, never a fallback's), an operation under a refused path, and
//! `api.json` naming routes and the fallbacks' state.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::collections::BTreeSet;

use aurora_registry::app_folder::{AppAccount, AppSkills, GrantAccess, render_with_operations};
use aurora_registry::operations;
use aurora_registry::validate::agent_rules::archive_rules;
use aurora_registry::{Manifest, Package};

use super::agent_files::snapshot_with;

const FIXTURE: &str = include_str!("../../../../plugins/fixtures/fixture-fallbacks/plugin.yaml");

fn yaml() -> String {
    format!("{FIXTURE}    agent:\n      summary: \"Things.\"\n      operations: operations.json\n")
}

fn thing(extra: &str) -> String {
    format!(
        "{{\"id\":\"get_thing\",\"method\":\"GET\",\"path\":\"/api/v4/things/{{id}}\",\"summary\":\"One thing\",\
         \"params\":[{{\"name\":\"id\",\"in\":\"path\",\"required\":true,\"type\":\"integer\"}}]{extra}}}"
    )
}

fn file(ops: &[String]) -> String {
    format!(
        "{{\"format\":\"aurora.operations/1\",\"operations\":[{}]}}",
        ops.join(",")
    )
}

fn lint(ops: &str) -> Vec<&'static str> {
    let m = Manifest::parse(&yaml(), "99.0.0").unwrap();
    let mut pkg = Package::default();
    pkg.files.insert(
        "agent/store-demo/operations.json".into(),
        ops.as_bytes().to_vec(),
    );
    let mut v = Vec::new();
    archive_rules(&m, &pkg, &std::collections::HashMap::new(), &mut v);
    let mut codes: Vec<&'static str> = v
        .iter()
        .map(|x| x.code)
        .filter(|c| c.starts_with("agent_operations"))
        .collect();
    codes.sort_unstable();
    codes.dedup();
    codes
}

#[test]
fn a_route_must_be_the_apps_and_its_tools_and_never_a_fallbacks() {
    assert!(lint(&file(&[thing("")])).is_empty());
    assert_eq!(
        lint(&file(&[thing(",\"route\":\"no_such_route\"")])),
        ["agent_operations_route"]
    );
    // A stated route of another tool than the stated tool.
    assert_eq!(
        lint(&file(&[thing(
            ",\"route\":\"add_note\",\"tool\":\"merge\""
        )])),
        ["agent_operations_route"]
    );
    // A route of a fallback tool, stated or computed.
    assert_eq!(
        lint(&file(&[thing(",\"route\":\"api_write\"")])),
        ["agent_operations_fallback"]
    );
    let widget = "{\"id\":\"get_widget\",\"method\":\"GET\",\"path\":\"/api/v4/widgets/{id}\",\"summary\":\"x\",\
        \"params\":[{\"name\":\"id\",\"in\":\"path\",\"required\":true,\"type\":\"integer\"}]}";
    assert_eq!(lint(&file(&[widget.into()])), ["agent_operations_fallback"]);
}

#[test]
fn an_operation_under_a_refused_path_is_refused() {
    let put = "{\"id\":\"put_setting\",\"method\":\"PUT\",\"path\":\"/api/v4/settings/{id}\",\"summary\":\"x\",\
        \"params\":[{\"name\":\"id\",\"in\":\"path\",\"required\":true,\"type\":\"integer\"}]}";
    assert!(lint(&file(&[put.into()])).contains(&"agent_operations_refused"));
    // GET of the same path is not refused by that entry (it is a fallback's, so still not listed).
    let get = put.replace("PUT", "GET");
    assert_eq!(lint(&file(&[get])), ["agent_operations_fallback"]);
}

fn account(access: GrantAccess) -> AppAccount {
    AppAccount {
        id: "c_1".into(),
        label: "Main".into(),
        host: Some("api.store.example.test".into()),
        base_path: None,
        service: None,
        access,
        webhook: None,
    }
}

#[test]
fn api_json_names_routes_lists_unnamed_routes_and_states_the_fallbacks() {
    let s = snapshot_with(FIXTURE, &[], &[]);
    let ops = operations::parse(file(&[thing("")]).as_bytes()).unwrap();
    let json = |access: GrantAccess| -> serde_json::Value {
        let r = render_with_operations(
            &s.apps[0],
            &[],
            &[account(access)],
            "1.0.0",
            &AppSkills::default(),
            Some(&ops),
        );
        serde_json::from_str(&r.api_json.unwrap()).unwrap()
    };
    let v = json(GrantAccess::Full);
    let list = v["operations"].as_array().unwrap();
    let thing = list.iter().find(|o| o["id"] == "get_thing").unwrap();
    assert_eq!(thing["tool"], "read_things");
    assert_eq!(thing["route"], "read_things");
    // Every other route of a named tool has one catalogue entry; a fallback tool has none.
    let ids: Vec<&str> = list.iter().map(|o| o["id"].as_str().unwrap()).collect();
    assert!(
        ids.contains(&"merge") && ids.contains(&"add_note"),
        "{ids:?}"
    );
    assert!(
        !ids.contains(&"api_write") && !ids.contains(&"other_reads"),
        "{ids:?}"
    );
    // Other reads are switched off even under a full grant; other changes are held every time.
    assert_eq!(v["fallbacks"]["other_reads"]["A"], "blocked");
    assert_eq!(v["fallbacks"]["other_changes"]["A"], "approval");
    let names: BTreeSet<&str> = v["fallbacks"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(names, BTreeSet::from(["other_changes", "other_reads"]));
    // A rule that names the off tool is the only way it is on.
    let custom = GrantAccess::Custom {
        allow: BTreeSet::from(["other_reads".to_owned()]),
        ask: BTreeSet::new(),
    };
    assert_eq!(json(custom)["fallbacks"]["other_reads"]["A"], "allowed");
}
