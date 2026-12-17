#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use aurora_gateway::check_snapshot::run;
use aurora_registry::Manifest;
use aurora_registry::snapshot::{ActivePackage, compile};

const MANIFEST: &str = r#"
package: { id: todoist, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: aurora, name: Todoist }
apps:
  - about: { id: todoist, name: Todoist }
    credentials: [ { name: api_token, secret: true } ]
    connect:
      - id: api_key
        kind: fields
        fields: [ { name: api_token, label: T, type: secret, required: true } ]
    hosts:
      - match: { host: api.todoist.com }
        inject:
          - bearer: "{credentials.api_token}"
    tools:
      write:
        items:
          - { id: close_task, name: Close, host: api.todoist.com, path: "/rest/v2/tasks/*/close", methods: [POST] }
"#;

fn snapshot() -> Vec<u8> {
    let p = ActivePackage {
        manifest: Manifest::parse(MANIFEST, "0.1.0").unwrap(),
        digest: "d".into(),
        publisher: "aurora".into(),
        hooks_digest: None,
    };
    compile(&[p], &[], &[], 1).unwrap().json
}

fn files(y: &str) -> Vec<(String, String)> {
    vec![("t.yaml".into(), y.into())]
}

#[test]
fn bearer_tool_and_generic_summary_pass() {
    let y = r#"
- name: close
  connection: { credentials: { api_token: tok } }
  request: { method: POST, url: "https://api.todoist.com/rest/v2/tasks/123/close" }
  expect:
    app: todoist
    tool: close_task
    upstream: { headers: { Authorization: "Bearer tok" } }
    summary: { fields: { Host: api.todoist.com } }
- name: unmatched host
  request: { method: GET, url: "https://other.example.com/x" }
  expect: { unmatched: true }
- name: hook case
  request: { method: GET, url: "https://api.todoist.com/x" }
  hook: { name: approval.summarize }
"#;
    let r = run(&snapshot(), &files(y)).unwrap();
    assert!(r.ok, "{}", r.json);
    assert_eq!(
        (r.json["passed"].as_u64(), r.json["skipped"].as_u64()),
        (Some(2), Some(1))
    );
}

#[test]
fn mismatch_fails_and_missing_credential_is_reported() {
    let y = r#"
- name: wrong
  connection: { credentials: { api_token: tok } }
  request: { method: GET, url: "https://api.todoist.com/rest/v2/tasks" }
  expect: { upstream: { headers: { authorization: "Bearer other" } } }
- name: no creds
  request: { method: GET, url: "https://api.todoist.com/rest/v2/tasks" }
"#;
    let r = run(&snapshot(), &files(y)).unwrap();
    assert!(!r.ok);
    assert_eq!(r.json["failed"], 2);
}

#[test]
fn headers_absent_passes_when_missing_and_fails_when_sent_case_insensitive() {
    // The bearer is injected on api.todoist.com, so `Authorization` is present there.
    let y = r#"
- name: present header fails
  connection: { credentials: { api_token: tok } }
  request: { method: GET, url: "https://api.todoist.com/rest/v2/tasks" }
  expect: { upstream: { headers_absent: [Authorization] } }
- name: absent header passes
  connection: { credentials: { api_token: tok } }
  request: { method: GET, url: "https://api.todoist.com/rest/v2/tasks" }
  expect: { upstream: { headers_absent: [x-api-key, X-Other] } }
- name: client-sent header also counts
  connection: { credentials: { api_token: tok } }
  request: { method: GET, url: "https://api.todoist.com/rest/v2/tasks", headers: { X-Leak: "1" } }
  expect: { upstream: { headers_absent: [x-leak] } }
"#;
    let r = run(&snapshot(), &files(y)).unwrap();
    assert!(!r.ok);
    assert_eq!(
        (r.json["passed"].as_u64(), r.json["failed"].as_u64()),
        (Some(1), Some(2))
    );
    let text = r.json.to_string();
    assert!(text.contains("headers_absent.Authorization"), "{text}");
    assert!(text.contains("headers_absent.x-leak"), "{text}");
}

const GMAIL: &str = r#"
package: { id: mailapp, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: aurora, name: Mail }
apps:
  - about: { id: mailapp, name: Mail, web_hosts: [mail.example.com] }
    credentials: [ { name: api_token, secret: true } ]
    connect:
      - id: api_key
        kind: fields
        fields: [ { name: api_token, label: T, type: secret, required: true } ]
    hosts:
      - match: { host: api.mail.example.com }
        inject:
          - bearer: "{credentials.api_token}"
    tools:
      write:
        items:
          - { id: send_message, name: Send, host: api.mail.example.com, path: "/v1/send", methods: [POST] }
    approvals:
      send_message:
        title: Send email
        fields:
          - { label: To, source: body, steps: [ { json: /raw }, { base64url: {} }, { mime_header: To } ] }
          - { label: Subject, source: body, steps: [ { json: /raw }, { base64url: {} }, { mime_header: Subject } ] }
          - { label: Auth, source: header, name: authorization }
        link: "https://mail.example.com/mail/#{field.Subject}"
