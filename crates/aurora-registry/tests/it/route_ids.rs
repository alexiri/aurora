#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (P6-GL2-1, docs/09 §3.4 Tools as capabilities) A tool holds routes with ids: identification
//! picks `(tool, route)` in declaration order, the linter checks ids, the snapshot keeps the
//! order, and an upgrade is compared per route. The rule they serve: a tool is what a person
//! decides about; a route is evidence and technical checks.
use aurora_registry::diff::{Widening, old_tools_of, widens};
use aurora_registry::identify::{identify_app, identify_route};
use aurora_registry::index::Snapshot;
use aurora_registry::snapshot::{ActivePackage, compile};
use aurora_registry::{Manifest, validate};

const BASE: &str = r#"package: { id: store-pkg, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: aurora, name: Store }
apps:
  - about: { id: store, name: Store }
    connect:
      - id: open
        kind: fields
        fields: []
    hosts:
      - match: { host: store.example.org }
        inject: []
    grants: { block_untooled: true }
    tools:
      read:
        items:
          - id: browse
            name: Browse
            description: Look at things in the store
            host: store.example.org
            path: "/api/**"
            methods: [GET, POST]
            routes:
              - { id: list_things, path: "/api/things", methods: [GET] }
              - { id: get_thing, path: "/api/things/*" }
              - { id: search, path: "/api/search", methods: [POST] }
          - id: later
            name: Later
            host: store.example.org
            path: "/api/things"
            methods: [GET]
    approvals:
      get_thing: { title: Get a thing, fields: [] }
"#;

fn manifest(y: &str) -> Manifest {
    let mut m = Manifest::parse(y, "0.1.0").unwrap_or_else(|e| panic!("{e:?}"));
    for a in &mut m.apps {
        a.agent = None;
    }
    m
}

fn snapshot(m: &Manifest) -> Snapshot {
    let p = ActivePackage {
        manifest: m.clone(),
        digest: "d".into(),
        publisher: "aurora".into(),
        hooks_digest: None,
    };
    Snapshot::from_slice(&compile(&[p], &[], &[], 1).unwrap().json).unwrap()
}

fn took(snap: &Snapshot, path: &str, method: &str) -> Option<(String, String)> {
    let m = identify_app(snap, "store.example.org", 443, path).unwrap();
    identify_route(
        &m,
        "store.example.org",
        443,
        path,
        None,
        method,
        b"",
        false,
        &[],
        None,
    )
    .map(|i| (i.tool.id.clone(), i.route_id.to_owned()))
}

fn codes(y: &str) -> Vec<&'static str> {
    validate::manifest(&manifest(y))
        .into_iter()
        .map(|v| v.code)
        .collect()
}

fn with(from: &str, to: &str) -> String {
    assert!(BASE.contains(from), "{from}");
    BASE.replacen(from, to, 1)
}

#[test]
fn a_request_identifies_its_tool_and_route_in_declaration_order() {
    let snap = snapshot(&manifest(BASE));
    let pair = |t: &str, r: &str| Some((t.to_owned(), r.to_owned()));
    assert_eq!(
        took(&snap, "/api/things", "GET"),
        pair("browse", "list_things")
    );
    assert_eq!(
        took(&snap, "/api/things/7", "GET"),
        pair("browse", "get_thing")
    );
    assert_eq!(took(&snap, "/api/search", "POST"), pair("browse", "search"));
    // The same path on a tool declared later is not reached: the first tool's route wins.
    assert_ne!(took(&snap, "/api/things", "GET").unwrap().0, "later");
    // A method no route of the tool takes is no route of it.
    assert_eq!(took(&snap, "/api/search", "GET"), None);
}

#[test]
fn a_tool_without_routes_is_one_route_with_its_own_id() {
    let y = with(
        "path: \"/api/**\"\n            methods: [GET, POST]\n            routes:\n              - { id: list_things, path: \"/api/things\", methods: [GET] }\n              - { id: get_thing, path: \"/api/things/*\" }\n              - { id: search, path: \"/api/search\", methods: [POST] }\n",
        "path: \"/api/**\"\n            methods: [GET, POST]\n",
    );
    let snap = snapshot(&manifest(&y));
    assert_eq!(
        took(&snap, "/api/things", "GET"),
        Some(("browse".into(), "browse".into()))
    );
}

