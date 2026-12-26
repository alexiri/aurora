#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! P6-LIM-8 (D-593, D-523, C-1277, SEC-206): an idle computer's files are removed, the agent kept.
//!
//! Real paths only: a computer is booted through the fake runner's reports and put to sleep by the
//! ordinary Sleep route and stop arm; the sweep is driven through its job function with a later
//! clock (`now`, the seam the sweep takes); orders are carried out by the runner reports a real
//! runner sends. No test inserts a retention state the product would create.
//!
//! The guards of SEC-206, each with the test that fails without it:
//! 1. both notices and the due date, or an administrator's typed confirmation —
//!    `an_idle_removal_is_ordered_only_with_both_notices_and_the_due_date_passed`,
//!    `an_idle_order_without_both_notices_is_never_claimed`, `delete_files_*`;
//! 2. never while a container exists or the sandbox is not stopped/failed —
//!    `an_order_waits_for_the_computer_to_be_down_and_for_a_runner_that_can_do_it` (API),
//!    `runner::home_delete::a_container_of_the_sandbox_refuses_and_the_home_stays` (runner);
//! 3. only the home named by `home_ref` with the sandbox's own label — the runner tests;
//! 4. only on an explicit order — `without_an_order_nothing_is_deleted` (runner), the claim tests;
//! 5. a wake cancels an unclaimed idle order — `a_wake_cancels_an_idle_order_nobody_has_claimed`;
//! 6. a critical audit row that fails closed — `the_removal_fails_closed_...`.

use crate::common::*;
use crate::hosted::{Live, Rig, rig};
use crate::watches::{armed, done, running};
use aurora_api::domains::attachments::sweep::QuotaMail;
use aurora_api::domains::hosted::home_retention::SweepReport;
use chrono::{DateTime, Duration, Utc};
use http::Method;
use serde_json::{Value, json};
use uuid::Uuid;

struct W {
    r: Rig,
    /// Workspace owner by binding.
    owner: Uuid,
    /// Org admin with no workspace binding (`can_administer`, never `can_use`).
    org_admin: Uuid,
    /// Instance admin, not a member of the org.
    ia: Uuid,
    /// Plain workspace member (the hosted rig's user): `can_use` only.
    member: Uuid,
}

async fn world() -> W {
    let r = rig().await;
    let owner = r.h.user("wso@x.io", false).await;
    let org_admin = r.h.user("oa@x.io", false).await;
    let ia = r.h.user("ia@x.io", true).await;
    r.h.member(r.org, owner, "member", "active").await;
    r.h.bind_ws(r.ws, owner, "owner").await;
    r.h.member(r.org, org_admin, "admin", "active").await;
    let member: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email = 'm@x.io'")
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    W {
        r,
        owner,
        org_admin,
        ia,
        member,
    }
}

fn code(v: &Value) -> &str {
    v["error"]["code"].as_str().unwrap_or("")
}

/// What the sandbox row says about the removal cycle.
#[derive(Debug, sqlx::FromRow)]
struct Cycle {
    due: Option<DateTime<Utc>>,
    week: Option<DateTime<Utc>>,
    day: Option<DateTime<Utc>>,
    order_at: Option<DateTime<Utc>>,
    reason: Option<String>,
    order_id: Option<Uuid>,
    failed: Option<String>,
    deleted_at: Option<DateTime<Utc>>,
    state: String,
}

/// The same instant, for clocks that move in days: a slow machine takes seconds between the two.
fn approx(a: DateTime<Utc>, b: DateTime<Utc>) -> bool {
    (a - b).abs() <= Duration::seconds(30)
}

impl W {
    async fn call(&self, who: Uuid, m: Method, uri: &str, body: Option<Value>) -> (u16, Value) {
        let (_, tok) = self.r.h.good_session(who).await;
        let (s, _, v) = self
            .r
            .h
            .send(
                m,
                uri,
                &[("cookie", &cookie(&tok)), ("origin", ORIGIN)],
                body,
            )
            .await;
        (s.as_u16(), v)
    }

    /// A booted computer, its turn finished, put to sleep through the ordinary Sleep route and stop
    /// arm: the computer is `stopped`, its home is on record.
    async fn asleep(&self, handle: &str) -> Live {
        let (lv, turn) = running(&self.r, handle).await;
        done(&self.r, &lv, turn).await;
        self.sleep(&lv).await;
        lv
    }

    async fn sleep(&self, lv: &Live) {
        let (s, v) = self
            .r
            .user_call(
                Method::POST,
                &format!("/v1/agents/{}/sandbox/sleep", lv.agent),
                None,
            )
            .await;
        assert_eq!(s, 202, "{v}");
        let items = self.r.work().await;
        let stop = items
            .iter()
            .find(|i| i["kind"] == "sandbox.stop")
            .unwrap_or_else(|| panic!("a stop item in {items:?}"));
        assert_eq!(stop["sandbox_id"], lv.sb);
        assert_eq!(
            self.r
                .report(
                    lv,
                    json!({"kind": "sandbox.status", "state": "stopped", "container_ref": "c"})
                )
                .await,
            "applied"
        );
        assert_eq!(self.cycle(lv).await.state, "stopped");
    }

    /// The idle clock's start: the latest of the last time the computer became `running`, was
    /// engaged, stopped running and was kept.
    async fn t0(&self, lv: &Live) -> DateTime<Utc> {
        sqlx::query_scalar(
            "SELECT GREATEST(last_active_at, last_engaged_at, home_stopped_at, home_kept_at)
             FROM sandboxes WHERE id = $1::uuid",
        )
        .bind(&lv.sb)
        .fetch_one(self.r.h.pool())
        .await
        .unwrap()
    }

    async fn cycle(&self, lv: &Live) -> Cycle {
        sqlx::query_as(
            "SELECT home_removal_due_at AS due, home_notice_week_at AS week,
                    home_notice_day_at AS day, home_delete_requested_at AS order_at,
                    home_delete_reason AS reason, home_delete_order_id AS order_id,
                    home_delete_failure AS failed, home_deleted_at AS deleted_at, state
             FROM sandboxes WHERE id = $1::uuid",
        )
        .bind(&lv.sb)
        .fetch_one(self.r.h.pool())
        .await
        .unwrap()
    }

    fn mail(&self) -> QuotaMail {
        QuotaMail {
            mailer: self.r.h.mail.clone(),
            external_url: "https://aurora.example".to_owned(),
        }
    }

    /// One pass of the sweep at `now` with retention `days`, as the job runs it.
    async fn sweep(&self, days: u32, now: DateTime<Utc>) -> SweepReport {
        let mail = self.mail();
        aurora_api::jobs::sweep_home_retention(self.r.h.pool(), Some(&mail), days, now)
            .await
            .unwrap()
            .expect("the singleton lock was free")
    }

    /// The agent's workspace feed as `who` sees it: the open files-expiring items.
    async fn items(&self, who: Uuid) -> Vec<Value> {
        let (s, v) = self
            .call(
                who,
                Method::GET,
                &format!("/v1/workspaces/{}/attention?state=open", self.r.ws),
                None,
            )
            .await;
        assert_eq!(s, 200, "{v}");
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["kind"] == "computer_files_expiring")
            .cloned()
            .collect()
    }

    fn mails_to(&self) -> Vec<String> {
        let mut to: Vec<String> = self
            .r
            .h
            .mail
            .sent()
            .into_iter()
            .filter(|m| m.subject.contains("files will be removed"))
            .map(|m| m.to)
            .collect();
        to.sort();
        to
    }

    /// The sandbox view as `who` reads it.
    async fn view(&self, who: Uuid, lv: &Live) -> Value {
        let (s, v) = self
            .call(
                who,
                Method::GET,
                &format!("/v1/agents/{}/sandbox", lv.agent),
                None,
            )
            .await;
        assert_eq!(s, 200, "{v}");
        v
    }

    /// An idle order, through the sweep: the week notice, the day notice, then the order.
    /// Returns the clock of the order.
    async fn idle_order(&self, lv: &Live) -> DateTime<Utc> {
        let t0 = self.t0(lv).await;
        let week = t0 + Duration::days(23);
        assert_eq!(self.sweep(30, week).await.week_notices, 1);
        let due = self.cycle(lv).await.due.unwrap();
        let day = due - Duration::hours(12);
        assert_eq!(self.sweep(30, day).await.day_notices, 1);
        let due = self.cycle(lv).await.due.unwrap();
        let at = due + Duration::hours(1);
        assert_eq!(self.sweep(30, at).await.orders, 1);
        let c = self.cycle(lv).await;
        assert_eq!(c.reason.as_deref(), Some("idle"));
        assert!(c.order_at.is_some() && c.order_id.is_none());
        at
    }

    /// The `home.delete` items a poll by the rig's runner returns.
    async fn deletes(&self) -> Vec<Value> {
        self.r
            .work()
            .await
            .into_iter()
            .filter(|i| i["kind"] == "home.delete")
            .collect()
    }

    /// The runner's `home.delete_result` report for `order`.
    async fn result(&self, lv: &Live, order: &str, outcome: &str, code: Option<&str>) -> String {
        let mut b = json!({"kind": "home.delete_result", "order_id": order, "outcome": outcome});
        if let Some(c) = code {
            b["code"] = json!(c);
        }
        self.r.report(lv, b).await
    }

    async fn critical_rows(&self, agent: Uuid) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM audit_log WHERE action = 'agent.home_deleted'
               AND target_id = $1 AND critical",
        )
        .bind(agent.to_string())
        .fetch_one(self.r.h.pool())
        .await
        .unwrap()
    }
}

// ------------------------------------------------------------------------------------ the sweep

/// The week notice goes once however often and wherever the sweep runs: one e-mail per person who
/// administers the agent and one attention item, the due date is `max(target, now + 7 d)`, and
/// nobody else is told (SEC-206 (5)).
#[tokio::test]
async fn the_week_notice_goes_once_to_the_people_who_administer_the_agent() {
    let w = world().await;
    let lv = w.asleep("week").await;
    let t0 = w.t0(&lv).await;
    // Day 22: nothing yet.
    assert_eq!(
        w.sweep(30, t0 + Duration::days(22)).await,
        SweepReport::default()
    );
    assert!(w.items(w.owner).await.is_empty());
    // Day 23: within 7 days of the target. Two passes at once, then a third.
    let now = t0 + Duration::days(23) + Duration::hours(1);
    w.r.h.mail.clear();
    let mail = w.mail();
    let (a, b) = tokio::join!(
        aurora_api::jobs::sweep_home_retention(w.r.h.pool(), Some(&mail), 30, now),
        aurora_api::jobs::sweep_home_retention(w.r.h.pool(), Some(&mail), 30, now),
    );
    let sent: usize = [a, b]
        .into_iter()
        .filter_map(|r| r.unwrap())
        .map(|r| r.week_notices)
        .sum();
    assert_eq!(sent, 1, "one claim wins however many replicas sweep");
    assert_eq!(w.sweep(30, now).await, SweepReport::default());
    let c = w.cycle(&lv).await;
    // The target is 6 d 23 h away, so the full week is the later date.
    assert!(approx(c.due.unwrap(), now + Duration::days(7)), "{c:?}");
    assert!(c.week.is_some() && c.day.is_none() && c.order_at.is_none());
    // E-mail: the workspace's owner and the organization's administrator; not the member.
    assert_eq!(w.mails_to(), vec!["oa@x.io", "wso@x.io"]);
    let mail = &w.r.h.mail.sent()[0];
    assert!(
        mail.body.contains("hasn't been used for 23 days"),
        "{}",
        mail.body
    );
    assert!(
        mail.body
            .contains("Its memories, skills, instructions and conversations stay.")
    );
    assert!(mail.link.ends_with("?tab=computer"), "{}", mail.link);
    // The attention item: once for the owner, with Keep files; nothing for a plain member.
    let items = w.items(w.owner).await;
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0]["action"]["label"], "Keep files");
    assert_eq!(items[0]["decision"], false);
    assert!(
        items[0]["detail"]
            .as_str()
            .unwrap()
            .contains("will be removed on")
    );
    assert!(w.items(w.member).await.is_empty());
    // One best-effort audit row.
    assert_eq!(
        w.r.h
            .audit_rows("agent.home_removal_notice", Some(lv.agent))
            .await,
        1
    );
}

/// Turning retention on (or an upgrade, or shortening it) for an agent idle far past the target
/// always gives the full week; the day notice comes once and never shortens the last day.
#[tokio::test]
async fn a_long_idle_agent_gets_the_full_week_and_the_day_notice_never_shortens_it() {
    let w = world().await;
    let lv = w.asleep("long").await;
    let t0 = w.t0(&lv).await;
    let now = t0 + Duration::days(200);
    assert_eq!(w.sweep(30, now).await.week_notices, 1);
    let due = w.cycle(&lv).await.due.unwrap();
    assert!(approx(due, now + Duration::days(7)), "200 days idle: {due}");
    // Nothing happens, however often, until the last day.
    assert_eq!(
        w.sweep(30, now + Duration::days(3)).await,
        SweepReport::default()
    );
    // A day notice that is late (6 d 12 h later: 12 h left): the last day is made whole.
    let late = now + Duration::days(6) + Duration::hours(12);
    assert_eq!(w.sweep(30, late).await.day_notices, 1);
    let after = w.cycle(&lv).await;
    assert!(after.due.unwrap() >= due, "never shortened");
    assert!(
        after.due.unwrap() >= late + Duration::days(1) - Duration::seconds(2),
        "a whole last day: {:?} from {late}",
        after.due
    );
    // Once.
    assert_eq!(w.sweep(30, late).await.day_notices, 0);
    assert_eq!(
        w.r.h
            .audit_rows("agent.home_removal_notice", Some(lv.agent))
            .await,
        2
    );
    // (The item's "tomorrow" wording follows the wall clock, which this test moves past.)
    let items = w.items(w.owner).await;
    assert_eq!(items.len(), 1, "{items:?}");
}

