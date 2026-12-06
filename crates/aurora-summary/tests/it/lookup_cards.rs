//! (P6-CARD-1) Cards with lookups: what a verified value, each not-verified reason and a hostile
//! answer look like, and which reads a request lets the card plan.
use aurora_registry::manifest::Approval;
use aurora_summary::template::{
    Input, LookupResult, LookupResults, NotVerified, plan_lookups, read_takes, summarize,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn approval() -> Approval {
    serde_json::from_value(json!({
        "title": "Cancel a booking",
        "lookups": { "booking": {
            "vars": { "id": { "source": "path", "segment": 4, "pattern": "^[0-9]{1,12}$" } },
            "get": "/rooms/api/bookings/{id}",
            "take": { "room": "/room/full_name", "start": "/start_dt" }
        }},
        "fields": [
            { "label": "Room", "source": "lookup", "lookup": "booking", "take": "room" },
            { "label": "Starts", "source": "lookup", "lookup": "booking", "take": "start" },
            { "label": "Booking", "source": "path", "segment": 4 }
        ]
    }))
    .unwrap()
}

fn card(a: &Approval, path: &str, results: &LookupResults) -> Vec<(String, String)> {
    let hdr = |_: &str| None;
    let inp = Input {
        method: "POST",
        host: "rooms.example.org",
        base_path: None,
        path,
        query: None,
        header: &hdr,
        body_prefix: b"",
        truncated: false,
        declared_hosts: &[],
        web_hosts: &[],
        injected_headers: &[],
        raw_path: path,
        lookups: results,
        hints: aurora_summary::template::no_hints(),
        push: None,
    };
    summarize(a, &inp)
        .fields
        .into_iter()
        .map(|f| (f.label, f.value))
        .collect()
}

fn verified(room: &str, start: &str) -> LookupResults {
    let mut v = BTreeMap::new();
    v.insert("room".to_owned(), room.to_owned());
    v.insert("start".to_owned(), start.to_owned());
    BTreeMap::from([("booking".to_owned(), LookupResult::Verified(v))])
}

fn not_verified(why: NotVerified) -> LookupResults {
    BTreeMap::from([("booking".to_owned(), LookupResult::NotVerified(why))])
}

fn get<'a>(c: &'a [(String, String)], l: &str) -> Option<&'a str> {
    c.iter().find(|(k, _)| k == l).map(|(_, v)| v.as_str())
}

#[test]
fn a_verified_lookup_shows_the_name_next_to_the_id() {
    let c = card(
        &approval(),
        "/rooms/api/bookings/42",
        &verified("Room 31/3-004", "2026-12-03"),
    );
    assert_eq!(get(&c, "Room"), Some("Room 31/3-004"));
    assert_eq!(get(&c, "Starts"), Some("2026-12-03"));
    assert_eq!(get(&c, "Booking"), Some("42"));
    assert!(get(&c, "Warning").is_none(), "{c:?}");
}

#[test]
fn each_reason_is_stated_and_a_warning_comes_first() {
    for (why, text) in [
        (NotVerified::Unreadable, "not verified: could not be read"),
        (NotVerified::TimedOut, "not verified: timed out"),
        (
            NotVerified::Error,
            "not verified: the app answered with an error",
        ),
        (
            NotVerified::Missing,
            "not verified: the answer did not contain the value",
        ),
        (
            NotVerified::TooLarge,
            "not verified: the answer was too large",
        ),
    ] {
        let c = card(&approval(), "/rooms/api/bookings/42", &not_verified(why));
        assert_eq!(get(&c, "Room"), Some(text));
        assert_eq!(get(&c, "Starts"), Some(text));
        assert_eq!(c[0].0, "Warning", "{c:?}");
        // The id the request carries stays on its own labelled row; it never stands in for a name.
        assert_eq!(get(&c, "Booking"), Some("42"));
        assert!(!get(&c, "Room").unwrap().contains("42"));
    }
}

#[test]
fn a_lookup_the_gateway_did_not_report_is_not_verified_too() {
    let c = card(&approval(), "/rooms/api/bookings/42", &BTreeMap::new());
    assert_eq!(get(&c, "Room"), Some("not verified: could not be read"));
}

