//! One presence's loop: every `poll_seconds` (or at once when the doorbell rings) the issues
//! of its projects are searched for mentions and its assigned issues for new assignments; the
//! per-presence request budget, a dead token and the daily expiry check (docs/27 §Receiving,
//! `13 §5.13`).
//!
//! Jira has no list of what is waiting, so a cursor moves forward only when the core has
//! decided every event found before it; what was decided is remembered, and the two-minute
//! overlap and anything lost with the memory are caught by the core's duplicate check.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use aurora_connector_sdk::EventAck;
use aurora_protocol::connector::*;
use chrono::{DateTime, TimeDelta, Utc};
use serde::Serialize;
use tokio::time::Instant;

use crate::api::{R, Session, lock, parse};
use crate::inbound;
use crate::integ::{Account, Integ, Place};
use crate::model::{self, Comment, CommentPage, History, Issue, SearchPage, User};
use crate::place::{self, CommentPlace};
use crate::refs::{self, MessageRef, Thread};
use crate::rotation;
use crate::wiki;

/// Tags made before the presence was attached.
pub const BEFORE_ATTACH_METRIC: &str = "aurora_connector_jira_before_attach_tag_total";
/// Tags in comments restricted in a way the connector cannot keep an answer to.
pub const UNSUPPORTED_VISIBILITY_METRIC: &str =
    "aurora_connector_jira_unsupported_visibility_total";

/// JQL dates are to the minute and clocks differ: each search overlaps the last by this much.
const MARGIN: TimeDelta = TimeDelta::seconds(120);
/// How far Jira's clock may be behind the core's for a tag made just after the attach.
const ATTACH_SKEW: TimeDelta = TimeDelta::seconds(60);
/// Without an attach time (an older core): the oldest tag still sent.
const MAX_AGE: TimeDelta = TimeDelta::days(7);
/// However long the core takes, a cursor lags at most this much behind the catch-up window.
const MAX_LAG: TimeDelta = TimeDelta::hours(1);
/// Issues of one search page, and the newest comments of one issue read.
const SEARCH_PAGE: &str = "50";
const SEARCH_PAGES: usize = 20;
pub const COMMENT_PAGE: usize = 100;
const MEMORY_MAX: usize = 20_000;

const MENTION_FIELDS: &str = "summary,assignee,updated,created,creator,reporter,description,\
     project,issuetype,status,attachment";
const ASSIGN_FIELDS: &str = "summary,assignee,updated,created,creator,project,issuetype,status";

/// What the polls of one presence have seen; all of it is lost with the process, which then
/// starts again from the catch-up window.
#[derive(Debug, Default)]
pub struct Memory {
    mentions: Option<DateTime<Utc>>,
    assignments: Option<DateTime<Utc>>,
    /// Comment id → whether it named the account when last read.
    comments: HashMap<u64, bool>,
    /// Event ids the core has decided.
    sent: HashSet<String>,
    /// Issue id → its `updated` when its comments were last read, all decided.
    read: HashMap<u64, String>,
    /// The projects the account may not browse, left out of the search until they come back.
    hidden: Vec<String>,
}

fn bounded<K: std::hash::Hash + Eq, V>(m: &mut HashMap<K, V>) {
    if m.len() >= MEMORY_MAX {
        m.clear();
    }
}

/// The account's loop; ends when the presence or the integration goes away.
pub async fn run(integ: Arc<Integ>, account: Arc<Account>) {
    let mut stopped = account.stopped();
    let mut next_check = Instant::now();
    if !integ.settings.check_on_start {
        next_check += integ.settings.rotation_every;
    }
    let mut slowed: Option<Duration> = None;
    let mut last: Option<Instant> = None;
    // Polls that failed in a row.
    let mut errors = 0u32;
    let mut next = Next::after(Duration::ZERO);
    loop {
        let work = cycle(
            &integ,
            &account,
            &mut next_check,
            &mut slowed,
            &mut last,
            &mut errors,
            next,
        );
        tokio::select! {
            planned = work => next = planned,
            _ = stopped.wait_for(|s| *s) => return,
            () = integ.handle.closed() => return,
        }
    }
}