/// Lengthened retention restarts the cycle; `0` clears it; a shortened one keeps the date already
/// promised.
#[tokio::test]
async fn lengthening_restarts_the_cycle_and_zero_clears_it() {
    let w = world().await;
    let lv = w.asleep("restart").await;
    let t0 = w.t0(&lv).await;
    let now = t0 + Duration::days(23) + Duration::hours(1);
    assert_eq!(w.sweep(30, now).await.week_notices, 1);
    assert_eq!(w.items(w.owner).await.len(), 1);
    // Lengthened to 60 days: the target moves past the due date, the cycle restarts.
    let r = w.sweep(60, now).await;
    assert_eq!((r.resets, r.week_notices), (1, 0), "{r:?}");
    let c = w.cycle(&lv).await;
    assert!(c.due.is_none() && c.week.is_none() && c.day.is_none());
    assert!(
        w.items(w.owner).await.is_empty(),
        "the item goes with the date"
    );
    // And begins again when the new target is near.
    let later = t0 + Duration::days(55);
    assert_eq!(w.sweep(60, later).await.week_notices, 1);
    // Never: the date, the stamps and the item are gone.
    let r = w.sweep(0, later).await;
    assert_eq!(r.resets, 1);
    let c = w.cycle(&lv).await;
    assert!(c.due.is_none() && c.week.is_none() && c.day.is_none() && c.order_at.is_none());
    assert!(w.items(w.owner).await.is_empty());
    // With 0, even a very late pass orders nothing.
    assert_eq!(
        w.sweep(0, t0 + Duration::days(900)).await,
        SweepReport::default()
    );
}

/// SEC-206 (1): an idle removal is ordered only with both notices out and the due date passed.
#[tokio::test]
async fn an_idle_removal_is_ordered_only_with_both_notices_and_the_due_date_passed() {
    let w = world().await;
    let lv = w.asleep("order").await;
    let t0 = w.t0(&lv).await;
    // However late the first pass is, it sends the week notice and orders nothing.
    let far = t0 + Duration::days(400);
    let r = w.sweep(30, far).await;
    assert_eq!((r.week_notices, r.orders), (1, 0), "{r:?}");
    // Both notices out, the due date not passed: no order.
    let due = w.cycle(&lv).await.due.unwrap();
    assert_eq!(w.sweep(30, due - Duration::hours(12)).await.day_notices, 1);
    let due = w.cycle(&lv).await.due.unwrap();
    assert_eq!(w.sweep(30, due - Duration::minutes(5)).await.orders, 0);
    assert!(w.cycle(&lv).await.order_at.is_none());
    // The due date passed: the order, once.
    assert_eq!(w.sweep(30, due + Duration::minutes(5)).await.orders, 1);
    assert_eq!(w.sweep(30, due + Duration::hours(2)).await.orders, 0);
    let c = w.cycle(&lv).await;
    assert_eq!(c.reason.as_deref(), Some("idle"));
    assert!(c.order_id.is_none(), "ordered, not yet claimed by a runner");
}