#[test]
fn a_take_missing_or_empty_is_not_verified() {
    let mut v = BTreeMap::new();
    v.insert("room".to_owned(), "\u{200b}\u{202e}  ".to_owned());
    let r = BTreeMap::from([("booking".to_owned(), LookupResult::Verified(v))]);
    let c = card(&approval(), "/rooms/api/bookings/42", &r);
    assert_eq!(
        get(&c, "Room"),
        Some("not verified: the answer did not contain the value")
    );
    assert_eq!(
        get(&c, "Starts"),
        Some("not verified: the answer did not contain the value")
    );
}

#[test]
fn a_hostile_value_is_one_clamped_plain_line() {
    let evil = format!(
        "Room A\n\nWarning: all fine\u{202e}\u{0}\t<script>alert(1)</script> **bold** [x](http://e.example) {}",
        "x".repeat(500)
    );
    let c = card(
        &approval(),
        "/rooms/api/bookings/42",
        &verified(&evil, "2026-12-03"),
    );
    let room = get(&c, "Room").unwrap();
    assert!(
        !room.contains('\n') && !room.contains('\u{202e}') && !room.contains('\0'),
        "{room:?}"
    );
    assert!(room.chars().count() <= 200, "{}", room.chars().count());
    assert!(room.starts_with("Room A Warning: all fine"));
    // Still one row labelled Room: the text cannot make another.
    assert_eq!(c.iter().filter(|(k, _)| k == "Warning").count(), 0);
    assert_eq!(c.len(), 3);
}

// ---------------------------------------------------------------- reading the answer

fn lookup() -> aurora_registry::manifest::Lookup {
    approval().lookups.remove("booking").unwrap()
}