/// When the next poll is: after `wait`, which a doorbell may shorten, but never below `floor`
/// (what a rate limit asked for, or a slowed presence's interval).
#[derive(Debug, Clone, Copy)]
struct Next {
    wait: Duration,
    floor: Duration,
}

impl Next {
    fn after(wait: Duration) -> Self {
        Self {
            wait,
            floor: Duration::ZERO,
        }
    }

    /// A wait no ring shortens.
    fn held(wait: Duration) -> Self {
        Self { wait, floor: wait }
    }
}

/// Waits for the next turn, polls once, and says when the one after is.
async fn cycle(
    integ: &Arc<Integ>,
    account: &Arc<Account>,
    next_check: &mut Instant,
    slowed: &mut Option<Duration>,
    last: &mut Option<Instant>,
    errors: &mut u32,
    next: Next,
) -> Next {
    let base = integ.dynamic().poll;
    let planned = Instant::now();
    let due = planned + next.wait;
    loop {
        if blocked(account) {
            account.changed.notified().await;
            continue;
        }
        tokio::select! {
            () = tokio::time::sleep_until(due) => break,
            () = account.ring.notified() => {
                // Sooner, but never more often than the gap, and never before the floor.
                let gap = last.map_or(planned, |at| at + integ.settings.doorbell_gap);
                let earliest = gap.max(planned + next.floor);
                tokio::time::sleep_until(earliest.min(due)).await;
                break;
            }
            () = account.changed.notified() => {}
        }
    }
    if blocked(account) {
        return Next::after(base);
    }
    *last = Some(Instant::now());
    if Instant::now() >= *next_check {
        // A failed read is tried again an hour later (at once in tests with a short day).
        let retry = integ.settings.rotation_every.min(Duration::from_secs(3600));
        *next_check = Instant::now()
            + match rotation::check(integ, account).await {
                Ok(()) => integ.settings.rotation_every,
                Err(e) => {
                    tracing::warn!(code = e.code.as_str(), "token expiry check failed");
                    retry
                }
            };
    }
    let slow_or = |slowed: &Option<Duration>| slowed.map_or(Next::after(base), Next::held);
    let used = account.token();
    match poll_once(integ, account).await {
        Ok(over) => {
            *errors = 0;
            pace(integ, account, slowed, over, base).await;
            slow_or(slowed)
        }
        // A rotation deleted the token this poll began with: poll again with the new one.
        Err(e) if e.code == ErrorCode::CredentialDead && account.token() != used => {
            Next::after(Duration::ZERO)
        }
        Err(e) if e.code == ErrorCode::CredentialDead => {
            dead(integ, account).await;
            Next::after(base)
        }
        Err(e) if e.code == ErrorCode::RateLimited => {
            let asked = Duration::from_secs(u64::from(e.retry_after_secs.unwrap_or(30)));
            let paced = pace(integ, account, slowed, true, base).await;
            Next::held(asked.max(paced))
        }
        // Jira errs (5xx, unreachable): the interval doubles with every failure, and no
        // ring shortens it, so a webhook during an outage polls no faster.
        Err(e) => {
            tracing::warn!(code = e.code.as_str(), "the Jira poll failed");
            let longest = integ.settings.max_interval.max(base);
            let wait = base.saturating_mul(1 << (*errors).min(16)).min(longest);
            *errors = errors.saturating_add(1);
            Next::held(wait.max(slowed.unwrap_or(Duration::ZERO)))
        }
    }
}

fn blocked(account: &Account) -> bool {
    let st = lock(&account.state);
    st.paused || st.dead == Some(st.served_version)
}

/// The budget: past it the interval doubles (at most `max_interval`) and the presence is
/// reported slowed; a cycle that fits again restores both.
async fn pace(
    integ: &Integ,
    account: &Account,
    slowed: &mut Option<Duration>,
    over: bool,
    base: Duration,
) -> Duration {
    if over || account.meter.used() > integ.settings.budget {
        let was = slowed.unwrap_or(base);
        let next = (was * 2).min(integ.settings.max_interval.max(base));
        let first = slowed.is_none();
        *slowed = Some(next);
        if first || next != was {
            report_poll(integ, account, PollState::Slowed, next).await;
        }
        next
    } else {
        if slowed.take().is_some() {
            report_poll(integ, account, PollState::Normal, base).await;
        }
        base
    }
}

