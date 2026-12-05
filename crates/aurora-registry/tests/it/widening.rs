//! An app upgrade reports when it drops a protection or widens a tool: each case compares two
//! manifests that differ only in that respect.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use aurora_registry::Manifest;
use aurora_registry::diff::{Widening, widens};

const BASE: &str = r#"package: { id: boxes-pkg, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: aurora, name: Boxes }
apps:
  - about: { id: boxes, name: Boxes }
    connect:
      - id: open
        kind: fields
        fields: []
    hosts:
      - match: { host: boxes.example.org }
        inject: []
    grants: { block_untooled: true, custom_only: true }
    tools:
      read:
        items:
          - { id: list, name: List, host: boxes.example.org, path: "/boxes/*", methods: [GET], project: ["$.id", "$.name"] }
          - { id: fetch, name: Fetch, host: boxes.example.org, path: "/**", methods: [POST], git: fetch, except_path: "/api/**" }
      write:
        items:
          - { id: create, name: Create, host: boxes.example.org, path: "/api/boxes", methods: [POST], approval: ask, refuse_query: true, body_check: { allow_keys: [title, labels], only_keys: { labels: [team] }, json_only: true } }
          - { id: remove, name: Remove, host: boxes.example.org, path: "/api/boxes/*", methods: [DELETE] }
    approvals:
      create:
        title: Create a box
        lookups:
          owner:
            vars: { id: { source: path, segment: 3, pattern: "^[0-9]{1,6}$" } }
            get: "/api/owners/{id}"
            take: { name: /name }
        lookup_required: true
        fields:
          - { label: Title, source: body, steps: [ { json: /title } ] }
          - { label: Message, source: body, steps: [ { json: /message } ], whole: true }
"#;

fn parse(y: &str) -> Manifest {
    Manifest::parse(y, "0.1.0").unwrap_or_else(|e| panic!("{e:?}"))
}

fn with(from: &str, to: &str) -> String {
    assert!(BASE.contains(from), "{from}");
    BASE.replacen(from, to, 1)
}

/// What upgrading [`BASE`] to `BASE` with `from` replaced by `to` widens.
fn change(from: &str, to: &str) -> Vec<Widening> {
    widens(&parse(BASE), &parse(&with(from, to)))
}

/// The same change the other way round: the upgrade that undoes it.
fn undo(from: &str, to: &str) -> Vec<Widening> {
    widens(&parse(&with(from, to)), &parse(BASE))
}

fn app() -> String {
    "boxes".to_owned()
}

fn tool(t: &str) -> String {
    t.to_owned()
}

fn reach(t: &str, what: &str) -> Widening {
    Widening::ToolReach {
        app: app(),
        tool: tool(t),
        what: what.to_owned(),
    }
}

#[test]
fn no_change_widens_nothing() {
    assert_eq!(widens(&parse(BASE), &parse(BASE)), []);
}

#[test]
fn dropping_block_untooled_is_reported_and_adding_it_is_not() {
    let (from, to) = (
        "block_untooled: true, custom_only: true",
        "custom_only: false",
    );
    assert_eq!(
        change(from, to),
        [
            Widening::Untooled { app: app() },
            Widening::FullGrants { app: app() }
        ]
    );
    assert_eq!(undo(from, to), []);
}

#[test]
fn dropping_custom_only_is_reported_and_adding_it_is_not() {
    let (from, to) = (", custom_only: true }", " }");
    assert_eq!(change(from, to), [Widening::FullGrants { app: app() }]);
    assert_eq!(undo(from, to), []);
}

#[test]
fn dropping_a_body_check_is_reported_and_adding_one_is_not() {
    let from = ", body_check: { allow_keys: [title, labels], only_keys: { labels: [team] }, json_only: true }";
    assert_eq!(
        change(from, ""),
        [Widening::BodyCheck {
            app: app(),
            tool: tool("create"),
            dropped: true
        }]
    );
    assert_eq!(undo(from, ""), []);
}

