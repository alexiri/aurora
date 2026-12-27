//! P4-GSL (D-148, D-149; SEC-84): the `library` manifest block: linter matrix, snapshot copy,
//! re-approval on change, and the built-in GitHub and GitLab packages.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::collections::BTreeSet;

use aurora_registry::diff::{Widening, widens};
use aurora_registry::manifest::Library;
use aurora_registry::validate;
use aurora_registry::{Manifest, Violation};

const HEAD: &str = r#"
package: { id: forge, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: aurora, name: Forge }
apps:
  - about: { id: forge, name: Forge }
    credentials: [ { name: access_token, secret: true } ]
    connect:
      - id: token
        kind: fields
        fields: [ { name: access_token, label: Token, type: secret, required: true } ]
    hosts:
      - match: { host: api.forge.example }
        inject:
          - bearer: "{credentials.access_token}"
"#;

const BLOCK: &str = r#"    library:
      repo_pattern: "^[A-Za-z0-9_.-]{1,100}/[A-Za-z0-9_.-]{1,100}$"
      request_host: api.forge.example
      resolve_ref:
        path: "/repos/{repo}/commits/{ref}"
        default_path: "/repos/{repo}"
        sha: "$.sha"
        default_branch: "$.default_branch"
      list_tree:
        path: "/repos/{repo}/git/trees/{sha}?recursive=1"
        entries: "$.tree[*]"
        fields: { path: "$.path", type: "$.type", mode: "$.mode", blob: "$.sha", size: "$.size" }
        file_type: blob
        truncated: "$.truncated"
        paginate: none
      get_blob:
        path: "/repos/{repo}/git/blobs/{blob}"
        content: "$.content"
        encoding: "$.encoding"
      required_access: read
"#;

fn manifest_with(block: &str) -> String {
    format!("{HEAD}{block}")
}

fn codes(yaml: &str) -> BTreeSet<&'static str> {
    match Manifest::parse(yaml, "0.1.0") {
        Err(v) => v.iter().map(|x| x.code).collect(),
        Ok(m) => validate::manifest(&m).iter().map(|x| x.code).collect(),
    }
}

fn violations(yaml: &str) -> Vec<Violation> {
    match Manifest::parse(yaml, "0.1.0") {
        Err(v) => v,
        Ok(m) => validate::manifest(&m),
    }
}

fn lib() -> Library {
    Manifest::parse(&manifest_with(BLOCK), "0.1.0")
        .unwrap()
        .apps[0]
        .library
        .clone()
        .unwrap()
}

/// The block with `from` replaced by `to` (every test mutates one line).
fn mutated(from: &str, to: &str) -> String {
    assert!(BLOCK.contains(from), "{from}");
    manifest_with(&BLOCK.replacen(from, to, 1))
}

#[test]
fn a_valid_block_lints_clean_and_absent_means_no_library() {
    assert!(
        codes(&manifest_with(BLOCK)).is_empty(),
        "{:?}",
        violations(&manifest_with(BLOCK))
    );
    let m = Manifest::parse(HEAD, "0.1.0").unwrap();
    assert!(m.apps[0].library.is_none());
    assert!(codes(HEAD).is_empty());
}

/// P5-SKLIB-1 (D-448): the block still parses and lints, but a manifest that carries it gets the
/// `library_ignored` warning (and the built-in packages no longer carry it).
#[test]
fn a_manifest_that_still_has_the_block_gets_the_library_ignored_warning() {
    let with = Manifest::parse(&manifest_with(BLOCK), "0.1.0").unwrap();
    let w = aurora_registry::validate::warnings(&with);
    assert_eq!(
        w.iter().map(|x| x.code).collect::<Vec<_>>(),
        ["library_ignored"],
        "{w:?}"
    );
    let without = Manifest::parse(HEAD, "0.1.0").unwrap();
    assert!(aurora_registry::validate::warnings(&without).is_empty());
}

