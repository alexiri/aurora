//! The law of a conversion and of a role grant, as pure functions (phase 6, P6-GL2-4A, D-572,
//! D-573, C-1260, C-1261, C-1266, SEC-202, SEC-203; docs/07 §A role grant and §Conversion when a
//! version changes tool ids). No I/O: the API reads the manifests and the grants, calls these, and
//! writes the answer in one transaction.
//!
//! Everything here is about **tools**, never routes. The one rule that holds for all of it: a
//! result never allows more than what it came from (no new tool is Allowed unless every old tool
//! that maps to it was; a role never compiles above its tools, nor above the account's role limit).

use std::collections::{BTreeMap, BTreeSet};

/// New tool id -> the old tool ids that map to it (the route ids of the new tool and its
/// `replaces`, among the old version's tools: `aurora_registry::diff::old_tools_of`). An old id may
/// map to several new tools.
pub type Mapping = BTreeMap<String, BTreeSet<String>>;

/// A tool's own default of asking (`09 §3.4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    None,
    /// `approval: ask`: held unless a rule that names the tool allows it.
    Ask,
    /// `approval: always`: held whatever allows it; never Allowed.
    Always,
}

/// What the law needs to know about one tool of the new (active) version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolInfo {
    pub id: String,
    /// In the write group.
    pub write: bool,
    pub approval: Approval,
}

impl ToolInfo {
    #[must_use]
    pub fn new(id: &str, write: bool, approval: Approval) -> Self {
        Self {
            id: id.to_owned(),
            write,
            approval,
        }
    }
}

/// One role of an app: an id and the tools it lists (never routes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleDef {
    pub id: String,
    pub tools: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Old {
    Allowed,
    Asks,
    Blocked,
}

/// (b) A custom grant under a new tool list. A new tool is **Allowed** if every old tool that maps
/// to it was Allowed, **Asks you** if at least one was Allowed or Asks you but not all were
/// Allowed, and in neither list otherwise (blocked). A tool with no old tool is blocked. An
/// `approval: always` tool is never Allowed (it asks when its old tools allowed or asked). An old
/// tool in both lists counts as Asks you (the narrower). Answers `(allow, ask)` in `tools` order.
#[must_use]
pub fn convert_custom(
    allow: &[String],
    ask: &[String],
    mapping: &Mapping,
    tools: &[ToolInfo],
) -> (Vec<String>, Vec<String>) {
    let state = |id: &String| {
        if ask.contains(id) {
            Old::Asks
        } else if allow.contains(id) {
            Old::Allowed
        } else {
            Old::Blocked
        }
    };
    let (mut allowed, mut asked) = (Vec::new(), Vec::new());
    for t in tools {
        let Some(olds) = mapping.get(&t.id).filter(|o| !o.is_empty()) else {
            continue;
        };
        let states: Vec<Old> = olds.iter().map(state).collect();
        if states.iter().all(|s| *s == Old::Allowed) && t.approval != Approval::Always {
            allowed.push(t.id.clone());
        } else if states.iter().any(|s| *s != Old::Blocked) {
            asked.push(t.id.clone());
        }
    }
    (allowed, asked)
}

/// (c) A block rule's `tools` after a conversion: every new tool any of its old ids maps to (never
/// fewer than it forbade); an id that is already a tool of the new version and no old tool is kept;
/// an old id that maps to nothing is dropped. The caller keeps the rule as it is when the answer is
/// empty (it then matches nothing, as before).
#[must_use]
pub fn rewrite_block_rule_tools(rule_tools: &[String], mapping: &Mapping) -> Vec<String> {
    let mut out: BTreeSet<&String> = BTreeSet::new();
    for id in rule_tools {
        let mut mapped = false;
        for (new, olds) in mapping {
            if olds.contains(id) {
                out.insert(new);
                mapped = true;
            }
        }
        if !mapped && let Some((new, _)) = mapping.get_key_value(id) {
            out.insert(new);
        }
    }
    out.into_iter().cloned().collect()
}