/// Nothing exempts an agent from the retention: a frozen one and one with an enabled schedule are
/// swept like any other (D-523 (a)).
#[tokio::test]
async fn frozen_and_scheduled_agents_are_swept_like_any_other() {
    let w = world().await;
    let frozen = w.asleep("frozen").await;
    let scheduled = w.asleep("scheduled").await;
    let (s, v) = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{}/freeze", frozen.agent),
            Some(json!({"reason": "incident 7"})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let (s, v) =
        w.r.user_call(
            Method::POST,
            &format!("/v1/agents/{}/schedules", scheduled.agent),
            Some(json!({"name": "daily", "prompt": "do it", "cron": "0 9 * * *"})),
        )
        .await;
    assert_eq!(s, 201, "{v}");
    let now = w.t0(&frozen).await + Duration::days(24);
    let r = w.sweep(30, now).await;
    assert_eq!(r.week_notices, 2, "{r:?}");
    for lv in [&frozen, &scheduled] {
        assert!(w.cycle(lv).await.week.is_some());
    }
}

/// SEC-206 (5): a personal workspace's notices go to its person alone; an instance administrator
/// is told when a freeze by an instance administrator holds the agent.
#[tokio::test]
async fn the_notice_goes_to_the_person_of_a_personal_workspace_and_to_who_may_lift_a_freeze() {
    let w = world().await;
    let lv = w.asleep("personal").await;
    sqlx::query("UPDATE workspaces SET personal = true WHERE id = $1")
        .bind(w.r.ws)
        .execute(w.r.h.pool())
        .await
        .unwrap();
    let now = w.t0(&lv).await + Duration::days(24);
    w.r.h.mail.clear();
    assert_eq!(w.sweep(30, now).await.week_notices, 1);
    assert_eq!(
        w.mails_to(),
        vec!["wso@x.io"],
        "the organization's administrator is not told about a personal workspace"
    );
    // A freeze by an instance administrator is lifted by one: they are told, too (second agent).
    let lv2 = w.asleep("frozen-by-ia").await;
    sqlx::query("UPDATE workspaces SET personal = false WHERE id = $1")
        .bind(w.r.ws)
        .execute(w.r.h.pool())
        .await
        .unwrap();
    let (s, v) = w
        .call(
            w.ia,
            Method::POST,
            &format!("/v1/admin/orgs/{}/freeze", w.r.org),
            Some(json!({"reason": "investigation"})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    w.r.h.mail.clear();
    let now = w.t0(&lv2).await + Duration::days(24);
    // `lv` was told already; `lv2` is the new one.
    assert_eq!(w.sweep(30, now).await.week_notices, 1);
    let to = w.mails_to();
    assert!(to.contains(&"ia@x.io".to_owned()), "{to:?}");
    assert!(
        !to.contains(&"m@x.io".to_owned()),
        "a member is never told: {to:?}"
    );
}

// ---------------------------------------------------------------------- wake, Keep and the start

/// A wake (the start arm reporting `running`) clears the due date, both notices and the item, and
/// so does Keep, which also counts as use; Keep is `can_use`, works on a frozen agent and answers
/// 409 once a runner holds the order.
#[tokio::test]
async fn a_wake_and_keep_each_clear_the_cycle() {
    let w = world().await;
    let lv = w.asleep("wake").await;
    let t0 = w.t0(&lv).await;
    assert_eq!(w.sweep(30, t0 + Duration::days(24)).await.week_notices, 1);
    assert_eq!(w.items(w.owner).await.len(), 1);
    // Wake: the ordinary route and start arm; `running` clears it in the same statement that
    // stamps `last_active_at`.
    let (s, v) =
        w.r.user_call(
            Method::POST,
            &format!("/v1/agents/{}/sandbox/wake", lv.agent),
            None,
        )
        .await;
    assert_eq!(s, 202, "{v}");
    let items = w.r.work().await;
    let start = items.iter().find(|i| i["kind"] == "sandbox.start").unwrap();
    let woke = Live {
        agent: lv.agent,
        conv: lv.conv,
        sb: lv.sb.clone(),
        boot: start["boot_id"].as_str().unwrap().to_owned(),
    };
    assert_eq!(
        w.r.report(
            &woke,
            json!({"kind": "sandbox.status", "state": "running", "container_ref": "c"})
        )
        .await,
        "applied"
    );
    let c = w.cycle(&lv).await;
    assert!(
        c.due.is_none() && c.week.is_none() && c.day.is_none(),
        "{c:?}"
    );
    assert!(w.items(w.owner).await.is_empty());
    assert!(w.t0(&lv).await > t0);

    // Keep: a stopped computer with a notice out.
    let (s, v) =
        w.r.user_call(
            Method::POST,
            &format!("/v1/agents/{}/sandbox/sleep", lv.agent),
            None,
        )
        .await;
    assert_eq!(s, 202, "{v}");
    let stop = w.r.work().await;
    assert!(stop.iter().any(|i| i["kind"] == "sandbox.stop"), "{stop:?}");
    w.r.report(
        &woke,
        json!({"kind": "sandbox.status", "state": "stopped", "container_ref": "c"}),
    )
    .await;
    let now = w.t0(&lv).await + Duration::days(24);
    assert_eq!(w.sweep(30, now).await.week_notices, 1);
    // Frozen: Keep still works (it starts nothing). A plain member can_use: allowed.
    let (s, v) = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{}/freeze", lv.agent),
            Some(json!({"reason": "incident"})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let (s, v) =
        w.r.user_call(
            Method::POST,
            &format!("/v1/agents/{}/sandbox/keep-files", lv.agent),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert!(v["files"]["removal_due_at"].is_null(), "{v}");
    let c = w.cycle(&lv).await;
    assert!(c.due.is_none() && c.week.is_none() && c.day.is_none());
    let kept: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT home_kept_at FROM sandboxes WHERE id = $1::uuid")
            .bind(&lv.sb)
            .fetch_one(w.r.h.pool())
            .await
            .unwrap();
    assert!(kept.is_some());
    // The idle clock restarted at Keep: a pass a day later has nothing to say.
    assert_eq!(
        w.sweep(30, Utc::now() + Duration::days(1)).await,
        SweepReport::default()
    );
    // Nothing due: unchanged, 200.
    let (s, _) =
        w.r.user_call(
            Method::POST,
            &format!("/v1/agents/{}/sandbox/keep-files", lv.agent),
            None,
        )
        .await;
    assert_eq!(s, 200);
}

/// SEC-206 (1), the wake rule: an idle order no runner has claimed is cancelled by a start that is
/// waiting, and the computer boots the old home.
#[tokio::test]
async fn a_wake_cancels_an_idle_order_nobody_has_claimed() {
    let w = world().await;
    let lv = w.asleep("cancel").await;
    w.idle_order(&lv).await;
    let home: Option<String> =
        sqlx::query_scalar("SELECT home_ref FROM sandboxes WHERE id = $1::uuid")
            .bind(&lv.sb)
            .fetch_one(w.r.h.pool())
            .await
            .unwrap();
    // A message arrives (a start demand) before any runner polled: the poll starts the computer
    // and hands out no removal.
    let (s, v) =
        w.r.user_call(
            Method::POST,
            &format!("/v1/agents/{}/sandbox/wake", lv.agent),
            None,
        )
        .await;
    assert_eq!(s, 202, "{v}");
    let items = w.r.work().await;
    assert!(
        items.iter().any(|i| i["kind"] == "sandbox.start"),
        "{items:?}"
    );
    assert!(
        items.iter().all(|i| i["kind"] != "home.delete"),
        "{items:?}"
    );
    let c = w.cycle(&lv).await;
    assert!(
        c.order_at.is_none() && c.reason.is_none() && c.order_id.is_none(),
        "{c:?}"
    );
    let after: Option<String> =
        sqlx::query_scalar("SELECT home_ref FROM sandboxes WHERE id = $1::uuid")
            .bind(&lv.sb)
            .fetch_one(w.r.h.pool())
            .await
            .unwrap();
    assert_eq!(home, after, "the old home is booted");
}

/// SEC-206 (1): while a start is waiting, an idle order is not claimed even by a runner that polls
/// first (the removal arm yields; the start arm cancels the order).
#[tokio::test]
async fn an_idle_order_is_not_claimed_while_a_start_is_waiting() {
    let w = world().await;
    let lv = w.asleep("yield").await;
    w.idle_order(&lv).await;
    // A start demand that no runner can serve now (an unknown harness is not the point here: the
    // demand is simply present): a scheduled message.
    let conv = w.r.direct(lv.agent).await;
    w.r.say(conv, "are you there").await;
    let items = w.r.work().await;
    assert!(
        items.iter().all(|i| i["kind"] != "home.delete"),
        "{items:?}"
    );
    assert!(
        items.iter().any(|i| i["kind"] == "sandbox.start"),
        "{items:?}"
    );
}

// ------------------------------------------------------------------------------- the order, claimed

/// SEC-206 (2): an order is claimed only for a computer that is down, only by a runner that
/// reports `home_delete`, and a person's order goes before a start; after it, the start gets an
/// empty home (any runner may start it).
#[tokio::test]
async fn an_order_waits_for_the_computer_to_be_down_and_for_a_runner_that_can_do_it() {
    let w = world().await;
    let (lv, turn) = running(&w.r, "requested").await;
    done(&w.r, &lv, turn).await;
    // A person orders the removal while the computer is awake: it is put to sleep first, as Sleep
    // now does, and no removal is handed out while it runs.
    let (s, v) = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{}/sandbox/delete-files", lv.agent),
            Some(json!({"confirm": "requested"})),
        )
        .await;
    assert_eq!(s, 202, "{v}");
    assert_eq!(v["files"]["removal_pending"], true);
    assert_eq!(v["files"]["removal_reason"], "requested");
    let items = w.r.work().await;
    assert!(
        items.iter().any(|i| i["kind"] == "sandbox.stop"),
        "{items:?}"
    );
    assert!(
        items.iter().all(|i| i["kind"] != "home.delete"),
        "{items:?}"
    );
    // The runner has stopped it; a message arrives (a start demand), but the order goes first.
    assert_eq!(
        w.r.report(
            &lv,
            json!({"kind": "sandbox.status", "state": "stopped", "container_ref": "c"})
        )
        .await,
        "applied"
    );
    let conv = w.r.direct(lv.agent).await;
    w.r.say(conv, "hello again").await;
    // A runner that does not report `home_delete` is handed nothing.
    let admin = w.r.h.user("admin-old@x.io", true).await;
    let (_, sess) = w.r.h.good_session(admin).await;
    let (s, _, v) =
        w.r.h
            .send(
                Method::POST,
                "/v1/admin/runners",
                &[("cookie", &cookie(&sess)), ("origin", ORIGIN)],
                Some(json!({"name": "r-old"})),
            )
            .await;
    assert_eq!(s, 201, "{v}");
    let old_tok = v["token"].as_str().unwrap().to_owned();
    let b = bearer(&old_tok);
    let (s, _, v) =
        w.r.h
            .send(
                Method::POST,
                "/v1/runner/register",
                &[("authorization", &b)],
                Some(
                    json!({"version": "0.1", "backend": "fake", "advertised_host": "runner-old",
                   "capabilities": {
                       "backend": "fake", "home_durability": "resident",
                       "resources": {"cpu": {"min": 250, "max": 4000},
                                     "memory_mib": {"min": 256, "max": 8192},
                                     "pids": {"min": 64, "max": 4096},
                                     "home_gib": {"min": 1, "max": 100}},
                       "max_sandboxes": 4, "harnesses": ["fake"],
                       "max_attachment_bytes": 1048576}}),
                ),
            )
            .await;
    assert_eq!(s, 200, "{v}");
    let old = v["replica_id"].as_str().unwrap().to_owned();
    let (s, _, v) =
        w.r.h
            .send(
                Method::POST,
                "/v1/runner/work",
                &[("authorization", &b), ("x-aurora-replica", &old)],
                Some(json!({"wait_secs": 0, "capacity": {"running": 0, "max": 4}})),
            )
            .await;
    assert_eq!(s, 200, "{v}");
    let kinds: Vec<&str> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["kind"].as_str().unwrap())
        .collect();
    assert!(
        !kinds.contains(&"home.delete"),
        "an older runner gets no removal: {kinds:?}"
    );
    // The runner that can do it is handed the order, and no start before it.
    let items = w.r.work().await;
    let kinds: Vec<&str> = items.iter().map(|i| i["kind"].as_str().unwrap()).collect();
    assert!(kinds.contains(&"home.delete"), "{kinds:?}");
    assert!(
        !kinds.contains(&"sandbox.start"),
        "the start waits: {kinds:?}"
    );
    let order = items.iter().find(|i| i["kind"] == "home.delete").unwrap();
    assert_eq!(order["sandbox_id"], lv.sb);
    assert_eq!(order["home_ref"], format!("home-{}", lv.sb));
    // Claimed once: nothing more is handed out while the claim's lease runs.
    assert!(w.deletes().await.is_empty());
    // `deleted`: the removal is recorded, then the start comes with an empty home.
    let order_id = order["order_id"].as_str().unwrap();
    assert_eq!(w.result(&lv, order_id, "deleted", None).await, "applied");
    let c = w.cycle(&lv).await;
    assert!(
        c.deleted_at.is_some() && c.order_id.is_none() && c.order_at.is_none(),
        "{c:?}"
    );
    let items = w.r.work().await;
    let start = items
        .iter()
        .find(|i| i["kind"] == "sandbox.start")
        .unwrap_or_else(|| panic!("the start follows the removal: {items:?}"));
    assert_eq!(start["spec"]["home_ref"], format!("home-{}", lv.sb));
}

/// SEC-206 (1)/(4), defence in depth: an `idle` order without both notices stamped, or while
/// retention is off, is never claimed, whatever put it there.
#[tokio::test]
async fn an_idle_order_without_both_notices_is_never_claimed() {
    let w = world().await;
    let lv = w.asleep("noclaim").await;
    // Not producible by the product: an idle order with no notice at all.
    sqlx::query(
        "UPDATE sandboxes SET home_delete_requested_at = now(), home_delete_reason = 'idle'
         WHERE id = $1::uuid",
    )
    .bind(&lv.sb)
    .execute(w.r.h.pool())
    .await
    .unwrap();
    assert!(w.deletes().await.is_empty(), "no notices, no removal");
    // And a requested order that names nobody.
    sqlx::query("UPDATE sandboxes SET home_delete_reason = 'requested' WHERE id = $1::uuid")
        .bind(&lv.sb)
        .execute(w.r.h.pool())
        .await
        .unwrap();
    assert!(
        w.deletes().await.is_empty(),
        "no administrator on record, no removal"
    );
}

/// Retention turned off after the order was placed stops the claim at once, not an hour later.
#[tokio::test]
async fn turning_retention_off_stops_an_idle_order_being_claimed() {
    let r = crate::hosted::rig_with(|c| c.hosted.home_idle_retention_days = 0).await;
    let owner = r.h.user("wso@x.io", false).await;
    r.h.member(r.org, owner, "member", "active").await;
    r.h.bind_ws(r.ws, owner, "owner").await;
    let w = W {
        owner,
        org_admin: owner,
        ia: owner,
        member: owner,
        r,
    };
    let lv = w.asleep("off").await;
    // An order that the (earlier) 30-day setting produced: the notices and the order, by hand of the
    // sweep with the old setting.
    w.idle_order(&lv).await;
    assert!(
        w.deletes().await.is_empty(),
        "the setting is 0 now: the order is not carried out"
    );
}

// ------------------------------------------------------------------------------------- the result

/// A `deleted` result, in one transaction: the critical audit row, the placement forgotten, every
/// conversation's harness session reset, parked processes lost with their watches ended, pending
/// purges done; the next start provisions afresh; the first turn of each conversation says so once.
#[tokio::test]
async fn a_removal_is_recorded_atomically_and_the_agent_is_told_once_per_conversation() {
    let w = world().await;
    let (lv, turn) = running(&w.r, "result").await;
    // A parked process with a watch, through the real arm route.
    let process = Uuid::now_v7();
    let watch = armed(&w.r, &lv, turn, process).await;
    // The harness's session of the conversation, as the supervisor reports it.
    assert_eq!(
        w.r.report(
            &lv,
            json!({"kind": "session", "conversation_id": lv.conv,
                   "session_ref": "sess-live", "epoch": 0})
        )
        .await,
        "applied"
    );
    done(&w.r, &lv, turn).await;
    // The owner's own conversation has a session, too, and is then deleted: a purge of its
    // session files is pending (the product's own path to a purge).
    let (s, v) = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{}/conversations/direct", lv.agent),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let conv2: Uuid = v["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        w.r.report(
            &lv,
            json!({"kind": "session", "conversation_id": conv2,
                   "session_ref": "sess-gone", "epoch": 0})
        )
        .await,
        "applied"
    );
    let (s, _) = w
        .call(
            w.owner,
            Method::DELETE,
            &format!("/v1/conversations/{conv2}"),
            None,
        )
        .await;
    assert_eq!(s, 204);
    let pending_purges = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM session_purges WHERE agent_id = $1 AND done_at IS NULL",
        )
        .bind(lv.agent)
        .fetch_one(w.r.h.pool())
        .await
        .unwrap()
    };
    assert_eq!(pending_purges().await, 1);
    // The computer's background watch ended the boot: parked (the stop arm's own report).
    sqlx::query(
        "UPDATE sandboxes SET state = 'stopping', stop_reason = 'idle' WHERE id = $1::uuid",
    )
    .bind(&lv.sb)
    .execute(w.r.h.pool())
    .await
    .unwrap();
    assert_eq!(
        w.r.report(
            &lv,
            json!({"kind": "sandbox.status", "state": "stopped", "container_ref": "c"})
        )
        .await,
        "applied"
    );
    let parked: String = sqlx::query_scalar("SELECT status FROM processes WHERE id = $1")
        .bind(process)
        .fetch_one(w.r.h.pool())
        .await
        .unwrap();
    assert_eq!(parked, "parked");
    // A harness session on the conversation, as the supervisor reports it.
    let epoch_before: i64 =
        sqlx::query_scalar("SELECT harness_session_epoch FROM conversations WHERE id = $1")
            .bind(lv.conv)
            .fetch_one(w.r.h.pool())
            .await
            .unwrap();
    let before: Option<String> =
        sqlx::query_scalar("SELECT harness_session_ref FROM conversations WHERE id = $1")
            .bind(lv.conv)
            .fetch_one(w.r.h.pool())
            .await
            .unwrap();
    assert_eq!(before.as_deref(), Some("sess-live"));

    w.idle_order(&lv).await;
    let items = w.deletes().await;
    assert_eq!(items.len(), 1, "{items:?}");
    let order = items[0]["order_id"].as_str().unwrap().to_owned();
    assert_eq!(w.critical_rows(lv.agent).await, 0);
    assert_eq!(w.result(&lv, &order, "deleted", None).await, "applied");

    // The critical row, with the facts of the removal.
    assert_eq!(w.critical_rows(lv.agent).await, 1);
    let meta: Value = sqlx::query_scalar(
        "SELECT metadata FROM audit_log WHERE action = 'agent.home_deleted' AND target_id = $1",
    )
    .bind(lv.agent.to_string())
    .fetch_one(w.r.h.pool())
    .await
    .unwrap();
    assert_eq!(meta["reason"], "idle");
    assert_eq!(meta["retention_days"], 30);
    assert_eq!(meta["home_ref"], format!("home-{}", lv.sb));
    assert!(
        meta["idle_since"].is_string() && meta["runner_id"].is_string(),
        "{meta}"
    );
    // Placement forgotten, order cleared.
    let placement: bool = sqlx::query_scalar(
        "SELECT home_backend IS NULL AND home_location IS NULL AND home_runner_id IS NULL
                AND runner_id IS NULL AND home_delete_order_id IS NULL
                AND home_removal_due_at IS NULL FROM sandboxes WHERE id = $1::uuid",
    )
    .bind(&lv.sb)
    .fetch_one(w.r.h.pool())
    .await
    .unwrap();
    assert!(
        placement,
        "the home's place, the runner pin and the order are forgotten"
    );
    // The session is reset, parked work is lost, purges are done.
    let (epoch, sref): (i64, Option<String>) = sqlx::query_as(
        "SELECT harness_session_epoch, harness_session_ref FROM conversations WHERE id = $1",
    )
    .bind(lv.conv)
    .fetch_one(w.r.h.pool())
    .await
    .unwrap();
    assert_eq!(epoch, epoch_before + 1);
    assert!(sref.is_none());
    let lost: String = sqlx::query_scalar("SELECT status FROM processes WHERE id = $1")
        .bind(process)
        .fetch_one(w.r.h.pool())
        .await
        .unwrap();
    assert_eq!(lost, "lost");
    let ended: String = sqlx::query_scalar("SELECT status FROM watches WHERE id = $1")
        .bind(watch)
        .fetch_one(w.r.h.pool())
        .await
        .unwrap();
    assert_eq!(ended, "lost");
    assert_eq!(pending_purges().await, 0);
    let notice: Value = sqlx::query_scalar(
        "SELECT payload FROM transcript_events WHERE conversation_id = $1 AND type = 'notice'
           AND payload->>'code' = 'watch_lost'",
    )
    .bind(lv.conv)
    .fetch_one(w.r.h.pool())
    .await
    .unwrap();
    assert_eq!(notice["reason"], "home_deleted");
    // The view: removed, with the days, until the next boot reports running.
    let v = w.view(w.member, &lv).await;
    assert!(v["files"]["removed_at"].is_string(), "{v}");
    assert_eq!(v["files"]["removed_reason"], "idle");
    // "Not used for the retention's days" (the setting, 30).
    assert_eq!(v["files"]["removed_idle_days"], 30);
    // Wake: the next start provisions afresh on any runner, and the first turn delivered in the
    // conversation says what happened, once.
    let conv2 = w.r.direct(lv.agent).await;
    assert_eq!(conv2, lv.conv, "the direct conversation is the same one");
    w.r.say(lv.conv, "after the removal").await;
    let items = w.r.work().await;
    let start = items.iter().find(|i| i["kind"] == "sandbox.start").unwrap();
    assert_eq!(start["spec"]["home_ref"], format!("home-{}", lv.sb));
    let woke = Live {
        agent: lv.agent,
        conv: lv.conv,
        sb: lv.sb.clone(),
        boot: start["boot_id"].as_str().unwrap().to_owned(),
    };
    w.boot_to_ready(&woke, start).await;
    // The boot after a removal starts with no files again, unlike the agent's earlier second one.
    let first_boot: bool =
        sqlx::query_scalar("SELECT first_boot FROM sandbox_starts WHERE boot_id = $1::uuid")
            .bind(&woke.boot)
            .fetch_one(w.r.h.pool())
            .await
            .unwrap();
    assert!(first_boot);
    let deliver = w.r.deliver().await;
    let notices = deliver["input"]["notices"].as_array().unwrap();
    let removed: Vec<&Value> = notices
        .iter()
        .filter(|n| {
            n.as_str()
                .is_some_and(|t| t.contains("computer's files were removed"))
        })
        .collect();
    assert_eq!(removed.len(), 1, "{notices:?}");
    let line = removed[0].as_str().unwrap();
    assert!(line.contains("hadn't been used for 30 days"), "{line}");
    assert!(
        line.contains("Your memories, skills and instructions are unchanged"),
        "{line}"
    );
    for internal in ["FIX-", "D-5", "C-1", "SEC-", "docs/"] {
        assert!(!line.contains(internal), "{line}");
    }
    // Once: the next turn of the conversation says nothing of it.
    let turn2: Uuid = deliver["turn_id"].as_str().unwrap().parse().unwrap();
    w.r.report(&woke, json!({"kind": "turn.started", "turn_id": turn2}))
        .await;
    done(&w.r, &woke, turn2).await;
    w.r.say(lv.conv, "and again").await;
    let again = w.r.deliver().await;
    assert!(
        again["input"]["notices"].as_array().is_none_or(|n| n
            .iter()
            .all(|t| !t.as_str().unwrap_or("").contains("files were removed"))),
        "{again}"
    );
}

