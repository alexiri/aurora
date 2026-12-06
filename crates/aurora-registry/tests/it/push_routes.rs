#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (P6-GL2-3, SEC-199) A push's update list picks the route: a delete, a tag update or a list
//! that is not read for certain never takes the milder route, whatever order the routes are
//! declared in.
use aurora_registry::identify::{identify_app, identify_route, needs_push_body};
use aurora_registry::index::Snapshot;
use aurora_registry::snapshot::{ActivePackage, compile};
use aurora_registry::{Manifest, validate};

const Z: &str = "0000000000000000000000000000000000000000";
const A: &str = "1111111111111111111111111111111111111111";
const B: &str = "2222222222222222222222222222222222222222";
const CT: &str = "application/x-git-receive-pack-request";

fn yaml(plain_first: bool, extra_card: bool) -> String {
    let change = r#"          - id: change_code
            name: Change code
            description: Push branches and new tags
            host: git.example.org
            path: "/**"
            methods: [GET, POST]
            routes:
              - { id: push_plain, path: "/*/*/**", methods: [GET, POST], git: push, push_updates: plain }
"#;
    let delete = r#"          - id: delete_or_overwrite
            name: Delete or overwrite
            description: Delete a branch or tag, or move a tag
            host: git.example.org
            path: "/**"
            methods: [POST]
            routes:
              - { id: push_destructive, path: "/*/*/**", methods: [POST], git: push, push_updates: destructive_or_unreadable }
"#;
    let (a, b) = if plain_first {
        (change, delete)
    } else {
        (delete, change)
    };
    let card = if extra_card {
        "      push_destructive: { title: Delete or overwrite, fields: [{ label: Branches and tags, source: push_updates }] }\n"
    } else {
        "      push_destructive: { title: Delete or overwrite, fields: [] }\n"
    };
    format!(
        r#"package: {{ id: git-pkg, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: aurora, name: Git }}
apps:
  - about: {{ id: forge, name: Forge }}
    connect:
      - id: open
        kind: fields
        fields: []
    hosts:
      - match: {{ host: git.example.org }}
        inject: []
    grants: {{ block_untooled: true }}
    tools:
      write:
        items:
{a}{b}    approvals:
      push_plain: {{ title: Change code, fields: [{{ label: Branches and tags, source: push_updates }}] }}
{card}"#
    )
}

fn snapshot(y: &str) -> Snapshot {
    let mut m = Manifest::parse(y, "0.1.0").unwrap_or_else(|e| panic!("{e:?}"));
    for a in &mut m.apps {
        a.agent = None;
    }
    let p = ActivePackage {
        manifest: m,
        digest: "d".into(),
        publisher: "aurora".into(),
        hooks_digest: None,
    };
    Snapshot::from_slice(&compile(&[p], &[], &[], 1).unwrap().json).unwrap()
}

fn pkt(d: &str) -> String {
    format!("{:04x}{d}", d.len() + 4)
}

fn list(cmds: &[(&str, &str, &str)]) -> Vec<u8> {
    let mut b = String::new();
    for (i, (o, n, name)) in cmds.iter().enumerate() {
        let caps = if i == 0 { "\0report-status" } else { "" };
        b += &pkt(&format!("{o} {n} {name}{caps}"));
    }
    b += "0000";
    b.into_bytes()
}

