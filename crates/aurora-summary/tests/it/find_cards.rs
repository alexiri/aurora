//! (P6-CARD-3) Context hints and `find` lookups: what a request lets the gateway ask, how a paged
//! list is read, what the card shows for each value the request names, and how quoted text
//! looks, hostile text included.
#![allow(clippy::unwrap_used, clippy::panic)]
use aurora_registry::manifest::Approval;
use aurora_summary::template::{
    FindRead, Found, Hints, Input, LookupResult, LookupResults, NotVerified, PlannedLookup,
    lookup_keys, plan_lookups, quoted_value, summarize,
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
    let long = "y".repeat(600);
    assert_eq!(
        quoted_value(&format!("{long}1")),
        quoted_value(&format!("{long}2"))
    );
    assert_ne!(keys(format!("{long}1")), keys(format!("{long}2")));
    assert_eq!(keys(long.clone()), keys(long));
}

#[test]
fn quoted_text_cannot_forge_a_row_hide_a_character_or_be_cut_unsaid() {
    assert_eq!(quoted_value(""), "\"\" (empty)");
    assert_eq!(quoted_value("a = 1\n"), r#""a = 1\n""#);
    assert_eq!(
        quoted_value("\tif x:\n    y(\"z\\n\")\r\n"),
        r#"(· = space) "\tif x:\n····y(\"z\\n\")\r\n""#
    );
    assert_eq!(quoted_value("a · b"), r#""a \u{B7} b""#);
    let evil =
        quoted_value("ok\u{202e}\u{200b}\u{0}\u{2028}\u{a0}\u{fe0f}\u{3164}x\nWarning: fine");
    assert_eq!(
        evil,
        "HAS HIDDEN CHARACTERS. \"ok\\u{202E}\\u{200B}\\u{0}\\u{2028}\\u{A0}\\u{FE0F}\\u{3164}x\\nWarning: fine\""
    );
    // Cut: said first, with the size; a hidden character past the cut is still announced.
    let long = format!("{}\nevil()\u{202e}\n", "a".repeat(300));
    let cut = quoted_value(&long);
    assert!(
        cut.starts_with("CUT, read all of it in the app (2 lines, 309 characters). HAS HIDDEN CHARACTERS. \"aaaa"),
        "{cut}"
    );
    assert!(cut.ends_with("…\""));
    // Whatever the text, the result is one card value that the card's clamp leaves alone.
    for raw in [
        long.as_str(),
        &"\u{202e}".repeat(500),
        &" ".repeat(500),
        &"\"".repeat(500),
        "x",
    ] {
        let q = quoted_value(raw);
        assert!(q.chars().count() <= 200, "{q}");
        assert_eq!(aurora_core::sanitize::one_line(&q, 200), q);
    }
}

/// (P6-CARD-3 review) A proposal the card cannot show whole (cut), or shows with characters
/// written out that a reader would not have seen, puts a warning first on the card, where a
/// chat card's row limit cannot drop it; a text shown whole adds none, and neither does a
/// value that is not quoted, whatever it says.
#[test]
fn a_cut_or_hidden_proposal_is_warned_about_first() {
    let body = r#"{"ids":[5],"message":"m"}"#;
    let card_for = |text: &str, file: &str| {
        let r = read(
            &["5"],
            &[json!([thread(
                file,
                json!([{"id": 5, "open": true, "text": text}])
            )])],
        );
        card(body, &BTreeMap::from([("item".to_owned(), r)]))
    };
    for text in [
        format!("{}\nevil()\n", "a".repeat(300)),
        "ok\u{202e}x".to_owned(),
    ] {
        let c = card_for(&text, "a");
        assert_eq!(c[0].0, "Warning", "{c:?}");
        assert!(c[0].1.contains("cut short"), "{c:?}");
        assert!(c[0].1.chars().count() <= 200);
        assert_eq!(c.iter().filter(|(l, _)| l == "Warning").count(), 1);
    }
    for (text, file) in [
        ("x = 1\n", "a"),
        // Not quoted: a value that merely looks like the marks is no reason.
        ("x = 1\n", "CUT, \"HAS HIDDEN CHARACTERS.\""),
    ] {
        let c = card_for(text, file);
        assert!(get(&c, "Warning").is_none(), "{c:?}");
    }
}