impl W {
    /// The rest of a boot after its `sandbox.start`: running, channel, ready and home sync (as
    /// `Rig::boot_agent_with` does it for the first boot).
    async fn boot_to_ready(&self, lv: &Live, start: &Value) {
        use base64::Engine as _;
        let raw = start["spec"]["boot_secret"].as_str().unwrap();
        let doc: Value = serde_json::from_slice(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(raw)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            self.r
                .report(
                    lv,
                    json!({"kind": "sandbox.status", "state": "running", "container_ref": "c"})
                )
                .await,
            "applied"
        );
        let (s, _) = self
            .r
            .runner(
                Some(self.r.rep),
                "/v1/runner/channel/claim",
                json!({"bootstrap_token": doc["bootstrap_token"]}),
            )
            .await;
        assert_eq!(s, 200);
        let (s, _) = self
            .r
            .runner(
                Some(self.r.rep),
                "/v1/runner/channel/hold",
                json!({"sandbox_id": lv.sb, "boot_id": lv.boot}),
            )
            .await;
        assert_eq!(s, 200);
        self.r
            .report(
                lv,
                json!({"kind": "supervisor.ready", "version": "0.1",
                       "harness": {"id": "fake", "capabilities": ["steer", "resume"]}}),
            )
            .await;
        let items = self.r.work().await;
        let last = items
            .iter()
            .rfind(|i| i["kind"] == "home.sync")
            .expect("home sync");
        let generation = last["generation"].as_u64().unwrap();
        assert_eq!(
            self.r
                .report(lv, json!({"kind": "home.synced", "generation": generation}))
                .await,
            "applied"
        );
    }
}

/// SEC-206 (6): the audit row is written in the same transaction as the bookkeeping and fails
/// closed: when it cannot be written nothing changes and the report is not acknowledged; once it
/// can, the same report lands.
#[tokio::test]
async fn the_removal_fails_closed_when_the_audit_row_cannot_be_written() {
    let w = world().await;
    let lv = w.asleep("closed").await;
    let (conv_epoch,): (i64,) =
        sqlx::query_as("SELECT harness_session_epoch FROM conversations WHERE id = $1")
            .bind(lv.conv)
            .fetch_one(w.r.h.pool())
            .await
            .unwrap();
    w.idle_order(&lv).await;
    let order = w.deletes().await[0]["order_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // The database refuses every critical audit row.
    sqlx::query(
        "CREATE FUNCTION audit_critical_fail() RETURNS trigger AS $$ BEGIN \
         RAISE EXCEPTION 'audit down'; END $$ LANGUAGE plpgsql",
    )
    .execute(w.r.h.pool())
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER audit_critical_fail BEFORE INSERT ON audit_log FOR EACH ROW \
         WHEN (NEW.critical) EXECUTE FUNCTION audit_critical_fail()",
    )
    .execute(w.r.h.pool())
    .await
    .unwrap();
    let before = w.cycle(&lv).await;
    let (s, v) =
        w.r.runner(
            Some(w.r.rep),
            "/v1/runner/reports",
            json!({"reports": [{"report_id": Uuid::now_v7(), "sandbox_id": lv.sb,
                "boot_id": lv.boot, "kind": "home.delete_result",
                "order_id": order, "outcome": "deleted"}]}),
        )
        .await;
    assert_eq!((s, code(&v)), (503, "audit_unavailable"), "{v}");
    // Nothing changed: the order is still claimed, the home still on record, nothing reset.
    let after = w.cycle(&lv).await;
    assert!(after.deleted_at.is_none(), "{after:?}");
    assert_eq!(
        after.order_id,
        Some(order.parse().unwrap()),
        "{before:?} {after:?}"
    );
    let backend: Option<String> =
        sqlx::query_scalar("SELECT home_backend FROM sandboxes WHERE id = $1::uuid")
            .bind(&lv.sb)
            .fetch_one(w.r.h.pool())
            .await
            .unwrap();
    assert!(backend.is_some());
    let epoch: i64 =
        sqlx::query_scalar("SELECT harness_session_epoch FROM conversations WHERE id = $1")
            .bind(lv.conv)
            .fetch_one(w.r.h.pool())
            .await
            .unwrap();
    assert_eq!(epoch, conv_epoch);
    // The database is back: the same report (the runner sends it again) lands.
    sqlx::query("DROP TRIGGER audit_critical_fail ON audit_log")
        .execute(w.r.h.pool())
        .await
        .unwrap();
    assert_eq!(w.result(&lv, &order, "deleted", None).await, "applied");
    assert_eq!(w.critical_rows(lv.agent).await, 1);
    assert!(w.cycle(&lv).await.deleted_at.is_some());
}

/// A result for another order, or from a runner that does not hold the claim, changes nothing.
#[tokio::test]
async fn a_result_for_another_order_or_another_runner_is_ignored() {
    let w = world().await;
    let lv = w.asleep("stale").await;
    w.idle_order(&lv).await;
    let order = w.deletes().await[0]["order_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Another order id: fenced.
    assert_eq!(
        w.result(&lv, &Uuid::now_v7().to_string(), "deleted", None)
            .await,
        "fenced"
    );
    assert!(w.cycle(&lv).await.deleted_at.is_none());
    assert_eq!(w.critical_rows(lv.agent).await, 0);
    // Another runner (its own token): fenced, too.
    let admin = w.r.h.user("admin2@x.io", true).await;
    let (_, sess) = w.r.h.good_session(admin).await;
    let (s, _, v) =
        w.r.h
            .send(
                Method::POST,
                "/v1/admin/runners",
                &[("cookie", &cookie(&sess)), ("origin", ORIGIN)],
                Some(json!({"name": "r2"})),
            )
            .await;
    assert_eq!(s, 201, "{v}");
    let tok = v["token"].as_str().unwrap().to_owned();
    let b = bearer(&tok);
    let (s, _, reg) =
        w.r.h
            .send(
                Method::POST,
                "/v1/runner/register",
                &[("authorization", &b)],
                Some(
                    json!({"version": "0.1", "backend": "fake", "advertised_host": "r2",
                        "capabilities": {
                            "backend": "fake", "home_durability": "resident",
                            "resources": {"cpu": {"min": 250, "max": 4000},
                                          "memory_mib": {"min": 256, "max": 8192},
                                          "pids": {"min": 64, "max": 4096},
                                          "home_gib": {"min": 1, "max": 100}},
                            "max_sandboxes": 4, "harnesses": ["fake"],
                            "max_attachment_bytes": 1048576, "home_delete": true}}),
                ),
            )
            .await;
    assert_eq!(s, 200, "{reg}");
    let replica = reg["replica_id"].as_str().unwrap().to_owned();
    let (_, _, v) =
        w.r.h
            .send(
                Method::POST,
                "/v1/runner/reports",
                &[("authorization", &b), ("x-aurora-replica", &replica)],
                Some(
                    json!({"reports": [{"report_id": Uuid::now_v7(), "sandbox_id": lv.sb,
                "boot_id": lv.boot, "kind": "home.delete_result",
                "order_id": order, "outcome": "deleted"}]}),
                ),
            )
            .await;
    assert_ne!(v["results"][0]["status"], "applied", "{v}");
    assert!(w.cycle(&lv).await.deleted_at.is_none());
    assert_eq!(w.critical_rows(lv.agent).await, 0);
    // The holder's own report lands.
    assert_eq!(w.result(&lv, &order, "deleted", None).await, "applied");
}

/// `pending` keeps the order and releases the claim; a refusal other than `container_present` is
/// recorded at once and the administrators see its code; `container_present` is retried, at most
/// five times, then recorded.
#[tokio::test]
async fn refusals_are_recorded_and_pending_keeps_the_order() {
    let w = world().await;
    let lv = w.asleep("refused").await;
    w.idle_order(&lv).await;
    let order = w.deletes().await[0]["order_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Pending: the delete may already have been issued, so the CLAIM stays (the order id is
    // kept): only the lease is released and the retry time set. It is not handed out again before
    // its retry time, and a wake cannot cancel it as an unclaimed order.
    assert_eq!(w.result(&lv, &order, "pending", None).await, "applied");
    let c = w.cycle(&lv).await;
    assert!(
        c.order_at.is_some() && c.order_id.is_some() && c.deleted_at.is_none(),
        "{c:?}"
    );
    assert!(w.deletes().await.is_empty(), "retried after a pause");
    let (s, v) =
        w.r.user_call(
            Method::POST,
            &format!("/v1/agents/{}/sandbox/wake", lv.agent),
            None,
        )
        .await;
    assert_eq!(s, 202, "{v}");
    let kinds: Vec<String> =
        w.r.work()
            .await
            .iter()
            .map(|i| i["kind"].as_str().unwrap().to_owned())
            .collect();
    assert!(
        !kinds.iter().any(|k| k == "sandbox.start"),
        "a claimed order holds the start: {kinds:?}"
    );
    assert!(
        w.cycle(&lv).await.order_id.is_some(),
        "the wake did not cancel the claim"
    );
    // The wake's demand window passes.
    sqlx::query("UPDATE sandboxes SET terminal_wake_at = NULL WHERE id = $1::uuid")
        .bind(&lv.sb)
        .execute(w.r.h.pool())
        .await
        .unwrap();
    // `container_present` five times: retried, then recorded. (The pause is the retry time.)
    for round in 1..=5 {
        sqlx::query(
            "UPDATE sandboxes SET home_delete_retry_at = now() - interval '1 second'
             WHERE id = $1::uuid",
        )
        .bind(&lv.sb)
        .execute(w.r.h.pool())
        .await
        .unwrap();
        let items = w.deletes().await;
        assert_eq!(items.len(), 1, "round {round}: handed out again");
        let order = items[0]["order_id"].as_str().unwrap().to_owned();
        assert_eq!(
            w.result(&lv, &order, "refused", Some("container_present"))
                .await,
            "applied"
        );
        let c = w.cycle(&lv).await;
        if round < 5 {
            assert!(
                c.failed.is_none() && c.order_at.is_some(),
                "round {round}: {c:?}"
            );
        } else {
            assert_eq!(c.failed.as_deref(), Some("container_present"), "{c:?}");
            assert!(c.order_at.is_none(), "the order is over");
        }
    }
    // The failure is for administrators; a plain member does not see its code.
    let admin = w.view(w.owner, &lv).await;
    assert_eq!(
        admin["files"]["removal_failed"], "container_present",
        "{admin}"
    );
    let member = w.view(w.member, &lv).await;
    assert!(member["files"]["removal_failed"].is_null(), "{member}");
    // A refused idle order is not retried by the sweep until the next wake or Keep.
    let at = w.t0(&lv).await + Duration::days(400);
    assert_eq!(w.sweep(30, at).await, SweepReport::default());
    // A label mismatch ends the order at once.
    let lv2 = w.asleep("mismatch").await;
    w.idle_order(&lv2).await;
    let order = w.deletes().await[0]["order_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        w.result(&lv2, &order, "refused", Some("label_mismatch"))
            .await,
        "applied"
    );
    assert_eq!(
        w.cycle(&lv2).await.failed.as_deref(),
        Some("label_mismatch")
    );
    assert!(w.deletes().await.is_empty());
}

// -------------------------------------------------------------------------------------- the routes

/// Keep is `can_use`: another workspace's person and a non-hosted agent are refused; a removal in
/// progress answers 409.
#[tokio::test]
async fn keep_files_refuses_what_it_should() {
    let w = world().await;
    let lv = w.asleep("keeper").await;
    let uri = format!("/v1/agents/{}/sandbox/keep-files", lv.agent);
    // An outsider (an org member with no access to the workspace): not found.
    let out = w.r.h.user("out@x.io", false).await;
    w.r.h.member(w.r.org, out, "member", "active").await;
    let (s, v) = w.call(out, Method::POST, &uri, None).await;
    assert!(matches!(s, 403 | 404), "{s} {v}");
    // Not hosted.
    let byo = w.r.h.byo_agent(w.r.org, w.r.ws, "byo-keep", "Byo").await;
    let (s, v) =
        w.r.user_call(
            Method::POST,
            &format!("/v1/agents/{byo}/sandbox/keep-files"),
            None,
        )
        .await;
    assert_eq!((s, code(&v)), (409, "not_hosted"), "{v}");
    // A claimed order: too late.
    w.idle_order(&lv).await;
    assert_eq!(w.deletes().await.len(), 1);
    let (s, v) = w.r.user_call(Method::POST, &uri, None).await;
    assert_eq!((s, code(&v)), (409, "files_removal_in_progress"), "{v}");
    assert!(w.cycle(&lv).await.order_id.is_some(), "the claim stands");
}

/// Delete files now is `can_administer`, asks for the agent's handle, refuses busy work, a frozen
/// agent and a computer with no files; the removal itself writes the critical row.
#[tokio::test]
async fn delete_files_checks_who_asks_what_is_typed_and_the_state_of_the_agent() {
    let w = world().await;
    let lv = w.asleep("doomed").await;
    let uri = format!("/v1/agents/{}/sandbox/delete-files", lv.agent);
    let confirm = |c: &str| Some(json!({ "confirm": c }));
    // A plain member (can_use) is not an administrator.
    let (s, v) = w
        .call(w.member, Method::POST, &uri, confirm("doomed"))
        .await;
    assert!(matches!(s, 403 | 404), "{s} {v}");
    // The handle must be typed.
    let (s, v) = w.call(w.owner, Method::POST, &uri, confirm("nope")).await;
    assert_eq!((s, code(&v)), (422, "confirmation_mismatch"), "{v}");
    assert!(w.cycle(&lv).await.order_at.is_none());
    // An organization administrator who cannot use the workspace may, as can_administer.
    let (s, v) = w
        .call(w.org_admin, Method::POST, &uri, confirm("doomed"))
        .await;
    assert_eq!(s, 202, "{v}");
    let c = w.cycle(&lv).await;
    assert_eq!(c.reason.as_deref(), Some("requested"));
    // The runner carries it out; the row says who asked, and the audit row names them.
    let items = w.deletes().await;
    assert_eq!(items.len(), 1, "{items:?}");
    let order = items[0]["order_id"].as_str().unwrap().to_owned();
    assert_eq!(w.result(&lv, &order, "deleted", None).await, "applied");
    let meta: Value = sqlx::query_scalar(
        "SELECT metadata FROM audit_log WHERE action = 'agent.home_deleted' AND target_id = $1",
    )
    .bind(lv.agent.to_string())
    .fetch_one(w.r.h.pool())
    .await
    .unwrap();
    assert_eq!(meta["reason"], "requested");
    assert_eq!(meta["requested_by"], w.org_admin.to_string());
    let v = w.view(w.member, &lv).await;
    assert_eq!(v["files"]["removed_reason"], "requested", "{v}");
    assert!(v["files"]["removed_by"].is_string());
    // No files any more: 409 no_files.
    let (s, v) = w.call(w.owner, Method::POST, &uri, confirm("doomed")).await;
    assert_eq!((s, code(&v)), (409, "no_files"), "{v}");
    w.r.h
        .wait_audit_rows("agent.home_delete_requested", Some(lv.agent), 1)
        .await;
}

#[tokio::test]
async fn delete_files_refuses_busy_frozen_and_external_agents() {
    let w = world().await;
    // Busy: a turn is running.
    let (lv, _turn) = running(&w.r, "busy").await;
    let uri = format!("/v1/agents/{}/sandbox/delete-files", lv.agent);
    let (s, v) = w
        .call(
            w.owner,
            Method::POST,
            &uri,
            Some(json!({"confirm": "busy"})),
        )
        .await;
    assert_eq!((s, code(&v)), (409, "sandbox_busy"), "{v}");
    assert_eq!(v["error"]["details"]["reasons"], json!(["turn"]), "{v}");
    assert!(w.cycle(&lv).await.order_at.is_none(), "nothing was written");
    // Frozen: the files are evidence.
    let cold = w.asleep("evidence").await;
    let (s, v) = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{}/freeze", cold.agent),
            Some(json!({"reason": "incident"})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{}/sandbox/delete-files", cold.agent),
            Some(json!({"confirm": "evidence"})),
        )
        .await;
    assert_eq!((s, code(&v)), (423, "frozen"), "{v}");
    assert!(w.cycle(&cold).await.order_at.is_none());
    // Not hosted.
    let byo = w.r.h.byo_agent(w.r.org, w.r.ws, "byo-del", "Byo").await;
    let (s, v) = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{byo}/sandbox/delete-files"),
            Some(json!({"confirm": "byo-del"})),
        )
        .await;
    assert_eq!((s, code(&v)), (409, "not_hosted"), "{v}");
    // A hosted agent whose computer never ran has no files.
    let fresh = w.r.agent("never-ran", false).await;
    let (s, v) = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{fresh}/sandbox/delete-files"),
            Some(json!({"confirm": "never-ran"})),
        )
        .await;
    assert_eq!((s, code(&v)), (409, "no_files"), "{v}");
}

