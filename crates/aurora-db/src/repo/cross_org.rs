//! Agent links across organizations (P6-XORG-1, D-543, D-549, SEC-190). **The one place** that
//! decides whether two organizations may link agents or exchange a task:
//! [`cross_org_allowed`] (both organizations switched it on, each lists the other or lists
//! nobody) and, for a link and the flows it allows, [`pause_of`] (that predicate, then the
//! receiving organization's governance gate of each flow, [`gate_passes`]): the one decision
//! behind link creation, the task checks, the views and the settle. Nothing else reads
//! `settings.agent_links_cross_org`.
//!
//! The setting lives in `organizations.settings.agent_links_cross_org`:
//! `{ enabled: bool (default false), partners: uuid[] | null (default null = any organization
//! that also allows it), governance_gate: bool (default true) }`. A malformed value reads as
//! "off", never as "on".
//!
//! **At least as strict** (the governance gate, `docs/08 §11.2`): the sending organization S is
//! at least as strict as the receiving organization R when every LLM endpoint S's effective
//! governance permits is also permitted by R's, and for each such endpoint every key scope S
//! permits is also a scope R permits. Compared on [`Reach`], the reduction of the effective
//! governance (instance ∩ organization) kept in `organizations.llm_reach`; a missing reach on
//! either side is "not at least as strict" (fail closed). Posture, model lists and key origin
//! are not compared: the gate asks which providers and which kinds of key can see the data.

use crate::DbError;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgExecutor};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use uuid::Uuid;

/// The setting of one organization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrossOrg {
    pub enabled: bool,
    /// `None` = any organization that also allows it; `Some(list)` = only those (an empty list
    /// allows nobody).
    pub partners: Option<Vec<Uuid>>,
    pub governance_gate: bool,
}

impl Default for CrossOrg {
    fn default() -> Self {
        Self {
            enabled: false,
            partners: None,
            governance_gate: true,
        }
    }
}

impl CrossOrg {
    /// Read the setting out of `organizations.settings`. Anything that is not the documented
    /// shape reads as off (and a malformed partner list as a list that names nobody).
    pub fn from_settings(settings: &Value) -> Self {
        let Some(o) = settings
            .get("agent_links_cross_org")
            .and_then(Value::as_object)
        else {
            return Self::default();
        };
        let partners = match o.get("partners") {
            None | Some(Value::Null) => None,
            Some(Value::Array(a)) => Some(
                a.iter()
                    .filter_map(|v| v.as_str().and_then(|s| Uuid::parse_str(s).ok()))
                    .collect(),
            ),
            Some(_) => Some(Vec::new()),
        };
        Self {
            enabled: o.get("enabled") == Some(&Value::Bool(true)),
            partners,
            governance_gate: o.get("governance_gate") != Some(&Value::Bool(false)),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "partners": self.partners,
            "governance_gate": self.governance_gate,
        })
    }

    fn lists(&self, other: Uuid) -> bool {
        self.partners.as_ref().is_none_or(|p| p.contains(&other))
    }
}

/// What the governance gate compares: for each endpoint an organization's effective governance
/// permits, the key scopes it permits.
pub type Reach = BTreeMap<String, BTreeSet<String>>;

/// Is `sender` at least as strict as `receiver` (see the module doc)? Fails closed on `None`.
pub fn at_least_as_strict(sender: Option<&Reach>, receiver: Option<&Reach>) -> bool {
    let (Some(s), Some(r)) = (sender, receiver) else {
        return false;
    };
    s.iter()
        .all(|(endpoint, scopes)| r.get(endpoint).is_some_and(|rs| scopes.is_subset(rs)))
}

fn reach_from_json(v: Option<&Value>) -> Option<Reach> {
    let o = v?.as_object()?;
    let mut out = Reach::new();
    for (k, scopes) in o {
        let set: BTreeSet<String> = scopes
            .as_array()?
            .iter()
            .filter_map(|s| s.as_str().map(str::to_owned))
            .collect();
        out.insert(k.clone(), set);
    }
    Some(out)
}

/// What the decisions read of one organization.
#[derive(Debug, Clone)]
pub struct OrgFacts {
    pub id: Uuid,
    pub name: String,
    pub cross: CrossOrg,
    pub reach: Option<Reach>,
}

