#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (P6-GL2-2, docs/09 §3.4 Tools as capabilities) Matching order: refused paths, the named
//! tools, the near-miss rule, then the fallback tools. A request a named route nearly takes
//! never reaches a fallback.
use aurora_registry::diff::{Widening, widens};
use aurora_registry::identify::{identify_app, identify_route, refused_path, unmatched_tags};
use aurora_registry::index::Snapshot;
use aurora_registry::snapshot::{ActivePackage, compile};
use aurora_registry::Manifest;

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
    grants: { block_untooled: true, refuse_format_suffix: true }
    refuse:
      paths:
        - { methods: [POST, PUT, PATCH, DELETE], path: "/api/v4/settings/**" }
        - { methods: [GET], path: "/api/v4/keys/*" }
        - { methods: [POST], path: "/api/v4/tokens/*/revoke" }
    tools:
      read:
        items:
          - id: read_things
            name: Read things
            description: Things
            host: store.example.org
            path: "/api/v4/things/**"
            methods: [GET]
          - id: other_reads
            name: Other reads
            description: Any other read
            default: off
            fallback: true
            host: store.example.org
            path: "/api/v4/**"
            methods: [GET]
      write:
        items:
          - id: merge
            name: Merge
            description: Merge a thing
            host: store.example.org
            path: "/api/v4/things/*/merge"
            methods: [PUT]
            number_segments: [4]
          - id: other_changes
            name: Other changes
            description: Any other change
            approval: always
            fallback: true
            host: store.example.org
            path: "/api/v4/**"
            methods: [POST, PUT, PATCH, DELETE]
    approvals:
      merge: { title: Merge a thing, fields: [] }
      other_changes: { title: A request with no description, raw: true }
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

