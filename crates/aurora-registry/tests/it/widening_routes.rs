//! An app upgrade reports what it loosens of a tool's `routes`, a card field's `at` and a body
//! check's `media_type`: each case compares two manifests that differ only in that respect.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use aurora_registry::Manifest;
use aurora_registry::diff::{Widening, widens};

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
    GRANTS
    tools:
      write:
        items:
          - id: move
            name: Move
            host: store.example.org
            path: "/**"
            methods: [POST, PUT]
            routes:
              - tail: "*.box/info/batch"
                methods: [POST]
                when_body: { member: operation, value: upload }
                refuse_query: true
                body_check: { json_only: true, media_type: application/vnd.store+json, allow_keys: [operation, objects] }
                answer_shape: { objects: [ { oid: string, links: { href: url } } ] }
              - { tail: "*.box/objects/*", methods: [PUT] }
    approvals:
      move:
        title: move
        fields:
          - { label: Page, at: "*.box/info/batch", source: query, name: page }
          - { label: Objects, at: "*.box/info/batch", source: body, steps: [ { json: /objects } ], whole: true }
          - { label: Id, source: tail_segment, tail: "*.box/objects/{}" }
"#;

const OPEN: &str = "grants: { block_untooled: false }";

fn yaml(grants: &str) -> String {
    BASE.replacen("GRANTS", grants, 1)
}

fn parse(y: &str) -> Manifest {
    Manifest::parse(y, "0.1.0").unwrap_or_else(|e| panic!("{e:?}"))
}

fn with(grants: &str, from: &str, to: &str) -> String {
    let base = yaml(grants);
    assert!(base.contains(from), "{from}");
    base.replacen(from, to, 1)
}

/// What the upgrade that replaces `from` by `to` widens, on an app that blocks untooled
/// requests.
fn change(from: &str, to: &str) -> Vec<Widening> {
    let blocked = "grants: { block_untooled: true }";
    widens(&parse(&yaml(blocked)), &parse(&with(blocked, from, to)))
}

/// The same change the other way round.
fn undo(from: &str, to: &str) -> Vec<Widening> {
    let blocked = "grants: { block_untooled: true }";
    widens(&parse(&with(blocked, from, to)), &parse(&yaml(blocked)))
}

fn kinds(w: &[Widening]) -> Vec<&'static str> {
    let mut k: Vec<&'static str> = w
        .iter()
        .map(|x| match x {
            Widening::ToolReach { .. } => "tool_reach",
            Widening::ToolEscape { .. } => "tool_escape",
            Widening::QueryCheck { .. } => "query_check",
            Widening::BodyCheck { dropped: true, .. } => "body_check_dropped",
            Widening::BodyCheck { dropped: false, .. } => "body_check_looser",
            Widening::JsonOnly { .. } => "json_only",
            Widening::Projection { .. } => "projection",
            Widening::CardRow { .. } => "card_row",
            Widening::CardCut { .. } => "card_cut",
            other => panic!("{other:?}"),
        })
        .collect();
    k.sort_unstable();
    k.dedup();
    k
}

#[test]
fn routes_unchanged_widen_nothing() {
    let m = parse(&yaml(OPEN));
    assert_eq!(widens(&m, &m), []);
    let shipped = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../plugins/builtin/gitlab/plugin.yaml"
    ))
    .unwrap();
    let m = parse(&shipped.replacen("min_core: 0.1.0", "min_core: 0.0.1", 1));
    assert_eq!(widens(&m, &m), []);
}

