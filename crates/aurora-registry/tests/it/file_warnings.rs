//! An approval card's warnings about marked files: an upgrade that drops or narrows one is
//! reported, and the linter refuses a declaration that could not warn.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use aurora_registry::Manifest;
use aurora_registry::diff::{Widening, widens};
use aurora_registry::manifest::{MarkedFiles, normalized_file_path};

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
    tools:
      write:
        items:
          - { id: create, name: Create, host: boxes.example.org, path: "/api/files/*", methods: [POST], approval: ask }
    approvals:
      create:
        title: Write a file
        file_warnings:
          files: [ { json: /actions/*/path }, { segment: 3 } ]
          marked:
            - { kind: ci, say: "Changes CI.", paths: [".ci.yml", ".ci/**"] }
            - { kind: review, say: "Changes review.", paths: [OWNERS] }
        fields:
          - { label: File, source: path, segment: 3 }
"#;

fn parse(y: &str) -> Manifest {
    Manifest::parse(y, "0.1.0").unwrap_or_else(|e| panic!("{e:?}"))
}

fn with(from: &str, to: &str) -> String {
    assert!(BASE.contains(from), "{from}");
    BASE.replacen(from, to, 1)
}

fn change(from: &str, to: &str) -> Vec<Widening> {
    widens(&parse(BASE), &parse(&with(from, to)))
}

fn undo(from: &str, to: &str) -> Vec<Widening> {
    widens(&parse(&with(from, to)), &parse(BASE))
}

fn lost(kind: &str, path: &str) -> Widening {
    Widening::CardWarning {
        app: "boxes".to_owned(),
        tool: "create".to_owned(),
        kind: kind.to_owned(),
        path: path.to_owned(),
    }
}

const ALL: [(&str, &str); 3] = [("ci", ".ci.yml"), ("ci", ".ci/**"), ("review", "OWNERS")];

fn all() -> Vec<Widening> {
    ALL.iter().map(|(k, p)| lost(k, p)).collect()
}

#[test]
fn dropping_or_narrowing_a_marked_list_is_reported_and_the_reverse_is_not() {
    for (from, to, reported) in [
        // A path taken out, a folder narrowed to one below it or to one file.
        (r#"".ci.yml", "#, "", vec![lost("ci", ".ci.yml")]),
        (
            r#"".ci/**""#,
            r#"".ci/jobs/**""#,
            vec![lost("ci", ".ci/**")],
        ),
        (r#"".ci/**""#, r#"".ci/a.yml""#, vec![lost("ci", ".ci/**")]),
        // A kind gone.
        (
            "            - { kind: review, say: \"Changes review.\", paths: [OWNERS] }\n",
            "",
            vec![lost("review", "OWNERS")],
        ),
        // The same path under another kind is another warning.
        (
            "kind: review,",
            "kind: other,",
            vec![lost("review", "OWNERS")],
        ),
        // A place the request names files at is no longer read.
        ("{ json: /actions/*/path }, ", "", all()),
        ("{ segment: 3 } ]", "{ segment: 4 } ]", all()),
    ] {
        assert_eq!(change(from, to), reported, "{from} -> {to}");
        if reported.len() == 1 && to.is_empty() {
            assert_eq!(undo(from, to), [], "undo {from}");
        }
    }
    // No warnings at all.
    let start = BASE.find("        file_warnings:").unwrap();
    let end = BASE
        .find("        fields:\n          - { label: File")
        .unwrap();
    let none = format!("{}{}", &BASE[..start], &BASE[end..]);
    assert_eq!(widens(&parse(BASE), &parse(&none)), all());
    assert_eq!(widens(&parse(&none), &parse(BASE)), []);
}