"#;

#[test]
fn body_source_template_summary_passes() {
    use base64::Engine;
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode("To: bob@example.com\r\nSubject: Hi\r\n\r\nbody");
    let body = serde_json::json!({ "raw": raw }).to_string();
    let y = format!(
        r#"
- name: send
  connection: {{ credentials: {{ api_token: tok }} }}
  request:
    method: POST
    url: "https://api.mail.example.com/v1/send"
    headers: {{ authorization: "Bearer leak" }}
    body: '{body}'
  expect:
    tool: send_message
    summary: {{ title: Send email, fields: {{ To: bob@example.com, Subject: Hi }} }}
"#
    );
    let p = ActivePackage {
        manifest: Manifest::parse(GMAIL, "0.1.0").unwrap(),
        digest: "d".into(),
        publisher: "aurora".into(),
        hooks_digest: None,
    };
    let snap = compile(&[p], &[], &[], 1).unwrap().json;
    let r = run(&snap, &files(&y)).unwrap();
    assert!(r.ok, "{}", r.json);
    let s = &r.json["results"][0]["observed"]["summary"];
    assert_eq!(s["source"], "template");
    assert!(!s.to_string().contains("leak"), "{s}");
    assert_eq!(s["link"], "https://mail.example.com/mail/#Hi");
}

#[test]
fn path_hygiene_runs_before_matching_as_in_production() {
    // (FIX-216) dot segments, encoded slashes and dot segments written `%2e%2e` are refused with
    // `ambiguous_path`; `//` is normalized and then matches; a normal path is unchanged.
    let mut y = String::new();
    for (n, p) in [
        ("dotdot", "/rest/v2/tasks/../tasks/1/close"),
        ("encoded dots", "/rest/v2/tasks/%2e%2e/1/close"),
        ("encoded slash", "/rest/v2/tasks/1%2F2/close"),
        ("dot", "/rest/v2/tasks/./close"),
    ] {
        y.push_str(&format!(
            "- name: {n}\n  request: {{ method: POST, url: \"https://api.todoist.com{p}\" }}\n  expect: {{ refused: ambiguous_path }}\n"
        ));
    }
    y.push_str(
        "- name: double slash\n  connection: { credentials: { api_token: tok } }\n  request: { method: POST, url: \"https://api.todoist.com//rest/v2//tasks/1/close\" }\n  expect: { tool: close_task }\n\
- name: normal\n  connection: { credentials: { api_token: tok } }\n  request: { method: POST, url: \"https://api.todoist.com/rest/v2/tasks/1/close\" }\n  expect: { tool: close_task }\n",
    );
    let r = run(&snapshot(), &files(&y)).unwrap();
    assert!(r.ok, "{}", r.json);
    assert_eq!(r.json["passed"], 6);
}

#[test]
fn ambiguous_path_expected_but_not_refused_fails() {
    let y = r#"
- name: wrong
  connection: { credentials: { api_token: tok } }
  request: { method: POST, url: "https://api.todoist.com/rest/v2/tasks/1/close" }
  expect: { refused: ambiguous_path }
- name: unexpected refusal
  request: { method: POST, url: "https://api.todoist.com/rest/v2/tasks/../close" }
  expect: { tool: close_task }
"#;
    let r = run(&snapshot(), &files(y)).unwrap();
    assert!(!r.ok);
    assert_eq!(r.json["failed"], 2);
}

fn untooled_snapshot(value: &str) -> Vec<u8> {
    let manifest = MANIFEST.replace(
        "    hosts:\n",
        &format!("    grants: {{ block_untooled: {value} }}\n    hosts:\n"),
    );
    let p = ActivePackage {
        manifest: Manifest::parse(&manifest, "0.1.0").unwrap(),
        digest: "d".into(),
        publisher: "aurora".into(),
        hooks_digest: None,
    };
    compile(&[p], &[], &[], 1).unwrap().json
}

#[test]
fn untooled_requests_are_refused_as_in_production_for_each_block_untooled_value() {
    // (FIX-385) `true` refuses every untooled request, `writes` the non-safe ones, `false` none.
    let case = |name: &str, method: &str, refused: bool| {
        let expect = if refused {
            "refused: app_untooled_blocked"
        } else {
            "app: todoist"
        };
        format!(
            "- name: {name}\n  connection: {{ credentials: {{ api_token: tok }} }}\n  request: {{ method: {method}, url: \"https://api.todoist.com/rest/v2/nothing\" }}\n  expect: {{ {expect} }}\n"
        )
    };
    for (value, get_refused, patch_refused) in [
        ("true", true, true),
        ("writes", false, true),
        ("false", false, false),
    ] {
        let y = format!(
            "{}{}",
            case("get", "GET", get_refused),
            case("patch", "PATCH", patch_refused)
        );
        let r = run(&untooled_snapshot(value), &files(&y)).unwrap();
        assert!(r.ok, "{value}: {}", r.json);
        assert_eq!(r.json["passed"], 2, "{value}: {}", r.json);
    }
}