async fn report_poll(integ: &Integ, account: &Account, state: PollState, interval: Duration) {
    let Some(core) = integ.core_client() else {
        return;
    };
    let report = PresenceReport {
        presence_id: account.presence_id,
        token: None,
        poll: Some(PollReport {
            state,
            interval_secs: u32::try_from(interval.as_secs()).unwrap_or(u32::MAX),
        }),
    };
    if let Err(e) = core.presence_report(&report).await {
        tracing::warn!(error = %e, "the poll report was not taken");
    }
}

/// The token was refused. A person may just have replaced it, so it has to stay refused past
/// the grace before the core hears of it.
async fn dead(integ: &Integ, account: &Account) {
    let version = account.version();
    let token = account.token();
    tokio::select! {
        () = tokio::time::sleep(integ.settings.dead_grace) => {}
        () = account.changed.notified() => {}
    }
    if account.version() != version || account.token() != token {
        return;
    }
    let probe = integ.jira.session(&token, Some(&account.meter));
    match probe.get("/rest/api/2/myself").await {
        Err(e) if e.code == ErrorCode::CredentialDead => {}
        _ => return,
    }
    let payload = PresenceRemoved {
        presence_id: Some(account.presence_id),
        bot_ref: account.name(),
        reason: PresenceRemovedReason::TokenRevoked,
    };
    let event = InboundEvent::new(
        format!(
            "presence-removed:{}:{}:{version}",
            integ.id, account.presence_id
        ),
        integ.id,
        EventKind::PresenceRemoved,
        model::rfc3339(Utc::now()),
        &payload,
    );
    let Ok(event) = event else { return };
    if let Ok(ack) = integ.sink.post(event).await
        && ack != EventAck::Rejected(ErrorCode::Unavailable)
    {
        lock(&account.state).dead = Some(version);
    }
}

/// One poll's context.
struct Poll<'a> {
    integ: &'a Integ,
    account: &'a Account,
    s: Session<'a>,
    me: User,
    /// No tag older than this is sent: before the attach (or too old to tell).
    attached: DateTime<Utc>,
}

/// What one side of a poll came to.
#[derive(Debug, Default)]
struct Side {
    /// Every event found was decided by the core.
    decided: bool,
    /// The budget ran out; the issues up to here are done.
    over: bool,
    reached: Option<DateTime<Utc>>,
}

/// One poll of both sides. `true` when the budget ran out before the end.
pub async fn poll_once(integ: &Integ, account: &Account) -> R<bool> {
    let token = account.token();
    let s = integ.jira.session(&token, Some(&account.meter));
    let me = account.me(&s).await?;
    let (projects, attached_at) = {
        let st = lock(&account.state);
        (st.projects.clone(), st.attached_at)
    };
    let now = Utc::now();
    let attached = attached_at.map_or(now - MAX_AGE, |a| a - ATTACH_SKEW);
    let poll = Poll {
        integ,
        account,
        s,
        me,
        attached,
    };
    let catchup = TimeDelta::from_std(integ.settings.catchup).unwrap_or(MAX_LAG);
    let start = now - catchup;
    let floor = now - catchup.max(MAX_LAG);
    let cursor = |c: Option<DateTime<Utc>>| c.unwrap_or(start).max(floor);
    let (mentions_from, assignments_from) = {
        let m = lock(&account.memory);
        (cursor(m.mentions), cursor(m.assignments))
    };
    let mut over = false;
    if !projects.is_empty() {
        let side = poll.mentions(&projects, mentions_from - MARGIN).await?;
        over |= side.over;
        lock(&account.memory).mentions = Some(moved(&side, mentions_from, now));
    } else {
        lock(&account.memory).mentions = Some(now);
    }
    let side = poll.assignments(assignments_from - MARGIN).await?;
    over |= side.over;
    lock(&account.memory).assignments = Some(moved(&side, assignments_from, now));
    Ok(over)
}