/// A person's order on a frozen agent (frozen after the order was placed) is not carried out.
#[tokio::test]
async fn a_requested_order_is_not_carried_out_for_an_agent_frozen_since() {
    let w = world().await;
    let lv = w.asleep("late-freeze").await;
    let (s, v) = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{}/sandbox/delete-files", lv.agent),
            Some(json!({"confirm": "late-freeze"})),
        )
        .await;
    assert_eq!(s, 202, "{v}");
    let (s, v) = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{}/freeze", lv.agent),
            Some(json!({"reason": "incident"})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert!(w.deletes().await.is_empty(), "frozen files are evidence");
}

/// `SandboxView.files`: what is due for people who use the agent, and the failure only for those
/// who administer it.
#[tokio::test]
async fn the_view_shows_the_due_date_to_everyone_who_uses_the_agent() {
    let w = world().await;
    let lv = w.asleep("view").await;
    let v = w.view(w.member, &lv).await;
    assert_eq!(v["files"]["retention_days"], 30, "{v}");
    assert!(v["files"]["removal_due_at"].is_null());
    assert_eq!(v["files"]["removal_pending"], false);
    let now = w.t0(&lv).await + Duration::days(24);
    assert_eq!(w.sweep(30, now).await.week_notices, 1);
    let v = w.view(w.member, &lv).await;
    assert!(v["files"]["removal_due_at"].is_string(), "{v}");
    assert_eq!(v["files"]["removal_reason"], "idle");
}

// ------------------------------------------------------------- the statements guard on their own

/// SEC-206 (1): the statement that orders an idle removal refuses without both notices and the due
/// date passed, whoever calls it (the sweep's own flow is the first layer, this the last).
#[tokio::test]
async fn the_order_statement_itself_refuses_without_both_notices_and_the_due_date() {
    use aurora_db::repo::home_retention as repo;
    let w = world().await;
    let lv = w.asleep("statement").await;
    let sb: Uuid = lv.sb.parse().unwrap();
    let pool = w.r.h.pool();
    let far = w.t0(&lv).await + Duration::days(900);
    assert!(
        !repo::order_idle_removal(pool, sb, far).await.unwrap(),
        "no notice at all"
    );
    assert!(
        repo::claim_week_notice(pool, sb, far, far + Duration::days(7))
            .await
            .unwrap()
    );
    assert!(
        !repo::order_idle_removal(pool, sb, far + Duration::days(8))
            .await
            .unwrap(),
        "no day notice"
    );
    assert!(
        repo::claim_day_notice(pool, sb, far + Duration::days(6), far + Duration::days(7))
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        !repo::order_idle_removal(pool, sb, far + Duration::days(1))
            .await
            .unwrap(),
        "not yet due"
    );
    assert!(
        repo::order_idle_removal(pool, sb, far + Duration::days(8))
            .await
            .unwrap()
    );
}

/// SEC-206 (2): a requested order on a computer that is still `running` is not claimable: only a
/// `stopped` or `failed` computer is.
#[tokio::test]
async fn a_running_computer_is_never_claimable_for_a_removal() {
    let w = world().await;
    let (lv, turn) = running(&w.r, "awake").await;
    done(&w.r, &lv, turn).await;
    let (s, v) = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{}/sandbox/delete-files", lv.agent),
            Some(json!({"confirm": "awake"})),
        )
        .await;
    assert_eq!(s, 202, "{v}");
    assert_eq!(
        w.cycle(&lv).await.state,
        "running",
        "no poll has stopped it yet"
    );
    let rid: Uuid = sqlx::query_scalar("SELECT id FROM runners")
        .fetch_one(w.r.h.pool())
        .await
        .unwrap();
    let mut conn = w.r.h.pool().acquire().await.unwrap();
    let claims =
        aurora_db::repo::home_retention::claim_deletes(&mut conn, rid, 180.0, true, 60.0, 4)
            .await
            .unwrap();
    assert!(claims.is_empty(), "{claims:?}");
}

// ------------------------------------------------------------------ the Opus review's fixes

/// S1: a computer that ran for a long time is not idle for that time. The idle clock starts when
/// the computer last ran, not when it last started. (The one hand-set clock here: a computer that
/// started 35 days before it stopped; the repo has no clock seam.)
#[tokio::test]
async fn a_computer_that_ran_for_weeks_is_idle_from_when_it_stopped() {
    let w = world().await;
    let (lv, turn) = running(&w.r, "long-run").await;
    done(&w.r, &lv, turn).await;
    sqlx::query(
        "UPDATE sandboxes SET last_active_at = now() - interval '35 days',
             last_engaged_at = now() - interval '35 days' WHERE id = $1::uuid",
    )
    .bind(&lv.sb)
    .execute(w.r.h.pool())
    .await
    .unwrap();
    w.sleep(&lv).await;
    // Just stopped: a pass an hour later has nothing to say (the old clock said 35 days idle).
    let r = w.sweep(30, Utc::now() + Duration::hours(1)).await;
    assert_eq!(r, SweepReport::default(), "{r:?}");
    assert!(w.cycle(&lv).await.week.is_none());
    // 23 days after it stopped the week notice comes.
    assert_eq!(
        w.sweep(30, Utc::now() + Duration::days(23))
            .await
            .week_notices,
        1
    );
}

/// S2: a removal ordered in a personal workspace by someone other than the person tells the
/// person, by e-mail.
#[tokio::test]
async fn the_person_of_a_personal_workspace_is_told_when_an_administrator_deletes_their_files() {
    let w = world().await;
    let lv = w.asleep("told").await;
    sqlx::query("UPDATE workspaces SET personal = true WHERE id = $1")
        .bind(w.r.ws)
        .execute(w.r.h.pool())
        .await
        .unwrap();
    w.r.h.mail.clear();
    let (s, v) = w
        .call(
            w.org_admin,
            Method::POST,
            &format!("/v1/agents/{}/sandbox/delete-files", lv.agent),
            Some(json!({"confirm": "told"})),
        )
        .await;
    assert_eq!(s, 202, "{v}");
    let mails = w.r.h.mail.sent();
    assert_eq!(mails.len(), 1, "{mails:?}");
    assert_eq!(mails[0].to, "wso@x.io");
    assert!(
        mails[0].subject.contains("asked to delete the files"),
        "{}",
        mails[0].subject
    );
    // The person's own order tells nobody.
    w.r.h.mail.clear();
    let (s, _) = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{}/sandbox/delete-files", lv.agent),
            Some(json!({"confirm": "told"})),
        )
        .await;
    assert_eq!(s, 202);
    assert!(w.r.h.mail.sent().is_empty());
}

/// S3: an administrator who cannot use the workspace gets state and files back, nothing of the
/// machinery D-477 keeps from them.
#[tokio::test]
async fn delete_files_shows_an_administrator_who_cannot_use_the_agent_only_state_and_files() {
    let w = world().await;
    let lv = w.asleep("reduced").await;
    let (s, v) = w
        .call(
            w.org_admin,
            Method::POST,
            &format!("/v1/agents/{}/sandbox/delete-files", lv.agent),
            Some(json!({"confirm": "reduced"})),
        )
        .await;
    assert_eq!(s, 202, "{v}");
    assert_eq!(v["files"]["removal_pending"], true, "{v}");
    assert!(v["start_log"].as_array().unwrap().is_empty(), "{v}");
    assert!(v["processes"].as_array().unwrap().is_empty());
    assert!(v["ports"].as_array().unwrap().is_empty());
    assert!(v["keep_awake_reasons"].as_array().unwrap().is_empty());
    assert!(v["boot_id"].is_null() && v["start_attempt"].is_null() && v["started_at"].is_null());
    // A person who can use the agent still gets the whole view.
    let full = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{}/sandbox/delete-files", lv.agent),
            Some(json!({"confirm": "reduced"})),
        )
        .await;
    assert_eq!(full.0, 202);
    assert!(
        full.1["boot_id"].is_string() && full.1["start_attempt"].is_object(),
        "{}",
        full.1
    );
}

/// S4: a person's order can't be undone by Keep, but an administrator can withdraw it until a runner
/// holds it; and it never holds a start when no connected runner could carry it out.
#[tokio::test]
async fn a_requested_order_is_withdrawn_by_an_administrator_until_it_is_claimed() {
    let w = world().await;
    let lv = w.asleep("withdraw").await;
    let del = format!("/v1/agents/{}/sandbox/delete-files", lv.agent);
    let keep = format!("/v1/agents/{}/sandbox/keep-files", lv.agent);
    // Nothing to withdraw: 200, unchanged.
    let (s, v) = w.call(w.owner, Method::DELETE, &del, None).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = w
        .call(
            w.owner,
            Method::POST,
            &del,
            Some(json!({"confirm": "withdraw"})),
        )
        .await;
    assert_eq!(s, 202, "{v}");
    // Keep does not cancel a person's order.
    let (s, v) = w.r.user_call(Method::POST, &keep, None).await;
    assert_eq!((s, code(&v)), (409, "files_removal_in_progress"), "{v}");
    assert_eq!(w.cycle(&lv).await.reason.as_deref(), Some("requested"));
    // A plain member cannot withdraw; an administrator can.
    let (s, _) = w.call(w.member, Method::DELETE, &del, None).await;
    assert!(matches!(s, 403 | 404), "{s}");
    let (s, v) = w.call(w.owner, Method::DELETE, &del, None).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["files"]["removal_pending"], false, "{v}");
    let c = w.cycle(&lv).await;
    assert!(c.order_at.is_none() && c.reason.is_none(), "{c:?}");
    // Order again; a runner claims it: too late to withdraw.
    let (s, _) = w
        .call(
            w.owner,
            Method::POST,
            &del,
            Some(json!({"confirm": "withdraw"})),
        )
        .await;
    assert_eq!(s, 202);
    assert_eq!(w.deletes().await.len(), 1);
    let (s, v) = w.call(w.owner, Method::DELETE, &del, None).await;
    assert_eq!((s, code(&v)), (409, "files_removal_in_progress"), "{v}");
}

#[tokio::test]
async fn a_requested_order_does_not_hold_a_start_when_no_connected_runner_can_carry_it_out() {
    let w = world().await;
    let lv = w.asleep("upgrade-order").await;
    let (s, v) = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{}/sandbox/delete-files", lv.agent),
            Some(json!({"confirm": "upgrade-order"})),
        )
        .await;
    assert_eq!(s, 202, "{v}");
    // The API was upgraded before the runners: the runner does not report `home_delete`.
    sqlx::query("UPDATE runners SET capabilities = capabilities - 'home_delete'")
        .execute(w.r.h.pool())
        .await
        .unwrap();
    let conv = w.r.direct(lv.agent).await;
    w.r.say(conv, "hello?").await;
    let items = w.r.work().await;
    assert!(
        items.iter().any(|i| i["kind"] == "sandbox.start"),
        "the agent can start: {items:?}"
    );
}

