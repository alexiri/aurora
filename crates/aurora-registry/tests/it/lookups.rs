//! (P6-CARD-1) An approval entry's `lookups`: every refusal of the linter, the old gateway's
//! refusal of a package that names them, and the permission diff.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::collections::BTreeSet;

use aurora_registry::diff::{Widening, widens};
use aurora_registry::{Manifest, Violation, validate};

const LOOKUPS: &str = r#"        lookups:
          booking:
            vars:
              id: { source: path, segment: 4, pattern: "^[0-9]{1,12}$" }
            get: "/rooms/api/bookings/{id}"
            take:
              room: /room/full_name
              start: /start_dt"#;
const FIELDS: &str = r#"        fields:
          - { label: Room, source: lookup, lookup: booking, take: room }
          - { label: Starts, source: lookup, lookup: booking, take: start }"#;

fn manifest(entry: &str) -> String {
    format!(
        r#"package: {{ id: rooms-pkg, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: aurora, name: Rooms }}
apps:
  - about: {{ id: rooms, name: Rooms }}
    connect:
      - id: open
        kind: fields
        fields: []
    hosts:
      - match: {{ host: rooms.example.org }}
        inject: []
    tools:
      read:
        items:
          - {{ id: get_booking, name: Get a booking, host: rooms.example.org, path: /rooms/api/bookings/*, methods: [GET] }}
      write:
        items:
          - {{ id: cancel_booking, name: Cancel, host: rooms.example.org, path: /rooms/api/bookings/*/cancel, methods: [POST] }}
    approvals:
      cancel_booking:
        title: Cancel a booking
{entry}
"#
    )
}

fn good() -> String {
    manifest(&format!("{LOOKUPS}\n{FIELDS}"))
}

fn run(y: &str) -> Vec<Violation> {
    match Manifest::parse(y, "0.1.0") {
        Err(v) => v,
        Ok(m) => validate::manifest(&m),
    }
}

fn codes(y: &str) -> BTreeSet<&'static str> {
    run(y).iter().map(|v| v.code).collect()
}

fn with(from: &str, to: &str) -> String {
    let y = good();
    assert!(y.contains(from), "{from}");
    y.replacen(from, to, 1)
}

#[test]
fn a_well_formed_lookup_is_valid() {
    let v = run(&good());
    assert!(v.is_empty(), "{v:#?}");
}

#[test]
fn lookup_required_is_valid_with_a_lookup() {
    let y = format!("{LOOKUPS}\n{FIELDS}\n        lookup_required: true");
    assert!(run(&manifest(&y)).is_empty());
}

/// (FIX-331) `whole` belongs to a value of the request, not to a looked-up one.
#[test]
fn whole_is_for_a_value_of_the_request() {
    let message =
        "          - { label: Message, source: body, steps: [ { json: /m } ], whole: true }";
    assert!(run(&manifest(&format!("{LOOKUPS}\n{FIELDS}\n{message}"))).is_empty());
    assert_eq!(
        codes(&with("take: room }", "take: room, whole: true }")),
        BTreeSet::from(["card_whole_invalid"])
    );
}