#[test]
fn a_looser_body_check_is_reported_and_a_tighter_one_is_not() {
    let looser = Widening::BodyCheck {
        app: app(),
        tool: tool("create"),
        dropped: false,
    };
    for (from, to) in [
        (
            "allow_keys: [title, labels]",
            "allow_keys: [title, labels, force]",
        ),
        ("allow_keys: [title, labels], ", ""),
        (
            "only_keys: { labels: [team] }",
            "only_keys: { labels: [team, owner] }",
        ),
        (", only_keys: { labels: [team] }", ""),
        ("json_only: true }", "json_only: true, empty_ok: true }"),
    ] {
        assert_eq!(
            change(from, to),
            std::slice::from_ref(&looser),
            "{from} -> {to}"
        );
        assert_eq!(undo(from, to), [], "{to} -> {from}");
    }
}

#[test]
fn every_body_check_part_that_is_removed_is_reported() {
    let with_parts = with(
        "json_only: true }",
        "json_only: true, refuse_keys: [labels], exact_len: { data: 1 }, entry_keys: { data: [a] }, \
         entry_value: { data: { from: 1, key: k, value: v } }, \
         entry_at: { data: [ { at: 0, key: k, value: v } ] }, \
         entry_member: { data: [ { at: 0, member: m, keys: [k] } ] }, \
         entry_len: { data: [ { at: 0, member: m, len: 1 } ] }, \
         entry_max_len: { data: [ { at: 0, member: m, max: 5 } ] }, \
         entry_greater: { data: [ { at: 0, member: m, key: from, than: to } ] }, \
         value: { title: x }, kinds: { title: [string] }, \
         one_of: [ { allow_keys: [title] } ] }",
    )
    .replacen("allow_keys: [title, labels]", "allow_keys: [title, labels, data]", 1);
    let full = parse(&with_parts);
    assert_eq!(widens(&full, &full), []);
    for (part, loose) in [
        ("refuse_keys: [labels], ", ""),
        ("exact_len: { data: 1 }, ", ""),
        (
            "entry_keys: { data: [a] }, ",
            "entry_keys: { data: [a, b] }, ",
        ),
        (
            "entry_value: { data: { from: 1, key: k, value: v } }, ",
            "entry_value: { data: { from: 2, key: k, value: v } }, ",
        ),
        (
            "entry_at: { data: [ { at: 0, key: k, value: v } ] }, ",
            "entry_at: { data: [ { at: 0, key: k, values: [v, w] } ] }, ",
        ),
        (
            "entry_member: { data: [ { at: 0, member: m, keys: [k] } ] }, ",
            "entry_member: { data: [ { at: 0, member: m, keys: [k, l] } ] }, ",
        ),
        (
            "entry_len: { data: [ { at: 0, member: m, len: 1 } ] }, ",
            "",
        ),
        (
            "entry_max_len: { data: [ { at: 0, member: m, max: 5 } ] }, ",
            "entry_max_len: { data: [ { at: 0, member: m, max: 6 } ] }, ",
        ),
        (
            "entry_greater: { data: [ { at: 0, member: m, key: from, than: to } ] }, ",
            "",
        ),
        ("value: { title: x }, ", ""),
        (
            "kinds: { title: [string] }, ",
            "kinds: { title: [string, number] }, ",
        ),
        (
            "one_of: [ { allow_keys: [title] } ] }",
            "one_of: [ { allow_keys: [title] }, { allow_keys: [labels] } ] }",
        ),
        (", one_of: [ { allow_keys: [title] } ]", ""),
    ] {
        assert!(with_parts.contains(part), "{part}");
        let new = parse(&with_parts.replacen(part, loose, 1));
        assert_eq!(
            widens(&full, &new),
            [Widening::BodyCheck {
                app: app(),
                tool: tool("create"),
                dropped: false
            }],
            "{part} -> {loose}"
        );
    }
}

