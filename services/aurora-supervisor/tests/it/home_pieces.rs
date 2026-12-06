//! (FIX-360, D-582, C-1272) A generated file larger than one home-sync part travels in pieces
//! (`file_pieces` parts) that the projector joins; what an older supervisor does with them.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use crate::common::TempDir;
use aurora_protocol::runner::HomeSync;
use aurora_supervisor::home::{HomeConfig, HomeProjector, PartOutcome};
use serde_json::{Value, json};

const API: &str = ".aurora/apps/gitlab/api.json";

fn projector(root: &Path) -> HomeProjector {
    HomeProjector::new(HomeConfig {
        root: root.to_path_buf(),
        skills_dir: Some(".claude/skills".into()),
        instruction_files: vec!["AGENTS.md".into()],
        pg: None,
        agent_cli: false,
    })
}

fn part(generation: u64, i: u32, n: u32, kind: &str, entries: Value) -> HomeSync {
    serde_json::from_value(json!({
        "generation": generation, "part_index": i, "part_count": n,
        "part": {"kind": kind, "entries": entries}
    }))
    .unwrap()
}

fn apply_all(p: &mut HomeProjector, parts: &[HomeSync]) -> PartOutcome {
    let mut last = PartOutcome::Staged;
    for s in parts {
        last = p.apply_part(s).unwrap();
    }
    last
}

/// The parts of generation `g`: render inputs, `parts` (kind, entries) in order, the manifest
/// naming `manifest`, final.
fn generation(g: u64, parts: Vec<(&str, Value)>, manifest: &[&str]) -> Vec<HomeSync> {
    let n = u32::try_from(parts.len()).unwrap() + 3;
    let mut out = vec![part(
        g,
        0,
        n,
        "render_inputs",
        json!([{"agent": {"name": "Ada", "handle": "ada", "workspace": "Acme"}}]),
    )];
    for (kind, entries) in parts {
        out.push(part(g, u32::try_from(out.len()).unwrap(), n, kind, entries));
    }
    let i = u32::try_from(out.len()).unwrap();
    out.push(part(
        g,
        i,
        n,
        "manifest",
        json!(
            manifest
                .iter()
                .map(|p| json!({"path": p}))
                .collect::<Vec<_>>()
        ),
    ));
    out.push(part(g, i + 1, n, "final", json!([])));
    out
}

fn mode(p: &Path) -> u32 {
    fs::metadata(p).unwrap().permissions().mode() & 0o777
}

/// A part kind this supervisor does not know. An older supervisor handles `file_pieces` as it
/// handles any unknown kind (the `_ => {}` arm of `HomeProjector::stage`); this test, with the
/// kind `file_pieces`, was run on the code before FIX-360 and passed there.
const UNKNOWN_KIND: &str = "a_future_part_kind";

/// An older supervisor ignores a part kind it does not know: the pieces write no file, an old
/// file stays as it was (never an empty or partial one), and the generation commits.
#[test]
fn home_an_older_supervisor_writes_nothing_from_pieces() {
    let d = TempDir::new();
    let root = d.path();
    let mut p = projector(root);
    // Generation 1 carries a whole (small) file; generation 2 carries the same path as pieces.
    let g1 = generation(
        1,
        vec![("apps", json!([{"path": API, "content": "{\"old\":true}"}]))],
        &[API],
    );
    assert!(matches!(
        apply_all(&mut p, &g1),
        PartOutcome::ReadyToCommit(1)
    ));
    p.commit(1).unwrap();
    let pieces = json!([
        {"kind": "apps", "path": API, "index": 0, "count": 2, "content": "{\"new\":"},
        {"kind": "apps", "path": API, "index": 1, "count": 2, "content": "true}"},
    ]);
    let g2 = generation(2, vec![(UNKNOWN_KIND, pieces)], &[API]);
    assert!(matches!(
        apply_all(&mut p, &g2),
        PartOutcome::ReadyToCommit(2)
    ));
    p.commit(2).unwrap();
    assert_eq!(
        fs::read_to_string(root.join(API)).unwrap(),
        "{\"old\":true}"
    );
    assert_eq!(mode(&root.join(API)), 0o444);
    // And with no old file there is none: not an empty one.
    let d = TempDir::new();
    let mut p = projector(d.path());
    let g = generation(
        1,
        vec![(
            UNKNOWN_KIND,
            json!([{"kind": "apps", "path": API, "index": 0, "count": 1, "content": "x"}]),
        )],
        &[API],
    );
    apply_all(&mut p, &g);
    p.commit(1).unwrap();
    assert!(!d.path().join(API).exists());
}

fn piece(kind: &str, path: &str, index: usize, count: usize, content: &str) -> Value {
    json!({"kind": kind, "path": path, "index": index, "count": count, "content": content})
}

