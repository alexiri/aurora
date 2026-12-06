#![allow(clippy::unwrap_used)]
//! (P6-GL2-2, SEC-202, SEC-201, SEC-198) A `default: off` tool is allowed only by a rule that
//! names it, in either scope; an `approval: always` tool is held even under a rule that names
//! it; a refused path is blocked before any rule.
use aurora_policy::eval::{BlockReason, Via};
use aurora_policy::facts::ToolTags;
use aurora_policy::{MemoryCounter, RequestFacts, RequestIdentity, ScopePolicy, Verdict, evaluate};
use serde_json::json;

const CONN: &str = "00000000-0000-0000-0000-0000000000c1";

fn facts(tags: ToolTags, connect_time: bool) -> RequestFacts {
    let mut f: RequestFacts = serde_json::from_value(json!({
        "host": "store.example.org", "port": 443, "path": "/api/v4/users", "method": "GET",
        "identity": serde_json::to_value(RequestIdentity::default()).unwrap(),
    }))
    .unwrap();
    f.app_id = Some("store".into());
    f.tool_id = Some("other_reads".into());
    f.tool_tags = tags;
    f.connect_time = connect_time;
    f.winning_credential = Some(
        serde_json::from_value(json!({
            "type": "connection", "id": CONN, "app_id": "store", "scope": "workspace"
        }))
        .unwrap(),
    );
    f
}

fn policy(rules: serde_json::Value, default_allow: bool) -> ScopePolicy {
    serde_json::from_value(json!({
        "ordered_rules": rules,
        "default_action": if default_allow { "allow" } else { "none" },
    }))
    .unwrap()
}

fn allow(name: &str, targets: serde_json::Value) -> serde_json::Value {
    json!({
        "logical_id": uuid::Uuid::now_v7(), "name": name, "action": "allow", "targets": targets,
    })
}

fn block_all() -> serde_json::Value {
    json!({
        "logical_id": uuid::Uuid::now_v7(), "name": "no", "action": "block",
        "targets": [{ "type": "app", "app_id": "store" }],
    })
}

const FULL: fn() -> serde_json::Value =
    || json!([{ "type": "app_connections", "app_id": "store", "scope": "any" }]);

fn run(org: &ScopePolicy, ws: &ScopePolicy, f: &RequestFacts) -> aurora_policy::Decision {
    evaluate(org, ws, f, &MemoryCounter::new())
}

fn off() -> ToolTags {
    ToolTags {
        default_off: true,
        ..ToolTags::default()
    }
}

#[test]
fn a_default_off_tool_is_not_allowed_by_any_broad_allow() {
    let f = facts(off(), false);
    let none = policy(json!([]), false);
    for (label, broad) in [
        ("full grant", allow("full", FULL())),
        ("target-less", allow("all", json!([]))),
        (
            "network",
            allow(
                "net",
                json!([{ "type": "network", "host": "store.example.org" }]),
            ),
        ),
        (
            "app",
            allow("app", json!([{ "type": "app", "app_id": "store" }])),
        ),
        (
            "connection",
            allow("conn", json!([{ "type": "connection", "id": CONN }])),
        ),
    ] {
        let d = run(&none, &policy(json!([broad]), false), &f);
        assert_eq!(
            d.verdict,
            Verdict::Block {
                reason: BlockReason::ToolDefaultOff
            },
            "{label}"
        );
        assert_eq!(d.trace.workspace.via, Via::DefaultOffBlocked, "{label}");
    }
    // The Default Rule's allow does not cover it either, nor does an empty policy.
    let d = run(&none, &policy(json!([]), true), &f);
    assert_eq!(
        d.verdict,
        Verdict::Block {
            reason: BlockReason::ToolDefaultOff
        }
    );
    // The same broad allows in the organization scope.
    let d = run(&policy(json!([allow("full", FULL())]), true), &none, &f);
    assert_eq!(
        d.verdict,
        Verdict::Block {
            reason: BlockReason::ToolDefaultOff
        }
    );
}

#[test]
fn only_a_rule_that_names_the_default_off_tool_allows_it_and_a_block_still_blocks() {
    let f = facts(off(), false);
    let none = policy(json!([]), false);
    let named = allow(
        "named",
        json!([{ "type": "app", "app_id": "store", "tools": ["other_reads"] }]),
    );
    let d = run(&none, &policy(json!([named.clone()]), false), &f);
    assert_eq!(d.verdict, Verdict::Allow);
    // A rule naming another tool does not.
    let other = allow(
        "other",
        json!([{ "type": "app", "app_id": "store", "tools": ["x"] }]),
    );
    let d = run(&none, &policy(json!([other]), false), &f);
    assert_eq!(
        d.verdict,
        Verdict::Block {
            reason: BlockReason::ToolDefaultOff
        }
    );
    // A block rule of the organization still blocks.
    let block = block_all();
    let d = run(
        &policy(json!([block]), false),
        &policy(json!([named]), false),
        &f,
    );
    assert_eq!(
        d.verdict,
        Verdict::Block {
            reason: BlockReason::Rule
        }
    );
}

#[test]
fn default_off_does_not_apply_at_connect_time() {
    let f = facts(off(), true);
    let none = policy(json!([]), true);
    let d = run(&none, &none, &f);
    assert_eq!(d.verdict, Verdict::Allow);
}

#[test]
fn an_always_tool_is_held_even_under_a_rule_that_names_it() {
    let tags = ToolTags {
        write: true,
        ask_always: true,
        ..ToolTags::default()
    };
    let f = facts(tags, false);
    let none = policy(json!([]), false);
    let named = allow(
        "named",
        json!([{ "type": "app", "app_id": "store", "tools": ["other_reads"] }]),
    );
    for ws in [
        policy(json!([named]), false),
        policy(json!([allow("full", FULL())]), false),
    ] {
        let d = run(&none, &ws, &f);
        assert_eq!(d.verdict, Verdict::NeedsApproval);
        assert!(d.always_ask && d.package_ask);
    }
    // A block still blocks and nothing at CONNECT time is held.
    let block = block_all();
    let d = run(&none, &policy(json!([block]), false), &f);
    assert_eq!(
        d.verdict,
        Verdict::Block {
            reason: BlockReason::Rule
        }
    );
    let c = facts(tags, true);
    let d = run(&none, &policy(json!([allow("full", FULL())]), false), &c);
    assert_eq!(d.verdict, Verdict::Allow);
}

#[test]
fn a_refused_path_is_blocked_before_any_rule() {
    let tags = ToolTags {
        path_refused: true,
        ..ToolTags::default()
    };
    let f = facts(tags, false);
    let d = run(
        &policy(json!([]), true),
        &policy(json!([allow("full", FULL())]), true),
        &f,
    );
    assert_eq!(
        d.verdict,
        Verdict::Block {
            reason: BlockReason::AppPathRefused
        }
    );
    assert_eq!(d.trace.workspace.via, Via::AppPathRefused);
}