#[test]
fn linter_matrix() {
    let cases: Vec<(&str, String, &str)> = vec![
        (
            "wildcard host",
            mutated(
                "request_host: api.forge.example",
                "request_host: \"*.forge.example\"",
            ),
            "library_host_not_exact",
        ),
        (
            "host not in hosts",
            mutated(
                "request_host: api.forge.example",
                "request_host: other.example",
            ),
            "library_host_not_exact",
        ),
        (
            "host with a path",
            mutated(
                "request_host: api.forge.example",
                "request_host: api.forge.example/x",
            ),
            "library_host_not_exact",
        ),
        (
            "instance host without instances",
            mutated(
                "request_host: api.forge.example",
                "request_host: \"{instance}\"",
            ),
            "library_host_not_exact",
        ),
        (
            "free placeholder",
            mutated(
                "/repos/{repo}/commits/{ref}",
                "/repos/{repo}/commits/{ref}/{owner}",
            ),
            "library_path_placeholder",
        ),
        (
            "placeholder in the wrong step",
            mutated(
                "/repos/{repo}/git/blobs/{blob}",
                "/repos/{repo}/git/blobs/{sha}",
            ),
            "library_path_placeholder",
        ),
        (
            "path without a slash",
            mutated(
                "/repos/{repo}/git/blobs/{blob}",
                "repos/{repo}/git/blobs/{blob}",
            ),
            "library_path_placeholder",
        ),
        (
            "protocol-relative path",
            mutated(
                "/repos/{repo}/git/blobs/{blob}",
                "//evil.example/{repo}/{blob}",
            ),
            "library_path_placeholder",
        ),
        (
            "literal traversal",
            mutated("/repos/{repo}/git/blobs/{blob}", "/repos/../{repo}/{blob}"),
            "library_path_placeholder",
        ),
        (
            "fragment",
            mutated(
                "/repos/{repo}/git/blobs/{blob}",
                "/repos/{repo}/git/blobs/{blob}#x",
            ),
            "library_path_placeholder",
        ),
        (
            "templated page",
            mutated("?recursive=1", "?recursive=1&page=2"),
            "library_path_placeholder",
        ),
        (
            "missing placeholder",
            mutated(
                "/repos/{repo}/git/blobs/{blob}",
                "/repos/{repo}/git/blobs/x",
            ),
            "library_path_placeholder",
        ),
        (
            "unanchored pattern",
            mutated(
                "\"^[A-Za-z0-9_.-]{1,100}/[A-Za-z0-9_.-]{1,100}$\"",
                "\"[A-Za-z0-9_.-]{1,100}/[A-Za-z0-9_.-]{1,100}\"",
            ),
            "library_repo_pattern",
        ),
        (
            "pattern that accepts anything",
            mutated(
                "\"^[A-Za-z0-9_.-]{1,100}/[A-Za-z0-9_.-]{1,100}$\"",
                "\"^.+$\"",
            ),
            "library_repo_pattern",
        ),
        (
            "invalid regex",
            mutated(
                "\"^[A-Za-z0-9_.-]{1,100}/[A-Za-z0-9_.-]{1,100}$\"",
                "\"^(\"",
            ),
            "library_repo_pattern",
        ),
        (
            "recursive descent",
            mutated("\"$.sha\"", "\"$..sha\""),
            "library_json_path",
        ),
        (
            "filter",
            mutated("entries: \"$.tree[*]\"", "entries: \"$.tree[?(@.type)]\""),
            "library_json_path",
        ),
        (
            "not anchored",
            mutated("content: \"$.content\"", "content: \"content\""),
            "library_json_path",
        ),
        (
            "too many wildcards",
            mutated(
                "entries: \"$.tree[*]\"",
                "entries: \"$.a[*].b[*].c[*].d[*]\"",
            ),
            "library_json_path",
        ),
        (
            "pagination without max_pages",
            mutated("paginate: none", "paginate: link_header"),
            "library_json_path",
        ),
        (
            "non-GET",
            mutated(
                "        sha: \"$.sha\"",
                "        method: POST\n        sha: \"$.sha\"",
            ),
            "library_method",
        ),
        (
            "unknown key",
            mutated(
                "required_access: read",
                "required_access: read\n      headers: { x: y }",
            ),
            "unknown_field",
        ),
        (
            "unknown access",
            mutated("required_access: read", "required_access: write"),
            "unknown_variant",
        ),
    ];
    for (name, yaml, want) in cases {
        let got = codes(&yaml);
        assert!(
            got.contains(want),
            "{name}: wanted {want}, got {got:?}\n{:?}",
            violations(&yaml)
        );
    }
}