/// The pure form of [`cross_org_allowed`].
pub fn allowed_between(a: &OrgFacts, b: &OrgFacts) -> bool {
    a.id != b.id && a.cross.enabled && b.cross.enabled && a.cross.lists(b.id) && b.cross.lists(a.id)
}

/// Why a cross-organization link is paused, and whose setting it is (the organization named in
/// the "Paused: ..." line).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pause {
    /// `setting_off` | `not_partner` | `governance_gate`.
    pub reason: &'static str,
    pub org: Uuid,
}

/// The governance gate of one flow: may `from` hand `to` a task under `to`'s gate?
pub fn gate_passes(from: &OrgFacts, to: &OrgFacts) -> bool {
    !to.cross.governance_gate || at_least_as_strict(from.reach.as_ref(), to.reach.as_ref())
}

/// Why the pair is paused, for a link that lets tasks flow `a → b` (`flow_ab`) and/or `b → a`
/// (`flow_ba`); `None` = active. Settings first, then the gate of each flow the link allows.
pub fn pause_of(a: &OrgFacts, b: &OrgFacts, flow_ab: bool, flow_ba: bool) -> Option<Pause> {
    for (x, y) in [(a, b), (b, a)] {
        if !x.cross.enabled {
            return Some(Pause {
                reason: "setting_off",
                org: x.id,
            });
        }
        if !x.cross.lists(y.id) {
            return Some(Pause {
                reason: "not_partner",
                org: x.id,
            });
        }
    }
    for (from, to, flows) in [(a, b, flow_ab), (b, a, flow_ba)] {
        if flows && !gate_passes(from, to) {
            return Some(Pause {
                reason: "governance_gate",
                org: to.id,
            });
        }
    }
    None
}

#[derive(sqlx::FromRow)]
struct FactsRow {
    id: Uuid,
    name: String,
    settings: Value,
    llm_reach: Option<Value>,
}

/// Facts of the organizations named. With `share`, the rows are read `FOR SHARE` (in id order):
/// a setting change (which takes the row `FOR NO KEY UPDATE`) then either happened before the
/// caller's decision or waits for the caller's transaction, whose rows its sweep then sees.
pub async fn load(
    conn: &mut PgConnection,
    ids: &[Uuid],
    share: bool,
) -> Result<HashMap<Uuid, OrgFacts>, DbError> {
    let mut ids = ids.to_vec();
    ids.sort();
    ids.dedup();
    let sql = if share {
        "SELECT id, name, settings, llm_reach FROM organizations
          WHERE id = ANY($1) ORDER BY id FOR SHARE"
    } else {
        "SELECT id, name, settings, llm_reach FROM organizations
          WHERE id = ANY($1) ORDER BY id"
    };
    let rows: Vec<FactsRow> = sqlx::query_as(sql).bind(&ids).fetch_all(conn).await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            (
                r.id,
                OrgFacts {
                    id: r.id,
                    name: r.name,
                    cross: CrossOrg::from_settings(&r.settings),
                    reach: reach_from_json(r.llm_reach.as_ref()),
                },
            )
        })
        .collect())
}

/// **The predicate.** May agents of these two organizations link and exchange tasks: both
/// organizations allow it, and each lists the other (or lists nobody in particular)? Two ids that
/// are the same organization are not a cross-organization pair: `false`. An organization that
/// does not exist: `false`. Row-locked `FOR SHARE` (see [`load`]) when `share`.
pub async fn cross_org_allowed(
    conn: &mut PgConnection,
    org_a: Uuid,
    org_b: Uuid,
    share: bool,
) -> Result<bool, DbError> {
    if org_a == org_b {
        return Ok(false);
    }
    let facts = load(conn, &[org_a, org_b], share).await?;
    Ok(match (facts.get(&org_a), facts.get(&org_b)) {
        (Some(a), Some(b)) => allowed_between(a, b),
        _ => false,
    })
}

/// (P6-XORG-3, D-552) **All that an owner or admin of another organization may learn of an
/// organization to pick it as a partner: its id and its name.** Nothing is added here without the
/// owner's word.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct OrgName {
    pub id: Uuid,
    pub name: String,
}

