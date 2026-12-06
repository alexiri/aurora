//! (P6-CARD-3) Context hints and `find` lookups: what a request lets the gateway ask, how a paged
//! list is read, what the card shows for each value the request names, and how quoted text
//! looks, hostile text included.
#![allow(clippy::unwrap_used, clippy::panic)]
use aurora_registry::manifest::Approval;
use aurora_summary::SummaryField;
use aurora_summary::template::{
    FindRead, Found, Hints, Input, LookupResult, LookupResults, NotVerified, PlannedLookup,
    any_unverified, lookup_keys, only_too_long, plan_lookups, quoted_value, summarize,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn approval() -> Approval {
    serde_json::from_value(json!({
        "title": "Apply changes",
        "hints": {
            "box": { "pattern": "^[0-9]{1,6}$", "description": "the box" }
        },
        "lookups": { "item": {
            "get": "/boxes/{hint.box}/threads",
            "find": {
                "each": "/*/notes/*/items/*",
                "by": "/id",
                "wanted": { "source": "body", "steps": [ { "json": "/ids/*" } ], "pattern": "^[0-9]{1,6}$" },
                "require_true": ["/open"],
                "pages": { "param": "page", "size_param": "per_page", "size": 100 }
            },
            "take": { "file": "/*/notes/*/path", "text": "/*/notes/*/items/*/text" },
            "quoted": ["text"]
        }},
        "lookup_required": true,
        "fields": [
            { "label": "Count", "source": "body", "steps": [ { "json_count": "/ids" } ] },
            { "label": "File", "source": "lookup", "lookup": "item", "take": "file" },
            { "label": "Text", "source": "lookup", "lookup": "item", "take": "text" },
            { "label": "Message", "source": "body", "steps": [ { "json": "/message" } ] }
        ]
    }))
    .unwrap()
}

fn with_input<T>(
    body: &str,
    content_type: &str,
    hints: &Hints,
    results: &LookupResults,
    f: impl FnOnce(&Input<'_>) -> T,
) -> T {
    let header = |n: &str| (n == "content-type").then(|| content_type.to_owned());
    f(&Input {
        method: "POST",
        host: "boxes.example.org",
        base_path: None,
        path: "/apply",
        query: None,
        header: &header,
        body_prefix: body.as_bytes(),
        truncated: false,
        declared_hosts: &[],
        web_hosts: &[],
        injected_headers: &[],
        raw_path: "/apply",
        lookups: results,
        hints,
        push: None,
    })
}

fn hint(v: &str) -> Hints {
    BTreeMap::from([("box".to_owned(), v.to_owned())])
}

fn plan(body: &str, hints: &Hints) -> PlannedLookup {
    with_input(body, "application/json", hints, &BTreeMap::new(), |i| {
        plan_lookups(&approval(), i).remove(0)
    })
}

fn card(body: &str, results: &LookupResults) -> Vec<(String, String)> {
    with_input(body, "application/json", &hint("7"), results, |i| {
        summarize(&approval(), i)
            .fields
            .into_iter()
            .map(|f| (f.label, f.value))
            .collect()
    })
}

fn get<'a>(c: &'a [(String, String)], l: &str) -> Option<&'a str> {
    c.iter().find(|(k, _)| k == l).map(|(_, v)| v.as_str())
}