#[test]
fn the_host_needs_an_inject_stage_that_covers_the_request() {
    let no_inject = manifest_with(BLOCK).replace(
        "        inject:\n          - bearer: \"{credentials.access_token}\"\n",
        "",
    );
    assert!(
        codes(&no_inject).contains("library_no_credential"),
        "{:?}",
        codes(&no_inject)
    );
    // A rule whose path_prefix does not cover the templates does not authenticate them.
    let narrow = manifest_with(BLOCK).replace(
        "- match: { host: api.forge.example }",
        "- match: { host: api.forge.example, path_prefix: /api/v9 }",
    );
    assert!(codes(&narrow).contains("library_no_credential"));
    // rewrite_host is refused.
    let rewritten = manifest_with(BLOCK).replace(
        "- match: { host: api.forge.example }",
        "- match: { host: api.forge.example }\n        rewrite_host: { template: \"{connection.tenant_host}\", zone: \"*.forge.example\" }",
    );
    assert!(codes(&rewritten).contains("library_host_not_exact"));
}

#[test]
fn encoding_rules() {
    let raw = mutated(
        "        content: \"$.content\"\n        encoding: \"$.encoding\"",
        "        content: \"$.content\"\n        encoding: raw",
    );
    assert!(
        codes(&raw).contains("library_json_path"),
        "raw endpoint with a content path"
    );
    let missing = mutated(
        "        content: \"$.content\"\n        encoding: \"$.encoding\"",
        "        encoding: base64",
    );
    assert!(
        codes(&missing).contains("library_json_path"),
        "JSON blob without a content path"
    );
}

#[test]
fn widening_on_add_and_on_change_but_not_when_identical() {
    let old = Manifest::parse(HEAD, "0.1.0").unwrap();
    let new = Manifest::parse(&manifest_with(BLOCK), "0.1.0").unwrap();
    assert_eq!(
        widens(&old, &new),
        vec![Widening::Library {
            app: "forge".into(),
            host: "api.forge.example".into()
        }]
    );
    assert!(widens(&new, &new).is_empty());
    let changed = Manifest::parse(
        &mutated(
            "/repos/{repo}/commits/{ref}",
            "/v2/repos/{repo}/commits/{ref}",
        ),
        "0.1.0",
    )
    .unwrap();
    assert_eq!(widens(&new, &changed).len(), 1);
    // Dropping the block is narrowing.
    assert!(widens(&new, &old).is_empty());
}

#[test]
fn the_block_is_copied_into_the_snapshot() {
    use aurora_registry::snapshot::{ActivePackage, compile};
    let m = Manifest::parse(&manifest_with(BLOCK), "0.1.0").unwrap();
    let c = compile(
        &[ActivePackage {
            manifest: m,
            digest: "d".into(),
            publisher: "aurora".into(),
            hooks_digest: None,
        }],
        &[],
        &[],
        1,
    )
    .unwrap();
    let j: serde_json::Value = serde_json::from_slice(&c.json).unwrap();
    assert_eq!(j["apps"][0]["library"]["request_host"], "api.forge.example");
    let back: Library = serde_json::from_value(j["apps"][0]["library"].clone()).unwrap();
    assert_eq!(back, lib());
    // an app without the block serializes none
    let c = compile(
        &[ActivePackage {
            manifest: Manifest::parse(HEAD, "0.1.0").unwrap(),
            digest: "d".into(),
            publisher: "aurora".into(),
            hooks_digest: None,
        }],
        &[],
        &[],
        1,
    )
    .unwrap();
    let j: serde_json::Value = serde_json::from_slice(&c.json).unwrap();
    assert!(j["apps"][0].get("library").is_none());
}

// ---- the built-in packages ------------------------------------------------------------------

/// (P5-SKLIB-1, D-448) The built-in GitHub and GitLab packages no longer carry a `library` block
/// (their libraries are git URLs now); they stay valid and clean.
#[test]
fn builtin_github_and_gitlab_carry_no_library_block_and_stay_valid() {
    for id in ["github", "gitlab"] {
        let p = format!(
            "{}/../../plugins/builtin/{id}/plugin.yaml",
            env!("CARGO_MANIFEST_DIR")
        );
        let m = Manifest::parse(&std::fs::read_to_string(p).unwrap(), "9.9.9").unwrap();
        let v = validate::manifest(&m);
        assert!(v.is_empty(), "{id}: {v:?}");
        assert!(
            m.apps.iter().all(|a| a.library.is_none()),
            "{id} still has a library block"
        );
        assert!(validate::warnings(&m).is_empty(), "{id}");
    }
}