#[test]
fn dropping_refuse_query_is_reported_and_adding_it_is_not() {
    let (from, to) = (" refuse_query: true,", "");
    assert_eq!(
        change(from, to),
        [Widening::QueryCheck {
            app: app(),
            tool: tool("create")
        }]
    );
    assert_eq!(undo(from, to), []);
}

#[test]
fn dropping_json_only_is_reported_and_adding_it_is_not() {
    let (from, to) = (", json_only: true }", " }");
    assert_eq!(
        change(from, to),
        [Widening::JsonOnly {
            app: app(),
            tool: tool("create")
        }]
    );
    assert_eq!(undo(from, to), []);
}

#[test]
fn a_dropped_or_narrowed_except_path_is_reported_and_a_wider_one_is_not() {
    let from = ", except_path: \"/api/**\"";
    assert_eq!(
        change(from, ""),
        [reach("fetch", "now reaches paths under `/api/**`")]
    );
    assert_eq!(undo(from, ""), []);
    let (from, to) = ("except_path: \"/api/**\"", "except_path: \"/api/v4/**\"");
    assert_eq!(
        change(from, to),
        [reach(
            "fetch",
            "now excludes only `/api/v4/**`, not all of `/api/**`"
        )]
    );
    assert_eq!(undo(from, to), []);
}

#[test]
fn a_wider_path_is_reported() {
    assert_eq!(
        change("path: \"/boxes/*\"", "path: \"/boxes/**\""),
        [reach(
            "list",
            "now reaches paths `/boxes/**` (before `/boxes/*`)"
        )]
    );
    // A narrower path of a tool with no check of its own is no widening on an app that blocks
    // what no tool names.
    assert_eq!(
        change("path: \"/api/boxes/*\"", "path: \"/api/boxes/old*\""),
        []
    );
}

#[test]
fn a_wider_method_list_is_reported_and_a_shorter_one_is_not() {
    let (from, to) = ("methods: [DELETE]", "methods: [DELETE, PUT]");
    assert_eq!(
        change(from, to),
        [reach("remove", "now accepts the method `PUT`")]
    );
    assert_eq!(undo(from, to), []);
    assert_eq!(
        change(", methods: [DELETE]", ""),
        [reach("remove", "now accepts every method")]
    );
}

#[test]
fn another_way_of_matching_more_requests_is_reported() {
    assert_eq!(
        change(
            "path: \"/**\", methods: [POST], git: fetch,",
            "path: \"/**\", methods: [POST],"
        ),
        [reach(
            "fetch",
            "no longer matches only git requests of one kind"
        )]
    );
    let params = with(
        "methods: [DELETE] }",
        "methods: [DELETE], params: [ { source: query, name: force, match: { equals: \"no\" } } ] }",
    );
    assert_eq!(
        widens(&parse(&params), &parse(BASE)),
        [reach(
            "remove",
            "no longer requires all of its request parameters"
        )]
    );
    assert_eq!(widens(&parse(BASE), &parse(&params)), []);
    let hosted = with(
        "{ id: remove, name: Remove, host: boxes.example.org,",
        "{ id: remove, name: Remove, host: \"*.example.org\",",
    );
    assert_eq!(
        widens(&parse(BASE), &parse(&hosted)),
        [reach("remove", "now serves the host `*.example.org`")]
    );
}

#[test]
fn a_tool_that_now_matches_before_another_is_reported() {
    let two = "          - { id: remove, name: Remove, host: boxes.example.org, path: \"/api/boxes/*\", methods: [DELETE] }\n";
    let wide = "          - { id: any, name: Any, host: boxes.example.org, path: \"/api/**\", methods: [DELETE] }\n";
    let old = with(two, &format!("{two}{wide}"));
    let new = with(two, &format!("{wide}{two}"));
    assert_eq!(
        widens(&parse(&old), &parse(&new)),
        [reach(
            "any",
            "is now matched before `remove`, and takes requests `remove` handled"
        )]
    );
}

