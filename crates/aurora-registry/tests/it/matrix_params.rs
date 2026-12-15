#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (FIX-380) `grants.refuse_matrix_params`: a write whose path has a `;` in any segment is
//! refused whatever tool would take it; a read is not; an upgrade that drops it is reported.
use aurora_registry::Manifest;
use aurora_registry::diff::{Widening, widens};
use aurora_registry::identify::{identify_app, identify_route, refused_path};
use aurora_registry::index::Snapshot;
use aurora_registry::snapshot::{ActivePackage, compile};

fn yaml(grants: &str) -> String {
    format!(
        r#"package: {{ id: store-pkg, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: aurora, name: Store }}
apps:
  - about: {{ id: store, name: Store }}
    connect:
      - id: open
        kind: fields
        fields: []
    hosts:
      - match: {{ host: store.example.org }}
        inject: []
    grants: {grants}
    tools:
      read:
        items:
          - {{ id: get_item, name: Get, host: store.example.org, path: /api/items/*, methods: [GET] }}
      write:
        items:
          - {{ id: edit_item, name: Edit, host: store.example.org, path: /api/items/*, methods: [PUT] }}
    approvals:
      edit_item: {{ title: Edit, fields: [] }}
"#
    )
}

fn parse(g: &str) -> Manifest {
    Manifest::parse(&yaml(g), "0.1.0").unwrap()
}

fn snap(m: &Manifest) -> Snapshot {
    let p = ActivePackage {
        manifest: m.clone(),
        digest: "d".into(),
        publisher: "aurora".into(),
        hooks_digest: None,
    };
    Snapshot::from_slice(&compile(&[p], &[], &[], 1).unwrap().json).unwrap()
}

fn refused(s: &Snapshot, path: &str, method: &str) -> bool {
    let m = identify_app(s, "store.example.org", 443, path).unwrap();
    refused_path(m.app, false, "store.example.org", 443, path, method).is_some()
}

#[test]
fn a_write_with_a_semicolon_anywhere_is_refused_and_a_read_is_not() {
    let s = snap(&parse("{ refuse_matrix_params: true }"));
    for path in [
        "/api/items/1;x=1",
        "/api;x=1/items/1",
        "/api/items;x=1/1",
        "/api/items/1/;x=1",
        "/api/items/;x=1",
        "/api/items/1%3Bx=1",
        "/api/items/1%3bx=1",
    ] {
        for method in ["PUT", "POST", "DELETE", "PATCH", "put", "PROPFIND"] {
            assert!(refused(&s, path, method), "{method} {path}");
        }
        for method in ["GET", "HEAD", "OPTIONS", "get"] {
            assert!(!refused(&s, path, method), "{method} {path}");
        }
    }
    // No `;`: nothing is refused by this rule.
    assert!(!refused(&s, "/api/items/1", "PUT"));
    assert!(!refused(&s, "/api/items/1%2Fx", "PUT"));
}

#[test]
fn without_the_option_nothing_changes() {
    let s = snap(&parse("{}"));
    assert!(!refused(&s, "/api/items/1;x=1", "PUT"));
    // and the key stays out of what the package compiles to
    let json = serde_json::to_string(&parse("{}").apps[0].grants).unwrap();
    assert!(!json.contains("matrix"), "{json}");
}

#[test]
fn the_refusal_names_the_method_and_the_reason() {
    let s = snap(&parse("{ refuse_matrix_params: true }"));
    let m = identify_app(&s, "store.example.org", 443, "/api/items/1;x=1").unwrap();
    let e = refused_path(
        m.app,
        false,
        "store.example.org",
        443,
        "/api/items/1;x=1",
        "put",
    )
    .unwrap();
    assert_eq!(e.methods, ["PUT"]);
    assert!(e.path.contains(';'));
}

#[test]
fn a_matrix_write_selects_no_tool() {
    let s = snap(&parse("{ refuse_matrix_params: true }"));
    let m = identify_app(&s, "store.example.org", 443, "/api/items/1;x=1").unwrap();
    let t = identify_route(
        &m,
        "store.example.org",
        443,
        "/api/items/1;x=1",
        None,
        "PUT",
        b"",
        false,
        &[],
        None,
    );
    assert!(t.is_none());
}

#[test]
fn turning_it_off_in_an_upgrade_is_a_widening() {
    let on = parse("{ refuse_matrix_params: true }");
    let off = parse("{}");
    let w = widens(&on, &off);
    assert!(
        matches!(&w[..], [Widening::Refusal { what, .. }] if what.contains(';')),
        "{w:?}"
    );
    assert!(widens(&off, &on).is_empty());
    assert!(widens(&on, &on).is_empty());
}