/// Where a side's cursor goes: to now when everything was decided; to the last issue done when
/// the budget ran out; else nowhere.
fn moved(side: &Side, from: DateTime<Utc>, now: DateTime<Utc>) -> DateTime<Utc> {
    if !side.decided {
        from
    } else if side.over {
        side.reached.map_or(from, |r| r.max(from))
    } else {
        now
    }
}

/// `since` as JQL reads it: in the account's time zone, to the minute. A zone that cannot be
/// read widens the search instead of narrowing it.
pub fn jql_date(since: DateTime<Utc>, zone: Option<&str>) -> String {
    const FORMAT: &str = "%Y/%m/%d %H:%M";
    match zone.and_then(|z| z.parse::<chrono_tz::Tz>().ok()) {
        Some(zone) => since.with_timezone(&zone).format(FORMAT).to_string(),
        None => (since - TimeDelta::hours(14)).format(FORMAT).to_string(),
    }
}

fn quoted(keys: &[String]) -> String {
    keys.iter()
        .map(|k| format!("\"{k}\""))
        .collect::<Vec<_>>()
        .join(",")
}

fn event<T: Serialize>(
    integ: &Integ,
    id: String,
    kind: EventKind,
    at: DateTime<Utc>,
    payload: &T,
) -> R<InboundEvent> {
    InboundEvent::new(id, integ.id, kind, model::rfc3339(at), payload)
        .map_err(|_| OpError::new(ErrorCode::Invalid, "the event could not be built"))
}

fn space(place: &Place) -> Space {
    // Jira project permissions are not public by default, and schemes are not read.
    Space {
        reference: place.project.clone(),
        kind: SpaceKind::Private,
        label: place.project_key.clone(),
        // (C-1226) A project has no member limit (`13 §5.15`).
        member_count: None,
    }
}

fn author(u: &User) -> Author {
    Author {
        reference: u.name.clone(),
        kind: AuthorKind::Person,
        display_name: u.shown().to_owned(),
        email: None,
        email_verified: None,
        handle: inbound::handle_of(&u.name),
    }
}

fn place_of(issue: &Issue) -> Option<Place> {
    let p = issue.fields.project.as_ref()?;
    Some(Place {
        project: p.id.clone(),
        project_key: p.key.clone(),
    })
}

