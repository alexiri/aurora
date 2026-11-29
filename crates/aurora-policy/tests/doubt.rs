//! Doubt never gives a more permissive verdict than either reading, at request time and at
//! `CONNECT` time. An allow rule that asks for approval or carries a rate limit is still an
//! allow: where only doubt says it matches, it does not end evaluation by itself.
#![allow(clippy::unwrap_used)]

use aurora_policy::eval::{
    Decision, MemoryCounter, RateCounter, RuleResult, ScopePolicy, connect_allow_admits,
};
use aurora_policy::{BlockReason, RequestFacts, RequestIdentity, Verdict, evaluate};
use serde_json::{Value, json};
use uuid::Uuid;

const BLOCKED: Verdict = Verdict::Block {
    reason: BlockReason::Rule,
};
/// A body whose answer to `dry_run()` only doubt can give.
const DOUBTFUL: &str = r#"{"options":{"DRY_RUN":true,"dry_run":false}}"#;

fn dry_run() -> Value {
    json!([{"on": "body", "op": "contains", "value": "\"dry_run\":true", "json_pointer": "/options"}])
}

/// An allow rule; `extra` adds or replaces members.
fn rule(n: u128, name: &str, extra: Value) -> Value {
    let mut rule = json!({
        "logical_id": Uuid::from_u128(n), "name": name, "action": "allow",
        "targets": [{"type": "network", "host": "api.example.com"}],
    });
    for (k, v) in extra.as_object().unwrap() {
        rule[k] = v.clone();
    }
    rule
}

fn limited(n: u128, count: u32) -> Value {
    rule(
        n,
        "limited",
        json!({"rate_limit": {"count": count, "per": "hour"}, "conditions": dry_run()}),
    )
}

fn asks(n: u128) -> Value {
    rule(
        n,
        "asks",
        json!({"require_approval": true, "conditions": dry_run()}),
    )
}

fn block(n: u128) -> Value {
    rule(n, "block", json!({"action": "block"}))
}

fn scope(rules: Vec<Value>, extra: Value) -> ScopePolicy {
    let mut scope = json!({"ordered_rules": rules});
    for (k, v) in extra.as_object().unwrap() {
        scope[k] = v.clone();
    }
    serde_json::from_value(scope).unwrap()
}

fn facts(body: &str, extra: Value) -> RequestFacts {
    let mut facts = json!({
        "host": "api.example.com", "port": 443, "path": "/x", "method": "POST",
        "identity": serde_json::to_value(RequestIdentity::default()).unwrap(),
    });
    for (k, v) in extra.as_object().unwrap() {
        facts[k] = v.clone();
    }
    let mut facts: RequestFacts = serde_json::from_value(facts).unwrap();
    facts.body_prefix = body.as_bytes().to_vec();
    facts
}

fn tunnel() -> RequestFacts {
    facts(
        "",
        json!({"method": "CONNECT", "path": "/", "connect_time": true}),
    )
}

fn decide(ws: &ScopePolicy, f: &RequestFacts, counters: &MemoryCounter) -> Decision {
    evaluate(&ScopePolicy::default(), ws, f, counters)
}

fn once(rules: Vec<Value>, extra: Value, f: &RequestFacts) -> Decision {
    decide(&scope(rules, extra), f, &MemoryCounter::new())
}

fn matched(d: &Decision) -> Option<&str> {
    d.workspace_matched.as_ref().map(|m| m.name.as_str())
}

/// The names the trace calls matched: the one rule of the reading that decided.
fn traced(d: &Decision) -> Vec<&str> {
    d.trace
        .workspace
        .considered
        .iter()
        .filter(|c| c.result == RuleResult::Matched)
        .map(|c| c.name.as_str())
        .collect()
}

#[test]
fn a_rate_limited_allow_in_doubt_does_not_skip_a_later_block() {
    let d = once(
        vec![limited(1, 20), block(2)],
        json!({}),
        &facts(DOUBTFUL, json!({})),
    );
    assert_eq!(d.verdict, BLOCKED);
    assert_eq!(matched(&d), Some("block"));
    assert_eq!(traced(&d), ["block"]);
    assert!(d.rate_limit_hits().is_empty(), "its limit is not counted");
}

#[test]
fn an_approval_rule_in_doubt_does_not_hold_what_a_later_rule_blocks() {
    let d = once(
        vec![asks(1), block(2)],
        json!({}),
        &facts(DOUBTFUL, json!({})),
    );
    assert_eq!(d.verdict, BLOCKED);
    assert_eq!(traced(&d), ["block"]);
    // The Default Rule is a refusal too.
    let secret = json!({"type": "secret", "id": Uuid::from_u128(9), "kind": "generic", "scope": "workspace"});
    let d = once(
        vec![asks(1)],
        json!({"default_action": "block"}),
        &facts(DOUBTFUL, json!({"winning_credential": secret})),
    );
    assert_eq!(
        d.verdict,
        Verdict::Block {
            reason: BlockReason::DefaultDenied
        }
    );
    assert!(traced(&d).is_empty());
}