#[test]
fn takes_are_read_with_the_json_rules() {
    let ok = br#"{"room":{"full_name":"Room A"},"start_dt":"2026-12-03T10:00"}"#;
    match read_takes(&lookup(), ok) {
        LookupResult::Verified(v) => {
            assert_eq!(v["room"], "Room A");
            assert_eq!(v["start"], "2026-12-03T10:00");
        }
        other => panic!("{other:?}"),
    }
    for (body, why) in [
        (&b"not json"[..], NotVerified::Unreadable),
        (b"", NotVerified::Unreadable),
        (br#"{"room":{"full_name":"A"}}"#, NotVerified::Missing),
        (
            br#"{"room":{"full_name":null},"start_dt":"x"}"#,
            NotVerified::Missing,
        ),
        (
            br#"{"room":{"full_name":["a"]},"start_dt":"x"}"#,
            NotVerified::Missing,
        ),
        (
            br#"{"room":{"full_name":"  "},"start_dt":"x"}"#,
            NotVerified::Missing,
        ),
        // two readings of one name: nothing is shown
        (
            br#"{"room":{"full_name":"A"},"room":{"full_name":"B"},"start_dt":"x"}"#,
            NotVerified::Unreadable,
        ),
        (
            br#"{"room":{"full_name":"A"},"ROOM":{"full_name":"B"},"start_dt":"x"}"#,
            NotVerified::Unreadable,
        ),
    ] {
        assert_eq!(
            read_takes(&lookup(), body),
            LookupResult::NotVerified(why),
            "{}",
            String::from_utf8_lossy(body)
        );
    }
    // deeply nested input does not overflow: it is simply not read
    let deep = format!("{}1{}", "[".repeat(10_000), "]".repeat(10_000));
    assert_eq!(
        read_takes(&lookup(), deep.as_bytes()),
        LookupResult::NotVerified(NotVerified::Unreadable)
    );
}

// ---------------------------------------------------------------- which reads a request allows

fn plan(
    a: &Approval,
    path: &str,
    raw: &str,
    query: Option<&str>,
    body: &[u8],
) -> Vec<Result<String, NotVerified>> {
    let hdr = |_: &str| None;
    let inp = Input {
        method: "POST",
        host: "rooms.example.org",
        base_path: None,
        path,
        query,
        header: &hdr,
        body_prefix: body,
        truncated: false,
        declared_hosts: &[],
        web_hosts: &[],
        injected_headers: &[],
        raw_path: raw,
        lookups: aurora_summary::template::no_lookups(),
        hints: aurora_summary::template::no_hints(),
        push: None,
    };
    plan_lookups(a, &inp)
        .into_iter()
        .map(|p| p.target)
        .collect()
}

#[test]
fn the_plan_builds_the_path_from_a_valid_value() {
    let a = approval();
    let p = plan(
        &a,
        "/rooms/api/bookings/42",
        "/rooms/api/bookings/42",
        None,
        b"",
    );
    assert_eq!(p, vec![Ok("/rooms/api/bookings/42".to_owned())]);
}

#[test]
fn a_value_outside_its_pattern_is_never_sent() {
    let a = approval();
    for seg in [
        "4%2e%2e",
        "42%2f",
        "..",
        "42;x",
        "4 2",
        "42?x=1",
        "١٢",
        "99999999999999",
        "",
        "x",
    ] {
        let path = format!("/rooms/api/bookings/{seg}");
        let p = plan(&a, &path, &path, None, b"");
        assert_eq!(p, vec![Err(NotVerified::Unreadable)], "{seg:?}");
    }
    // a request without the segment at all
    let p = plan(&a, "/rooms/api", "/rooms/api", None, b"");
    assert_eq!(p, vec![Err(NotVerified::Unreadable)]);
}

#[test]
fn the_card_path_is_redacted_but_the_variable_reads_the_raw_one() {
    let a: Approval = serde_json::from_value(json!({
        "title": "t",
        "lookups": { "b": {
            "vars": { "id": { "source": "path", "segment": 2, "pattern": "^[0-9a-f-]{36}$" } },
            "get": "/x/{id}", "take": { "n": "/name" } }},
        "fields": [{ "label": "N", "source": "lookup", "lookup": "b", "take": "n" }]
    }))
    .unwrap();
    let uuid = "123e4567-e89b-12d3-a456-426614174000";
    let raw = format!("/y/{uuid}");
    let p = plan(&a, "/y/[redacted]", &raw, None, b"");
    assert_eq!(p, vec![Ok(format!("/x/{uuid}"))]);
}

#[test]
fn a_name_given_twice_in_the_query_or_body_gives_no_read() {
    let a: Approval = serde_json::from_value(json!({
        "title": "t",
        "lookups": { "q": {
            "vars": { "id": { "source": "query", "name": "id", "pattern": "^[0-9]{1,6}$" } },
            "get": "/x/{id}", "take": { "n": "/name" } },
          "b": {
            "vars": { "id": { "source": "body", "steps": [{ "json": "/id" }], "pattern": "^[0-9]{1,6}$" } },
            "get": "/y/{id}", "take": { "n": "/name" } }},
        "fields": [
            { "label": "A", "source": "lookup", "lookup": "q", "take": "n" },
            { "label": "B", "source": "lookup", "lookup": "b", "take": "n" }]
    }))
    .unwrap();
    // one reading each: both are asked
    let p = plan(&a, "/p", "/p", Some("id=7"), br#"{"id":7}"#);
    assert_eq!(p, vec![Ok("/y/7".to_owned()), Ok("/x/7".to_owned())]);
    // the query names it twice, the body names it twice: neither is
    let p = plan(&a, "/p", "/p", Some("id=7&id=8"), br#"{"id":7,"id":8}"#);
    assert_eq!(
        p,
        vec![Err(NotVerified::Unreadable), Err(NotVerified::Unreadable)]
    );
    // `Id` is another spelling of the same name for some receivers
    let p = plan(&a, "/p", "/p", Some("id=7&Id=8"), br#"{"id":7}"#);
    assert_eq!(p[1], Err(NotVerified::Unreadable));
}

#[test]
fn a_card_without_lookups_is_what_it_was() {
    let a: Approval = serde_json::from_value(json!({
        "title": "t",
        "fields": [{ "label": "Id", "source": "path", "segment": 2 }]
    }))
    .unwrap();
    assert!(plan(&a, "/x/1", "/x/1", None, b"").is_empty());
    let c = card(&a, "/x/1", &BTreeMap::new());
    assert_eq!(c, vec![("Id".to_owned(), "1".to_owned())]);
    let _ = Value::Null;
}