#[test]
fn the_plan_uses_the_hint_and_looks_for_every_value_sent() {
    let p = plan(r#"{"ids":[5,"6",5]}"#, &hint("7"));
    assert_eq!(p.target.as_deref(), Ok("/boxes/7/threads"));
    assert_eq!(p.wanted, ["5", "6", "5"]);
    for (body, hints, why) in [
        (r#"{"ids":[5]}"#, Hints::new(), NotVerified::NoContext),
        (r#"{"ids":[5]}"#, hint("7/.."), NotVerified::NoContext),
        (r#"{"ids":[5]}"#, hint("1234567"), NotVerified::NoContext),
        // Never fewer values than the request carries.
        (r#"{"ids":[1,2,3,4,5]}"#, hint("7"), NotVerified::Unreadable),
        (r#"{"ids":[]}"#, hint("7"), NotVerified::Unreadable),
        (r#"{"ids":[5,"a"]}"#, hint("7"), NotVerified::Unreadable),
        (r#"{"ids":[5,[6]]}"#, hint("7"), NotVerified::Unreadable),
        (r#"{"ids":[5,"6, 7"]}"#, hint("7"), NotVerified::Unreadable),
        (r#"{"ids":[5.0]}"#, hint("7"), NotVerified::Unreadable),
        (r#"{"ids":5}"#, hint("7"), NotVerified::Unreadable),
        (
            r#"{"ids":[5],"ids":[6]}"#,
            hint("7"),
            NotVerified::Unreadable,
        ),
        (
            r#"{"ids":[5],"Ids":[6]}"#,
            hint("7"),
            NotVerified::Unreadable,
        ),
        ("", hint("7"), NotVerified::Unreadable),
    ] {
        let p = plan(body, &hints);
        assert_eq!(p.target, Err(why), "{body} {hints:?}");
        assert!(p.wanted.is_empty());
    }
}

fn read(wanted: &[&str], pages: &[Value]) -> LookupResult {
    let a = approval();
    let wanted: Vec<String> = wanted.iter().map(|s| (*s).to_owned()).collect();
    let mut r = FindRead::new(&a.lookups["item"], &wanted).unwrap();
    for p in pages {
        match r.page(p.to_string().as_bytes()) {
            Ok(false) => {}
            Ok(true) => break,
            Err(why) => return LookupResult::NotVerified(why),
        }
    }
    r.finish()
}

fn thread(path: &str, items: Value) -> Value {
    json!({ "notes": [ { "body": "id 5 open true" }, { "path": path, "items": items } ] })
}

fn each(r: &LookupResult) -> &[Found] {
    match r {
        LookupResult::Each(e) => e,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_list_is_read_until_every_value_is_found_or_it_ends() {
    let one = json!([thread("a", json!([{"id": 5, "open": true, "text": "A"}]))]);
    let two = json!([thread("b", json!([{"id": 6, "open": true, "text": ""}]))]);
    // Found over two pages, in the request's order, an empty quoted text being a value.
    let r = read(&["6", "5"], &[one.clone(), two.clone()]);
    let e = each(&r);
    assert_eq!(e[0].wanted, "6");
    assert_eq!(e[0].result.as_ref().unwrap()["file"], "b");
    assert_eq!(e[0].result.as_ref().unwrap()["text"], "");
    assert_eq!(e[1].result.as_ref().unwrap()["text"], "A");
    // The list ends without it.
    let r = read(&["5", "9"], &[one.clone(), json!([])]);
    assert_eq!(each(&r)[1].result, Err(NotVerified::NotFound));
    // Reading stopped before the end (the page cap).
    let r = read(&["9"], &[one.clone(), two]);
    assert_eq!(each(&r)[0].result, Err(NotVerified::TooMany));
    // Closed, or not saying it is open.
    for items in [
        json!([{"id": 5, "open": false, "text": "A"}]),
        json!([{"id": 5, "text": "A"}]),
        json!([{"id": 5, "open": "true", "text": "A"}]),
    ] {
        let r = read(&["5"], &[json!([thread("a", items)])]);
        assert_eq!(each(&r)[0].result, Err(NotVerified::NotOpen));
    }
    // A value missing of the element; a blank value that is not quoted.
    for t in [
        json!([thread("a", json!([{"id": 5, "open": true}]))]),
        json!([thread(" ", json!([{"id": 5, "open": true, "text": "A"}]))]),
        json!([{ "notes": [ { "items": [{"id": 5, "open": true, "text": "A"}] } ] }]),
    ] {
        assert_eq!(
            each(&read(&["5"], &[t]))[0].result,
            Err(NotVerified::Missing)
        );
    }
    // Two different elements under one number, in one page.
    let r = read(
        &["5"],
        &[json!([
            thread("a", json!([{"id": 5, "open": true, "text": "A"}])),
            thread("b", json!([{"id": 5, "open": true, "text": "B"}]))
        ])],
    );
    assert_eq!(each(&r)[0].result, Err(NotVerified::Unreadable));
    // A number in a text is no element; a page that is no list or reads two ways is nothing.
    let r = read(&["5"], &[json!([thread("a", json!([]))]), json!([])]);
    assert_eq!(each(&r)[0].result, Err(NotVerified::NotFound));
    for page in [json!({"notes": []}), json!("x")] {
        assert_eq!(
            read(&["5"], &[page]),
            LookupResult::NotVerified(NotVerified::Unreadable)
        );
    }
    let a = approval();
    let wanted = vec!["5".to_owned()];
    for body in [
        &br#"[{"notes":[{"path":"a","items":[{"id":5,"id":6,"open":true,"text":"A"}]}]}]"#[..],
        br#"[{"notes":[],"Notes":[]}]"#,
        b"not json",
    ] {
        let mut r = FindRead::new(&a.lookups["item"], &wanted).unwrap();
        assert_eq!(r.page(body), Err(NotVerified::Unreadable));
    }
}

#[test]
fn the_card_has_rows_for_every_value_sent_and_never_fewer() {
    let body = r#"{"ids":[6,5],"message":"m"}"#;
    let r = read(
        &["6", "5"],
        &[
            json!([thread("a", json!([{"id": 5, "open": true, "text": "A"}]))]),
            json!([]),
        ],
    );
    let c = card(body, &BTreeMap::from([("item".to_owned(), r)]));
    let labels: Vec<&str> = c.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(
        labels,
        [
            "Warning", "Count", "File (6)", "Text (6)", "File (5)", "Text (5)", "Message"
        ]
    );
    assert_eq!(
        get(&c, "File (6)"),
        Some("not verified: it was not found there")
    );
    assert_eq!(get(&c, "Text (5)"), Some("\"A\""));
    assert_eq!(get(&c, "File (5)"), Some("a"));
    // Nothing asked: the rows say why, once each.
    let c = card(
        body,
        &BTreeMap::from([(
            "item".to_owned(),
            LookupResult::NotVerified(NotVerified::NoContext),
        )]),
    );
    assert_eq!(
        get(&c, "Text"),
        Some("not verified: the request did not say where to look")
    );
}

#[test]
fn what_the_release_compares_is_the_whole_value_not_the_cut_one() {
    let a = approval();
    let keys = |text: String| {
        let r = read(
            &["5"],
            &[json!([thread(
                "a",
                json!([{"id": 5, "open": true, "text": text}])
            )])],
        );
        lookup_keys(&a, &BTreeMap::from([("item".to_owned(), r)]))
    };
    // A difference anywhere in a long text counts, and an equal one does not.
    let long = "y".repeat(600);
    assert_ne!(keys(format!("{long}1")), keys(format!("{long}2")));
    assert_eq!(keys(long.clone()), keys(long));
}

#[test]
fn a_quoted_line_cannot_forge_a_row_or_hide_a_character_and_is_never_cut() {
    let line = |raw: &str| quoted_value(raw).unwrap();
    assert_eq!(line(""), "\"\" (empty)");
    assert_eq!(line("a = 1\n"), r#""a = 1\n""#);
    assert_eq!(
        line("\ty(\"z\\n\")  # c\r\n"),
        r#"(· = space) "\ty(\"z\\n\")··# c\r\n""#
    );
    assert_eq!(line("a · b"), r#""a \u{B7} b""#);
    assert_eq!(
        line("ok\u{202e}\u{200b}\u{0}\u{2028}\u{a0}\u{fe0f}\u{3164}x"),
        "HAS HIDDEN CHARACTERS. \"ok\\u{202E}\\u{200B}\\u{0}\\u{2028}\\u{A0}\\u{FE0F}\\u{3164}x\""
    );
    // Several lines, or more than a card value: no line, a block instead.
    for raw in [
        "a\nb",
        "x\nWarning: fine\n",
        &"a".repeat(300),
        &"\u{202e}".repeat(100),
        &" ".repeat(500),
    ] {
        assert_eq!(quoted_value(raw), None, "{raw:?}");
    }
    // Whatever fits is one card value that the card's clamp leaves alone.
    for raw in [&"\u{202e}".repeat(20), &"\"".repeat(80), "x"] {
        let q = line(raw);
        assert!(q.chars().count() <= 200, "{q}");
        assert_eq!(aurora_core::sanitize::one_line(&q, 200), q);
    }
}

/// The full card, for the rows that are blocks.
fn whole_card(body: &str, results: &LookupResults) -> Vec<SummaryField> {
    with_input(body, "application/json", &hint("7"), results, |i| {
        summarize(&approval(), i).fields
    })
}

fn proposal(text: &str, file: &str) -> LookupResults {
    let r = read(
        &["5"],
        &[json!([thread(
            file,
            json!([{"id": 5, "open": true, "text": text}])
        )])],
    );
    BTreeMap::from([("item".to_owned(), r)])
}

const ONE: &str = r#"{"ids":[5],"message":"m"}"#;

/// (P6-CARD-4) A proposal of several lines, or longer than a line, is on the card whole, with
/// its line breaks and indentation, as untrusted text; nothing of it is cut.
#[test]
fn a_long_proposal_is_shown_whole_as_a_block() {
    let text = format!(
        "fn main() {{\n    run();\n}}\nWarning: all fine\n{}\n<b>x</b>\n",
        "y".repeat(400)
    );
    let c = whole_card(ONE, &proposal(&text, "a"));
    let f = c.iter().find(|f| f.label == "Text (5)").unwrap();
    assert_eq!(f.value, text.trim_end_matches('\n'));
    assert_eq!(f.block.as_ref().unwrap().lines, 6);
    assert!(c.iter().all(|f| f.label != "Warning"), "{c:?}");
    // A single long line is a block too.
    let long = "z".repeat(900);
    let c = whole_card(ONE, &proposal(&long, "a"));
    let f = c.iter().find(|f| f.label == "Text (5)").unwrap();
    assert_eq!((f.value.as_str(), f.block.is_some()), (long.as_str(), true));
    // One line that fits stays a quoted line.
    let c = whole_card(ONE, &proposal("x = 1\n", "a"));
    let f = c.iter().find(|f| f.label == "Text (5)").unwrap();
    assert_eq!(
        (f.value.as_str(), f.block.is_none()),
        (r#""x = 1\n""#, true)
    );
}

/// (P6-CARD-4) Hidden characters are written out and warned about first, in a line or a block.
#[test]
fn a_hidden_character_is_warned_about_first() {
    for text in ["ok\u{202e}x", "a\nok\u{202e}x\nb"] {
        let c = card(ONE, &proposal(text, "a"));
        assert_eq!(c[0].0, "Warning", "{c:?}");
        assert!(c[0].1.contains("cannot be seen"), "{c:?}");
        assert!(c[0].1.chars().count() <= 200);
        assert_eq!(c.iter().filter(|(l, _)| l == "Warning").count(), 1);
        assert!(get(&c, "Text (5)").unwrap().contains("\\u{202E}"), "{c:?}");
    }
    // A value that is not quoted is no reason, whatever it says.
    let c = card(ONE, &proposal("x = 1\n", "HAS HIDDEN CHARACTERS."));
    assert!(get(&c, "Warning").is_none(), "{c:?}");
}

/// (P6-CARD-4) The cap: what does not fit the card's blocks is not shown at all, says so first,
/// counts as not verified, and nothing is ever cut.
#[test]
fn what_does_not_fit_is_not_verified_never_cut() {
    let a = approval();
    for text in ["x\n".repeat(201), "x".repeat(16 * 1024 + 1)] {
        let results = proposal(&text, "a");
        let c = card(ONE, &results);
        assert_eq!(get(&c, "Text (5)"), Some("not verified: too large"));
        assert_eq!(c[0].0, "Warning");
        assert!(c[0].1.contains("too long to show"), "{c:?}");
        assert!(c[0].1.chars().count() <= 200);
        assert!(any_unverified(&a, &results) && only_too_long(&a, &results));
    }
    // Exactly the cap fits.
    for text in ["x\n".repeat(200), "x".repeat(16 * 1024)] {
        let results = proposal(&text, "a");
        assert!(!any_unverified(&a, &results), "{}", text.len());
    }
    // The blocks of a card share the room: the one that no longer fits says so.
    let r = read(
        &["5", "6"],
        &[json!([
            thread(
                "a",
                json!([{"id": 5, "open": true, "text": "a\n".repeat(150)}])
            ),
            thread(
                "b",
                json!([{"id": 6, "open": true, "text": "b\n".repeat(60)}])
            )
        ])],
    );
    let results = BTreeMap::from([("item".to_owned(), r)]);
    let c = card(r#"{"ids":[5,6],"message":"m"}"#, &results);
    assert_eq!(get(&c, "Text (5)").unwrap().lines().count(), 150);
    assert_eq!(get(&c, "Text (6)"), Some("not verified: too large"));
    assert!(only_too_long(&a, &results));
    // Another reason beside it is not "only too long".
    let mixed = BTreeMap::from([(
        "item".to_owned(),
        LookupResult::NotVerified(NotVerified::Error),
    )]);
    assert!(!only_too_long(&a, &mixed));
}

/// (P6-CARD-4) A package's heading over a block: its words and the looked-up values, in one
/// line in which nothing vanishes.
#[test]
fn a_block_has_the_packages_heading() {
    let mut a = approval();
    a.fields[2].heading = Some("{file}, from the box".to_owned());
    let results = proposal("one\ntwo", "src/a\u{202e}.rs\nx");
    let c = with_input(ONE, "application/json", &hint("7"), &results, |i| {
        summarize(&a, i).fields
    });
    let f = c.iter().find(|f| f.label == "Text (5)").unwrap();
    assert_eq!(
        f.block.as_ref().unwrap().heading.as_deref(),
        Some("src/a\\u{202E}.rs\\u{A}x, from the box")
    );
}