fn route(
    snap: &Snapshot,
    method: &str,
    path: &str,
    query: Option<&str>,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Option<String> {
    let m = identify_app(snap, "git.example.org", 443, path).unwrap();
    identify_route(
        &m,
        "git.example.org",
        443,
        path,
        query,
        method,
        body,
        false,
        headers,
        None,
    )
    .map(|i| i.route_id.to_owned())
}

fn post(snap: &Snapshot, headers: &[(&str, &str)], body: &[u8]) -> Option<String> {
    route(
        snap,
        "POST",
        "/o/r.git/git-receive-pack",
        None,
        headers,
        body,
    )
}

#[test]
fn a_push_takes_the_route_of_its_update_list_in_either_declaration_order() {
    for plain_first in [true, false] {
        let s = snapshot(&yaml(plain_first, true));
        let h = [("content-type", CT)];
        let want = |cmds: &[(&str, &str, &str)]| post(&s, &h, &list(cmds));
        let plain = Some("push_plain".to_owned());
        let strict = Some("push_destructive".to_owned());
        assert_eq!(want(&[(Z, A, "refs/heads/new")]), plain);
        assert_eq!(want(&[(A, B, "refs/heads/main")]), plain);
        assert_eq!(want(&[(Z, A, "refs/tags/v1")]), plain);
        assert_eq!(want(&[(Z, A, "refs/heads/tags/x")]), plain);
        assert_eq!(want(&[(A, Z, "refs/heads/gone")]), strict);
        assert_eq!(want(&[(A, Z, "refs/tags/v1")]), strict);
        assert_eq!(want(&[(A, B, "refs/tags/v1")]), strict);
        assert_eq!(want(&[(A, B, "refs/Tags/v1")]), strict);
        // a delete hidden among creates
        assert_eq!(
            want(&[
                (Z, A, "refs/heads/a"),
                (Z, A, "refs/heads/b"),
                (A, Z, "refs/heads/c")
            ]),
            strict
        );
        // the probe
        assert_eq!(post(&s, &h, b"0000"), plain);
        // not read for certain: wrong media type, encoding, truncated, no body, a certificate
        assert_eq!(
            post(
                &s,
                &[("content-type", "text/plain")],
                &list(&[(Z, A, "refs/heads/a")])
            ),
            strict
        );
        assert_eq!(post(&s, &[], &list(&[(Z, A, "refs/heads/a")])), strict);
        assert_eq!(
            post(
                &s,
                &[("content-type", CT), ("content-encoding", "br")],
                &list(&[(Z, A, "refs/heads/a")])
            ),
            strict
        );
        assert_eq!(
            post(
                &s,
                &[("content-type", CT), ("content-type", CT)],
                &list(&[(Z, A, "refs/heads/a")])
            ),
            strict
        );
        let full = list(&[(Z, A, "refs/heads/a")]);
        assert_eq!(post(&s, &h, &full[..full.len() - 4]), strict);
        assert_eq!(post(&s, &h, b""), strict);
        let cert = format!("{}{}0000", pkt("push-cert\0x"), pkt("push-cert-end\n"));
        assert_eq!(post(&s, &h, cert.as_bytes()), strict);
        // the discovery is the plain route's and carries nothing
        assert_eq!(
            route(
                &s,
                "GET",
                "/o/r.git/info/refs",
                Some("service=git-receive-pack"),
                &[],
                b""
            ),
            plain
        );
        // a body on a GET never makes it a push that deletes
        assert_eq!(
            route(
                &s,
                "GET",
                "/o/r.git/git-receive-pack",
                None,
                &h,
                &list(&[(A, Z, "refs/heads/x")])
            ),
            None
        );
    }
}

#[test]
fn only_a_push_that_a_push_updates_route_may_take_buffers_the_body() {
    let s = snapshot(&yaml(true, true));
    let m = identify_app(&s, "git.example.org", 443, "/o/r.git/git-receive-pack").unwrap();
    let n = |q, method, path| needs_push_body(&m, "git.example.org", 443, path, q, method);
    assert!(n(None, "POST", "/o/r.git/git-receive-pack"));
    assert!(!n(
        Some("service=git-receive-pack"),
        "GET",
        "/o/r.git/info/refs"
    ));
    assert!(!n(None, "POST", "/o/r.git/git-upload-pack"));
}

#[test]
fn the_linter_asks_for_both_routes_and_a_card_that_shows_the_list() {
    let codes = |y: &str| -> Vec<&'static str> {
        let m = Manifest::parse(y, "0.1.0").unwrap_or_else(|e| panic!("{e:?}"));
        validate::manifest(&m).into_iter().map(|v| v.code).collect()
    };
    assert!(
        codes(&yaml(true, true)).is_empty(),
        "{:?}",
        codes(&yaml(true, true))
    );
    assert_eq!(codes(&yaml(true, false)), ["push_updates_card_missing"]);
    // only one kind
    let y = yaml(true, true).replace("push_updates: destructive_or_unreadable", "git_unused: 1");
    assert!(Manifest::parse(&y, "0.1.0").is_err());
    let y = yaml(true, true).replace(", push_updates: destructive_or_unreadable", "");
    assert!(
        codes(&y).contains(&"push_updates_overlap"),
        "{:?}",
        codes(&y)
    );
    let y = yaml(true, true).replace(
        "push_updates: destructive_or_unreadable",
        "push_updates: plain",
    );
    assert!(
        codes(&y).contains(&"push_updates_overlap"),
        "{:?}",
        codes(&y)
    );
    // push_updates without git: push
    let y = yaml(true, true).replace("git: push, push_updates: plain", "push_updates: plain");
    assert!(
        codes(&y).contains(&"push_updates_without_push"),
        "{:?}",
        codes(&y)
    );
    // the card source on a route that is no push
    let y = yaml(true, true).replace(
        "push_plain: { title: Change code, fields: [{",
        "push_plain: { title: Change code, fields: [{ label: X, source: repository }, {",
    );
    assert!(codes(&y).is_empty());
}