/// `(tool, near)`: the tool the request took and whether a named route nearly took it.
fn took(snap: &Snapshot, path: &str, method: &str) -> (Option<String>, bool, bool) {
    let m = identify_app(snap, "store.example.org", 443, path).unwrap();
    let tool = identify_route(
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
    .map(|i| i.tool.id.clone());
    let u = unmatched_tags(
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
    );
    (tool, u.near.is_some(), u.tags.path_refused)
}

fn tool_of(snap: &Snapshot, path: &str, method: &str) -> Option<String> {
    took(snap, path, method).0
}

fn with_graphql() -> Snapshot {
    let y = BASE
        .replacen(
            "          - id: other_changes",
            "          - id: notes\n            name: Notes\n            description: Notes\n            host: store.example.org\n            path: \"/graphql\"\n            methods: [POST]\n            routes:\n              - { id: add_note, path: \"/graphql\", methods: [POST], graphql: mutation, graphql_fields: [addNote] }\n          - id: other_changes",
            1,
        )
        .replacen(
            "            host: store.example.org\n            path: \"/api/v4/**\"\n            methods: [POST, PUT, PATCH, DELETE]",
            "            host: store.example.org\n            path: \"/**\"\n            methods: [POST, PUT, PATCH, DELETE]\n            routes:\n              - { id: api_write, path: \"/api/v4/**\" }\n              - { id: graphql_any, path: \"/graphql\", methods: [POST], graphql: mutation }",
            1,
        )
        .replacen("other_changes: { title: A request with no description, raw: true }", "other_changes: { title: A request with no description, raw: true }\n      graphql_any: { title: A GraphQL request, raw: true }", 1);
    snapshot(&manifest(&y))
}

fn gql(snap: &Snapshot, body: &str, headers: &[(&str, &str)]) -> Option<(String, String)> {
    let m = identify_app(snap, "store.example.org", 443, "/graphql").unwrap();
    identify_route(
        &m,
        "store.example.org",
        443,
        "/graphql",
        None,
        "POST",
        body.as_bytes(),
        false,
        headers,
        None,
    )
    .map(|i| (i.tool.id.clone(), i.route_id.to_owned()))
}

#[test]
fn a_graphql_field_route_takes_only_a_document_read_for_certain_and_the_catch_all_the_rest() {
    let snap = with_graphql();
    let json = [("content-type", "application/json")];
    let pair = |t: &str, r: &str| Some((t.to_owned(), r.to_owned()));
    assert_eq!(
        gql(&snap, r#"{"query":"mutation { n: addNote(id: 1) { id } }"}"#, &json),
        pair("notes", "add_note")
    );
    // Everything else that is a mutation goes to the fallback's catch-all.
    for (body, headers) in [
        (r#"{"query":"mutation { addNote { id } __typename }"}"#, &json[..]),
        (r#"{"query":"mutation { deleteAll { id } }"}"#, &json[..]),
        (r#"{"query":"mutation { ... on M { addNote { id } } }"}"#, &json[..]),
        (r#"[{"query":"mutation { addNote { id } }"}]"#, &json[..]),
        (r#"{"query":"mutation { addNote { id } }"}"#, &[("content-type", "text/plain")][..]),
        (r#"{"query":"mutation { addNote { id } }"}"#, &[][..]),
        (
            r#"{"query":"mutation { addNote { id } }"}"#,
            &[("content-type", "application/json"), ("content-encoding", "gzip")][..],
        ),
    ] {
        assert_eq!(gql(&snap, body, headers), pair("other_changes", "graphql_any"), "{body} {headers:?}");
    }
}

#[test]
fn a_named_route_beats_the_fallback_that_is_declared_after_it() {
    let snap = snapshot(&manifest(BASE));
    assert_eq!(tool_of(&snap, "/api/v4/things/5/merge", "PUT").as_deref(), Some("merge"));
    assert_eq!(tool_of(&snap, "/api/v4/things/5", "GET").as_deref(), Some("read_things"));
}

#[test]
fn what_no_named_route_could_be_goes_to_the_fallback_of_its_group() {
    let snap = snapshot(&manifest(BASE));
    assert_eq!(tool_of(&snap, "/api/v4/users", "GET").as_deref(), Some("other_reads"));
    assert_eq!(tool_of(&snap, "/api/v4/users", "POST").as_deref(), Some("other_changes"));
    // Another host of the app, or an address outside the API: no fallback takes it.
    assert_eq!(tool_of(&snap, "/web/page", "GET"), None);
}

#[test]
fn a_near_miss_is_refused_and_never_falls_through_to_a_fallback() {
    let snap = snapshot(&manifest(BASE));
    for path in [
        "/api/v4/things/5/merge.json",
        "/api/v4/things/5/merge.JSON",
        "/api/v4/things/007/merge",
        "/api/v4/things/1.5/merge",
        "/api/v4/things/1%2E5/merge",
        "/api/v4/things/5%2Ejson/merge",
    ] {
        let (tool, near, _) = took(&snap, path, "PUT");
        assert_eq!(tool, None, "{path} must not reach a fallback");
        assert!(near, "{path} is a near miss of Merge");
    }
}

#[test]
fn a_request_that_is_no_near_miss_is_not_refused_as_one() {
    let snap = snapshot(&manifest(BASE));
    // Another method: not a near miss of Merge (PUT), so the fallback of that method takes it.
    let (tool, near, _) = took(&snap, "/api/v4/things/007/merge", "POST");
    assert!(!near);
    assert_eq!(tool.as_deref(), Some("other_changes"));
}

#[test]
fn a_refused_path_takes_no_tool_whatever_the_fallbacks_say() {
    let snap = snapshot(&manifest(BASE));
    for (path, method) in [
        ("/api/v4/settings/x", "POST"),
        ("/api/v4/settings", "DELETE"),
        ("/api/v4/keys/1", "GET"),
        // Leading zeros and suffixes do not escape a `*`.
        ("/api/v4/keys/007", "GET"),
        ("/api/v4/keys/1.json", "GET"),
        ("/api/v4/settings/x.json", "PUT"),
        // The suffix taken off the last segment of the address the entry names.
        ("/api/v4/tokens/3/revoke.json", "POST"),
        ("/api/v4/tokens/3/revoke%2Ejson", "POST"),
    ] {
        let (tool, _, refused) = took(&snap, path, method);
        assert_eq!(tool, None, "{method} {path}");
        assert!(refused, "{method} {path}");
    }
    // The nearest request they do not take.
    for (path, method) in [("/api/v4/settings/x", "GET"), ("/api/v4/keys/1", "POST")] {
        assert!(!took(&snap, path, method).2, "{method} {path}");
    }
}

#[test]
fn refused_path_reports_the_entry_that_refuses() {
    let snap = snapshot(&manifest(BASE));
    let m = identify_app(&snap, "store.example.org", 443, "/api/v4/keys/1").unwrap();
    let e = refused_path(m.app, false, "store.example.org", 443, "/api/v4/keys/1", "get").unwrap();
    assert_eq!(e.path, "/api/v4/keys/*");
}

#[test]
fn an_upgrade_that_drops_default_off_or_always_or_a_refused_path_is_a_widening() {
    let old = manifest(BASE);
    let weaker = manifest(
        &BASE
            .replacen("            default: off\n", "", 1)
            .replacen("            approval: always\n", "", 1)
            .replacen("        - { methods: [GET], path: \"/api/v4/keys/*\" }\n", "", 1),
    );
    let w = widens(&old, &weaker);
    let defaults: Vec<_> = w
        .iter()
        .filter(|x| matches!(x, Widening::DefaultWidened { .. }))
        .collect();
    assert_eq!(defaults.len(), 2, "{w:?}");
    assert!(w.iter().any(|x| matches!(x, Widening::Refusal { .. })), "{w:?}");
    // A refused path narrowed in `methods` or `path` is one too; the same entry is not.
    assert!(widens(&old, &old).is_empty());
    let narrower = manifest(&BASE.replacen("path: \"/api/v4/settings/**\"", "path: \"/api/v4/settings/x\"", 1));
    assert!(widens(&old, &narrower).iter().any(|x| matches!(x, Widening::Refusal { .. })));
}