#[test]
fn the_snapshot_keeps_routes_in_declaration_order() {
    let m = manifest(BASE);
    let p = ActivePackage {
        manifest: m,
        digest: "d".into(),
        publisher: "aurora".into(),
        hooks_digest: None,
    };
    let json = String::from_utf8(compile(&[p], &[], &[], 1).unwrap().json).unwrap();
    let at = |id: &str| {
        json.find(&format!("\"id\":\"{id}\""))
            .unwrap_or_else(|| panic!("{id}"))
    };
    assert!(at("list_things") < at("get_thing") && at("get_thing") < at("search"));
}

#[test]
fn the_shipped_packages_serialize_routes_as_before() {
    // Their routes carry none of the newer keys, so a snapshot of them is unchanged.
    let old = [
        "tail",
        "methods",
        "when_body",
        "refuse_query",
        "body_check",
        "answer_shape",
        "own_server_actions",
    ];
    let mut seen = 0;
    // (GitLab 2.0.0 uses the newer keys: its last package without them is the 1.20.0 fixture.)
    for (pkg, file) in [
        (
            "gitlab-1.20.0",
            format!(
                "{}/tests/fixtures/previous/gitlab-1.20.0.yaml",
                env!("CARGO_MANIFEST_DIR")
            ),
        ),
        (
            "github-2.9.0",
            format!(
                "{}/tests/fixtures/previous/github-2.9.0.yaml",
                env!("CARGO_MANIFEST_DIR")
            ),
        ),
    ] {
        let m = Manifest::parse(&std::fs::read_to_string(file).unwrap(), "9.9.9").unwrap();
        for a in &m.apps {
            let tools = a.tools.iter().flat_map(|t| [&t.read, &t.write]).flatten();
            for r in tools.flat_map(|g| &g.items).flat_map(|t| &t.routes) {
                let v = serde_json::to_value(r).unwrap();
                for k in v.as_object().unwrap().keys() {
                    assert!(old.contains(&k.as_str()), "{pkg}: {k}");
                }
                seen += 1;
            }
        }
    }
    assert!(seen > 0);
}

#[test]
fn the_linter_checks_route_ids_and_paths() {
    for (from, to, code) in [
        (
            "{ id: get_thing, path: \"/api/things/*\" }",
            "{ path: \"/api/things/*\" }",
            "route_id_missing",
        ),
        (
            "{ id: get_thing, path:",
            "{ id: list_things, path:",
            "route_id_duplicate",
        ),
        (
            "{ id: get_thing, path:",
            "{ id: later, path:",
            "route_id_clash",
        ),
        (
            "{ id: get_thing, path:",
            "{ id: Get-Thing, path:",
            "route_id_invalid",
        ),
        (
            "{ id: get_thing, path: \"/api/things/*\" }",
            "{ id: get_thing, path: \"/api/things/*\", tail: \"x\" }",
            "route_path_or_tail",
        ),
        (
            "{ id: get_thing, path: \"/api/things/*\" }",
            "{ id: get_thing, path: \"/elsewhere\" }",
            "route_outside_tool",
        ),
        (
            "            description: Look at things in the store\n",
            "",
            "tool_description_required",
        ),
        (
            "      get_thing: { title",
            "      nothing: { title",
            "approval_route_unknown",
        ),
    ] {
        assert!(
            codes(BASE)
                .iter()
                .all(|c| !c.starts_with("route_") && !c.starts_with("tool_description")),
            "{:?}",
            codes(BASE)
        );
        let found = codes(&with(from, to));
        assert!(found.contains(&code), "{code}: {found:?}");
    }
    let many: String = (0..65)
        .map(|i| format!("              - {{ id: r{i}, path: \"/api/x{i}\", methods: [GET] }}\n"))
        .collect();
    let y = with(
        "              - { id: list_things, path: \"/api/things\", methods: [GET] }\n",
        &many,
    );
    assert!(codes(&y).contains(&"tool_routes"));
}

