#![allow(clippy::unwrap_used)]
//! (FIX-343) The answer filter and the path endings of a tool's `routes`, on their own.
use aurora_registry::Manifest;
use aurora_registry::manifest::{AnswerShape, repository, tail_match, tail_ok};
use serde_json::{Value, json};

/// The shape the shipped GitLab package declares for a Git LFS batch answer.
fn shipped() -> AnswerShape {
    let yaml = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../plugins/builtin/gitlab/plugin.yaml"
    ))
    .unwrap();
    let m = Manifest::parse(&yaml, "9.9.9").unwrap();
    let tools = m.apps[0].tools.as_ref().unwrap();
    let shapes: Vec<AnswerShape> = [&tools.read, &tools.write]
        .into_iter()
        .flatten()
        .flat_map(|g| &g.items)
        .flat_map(|t| &t.routes)
        .filter_map(|r| r.answer_shape.clone())
        .collect();
    assert_eq!(shapes.len(), 2, "both batch routes declare their answer");
    assert_eq!(shapes[0], shapes[1]);
    shapes[0].clone()
}

fn reduced(body: &str) -> Option<Value> {
    shipped()
        .reduce(body.as_bytes())
        .map(|b| serde_json::from_slice(&b).unwrap())
}

const SECRET: &str = "Basic c2VjcmV0";

#[test]
fn an_answer_keeps_what_a_transfer_needs() {
    let whole = json!({"transfer": "basic", "hash_algo": "sha256", "objects": [
        {"oid": "a", "size": 5, "authenticated": true, "actions": {
            "download": {"href": "https://g.example/r.git/objects/a",
                         "expires_at": "2030-01-01T00:00:00Z", "expires_in": 60}}},
        {"oid": "b", "size": 7, "actions": {
            "upload": {"href": "https://g.example/r.git/objects/b/7",
                       "header": {"Content-Type": "application/octet-stream",
                                  "Transfer-Encoding": "chunked"}},
            "verify": {"href": "https://g.example/r.git/info/lfs/objects/verify"}}},
        {"oid": "c", "size": 9, "error": {"code": 404, "message": "not found"}}
    ]});
    assert_eq!(reduced(&whole.to_string()), Some(whole));
}

#[test]
fn unknown_members_and_every_authorization_are_dropped_at_every_depth() {
    let auth = json!({"Authorization": SECRET});
    let answer = json!({"Authorization": SECRET, "header": auth, "x": 1, "objects": [
        {"oid": "a", "size": 5, "Authorization": SECRET, "header": auth,
         "error": {"code": 1, "message": "m", "Authorization": SECRET},
         "actions": {"Authorization": SECRET, "header": auth, "mirror": {"header": auth},
            "download": {"href": "https://g.example/a", "header": auth,
                         "Authorization": SECRET},
            "upload": {"href": "https://g.example/b", "header": {
                "Authorization": SECRET, "authorization": SECRET,
                "AUTHORIZATION": SECRET, "X-Token": SECRET,
                "Content-Type": "application/octet-stream"}},
            "verify": {"href": "https://g.example/c", "header": auth}}}
    ]});
    assert_eq!(
        reduced(&answer.to_string()),
        Some(json!({"objects": [{"oid": "a", "size": 5,
            "error": {"code": 1, "message": "m"},
            "actions": {
                "download": {"href": "https://g.example/a"},
                "upload": {"href": "https://g.example/b",
                           "header": {"Content-Type": "application/octet-stream"}},
                "verify": {"href": "https://g.example/c"}}}]}))
    );
    let nulls = r#"{"transfer":null,"objects":[{"oid":"a","size":1,"actions":null}]}"#;
    assert_eq!(
        reduced(nulls),
        Some(json!({"objects": [{"oid": "a", "size": 1}]}))
    );
}

/// An address on another host is what it is today, a request the gateway treats as any other.
/// One that carries a user or password would hand the caller a credential.
#[test]
fn an_address_with_a_user_or_no_web_address_withholds_the_answer() {
    let with = |href: &str| {
        reduced(
            &json!({"objects": [{"oid": "a", "size": 1,
                "actions": {"download": {"href": href}}}]})
            .to_string(),
        )
    };
    for kept in [
        "https://objects.elsewhere.example/b/a?X-Amz-Signature=abc",
        "http://10.0.0.1:9000/a",
        "https://g.example/a@b",
        "https://g.example/a?u=x@y",
    ] {
        assert!(with(kept).is_some(), "{kept}");
    }
    for refused in [
        "https://oauth2:token@g.example/a",
        "https://token@g.example/a",
        "https://@g.example/a",
        "http://u:p@other.example/a",
        "https://g.example\\@other.example/a",
        "//user:p@g.example/a",
        "ssh://git@g.example/a",
        "file:///etc/passwd",
        "/relative",
        "https:///a",
        "https://g.example/a b",
        "https://g.example/a\n",
        "HTTPS://u@g.example/a",
        "",
    ] {
        assert_eq!(with(refused), None, "{refused:?}");
    }
}