#[test]
fn every_refusal() {
    let table: Vec<(String, &str)> = vec![
        // `get` shapes
        (
            with("/rooms/api/bookings/{id}", "rooms/api/bookings/{id}"),
            "lookup_get_invalid",
        ),
        (
            with("/rooms/api/bookings/{id}", "https://evil.example/{id}"),
            "lookup_get_invalid",
        ),
        (
            with("/rooms/api/bookings/{id}", "//evil.example/{id}"),
            "lookup_get_invalid",
        ),
        (
            with("/rooms/api/bookings/{id}", "/rooms/../{id}"),
            "lookup_get_invalid",
        ),
        (
            with("/rooms/api/bookings/{id}", "/rooms/./{id}"),
            "lookup_get_invalid",
        ),
        (
            with("/rooms/api/bookings/{id}", "/rooms//{id}"),
            "lookup_get_invalid",
        ),
        (
            with("/rooms/api/bookings/{id}", "/rooms/%2e%2e/{id}"),
            "lookup_get_invalid",
        ),
        (
            with("/rooms/api/bookings/{id}", "/rooms/{id}#x"),
            "lookup_get_invalid",
        ),
        (
            with("/rooms/api/bookings/{id}", "/rooms/{id"),
            "lookup_get_invalid",
        ),
        (
            with("/rooms/api/bookings/{id}", "/rooms/{id}/{nope}"),
            "lookup_get_unknown_var",
        ),
        // a variable that is declared and never used
        (
            with(
                "get: \"/rooms/api/bookings/{id}\"",
                "get: \"/rooms/api/bookings/1\"",
            ),
            "lookup_var_unused",
        ),
        // patterns
        (
            with("^[0-9]{1,12}$", "[0-9]{1,12}"),
            "lookup_var_pattern_invalid",
        ),
        (
            with("^[0-9]{1,12}$", "^.{1,12}$"),
            "lookup_var_pattern_invalid",
        ),
        (
            with("^[0-9]{1,12}$", "^[0-9]+$"),
            "lookup_var_pattern_invalid",
        ),
        (
            with("^[0-9]{1,12}$", "^[0-9.]{1,12}$"),
            "lookup_var_pattern_invalid",
        ),
        (
            with("^[0-9]{1,12}$", "^[0-9/]{1,12}$"),
            "lookup_var_pattern_invalid",
        ),
        (
            with("^[0-9]{1,12}$", "^[0-9]{1,500}$"),
            "lookup_var_pattern_invalid",
        ),
        (
            with("^[0-9]{1,12}$", "^[0-9]{1,12}"),
            "lookup_var_pattern_invalid",
        ),
        // sources
        (
            with(
                "{ source: path, segment: 4,",
                "{ source: header, name: Authorization,",
            ),
            "approval_header_forbidden",
        ),
        (
            with(
                "{ source: path, segment: 4,",
                "{ source: lookup, lookup: x, take: y,",
            ),
            "lookup_var_source",
        ),
        (with("segment: 4,", "segment: 0,"), "lookup_var_source"),
        // takes and fields
        (
            with("room: /room/full_name", "room: /room/*"),
            "lookup_take_invalid",
        ),
        (
            with("room: /room/full_name", "room: room"),
            "lookup_take_invalid",
        ),
        (with("take: room }", "take: nope }"), "lookup_take_unknown"),
        (
            with("lookup: booking, take: room", "lookup: other, take: room"),
            "lookup_unknown",
        ),
        (
            with(
                "          - { label: Starts, source: lookup, lookup: booking, take: start }\n",
                "",
            ),
            "lookup_take_unused",
        ),
        (
            with(
                "title: Cancel a booking",
                "title: Cancel a booking\n        summarize: hook",
            ),
            "lookup_with_hook",
        ),
    ];
    for (y, code) in table {
        let got = codes(&y);
        assert!(got.contains(code), "{code}: got {got:?}\n{y}");
    }
}

#[test]
fn too_many_lookups() {
    let one = LOOKUPS.trim_start_matches("        lookups:\n");
    let mut lookups = String::from("        lookups:\n");
    let mut fields = String::from("        fields:\n");
    for n in ["a", "b", "c"] {
        let body = one.replacen("booking:", &format!("{n}:"), 1);
        lookups.push_str(&body);
        lookups.push('\n');
        fields.push_str(&format!(
            "          - {{ label: R{n}, source: lookup, lookup: {n}, take: room }}\n          - {{ label: S{n}, source: lookup, lookup: {n}, take: start }}\n"
        ));
    }
    let got = codes(&manifest(&format!("{lookups}{fields}")));
    assert!(got.contains("lookup_too_many"), "{got:?}");
}

#[test]
fn a_card_with_lookups_keeps_room_for_its_warnings() {
    let mut fields = String::from("        fields:\n");
    fields.push_str("          - { label: Room, source: lookup, lookup: booking, take: room }\n");
    fields
        .push_str("          - { label: Starts, source: lookup, lookup: booking, take: start }\n");
    for n in 0..29 {
        fields.push_str(&format!(
            "          - {{ label: F{n}, source: path, segment: 4 }}\n"
        ));
    }
    // 31 fields: more than the card can hold beside three warning rows.
    let got = codes(&manifest(&format!("{LOOKUPS}\n{fields}")));
    assert!(got.contains("summary_too_many_fields"), "{got:?}");
}