/// The text of `q` as an `ILIKE` pattern that matches it literally, anywhere in the value.
fn contains_pattern(q: &str) -> String {
    let mut s = String::from("%");
    for c in q.chars() {
        if matches!(c, '%' | '_' | '\\') {
            s.push('\\');
        }
        s.push(c);
    }
    s.push('%');
    s
}

/// Every organization other than `own` whose **name** contains `q`, in name order (then id),
/// after the `(name, id)` of the last one already returned. At most `fetch` rows. A deleted
/// organization has no row. Whoever calls this has checked that the reader is an owner or admin
/// of `own`.
pub async fn other_org_names<'e, E: PgExecutor<'e>>(
    exec: E,
    own: Uuid,
    q: Option<&str>,
    after: Option<(&str, Uuid)>,
    fetch: i64,
) -> Result<Vec<OrgName>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, name FROM organizations
          WHERE id <> $1
            AND ($2::text IS NULL OR name ILIKE $2)
            AND ($3::text IS NULL OR (lower(name), id) > (lower($3), $4::uuid))
          ORDER BY lower(name), id LIMIT $5",
    )
    .bind(own)
    .bind(q.map(contains_pattern))
    .bind(after.map(|a| a.0))
    .bind(after.map(|a| a.1))
    .bind(fetch)
    .fetch_all(exec)
    .await?)
}

/// The names of the organizations `own`'s setting lists as partners, in name order. An id whose
/// organization no longer exists has no entry.
pub async fn partner_names(conn: &mut PgConnection, own: Uuid) -> Result<Vec<OrgName>, DbError> {
    let ids = load(&mut *conn, &[own], false)
        .await?
        .remove(&own)
        .and_then(|f| f.cross.partners)
        .unwrap_or_default();
    Ok(sqlx::query_as(
        "SELECT id, name FROM organizations WHERE id = ANY($1) AND id <> $2
          ORDER BY lower(name), id",
    )
    .bind(&ids)
    .bind(own)
    .fetch_all(conn)
    .await?)
}

/// Store an organization's reach (what [`at_least_as_strict`] compares); `true` when the stored
/// value changed (a rerun with nothing new writes nothing).
pub async fn store_reach<'e, E: PgExecutor<'e>>(
    exec: E,
    org: Uuid,
    reach: &Reach,
) -> Result<bool, DbError> {
    let v: BTreeMap<&String, Vec<&String>> =
        reach.iter().map(|(k, s)| (k, s.iter().collect())).collect();
    Ok(sqlx::query(
        "UPDATE organizations SET llm_reach = $2 WHERE id = $1 AND llm_reach IS DISTINCT FROM $2",
    )
    .bind(org)
    .bind(json!(v))
    .execute(exec)
    .await?
    .rows_affected()
        == 1)
}

/// [`store_reach`] only while the governance document is still at `revision` (computed without a
/// lock: a governance change that committed in between already stored its own reach, which this
/// never overwrites); `true` when the stored value changed.
pub async fn store_reach_at<'e, E: PgExecutor<'e>>(
    exec: E,
    org: Uuid,
    revision: i64,
    reach: &Reach,
) -> Result<bool, DbError> {
    let v: BTreeMap<&String, Vec<&String>> =
        reach.iter().map(|(k, s)| (k, s.iter().collect())).collect();
    Ok(sqlx::query(
        "UPDATE organizations SET llm_reach = $3
          WHERE id = $1 AND governance_revision = $2 AND llm_reach IS DISTINCT FROM $3",
    )
    .bind(org)
    .bind(revision)
    .bind(json!(v))
    .execute(exec)
    .await?
    .rows_affected()
        == 1)
}

/// The organizations with an agent on a side of a link across organizations.
pub async fn orgs_with_cross_links<'e, E: PgExecutor<'e>>(exec: E) -> Result<Vec<Uuid>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT org_id FROM (
            SELECT a.org_id FROM agent_links l
              JOIN agents a ON a.id = l.agent_a_id JOIN agents b ON b.id = l.agent_b_id
             WHERE a.org_id <> b.org_id
            UNION
            SELECT b.org_id FROM agent_links l
              JOIN agents a ON a.id = l.agent_a_id JOIN agents b ON b.id = l.agent_b_id
             WHERE a.org_id <> b.org_id
         ) o ORDER BY org_id",
    )
    .fetch_all(exec)
    .await?)
}