/// S5: parked approvals that end with the removal get their notice.
#[tokio::test]
async fn parked_approvals_end_with_a_notice_when_the_files_are_removed() {
    let w = world().await;
    let lv = w.asleep("parked").await;
    let gw = Uuid::now_v7();
    sqlx::query("INSERT INTO gateway_instances (id, hostname, version, started_at, last_seen_at) VALUES ($1,'h','0',now(),now())")
        .bind(gw)
        .execute(w.r.h.pool())
        .await
        .unwrap();
    let approval = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO approvals (id, org_id, workspace_id, agent_id, conversation_id,
            gateway_instance_id, method, host, path, summary, status, deadline, parked,
            fp_salt, fingerprint)
         VALUES ($1,$2,$3,$4,$5,$6,'POST','api.example.com','/items',
            jsonb_build_object('title','t','fields','[]'::jsonb,'source','generic'),
            'pending', now() + interval '1 day', true, '\x0102'::bytea, '\x0304'::bytea)",
    )
    .bind(approval)
    .bind(w.r.org)
    .bind(w.r.ws)
    .bind(lv.agent)
    .bind(lv.conv)
    .bind(gw)
    .execute(w.r.h.pool())
    .await
    .unwrap();
    w.idle_order(&lv).await;
    let order = w.deletes().await[0]["order_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(w.result(&lv, &order, "deleted", None).await, "applied");
    let status: String = sqlx::query_scalar("SELECT status FROM approvals WHERE id = $1")
        .bind(approval)
        .fetch_one(w.r.h.pool())
        .await
        .unwrap();
    assert_eq!(status, "abandoned");
    let notice: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM transcript_events WHERE conversation_id = $1
           AND payload->>'code' = 'approval_abandoned'",
    )
    .bind(lv.conv)
    .fetch_one(w.r.h.pool())
    .await
    .unwrap();
    assert_eq!(notice, 1, "the conversation is told");
}

/// Nit: an idle order a runner already holds is "in progress", not "no files".
#[tokio::test]
async fn delete_files_on_a_claimed_idle_order_says_it_is_in_progress() {
    let w = world().await;
    let lv = w.asleep("busy-order").await;
    w.idle_order(&lv).await;
    assert_eq!(w.deletes().await.len(), 1);
    let (s, v) = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{}/sandbox/delete-files", lv.agent),
            Some(json!({"confirm": "busy-order"})),
        )
        .await;
    assert_eq!((s, code(&v)), (409, "files_removal_in_progress"), "{v}");
}

// ------------------------------------------------------------ the second review's fixes

/// N1: a claim that was handed out once is always finished: after `pending` (the delete may have
/// run), turning retention off must not leave the order stuck; the re-claim ends `deleted` with its
/// audit row.
#[tokio::test]
async fn a_pending_idle_order_is_finished_even_when_retention_is_turned_off() {
    let w = world().await;
    let lv = w.asleep("n1-idle").await;
    w.idle_order(&lv).await;
    let order = w.deletes().await[0]["order_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(w.result(&lv, &order, "pending", None).await, "applied");
    // An administrator turns retention off (the claim stays, the sweep clears nothing claimed).
    // (The live settings cell the settings write swaps; this harness has no settings source.)
    let mut cfg = (*w.r.h.state.ops()).clone();
    cfg.hosted.home_idle_retention_days = 0;
    w.r.h.state.ops_live.store(std::sync::Arc::new(cfg));
    assert_eq!(w.view(w.member, &lv).await["files"]["retention_days"], 0);
    sqlx::query("UPDATE sandboxes SET home_delete_retry_at = now() - interval '1 second'")
        .execute(w.r.h.pool())
        .await
        .unwrap();
    let again = w.deletes().await;
    assert_eq!(again.len(), 1, "re-claimed although retention is off");
    let order = again[0]["order_id"].as_str().unwrap().to_owned();
    assert_eq!(w.result(&lv, &order, "deleted", None).await, "applied");
    assert_eq!(w.critical_rows(lv.agent).await, 1);
}

/// N1: the same for a person's order and a freeze that came after the `pending`.
#[tokio::test]
async fn a_pending_requested_order_is_finished_even_when_the_agent_is_frozen() {
    let w = world().await;
    let lv = w.asleep("n1-req").await;
    let (s, v) = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{}/sandbox/delete-files", lv.agent),
            Some(json!({"confirm": "n1-req"})),
        )
        .await;
    assert_eq!(s, 202, "{v}");
    let order = w.deletes().await[0]["order_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(w.result(&lv, &order, "pending", None).await, "applied");
    let (s, v) = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{}/freeze", lv.agent),
            Some(json!({"reason": "incident"})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    sqlx::query("UPDATE sandboxes SET home_delete_retry_at = now() - interval '1 second'")
        .execute(w.r.h.pool())
        .await
        .unwrap();
    let again = w.deletes().await;
    assert_eq!(again.len(), 1, "re-claimed although frozen");
    let order = again[0]["order_id"].as_str().unwrap().to_owned();
    assert_eq!(w.result(&lv, &order, "deleted", None).await, "applied");
    assert_eq!(w.critical_rows(lv.agent).await, 1);
}

/// Nit: the personal-workspace e-mail follows `approvals.email_notifications`.
#[tokio::test]
async fn the_personal_workspace_notice_respects_the_email_switch() {
    let r = crate::hosted::rig_with(|c| c.approvals.email_notifications = false).await;
    let owner = r.h.user("wso@x.io", false).await;
    let admin = r.h.user("oa@x.io", false).await;
    r.h.member(r.org, owner, "member", "active").await;
    r.h.bind_ws(r.ws, owner, "owner").await;
    r.h.member(r.org, admin, "admin", "active").await;
    let member: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email = 'm@x.io'")
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    let w = W {
        r,
        owner,
        org_admin: admin,
        ia: owner,
        member,
    };
    let lv = w.asleep("quiet").await;
    sqlx::query("UPDATE workspaces SET personal = true WHERE id = $1")
        .bind(w.r.ws)
        .execute(w.r.h.pool())
        .await
        .unwrap();
    w.r.h.mail.clear();
    let (s, v) = w
        .call(
            w.org_admin,
            Method::POST,
            &format!("/v1/agents/{}/sandbox/delete-files", lv.agent),
            Some(json!({"confirm": "quiet"})),
        )
        .await;
    assert_eq!(s, 202, "{v}");
    assert!(w.r.h.mail.sent().is_empty());
}

/// Nit: a person's order resolves the idle week-notice item (its Keep would answer 409).
#[tokio::test]
async fn ordering_a_removal_resolves_the_idle_notice_item() {
    let w = world().await;
    let lv = w.asleep("item").await;
    let now = w.t0(&lv).await + Duration::days(24);
    assert_eq!(w.sweep(30, now).await.week_notices, 1);
    assert_eq!(w.items(w.owner).await.len(), 1);
    let (s, v) = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{}/sandbox/delete-files", lv.agent),
            Some(json!({"confirm": "item"})),
        )
        .await;
    assert_eq!(s, 202, "{v}");
    assert!(w.items(w.owner).await.is_empty());
}

// ---------------------------------------------------------------------------------- home usage

/// What the API holds of the computer's files size: the five columns, as one tuple.
type Usage = (
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<bool>,
    Option<DateTime<Utc>>,
);

async fn stored_usage(w: &W, lv: &Live) -> Usage {
    sqlx::query_as(
        "SELECT home_used_bytes, home_capacity_bytes, home_used_method, home_used_complete,
                home_used_measured_at FROM sandboxes WHERE id = $1::uuid",
    )
    .bind(&lv.sb)
    .fetch_one(w.r.h.pool())
    .await
    .unwrap()
}

fn usage_report(used: u64, capacity: Option<u64>, method: &str, complete: bool) -> Value {
    let mut b = json!({"kind": "home.usage", "used_bytes": used, "method": method,
                       "complete": complete, "measured_at": "2026-12-11T10:00:00Z"});
    if let Some(c) = capacity {
        b["capacity_bytes"] = json!(c);
    }
    b
}

/// FIX-376 (D-597): a measurement is stored for the current boot; a report from another boot is
/// fenced; a second one within five minutes is ignored; after that it is stored again, with
/// numbers clamped into `0..=i64::MAX`; the time kept is the API's own, not the reported one.
#[tokio::test]
async fn a_home_usage_report_is_stored_for_the_current_boot_and_rate_bound() {
    let w = world().await;
    let (lv, _turn) = running(&w.r, "usage").await;
    assert_eq!(stored_usage(&w, &lv).await.0, None);

    // A report that names another boot is fenced and stores nothing.
    let other = Live {
        agent: lv.agent,
        conv: lv.conv,
        sb: lv.sb.clone(),
        boot: Uuid::now_v7().to_string(),
    };
    assert_eq!(
        w.r.report(&other, usage_report(1_000, Some(9_000), "filesystem", true))
            .await,
        "fenced"
    );
    assert_eq!(stored_usage(&w, &lv).await.0, None);

    // The current boot's report is stored; the stored time is the API's, not the report's.
    assert_eq!(
        w.r.report(&lv, usage_report(2_300, Some(10_000), "filesystem", true))
            .await,
        "applied"
    );
    let (used, cap, method, complete, at) = stored_usage(&w, &lv).await;
    assert_eq!((used, cap), (Some(2_300), Some(10_000)));
    assert_eq!(
        (method.as_deref(), complete),
        (Some("filesystem"), Some(true))
    );
    let at = at.unwrap();
    assert!(Utc::now() - at < Duration::minutes(2), "{at}");

    // Less than five minutes later: ignored, the first measurement stays.
    assert_eq!(
        w.r.report(&lv, usage_report(5, None, "walk", false)).await,
        "duplicate"
    );
    assert_eq!(stored_usage(&w, &lv).await.0, Some(2_300));

    // Five minutes later: stored again; a number past i64::MAX is clamped; no capacity clears it.
    sqlx::query(
        "UPDATE sandboxes SET home_used_measured_at = now() - interval '301 seconds'
         WHERE id = $1::uuid",
    )
    .bind(&lv.sb)
    .execute(w.r.h.pool())
    .await
    .unwrap();
    assert_eq!(
        w.r.report(&lv, usage_report(u64::MAX, Some(u64::MAX), "walk", false))
            .await,
        "applied"
    );
    let (used, cap, method, complete, _) = stored_usage(&w, &lv).await;
    assert_eq!((used, cap), (Some(i64::MAX), Some(i64::MAX)));
    assert_eq!((method.as_deref(), complete), (Some("walk"), Some(false)));
}

/// FIX-376: a removal of the files (the real removal path of the runner's `deleted` result)
/// clears all five columns, so a removed home never shows an old size.
#[tokio::test]
async fn a_removal_clears_the_measured_size() {
    let w = world().await;
    let (lv, turn) = running(&w.r, "usageclear").await;
    assert_eq!(
        w.r.report(&lv, usage_report(4_096, Some(8_192), "filesystem", true))
            .await,
        "applied"
    );
    assert_eq!(stored_usage(&w, &lv).await.0, Some(4_096));
    done(&w.r, &lv, turn).await;
    sqlx::query(
        "UPDATE sandboxes SET state = 'stopping', stop_reason = 'idle' WHERE id = $1::uuid",
    )
    .bind(&lv.sb)
    .execute(w.r.h.pool())
    .await
    .unwrap();
    assert_eq!(
        w.r.report(
            &lv,
            json!({"kind": "sandbox.status", "state": "stopped", "container_ref": "c"})
        )
        .await,
        "applied"
    );
    // The measurement outlives the boot (the home is still there).
    assert_eq!(stored_usage(&w, &lv).await.0, Some(4_096));
    w.idle_order(&lv).await;
    let items = w.deletes().await;
    assert_eq!(items.len(), 1, "{items:?}");
    let order = items[0]["order_id"].as_str().unwrap().to_owned();
    assert_eq!(w.result(&lv, &order, "deleted", None).await, "applied");
    assert_eq!(stored_usage(&w, &lv).await, (None, None, None, None, None));
}

// ------------------------------------------------------------ FIX-375: the clock, shown (D-596)

impl W {
    /// Move a computer's last use to `days` ago: the one hand-set clock the repo has no seam for
    /// (the same as `a_computer_that_ran_for_weeks_is_idle_from_when_it_stopped`).
    async fn age(&self, lv: &Live, days: i64) {
        sqlx::query(
            "UPDATE sandboxes SET last_active_at = now() - $2 * interval '1 day',
                 last_engaged_at = now() - $2 * interval '1 day',
                 home_stopped_at = now() - $2 * interval '1 day' WHERE id = $1::uuid",
        )
        .bind(&lv.sb)
        .bind(days)
        .execute(self.r.h.pool())
        .await
        .unwrap();
    }

    async fn files(&self, who: Uuid, lv: &Live) -> Value {
        self.view(who, lv).await["files"].clone()
    }
}

fn at(v: &Value) -> DateTime<Utc> {
    v.as_str()
        .unwrap_or_else(|| panic!("a timestamp, not {v}"))
        .parse()
        .unwrap()
}

/// The clock of the files, once: never ran, idle for a while, idle past the target (the full week),
/// notice sent, Keep, retention off, in use, removed.
#[tokio::test]
async fn the_files_clock_says_when_a_computer_was_last_used_and_when_its_files_go() {
    let w = world().await;
    // Ran and stopped 8 days ago, retention 30: gone 22 days from now.
    let lv = w.asleep("clock").await;
    w.age(&lv, 8).await;
    for who in [w.member, w.owner] {
        let f = w.files(who, &lv).await;
        assert_eq!(f["has_files"], true, "{f}");
        assert!(
            approx(at(&f["last_used_at"]), Utc::now() - Duration::days(8)),
            "{f}"
        );
        assert!(
            approx(at(&f["removal_at"]), Utc::now() + Duration::days(22)),
            "{f}"
        );
    }
    // Idle 28 days, no notice yet: the sweep always gives the full week.
    w.age(&lv, 28).await;
    let f = w.files(w.member, &lv).await;
    assert!(
        approx(at(&f["removal_at"]), Utc::now() + Duration::days(7)),
        "{f}"
    );
    // The week notice sent: the due date it set.
    assert_eq!(w.sweep(30, Utc::now()).await.week_notices, 1);
    let due = w.cycle(&lv).await.due.unwrap();
    let f = w.files(w.member, &lv).await;
    assert_eq!(at(&f["removal_at"]), due, "{f}");
    // The sweep acts only on a stopped or failed computer: an unprovisioned one with a due date shows
    // none. (The one hand-set state: no product path leaves a sandbox unprovisioned after it ran.)
    sqlx::query("UPDATE sandboxes SET state = 'unprovisioned' WHERE id = $1::uuid")
        .bind(&lv.sb)
        .execute(w.r.h.pool())
        .await
        .unwrap();
    let f = w.files(w.member, &lv).await;
    assert!(f["removal_at"].is_null(), "{f}");
    sqlx::query("UPDATE sandboxes SET state = 'stopped' WHERE id = $1::uuid")
        .bind(&lv.sb)
        .execute(w.r.h.pool())
        .await
        .unwrap();
    // Keep moves the last use and the removal date with it.
    let (s, v) =
        w.r.user_call(
            Method::POST,
            &format!("/v1/agents/{}/sandbox/keep-files", lv.agent),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert!(approx(at(&v["files"]["last_used_at"]), Utc::now()), "{v}");
    assert!(
        approx(
            at(&v["files"]["removal_at"]),
            Utc::now() + Duration::days(30)
        ),
        "{v}"
    );
    // Retention off: no removal date, the last use stays.
    let mut cfg = (*w.r.h.state.ops()).clone();
    cfg.hosted.home_idle_retention_days = 0;
    w.r.h.state.ops_live.store(std::sync::Arc::new(cfg));
    let f = w.files(w.member, &lv).await;
    assert!(
        f["removal_at"].is_null() && f["last_used_at"].is_string(),
        "{f}"
    );
    assert_eq!(f["has_files"], true);
    let mut cfg = (*w.r.h.state.ops()).clone();
    cfg.hosted.home_idle_retention_days = 30;
    w.r.h.state.ops_live.store(std::sync::Arc::new(cfg));
    // A removal ordered by an administrator: no removal date while it stands.
    let (st, v) = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{}/sandbox/delete-files", lv.agent),
            Some(json!({"confirm": "clock"})),
        )
        .await;
    assert_eq!(st, 202, "{v}");
    assert_eq!(v["files"]["removal_pending"], true, "{v}");
    assert!(v["files"]["removal_at"].is_null(), "{v}");
    // The runner refuses it for good: still none (the sweep skips a failed row), the failure is
    // the administrators' to see.
    let order = w.deletes().await[0]["order_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        w.result(&lv, &order, "refused", Some("label_mismatch"))
            .await,
        "applied"
    );
    assert!(w.cycle(&lv).await.failed.is_some());
    let f = w.files(w.owner, &lv).await;
    assert!(f["removal_at"].is_null(), "{f}");
    assert_eq!(f["removal_failed"], "label_mismatch", "{f}");
    // In use: running has no removal date.
    let (run, _turn) = running(&w.r, "busy").await;
    let f = w.files(w.member, &run).await;
    assert!(f["removal_at"].is_null(), "{f}");
    assert!(f["last_used_at"].is_string(), "{f}");

    // Never ran: its computer is only being started. Nothing used, nothing saved.
    let nil = w.r.agent("nil", true).await;
    let conv = w.r.direct(nil).await;
    w.r.say(conv, "hello").await;
    let _ = w.r.work().await;
    let f = w
        .call(
            w.member,
            Method::GET,
            &format!("/v1/agents/{nil}/sandbox"),
            None,
        )
        .await;
    assert_eq!(f.0, 200, "{}", f.1);
    let f = &f.1["files"];
    assert_eq!(f["has_files"], false, "{f}");
    assert!(
        f["last_used_at"].is_null() && f["removal_at"].is_null(),
        "{f}"
    );
}

/// After a removal the computer has no files; the last use stays.
#[tokio::test]
async fn after_a_removal_the_computer_has_no_files() {
    let w = world().await;
    let lv = w.asleep("gone").await;
    w.idle_order(&lv).await;
    let order = w.deletes().await[0]["order_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(w.result(&lv, &order, "deleted", None).await, "applied");
    let f = w.files(w.member, &lv).await;
    assert_eq!(f["has_files"], false, "{f}");
    assert!(f["removal_at"].is_null(), "{f}");
    assert!(f["removed_at"].is_string(), "{f}");
}

/// The three computers of `org_world`: oldest used `zed` (28 days, in the workspace), `amy` (10 days,
/// in the workspace), `kim` (2 days, in a personal workspace), `nil` (never ran), and `other`
/// in another organization.
struct OrgWorld {
    w: W,
    org_owner: Uuid,
    other_admin: Uuid,
    personal_ws: Uuid,
    zed: Uuid,
    zed_lv: Live,
    amy: Uuid,
    kim: Uuid,
    nil: Uuid,
    other: Uuid,
    other_org: Uuid,
}

async fn org_world() -> OrgWorld {
    let w = world().await;
    let h = &w.r.h;
    let org_owner = h.user("oo@x.io", false).await;
    h.member(w.r.org, org_owner, "owner", "active").await;
    let other_org = h.org().await;
    let other_ws = h.workspace(other_org).await;
    let other_admin = h.user("xa@x.io", false).await;
    h.member(other_org, other_admin, "admin", "active").await;
    let personal_ws = h.workspace(w.r.org).await;
    h.bind_ws(personal_ws, w.member, "owner").await;
    sqlx::query("UPDATE users SET display_name = 'Bob Builder' WHERE id = $1")
        .bind(w.member)
        .execute(h.pool())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE workspaces SET personal = true, personal_owner_user_id = $2,
             name = 'Bob Builder''s space' WHERE id = $1",
    )
    .bind(personal_ws)
    .bind(w.member)
    .execute(h.pool())
    .await
    .unwrap();
    let zed = w.asleep("zed").await;
    let amy = w.asleep("amy").await;
    // `kim` and `other` run in the rig's workspace like the rest and are moved afterwards: one to the
    // personal workspace, one to the other organization.
    let kim = w.asleep("kim").await;
    let other_lv = w.asleep("other").await;
    for (lv, org, ws) in [
        (&kim, w.r.org, personal_ws),
        (&other_lv, other_org, other_ws),
    ] {
        sqlx::query("UPDATE agents SET org_id = $2, workspace_id = $3 WHERE id = $1")
            .bind(lv.agent)
            .bind(org)
            .bind(ws)
            .execute(h.pool())
            .await
            .unwrap();
    }
    w.age(&zed, 28).await;
    w.age(&amy, 10).await;
    w.age(&kim, 2).await;
    w.age(&other_lv, 15).await;
    // Never ran: claimed for a start, not yet running.
    let nil = w.r.agent("nil", true).await;
    let conv = w.r.direct(nil).await;
    w.r.say(conv, "hello").await;
    let _ = w.r.work().await;
    OrgWorld {
        org_owner,
        other_admin,
        personal_ws,
        zed: zed.agent,
        zed_lv: zed,
        amy: amy.agent,
        kim: kim.agent,
        nil,
        other: other_lv.agent,
        other_org,
        w,
    }
}

fn names(v: &Value) -> Vec<String> {
    v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["agent"]["handle"].as_str().unwrap().to_owned())
        .collect()
}