#[test]
fn wider_lists_new_words_and_new_places_widen_nothing() {
    for (from, to) in [
        (r#"".ci.yml", "#, r#"".ci.yml", ".other", "#),
        ("say: \"Changes CI.\"", "say: \"Changes the pipeline.\""),
        ("{ segment: 3 } ]", "{ segment: 3 }, { segment: 4 } ]"),
        ("paths: [OWNERS]", "paths: [OWNERS, \"docs/**\"]"),
    ] {
        assert_eq!(change(from, to), [], "{from} -> {to}");
    }
}

#[test]
fn a_pattern_is_a_file_or_all_below_a_folder() {
    let m = MarkedFiles {
        kind: "ci".to_owned(),
        say: "s".to_owned(),
        paths: vec![".ci.yml".to_owned(), ".ci/**".to_owned()],
    };
    for yes in [".ci.yml", ".ci/a", ".ci/a/b"] {
        assert!(m.matches(yes), "{yes}");
    }
    for no in [".ci", ".cix/a", "a/.ci.yml", ".CI.yml", "a/.ci/b"] {
        assert!(!m.matches(no), "{no}");
    }
    assert_eq!(normalized_file_path("/./a//b/../c/"), "a/c");
}

#[test]
fn a_declaration_that_could_not_warn_is_refused() {
    for (from, to) in [
        (
            "files: [ { json: /actions/*/path }, { segment: 3 } ]",
            "files: []",
        ),
        ("{ segment: 3 } ]", "{ segment: 0 } ]"),
        ("{ json: /actions/*/path }", "{ json: actions }"),
        (
            "{ segment: 3 } ]",
            "{ looked_up: { lookup: nope, take: file } } ]",
        ),
        ("paths: [OWNERS]", "paths: []"),
        ("paths: [OWNERS]", "paths: [/OWNERS]"),
        ("paths: [OWNERS]", "paths: [\"a/../OWNERS\"]"),
        ("paths: [OWNERS]", "paths: [\"*.yml\"]"),
        ("paths: [OWNERS]", "paths: [\"**\"]"),
        ("say: \"Changes CI.\"", "say: \"\""),
        ("say: \"Changes CI.\"", "say: \"a\\nb\""),
        ("kind: review,", "kind: ci,"),
    ] {
        let violations = Manifest::parse(&with(from, to), "0.1.0")
            .map(|m| aurora_registry::validate::manifest(&m))
            .unwrap_or_else(|v| v);
        assert!(
            violations
                .iter()
                .any(|v| v.code == "card_file_warning_invalid"),
            "{to}: {violations:?}"
        );
    }
    assert!(
        aurora_registry::validate::manifest(&parse(BASE))
            .iter()
            .all(|v| v.code != "card_file_warning_invalid")
    );
}

/// A row that reads the path from a segment to its end shows all that the row of that one
/// segment did; the other way round, or from another segment, something is no longer shown.
#[test]
fn a_path_row_that_reads_on_to_the_end_widens_nothing() {
    let one = "- { label: File, source: path, segment: 3 }";
    let on = "- { label: File, source: path_from, segment: 3, whole: true }";
    assert_eq!(change(one, on), []);
    let row = |w: &Widening| matches!(w, Widening::CardRow { row: Some(r), .. } if r == "File");
    assert!(undo(one, on).iter().any(row), "{:?}", undo(one, on));
    let other = "- { label: File, source: path_from, segment: 4 }";
    assert!(change(one, other).iter().any(row));
}

/// A card keeps a fixed number of rows: an entry that could leave no row for a warning is
/// refused.
#[test]
fn a_card_without_room_for_its_warnings_is_refused() {
    let row = "          - { label: File, source: path, segment: 3 }\n";
    let many: String = (0..30)
        .map(|i| format!("          - {{ label: F{i}, source: path, segment: 3 }}\n"))
        .collect();
    let violations = Manifest::parse(&with(row, &many), "0.1.0")
        .map(|m| aurora_registry::validate::manifest(&m))
        .unwrap_or_else(|v| v);
    assert!(
        violations
            .iter()
            .any(|v| v.code == "card_file_warning_invalid"),
        "{violations:?}"
    );
}