/// A cross-organization link as an organization's administrators read it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct CrossLinkRow {
    pub link_id: Uuid,
    pub direction: String,
    pub paused_reason: Option<String>,
    pub agent_a_id: Uuid,
    pub agent_b_id: Uuid,
    pub created_by_kind: String,
    pub created_by_name: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub a_name: String,
    pub a_handle: String,
    pub a_org_id: Uuid,
    pub a_workspace_name: String,
    pub b_name: String,
    pub b_handle: String,
    pub b_org_id: Uuid,
    pub b_workspace_name: String,
}

const CROSS_LINKS_SQL: &str = "
    SELECT l.id AS link_id, l.direction, l.paused_reason, l.agent_a_id, l.agent_b_id,
           l.created_by_kind, u.display_name AS created_by_name, l.created_at,
           a.name AS a_name, a.handle AS a_handle, a.org_id AS a_org_id, wa.name AS a_workspace_name,
           b.name AS b_name, b.handle AS b_handle, b.org_id AS b_org_id, wb.name AS b_workspace_name
      FROM agent_links l
      JOIN agents a ON a.id = l.agent_a_id
      JOIN agents b ON b.id = l.agent_b_id
      JOIN workspaces wa ON wa.id = a.workspace_id
      JOIN workspaces wb ON wb.id = b.workspace_id
      LEFT JOIN users u ON u.id = l.created_by_user_id
     WHERE a.org_id <> b.org_id";

/// The cross-organization links with an agent in `org`, oldest first; at most `limit`.
pub async fn links_of_org<'e, E: PgExecutor<'e>>(
    exec: E,
    org: Uuid,
    limit: i64,
) -> Result<Vec<CrossLinkRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{CROSS_LINKS_SQL} AND (a.org_id = $1 OR b.org_id = $1)
         ORDER BY l.created_at, l.id LIMIT $2"
    )))
    .bind(org)
    .bind(limit)
    .fetch_all(exec)
    .await?)
}

/// Every cross-organization link that has one of `orgs` on a side (all of them with `None`).
pub async fn links_touching(
    conn: &mut PgConnection,
    orgs: Option<&[Uuid]>,
) -> Result<Vec<CrossLinkRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{CROSS_LINKS_SQL}
           AND ($1::uuid[] IS NULL OR a.org_id = ANY($1) OR b.org_id = ANY($1))
         ORDER BY l.created_at, l.id"
    )))
    .bind(orgs)
    .fetch_all(conn)
    .await?)
}

/// Record why a link is paused (`None` = active); `true` when the stored value changed.
pub async fn set_paused(
    conn: &mut PgConnection,
    link: Uuid,
    reason: Option<&str>,
) -> Result<bool, DbError> {
    Ok(sqlx::query(
        "UPDATE agent_links SET paused_reason = $2
          WHERE id = $1 AND paused_reason IS DISTINCT FROM $2",
    )
    .bind(link)
    .bind(reason)
    .execute(conn)
    .await?
    .rows_affected()
        == 1)
}