/// A generation that installs `old` at `API` first, then returns the projector.
fn home_with_old_api(root: &Path, old: &str) -> HomeProjector {
    let mut p = projector(root);
    let g = generation(
        1,
        vec![("apps", json!([{"path": API, "content": old}]))],
        &[API],
    );
    apply_all(&mut p, &g);
    p.commit(1).unwrap();
    assert_eq!(fs::read_to_string(root.join(API)).unwrap(), old);
    p
}

/// Pieces in any order within the generation, across several `file_pieces` parts, join to the
/// file, which is installed as an `apps` file is (0444 in a 0555 folder).
#[test]
fn home_pieces_out_of_order_are_joined_into_the_file() {
    let d = TempDir::new();
    let mut p = home_with_old_api(d.path(), "old");
    let g = generation(
        2,
        vec![
            (
                "file_pieces",
                json!([piece("apps", API, 2, 3, "C"), piece("apps", API, 0, 3, "A")]),
            ),
            ("file_pieces", json!([piece("apps", API, 1, 3, "B")])),
        ],
        &[API],
    );
    assert!(matches!(
        apply_all(&mut p, &g),
        PartOutcome::ReadyToCommit(2)
    ));
    p.commit(2).unwrap();
    assert_eq!(fs::read_to_string(d.path().join(API)).unwrap(), "ABC");
    assert_eq!(mode(&d.path().join(API)), 0o444);
    assert_eq!(mode(&d.path().join(".aurora/apps/gitlab")), 0o555);
}

/// Multi-byte text, escaped controls and quotes survive the pieces and the join byte for byte.
#[test]
fn home_multibyte_text_split_across_pieces_joins_byte_equal() {
    let text = format!(
        "{{\"d\":\"{}\\n\u{1}\u{7f}\u{85}\"}}",
        "世界é🙂".repeat(9_000)
    );
    // Cut at character boundaries, as the API does, into pieces of 10 000 bytes at most.
    let mut chunks: Vec<String> = Vec::new();
    let mut cur = String::new();
    for c in text.chars() {
        if cur.len() + c.len_utf8() > 10_000 {
            chunks.push(std::mem::take(&mut cur));
        }
        cur.push(c);
    }
    chunks.push(cur);
    let n = chunks.len();
    assert!(n > 3);
    let entries: Vec<Value> = chunks
        .iter()
        .enumerate()
        .map(|(i, c)| piece("apps", API, i, n, c))
        .collect();
    let d = TempDir::new();
    let mut p = projector(d.path());
    let g = generation(1, vec![("file_pieces", json!(entries))], &[API]);
    apply_all(&mut p, &g);
    p.commit(1).unwrap();
    assert!(fs::read(d.path().join(API)).unwrap() == text.as_bytes());
}

/// A helper's pieces join to one helper: its exec bit applies to the joined file only.
#[test]
fn home_helper_pieces_join_with_their_exec_bit() {
    let path = ".aurora/helpers/tools/run.sh";
    let d = TempDir::new();
    let mut p = projector(d.path());
    let mut a = piece("helpers", path, 0, 2, "#!/bin/sh\n");
    let mut b = piece("helpers", path, 1, 2, "echo hi\n");
    a["exec"] = json!(true);
    b["exec"] = json!(true);
    let g = generation(1, vec![("file_pieces", json!([a, b]))], &[path]);
    apply_all(&mut p, &g);
    p.commit(1).unwrap();
    let f = d.path().join(path);
    assert_eq!(fs::read_to_string(&f).unwrap(), "#!/bin/sh\necho hi\n");
    assert_eq!(mode(&f), 0o555);
}

/// A missing piece, a repeated index or a `count` that changes: nothing is written, the
/// generation still commits, and the old file is pruned (never kept, never a piece as the file).
#[test]
fn home_incomplete_or_inconsistent_pieces_write_no_file_and_prune_the_old_one() {
    let cases: Vec<(&str, Vec<Value>)> = vec![
        (
            "missing",
            vec![piece("apps", API, 0, 3, "A"), piece("apps", API, 2, 3, "C")],
        ),
        (
            "repeated",
            vec![
                piece("apps", API, 0, 2, "A"),
                piece("apps", API, 1, 2, "B"),
                piece("apps", API, 1, 2, "B"),
            ],
        ),
        (
            "count changes",
            vec![piece("apps", API, 0, 2, "A"), piece("apps", API, 1, 3, "B")],
        ),
        (
            "index out of range",
            vec![piece("apps", API, 0, 2, "A"), piece("apps", API, 2, 2, "B")],
        ),
        (
            "no text",
            vec![
                piece("apps", API, 0, 2, "A"),
                json!({"kind": "apps", "path": API, "index": 1, "count": 2, "content": null}),
            ],
        ),
        (
            "more than the most pieces",
            (0..20).map(|i| piece("apps", API, i, 20, "x")).collect(),
        ),
        (
            "a piece of another kind",
            vec![
                piece("apps", API, 0, 2, "A"),
                piece("helpers", API, 1, 2, "B"),
            ],
        ),
    ];
    for (why, entries) in cases {
        let d = TempDir::new();
        let mut p = home_with_old_api(d.path(), "old");
        let other = ".aurora/apps/gitlab/app.md";
        let g = generation(
            2,
            vec![
                ("apps", json!([{"path": other, "content": "guide"}])),
                ("file_pieces", json!(entries)),
            ],
            &[API, other],
        );
        assert!(
            matches!(apply_all(&mut p, &g), PartOutcome::ReadyToCommit(2)),
            "{why}"
        );
        p.commit(2).unwrap();
        assert!(!d.path().join(API).exists(), "{why}: a file was written");
        // The generation still committed: the rest of it is there.
        assert_eq!(
            fs::read_to_string(d.path().join(other)).unwrap(),
            "guide",
            "{why}"
        );
        assert_eq!(p.current_generation(), Some(2));
    }
}

