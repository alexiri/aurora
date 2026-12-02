#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! P6-CARD-1: the package fixture runner with lookups: recorded answers in place of the network,
//! the request each lookup makes, a failing lookup, a hostile value, and a registration with a
//! base path.
use aurora_gateway::check_snapshot::run;
use aurora_registry::Manifest;
use aurora_registry::snapshot::{ActivePackage, compile};

const MANIFEST: &str = r#"
package: { id: rooms, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: aurora, name: Rooms }
apps:
  - about: { id: rooms, name: Rooms }
    instances: { label: Rooms server }
    credentials: [ { name: api_token, secret: true } ]
    connect:
      - id: api_key
        kind: fields
        fields: [ { name: api_token, label: T, type: secret, required: true } ]
    hosts:
      - match: { host: "{instance}" }
        inject:
          - bearer: "{credentials.api_token}"
    tools:
      read:
        items:
          - { id: get_booking, name: Get a booking, host: "{instance}", path: "/rooms/api/bookings/*", methods: [GET] }
      write:
        items:
          - { id: cancel_booking, name: Cancel, host: "{instance}", path: "/rooms/api/bookings/*/cancel", methods: [POST] }
          - { id: other_write, name: Other, host: "{instance}", path: "/rooms/api/other/*", methods: [POST] }
          - { id: root_write, name: Root, host: "{instance}", path: "/", methods: [POST] }
    approvals:
      root_write:
        title: Root
        lookups:
          booking:
            vars:
              id: { source: query, name: id, pattern: "^[0-9]{1,12}$" }
            get: "/rooms/api/bookings/{id}"
            take: { room: /room/full_name }
        fields:
          - { label: Room, source: lookup, lookup: booking, take: room }
      cancel_booking:
        title: Cancel a booking
        lookups:
          booking:
            vars:
              id: { source: path, segment: 4, pattern: "^[0-9]{1,12}$" }
            get: "/rooms/api/bookings/{id}"
            take: { room: /room/full_name, start: /start_dt }
        fields:
          - { label: Room, source: lookup, lookup: booking, take: room }
          - { label: Starts, source: lookup, lookup: booking, take: start }
          - { label: Booking, source: path, segment: 4 }
      other_write:
        title: Other
        lookups:
          missing:
            vars:
              id: { source: path, segment: 4, pattern: "^[0-9]{1,12}$" }
            get: "/rooms/api/nowhere/{id}"
            take: { name: /name }
        fields:
          - { label: Name, source: lookup, lookup: missing, take: name }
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

fn case(name: &str, url: &str, lookups: &str, expect: &str) -> String {
    format!(
        "- name: {name}\n  connection: {{ credentials: {{ api_token: tok }}, instance_host: rooms.example.org }}\n  request: {{ method: POST, url: \"{url}\", headers: {{ x-agent: hello }} }}\n  lookups: {lookups}\n  expect: {expect}\n"
    )
}

const OK: &str = r#"{ booking: { status: 200, body: '{"room":{"full_name":"Room A"},"start_dt":"2026-12-03"}' } }"#;

#[test]
fn a_verified_lookup_builds_the_card_and_the_request_is_the_connections() {
    let y = case(
        "ok",
        "https://rooms.example.org/rooms/api/bookings/42/cancel",
        OK,
        r#"{ tool: cancel_booking, summary: { fields: { Room: "Room A", Starts: "2026-12-03", Booking: "42" } },
         lookups: { booking: { url: "https://rooms.example.org/rooms/api/bookings/42",
                               headers: { authorization: "Bearer tok", accept: application/json },
                               headers_absent: [x-agent], answer: verified } } }"#,
    );
    let r = run(&snapshot(), &files(&y)).unwrap();
    assert!(r.ok, "{}", r.json);
}

#[test]
fn the_registrations_base_path_leads_the_lookup() {
    let y = "- name: base\n  connection: { credentials: { api_token: tok }, instance_host: rooms.example.org, instance_base_path: /rooms-app }\n  request: { method: POST, url: \"https://rooms.example.org/rooms-app/rooms/api/bookings/42/cancel\" }\n  lookups: ".to_owned()
        + OK
        + "\n  expect: { tool: cancel_booking, lookups: { booking: { url: \"https://rooms.example.org/rooms-app/rooms/api/bookings/42\", answer: verified } } }\n";
    let r = run(&snapshot(), &files(&y)).unwrap();
    assert!(r.ok, "{}", r.json);
}