/// Live tasks (`queued`, `open`, `waiting`) of a link, the order a close promotes in.
pub async fn live_task_ids(conn: &mut PgConnection, link: Uuid) -> Result<Vec<Uuid>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM peer_tasks WHERE link_id = $1 AND status IN ('queued', 'open', 'waiting')
         ORDER BY (status <> 'queued'), created_at, id",
    )
    .bind(link)
    .fetch_all(conn)
    .await?)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn facts(id: Uuid, enabled: bool, partners: Option<Vec<Uuid>>) -> OrgFacts {
        OrgFacts {
            id,
            name: "Org".into(),
            cross: CrossOrg {
                enabled,
                partners,
                governance_gate: true,
            },
            reach: None,
        }
    }

    fn reach(items: &[(&str, &[&str])]) -> Reach {
        items
            .iter()
            .map(|(e, s)| {
                (
                    (*e).to_owned(),
                    s.iter().map(|x| (*x).to_owned()).collect::<BTreeSet<_>>(),
                )
            })
            .collect()
    }

    #[test]
    fn the_truth_table() {
        let (a, b, c) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        // (a on, b on, a lists, b lists) -> allowed
        for (ea, eb, pa, pb, want) in [
            (true, true, None, None, true),
            (false, true, None, None, false),
            (true, false, None, None, false),
            (false, false, None, None, false),
            (true, true, Some(vec![b]), None, true),
            (true, true, None, Some(vec![a]), true),
            (true, true, Some(vec![b]), Some(vec![a]), true),
            (true, true, Some(vec![c]), None, false),
            (true, true, None, Some(vec![c]), false),
            (true, true, Some(vec![]), None, false),
            (true, true, Some(vec![b]), Some(vec![c]), false),
        ] {
            let (fa, fb) = (facts(a, ea, pa.clone()), facts(b, eb, pb.clone()));
            assert_eq!(allowed_between(&fa, &fb), want, "{ea} {eb} {pa:?} {pb:?}");
            assert_eq!(allowed_between(&fb, &fa), want, "symmetric");
        }
        // The same organization is never a cross-organization pair.
        let f = facts(a, true, None);
        assert!(!allowed_between(&f, &f));
    }

    #[test]
    fn settings_read_defensively() {
        let org = Uuid::now_v7();
        assert_eq!(CrossOrg::from_settings(&json!({})), CrossOrg::default());
        assert!(!CrossOrg::default().enabled && CrossOrg::default().governance_gate);
        let s = CrossOrg::from_settings(&json!({"agent_links_cross_org":
            {"enabled": true, "partners": [org.to_string()], "governance_gate": false}}));
        assert_eq!(
            s,
            CrossOrg {
                enabled: true,
                partners: Some(vec![org]),
                governance_gate: false
            }
        );
        // Not the shape: off, and a bad partner list names nobody.
        assert!(!CrossOrg::from_settings(&json!({"agent_links_cross_org": "yes"})).enabled);
        assert!(
            !CrossOrg::from_settings(&json!({"agent_links_cross_org": {"enabled": "true"}}))
                .enabled
        );
        let bad = CrossOrg::from_settings(&json!({"agent_links_cross_org":
            {"enabled": true, "partners": "all"}}));
        assert_eq!(bad.partners, Some(vec![]));
    }

    #[test]
    fn strictness_is_providers_and_scopes() {
        let strict = reach(&[("anthropic", &["organization"])]);
        let loose = reach(&[
            ("anthropic", &["organization", "workspace"]),
            ("openai", &["organization"]),
        ]);
        assert!(at_least_as_strict(Some(&strict), Some(&loose)));
        assert!(at_least_as_strict(Some(&strict), Some(&strict)));
        assert!(!at_least_as_strict(Some(&loose), Some(&strict)));
        // A provider the receiver does not permit.
        let other = reach(&[("mistral", &["organization"])]);
        assert!(!at_least_as_strict(Some(&other), Some(&strict)));
        // Nothing permitted is as strict as anything.
        assert!(at_least_as_strict(Some(&Reach::new()), Some(&strict)));
        // Never computed: closed.
        assert!(!at_least_as_strict(None, Some(&strict)));
        assert!(!at_least_as_strict(Some(&strict), None));
    }

    #[test]
    fn the_gate_is_the_receivers_and_per_flow() {
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let mut fa = facts(a, true, None);
        let mut fb = facts(b, true, None);
        fa.reach = Some(reach(&[("x", &["organization", "workspace"])]));
        fb.reach = Some(reach(&[("x", &["organization"])]));
        // a (looser) -> b (stricter, gate on): refused. b -> a: fine.
        assert!(!gate_passes(&fa, &fb));
        assert!(gate_passes(&fb, &fa));
        assert_eq!(
            pause_of(&fa, &fb, true, true),
            Some(Pause {
                reason: "governance_gate",
                org: b
            })
        );
        assert_eq!(pause_of(&fa, &fb, false, true), None);
        // Switched off by the receiver: the flow passes.
        fb.cross.governance_gate = false;
        assert!(gate_passes(&fa, &fb));
        assert_eq!(pause_of(&fa, &fb, true, true), None);
        // Settings come first.
        fb.cross.enabled = false;
        assert_eq!(
            pause_of(&fa, &fb, true, true),
            Some(Pause {
                reason: "setting_off",
                org: b
            })
        );
        fb.cross.enabled = true;
        fb.cross.partners = Some(vec![]);
        assert_eq!(
            pause_of(&fa, &fb, true, true),
            Some(Pause {
                reason: "not_partner",
                org: b
            })
        );
    }
}
