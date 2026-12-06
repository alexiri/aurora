#![allow(clippy::unwrap_used)]
//! (P6-GL2-1) A tool is what a person decides about; a route is evidence. A target that names a
//! route id of a tool matches nothing; one that names the tool matches every route of it.
use aurora_policy::rule::Target;
use aurora_policy::{RequestFacts, RequestIdentity};

fn facts(route: &str) -> RequestFacts {
    let mut f: RequestFacts = serde_json::from_value(serde_json::json!({
        "host": "store.example.org", "port": 443, "path": "/api/things", "method": "GET",
        "identity": serde_json::to_value(RequestIdentity::default()).unwrap(),
    }))
    .unwrap();
    f.app_id = Some("store".into());
    f.tool_id = Some("browse".into());
    f.route_id = Some(route.into());
    f
}

fn target(tool: &str) -> Target {
    Target::App {
        app_id: "store".into(),
        tools: Some(vec![tool.into()]),
    }
}

#[test]
fn a_target_naming_a_route_id_matches_nothing_and_one_naming_the_tool_every_route() {
    for route in ["list_things", "get_thing", "search"] {
        let f = facts(route);
        assert!(target("browse").matches(&f), "{route}");
        assert!(!target(route).matches(&f), "{route}");
        assert!(!target(route).names_tool("browse"));
    }
}