/// SEC-207 (2): the organization's list has exactly the gate of the organization's agents list.
#[tokio::test]
async fn the_org_computers_list_has_the_gate_of_the_agents_list() {
    let o = org_world().await;
    let w = &o.w;
    let org = w.r.org;
    let comp = format!("/v1/orgs/{org}/computers");
    let agents = format!("/v1/orgs/{org}/agents");
    for (who, label) in [
        (o.org_owner, "owner"),
        (w.org_admin, "admin"),
        (w.owner, "workspace owner"),
        (w.member, "member"),
        (o.other_admin, "other org's admin"),
        (w.ia, "instance admin without a role"),
    ] {
        let a = w.call(who, Method::GET, &agents, None).await;
        let c = w.call(who, Method::GET, &comp, None).await;
        assert_eq!(c.0, a.0, "{label}: computers {c:?} / agents {a:?}");
    }
    assert_eq!(w.call(o.org_owner, Method::GET, &comp, None).await.0, 200);
    assert_eq!(w.call(w.org_admin, Method::GET, &comp, None).await.0, 200);
    assert_eq!(w.call(w.member, Method::GET, &comp, None).await.0, 403);
    assert_eq!(w.call(w.owner, Method::GET, &comp, None).await.0, 403);
    assert_eq!(w.call(o.other_admin, Method::GET, &comp, None).await.0, 404);
    assert_ne!(w.call(w.ia, Method::GET, &comp, None).await.0, 200);
    let (s, _) = w
        .call(
            w.org_admin,
            Method::GET,
            &format!("/v1/orgs/{}/computers", Uuid::now_v7()),
            None,
        )
        .await;
    assert_eq!(s, 404);
}

/// The organization's list: its own agents only, personal workspaces included, the clock and
/// nothing else, every sort, the cursor and the `has_files` filter.
#[tokio::test]
async fn the_org_computers_list_shows_the_clock_of_its_own_agents() {
    let o = org_world().await;
    let w = &o.w;
    let uri = format!("/v1/orgs/{}/computers", w.r.org);
    let (s, v) = w.call(w.org_admin, Method::GET, &uri, None).await;
    assert_eq!(s, 200, "{v}");
    // Oldest first; the one that never ran last; the other organization's agent absent.
    assert_eq!(names(&v), ["zed", "amy", "kim", "nil"], "{v}");
    let item = |h: &str| {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["agent"]["handle"] == h)
            .unwrap()
            .clone()
    };
    let zed = item("zed");
    assert!(
        approx(at(&zed["last_used_at"]), Utc::now() - Duration::days(28)),
        "{zed}"
    );
    assert!(
        approx(at(&zed["removal_at"]), Utc::now() + Duration::days(7)),
        "{zed}"
    );
    assert_eq!(zed["has_files"], true);
    assert_eq!(zed["state"], "off");
    assert_eq!(zed["removal_notice_sent"], false);
    assert_eq!(zed["removal_pending"], false);
    assert_eq!(zed["workspace"]["id"], json!(w.r.ws));
    assert!(zed["workspace"]["personal_of"].is_null());
    let kim = item("kim");
    assert_eq!(kim["workspace"]["id"], json!(o.personal_ws));
    assert_eq!(
        kim["workspace"]["personal_of"]["name"], "Bob Builder",
        "{kim}"
    );
    let nil = item("nil");
    assert_eq!(nil["has_files"], false);
    assert!(
        nil["last_used_at"].is_null() && nil["removal_at"].is_null(),
        "{nil}"
    );
    assert_eq!(nil["state"], "starting");
    // Nothing but the computer's clock: no turns, conversations or removal failure.
    let mut keys: Vec<&str> = zed
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "agent",
            "capacity_bytes",
            "has_files",
            "last_used_at",
            "paused",
            "removal_at",
            "removal_notice_sent",
            "removal_pending",
            "removed_at",
            "state",
            "used_bytes",
            "used_complete",
            "used_measured_at",
            "workspace"
        ]
    );
    assert!(!v.to_string().contains("removal_failed"));
    assert!(!v.to_string().contains(&o.other.to_string()));
    // The sorts.
    let get = |q: String| {
        let u = format!("{uri}?{q}");
        async move { w.call(w.org_admin, Method::GET, &u, None).await }
    };
    let (_, by_removal) = get("sort=removal".into()).await;
    assert_eq!(
        names(&by_removal),
        ["zed", "amy", "kim", "nil"],
        "{by_removal}"
    );
    let (_, by_name) = get("sort=name".into()).await;
    assert_eq!(names(&by_name), ["amy", "kim", "nil", "zed"], "{by_name}");
    // The filter.
    let (_, with) = get("has_files=true".into()).await;
    assert_eq!(names(&with), ["zed", "amy", "kim"]);
    let (_, without) = get("has_files=false".into()).await;
    assert_eq!(names(&without), ["nil"]);
    // The cursor follows the sort (one row a page: `zed`'s removal date is the week's floor, which
    // moves with the clock, so the cursor must not be keyed on it).
    for sort in ["last_used", "removal", "name"] {
        let (_, all) = get(format!("sort={sort}")).await;
        let mut seen = vec![];
        let mut cursor: Option<String> = None;
        loop {
            let q = match &cursor {
                Some(c) => format!("sort={sort}&limit=1&cursor={c}"),
                None => format!("sort={sort}&limit=1"),
            };
            let (s, page) = get(q).await;
            assert_eq!(s, 200, "{page}");
            seen.extend(names(&page));
            match page["next_cursor"].as_str() {
                Some(c) => cursor = Some(c.to_owned()),
                None => break,
            }
        }
        assert_eq!(seen, names(&all), "sort {sort}");
    }
    assert_eq!(get("sort=bogus".into()).await.0, 400);
    assert_eq!(get("cursor=%21%21".into()).await.0, 400);
    let _ = (o.zed, o.amy, o.kim, o.nil, o.other_org);
}