/// A piece whose path is not `.aurora/apps/<id>/<name>` (or, for helpers, below the helpers
/// root) is refused: nothing is written anywhere.
#[test]
fn home_a_piece_path_outside_the_managed_roots_is_refused() {
    let d = TempDir::new();
    let mut p = projector(d.path());
    let bad = [
        ("apps", ".aurora/apps/gitlab/evil.sh"),
        ("apps", ".aurora/apps/gitlab/sub/api.json"),
        ("apps", ".aurora/apps/../escape"),
        ("apps", ".aurora/apps/Bad_Id/api.json"),
        ("apps", ".claude/skills/x/SKILL.md"),
        ("apps", "/etc/passwd"),
        ("apps", ".aurora/helpers/run.sh"),
        ("helpers", ".aurora/apps/gitlab/api.json"),
        ("helpers", ".aurora/helpers/../escape"),
        ("helpers", ".aurora/helpers/.hidden"),
        ("memory", "memory/x.md"),
    ];
    let entries: Vec<Value> = bad
        .iter()
        .map(|(k, path)| piece(k, path, 0, 1, "x"))
        .collect();
    let all: Vec<&str> = bad.iter().map(|(_, p)| *p).collect();
    let g = generation(1, vec![("file_pieces", json!(entries))], &all);
    apply_all(&mut p, &g);
    p.commit(1).unwrap();
    assert!(!d.path().join(".aurora/apps").exists());
    assert!(!d.path().join(".aurora/helpers/run.sh").exists());
    assert!(!d.path().join(".aurora/helpers/.hidden").exists());
    assert!(!d.path().join("memory/x.md").exists());
    assert!(!d.path().join("escape").exists());
    assert!(!d.path().join(".claude/skills/x").exists());
}

/// A replayed `file_pieces` part adds nothing: the file still joins (a replay is fine).
#[test]
fn home_a_replayed_pieces_part_still_joins_the_file() {
    let d = TempDir::new();
    let mut p = projector(d.path());
    let g = generation(
        1,
        vec![(
            "file_pieces",
            json!([piece("apps", API, 0, 2, "A"), piece("apps", API, 1, 2, "B")]),
        )],
        &[API],
    );
    assert_eq!(p.apply_part(&g[0]).unwrap(), PartOutcome::Staged);
    assert_eq!(p.apply_part(&g[1]).unwrap(), PartOutcome::Staged);
    assert_eq!(p.apply_part(&g[1]).unwrap(), PartOutcome::Staged);
    assert_eq!(p.apply_part(&g[2]).unwrap(), PartOutcome::Staged);
    assert!(matches!(
        p.apply_part(&g[3]).unwrap(),
        PartOutcome::ReadyToCommit(1)
    ));
    p.commit(1).unwrap();
    assert_eq!(fs::read_to_string(d.path().join(API)).unwrap(), "AB");
}

/// Pieces of one generation are not carried into the next: the next generation starts clean.
#[test]
fn home_pieces_of_an_earlier_generation_are_not_joined_into_the_next() {
    let d = TempDir::new();
    let mut p = projector(d.path());
    // Generation 1 is staged but its last piece never arrives; generation 2 sends the other one.
    let g1 = generation(
        1,
        vec![("file_pieces", json!([piece("apps", API, 0, 2, "A")]))],
        &[API],
    );
    p.apply_part(&g1[0]).unwrap();
    p.apply_part(&g1[1]).unwrap();
    let g2 = generation(
        2,
        vec![("file_pieces", json!([piece("apps", API, 1, 2, "B")]))],
        &[API],
    );
    apply_all(&mut p, &g2);
    p.commit(2).unwrap();
    assert!(!d.path().join(API).exists());
}
