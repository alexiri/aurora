//! Where agents answer (docs/13 §5.15, D-534, SEC-184): the one decision whether a space is
//! open for an agent. Every question about a space (what comes in, bindings, what goes out) asks
//! [`space_open`]; there is no second implementation.
//!
//! Fail closed: a failed read of the rules is an error, never "open", and a chat space whose
//! member count is unknown is closed.

use aurora_db::repo::agents::AgentRow;
use aurora_db::repo::channel_integrations::IntegrationRow;
use aurora_db::repo::channel_space_rules::{self as repo, LevelEntries};
use aurora_db::{DbError, PgPool};
use aurora_protocol::connector::SpaceKind;
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

/// A level of rules, highest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuleLevel {
    Instance,
    Org,
    Workspace,
    Agent,
}

impl RuleLevel {
    const HIGHEST_FIRST: [Self; 4] = [Self::Instance, Self::Org, Self::Workspace, Self::Agent];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Instance => "instance",
            Self::Org => "org",
            Self::Workspace => "workspace",
            Self::Agent => "agent",
        }
    }
}

/// Why a space is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClosedReason {
    Denied,
    NotAllowed,
    TooManyMembers,
    MemberCountUnknown,
}

/// A closed space (C-1225).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub struct Closed {
    pub reason: ClosedReason,
    /// The level that closes it; `null` for `member_count_unknown`.
    pub level: Option<RuleLevel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub member_count: Option<u32>,
}

impl Closed {
    /// The reason in words, as the agent and the person binding a space read it (C-1227).
    #[must_use]
    pub fn words(&self) -> String {
        match self.reason {
            ClosedReason::Denied => "it is on a deny list".to_owned(),
            ClosedReason::NotAllowed => "it is not on the allow list".to_owned(),
            ClosedReason::TooManyMembers => match self.limit {
                Some(limit) => format!("it has more than {limit} members"),
                None => "it has too many members".to_owned(),
            },
            ClosedReason::MemberCountUnknown => "its member count could not be read".to_owned(),
        }
    }
}

/// The member limit in force and the level that sets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub struct EffectiveLimit {
    pub value: u32,
    pub level: RuleLevel,
}

/// Which organization's, workspace's and agent's rules apply beside the instance's, which
/// always do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Levels {
    pub org: Option<Uuid>,
    pub workspace: Option<Uuid>,
    pub agent: Option<Uuid>,
}

impl Levels {
    /// The agent's: its organization (never the integration's), its workspace and itself.
    #[must_use]
    pub fn for_agent(agent: &AgentRow) -> Self {
        Self {
            org: Some(agent.org_id),
            workspace: Some(agent.workspace_id),
            agent: Some(agent.id),
        }
    }

    /// Before an agent is known: an org integration's own organization; none for an instance
    /// integration.
    #[must_use]
    pub fn before_agent(integration: &IntegrationRow) -> Self {
        Self {
            org: integration.owner_org(),
            workspace: None,
            agent: None,
        }
    }
}

/// What the rules need to know about a space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceFacts {
    pub space_ref: String,
    pub kind: SpaceKind,
    /// The platform's own count; `None` when the core does not know it.
    pub member_count: Option<u32>,
    /// The platform's spaces are open to whoever the platform lets in (an issue tracker's
    /// projects): no member limit.
    pub open_spaces: bool,
}

/// The lowest of the instance's limit and the ones set below it; on a tie the highest level.
/// A stored value below zero counts as zero.
#[must_use]
pub fn effective_limit(
    instance: u32,
    org: Option<i64>,
    workspace: Option<i64>,
    agent: Option<i64>,
) -> EffectiveLimit {
    let below = [
        (RuleLevel::Org, org),
        (RuleLevel::Workspace, workspace),
        (RuleLevel::Agent, agent),
    ];
    let mut effective = EffectiveLimit {
        value: instance,
        level: RuleLevel::Instance,
    };
    for (level, stored) in below {
        let Some(stored) = stored else { continue };
        let value = u32::try_from(stored.max(0)).unwrap_or(u32::MAX);
        // Strictly lower: on a tie the higher level stays.
        if value < effective.value {
            effective = EffectiveLimit { value, level };
        }
    }
    effective
}