#[test]
fn an_answer_of_another_shape_is_withheld() {
    for body in [
        "",
        "<html></html>",
        "[]",
        "\"x\"",
        "null",
        r#"{"objects":{}}"#,
        r#"{"objects":[1]}"#,
        r#"{"objects":[null]}"#,
        r#"{"objects":[{"oid":{"Authorization":"x"}}]}"#,
        r#"{"objects":[{"size":"5"}]}"#,
        r#"{"objects":[{"authenticated":"yes"}]}"#,
        r#"{"objects":[{"actions":[]}]}"#,
        r#"{"objects":[{"actions":{"download":"https://g.example/a"}}]}"#,
        r#"{"objects":[{"actions":{"download":{"href":["https://g.example/a"]}}}]}"#,
        r#"{"objects":[{"actions":{"upload":{"header":"Authorization: x"}}}]}"#,
        r#"{"objects":[{"error":"x"}]}"#,
        r#"{"transfer":["basic"]}"#,
        r#"{"objects":[]} {}"#,
    ] {
        assert_eq!(reduced(body), None, "{body}");
    }
}

#[test]
fn an_answer_that_repeats_a_name_is_withheld() {
    for body in [
        r#"{"objects":[],"objects":[]}"#,
        r#"{"objects":[{"oid":"a","oid":"b"}]}"#,
        r#"{"objects":[],"x":{"y":1,"y":2}}"#,
        r#"{"objects":[{"actions":{"download":{"href":"https://g.example/a","href":"https://g.example/b"}}}]}"#,
    ] {
        assert_eq!(reduced(body), None, "{body}");
    }
}

#[test]
fn tails_match_the_end_of_a_path_segment_by_segment() {
    let t = "*.git/info/lfs/locks/{}/unlock";
    assert_eq!(
        tail_match(t, "/a/b/r.git/info/lfs/locks/7/unlock"),
        Some(Some("7"))
    );
    assert_eq!(
        tail_match(t, "/r.git/info/lfs/locks/7/unlock/"),
        Some(Some("7"))
    );
    for no in [
        "/a/.git/info/lfs/locks/7/unlock",
        "/a/r/info/lfs/locks/7/unlock",
        "/a/r.git/info/lfs/locks//unlock",
        "/a/r.git/info/lfs/locks/7/unlock//",
        "/a/r.git/info/lfs/locks/7/unlock/x",
        "/info/lfs/locks/7/unlock",
    ] {
        assert_eq!(tail_match(t, no), None, "{no}");
    }
    // A `-` segment before the tail starts a server's own routes: no repository lies there.
    for no in [
        "/g/r/-/update/main/x.git/info/lfs/locks/7/unlock",
        "/-/x.git/info/lfs/locks/7/unlock",
        "/g/-/r.git/info/lfs/locks/7/unlock",
    ] {
        assert_eq!(tail_match(t, no), None, "{no}");
    }
    // A name that only holds a `-` is a name.
    assert_eq!(
        tail_match(t, "/a-b/-r/r-.git/info/lfs/locks/-/unlock"),
        Some(Some("-"))
    );
    assert_eq!(
        repository("/a/b/r.git/info/lfs/locks"),
        Some("a/b/r.git".to_owned())
    );
    assert_eq!(repository("/a/b"), None);
    assert!(tail_ok(t));
    for bad in ["", "/a", "a//b", "a*", "**", "{}/{}", "a/b/c/d/e/f/g/h/i"] {
        assert!(!tail_ok(bad), "{bad}");
    }
}

/// The package linter holds routes, answer shapes and the card fields to their shapes.
#[test]
fn the_linter_refuses_a_broken_route() {
    // The 1.20.0 package is where these route shapes are written out.
    let yaml = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/previous/gitlab-1.20.0.yaml"
    ))
    .unwrap();
    for (from, to, code) in [
        (
            "tail: \"*.git/info/lfs/objects/batch\"",
            "tail: \"**/batch\"",
            "tool_route_tail",
        ),
        (
            "{ tail: \"*.git/info/lfs/locks\", methods: [GET] }",
            "{ tail: \"*.git/info/lfs/locks\", methods: [DELETE] }",
            "tool_route_methods",
        ),
        (
            "{ tail: \"*.git/info/lfs/locks\", methods: [GET] }",
            "{ tail: \"*.git/info/lfs/locks\", methods: [GET], when_body: { member: a, value: b } }",
            "tool_route_when_body",
        ),
        (
            "{ tail: \"*.git/info/lfs/locks\", methods: [GET] }",
            "{ tail: \"*.git/info/lfs/locks\", methods: [GET], answer_shape: string }",
            "tool_answer_shape",
        ),
        (
            "body_check: { json_only: true, media_type: application/vnd.git-lfs+json }",
            "body_check: { media_type: application/vnd.git-lfs+json }",
            "body_check_media_type",
        ),
        (
            "tail: \"*.git/gitlab-lfs/objects/{}/*\" }",
            "tail: \"*.git/gitlab-lfs/objects\" }",
            "card_tail_invalid",
        ),
    ] {
        assert!(yaml.contains(from), "{from}");
        let broken = yaml.replacen(from, to, 1);
        let mut m = Manifest::parse(&broken, "9.9.9").unwrap();
        for a in &mut m.apps {
            a.agent = None;
        }
        let found: Vec<&str> = aurora_registry::validate::manifest(&m)
            .into_iter()
            .map(|v| v.code)
            .collect();
        assert!(found.contains(&code), "{code}: {found:?}");
    }
}