/// The new tools one rule or grant list would convert, for the review's counts: the old ids of
/// `ids` that map to no new tool (a hand allow rule that names them is inert after the upgrade).
#[must_use]
pub fn unmapped<'a>(ids: &'a [String], mapping: &Mapping) -> Vec<&'a String> {
    ids.iter()
        .filter(|id| !mapping.values().any(|olds| olds.contains(*id)) && !mapping.contains_key(*id))
        .collect()
}

/// (d) The lists a role grant compiles to (`07 §A role grant`, rules 1 to 3). `R` is the role's
/// tools among `tools`, `Rr` its read tools, `Rw` its write tools, `Q` the tools of `Rw` with
/// `approval: ask` or `always`. `allow_tools` are the always-allowed exceptions of an
/// Ask-before-changes role: only a tool of `Rw` that is not `approval: always` counts, anything
/// else is ignored (a role never compiles above its tools). Answers `(allow, ask)`: allow =
/// `Rr ∪ (Rw ∖ Q if !ask_changes) ∪ exceptions`, ask = `(Q ∪ (Rw if ask_changes)) ∖ exceptions`;
/// everything else is the grant's block rule. In `tools` order.
#[must_use]
pub fn compile_role(
    role_tools: &[String],
    ask_changes: bool,
    allow_tools: &[String],
    tools: &[ToolInfo],
) -> (Vec<String>, Vec<String>) {
    let (mut allow, mut ask) = (Vec::new(), Vec::new());
    for t in tools.iter().filter(|t| role_tools.contains(&t.id)) {
        if !t.write {
            // The manifest allows `always` on the write group only; were one ever on a read tool,
            // it still never compiles into the allow list.
            if t.approval == Approval::Always {
                ask.push(t.id.clone());
            } else {
                allow.push(t.id.clone());
            }
            continue;
        }
        let exception = t.approval != Approval::Always && allow_tools.contains(&t.id);
        let asks_by_default = t.approval != Approval::None;
        if exception || !(ask_changes || asks_by_default) {
            allow.push(t.id.clone());
        } else {
            ask.push(t.id.clone());
        }
    }
    (allow, ask)
}

/// The exceptions of a role grant that still hold under `role_tools`: the tools of its write group
/// that are not `approval: always`.
#[must_use]
pub fn valid_exceptions(
    role_tools: &[String],
    allow_tools: &[String],
    tools: &[ToolInfo],
) -> Vec<String> {
    tools
        .iter()
        .filter(|t| {
            t.write
                && t.approval != Approval::Always
                && role_tools.contains(&t.id)
                && allow_tools.contains(&t.id)
        })
        .map(|t| t.id.clone())
        .collect()
}

/// (e) The index of the widest role an account's limit allows; roles are ordered from the narrowest
/// to the widest, "above" is later. No limit is the last role; an unknown `max_role_id` is the
/// narrowest (`None` only when the app has no roles).
#[must_use]
pub fn role_cap(roles: &[RoleDef], max_role_id: Option<&str>) -> Option<usize> {
    if roles.is_empty() {
        return None;
    }
    match max_role_id {
        None => Some(roles.len() - 1),
        Some(m) => Some(roles.iter().position(|r| r.id == m).unwrap_or(0)),
    }
}

/// Whether `role_id` is above the account's limit. A role the app does not have is above any limit.
#[must_use]
pub fn role_above_limit(roles: &[RoleDef], role_id: &str, max_role_id: Option<&str>) -> bool {
    match (
        role_cap(roles, max_role_id),
        roles.iter().position(|r| r.id == role_id),
    ) {
        (Some(cap), Some(at)) => at > cap,
        _ => true,
    }
}