/// Steps 1–4 of docs/13 §5.15 over what was read. `None`: open.
fn decide(entries: &[LevelEntries], limit: EffectiveLimit, space: &SpaceFacts) -> Option<Closed> {
    let closed = |reason, level| {
        Some(Closed {
            reason,
            level,
            limit: None,
            member_count: None,
        })
    };
    // 1. A direct message is always open.
    if space.kind == SpaceKind::Dm {
        return None;
    }
    // The first level, highest first, whose list for the integration matches.
    let first = |matches: fn(&LevelEntries) -> bool| {
        RuleLevel::HIGHEST_FIRST.into_iter().find(|level| {
            entries
                .iter()
                .any(|e| e.level == level.as_str() && matches(e))
        })
    };
    // 2. A deny at any level.
    if let Some(level) = first(|e| e.denies) {
        return closed(ClosedReason::Denied, Some(level));
    }
    // 3. Every level with an allow list must allow it. A group direct message can't be named in
    //    a list.
    if space.kind != SpaceKind::GroupDm
        && let Some(level) = first(|e| e.has_allow && !e.allows)
    {
        return closed(ClosedReason::NotAllowed, Some(level));
    }
    // 4. The member limit, on platforms whose spaces are rooms. An unknown count closes.
    if space.open_spaces {
        return None;
    }
    match space.member_count {
        None => closed(ClosedReason::MemberCountUnknown, None),
        Some(count) if count > limit.value => Some(Closed {
            reason: ClosedReason::TooManyMembers,
            level: Some(limit.level),
            limit: Some(limit.value),
            member_count: Some(count),
        }),
        Some(_) => None,
    }
}

/// The member limit in force for these levels.
pub async fn member_limit(
    pool: &PgPool,
    instance_max: u32,
    levels: Levels,
) -> Result<EffectiveLimit, DbError> {
    let org = match levels.org {
        Some(org) => repo::org_limit(pool, org).await?,
        None => None,
    };
    let workspace = match levels.workspace {
        Some(ws) => repo::workspace_limit(pool, ws).await?,
        None => None,
    };
    let agent = match levels.agent {
        Some(agent) => repo::agent_limit(pool, agent).await?,
        None => None,
    };
    Ok(effective_limit(instance_max, org, workspace, agent))
}