/// SEC-207 (1): the instance list is `IA` only and holds aggregates per workspace; no agent id,
/// name or handle, no person of a personal workspace.
#[tokio::test]
async fn the_instance_computers_list_is_per_workspace_totals_without_names() {
    let o = org_world().await;
    let w = &o.w;
    let uri = "/v1/admin/computers";
    for who in [o.org_owner, w.org_admin, w.owner, w.member, o.other_admin] {
        assert_eq!(w.call(who, Method::GET, uri, None).await.0, 403, "{who}");
    }
    let (s, _, _) = w.r.h.send(Method::GET, uri, &[], None).await;
    assert_eq!(s.as_u16(), 401);
    let (s, v) = w.call(w.ia, Method::GET, uri, None).await;
    assert_eq!(s, 200, "{v}");
    let body = v.to_string();
    for secret in [
        "zed",
        "amy",
        "kim",
        "nil",
        "other",
        "Bob Builder",
        "handle",
        "personal_of",
        &o.zed.to_string(),
        &o.amy.to_string(),
        &o.kim.to_string(),
        &o.nil.to_string(),
        &o.other.to_string(),
    ] {
        assert!(!body.contains(secret), "{secret} in {body}");
    }
    // Three workspaces with computers: the rig's (zed, amy), the personal one (kim), the other
    // organization's (other). `nil` has no files and no workspace row of its own.
    assert_eq!(v["retention_days"], 30);
    assert_eq!(
        v["totals"],
        json!({"computers": 4, "running": 1, "removals_this_week": 1,
               "used_bytes": null, "measured": 0}),
        "{v}"
    );
    let rows = v["items"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "{v}");
    let ws = |id: Uuid| {
        rows.iter()
            .find(|r| r["workspace"]["id"] == json!(id))
            .unwrap()
    };
    let main = ws(w.r.ws);
    assert_eq!(main["computers"], 2);
    assert_eq!(main["running"], 1, "nil is starting: in use: {main}");
    assert_eq!(main["removals_this_week"], 1);
    assert_eq!(main["workspace"]["personal"], false);
    assert!(approx(
        at(&main["oldest_last_used_at"]),
        Utc::now() - Duration::days(28)
    ));
    assert!(approx(
        at(&main["next_removal_at"]),
        Utc::now() + Duration::days(7)
    ));
    let personal = ws(o.personal_ws);
    assert_eq!(personal["workspace"]["personal"], true);
    assert_eq!(personal["computers"], 1);
    assert_eq!(personal["org"]["id"], json!(w.r.org));
    assert!(ws(o.w.r.ws)["org"]["slug"].is_string());
    // Sorts and the cursor.
    let order = |v: &Value| -> Vec<String> {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["workspace"]["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let (_, oldest) = w
        .call(
            w.ia,
            Method::GET,
            "/v1/admin/computers?sort=oldest_unused",
            None,
        )
        .await;
    assert_eq!(order(&oldest)[0], w.r.ws.to_string());
    assert_eq!(order(&oldest)[2], o.personal_ws.to_string());
    let (_, next) = w
        .call(
            w.ia,
            Method::GET,
            "/v1/admin/computers?sort=next_removal",
            None,
        )
        .await;
    assert_eq!(order(&next)[0], w.r.ws.to_string());
    let (_, most) = w
        .call(
            w.ia,
            Method::GET,
            "/v1/admin/computers?sort=computers",
            None,
        )
        .await;
    assert_eq!(order(&most)[0], w.r.ws.to_string());
    for sort in ["oldest_unused", "next_removal", "computers"] {
        let (_, all) = w
            .call(
                w.ia,
                Method::GET,
                &format!("/v1/admin/computers?sort={sort}"),
                None,
            )
            .await;
        let mut seen = vec![];
        let mut cursor: Option<String> = None;
        loop {
            let q = match &cursor {
                Some(c) => format!("/v1/admin/computers?sort={sort}&limit=1&cursor={c}"),
                None => format!("/v1/admin/computers?sort={sort}&limit=1"),
            };
            let (s, page) = w.call(w.ia, Method::GET, &q, None).await;
            assert_eq!(s, 200, "{page}");
            assert_eq!(page["totals"], v["totals"]);
            seen.extend(order(&page));
            match page["next_cursor"].as_str() {
                Some(c) => cursor = Some(c.to_owned()),
                None => break,
            }
        }
        assert_eq!(seen, order(&all), "sort {sort}");
    }
}

/// A cursor belongs to the sort (and filter) it came from: another one is refused with 400, on both
/// routes; and a caller who may not read the list gets the gate's answer first, whatever the query.
#[tokio::test]
async fn a_cursor_from_another_sort_is_refused_and_the_gate_answers_first() {
    let o = org_world().await;
    let w = &o.w;
    let org_uri = format!("/v1/orgs/{}/computers", w.r.org);
    let (s, p) = w
        .call(
            w.org_admin,
            Method::GET,
            &format!("{org_uri}?sort=name&limit=1"),
            None,
        )
        .await;
    assert_eq!(s, 200, "{p}");
    let cur = p["next_cursor"].as_str().unwrap().to_owned();
    for q in ["sort=last_used", "sort=name&has_files=true"] {
        let (s, v) = w
            .call(
                w.org_admin,
                Method::GET,
                &format!("{org_uri}?{q}&cursor={cur}"),
                None,
            )
            .await;
        assert_eq!(s, 400, "{q}: {v}");
    }
    let (s, _) = w
        .call(
            w.org_admin,
            Method::GET,
            &format!("{org_uri}?sort=name&cursor={cur}"),
            None,
        )
        .await;
    assert_eq!(s, 200);
    // A member with a garbage cursor and limit still meets the gate first.
    let (s, _) = w
        .call(
            w.member,
            Method::GET,
            &format!("{org_uri}?cursor=%21%21&limit=0"),
            None,
        )
        .await;
    assert_eq!(s, 403);
    let admin = "/v1/admin/computers";
    let (_, p) = w
        .call(
            w.ia,
            Method::GET,
            &format!("{admin}?sort=computers&limit=1"),
            None,
        )
        .await;
    let cur = p["next_cursor"].as_str().unwrap().to_owned();
    let (s, v) = w
        .call(
            w.ia,
            Method::GET,
            &format!("{admin}?sort=next_removal&cursor={cur}"),
            None,
        )
        .await;
    assert_eq!(s, 400, "{v}");
    let (s, _) = w
        .call(
            w.member,
            Method::GET,
            &format!("{admin}?cursor=%21%21&limit=0"),
            None,
        )
        .await;
    assert_eq!(s, 403);
}

/// The instance list's "oldest unused" order is the displayed one: a workspace whose oldest computer
/// had its files removed sorts by the oldest computer that still has files.
#[tokio::test]
async fn the_oldest_unused_order_ignores_a_computer_whose_files_are_gone() {
    let o = org_world().await;
    let w = &o.w;
    let other_ws: Uuid = sqlx::query_scalar("SELECT workspace_id FROM agents WHERE id = $1")
        .bind(o.other)
        .fetch_one(w.r.h.pool())
        .await
        .unwrap();
    // `zed` (28 days, the oldest) has its files deleted by an administrator, through the route and
    // the runner's result.
    let (st, v) = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{}/sandbox/delete-files", o.zed),
            Some(json!({"confirm": "zed"})),
        )
        .await;
    assert_eq!(st, 202, "{v}");
    let order = w.deletes().await[0]["order_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        w.result(&o.zed_lv, &order, "deleted", None).await,
        "applied"
    );
    let (s, v) = w
        .call(
            w.ia,
            Method::GET,
            "/v1/admin/computers?sort=oldest_unused",
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let ids: Vec<String> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["workspace"]["id"].as_str().unwrap().to_owned())
        .collect();
    // other (15 days), the main workspace (amy, 10 days, shown), the personal one (kim, 2 days).
    assert_eq!(
        ids,
        [
            other_ws.to_string(),
            w.r.ws.to_string(),
            o.personal_ws.to_string()
        ],
        "{v}"
    );
    let main = &v["items"][1];
    assert_eq!(main["computers"], 1, "{main}");
    assert!(
        approx(
            at(&main["oldest_last_used_at"]),
            Utc::now() - Duration::days(10)
        ),
        "{main}"
    );
}

// ------------------------------------------------------------------------- sizes in the views

/// FIX-376 Part B: a computer's measured size reaches the agent's Files view, the organization's
/// list (per agent, `sort=size`: largest first, unmeasured last) and the instance list (a sum of
/// the measured computers and how many are, no names), and a removal takes it away again.
#[tokio::test]
async fn measured_sizes_reach_the_views_and_a_removal_clears_them() {
    let w = world().await;
    let h = &w.r.h;
    let before = Utc::now();
    // Three computers, each measured (or not) by the report a running supervisor sends.
    let mut lvs = Vec::new();
    for (handle, used) in [
        ("big", Some(5_000_000_000u64)),
        ("small", Some(2_048)),
        ("unmeasured", None),
    ] {
        let (lv, turn) = running(&w.r, handle).await;
        if let Some(u) = used {
            let cap = (handle == "big").then_some(10_000_000_000u64);
            assert_eq!(
                w.r.report(
                    &lv,
                    usage_report(
                        u,
                        cap,
                        if cap.is_some() { "filesystem" } else { "walk" },
                        cap.is_some()
                    )
                )
                .await,
                "applied"
            );
        }
        done(&w.r, &lv, turn).await;
        w.sleep(&lv).await;
        lvs.push(lv);
    }
    let (big, small, unmeasured) = (&lvs[0], &lvs[1], &lvs[2]);
    let f = w.files(w.member, unmeasured).await;
    assert!(
        f["used_bytes"].is_null() && f["used_measured_at"].is_null(),
        "{f}"
    );
    assert_eq!(f["used_complete"], true, "{f}");
    // `unmeasured` lives in a workspace of its own.
    let ws2 = h.workspace(w.r.org).await;
    sqlx::query("UPDATE agents SET workspace_id = $2 WHERE id = $1")
        .bind(unmeasured.agent)
        .bind(ws2)
        .execute(h.pool())
        .await
        .unwrap();

    // The agent's own view.
    let f = w.files(w.member, big).await;
    assert_eq!(f["used_bytes"], 5_000_000_000u64, "{f}");
    assert_eq!(f["capacity_bytes"], 10_000_000_000u64);
    assert_eq!(f["used_complete"], true);
    let measured = at(&f["used_measured_at"]);
    assert!(before <= measured && measured <= Utc::now(), "{f}");
    let f = w.files(w.member, small).await;
    assert_eq!(f["used_bytes"], 2_048);
    assert!(f["capacity_bytes"].is_null());
    assert_eq!(
        f["used_complete"], false,
        "a walk that was not complete: {f}"
    );

    // The organization's list: largest first, unmeasured last, the numbers per agent.
    let uri = format!("/v1/orgs/{}/computers?sort=size", w.r.org);
    let (s, v) = w.call(w.org_admin, Method::GET, &uri, None).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(names(&v), ["big", "small", "unmeasured"], "{v}");
    assert_eq!(v["items"][0]["used_bytes"], 5_000_000_000u64);
    assert_eq!(v["items"][0]["capacity_bytes"], 10_000_000_000u64);
    assert_eq!(v["items"][1]["used_bytes"], 2_048);
    assert!(v["items"][2]["used_bytes"].is_null());
    // Paged one at a time, the cursor keeps the order, and belongs to its sort.
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    let mut first_cursor = None;
    loop {
        let u = match &cursor {
            Some(c) => format!("{uri}&limit=1&cursor={c}"),
            None => format!("{uri}&limit=1"),
        };
        let (s, p) = w.call(w.org_admin, Method::GET, &u, None).await;
        assert_eq!(s, 200, "{p}");
        seen.extend(names(&p));
        cursor = p["next_cursor"].as_str().map(str::to_owned);
        first_cursor = first_cursor.or_else(|| cursor.clone());
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen, ["big", "small", "unmeasured"]);
    let (s, v) = w
        .call(
            w.org_admin,
            Method::GET,
            &format!(
                "/v1/orgs/{}/computers?sort=name&cursor={}",
                w.r.org,
                first_cursor.unwrap()
            ),
            None,
        )
        .await;
    assert_eq!(s, 400, "a size cursor is refused by another sort: {v}");
    // A member of the organization without the admin role still gets the gate's answer.
    assert_eq!(w.call(w.member, Method::GET, &uri, None).await.0, 403);

    // The instance list: sums and counts only, no names; the unmeasured workspace last.
    let (s, v) = w
        .call(w.ia, Method::GET, "/v1/admin/computers?sort=size", None)
        .await;
    assert_eq!(s, 200, "{v}");
    let body = v.to_string();
    for secret in ["big", "small", "unmeasured", "handle", "Bob"] {
        assert!(!body.contains(secret), "{secret} in {body}");
    }
    let rows = v["items"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{v}");
    assert_eq!(rows[0]["workspace"]["id"], json!(w.r.ws));
    assert_eq!(rows[0]["computers"], 2);
    assert_eq!(rows[0]["measured"], 2);
    assert_eq!(rows[0]["used_bytes"], 5_000_002_048u64);
    assert_eq!(rows[1]["workspace"]["id"], json!(ws2));
    assert_eq!(rows[1]["computers"], 1);
    assert_eq!(rows[1]["measured"], 0);
    assert!(rows[1]["used_bytes"].is_null());
    assert_eq!(v["totals"]["used_bytes"], 5_000_002_048u64);
    assert_eq!(v["totals"]["measured"], 2);
    assert_eq!(v["totals"]["computers"], 3);
    let (s, p) = w
        .call(
            w.ia,
            Method::GET,
            "/v1/admin/computers?sort=size&limit=1",
            None,
        )
        .await;
    assert_eq!(s, 200);
    let cur = p["next_cursor"].as_str().unwrap();
    let (s, _) = w
        .call(
            w.ia,
            Method::GET,
            &format!("/v1/admin/computers?sort=computers&cursor={cur}"),
            None,
        )
        .await;
    assert_eq!(s, 400);

    // A removal (the runner's real `deleted` result) takes the size away: no stale number.
    let (s, v) = w
        .call(
            w.owner,
            Method::POST,
            &format!("/v1/agents/{}/sandbox/delete-files", small.agent),
            Some(json!({"confirm": "small"})),
        )
        .await;
    assert_eq!(s, 202, "{v}");
    let items = w.deletes().await;
    assert_eq!(items.len(), 1, "{items:?}");
    let order = items[0]["order_id"].as_str().unwrap().to_owned();
    assert_eq!(w.result(small, &order, "deleted", None).await, "applied");
    let f = w.files(w.member, small).await;
    assert!(
        f["used_bytes"].is_null()
            && f["capacity_bytes"].is_null()
            && f["used_measured_at"].is_null(),
        "{f}"
    );
    let (_, v) = w.call(w.org_admin, Method::GET, &uri, None).await;
    let item = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["agent"]["handle"] == "small")
        .unwrap();
    assert!(item["used_bytes"].is_null(), "{item}");
    let (_, v) = w
        .call(w.ia, Method::GET, "/v1/admin/computers?sort=size", None)
        .await;
    assert_eq!(v["totals"]["used_bytes"], 5_000_000_000u64);
    assert_eq!(v["totals"]["measured"], 1);
}