impl Poll<'_> {
    fn over_budget(&self) -> bool {
        self.account.meter.used() >= self.integ.settings.budget
    }

    /// Whether a tag made at `at` is one to send: since the search's start and the attach.
    fn recent(&self, at: Option<DateTime<Utc>>, since: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let at = at.filter(|at| *at >= since)?;
        if at < self.attached {
            metrics::counter!(BEFORE_ATTACH_METRIC).increment(1);
            return None;
        }
        Some(at)
    }

    fn decided(&self, id: &str) -> bool {
        lock(&self.account.memory).sent.contains(id)
    }

    /// Sends one event; `false` when the core made no decision about it.
    async fn send(&self, event: InboundEvent) -> bool {
        let id = event.event_id.clone();
        match self.integ.sink.post(event).await {
            Ok(EventAck::Accepted | EventAck::Duplicate) => {}
            // The core never answered for this event: that is no decision.
            Ok(EventAck::Rejected(ErrorCode::Unavailable)) | Err(_) => return false,
            Ok(EventAck::Rejected(code)) => {
                tracing::warn!(code = code.as_str(), "the core refused a tag");
            }
        }
        let mut m = lock(&self.account.memory);
        if m.sent.len() >= MEMORY_MAX {
            m.sent.clear();
        }
        m.sent.insert(id);
        true
    }

    /// The issues of one search, oldest change first. A project the account cannot browse
    /// fails the whole query on Jira, so the query is retried without it.
    async fn search(&self, jql: &str, fields: &str, start: usize) -> R<(usize, Vec<Issue>)> {
        let start = start.to_string();
        let reply = self
            .s
            .get_q(
                "/rest/api/2/search",
                &[
                    ("jql", jql),
                    ("fields", fields),
                    ("expand", "changelog"),
                    ("startAt", &start),
                    ("maxResults", SEARCH_PAGE),
                ],
            )
            .await?;
        if !reply.ok() {
            return Err(reply.error());
        }
        let page: SearchPage = parse(reply.body)?;
        let issues = page
            .issues
            .into_iter()
            .filter_map(|v| {
                serde_json::from_value(v)
                    .inspect_err(|_| tracing::warn!("an unreadable issue was left alone"))
                    .ok()
            })
            .collect();
        Ok((page.total, issues))
    }

    /// The presence's projects the account can browse.
    async fn browsable(&self, projects: &[String]) -> R<Vec<String>> {
        let list: Vec<model::ProjectRef> = parse(self.s.get("/rest/api/2/project").await?)?;
        Ok(projects
            .iter()
            .filter(|k| list.iter().any(|p| p.key.eq_ignore_ascii_case(k)))
            .cloned()
            .collect())
    }

    async fn mentions(&self, projects: &[String], since: DateTime<Utc>) -> R<Side> {
        let mut keys: Vec<String> = {
            let hidden = &lock(&self.account.memory).hidden;
            projects
                .iter()
                .filter(|k| !hidden.contains(k))
                .cloned()
                .collect()
        };
        let date = jql_date(since, self.me.time_zone.as_deref());
        let mut side = Side {
            decided: true,
            ..Side::default()
        };
        let mut start = 0;
        let mut checked = false;
        let mut pages = 0;
        while !keys.is_empty() && pages < SEARCH_PAGES {
            let jql = format!(
                "project in ({}) AND updated >= \"{date}\" ORDER BY updated ASC",
                quoted(&keys)
            );
            let (total, issues) = match self.search(&jql, MENTION_FIELDS, start).await {
                Ok(found) => found,
                Err(e) if e.code == ErrorCode::Invalid && !checked => {
                    checked = true;
                    let visible = self.browsable(&keys).await?;
                    if visible.len() == keys.len() {
                        return Err(e);
                    }
                    tracing::warn!("some of the agent's projects cannot be browsed");
                    lock(&self.account.memory).hidden = projects
                        .iter()
                        .filter(|k| !visible.contains(k))
                        .cloned()
                        .collect();
                    keys = visible;
                    continue;
                }
                Err(e) => return Err(e),
            };
            pages += 1;
            let count = issues.len();
            for issue in issues {
                if self.over_budget() {
                    side.over = true;
                    return Ok(side);
                }
                let done = self.issue_tags(&issue, since).await?;
                side.decided &= done;
                if side.decided {
                    side.reached = model::time(&issue.fields.updated);
                }
            }
            start += count;
            if count == 0 || start >= total {
                break;
            }
        }
        // Every so often the hidden projects are asked for again.
        if pages > 0 && side.decided && Utc::now().timestamp() % 600 < 30 {
            lock(&self.account.memory).hidden.clear();
        }
        Ok(side)
    }

    /// The mentions of one found issue: in its new description, in edits of it, and in its
    /// comments. `false` when one is still to be decided.
    async fn issue_tags(&self, issue: &Issue, since: DateTime<Utc>) -> R<bool> {
        let (Ok(id), Some(place)) = (issue.id.parse::<u64>(), place_of(issue)) else {
            return Ok(true);
        };
        self.account.remember_place(id, place.clone());
        let mut done = self.description_tags(id, issue, &place, since).await?;
        let updated = &issue.fields.updated;
        if lock(&self.account.memory).read.get(&id) == Some(updated) {
            return Ok(done);
        }
        match self.comment_tags(id, issue, &place, since).await {
            // Jira writes an issue's `updated` to the second, so a read is complete only once
            // that second was over by Jira's own clock: an unchanged `updated` then means
            // nothing new.
            Ok((true, read_at)) => {
                let over = model::time(updated)
                    .zip(read_at)
                    .is_some_and(|(u, at)| at >= u + TimeDelta::seconds(2));
                let mut m = lock(&self.account.memory);
                if over {
                    bounded(&mut m.read);
                    m.read.insert(id, updated.clone());
                }
            }
            Ok((false, _)) => done = false,
            Err(e)
                if matches!(
                    e.code,
                    ErrorCode::CredentialDead | ErrorCode::RateLimited | ErrorCode::Unavailable
                ) =>
            {
                return Err(e);
            }
            // The issue's comments cannot be read at all: it must not hold up the others.
            Err(e) => tracing::warn!(code = e.code.as_str(), "an issue's comments were not read"),
        }
        Ok(done)
    }

    async fn description_tags(
        &self,
        id: u64,
        issue: &Issue,
        place: &Place,
        since: DateTime<Utc>,
    ) -> R<bool> {
        let own = self.account.name();
        let mut done = true;
        let edits = description_edits(&issue.changelog.histories);
        for &(history, item) in &edits {
            let to = item.to_string_value.as_deref().unwrap_or_default();
            let from = item.from_string.as_deref().unwrap_or_default();
            let Some(at) = self.recent(model::time(&history.created), since) else {
                continue;
            };
            if !wiki::mentions_user(to, &own) || wiki::mentions_user(from, &own) {
                continue;
            }
            let Some(by) = history.author.as_ref().filter(|a| !a.is(&self.me)) else {
                continue;
            };
            let event_id = format!("desc:{}:{id}:{}", self.integ.id, history.id);
            done &= self
                .description_event(event_id, id, issue, place, to, by, at)
                .await?;
        }
        // A new issue has no changelog: what its first description said is in the oldest
        // edit's old text, or in the description itself.
        let Some(at) = self.recent(model::time(&issue.fields.created), since) else {
            return Ok(done);
        };
        let first = edits
            .first()
            .map(|(_, i)| i.from_string.clone())
            .unwrap_or_else(|| issue.fields.description.clone())
            .unwrap_or_default();
        let by = issue.fields.creator.as_ref().filter(|c| !c.is(&self.me));
        if let Some(by) = by
            && wiki::mentions_user(&first, &own)
        {
            let event_id = format!("desc:{}:{id}:created", self.integ.id);
            done &= self
                .description_event(event_id, id, issue, place, &first, by, at)
                .await?;
        }
        Ok(done)
    }

    #[allow(clippy::too_many_arguments)]
    async fn description_event(
        &self,
        event_id: String,
        id: u64,
        issue: &Issue,
        place: &Place,
        raw: &str,
        by: &User,
        at: DateTime<Utc>,
    ) -> R<bool> {
        if self.decided(&event_id) {
            return Ok(true);
        }
        let thread = Thread::public(id);
        let (text, mentions) = inbound::tokenize(&self.s, self.account, raw).await;
        let payload = MessagePosted {
            location: Some(place::location(&self.integ.server, issue, None)),
            space: space(place),
            thread_ref: Some(thread.to_string()),
            message_ref: MessageRef::Issue(thread).to_string(),
            author: author(by),
            files: inbound::files(raw, &issue.fields.attachment),
            text,
            mentions,
            bot_mentioned: true,
            addressed_bot_ref: self.account.name(),
        };
        let event = event(self.integ, event_id, EventKind::MessagePosted, at, &payload)?;
        Ok(self.send(event).await)
    }

    /// The tags of the issue's newest comments: whether every one was decided, and when (by
    /// Jira's clock) they were read.
    async fn comment_tags(
        &self,
        id: u64,
        issue: &Issue,
        place: &Place,
        since: DateTime<Utc>,
    ) -> R<(bool, Option<DateTime<Utc>>)> {
        let max = COMMENT_PAGE.to_string();
        let reply = self
            .s
            .get_q(
                &format!("/rest/api/2/issue/{id}/comment"),
                &[
                    ("orderBy", "-created"),
                    ("maxResults", &max),
                    ("startAt", "0"),
                ],
            )
            .await?;
        if !reply.ok() {
            return Err(reply.error());
        }
        let read_at = reply.date;
        let page: CommentPage = parse(reply.body)?;
        let mut comments = page.comments;
        comments.sort_by_key(|c| (model::time(&c.created), c.number()));
        let own = self.account.name();
        let mut done = true;
        for c in &comments {
            let (Some(number), false) = (c.number(), c.by(&self.me)) else {
                continue;
            };
            let created = model::time(&c.created);
            let updated = model::time(&c.updated).or(created);
            let named = wiki::mentions_user(&c.body, &own);
            let before = lock(&self.account.memory).comments.get(&number).copied();
            let remember = |named: bool| {
                let mut m = lock(&self.account.memory);
                bounded(&mut m.comments);
                m.comments.insert(number, named);
            };
            // A tag is new (the comment is) or an edit that adds the name.
            let fresh = created.filter(|at| *at >= since && *at >= self.attached);
            let at = self.recent(updated, since);
            let (Some(at), true, false) = (at, named, before == Some(true)) else {
                remember(named);
                continue;
            };
            let edit = before == Some(false) || fresh.is_none();
            // The words, and so the tag, are the last writer's.
            let Some(by) = c.speaker().filter(|s| !s.is(&self.me)) else {
                remember(true);
                continue;
            };
            // An older comment this process never read: whether it named the account before
            // is unknown, so one the account already answered is left alone.
            if fresh.is_none() && before.is_none() && answered(c, &comments, &self.me) {
                remember(true);
                continue;
            }
            if c.visibility.as_ref().is_some_and(|v| !refs::supported(v)) {
                metrics::counter!(UNSUPPORTED_VISIBILITY_METRIC).increment(1);
                tracing::warn!("a tag in a comment with an unknown restriction was left alone");
                remember(true);
                continue;
            }
            let event_id = if edit {
                format!(
                    "comment:{}:{number}:{}",
                    self.integ.id,
                    at.timestamp_millis()
                )
            } else {
                format!("comment:{}:{number}", self.integ.id)
            };
            if self.decided(&event_id) {
                remember(true);
                continue;
            }
            // A restricted comment is its own conversation, apart from the issue's public one.
            let thread = Thread {
                issue: id,
                visibility: c.visibility.clone(),
            };
            let (text, mentions) = inbound::tokenize(&self.s, self.account, &c.body).await;
            let payload = MessagePosted {
                location: Some(place::location(
                    &self.integ.server,
                    issue,
                    Some(CommentPlace {
                        id: number,
                        visibility: c.visibility.as_ref(),
                    }),
                )),
                space: space(place),
                thread_ref: Some(thread.to_string()),
                message_ref: MessageRef::Comment {
                    issue: id,
                    comment: number,
                    visibility: c.visibility.clone(),
                }
                .to_string(),
                author: author(by),
                files: inbound::files(&c.body, &issue.fields.attachment),
                text,
                mentions,
                bot_mentioned: true,
                addressed_bot_ref: self.account.name(),
            };
            let event = event(self.integ, event_id, EventKind::MessagePosted, at, &payload)?;
            if self.send(event).await {
                remember(true);
            } else {
                done = false;
            }
        }
        Ok((done, read_at))
    }

    async fn assignments(&self, since: DateTime<Utc>) -> R<Side> {
        let jql = format!(
            "assignee = currentUser() AND updated >= \"{}\" ORDER BY updated ASC",
            jql_date(since, self.me.time_zone.as_deref())
        );
        let mut side = Side {
            decided: true,
            ..Side::default()
        };
        let mut start = 0;
        for _ in 0..SEARCH_PAGES {
            let (total, issues) = self.search(&jql, ASSIGN_FIELDS, start).await?;
            let count = issues.len();
            for issue in issues {
                side.decided &= self.assignment_tags(&issue, since).await?;
                if side.decided {
                    side.reached = model::time(&issue.fields.updated);
                }
            }
            start += count;
            if count == 0 || start >= total {
                break;
            }
            if self.over_budget() {
                side.over = true;
                break;
            }
        }
        Ok(side)
    }

    /// Whether a changelog item assigns the issue to the account: its `to` is the user key.
    fn to_me(&self, history: &History) -> bool {
        history.items.iter().any(|i| {
            i.field == "assignee"
                && i.to.as_deref().is_some_and(|to| {
                    if self.me.key.is_empty() {
                        to.eq_ignore_ascii_case(&self.me.name)
                    } else {
                        to == self.me.key
                    }
                })
        })
    }

    async fn assignment_tags(&self, issue: &Issue, since: DateTime<Utc>) -> R<bool> {
        let (Ok(id), Some(place)) = (issue.id.parse::<u64>(), place_of(issue)) else {
            return Ok(true);
        };
        self.account.remember_place(id, place.clone());
        let mut found: Vec<(String, User, DateTime<Utc>)> = Vec::new();
        for history in issue.changelog.histories.iter().filter(|h| self.to_me(h)) {
            let Some(at) = self.recent(model::time(&history.created), since) else {
                continue;
            };
            // A change no person made, or the account's own, wakes nobody.
            if let Some(by) = history.author.as_ref().filter(|a| !a.is(&self.me)) {
                found.push((history.id.clone(), by.clone(), at));
            }
        }
        // An issue created already assigned has no changelog item for it.
        let never_changed = !issue
            .changelog
            .histories
            .iter()
            .any(|h| h.items.iter().any(|i| i.field == "assignee"));
        if never_changed
            && issue
                .fields
                .assignee
                .as_ref()
                .is_some_and(|a| a.is(&self.me))
            && let Some(at) = self.recent(model::time(&issue.fields.created), since)
            && let Some(by) = issue.fields.creator.as_ref().filter(|c| !c.is(&self.me))
        {
            found.push(("created".to_owned(), by.clone(), at));
        }
        let mut done = true;
        for (change, by, at) in found {
            let event_id = format!("assign:{}:{id}:{change}", self.integ.id);
            if self.decided(&event_id) {
                continue;
            }
            let thread = Thread::public(id).to_string();
            let payload = ItemAddressed {
                location: Some(place::location(&self.integ.server, issue, None)),
                space: space(&place),
                thread_ref: thread.clone(),
                item: Item {
                    reference: thread,
                    kind: ItemKind::Issue,
                    title: inbound::title(issue.fields.summary.as_deref()),
                    url: place::issue_url(&self.integ.server, &issue.key),
                },
                actor: author(&by),
                reason: AddressReason::Assigned,
                message_ref: None,
                addressed_bot_ref: self.account.name(),
            };
            let event = event(self.integ, event_id, EventKind::ItemAddressed, at, &payload)?;
            done &= self.send(event).await;
        }
        Ok(done)
    }
}