#[test]
fn a_route_that_takes_more_requests_is_reported() {
    let object = r#"- { tail: "*.box/objects/*", methods: [PUT] }"#;
    for (from, to) in [
        // A new route.
        (
            object,
            "- { tail: \"*.box/objects/*\", methods: [PUT] }\n              - { tail: \"*.box/locks\", methods: [POST] }",
        ),
        // A wider tail, a wider method list.
        (object, r#"- { tail: "*/objects/*", methods: [PUT] }"#),
        (object, r#"- { tail: "*.box/*/*", methods: [PUT] }"#),
        (
            object,
            r#"- { tail: "*.box/objects/*", methods: [PUT, POST] }"#,
        ),
    ] {
        assert!(kinds(&change(from, to)).contains(&"tool_reach"), "{to}");
    }
    let picked = "when_body: { member: operation, value: upload }";
    for to in [
        "when_body: { member: operation, value: download }",
        "when_body: { member: operation, value: upload, or_absent: true }",
        "when_body: { member: kind, value: upload }",
    ] {
        assert!(kinds(&change(picked, to)).contains(&"tool_reach"), "{to}");
    }
    let gone = "                when_body: { member: operation, value: upload }\n";
    assert_eq!(kinds(&change(gone, "")), ["tool_reach"]);
    // A narrower route takes nothing more, and with untooled requests blocked leaves nothing.
    assert_eq!(
        change(object, r#"- { tail: "*.box/objects/a*", methods: [PUT] }"#)
            .iter()
            .filter(|w| matches!(w, Widening::ToolReach { .. }))
            .count(),
        0
    );
}

#[test]
fn a_route_that_covers_less_lets_requests_escape_where_untooled_ones_are_sent() {
    let object = "              - { tail: \"*.box/objects/*\", methods: [PUT] }\n";
    for to in [
        "",
        "              - { tail: \"*.box/objects/a*\", methods: [PUT] }\n",
    ] {
        let w = widens(&parse(&yaml(OPEN)), &parse(&with(OPEN, object, to)));
        assert!(kinds(&w).contains(&"tool_escape"), "{to}: {w:?}");
    }
    // Routes where there were none: the tool covers less than before.
    let routes = yaml(OPEN);
    let start = routes.find("            routes:\n").unwrap();
    let end = routes.find("    approvals:\n").unwrap();
    let plain = format!("{}{}", &routes[..start], &routes[end..]);
    let w = widens(&parse(&plain), &parse(&routes));
    assert!(kinds(&w).contains(&"tool_escape"), "{w:?}");
    // And routes taken away widen the tool and lose what they held.
    let w = widens(&parse(&routes), &parse(&plain));
    let k = kinds(&w);
    for want in [
        "tool_reach",
        "query_check",
        "body_check_dropped",
        "projection",
    ] {
        assert!(k.contains(&want), "{want}: {w:?}");
    }
}

#[test]
fn a_route_that_holds_less_is_reported_and_one_that_holds_more_is_not() {
    let check = "                body_check: { json_only: true, media_type: application/vnd.store+json, allow_keys: [operation, objects] }\n";
    let shape =
        "                answer_shape: { objects: [ { oid: string, links: { href: url } } ] }\n";
    for (from, to, want) in [
        (
            "                refuse_query: true\n",
            "",
            vec!["query_check"],
        ),
        (check, "", vec!["body_check_dropped"]),
        (
            "json_only: true, media_type: application/vnd.store+json, ",
            "",
            vec!["body_check_looser", "json_only"],
        ),
        (
            "allow_keys: [operation, objects]",
            "allow_keys: [operation, objects, extra]",
            vec!["body_check_looser"],
        ),
        (
            "media_type: application/vnd.store+json, ",
            "",
            vec!["body_check_looser"],
        ),
        (
            "application/vnd.store+json",
            "application/vnd.other+json",
            vec!["body_check_looser"],
        ),
        (shape, "", vec!["projection"]),
        (
            "{ href: url }",
            "{ href: url, header: string }",
            vec!["projection"],
        ),
        ("{ href: url }", "{ href: string }", vec!["projection"]),
        (
            "oid: string, ",
            "oid: string, size: number, ",
            vec!["projection"],
        ),
    ] {
        assert_eq!(kinds(&change(from, to)), want, "{to:?}");
    }
    // Fewer members, an address where any text was, one more refusal: tighter.
    for (from, to) in [
        ("oid: string, ", ""),
        (
            "allow_keys: [operation, objects]",
            "allow_keys: [operation]",
        ),
    ] {
        assert_eq!(change(from, to), [], "{to:?}");
    }
    assert_eq!(undo("{ href: url }", "{ href: string }"), []);
}

/// A condition on a boolean is held as one on a text is: another value, or a body without the
/// member too, takes other requests.
#[test]
fn a_boolean_condition_that_changes_is_reported() {
    let picked = "when_body: { member: operation, value: upload }";
    let boolean = |value: &str| {
        parse(&with(
            "grants: { block_untooled: true }",
            picked,
            &format!("when_body: {{ member: force, value: {value} }}"),
        ))
    };
    for (was, now) in [
        ("false", "true"),
        ("true", "false"),
        ("false", "false, or_absent: true"),
        ("true", "true, or_absent: true"),
        // A text is not the boolean it spells.
        ("\"true\"", "true"),
    ] {
        let w = widens(&boolean(was), &boolean(now));
        assert!(kinds(&w).contains(&"tool_reach"), "{was} -> {now}: {w:?}");
    }
    assert_eq!(
        widens(&boolean("false, or_absent: true"), &boolean("false")),
        []
    );
}

/// The shipped release of a lock by force, moved into the tool for pushes, which does not ask:
/// that tool takes more, and the one rules and the ask by default named is gone.
#[test]
fn a_release_by_force_moved_into_a_tool_that_does_not_ask_is_reported() {
    let yaml = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/previous/gitlab-1.20.0.yaml"
    ))
    .unwrap();
    let old = parse(&yaml.replacen("min_core: 0.1.0", "min_core: 0.0.1", 1));
    let mut new = old.clone();
    let write = &mut new.apps[0]
        .tools
        .as_mut()
        .unwrap()
        .write
        .as_mut()
        .unwrap()
        .items;
    let at = write
        .iter()
        .position(|t| t.id == "git_lfs_force_unlock")
        .unwrap();
    let force = write.remove(at);
    assert!(force.approval.is_some());
    let push = write.iter_mut().find(|t| t.id == "git_lfs_push").unwrap();
    assert!(push.approval.is_none());
    push.routes.extend(force.routes);
    new.apps[0].approvals.remove("git_lfs_force_unlock");
    let w = widens(&old, &new);
    assert!(
        w.iter().any(|x| matches!(x,
            Widening::ToolReach { tool, what, .. }
                if tool == "git_lfs_push" && what.contains("*.git/info/lfs/locks/*/unlock"))),
        "{w:?}"
    );
    assert!(
        w.contains(&Widening::ToolEscape {
            app: "gitlab".to_owned(),
            tool: "git_lfs_force_unlock".to_owned(),
            removed: true,
        }),
        "{w:?}"
    );
}

#[test]
fn a_card_row_that_shows_on_fewer_requests_is_reported() {
    let id = r#"{ label: Id, source: tail_segment, tail: "*.box/objects/{}" }"#;
    let gained =
        r#"{ label: Id, at: "*.box/objects/*", source: tail_segment, tail: "*.box/objects/{}" }"#;
    assert_eq!(kinds(&change(id, gained)), ["card_row"]);
    assert_eq!(undo(id, gained), []);
    let at = r#"{ label: Objects, at: "*.box/info/batch","#;
    assert_eq!(
        kinds(&change(at, r#"{ label: Objects, at: "*.box/info/other","#)),
        ["card_row"]
    );
    assert_eq!(change(at, "{ label: Objects,"), []);
    // A query row limited to a route that takes no query is no loss.
    let page = "          - { label: Page, at: \"*.box/info/batch\", source: query, name: page }\n";
    assert_eq!(change(page, ""), []);
}