/// (e) A role grant under a lowered limit: `None` when it fits; else the widest role not above the
/// limit and the exceptions that role still lists (`ask_changes` is kept by the caller).
#[must_use]
pub fn lower_role_grant(
    roles: &[RoleDef],
    role_id: &str,
    allow_tools: &[String],
    max_role_id: Option<&str>,
    tools: &[ToolInfo],
) -> Option<(String, Vec<String>)> {
    if !role_above_limit(roles, role_id, max_role_id) {
        return None;
    }
    let cap = &roles[role_cap(roles, max_role_id)?];
    Some((
        cap.id.clone(),
        valid_exceptions(&cap.tools, allow_tools, tools),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    fn map(pairs: &[(&str, &[&str])]) -> Mapping {
        pairs
            .iter()
            .map(|(n, o)| ((*n).to_owned(), o.iter().map(|x| (*x).to_owned()).collect()))
            .collect()
    }

    // ---- The property, first (SEC-202): no new tool is Allowed unless every old tool that maps to
    // it was Allowed, whatever the combination of old states, mappings and tool kinds.

    const OLD: usize = 6;
    const NEW: usize = 4;

    fn arb_case() -> impl Strategy<
        Value = (
            Vec<u8>,        // old state per old id: 0 allowed, 1 asks, 2 blocked, 3 both lists
            Vec<Vec<bool>>, // for each new tool, which old ids map to it
            Vec<u8>,        // approval of each new tool: 0 none, 1 ask, 2 always
        ),
    > {
        (
            prop::collection::vec(0u8..4, OLD),
            prop::collection::vec(prop::collection::vec(any::<bool>(), OLD), NEW),
            prop::collection::vec(0u8..3, NEW),
        )
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2000))]

        #[test]
        fn no_new_tool_is_allowed_unless_all_its_old_tools_were(case in arb_case()) {
            let (states, maps, approvals) = case;
            let old_id = |i: usize| format!("old{i}");
            let allow: Vec<String> = (0..OLD)
                .filter(|i| matches!(states[*i], 0 | 3))
                .map(old_id)
                .collect();
            let ask: Vec<String> = (0..OLD)
                .filter(|i| matches!(states[*i], 1 | 3))
                .map(old_id)
                .collect();
            let mut mapping = Mapping::new();
            let mut tools = Vec::new();
            for n in 0..NEW {
                let id = format!("new{n}");
                mapping.insert(
                    id.clone(),
                    (0..OLD).filter(|i| maps[n][*i]).map(old_id).collect(),
                );
                let approval = match approvals[n] {
                    0 => Approval::None,
                    1 => Approval::Ask,
                    _ => Approval::Always,
                };
                tools.push(ToolInfo { id, write: true, approval });
            }
            let (a, k) = convert_custom(&allow, &ask, &mapping, &tools);
            for t in &tools {
                let olds = &mapping[&t.id];
                let all_allowed = !olds.is_empty()
                    && olds.iter().all(|o| allow.contains(o) && !ask.contains(o));
                let any_open = olds.iter().any(|o| allow.contains(o) || ask.contains(o));
                if a.contains(&t.id) {
                    prop_assert!(all_allowed, "{} allowed without all old tools", t.id);
                    prop_assert!(t.approval != Approval::Always, "an always tool allowed");
                }
                if k.contains(&t.id) {
                    prop_assert!(any_open && !a.contains(&t.id));
                }
                if !a.contains(&t.id) && !k.contains(&t.id) {
                    prop_assert!(!any_open, "{} blocked though an old tool was open", t.id);
                }
                // Exactness: Allowed iff all allowed (and not always); else asks iff any open.
                prop_assert_eq!(
                    a.contains(&t.id),
                    all_allowed && t.approval != Approval::Always
                );
                prop_assert_eq!(k.contains(&t.id), any_open && !a.contains(&t.id));
            }
        }

        #[test]
        fn a_block_rule_never_blocks_less_after_its_rewrite(
            case in arb_case(),
            rule in prop::collection::vec(0usize..OLD, 0..OLD),
        ) {
            let (_, maps, _) = case;
            let mapping: Mapping = (0..NEW)
                .map(|n| {
                    (
                        format!("new{n}"),
                        (0..OLD).filter(|i| maps[n][*i]).map(|i| format!("old{i}")).collect(),
                    )
                })
                .collect();
            let ids: Vec<String> = rule.iter().map(|i| format!("old{i}")).collect();
            let out = rewrite_block_rule_tools(&ids, &mapping);
            for (new, olds) in &mapping {
                if ids.iter().any(|i| olds.contains(i)) {
                    prop_assert!(out.contains(new), "{new} forbidden before, not after");
                }
            }
            for o in &out {
                prop_assert!(mapping.contains_key(o));
            }
        }

        #[test]
        fn a_role_compiles_to_at_most_its_tools(
            kinds in prop::collection::vec((any::<bool>(), 0u8..3, any::<bool>()), 1..8),
            ask_changes in any::<bool>(),
            exceptions in prop::collection::vec(any::<bool>(), 8),
        ) {
            let tools: Vec<ToolInfo> = kinds
                .iter()
                .enumerate()
                .map(|(i, (write, ap, _))| ToolInfo {
                    id: format!("t{i}"),
                    write: *write,
                    approval: match ap {
                        0 => Approval::None,
                        1 => Approval::Ask,
                        _ => Approval::Always,
                    },
                })
                .collect();
            let role: Vec<String> = kinds
                .iter()
                .enumerate()
                .filter(|(_, (_, _, in_role))| *in_role)
                .map(|(i, _)| format!("t{i}"))
                .collect();
            let exc: Vec<String> = (0..kinds.len())
                .filter(|i| exceptions[*i])
                .map(|i| format!("t{i}"))
                .collect();
            let (a, k) = compile_role(&role, ask_changes, &exc, &tools);
            for id in a.iter().chain(&k) {
                prop_assert!(role.contains(id), "{id} is not in the role");
            }
            for id in &a {
                prop_assert!(!k.contains(id));
                let t = tools.iter().find(|t| &t.id == id).unwrap();
                prop_assert!(t.approval != Approval::Always, "an always tool allowed");
                if t.write {
                    let by_exception = exc.contains(id);
                    prop_assert!(by_exception || (!ask_changes && t.approval == Approval::None));
                }
            }
            for t in tools.iter().filter(|t| t.write && role.contains(&t.id)) {
                // A write tool of the role is allowed or asked, never silently dropped.
                prop_assert!(a.contains(&t.id) || k.contains(&t.id));
            }
        }
    }

    #[test]
    fn a_mixed_old_tool_asks_and_an_all_allowed_one_is_allowed() {
        let m = map(&[("comment", &["note", "reply"]), ("merge", &["merge_mr"])]);
        let tools = vec![
            ToolInfo::new("comment", true, Approval::None),
            ToolInfo::new("merge", true, Approval::Ask),
            ToolInfo::new("other", false, Approval::None),
        ];
        // Only one of two old tools allowed: asks.
        let (a, k) = convert_custom(&s(&["note"]), &[], &m, &tools);
        assert_eq!((a, k), (vec![], s(&["comment"])));
        // Both allowed: allowed; an explicit allow of Merge stays allowed (the old tool was).
        let (a, k) = convert_custom(&s(&["note", "reply", "merge_mr"]), &[], &m, &tools);
        assert_eq!((a, k), (s(&["comment", "merge"]), vec![]));
        // One allowed, one asked: asks. A tool with no old tool is blocked.
        let (a, k) = convert_custom(&s(&["note"]), &s(&["reply"]), &m, &tools);
        assert_eq!((a, k), (vec![], s(&["comment"])));
    }

    #[test]
    fn an_always_tool_goes_to_ask_and_an_old_id_may_feed_several_tools() {
        let m = map(&[("a", &["gql"]), ("b", &["gql"])]);
        let tools = vec![
            ToolInfo::new("a", true, Approval::Always),
            ToolInfo::new("b", true, Approval::None),
        ];
        let (a, k) = convert_custom(&s(&["gql"]), &[], &m, &tools);
        assert_eq!((a, k), (s(&["b"]), s(&["a"])));
    }

    #[test]
    fn block_rules_map_to_every_new_tool_and_keep_new_ids() {
        let m = map(&[("a", &["x", "y"]), ("b", &["y"]), ("c", &[])]);
        assert_eq!(rewrite_block_rule_tools(&s(&["y"]), &m), s(&["a", "b"]));
        // An id of the new version that is no old id stays; an old id that maps to nothing goes.
        assert_eq!(rewrite_block_rule_tools(&s(&["c", "gone"]), &m), s(&["c"]));
        assert!(rewrite_block_rule_tools(&s(&["gone"]), &m).is_empty());
        assert_eq!(unmapped(&s(&["x", "gone", "c"]), &m), vec!["gone"]);
    }

    fn catalogue() -> Vec<ToolInfo> {
        vec![
            ToolInfo::new("read", false, Approval::None),
            ToolInfo::new("other_reads", false, Approval::None),
            ToolInfo::new("comment", true, Approval::None),
            ToolInfo::new("merge", true, Approval::Ask),
            ToolInfo::new("delete", true, Approval::Always),
        ]
    }

    #[test]
    fn a_role_compiles_by_choice_and_tool_kind() {
        let t = catalogue();
        let role = s(&["read", "comment", "merge", "delete"]);
        // Change without asking: plain writes allowed; Merge and Delete ask.
        let (a, k) = compile_role(&role, false, &[], &t);
        assert_eq!((a, k), (s(&["read", "comment"]), s(&["merge", "delete"])));
        // Ask before changes: every write asks.
        let (a, k) = compile_role(&role, true, &[], &t);
        assert_eq!((a, k), (s(&["read"]), s(&["comment", "merge", "delete"])));
        // Exceptions move a write tool to allowed, never an always tool, never a tool out of the role.
        let (a, k) = compile_role(&role, true, &s(&["comment", "delete", "other_reads"]), &t);
        assert_eq!((a, k), (s(&["read", "comment"]), s(&["merge", "delete"])));
        // Merge may be an exception too (an `ask` tool explicitly allowed).
        let (a, _) = compile_role(&role, false, &s(&["merge"]), &t);
        assert!(a.contains(&"merge".to_owned()));
        // A role without write tools has no choice; `other_reads` is in no role.
        let (a, k) = compile_role(&s(&["read"]), true, &[], &t);
        assert_eq!((a, k), (s(&["read"]), vec![]));
    }

    fn roles() -> Vec<RoleDef> {
        vec![
            RoleDef {
                id: "reader".into(),
                tools: s(&["read"]),
            },
            RoleDef {
                id: "commenter".into(),
                tools: s(&["read", "comment"]),
            },
            RoleDef {
                id: "maintainer".into(),
                tools: s(&["read", "comment", "merge"]),
            },
        ]
    }

    #[test]
    fn the_role_cap_is_ordered_and_an_unknown_limit_is_the_narrowest() {
        let r = roles();
        assert_eq!(role_cap(&r, None), Some(2));
        assert_eq!(role_cap(&r, Some("commenter")), Some(1));
        assert_eq!(role_cap(&r, Some("gone")), Some(0));
        assert_eq!(role_cap(&[], Some("x")), None);
        assert!(role_above_limit(&r, "maintainer", Some("commenter")));
        assert!(!role_above_limit(&r, "commenter", Some("commenter")));
        assert!(role_above_limit(&r, "commenter", Some("gone")));
        assert!(role_above_limit(&r, "no_such_role", None));
        assert!(!role_above_limit(&r, "maintainer", None));
    }

    #[test]
    fn a_role_grant_above_the_limit_becomes_the_widest_role_not_above_it() {
        let (r, t) = (roles(), catalogue());
        let low = lower_role_grant(
            &r,
            "maintainer",
            &s(&["comment", "merge"]),
            Some("commenter"),
            &t,
        );
        assert_eq!(low, Some(("commenter".to_owned(), s(&["comment"]))));
        assert_eq!(
            lower_role_grant(&r, "commenter", &[], Some("commenter"), &t),
            None
        );
        let low = lower_role_grant(&r, "commenter", &s(&["comment"]), Some("gone"), &t);
        assert_eq!(low, Some(("reader".to_owned(), vec![])));
    }
}