/// Is the space open for an agent under these levels? `Ok(None)`: open. `instance_max` is the
/// instance setting `channels.max_members` in force now. Nothing is cached, so a change applies
/// to the next question.
pub async fn space_open(
    pool: &PgPool,
    instance_max: u32,
    levels: Levels,
    integration: &IntegrationRow,
    space: &SpaceFacts,
) -> Result<Option<Closed>, DbError> {
    if space.kind == SpaceKind::Dm {
        return Ok(None);
    }
    let entries = repo::entries_for(
        pool,
        integration.id,
        levels.org,
        levels.workspace,
        levels.agent,
        &space.space_ref,
    )
    .await?;
    // An issue tracker's spaces have no member limit, so none is read for them.
    let limit = if space.open_spaces {
        effective_limit(instance_max, None, None, None)
    } else {
        member_limit(pool, instance_max, levels).await?
    };
    Ok(decide(&entries, limit, space))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(kind: SpaceKind, member_count: Option<u32>, open_spaces: bool) -> SpaceFacts {
        SpaceFacts {
            space_ref: "C1".to_owned(),
            kind,
            member_count,
            open_spaces,
        }
    }

    fn channel(count: u32) -> SpaceFacts {
        facts(SpaceKind::Channel, Some(count), false)
    }

    fn level(level: RuleLevel, has_allow: bool, allows: bool, denies: bool) -> LevelEntries {
        LevelEntries {
            level: level.as_str().to_owned(),
            has_allow,
            allows,
            denies,
        }
    }

    const LIMIT: EffectiveLimit = EffectiveLimit {
        value: 100,
        level: RuleLevel::Instance,
    };

    fn closed(reason: ClosedReason, level: Option<RuleLevel>) -> Option<Closed> {
        Some(Closed {
            reason,
            level,
            limit: None,
            member_count: None,
        })
    }

    #[test]
    fn effective_limit_is_the_minimum() {
        let at = |value, level| EffectiveLimit { value, level };
        let of = |i, o, w, a| effective_limit(i, o, w, a);
        assert_eq!(of(100, None, None, None), at(100, RuleLevel::Instance));
        assert_eq!(of(100, Some(60), None, None), at(60, RuleLevel::Org));
        assert_eq!(
            of(100, Some(60), Some(50), None),
            at(50, RuleLevel::Workspace)
        );
        assert_eq!(
            of(100, Some(60), Some(50), Some(10)),
            at(10, RuleLevel::Agent)
        );
        // A value left above a limit tightened later is clamped.
        assert_eq!(
            of(40, Some(60), Some(50), Some(45)),
            at(40, RuleLevel::Instance)
        );
        assert_eq!(of(100, Some(30), Some(50), None), at(30, RuleLevel::Org));
        assert_eq!(of(100, None, Some(50), None), at(50, RuleLevel::Workspace));
        assert_eq!(of(100, None, None, Some(7)), at(7, RuleLevel::Agent));
    }

    #[test]
    fn effective_limit_names_the_highest_level_on_a_tie() {
        for (instance, org, workspace, agent, named) in [
            (50, Some(50), Some(50), Some(50), RuleLevel::Instance),
            (100, Some(50), Some(50), Some(50), RuleLevel::Org),
            (100, None, Some(50), Some(50), RuleLevel::Workspace),
            (50, None, None, Some(50), RuleLevel::Instance),
        ] {
            assert_eq!(
                effective_limit(instance, org, workspace, agent).level,
                named
            );
        }
    }

    #[test]
    fn a_stored_limit_below_zero_closes_rather_than_opens() {
        assert_eq!(effective_limit(100, Some(-1), None, None).value, 0);
    }

    #[test]
    fn nothing_listed_and_within_the_limit_is_open() {
        assert_eq!(decide(&[], LIMIT, &channel(3)), None);
        assert_eq!(decide(&[], LIMIT, &channel(100)), None, "at most");
    }

    #[test]
    fn a_direct_message_is_open_whatever_the_rules_say() {
        let deny = [level(RuleLevel::Instance, true, false, true)];
        assert_eq!(
            decide(&deny, LIMIT, &facts(SpaceKind::Dm, None, false)),
            None
        );
        assert_eq!(
            decide(&deny, LIMIT, &facts(SpaceKind::Dm, Some(1000), false)),
            None
        );
    }

    #[test]
    fn a_deny_at_any_level_closes_and_names_the_highest() {
        for l in RuleLevel::HIGHEST_FIRST {
            assert_eq!(
                decide(&[level(l, false, false, true)], LIMIT, &channel(3)),
                closed(ClosedReason::Denied, Some(l))
            );
        }
        // A deny wins over another level's allow entry for the same space, in any row order.
        let rows = [
            level(RuleLevel::Workspace, false, false, true),
            level(RuleLevel::Instance, true, true, false),
            level(RuleLevel::Org, false, false, true),
        ];
        assert_eq!(
            decide(&rows, LIMIT, &channel(3)),
            closed(ClosedReason::Denied, Some(RuleLevel::Org))
        );
        // And over another level's missing allow entry.
        let rows = [
            level(RuleLevel::Instance, true, false, false),
            level(RuleLevel::Workspace, false, false, true),
        ];
        assert_eq!(
            decide(&rows, LIMIT, &channel(3)),
            closed(ClosedReason::Denied, Some(RuleLevel::Workspace))
        );
    }

    #[test]
    fn every_level_with_an_allow_list_must_allow_the_space() {
        let allowed = [
            level(RuleLevel::Instance, true, true, false),
            level(RuleLevel::Org, true, true, false),
        ];
        assert_eq!(decide(&allowed, LIMIT, &channel(3)), None);
        let one_missing = [
            level(RuleLevel::Instance, true, true, false),
            level(RuleLevel::Workspace, true, false, false),
        ];
        assert_eq!(
            decide(&one_missing, LIMIT, &channel(3)),
            closed(ClosedReason::NotAllowed, Some(RuleLevel::Workspace))
        );
        let agents_list = [level(RuleLevel::Agent, true, false, false)];
        assert_eq!(
            decide(&agents_list, LIMIT, &channel(3)),
            closed(ClosedReason::NotAllowed, Some(RuleLevel::Agent))
        );
        // Two levels miss it: the highest is named.
        let both = [
            level(RuleLevel::Workspace, true, false, false),
            level(RuleLevel::Org, true, false, false),
        ];
        assert_eq!(
            decide(&both, LIMIT, &channel(3)),
            closed(ClosedReason::NotAllowed, Some(RuleLevel::Org))
        );
    }

    #[test]
    fn a_level_without_an_allow_entry_for_the_integration_does_not_restrict() {
        // The organization has only a deny entry for another space: no allow list.
        let rows = [level(RuleLevel::Org, false, false, false)];
        assert_eq!(decide(&rows, LIMIT, &channel(3)), None);
    }

    #[test]
    fn a_group_direct_message_skips_allow_lists_but_not_denies_or_the_limit() {
        let group = |n| facts(SpaceKind::GroupDm, n, false);
        let allow_list = [level(RuleLevel::Org, true, false, false)];
        assert_eq!(decide(&allow_list, LIMIT, &group(Some(4))), None);
        let deny = [level(RuleLevel::Org, false, false, true)];
        assert_eq!(
            decide(&deny, LIMIT, &group(Some(4))),
            closed(ClosedReason::Denied, Some(RuleLevel::Org))
        );
        assert_eq!(
            decide(&[], LIMIT, &group(Some(101))).map(|c| c.reason),
            Some(ClosedReason::TooManyMembers)
        );
        assert_eq!(
            decide(&[], LIMIT, &group(None)),
            closed(ClosedReason::MemberCountUnknown, None)
        );
    }

    #[test]
    fn more_members_than_the_limit_closes_and_says_which_limit() {
        let limit = EffectiveLimit {
            value: 50,
            level: RuleLevel::Workspace,
        };
        for kind in [SpaceKind::Channel, SpaceKind::Private] {
            assert_eq!(
                decide(&[], limit, &facts(kind, Some(51), false)),
                Some(Closed {
                    reason: ClosedReason::TooManyMembers,
                    level: Some(RuleLevel::Workspace),
                    limit: Some(50),
                    member_count: Some(51),
                })
            );
        }
    }

    #[test]
    fn an_allow_entry_does_not_lift_the_limit() {
        let rows = [level(RuleLevel::Instance, true, true, false)];
        assert_eq!(
            decide(&rows, LIMIT, &channel(101)).map(|c| c.reason),
            Some(ClosedReason::TooManyMembers)
        );
    }

    #[test]
    fn an_unknown_member_count_closes() {
        let new_kind = serde_json::from_str::<SpaceKind>("\"townhall\"").unwrap_or(SpaceKind::Dm);
        assert_ne!(new_kind, SpaceKind::Dm);
        for kind in [SpaceKind::Channel, SpaceKind::Private, new_kind] {
            assert_eq!(
                decide(&[], LIMIT, &facts(kind, None, false)),
                closed(ClosedReason::MemberCountUnknown, None)
            );
        }
    }

    #[test]
    fn an_issue_tracker_gets_the_lists_but_not_the_limit() {
        for count in [None, Some(5000)] {
            assert_eq!(
                decide(&[], LIMIT, &facts(SpaceKind::Channel, count, true)),
                None
            );
        }
        let deny = [level(RuleLevel::Org, false, false, true)];
        assert_eq!(
            decide(&deny, LIMIT, &facts(SpaceKind::Private, None, true)),
            closed(ClosedReason::Denied, Some(RuleLevel::Org))
        );
        let allow_list = [level(RuleLevel::Workspace, true, false, false)];
        assert_eq!(
            decide(&allow_list, LIMIT, &facts(SpaceKind::Private, None, true)),
            closed(ClosedReason::NotAllowed, Some(RuleLevel::Workspace))
        );
    }

    #[test]
    fn closed_serializes_as_the_contract_says() {
        let unknown = closed(ClosedReason::MemberCountUnknown, None);
        assert_eq!(
            serde_json::to_value(unknown).unwrap_or_default(),
            serde_json::json!({"reason": "member_count_unknown", "level": null})
        );
        let big = Closed {
            reason: ClosedReason::TooManyMembers,
            level: Some(RuleLevel::Org),
            limit: Some(60),
            member_count: Some(61),
        };
        assert_eq!(
            serde_json::to_value(big).unwrap_or_default(),
            serde_json::json!({
                "reason": "too_many_members", "level": "org", "limit": 60, "member_count": 61
            })
        );
    }
}
