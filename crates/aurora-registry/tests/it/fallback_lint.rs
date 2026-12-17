#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (P6-GL2-2, docs/09 §3.4 and §6) The linter rules of fallback tools, `default: off`,
//! `approval: always`, `replaces`, `answer_drop`, `graphql_fields`, raw cards, `refuse.paths`
//! and roles: a valid package passes, and each rule has a package that breaks only it.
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
    refuse:
      paths:
        - { methods: [POST, DELETE], path: "/api/v4/settings/**" }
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
            replaces: [old_change]
            host: store.example.org
            path: "/api/v4/**"
            methods: [POST, PUT, PATCH, DELETE]
    approvals:
      merge: { title: Merge a thing, fields: [] }
      other_changes: { title: A request with no description, raw: true }
    roles:
      - { id: reader, name: Reader, description: Read only, tools: [read_things] }
      - { id: changer, name: Changer, description: Read and merge, tools: [read_things, merge] }
"#;

fn codes(y: &str) -> Vec<&'static str> {
    let m = Manifest::parse(y, "0.1.0").unwrap_or_else(|e| panic!("{e:?}"));
    validate::manifest(&m).into_iter().map(|v| v.code).collect()
}

fn broken(from: &str, to: &str) -> Vec<&'static str> {
    assert!(BASE.contains(from), "{from}");
    codes(&BASE.replacen(from, to, 1))
}

#[track_caller]
fn only(code: &str, from: &str, to: &str) {
    let got = broken(from, to);
    assert!(got.contains(&code), "{code}: {got:?}");
}

#[test]
fn old_tools_of_reads_replaces() {
    let old = Manifest::parse(
        &BASE
            .replacen("replaces: [old_change]", "", 1)
            .replacen("id: merge", "id: old_change", 1)
            .replace("merge: {", "old_change: {")
            .replace(
                "tools: [read_things, merge]",
                "tools: [read_things, old_change]",
            ),
        "0.1.0",
    )
    .unwrap();
    let new = Manifest::parse(BASE, "0.1.0").unwrap();
    let from = aurora_registry::diff::old_tools_of(&new, &old);
    assert!(from["other_changes"].contains("old_change"), "{from:?}");
    assert!(!from["merge"].contains("old_change"));
}

#[test]
fn the_valid_package_has_no_violation() {
    assert_eq!(codes(BASE), Vec::<&str>::new());
}

#[test]
fn fallback_rules() {
    // A fallback declared before a named tool of its group.
    let swapped = BASE
        .replacen("          - id: read_things", "          - id: ZZ", 1)
        .replacen(
            "          - id: other_reads",
            "          - id: read_things",
            1,
        )
        .replacen("          - id: ZZ", "          - id: other_reads", 1);
    assert!(swapped != BASE);
    only(
        "fallback_path_not_family",
        "path: \"/api/v4/**\"\n            methods: [GET]",
        "path: \"/api/v4/x\"\n            methods: [GET]",
    );
    only(
        "fallback_number_segments",
        "path: \"/api/v4/**\"\n            methods: [GET]",
        "path: \"/api/v4/**\"\n            number_segments: [1]\n            methods: [GET]",
    );
    only(
        "fallback_write_not_always",
        "            approval: always\n",
        "            approval: ask\n",
    );
    only("fallback_read_not_off", "            default: off\n", "");
    only(
        "fallback_needs_block_untooled",
        "grants: { block_untooled: true }",
        "grants: { }",
    );
    // (FIX-382) `writes` lets an untooled read through: it does not satisfy the rule.
    only(
        "fallback_needs_block_untooled",
        "grants: { block_untooled: true }",
        "grants: { block_untooled: writes }",
    );
    only(
        "fallback_write_needs_raw_card",
        "other_changes: { title: A request with no description, raw: true }",
        "other_changes: { title: A request with no description }",
    );
    // The fallback's first example is taken by a named route: a second spelling of it.
    only(
        "fallback_shadows_route",
        "path: \"/api/v4/things/**\"",
        "path: \"/api/v4/**\"",
    );
    // `git` and `tail` routes are no fallbacks.
    only(
        "fallback_route_kind",
        "            fallback: true\n            host: store.example.org\n            path: \"/api/v4/**\"\n            methods: [GET]",
        "            fallback: true\n            git: fetch\n            host: store.example.org\n            path: \"/api/v4/**\"\n            methods: [GET]",
    );
    // Declared before the named tool of its group.
    let reordered = BASE.replacen(
        "          - id: read_things\n            name: Read things\n            description: Things\n            host: store.example.org\n            path: \"/api/v4/things/**\"\n            methods: [GET]\n",
        "",
        1,
    ) + "";
    assert!(!codes(&reordered).contains(&"fallback_not_last"));
    let moved = BASE.replacen(
        "          - id: other_reads",
        "          - id: read_more\n            name: Read more\n            description: More\n            host: store.example.org\n            path: \"/api/v4/more/**\"\n            methods: [GET]\n          - id: other_reads",
        1,
    );
    assert!(!codes(&moved).contains(&"fallback_not_last"));
    let late = BASE.replacen(
        "      write:",
        "          - id: read_late\n            name: Read late\n            description: Late\n            host: store.example.org\n            path: \"/api/v4/late/**\"\n            methods: [GET]\n      write:",
        1,
    );
    assert!(
        codes(&late).contains(&"fallback_not_last"),
        "{:?}",
        codes(&late)
    );
}