#[test]
fn an_approval_rule_in_doubt_still_holds_what_nothing_refuses() {
    let plain = rule(2, "plain", json!({}));
    for (rules, extra) in [
        (vec![asks(1)], json!({})),
        (vec![asks(1)], json!({"default_action": "allow"})),
        (vec![asks(1), plain], json!({})),
    ] {
        let d = once(rules, extra, &facts(DOUBTFUL, json!({})));
        assert_eq!(d.verdict, Verdict::NeedsApproval);
        assert_eq!(matched(&d), Some("asks"));
        assert_eq!(traced(&d), ["asks"]);
    }
}

/// A body padded past what was read is doubt like any other.
#[test]
fn a_padded_body_is_still_held() {
    let padded = format!(r#"{{"options":{{"pad":"{}"#, "x".repeat(4096));
    let f = facts(&padded, json!({"truncated": true}));
    for extra in [json!({}), json!({"default_action": "allow"})] {
        let d = once(vec![asks(1)], extra, &f);
        assert_eq!(d.verdict, Verdict::NeedsApproval);
    }
}

#[test]
fn a_rate_limited_allow_in_doubt_still_limits_what_nothing_refuses() {
    let ws = scope(vec![limited(1, 1)], json!({}));
    let counters = MemoryCounter::new();
    let f = facts(DOUBTFUL, json!({}));
    let d = decide(&ws, &f, &counters);
    assert_eq!(d.verdict, Verdict::Allow);
    assert_eq!(matched(&d), Some("limited"));
    assert_eq!(d.rate_limit_hits().len(), 1);
    for h in d.rate_limit_hits() {
        counters.record(h.rule_key, h.agent, &h.window);
    }
    let d = decide(&ws, &f, &counters);
    assert_eq!(d.verdict, Verdict::RateLimited);
    assert!(d.rate_limit_hits().is_empty());
}

#[test]
fn a_stricter_reading_leaves_the_doubtful_limit_uncounted() {
    let later = rule(2, "later", json!({"require_approval": true}));
    let d = once(
        vec![limited(1, 5), later],
        json!({}),
        &facts(DOUBTFUL, json!({})),
    );
    assert_eq!(d.verdict, Verdict::NeedsApproval);
    assert_eq!(matched(&d), Some("later"));
    assert!(d.rate_limit_hits().is_empty());
}

/// Two readings that end the same way both count: else a doubtful body would spend only the
/// looser of two limits.
#[test]
fn two_limits_that_both_allow_are_both_counted() {
    let tight = rule(
        2,
        "tight",
        json!({"rate_limit": {"count": 1, "per": "hour"}}),
    );
    let ws = scope(vec![limited(1, 1000), tight], json!({}));
    let counters = MemoryCounter::new();
    let f = facts(DOUBTFUL, json!({}));
    let d = decide(&ws, &f, &counters);
    assert_eq!(d.verdict, Verdict::Allow);
    assert_eq!(d.rate_limit_hits().len(), 2);
    for h in d.rate_limit_hits() {
        counters.record(h.rule_key, h.agent, &h.window);
    }
    assert_eq!(decide(&ws, &f, &counters).verdict, Verdict::RateLimited);
}

#[test]
fn two_readings_that_both_hold_take_the_shorter_deadline() {
    let mut first = asks(1);
    first["approval_timeout_secs"] = json!(600);
    let later = rule(
        2,
        "later",
        json!({"require_approval": true, "approval_timeout_secs": 60}),
    );
    let d = once(vec![first, later], json!({}), &facts(DOUBTFUL, json!({})));
    assert_eq!(d.verdict, Verdict::NeedsApproval);
    assert_eq!(d.approval_timeout_secs, Some(60));
    assert_eq!(traced(&d), ["asks"]);
}

#[test]
fn a_plain_allow_in_doubt_stays_not_matched() {
    let plain = rule(1, "plain", json!({"conditions": dry_run()}));
    let f = facts(DOUBTFUL, json!({}));
    let d = once(vec![plain.clone(), block(2)], json!({}), &f);
    assert_eq!(d.verdict, BLOCKED);
    let d = once(vec![plain], json!({}), &f);
    assert_eq!((d.verdict, matched(&d)), (Verdict::Allow, None));
}

#[test]
fn the_strictest_of_several_doubts_decides() {
    let f = facts(DOUBTFUL, json!({}));
    let d = once(
        vec![limited(1, 5), asks(2)],
        json!({"default_action": "allow"}),
        &f,
    );
    assert_eq!(d.verdict, Verdict::NeedsApproval);
    assert_eq!(matched(&d), Some("asks"));
    assert_eq!(traced(&d), ["asks"]);
    assert!(d.rate_limit_hits().is_empty());
    // A spent limit (none left at all) says more than the approval before it.
    let d = once(vec![asks(1), limited(2, 0)], json!({}), &f);
    assert_eq!(d.verdict, Verdict::RateLimited);
    assert_eq!(matched(&d), Some("limited"));
    assert!(d.rate_limit_hits().is_empty());
}

#[test]
fn a_doubt_in_one_scope_does_not_soften_a_block_in_the_other() {
    let org = scope(vec![limited(1, 5)], json!({}));
    let ws = scope(vec![block(2)], json!({}));
    let d = evaluate(
        &org,
        &ws,
        &facts(DOUBTFUL, json!({})),
        &MemoryCounter::new(),
    );
    assert_eq!(d.verdict, BLOCKED);
    assert_eq!(matched(&d), Some("block"));
    assert!(d.rate_limit_hits().is_empty());
}

#[test]
fn a_spent_limit_in_doubt_beats_a_rest_that_allows() {
    let f = facts(DOUBTFUL, json!({}));
    for (rules, extra) in [
        (vec![limited(1, 0), rule(2, "plain", json!({}))], json!({})),
        (vec![limited(1, 0)], json!({"default_action": "allow"})),
    ] {
        let d = once(rules, extra, &f);
        assert_eq!(d.verdict, Verdict::RateLimited);
        assert!(d.rate_limit_hits().is_empty());
    }
}

/// A rule that matches for certain ends evaluation as ever.
#[test]
fn a_certain_match_is_final() {
    let body = r#"{"options":{"dry_run":true}}"#;
    for first in [limited(1, 5), asks(1)] {
        let d = once(vec![first, block(2)], json!({}), &facts(body, json!({})));
        assert_ne!(d.verdict, BLOCKED);
    }
}

/// An app that asks before an action is satisfied only by an allow that names it for certain.
#[test]
fn a_match_in_doubt_is_not_the_explicit_allow_of_an_asking_tool() {
    let targets = json!([{"type": "app", "app_id": "forge", "tools": ["delete"]}]);
    let mut named = limited(1, 5);
    named["targets"] = targets.clone();
    let f = facts(
        DOUBTFUL,
        json!({"app_id": "forge", "tool_id": "delete", "tool_tags": {"ask_default": true}}),
    );
    let d = once(vec![named.clone()], json!({}), &f);
    assert_eq!(d.verdict, Verdict::NeedsApproval);
    assert!(d.package_ask);
    // The same when a later rule names it too: the doubtful reading is the one reported.
    let later = rule(2, "later", json!({"targets": targets}));
    let d = once(vec![named, later], json!({}), &f);
    assert_eq!(d.verdict, Verdict::NeedsApproval);
}

#[test]
fn a_rate_limited_allow_on_a_path_opens_no_tunnel_the_rest_would_refuse() {
    let mut on_path = rule(
        1,
        "safe",
        json!({"rate_limit": {"count": 5, "per": "hour"}}),
    );
    on_path["targets"] =
        json!([{"type": "network", "host": "api.example.com", "path": "/safe/**"}]);
    let d = once(vec![on_path.clone(), block(2)], json!({}), &tunnel());
    assert_eq!(d.verdict, BLOCKED);
    assert!(d.rate_limit_hits().is_empty());
    let d = once(
        vec![on_path.clone()],
        json!({"uncredentialed_default": "block"}),
        &tunnel(),
    );
    assert_eq!(
        d.verdict,
        Verdict::Block {
            reason: BlockReason::EgressDenied
        }
    );
    // Where the rest allows, the tunnel still counts against the limit: ignoring the rule
    // there would leave the host unlimited.
    let d = once(vec![on_path.clone()], json!({}), &tunnel());
    assert_eq!(d.verdict, Verdict::Allow);
    assert_eq!(d.rate_limit_hits().len(), 1);
    assert!(!connect_allow_admits(
        &scope(vec![on_path], json!({})),
        &tunnel()
    ));
    // A limit the tunnel matches in full is a certain match, and admits it.
    let whole = rule(
        1,
        "whole",
        json!({"rate_limit": {"count": 5, "per": "hour"}}),
    );
    let d = once(vec![whole, block(2)], json!({}), &tunnel());
    assert_eq!(d.verdict, Verdict::Allow);
}

#[test]
fn an_approval_rule_on_a_path_still_refuses_the_tunnel() {
    let mut on_path = rule(1, "pay", json!({"require_approval": true}));
    on_path["targets"] = json!([{"type": "network", "host": "api.example.com", "path": "/pay/**"}]);
    let d = once(vec![on_path.clone()], json!({}), &tunnel());
    assert_eq!(d.verdict, Verdict::NeedsApproval);
    // But a block says more than an approval would.
    let d = once(vec![on_path, block(2)], json!({}), &tunnel());
    assert_eq!(d.verdict, BLOCKED);
}