/// (P6-CARD-3 review) A card may put five warning rows first (address, form, body, not
/// verified, quoted text not shown whole): 28 rows fit beside them, 29 do not.
#[test]
fn a_card_with_lookups_keeps_room_for_all_five_warnings() {
    let with = |n: usize| {
        let mut fields = String::from("        fields:\n");
        fields
            .push_str("          - { label: Room, source: lookup, lookup: booking, take: room }\n");
        fields.push_str(
            "          - { label: Starts, source: lookup, lookup: booking, take: start }\n",
        );
        for i in 0..n - 2 {
            fields.push_str(&format!(
                "          - {{ label: F{i}, source: path, segment: 4 }}\n"
            ));
        }
        codes(&manifest(&format!("{LOOKUPS}\n{fields}")))
    };
    assert!(
        !with(28).contains("summary_too_many_fields"),
        "{:?}",
        with(28)
    );
    assert!(
        with(29).contains("summary_too_many_fields"),
        "{:?}",
        with(29)
    );
}

#[test]
fn lookup_required_needs_a_lookup() {
    let y = manifest(
        "        fields:\n          - { label: Id, source: path, segment: 4 }\n        lookup_required: true",
    );
    assert!(codes(&y).contains("lookup_required_without_lookups"));
}

#[test]
fn a_package_without_lookups_is_unchanged() {
    let y = manifest("        fields:\n          - { label: Id, source: path, segment: 4 }");
    assert!(run(&y).is_empty());
    let m = Manifest::parse(&y, "0.1.0").unwrap();
    let json = serde_json::to_string(&m.apps[0].approvals).unwrap();
    assert!(!json.contains("lookup"), "{json}");
}

#[test]
fn an_older_reader_refuses_what_it_does_not_know() {
    // Stands for a gateway built before this key: `deny_unknown_fields` on the entry.
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Old {
        title: String,
        #[serde(default)]
        fields: Vec<serde_json::Value>,
    }
    let m = Manifest::parse(&good(), "0.1.0").unwrap();
    let v = serde_json::to_value(&m.apps[0].approvals["cancel_booking"]).unwrap();
    assert!(serde_json::from_value::<Old>(v).is_err());
}

#[test]
fn adding_or_changing_a_lookup_is_a_widening() {
    let none = Manifest::parse(
        &manifest("        fields:\n          - { label: Id, source: path, segment: 4 }"),
        "0.1.0",
    )
    .unwrap();
    let with_lookup = Manifest::parse(&good(), "0.1.0").unwrap();
    // The new card also no longer shows the plain `Id` row.
    let w = widens(&none, &with_lookup);
    assert!(
        matches!(&w[..], [Widening::Lookup { tool, lookup, get, take, .. }, Widening::CardRow { .. }]
            if tool == "cancel_booking" && lookup == "booking" && get == "/rooms/api/bookings/{id}"
                && take.iter().any(|p| p == "/room/full_name")),
        "{w:?}"
    );
    // Identical: nothing. Removed: no new read, but the card loses what the lookup showed.
    assert!(widens(&with_lookup, &with_lookup).is_empty());
    let removed = widens(&with_lookup, &none);
    assert!(
        !removed.is_empty()
            && removed
                .iter()
                .all(|w| matches!(w, Widening::CardRow { .. } | Widening::CardRequired { .. })),
        "{removed:?}"
    );
    // Another path, another pointer, another variable pattern: each counts.
    for (from, to) in [
        ("/rooms/api/bookings/{id}", "/rooms/api/bookings/{id}/x"),
        ("room: /room/full_name", "room: /room/name"),
        ("^[0-9]{1,12}$", "^[0-9]{1,13}$"),
    ] {
        let changed = Manifest::parse(&with(from, to), "0.1.0").unwrap();
        assert_eq!(widens(&with_lookup, &changed).len(), 1, "{from}");
    }
}