#[test]
fn a_protected_tool_that_covers_less_or_is_gone_is_reported_without_block_untooled() {
    let open = with(
        "block_untooled: true, custom_only: true",
        "block_untooled: false",
    );
    let escape = |removed| Widening::ToolEscape {
        app: app(),
        tool: tool("create"),
        removed,
    };
    let narrowed = open.replacen(
        "methods: [POST], approval: ask",
        "methods: [PUT], approval: ask",
        1,
    );
    assert!(widens(&parse(&open), &parse(&narrowed)).contains(&escape(false)));
    let start = open.find("          - { id: create").unwrap();
    let end = start + open[start..].find('\n').unwrap() + 1;
    let card = open.find("    approvals:").unwrap();
    let gone = format!("{}{}", &open[..start], &open[end..card]);
    assert_eq!(widens(&parse(&open), &parse(&gone)), [escape(true)]);
}

#[test]
fn a_new_tool_is_reported_with_its_group_and_a_removed_plain_one_is_not() {
    let line = "          - { id: remove, name: Remove, host: boxes.example.org, path: \"/api/boxes/*\", methods: [DELETE] }\n";
    let purge = "          - { id: purge, name: Purge, host: boxes.example.org, path: \"/api/purge\", methods: [POST] }\n";
    assert_eq!(
        change(line, &format!("{line}{purge}")),
        [Widening::NewTool {
            app: app(),
            tool: tool("purge"),
            write: true
        }]
    );
    assert_eq!(undo(line, &format!("{line}{purge}")), []);
    let read = "          - { id: list, name: List,";
    let peek = "          - { id: peek, name: Peek, host: boxes.example.org, path: \"/peek\", methods: [GET] }\n";
    assert_eq!(
        change(read, &format!("{peek}{read}")),
        [Widening::NewTool {
            app: app(),
            tool: tool("peek"),
            write: false
        }]
    );
}

#[test]
fn a_new_app_is_reported_once() {
    let other = format!(
        "{BASE}  - about: {{ id: crates, name: Crates }}\n    connect:\n      - id: open\n        kind: fields\n        fields: []\n    hosts:\n      - match: {{ host: crates.example.org }}\n        inject: []\n    tools:\n      read:\n        items:\n          - {{ id: look, name: Look, host: crates.example.org, path: \"/\", methods: [GET] }}\n"
    );
    assert_eq!(
        widens(&parse(BASE), &parse(&other)),
        [
            Widening::HostClaim("crates.example.org|/".to_owned()),
            Widening::NewApp {
                app: "crates".to_owned(),
                read: 1,
                write: 0
            }
        ]
    );
}

#[test]
fn moving_a_write_tool_to_the_read_group_is_reported() {
    let line = "          - { id: remove, name: Remove, host: boxes.example.org, path: \"/api/boxes/*\", methods: [DELETE] }\n";
    let moved = with(line, "").replacen("      write:\n", &format!("{line}      write:\n"), 1);
    assert_eq!(
        widens(&parse(BASE), &parse(&moved)),
        [Widening::ReadGroup {
            app: app(),
            tool: tool("remove")
        }]
    );
    assert_eq!(widens(&parse(&moved), &parse(BASE)), []);
}

#[test]
fn dropping_the_ask_by_default_is_reported_and_adding_it_is_not() {
    let (from, to) = (" approval: ask,", "");
    assert_eq!(
        change(from, to),
        [Widening::AskDefault {
            app: app(),
            tool: tool("create")
        }]
    );
    assert_eq!(undo(from, to), []);
}

#[test]
fn a_response_projection_that_keeps_more_is_reported() {
    let more = Widening::Projection {
        app: app(),
        tool: tool("list"),
    };
    assert_eq!(
        change(", project: [\"$.id\", \"$.name\"]", ""),
        std::slice::from_ref(&more)
    );
    let (from, to) = (
        "[\"$.id\", \"$.name\"]",
        "[\"$.id\", \"$.name\", \"$.secret\"]",
    );
    assert_eq!(change(from, to), [more]);
    assert_eq!(undo(from, to), []);
}