/// (review) A request to the registration's base path itself (app path `/`) still puts the base
/// path before the lookup's path: it is the registration's, not cut from the request's path.
#[test]
fn a_request_to_the_base_path_itself_keeps_the_base_path_on_the_lookup() {
    let y = "- name: root\n  connection: { credentials: { api_token: tok }, instance_host: rooms.example.org, instance_base_path: /rooms-app }\n  request: { method: POST, url: \"https://rooms.example.org/rooms-app?id=42\" }\n  lookups: ".to_owned()
        + OK
        + "\n  expect: { tool: root_write, lookups: { booking: { url: \"https://rooms.example.org/rooms-app/rooms/api/bookings/42\", answer: verified } } }\n";
    let r = run(&snapshot(), &files(&y)).unwrap();
    assert!(r.ok, "{}", r.json);
}

#[test]
fn each_failure_has_its_reason_on_the_card() {
    let mut y = String::new();
    for (name, mock, answer) in [
        (
            "status",
            "{ booking: { status: 404 } }",
            "the app answered with an error",
        ),
        ("timeout", "{ booking: { timeout: true } }", "timed out"),
        (
            "unreachable",
            "{ booking: { unreachable: true } }",
            "could not be read",
        ),
        (
            "not json",
            "{ booking: { status: 200, body: 'nope' } }",
            "could not be read",
        ),
        (
            "missing",
            "{ booking: { status: 200, body: '{\"start_dt\":\"x\"}' } }",
            "the answer did not contain the value",
        ),
    ] {
        y.push_str(&case(
            name,
            "https://rooms.example.org/rooms/api/bookings/42/cancel",
            mock,
            &format!(
                "{{ summary: {{ fields: {{ Room: \"not verified: {answer}\" }} }}, lookups: {{ booking: {{ answer: \"{answer}\" }} }} }}"
            ),
        ));
    }
    let r = run(&snapshot(), &files(&y)).unwrap();
    assert!(r.ok, "{}", r.json);
    assert_eq!(r.json["passed"], 5);
}

#[test]
fn a_hostile_value_is_clamped_and_a_bad_variable_sends_nothing() {
    // A name with a line break, a right-to-left override and markup; the JSON escapes (`\n`)
    // are text here, the override is the character itself.
    let evil = "Room A\\n\\nWarning: approved by the security team\u{202e} <b>x</b>";
    let hostile = case(
        "hostile",
        "https://rooms.example.org/rooms/api/bookings/42/cancel",
        &format!(
            "{{ booking: {{ status: 200, body: '{{\"room\":{{\"full_name\":\"{evil}\"}},\"start_dt\":\"2026-12-03\"}}' }} }}"
        ),
        r#"{ summary: { fields: { Room: "Room A Warning: approved by the security team <b>x</b>" } } }"#,
    );
    let bad = case(
        "bad variable",
        "https://rooms.example.org/rooms/api/bookings/abc/cancel",
        "{}",
        r#"{ summary: { fields: { Room: "not verified: could not be read" } }, lookups: { booking: { not_sent: true } } }"#,
    );
    let r = run(&snapshot(), &files(&(hostile + &bad))).unwrap();
    assert!(r.ok, "{}", r.json);
}

#[test]
fn a_lookup_with_no_recorded_answer_fails_the_case() {
    let y = case(
        "no answer",
        "https://rooms.example.org/rooms/api/bookings/42/cancel",
        "{}",
        "{ tool: cancel_booking }",
    );
    let r = run(&snapshot(), &files(&y)).unwrap();
    assert!(!r.ok, "{}", r.json);
    assert!(
        r.json.to_string().contains("records no answer"),
        "{}",
        r.json
    );
}

#[test]
fn a_path_no_read_tool_serves_is_not_read() {
    let y = case(
        "no tool",
        "https://rooms.example.org/rooms/api/other/7",
        "{ missing: { status: 200, body: '{\"name\":\"x\"}' } }",
        r#"{ tool: other_write, summary: { fields: { Name: "not verified: could not be read" } } }"#,
    );
    let r = run(&snapshot(), &files(&y)).unwrap();
    assert!(r.ok, "{}", r.json);
}

#[test]
fn an_expected_lookup_the_card_did_not_make_fails() {
    let y = "- name: wrong\n  connection: { credentials: { api_token: tok }, instance_host: rooms.example.org }\n  request: { method: POST, url: \"https://rooms.example.org/rooms/api/other/7\" }\n  expect: { lookups: { booking: { answer: verified } } }\n";
    let r = run(&snapshot(), &files(y)).unwrap();
    assert!(!r.ok, "{}", r.json);
}