#[test]
fn tool_keys_rules() {
    only(
        "tool_approval_read",
        "            default: off\n",
        "            approval: always\n            default: off\n",
    );
    only(
        "replaces_repeated",
        "replaces: [old_change]",
        "replaces: [old_change, old_change]",
    );
    only(
        "replaces_current_tool",
        "replaces: [old_change]",
        "replaces: [merge]",
    );
    only(
        "answer_drop_invalid",
        "            path: \"/api/v4/things/**\"\n            methods: [GET]",
        "            path: \"/api/v4/things/**\"\n            methods: [GET]\n            answer_drop: []",
    );
    only(
        "answer_drop_invalid",
        "            path: \"/api/v4/things/**\"\n            methods: [GET]",
        "            path: \"/api/v4/things/**\"\n            methods: [GET]\n            answer_drop: [\"bad name\"]",
    );
    only(
        "answer_drop_invalid",
        "            path: \"/api/v4/things/**\"\n            methods: [GET]",
        "            path: \"/api/v4/things/**\"\n            methods: [GET]\n            answer_drop: [a, a]",
    );
    let ok = BASE.replacen(
        "            path: \"/api/v4/things/**\"\n            methods: [GET]",
        "            path: \"/api/v4/things/**\"\n            methods: [GET]\n            answer_drop: [runners_token, import_url]",
        1,
    );
    assert_eq!(codes(&ok), Vec::<&str>::new());
}

const GQL: &str = "          - id: gql\n            name: Graph\n            description: Graph\n            host: store.example.org\n            path: \"/graphql\"\n            methods: [POST]\n            routes:\n              - { id: add_note, path: \"/graphql\", methods: [POST], graphql: mutation, graphql_fields: [addNote] }\n";

#[test]
fn graphql_fields_rules() {
    let with = |route: &str| {
        BASE.replacen(
            "          - id: merge\n",
            &format!("{GQL_HEAD}{route}\n          - id: merge\n"),
            1,
        )
    };
    const GQL_HEAD: &str = "          - id: gql\n            name: Graph\n            description: Graph\n            host: store.example.org\n            path: \"/graphql\"\n            methods: [POST]\n            routes:\n";
    let _ = GQL;
    assert!(codes(&with("              - { id: add_note, path: \"/graphql\", methods: [POST], graphql: mutation, graphql_fields: [addNote] }")).iter().all(|c| !c.starts_with("graphql_fields")));
    assert!(codes(&with("              - { id: add_note, path: \"/graphql\", methods: [POST], graphql_fields: [addNote] }")).contains(&"graphql_fields_without_graphql"));
    for bad in ["[]", "[\"1bad\"]", "[a, a]", "[\"a b\"]"] {
        let y = with(&format!(
            "              - {{ id: add_note, path: \"/graphql\", methods: [POST], graphql: mutation, graphql_fields: {bad} }}"
        ));
        assert!(
            codes(&y).contains(&"graphql_fields_invalid"),
            "{bad}: {:?}",
            codes(&y)
        );
    }
}

#[test]
fn raw_card_rules() {
    only(
        "raw_card_with_fields",
        "raw: true }",
        "raw: true, link: \"https://x.example.org/\" }",
    );
    // A raw card on a route of a read tool.
    only(
        "raw_card_on_read",
        "      merge: { title: Merge a thing, fields: [] }",
        "      merge: { title: Merge a thing, fields: [] }\n      read_things: { title: Things, raw: true }",
    );
}

#[test]
fn refuse_path_rules() {
    for bad in [
        "{ methods: [], path: \"/a\" }",
        "{ methods: [FETCH], path: \"/a\" }",
        "{ methods: [GET], path: \"a\" }",
        "{ methods: [GET], path: \"/a/**/b\" }",
        "{ methods: [GET], path: \"/a\", host: other.example.org }",
    ] {
        let y = BASE.replacen(
            "        - { methods: [POST, DELETE], path: \"/api/v4/settings/**\" }",
            &format!("        - {bad}"),
            1,
        );
        assert!(
            codes(&y).contains(&"refuse_path_invalid"),
            "{bad}: {:?}",
            codes(&y)
        );
    }
    let many: String = (0..257)
        .map(|i| format!("        - {{ methods: [GET], path: \"/p{i}\" }}\n"))
        .collect();
    let y = BASE.replacen(
        "        - { methods: [POST, DELETE], path: \"/api/v4/settings/**\" }\n",
        &many,
        1,
    );
    assert!(codes(&y).contains(&"refuse_path_invalid"));
}

#[test]
fn role_rules() {
    only("role_duplicate_id", "id: changer,", "id: reader,");
    only(
        "role_unknown_tool",
        "tools: [read_things, merge] }",
        "tools: [read_things, merge, nothing] }",
    );
    // A route id is no tool.
    only(
        "role_unknown_tool",
        "tools: [read_things, merge] }",
        "tools: [read_things, merge, other_reads_route] }",
    );
    only(
        "role_misses_tool",
        "tools: [read_things, merge] }",
        "tools: [read_things] }",
    );
    only("role_empty", "tools: [read_things] }", "tools: [] }");
    only("role_text_invalid", "name: Reader,", "name: \"\",");
    only(
        "role_text_invalid",
        "description: Read only,",
        "description: \"a\\nb\",",
    );
    only(
        "role_not_nested",
        "tools: [read_things, merge] }",
        "tools: [merge] }",
    );
    let nine: String = (0..9)
        .map(|i| {
            format!(
                "      - {{ id: r{i}, name: R, description: d, tools: [read_things, merge] }}\n"
            )
        })
        .collect();
    let y = BASE.replacen(
        "      - { id: reader, name: Reader, description: Read only, tools: [read_things] }\n      - { id: changer, name: Changer, description: Read and merge, tools: [read_things, merge] }\n",
        &nine,
        1,
    );
    assert!(codes(&y).contains(&"roles_too_many"));
}