#[test]
fn a_removed_or_changed_card_row_is_reported_and_an_added_one_is_not() {
    let row = "          - { label: Title, source: body, steps: [ { json: /title } ] }\n";
    let gone = |l: &str| Widening::CardRow {
        app: app(),
        tool: tool("create"),
        row: Some(l.to_owned()),
    };
    assert_eq!(change(row, ""), [gone("Title")]);
    assert_eq!(undo(row, ""), []);
    assert_eq!(
        change("steps: [ { json: /title } ]", "steps: [ { json: /name } ]"),
        [gone("Title")]
    );
    // A new label for the same value is no loss.
    assert_eq!(change("label: Title,", "label: Name,"), []);
    let start = BASE.find("    approvals:").unwrap();
    assert_eq!(
        widens(&parse(BASE), &parse(&BASE[..start])),
        [Widening::CardRow {
            app: app(),
            tool: tool("create"),
            row: None
        }]
    );
}

/// A row over a part of the request the tool now refuses outright showed nothing that can still
/// be sent.
#[test]
fn a_row_the_tool_can_no_longer_be_sent_is_no_loss() {
    let title = "          - { label: Title, source: body, steps: [ { json: /title } ] }\n";
    let dead = format!(
        "{title}          - {{ label: In the address, source: query, name: title }}\n          - {{ label: As a form, source: body, steps: [ {{ form: title }} ] }}\n"
    );
    let old = with(title, &dead);
    assert_eq!(widens(&parse(&old), &parse(BASE)), []);
    // Without the refusals the rows would still have something to show.
    let open =
        BASE.replacen(" refuse_query: true,", "", 1)
            .replacen(", json_only: true }", " }", 1);
    let old = open.replacen(title, &dead, 1);
    assert_eq!(widens(&parse(&old), &parse(&open)).len(), 2);
}

#[test]
fn a_tool_that_works_with_more_of_the_existing_ways_of_connecting_is_reported() {
    let two = BASE.replacen(
        "      - id: open\n        kind: fields\n        fields: []\n",
        "      - id: open\n        kind: fields\n        fields: []\n      - id: other\n        kind: fields\n        fields: []\n",
        1,
    );
    let limited = two.replacen(
        "methods: [DELETE] }",
        "methods: [DELETE], connect_methods: [open] }",
        1,
    );
    assert_eq!(
        widens(&parse(&limited), &parse(&two)),
        [reach("remove", "now works with other ways of connecting")]
    );
    assert_eq!(widens(&parse(&two), &parse(&limited)), []);
    // A way of connecting the installed version lacks has no connections yet.
    let added = limited.replacen(
        "connect_methods: [open]",
        "connect_methods: [open, other]",
        1,
    );
    let only_open = BASE.replacen(
        "methods: [DELETE] }",
        "methods: [DELETE], connect_methods: [open] }",
        1,
    );
    assert_eq!(widens(&parse(&only_open), &parse(&added)), []);
}

#[test]
fn a_whole_row_cut_again_is_reported_and_the_reverse_is_not() {
    let (from, to) = (", whole: true }", " }");
    assert_eq!(
        change(from, to),
        [Widening::CardCut {
            app: app(),
            tool: tool("create"),
            row: "Message".to_owned()
        }]
    );
    assert_eq!(undo(from, to), []);
}

#[test]
fn a_card_that_no_longer_refuses_an_unverified_lookup_is_reported() {
    let (from, to) = ("        lookup_required: true\n", "");
    assert_eq!(
        change(from, to),
        [Widening::CardRequired {
            app: app(),
            tool: tool("create")
        }]
    );
    assert_eq!(undo(from, to), []);
}