/// The changes of an issue's description, oldest first, as Jira lists them.
pub(crate) fn description_edits(histories: &[History]) -> Vec<(&History, &model::ChangeItem)> {
    let mut out = Vec::new();
    for h in histories {
        for i in &h.items {
            if i.field == "description" {
                out.push((h, i));
            }
        }
    }
    out
}

/// Whether the account already replied to the person who wrote `c`, after it, to the same
/// readers.
fn answered(c: &Comment, all: &[Comment], me: &User) -> bool {
    // Its writer, or whoever edited it.
    let openings: Vec<String> = [c.author.as_ref(), c.speaker()]
        .into_iter()
        .flatten()
        .map(|u| format!("[~{}]", u.name.to_lowercase()))
        .collect();
    let after = model::time(&c.created);
    all.iter().any(|a| {
        let body = a.body.trim_start().to_lowercase();
        a.by(me)
            && model::time(&a.created) > after
            && a.visibility == c.visibility
            && openings.iter().any(|o| body.starts_with(o))
    })
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn jql_dates_are_in_the_accounts_zone() {
        let at = model::time("2026-11-28T23:30:59.000+0000").unwrap();
        assert_eq!(jql_date(at, Some("Etc/UTC")), "2026/11/28 23:30");
        assert_eq!(jql_date(at, Some("Europe/Zurich")), "2026/11/29 00:30");
        assert_eq!(jql_date(at, Some("America/New_York")), "2026/11/28 18:30");
        // Unreadable: far enough back for any zone.
        assert_eq!(jql_date(at, Some("Mars/Olympus")), "2026/11/28 09:30");
        assert_eq!(jql_date(at, None), "2026/11/28 09:30");
    }
}
