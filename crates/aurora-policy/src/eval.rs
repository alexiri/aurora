//! Evaluator (07 §Evaluation).
use crate::facts::RequestFacts;
use crate::host::HostPattern;
use crate::path::PathPattern;
use crate::rule::{Action, Match, RateLimit, Rule};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DefaultAction {
    #[default]
    None,
    Allow,
    Block,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UncredentialedDefault {
    #[default]
    None,
    Block,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AllowEntry {
    pub host: HostPattern,
    #[serde(default)]
    pub path: Option<PathPattern>,
}

/// One scope's ordered rules and defaults.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScopePolicy {
    /// Hand rules by ascending priority, then derived rules in their order.
    #[serde(default)]
    pub ordered_rules: Vec<Rule>,
    #[serde(default)]
    pub default_action: DefaultAction,
    #[serde(default)]
    pub uncredentialed_default: UncredentialedDefault,
    #[serde(default)]
    pub uncredentialed_allowlist: Vec<AllowEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockReason {
    Rule,
    DefaultDenied,
    EgressDenied,
    /// (P4-GRANTS, D-123) The winning connection's app is `block_untooled` and no catalogue tool
    /// matched the request; decided before any rule.
    AppUntooledBlocked,
    /// (FIX-133, D-240) The winning connection is read-only and the request is a write tool or
    /// matches no catalogue tool; decided before any rule.
    ReadOnlyConnection,
    /// (FIX-136, D-241) The matched tool needs a scope the winning connection does not have;
    /// decided before any rule.
    ToolScopeMissing,
    /// (P6-GL2-2, SEC-198) The app's `refuse.paths` refuses the request; decided before any rule.
    AppPathRefused,
    /// (P6-GL2-2, SEC-202) The matched tool is `default: off` and no rule names it.
    ToolDefaultOff,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Verdict {
    Allow,
    NeedsApproval,
    RateLimited,
    Block { reason: BlockReason },
}

impl Verdict {
    fn strictness(self) -> u8 {
        match self {
            Self::Allow => 1,
            Self::NeedsApproval => 2,
            Self::RateLimited => 3,
            Self::Block { .. } => 4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeKind {
    Organization,
    Workspace,
}

pub trait RateCounter {
    fn is_exhausted(&self, rule_key: Uuid, agent: Uuid, window: &RateLimit) -> bool;
    fn record(&self, rule_key: Uuid, agent: Uuid, window: &RateLimit);
}

/// In-memory sliding-window counter (D-05).
#[derive(Debug, Default)]
pub struct MemoryCounter {
    hits: Mutex<HashMap<(Uuid, Uuid), Vec<Instant>>>,
}

impl MemoryCounter {
    pub fn new() -> Self {
        Self::default()
    }
}

impl RateCounter for MemoryCounter {
    fn is_exhausted(&self, rule_key: Uuid, agent: Uuid, window: &RateLimit) -> bool {
        let mut g = self.hits.lock().unwrap_or_else(|e| e.into_inner());
        let span = Duration::from_secs(window.per.seconds());
        let now = Instant::now();
        let Some(v) = g.get_mut(&(rule_key, agent)) else {
            return window.count == 0;
        };
        v.retain(|t| now.saturating_duration_since(*t) < span);
        v.len() >= window.count as usize
    }

    fn record(&self, rule_key: Uuid, agent: Uuid, _window: &RateLimit) {
        let mut g = self.hits.lock().unwrap_or_else(|e| e.into_inner());
        g.entry((rule_key, agent)).or_default().push(Instant::now());
    }
}

/// (P5-TOOLASK, C-1043) The `rule_name` an approval carries when it was held by a package's
/// `approval: ask` default (no rule decided; `rule_logical_id` is null).
pub const PACKAGE_ASK_REASON: &str = "This app asks before this action";

/// A counter increment the caller must apply after an allow/needs_approval verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RateLimitHit {
    pub rule_key: Uuid,
    pub agent: Uuid,
    pub window: RateLimit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MatchedRule {
    pub logical_id: Uuid,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleResult {
    Disabled,
    IdentityMismatch,
    TargetMismatch,
    ConditionsNotMet,
    /// Matched; `unknown_conditions` says doubt contributed to the match.
    Matched,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuleTrace {
    pub logical_id: Uuid,
    pub name: String,
    pub result: RuleResult,
    pub unknown_conditions: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Via {
    Rule,
    Default,
    /// The Default Rule is `block`, the request is credentialed, but the host is a governed LLM
    /// host, so the Default Rule does not apply (no verdict).
    DefaultSkippedLlmHost,
    Uncredentialed,
    UncredentialedAllowlist,
    Nothing,
    /// (P4-GRANTS, D-123) `block_untooled` decided before any rule was consulted.
    AppUntooledBlocked,
    /// (FIX-133, D-240) `ReadOnlyConnection` decided before any rule was consulted.
    ReadOnlyBlocked,
    /// (FIX-136, D-241) `ToolScopeMissing` decided before any rule was consulted.
    ToolScopeBlocked,
    /// (FIX-341) The request could be two of the app's tools (`ToolTags::ambiguous`): refused
    /// before any rule, whatever credential wins, with `AppUntooledBlocked` as the reason.
    AmbiguousToolBlocked,
    /// (P6-GL2-2, SEC-198) `refuse.paths` refused the request before any rule.
    AppPathRefused,
    /// (P6-GL2-2, SEC-202) "Off unless turned on": a `default: off` tool no rule names.
    DefaultOffBlocked,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScopeTrace {
    pub considered: Vec<RuleTrace>,
    pub matched: Option<MatchedRule>,
    pub via: Via,
    pub verdict: Option<Verdict>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Trace {
    pub organization: ScopeTrace,
    pub workspace: ScopeTrace,
    pub decided_by: Option<ScopeKind>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Decision {
    pub verdict: Verdict,
    /// (RFE-011a) Minimum of the set `approval_timeout_secs` of the matching requiring rules of
    /// both scopes; `None` = no preference (the caller applies `approvals.timeout_secs`). Always
    /// `None` unless the verdict is `NeedsApproval`.
    pub approval_timeout_secs: Option<u32>,
    pub org_matched: Option<MatchedRule>,
    pub workspace_matched: Option<MatchedRule>,
    pub trace: Trace,
    hits: Vec<RateLimitHit>,
    /// (P5-TOOLASK, C-1043) `NeedsApproval` because the matched tool's package default is `ask`
    /// and no rule allowed it: the approval's reason is the app, not a rule.
    pub package_ask: bool,
    /// (P6-GL2-2, SEC-201, C-1262) The matched tool is `approval: always`: the hold is the app's
    /// and "Always allow" is never offered for it.
    pub always_ask: bool,
}

impl Decision {
    /// Counter increments to apply; empty unless the verdict is allow/needs_approval.
    pub fn rate_limit_hits(&self) -> &[RateLimitHit] {
        &self.hits
    }

    /// The rule behind the deciding verdict, if a rule decided.
    pub fn deciding_rule(&self) -> Option<&MatchedRule> {
        match self.trace.decided_by? {
            ScopeKind::Organization if self.trace.organization.via == Via::Rule => {
                self.org_matched.as_ref()
            }
            ScopeKind::Workspace if self.trace.workspace.via == Via::Rule => {
                self.workspace_matched.as_ref()
            }
            _ => None,
        }
    }
}

struct ScopeResult {
    trace: ScopeTrace,
    /// One, or several when readings of a doubtful scope end in the same verdict.
    hits: Vec<RateLimitHit>,
    /// The matched requiring rule's `approval_timeout_secs` (only when it yielded `NeedsApproval`).
    approval_timeout: Option<u32>,
    /// The reported rule matches only through doubt.
    in_doubt: bool,
}

/// What a rule does to a request it matches.
struct Outcome {
    matched: MatchedRule,
    verdict: Verdict,
    hit: Option<RateLimitHit>,
    approval_timeout: Option<u32>,
}

fn outcome(r: &Rule, f: &RequestFacts, counters: &dyn RateCounter) -> Outcome {
    let agent = f.identity.agent_id;
    let (verdict, hit) = match r.action {
        Action::Block => (
            Verdict::Block {
                reason: BlockReason::Rule,
            },
            None,
        ),
        Action::Allow => match &r.rate_limit {
            Some(rl) if counters.is_exhausted(r.logical_id, agent, rl) => {
                (Verdict::RateLimited, None)
            }
            rl => {
                let v = if r.require_approval {
                    Verdict::NeedsApproval
                } else {
                    Verdict::Allow
                };
                (
                    v,
                    rl.map(|window| RateLimitHit {
                        rule_key: r.logical_id,
                        agent,
                        window,
                    }),
                )
            }
        },
    };
    Outcome {
        matched: MatchedRule {
            logical_id: r.logical_id,
            name: r.name.clone(),
        },
        verdict,
        hit,
        approval_timeout: (verdict == Verdict::NeedsApproval)
            .then_some(r.approval_timeout_secs)
            .flatten(),
    }
}

/// A rule that matches only through doubt, and where the trace holds it.
struct Doubt {
    at: usize,
    outcome: Outcome,
}

/// The strictest of a scope's readings: `rest` (the first certain match, else the defaults,
/// every doubtful rule read as not matched) against each doubtful rule read as matched. On a
/// tie the doubtful rule is reported (it comes first, and an allow with a limit says more than
/// one without), and every reading that ends in that verdict has its limit counted and its
/// deadline heard: a doubtful request must not spend only the looser of two limits. A reading
/// that loses counts nothing.
fn strictest(mut rest: ScopeResult, mut doubts: Vec<Doubt>) -> ScopeResult {
    let strictness = |v: Option<Verdict>| v.map_or(0, Verdict::strictness);
    let top = doubts
        .iter()
        .map(|d| d.outcome.verdict)
        .max_by_key(|v| v.strictness());
    let Some(top) = top else {
        return rest;
    };
    if strictness(rest.trace.verdict) > top.strictness() {
        return rest;
    }
    if strictness(rest.trace.verdict) < top.strictness() {
        rest.hits.clear();
        rest.approval_timeout = None;
    }
    doubts.retain(|d| d.outcome.verdict == top);
    rest.hits
        .extend(doubts.iter().filter_map(|d| d.outcome.hit));
    rest.approval_timeout = doubts
        .iter()
        .filter_map(|d| d.outcome.approval_timeout)
        .chain(rest.approval_timeout)
        .min();
    if let Some(first) = doubts.into_iter().next() {
        // The trace ends where the reported reading does.
        rest.trace.considered.truncate(first.at + 1);
        if let Some(t) = rest.trace.considered.last_mut() {
            t.result = RuleResult::Matched;
        }
        rest.trace.matched = Some(first.outcome.matched);
        rest.trace.via = Via::Rule;
        rest.trace.verdict = Some(top);
        rest.in_doubt = true;
    }
    rest
}

fn allowlisted(p: &ScopePolicy, f: &RequestFacts) -> bool {
    p.uncredentialed_allowlist.iter().any(|e| {
        e.host.matches(&f.host, f.port)
            && if f.connect_time {
                // A path-scoped entry must not admit a tunnel (RFE-003).
                e.path.is_none()
            } else {
                e.path.as_ref().is_none_or(|pp| pp.matches(&f.path))
            }
    })
}

/// The winning credential is a connection of a `block_untooled` app and no tool matched.
/// (FIX-085, SEC-67) `custom_only` implies `block_untooled`: its tools "are the only way to use
/// the app" (docs/09), so a request outside them is blocked before any rule, hand-written
/// `network` allow rules included. The manifest linter requires both flags together; this keeps a
/// snapshot that carries `custom_only` alone (one built before that rule) just as strict.
fn blocks_untooled(f: &RequestFacts) -> bool {
    !f.connect_time
        && f.tool_id.is_none()
        && matches!(
            f.winning_credential,
            Some(crate::facts::Credential::Connection {
                block_untooled,
                block_untooled_writes,
                custom_only,
                ..
            }) if block_untooled
                || custom_only
                // (FIX-382, C-1283) `writes`: the request line's method decides, never a header.
                || (block_untooled_writes && !crate::facts::is_safe_method(&f.method))
        )
}

/// (FIX-341) A request two tools could be is blocked whoever wins, a generic secret or no
/// credential too: sent as an untooled one it would step around the rules that name either tool
/// (an app target with `tools` among them), their ask and their body check. Not at `CONNECT` time.
fn blocks_ambiguous(f: &RequestFacts) -> bool {
    !f.connect_time && f.tool_id.is_none() && f.tool_tags.ambiguous
}

/// (FIX-133, D-240) The winning credential is a read-only connection and the request is not a
/// read tool: a write tool, or no catalogue tool at all (an untooled request cannot be proven a
/// read). Not at `CONNECT` time (nothing is injected into a tunnel).
fn blocks_read_only(f: &RequestFacts) -> bool {
    !f.connect_time
        && matches!(
            f.winning_credential,
            Some(crate::facts::Credential::Connection {
                read_only: true,
                ..
            })
        )
        && (f.tool_id.is_none() || f.tool_tags.write)
}

fn eval_scope(p: &ScopePolicy, f: &RequestFacts, counters: &dyn RateCounter) -> ScopeResult {
    let mut considered = Vec::with_capacity(p.ordered_rules.len());
    let finish = |considered, matched, via, verdict| ScopeResult {
        trace: ScopeTrace {
            considered,
            matched,
            via,
            verdict,
        },
        hits: Vec::new(),
        approval_timeout: None,
        in_doubt: false,
    };
    // (P6-GL2-2, SEC-198) What the app refuses by name: before anything else, whoever wins.
    if !f.connect_time && f.tool_tags.path_refused {
        return finish(
            Vec::new(),
            None,
            Via::AppPathRefused,
            Some(Verdict::Block {
                reason: BlockReason::AppPathRefused,
            }),
        );
    }
    if blocks_ambiguous(f) {
        return finish(
            Vec::new(),
            None,
            Via::AmbiguousToolBlocked,
            Some(Verdict::Block {
                reason: BlockReason::AppUntooledBlocked,
            }),
        );
    }
    // (P4-GRANTS, D-123, SEC-67) `block_untooled`: before any rule, unoverridable. Not at
    // `CONNECT` time (nothing is injected into a tunnel).
    if blocks_untooled(f) {
        return finish(
            Vec::new(),
            None,
            Via::AppUntooledBlocked,
            Some(Verdict::Block {
                reason: BlockReason::AppUntooledBlocked,
            }),
        );
    }
    if blocks_read_only(f) {
        return finish(
            Vec::new(),
            None,
            Via::ReadOnlyBlocked,
            Some(Verdict::Block {
                reason: BlockReason::ReadOnlyConnection,
            }),
        );
    }
    // (FIX-136, D-241) The token cannot serve this tool: refused before any rule (not at CONNECT
    // time, nothing is injected into a tunnel).
    if !f.connect_time
        && f.tool_tags.scope_missing
        && matches!(
            f.winning_credential,
            Some(crate::facts::Credential::Connection { .. })
        )
    {
        return finish(
            Vec::new(),
            None,
            Via::ToolScopeBlocked,
            Some(Verdict::Block {
                reason: BlockReason::ToolScopeMissing,
            }),
        );
    }
    let mut doubts = Vec::new();
    for r in &p.ordered_rules {
        let mut t = RuleTrace {
            logical_id: r.logical_id,
            name: r.name.clone(),
            result: RuleResult::Disabled,
            unknown_conditions: false,
        };
        if !r.enabled {
            considered.push(t);
            continue;
        }
        if !r.identity_matches(&f.identity) {
            t.result = RuleResult::IdentityMismatch;
            considered.push(t);
            continue;
        }
        // At CONNECT time one answer covers targets and conditions: a rule that does not
        // match is a target mismatch, and the flag says its conditions could not be read.
        let (targets_ok, m, unknown) = if f.connect_time {
            let m = r.connect_matches(f);
            let matches = m != Match::No;
            (matches, m, matches && !r.conditions.is_empty())
        } else {
            let tm = r.targets_match(f);
            let (m, unknown) = if tm {
                r.conditions_match(f)
            } else {
                (Match::No, false)
            };
            (tm, m, unknown)
        };
        if !targets_ok {
            t.result = RuleResult::TargetMismatch;
            considered.push(t);
            continue;
        }
        t.unknown_conditions = unknown;
        match m {
            Match::No => {
                t.result = RuleResult::ConditionsNotMet;
                considered.push(t);
            }
            Match::InDoubt => {
                // Traced as the "not matched" reading; `strictest` says otherwise if the
                // other one wins.
                t.result = if f.connect_time {
                    RuleResult::TargetMismatch
                } else {
                    RuleResult::ConditionsNotMet
                };
                doubts.push(Doubt {
                    at: considered.len(),
                    outcome: outcome(r, f, counters),
                });
                considered.push(t);
            }
            Match::Yes => {
                t.result = RuleResult::Matched;
                considered.push(t);
                let o = outcome(r, f, counters);
                let mut res = finish(considered, Some(o.matched), Via::Rule, Some(o.verdict));
                res.hits.extend(o.hit);
                res.approval_timeout = o.approval_timeout;
                return strictest(res, doubts);
            }
        }
    }
    let rest = if !f.injected() && p.uncredentialed_default == UncredentialedDefault::Block {
        if allowlisted(p, f) {
            finish(considered, None, Via::UncredentialedAllowlist, None)
        } else {
            finish(
                considered,
                None,
                Via::Uncredentialed,
                Some(Verdict::Block {
                    reason: BlockReason::EgressDenied,
                }),
            )
        }
    } else {
        match p.default_action {
            DefaultAction::None => finish(considered, None, Via::Nothing, None),
            DefaultAction::Allow => finish(considered, None, Via::Default, Some(Verdict::Allow)),
            DefaultAction::Block if f.injected() && !f.is_llm_host => finish(
                considered,
                None,
                Via::Default,
                Some(Verdict::Block {
                    reason: BlockReason::DefaultDenied,
                }),
            ),
            // RFE-023 (D-66): a credentialed request to a governed LLM host is not subject to a
            // `block` Default Rule (07 §Why the Default Rule skips LLM hosts); the trace says so.
            DefaultAction::Block if f.injected() => {
                finish(considered, None, Via::DefaultSkippedLlmHost, None)
            }
            DefaultAction::Block => finish(considered, None, Via::Nothing, None),
        }
    };
    strictest(rest, doubts)
}

/// (RFE-003) Whether an explicit allow rule of this scope is fully knowable at `CONNECT`
/// time and matches (identity, host, port). Used by the open-lane `allowlist_only` check;
/// the full evaluation still applies afterwards.
pub fn connect_allow_admits(p: &ScopePolicy, f: &RequestFacts) -> bool {
    p.ordered_rules.iter().any(|r| {
        r.enabled
            && r.action == Action::Allow
            && !r.has_modifiers()
            && r.identity_matches(&f.identity)
            && r.connect_matches(f) == Match::Yes
    })
}

/// Evaluate both scopes and combine by strictness (ties: organization first).
pub fn evaluate(
    org: &ScopePolicy,
    ws: &ScopePolicy,
    facts: &RequestFacts,
    counters: &dyn RateCounter,
) -> Decision {
    let o = eval_scope(org, facts, counters);
    let w = eval_scope(ws, facts, counters);
    let strictness = |v: Option<Verdict>| v.map_or(0, Verdict::strictness);
    let (verdict, decided_by) = match (o.trace.verdict, w.trace.verdict) {
        (None, None) => (Verdict::Allow, None),
        (ov, wv) if strictness(ov) >= strictness(wv) => {
            (ov.unwrap_or(Verdict::Allow), Some(ScopeKind::Organization))
        }
        (_, wv) => (wv.unwrap_or(Verdict::Allow), Some(ScopeKind::Workspace)),
    };
    // (P5-TOOLASK, D-397, C-1043) A tool whose package default is `ask` is held unless a rule of
    // either scope explicitly allows *that tool* (the matched allow rule names it in a target's
    // `tools`: a custom grant, Always allow; a whole-connection `full` grant or a broad network
    // allow does not choose for this tool). A block (any layer) is stricter and already decided.
    // A match that only doubt supports chooses nothing.
    let explicit_allow = |p: &ScopePolicy, s: &ScopeResult| {
        !s.in_doubt
            && s.trace.via == Via::Rule
            && s.trace.verdict == Some(Verdict::Allow)
            && s.trace.matched.as_ref().is_some_and(|m| {
                facts.tool_id.as_deref().is_some_and(|tool| {
                    p.ordered_rules
                        .iter()
                        .find(|r| r.logical_id == m.logical_id)
                        .is_some_and(|r| r.targets.iter().any(|t| t.names_tool(tool)))
                })
            })
    };
    // (P6-GL2-2, SEC-202) A `default: off` tool is allowed only by a rule that names it (every
    // other allow is inert for it, `Rule::targets_match`), so an allow that no rule of either
    // scope made is the Default Rule's, a missing rule's or an uncredentialed pass: blocked.
    let rule_allowed = |s: &ScopeResult| {
        s.trace.via == Via::Rule
            && matches!(
                s.trace.verdict,
                Some(Verdict::Allow | Verdict::NeedsApproval)
            )
    };
    let default_off_block = facts.tool_tags.default_off
        && !facts.connect_time
        && matches!(
            verdict,
            Verdict::Allow
                | Verdict::NeedsApproval
                | Verdict::Block {
                    reason: BlockReason::DefaultDenied
                }
        )
        && !rule_allowed(&o)
        && !rule_allowed(&w);
    let (verdict, decided_by) = if default_off_block {
        (
            Verdict::Block {
                reason: BlockReason::ToolDefaultOff,
            },
            Some(ScopeKind::Workspace),
        )
    } else {
        (verdict, decided_by)
    };
    let mut w = w;
    if default_off_block {
        w.trace.via = Via::DefaultOffBlocked;
        w.trace.verdict = Some(verdict);
    }
    // (P6-GL2-2, SEC-201) `approval: always`: every allow of the tool is held, also one that
    // names it. A block, a limit and an ask rule are as they were.
    let always_ask = facts.tool_tags.ask_always
        && !facts.connect_time
        && matches!(verdict, Verdict::Allow | Verdict::NeedsApproval);
    let package_ask = (verdict == Verdict::Allow
        && facts.tool_tags.ask_default
        && !facts.connect_time
        && !explicit_allow(org, &o)
        && !explicit_allow(ws, &w))
        || (always_ask && verdict == Verdict::Allow);
    let verdict = if package_ask {
        Verdict::NeedsApproval
    } else {
        verdict
    };
    let hits = if matches!(verdict, Verdict::Allow | Verdict::NeedsApproval) {
        o.hits.into_iter().chain(w.hits).collect()
    } else {
        Vec::new()
    };
    // (RFE-011a) The effective hold timeout is the minimum of the timeouts *set* on the matching
    // requiring rules of both scopes; a rule without one expresses no preference.
    let approval_timeout_secs = if verdict == Verdict::NeedsApproval {
        [o.approval_timeout, w.approval_timeout]
            .into_iter()
            .flatten()
            .min()
    } else {
        None
    };
    Decision {
        verdict,
        approval_timeout_secs,
        org_matched: o.trace.matched.clone(),
        workspace_matched: w.trace.matched.clone(),
        trace: Trace {
            organization: o.trace,
            workspace: w.trace,
            decided_by,
        },
        hits,
        package_ask,
        always_ask,
    }
}