#[test]
fn routes_added_moved_widened_and_narrowed_are_compared_per_route() {
    let widen = |old: &str, new: &str| widens(&manifest(old), &manifest(new));
    let route_added = |w: &[Widening]| {
        w.iter()
            .filter_map(|x| match x {
                Widening::RouteAdded { route, from, .. } => Some((route.clone(), from.clone())),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    // A route added to an existing tool.
    let more = with(
        "              - { id: search,",
        "              - { id: extra, path: \"/api/extra\", methods: [GET] }\n              - { id: search,",
    );
    assert_eq!(
        route_added(&widen(BASE, &more)),
        vec![("extra".to_owned(), None)]
    );
    // Taking a route away or narrowing it reports nothing of that kind.
    assert!(route_added(&widen(&more, BASE)).is_empty());
    let narrow = with(
        "{ id: search, path: \"/api/search\", methods: [POST] }",
        "{ id: search, path: \"/api/search\", methods: [POST], refuse_query: true }",
    );
    assert!(
        widen(BASE, &narrow).is_empty(),
        "{:?}",
        widen(BASE, &narrow)
    );
    // A route widened in the path it takes.
    let wide = with(
        "{ id: search, path: \"/api/search\"",
        "{ id: search, path: \"/api/*\"",
    );
    assert!(
        widen(BASE, &wide)
            .iter()
            .any(|w| matches!(w, Widening::ToolReach { what, .. } if what.contains("search")))
    );
    // A route of a new tool that took the id of an old tool: moved.
    let old = with(
        "          - id: later",
        "          - id: moved_in\n            name: M\n            host: store.example.org\n            path: \"/api/moved\"\n            methods: [GET]\n          - id: later",
    );
    let new = with(
        "              - { id: search,",
        "              - { id: moved_in, path: \"/api/moved\", methods: [GET] }\n              - { id: search,",
    );
    let moved = route_added(&widen(&old, &new));
    assert_eq!(
        moved,
        vec![("moved_in".to_owned(), Some("moved_in".to_owned()))]
    );
    // Old tool ids each new tool's routes equal.
    let map = old_tools_of(&manifest(&new), &manifest(&old));
    assert_eq!(map["browse"], ["moved_in".to_owned()].into_iter().collect());
    // A tool keeps itself: an old-style tool's route id is its id.
    assert_eq!(map["later"], ["later".to_owned()].into_iter().collect());
    // A request an old route took that no route of the tool takes any more escapes.
    let gone = with(
        "              - { id: search, path: \"/api/search\", methods: [POST] }\n",
        "",
    );
    // (On an app that lets untooled requests go: with `block_untooled` they are refused.)
    let open = |y: &str| y.replacen("block_untooled: true", "block_untooled: false", 1);
    assert!(
        widen(&open(BASE), &open(&gone))
            .iter()
            .any(|w| matches!(w, Widening::ToolEscape { tool, .. } if tool == "browse"))
    );
}

#[test]
fn a_route_host_is_held_to_the_rules_of_a_tool_host() {
    let route = "{ id: get_thing, path: \"/api/things/*\" }";
    let with_host = |h: &str| {
        with(
            route,
            &format!("{{ id: get_thing, path: \"/api/things/*\", host: \"{h}\" }}"),
        )
    };
    assert!(
        !codes(&with_host("store.example.org"))
            .iter()
            .any(|c| c.contains("host")),
        "a covered host is fine"
    );
    for (host, code) in [
        ("other.example.org", "tool_host_uncovered"),
        ("bad host", "host_pattern_invalid"),
        ("{connection}", "connection_placeholder_misuse"),
        ("{instance}", "instance_placeholder_misuse"),
    ] {
        let found = codes(&with_host(host));
        assert!(found.contains(&code), "{host}: {code}: {found:?}");
    }
}
