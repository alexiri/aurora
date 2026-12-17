//! A wiremock Jira Data Center with state, for the Jira connector's tests and the conformance
//! suite (docs/27 §Tests). Its answers follow Atlassian's published Data Center REST reference
//! (docs.atlassian.com/software/jira/docs/api/REST/9.17.0/: serverInfo, myself, project,
//! search, issue, comment, comment properties, user, attachment) and "Using Personal Access
//! Tokens" (confluence.atlassian.com/enterprise/using-personal-access-tokens-1026032365.html).
//! Where those pages are silent (the token list and delete, the token fields, the refusal
//! bodies, `expand=properties`), the shapes are the ones a Jira Software Data Center 10.3.28
//! gave in the real check (docs/27 §The real check).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Utc};
use serde_json::{Value, json};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// The integration's `server_url`.
pub const SERVER: &str = "https://tracker.test";
/// Jira's default comment length limit.
pub const TEXT_LIMIT: usize = 32_767;

#[derive(Debug, Clone)]
pub struct JiraUser {
    pub name: String,
    pub key: String,
    pub display_name: String,
    pub time_zone: String,
}

#[derive(Debug, Clone)]
pub struct JiraToken {
    pub id: u64,
    pub value: String,
    pub user: String,
    pub name: String,
    /// As Jira writes it (`…+00:00`); `None`: the key is left out of the list.
    pub expiring_at: Option<String>,
    pub active: bool,
}

#[derive(Debug, Clone)]
pub struct JiraProject {
    pub id: u64,
    pub key: String,
    pub visible: bool,
}

#[derive(Debug, Clone)]
pub struct ChangeItem {
    pub field: String,
    pub from: Option<String>,
    pub from_string: Option<String>,
    pub to: Option<String>,
    pub to_string: Option<String>,
}

#[derive(Debug, Clone)]
pub struct History {
    pub id: u64,
    pub author: String,
    pub created: DateTime<Utc>,
    pub items: Vec<ChangeItem>,
}

#[derive(Debug, Clone)]
pub struct JiraIssue {
    pub id: u64,
    pub key: String,
    pub project: u64,
    pub summary: String,
    pub description: Option<String>,
    pub creator: Option<String>,
    pub reporter: Option<String>,
    pub assignee: Option<String>,
    pub created: DateTime<Utc>,
    pub updated: DateTime<Utc>,
    pub histories: Vec<History>,
    /// `(id, file name, bytes)`.
    pub attachments: Vec<(u64, String, Vec<u8>)>,
    /// The status's name and its category key (`new`, `indeterminate`, `done`).
    pub status: String,
    pub status_category: String,
    /// The steps the workflow offers from the current status.
    pub transitions: Vec<JiraTransition>,
}

/// One workflow step an issue is offered.
#[derive(Debug, Clone)]
pub struct JiraTransition {
    pub id: String,
    pub name: String,
    pub to_name: String,
    pub to_category: String,
    /// What the step's screen asks for (`expand=transitions.fields`): field id → its schema.
    pub fields: Value,
}

#[derive(Debug, Clone)]
pub struct JiraComment {
    pub id: u64,
    pub issue: u64,
    pub author: String,
    pub body: String,
    pub created: DateTime<Utc>,
    pub updated: DateTime<Utc>,
    /// `(type, value)`.
    pub visibility: Option<(String, String)>,
    pub properties: BTreeMap<String, Value>,
    /// Who last wrote the body (`updateAuthor`); `None` leaves it out.
    pub update_author: Option<String>,
}

/// How a token route answers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TokenRoute {
    #[default]
    Works,
    /// Answers this status and changes nothing.
    Refused(u16),
    /// A success whose body cannot be read.
    Unreadable,
}

#[derive(Debug, Default)]
pub struct JiraState {
    pub users: BTreeMap<String, JiraUser>,
    pub tokens: Vec<JiraToken>,
    pub projects: BTreeMap<u64, JiraProject>,
    pub issues: Vec<JiraIssue>,
    pub comments: Vec<JiraComment>,
    pub create_token: TokenRoute,
    pub list_tokens: TokenRoute,
    pub delete_token: TokenRoute,
    /// The longest lifetime a new token may ask for, in days.
    pub max_lifetime_days: Option<i64>,
    /// An asked-for changelog is left out of the answer.
    pub no_changelog: bool,
    /// An issue's changelog is cut to its first so many entries (`total` says how many there
    /// are).
    pub changelog_limit: Option<usize>,
    /// Group comment visibility is off by default on Data Center.
    pub groups_enabled: bool,
    /// Roles and groups a comment may be restricted to; each only for its listed members.
    pub roles: Vec<(String, Vec<String>)>,
    pub groups: Vec<(String, Vec<String>)>,
    /// A server that takes a restricted comment and stores it without the restriction.
    pub ignores_visibility: bool,
    /// Comment properties are not supported (the route answers 404).
    pub no_properties: bool,
    /// A made transition is answered with this success status instead of `204`.
    pub transition_ok: Option<u16>,
    pub deployment_type: Option<String>,
    /// Names whose lookup fails with 500.
    pub lookup_broken: bool,
    /// `(method, path fragment, status, body, times)`.
    pub failures: Vec<(String, String, u16, Value, u32)>,
    /// `(method, path fragment, how long)`: the next matching request is judged at once and
    /// answered that much later.
    pub delays: Vec<(String, String, std::time::Duration)>,
    /// `(method, path with query, the token's user, body)` of every request.
    pub requests: Vec<(String, String, Option<String>, String)>,
    next: u64,
    ticks: i64,
    /// The day "today" is for token expiry.
    pub today: Option<NaiveDate>,
}

/// `2026-11-28T22:52:19.885+0000`, as Jira writes issue and comment times.
pub fn jira_time(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%S%.3f+0000").to_string()
}

impl JiraState {
    pub fn id(&mut self) -> u64 {
        self.next += 1;
        1000 + self.next
    }

    /// Now, a millisecond apart so what is made later sorts later.
    pub fn now(&mut self) -> DateTime<Utc> {
        self.ticks += 1;
        Utc::now() + Duration::milliseconds(self.ticks)
    }

    pub fn today(&self) -> NaiveDate {
        self.today.unwrap_or_else(|| Utc::now().date_naive())
    }

    /// A token of `user` expiring in `days` (`None`: never, which Jira writes as the year
    /// 9999).
    pub fn new_token(&mut self, user: &str, name: &str, days: Option<i64>) -> JiraToken {
        let id = self.id();
        let expiring_at = Some(match days {
            Some(d) => (self.today() + Duration::days(d))
                .and_hms_opt(0, 0, 0)
                .map(|t| {
                    Utc.from_utc_datetime(&t)
                        .to_rfc3339_opts(SecondsFormat::Millis, false)
                })
                .unwrap_or_default(),
            None => "9999-12-31T00:00:00.000+00:00".to_owned(),
        });
        let token = JiraToken {
            id,
            value: format!("jira-fake-pat-{id}"),
            user: user.to_owned(),
            name: name.to_owned(),
            expiring_at,
            active: true,
        };
        self.tokens.push(token.clone());
        token
    }

    pub fn tokens_of(&self, user: &str) -> Vec<&JiraToken> {
        self.tokens
            .iter()
            .filter(|t| t.user == user && t.active)
            .collect()
    }

    fn user_of(&self, token: &str) -> Option<String> {
        self.tokens
            .iter()
            .find(|t| t.active && t.value == token)
            .map(|t| t.user.clone())
    }

    pub fn add_issue(
        &mut self,
        id: u64,
        key: &str,
        project: u64,
        summary: &str,
        description: &str,
        creator: &str,
    ) {
        let created = self.now() - Duration::hours(1);
        self.issues.push(JiraIssue {
            id,
            key: key.to_owned(),
            project,
            summary: summary.to_owned(),
            description: Some(description.to_owned()).filter(|d| !d.is_empty()),
            creator: Some(creator.to_owned()),
            reporter: Some(creator.to_owned()),
            assignee: None,
            created,
            updated: created,
            histories: Vec::new(),
            attachments: Vec::new(),
            status: "In Progress".into(),
            status_category: "indeterminate".into(),
            transitions: Vec::new(),
        });
    }

    /// Puts `issue` in a status of `category` and offers it `transitions`.
    pub fn workflow(
        &mut self,
        issue: u64,
        status: &str,
        category: &str,
        transitions: Vec<JiraTransition>,
    ) {
        if let Some(i) = self.issue_mut(issue) {
            i.status = status.to_owned();
            i.status_category = category.to_owned();
            i.transitions = transitions;
        }
    }

    /// `actor` takes `issue` through transition `id`: the status changes, the history says so.
    pub fn transition(&mut self, issue: u64, actor: &str, id: &str) -> bool {
        let Some(i) = self.issue(issue) else {
            return false;
        };
        let Some(t) = i.transitions.iter().find(|t| t.id == id).cloned() else {
            return false;
        };
        let from = i.status.clone();
        if let Some(i) = self.issue_mut(issue) {
            i.status = t.to_name.clone();
            i.status_category = t.to_category.clone();
        }
        self.change(
            issue,
            actor,
            ChangeItem {
                field: "status".into(),
                from: None,
                from_string: Some(from),
                to: None,
                to_string: Some(t.to_name),
            },
        );
        true
    }

    /// A new issue made now, with whatever it names at creation.
    pub fn create_issue_now(
        &mut self,
        id: u64,
        key: &str,
        project: u64,
        description: &str,
        creator: &str,
        assignee: Option<&str>,
    ) {
        self.add_issue(id, key, project, key, description, creator);
        let now = self.now();
        if let Some(i) = self.issue_mut(id) {
            i.created = now;
            i.updated = now;
            i.assignee = assignee.map(str::to_owned);
        }
    }

    pub fn issue(&self, id: u64) -> Option<&JiraIssue> {
        self.issues.iter().find(|i| i.id == id)
    }

    pub fn issue_mut(&mut self, id: u64) -> Option<&mut JiraIssue> {
        self.issues.iter_mut().find(|i| i.id == id)
    }

    fn touch(&mut self, issue: u64) -> DateTime<Utc> {
        let now = self.now();
        if let Some(i) = self.issue_mut(issue) {
            i.updated = now;
        }
        now
    }

    pub fn comment(&mut self, issue: u64, author: &str, body: &str) -> u64 {
        self.comment_visible(issue, author, body, None)
    }

    pub fn comment_visible(
        &mut self,
        issue: u64,
        author: &str,
        body: &str,
        visibility: Option<(&str, &str)>,
    ) -> u64 {
        let id = self.id();
        let now = self.touch(issue);
        self.comments.push(JiraComment {
            id,
            issue,
            author: author.to_owned(),
            body: body.to_owned(),
            created: now,
            updated: now,
            visibility: visibility.map(|(t, v)| (t.to_owned(), v.to_owned())),
            properties: BTreeMap::new(),
            update_author: Some(author.to_owned()),
        });
        id
    }

    /// A person edits a comment.
    /// `editor` (anyone with the permission, not only the writer) edits a comment.
    pub fn edit_comment_by(&mut self, id: u64, editor: &str, body: &str) {
        self.edit_comment(id, body);
        if let Some(c) = self.comments.iter_mut().find(|c| c.id == id) {
            c.update_author = Some(editor.to_owned());
        }
    }

    pub fn edit_comment(&mut self, id: u64, body: &str) {
        let Some(issue) = self.comments.iter().find(|c| c.id == id).map(|c| c.issue) else {
            return;
        };
        let now = self.touch(issue);
        if let Some(c) = self.comments.iter_mut().find(|c| c.id == id) {
            c.body = body.to_owned();
            c.updated = now;
        }
    }

    pub fn comment_of(&self, id: u64) -> Option<&JiraComment> {
        self.comments.iter().find(|c| c.id == id)
    }

    pub fn comments_on(&self, issue: u64) -> Vec<JiraComment> {
        self.comments
            .iter()
            .filter(|c| c.issue == issue)
            .cloned()
            .collect()
    }

    fn change(&mut self, issue: u64, author: &str, item: ChangeItem) -> u64 {
        let id = self.id();
        let now = self.touch(issue);
        if let Some(i) = self.issue_mut(issue) {
            i.histories.push(History {
                id,
                author: author.to_owned(),
                created: now,
                items: vec![item],
            });
        }
        id
    }

    /// `actor` assigns `issue` to `assignee`: a changelog item whose `to` is the user key.
    pub fn assign(&mut self, issue: u64, actor: &str, assignee: &str) -> u64 {
        let key = self.users.get(assignee).map(|u| u.key.clone());
        if let Some(i) = self.issue_mut(issue) {
            i.assignee = Some(assignee.to_owned());
        }
        self.change(
            issue,
            actor,
            ChangeItem {
                field: "assignee".into(),
                from: None,
                from_string: None,
                to: key,
                to_string: Some(assignee.to_uppercase()),
            },
        )
    }

    pub fn edit_description(&mut self, issue: u64, actor: &str, description: &str) -> u64 {
        let before = self.issue(issue).and_then(|i| i.description.clone());
        if let Some(i) = self.issue_mut(issue) {
            i.description = Some(description.to_owned());
        }
        self.change(
            issue,
            actor,
            ChangeItem {
                field: "description".into(),
                from: None,
                from_string: before,
                to: None,
                to_string: Some(description.to_owned()),
            },
        )
    }

    /// Searches made so far (each poll starts with them).
    pub fn searches(&self) -> usize {
        self.requests
            .iter()
            .filter(|(m, p, _, _)| {
                m == "GET" && p.starts_with("/rest/api/2/search") && p.contains("currentUser")
            })
            .count()
    }

    pub fn count(&self, method: &str, fragment: &str) -> usize {
        self.requests
            .iter()
            .filter(|(m, p, _, _)| m == method && p.contains(fragment))
            .count()
    }

    pub fn fail(&mut self, method: &str, fragment: &str, status: u16, body: Value, times: u32) {
        self.failures
            .push((method.into(), fragment.into(), status, body, times));
    }

    fn user_json(&self, name: &str) -> Value {
        match self.users.get(name) {
            Some(u) => json!({
                "self": format!("{SERVER}/rest/api/2/user?username={}", u.name),
                "name": u.name, "key": u.key, "displayName": u.display_name,
                "active": true, "timeZone": u.time_zone,
            }),
            None => Value::Null,
        }
    }

    pub fn comment_json(&self, c: &JiraComment, properties: bool) -> Value {
        let mut out = json!({
            "self": format!("{SERVER}/rest/api/2/issue/{}/comment/{}", c.issue, c.id),
            "id": c.id.to_string(),
            "author": self.user_json(&c.author),
            "body": c.body,
            "created": jira_time(c.created),
            "updated": jira_time(c.updated),
        });
        if let Some(editor) = &c.update_author {
            out["updateAuthor"] = self.user_json(editor);
        }
        if let Some((kind, value)) = &c.visibility {
            out["visibility"] = json!({"type": kind, "value": value});
        }
        if properties {
            out["properties"] = Value::Array(
                c.properties
                    .iter()
                    .map(|(k, v)| json!({"key": k, "value": v}))
                    .collect(),
            );
        }
        out
    }

    /// Whether `user` may read `c`.
    pub fn reads(&self, user: &str, c: &JiraComment) -> bool {
        match &c.visibility {
            None => true,
            Some((kind, value)) => {
                let list = if kind == "role" {
                    &self.roles
                } else {
                    &self.groups
                };
                list.iter()
                    .any(|(n, members)| n == value && members.iter().any(|m| m == user))
            }
        }
    }

    fn issue_json(&self, i: &JiraIssue, fields: &[&str], changelog: bool) -> Value {
        let project = self.projects.get(&i.project);
        // Jira writes an issue's times to the second.
        let second = |t: DateTime<Utc>| t.format("%Y-%m-%dT%H:%M:%S.000+0000").to_string();
        let all = json!({
            "summary": i.summary,
            "description": i.description,
            "creator": i.creator.as_deref().map(|n| self.user_json(n)),
            "reporter": i.reporter.as_deref().map(|n| self.user_json(n)),
            "assignee": i.assignee.as_deref().map(|n| self.user_json(n)),
            "created": second(i.created),
            "updated": second(i.updated),
            "project": project.map(|p| json!({"id": p.id.to_string(), "key": p.key,
                "name": format!("{} project", p.key)})),
            "issuetype": {"name": "Task"},
            "status": {"name": i.status, "statusCategory": {"key": i.status_category}},
            "attachment": i.attachments.iter().map(|(id, name, bytes)| self.attachment_json(*id, name, bytes.len())).collect::<Vec<_>>(),
        });
        let mut shown = serde_json::Map::new();
        for (k, v) in all.as_object().into_iter().flatten() {
            if fields.is_empty() || fields.contains(&k.as_str()) {
                shown.insert(k.clone(), v.clone());
            }
        }
        let mut out = json!({"id": i.id.to_string(), "key": i.key, "fields": shown});
        if changelog && !self.no_changelog {
            let histories: Vec<Value> = i
                .histories
                .iter()
                .take(self.changelog_limit.unwrap_or(usize::MAX))
                .map(|h| {
                    json!({
                        "id": h.id.to_string(),
                        "author": self.user_json(&h.author),
                        "created": jira_time(h.created),
                        "items": h.items.iter().map(|x| json!({
                            "field": x.field, "fieldtype": "jira",
                            "from": x.from, "fromString": x.from_string,
                            "to": x.to, "toString": x.to_string,
                        })).collect::<Vec<_>>(),
                    })
                })
                .collect();
            out["changelog"] = json!({"startAt": 0, "maxResults": histories.len(),
                "total": i.histories.len(), "histories": histories});
        }
        out
    }

    fn attachment_json(&self, id: u64, name: &str, size: usize) -> Value {
        json!({"id": id.to_string(), "filename": name, "size": size, "mimeType": "text/plain",
            "content": format!("{SERVER}/secure/attachment/{id}/{name}")})
    }
}

fn lock(m: &Mutex<JiraState>) -> MutexGuard<'_, JiraState> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Responder(Arc<Mutex<JiraState>>);

fn ok(v: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(v)
}

fn created(v: Value) -> ResponseTemplate {
    ResponseTemplate::new(201).set_body_json(v)
}

fn no_content() -> ResponseTemplate {
    ResponseTemplate::new(204)
}

/// Jira's error body.
pub fn errors(messages: &[&str], fields: Value) -> Value {
    json!({"errorMessages": messages, "errors": fields})
}

fn refused(status: u16, messages: &[&str], fields: Value) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(errors(messages, fields))
}

fn unauthorized() -> ResponseTemplate {
    ResponseTemplate::new(401).set_body_raw(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><status><status-code>401</status-code>\
         <message>Client must be authenticated to access this resource.</message></status>",
        "application/xml",
    )
}

fn body(r: &Request) -> Value {
    serde_json::from_slice(&r.body).unwrap_or(Value::Null)
}

fn query(r: &Request) -> HashMap<String, String> {
    r.url.query_pairs().into_owned().collect()
}

impl Respond for Responder {
    fn respond(&self, r: &Request) -> ResponseTemplate {
        let mut st = lock(&self.0);
        let method = r.method.to_string();
        // A server below a base path serves the same routes.
        let full = r.url.path().to_owned();
        let path = ["/rest/", "/secure/"]
            .iter()
            .filter_map(|m| full.find(m))
            .min()
            .map_or(full.clone(), |i| full[i..].to_owned());
        let token = r
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::to_owned);
        let user = token.as_deref().and_then(|t| st.user_of(t));
        let shown = match r.url.query() {
            Some(_) => {
                let q: Vec<String> = r
                    .url
                    .query_pairs()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect();
                format!("{path}?{}", q.join("&"))
            }
            None => path.clone(),
        };
        st.requests.push((
            method.clone(),
            shown.clone(),
            user.clone(),
            String::from_utf8_lossy(&r.body).into_owned(),
        ));
        let delay = st
            .delays
            .iter()
            .position(|d| d.0 == method && shown.contains(&d.1))
            .map(|i| st.delays.remove(i).2);
        let reply = answer(&mut st, user, &method, &path, &shown, r);
        match delay {
            Some(d) => reply.set_delay(d),
            None => reply,
        }
    }
}

fn answer(
    st: &mut JiraState,
    user: Option<String>,
    method: &str,
    path: &str,
    shown: &str,
    r: &Request,
) -> ResponseTemplate {
    if let Some(f) = st
        .failures
        .iter_mut()
        .find(|f| f.4 > 0 && f.0 == method && shown.contains(&f.1))
    {
        f.4 -= 1;
        let (status, answer) = (f.2, f.3.clone());
        let mut t = ResponseTemplate::new(status).set_body_json(answer);
        if status == 429 || status == 503 {
            t = t.insert_header("Retry-After", "7");
        }
        return t;
    }
    if path == "/rest/api/2/serverInfo" {
        // A private server answers nothing to a stranger; a bad token is refused.
        let Some(_) = user else {
            return unauthorized();
        };
        let mut info = json!({"baseUrl": SERVER, "version": "10.3.28",
                "versionNumbers": [10, 3, 28], "buildNumber": 10030028, "serverTitle": "Jira"});
        info["deploymentType"] = json!(
            st.deployment_type
                .clone()
                .unwrap_or_else(|| "Server".to_owned())
        );
        return ok(info);
    }
    let Some(user) = user else {
        return unauthorized();
    };
    route(st, &user, method, path, r)
}

fn route(
    st: &mut JiraState,
    user: &str,
    method: &str,
    path: &str,
    r: &Request,
) -> ResponseTemplate {
    let q = query(r);
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (method, parts.as_slice()) {
        ("GET", ["rest", "api", "2", "myself"]) => ok(st.user_json(user)),
        ("GET", ["rest", "api", "2", "project"]) => ok(Value::Array(
            st.projects
                .values()
                .filter(|p| p.visible)
                .map(|p| json!({"id": p.id.to_string(), "key": p.key, "name": format!("Project {}", p.key)}))
                .collect(),
        )),
        ("GET", ["rest", "api", "2", "search"]) => search(st, user, &q),
        ("GET", ["rest", "api", "2", "issue", issue]) => match issue_by(st, issue) {
            Some(i) => {
                let fields: Vec<&str> = q.get("fields").map(|f| f.split(',').collect()).unwrap_or_default();
                let changelog = q.get("expand").is_some_and(|e| e.contains("changelog"));
                ok(st.issue_json(&i, &fields, changelog))
            }
            None => refused(404, &["Issue Does Not Exist"], json!({})),
        },
        ("GET", ["rest", "api", "2", "issue", issue, "transitions"]) => match issue_by(st, issue) {
            Some(i) => {
                let fields = q.get("expand").is_some_and(|e| e.contains("transitions.fields"));
                ok(json!({"transitions": i.transitions.iter().map(|t| {
                    let mut v = json!({"id": t.id, "name": t.name, "to": {
                        "name": t.to_name, "statusCategory": {"key": t.to_category}}});
                    if fields {
                        v["fields"] = t.fields.clone();
                    }
                    v
                }).collect::<Vec<_>>()}))
            }
            None => refused(404, &["Issue Does Not Exist"], json!({})),
        },
        ("POST", ["rest", "api", "2", "issue", issue, "transitions"]) => match issue_by(st, issue) {
            Some(i) => {
                let b = body(r);
                let id = b.pointer("/transition/id").and_then(Value::as_str).unwrap_or("");
                if st.transition(i.id, user, id) {
                    match st.transition_ok {
                        Some(status) => ResponseTemplate::new(status).set_body_json(json!({})),
                        None => no_content(),
                    }
                } else {
                    refused(400, &["Transition is not valid"], json!({}))
                }
            }
            None => refused(404, &["Issue Does Not Exist"], json!({})),
        },
        ("GET", ["rest", "api", "2", "issue", issue, "comment"]) => match issue_by(st, issue) {
            Some(i) => {
                let mut list: Vec<JiraComment> = st
                    .comments_on(i.id)
                    .into_iter()
                    .filter(|c| st.reads(user, c))
                    .collect();
                list.sort_by_key(|c| (c.created, c.id));
                if q.get("orderBy").is_some_and(|o| o == "-created") {
                    list.reverse();
                }
                let start: usize = q.get("startAt").and_then(|s| s.parse().ok()).unwrap_or(0);
                let max: usize = q.get("maxResults").and_then(|s| s.parse().ok()).unwrap_or(50);
                let total = list.len();
                let properties = q.get("expand").is_some_and(|e| e.contains("properties"))
                    && !st.no_properties;
                let page: Vec<Value> = list
                    .iter()
                    .skip(start)
                    .take(max)
                    .map(|c| st.comment_json(c, properties))
                    .collect();
                ok(json!({"startAt": start, "maxResults": max, "total": total, "comments": page}))
            }
            None => refused(404, &["Issue Does Not Exist"], json!({})),
        },
        ("POST", ["rest", "api", "2", "issue", issue, "comment"]) => match issue_by(st, issue) {
            Some(i) => post_comment(st, user, i.id, &body(r)),
            None => refused(404, &["Issue Does Not Exist"], json!({})),
        },
        (_, ["rest", "api", "2", "issue", issue, "comment", comment]) => {
            let found = comment
                .parse::<u64>()
                .ok()
                .and_then(|id| st.comment_of(id).cloned())
                .filter(|c| issue.parse() == Ok(c.issue) && st.reads(user, c));
            let Some(c) = found else {
                return refused(
                    404,
                    &[&format!("Can not find a comment for the id: {comment}.")],
                    json!({}),
                );
            };
            match method {
                "GET" => ok(st.comment_json(&c, false)),
                "PUT" => put_comment(st, user, &c, &body(r)),
                "DELETE" => {
                    st.comments.retain(|x| x.id != c.id);
                    st.touch(c.issue);
                    no_content()
                }
                _ => ResponseTemplate::new(405),
            }
        }
        ("PUT", ["rest", "api", "2", "comment", comment, "properties", key]) if !st.no_properties => {
            let value = body(r);
            match st.comments.iter_mut().find(|c| comment.parse() == Ok(c.id)) {
                Some(c) if c.author == user => {
                    c.properties.insert((*key).to_owned(), value);
                    ResponseTemplate::new(201)
                }
                Some(_) => refused(403, &["You do not have the permission to edit this comment."], json!({})),
                None => refused(404, &["No comment"], json!({})),
            }
        }
        ("GET", ["rest", "api", "2", "user"]) => {
            if st.lookup_broken {
                return ResponseTemplate::new(500);
            }
            let name = q.get("username").map(|s| s.to_lowercase()).unwrap_or_default();
            match st.users.keys().find(|n| n.to_lowercase() == name) {
                Some(n) => ok(st.user_json(n)),
                None => refused(404, &[&format!("The user named '{name}' does not exist")], json!({})),
            }
        }
        ("GET", ["rest", "api", "2", "user", "search"]) => {
            let name = q.get("username").map(|s| s.to_lowercase()).unwrap_or_default();
            ok(Value::Array(
                st.users
                    .keys()
                    .filter(|n| n.to_lowercase().contains(&name))
                    .map(|n| st.user_json(n))
                    .collect(),
            ))
        }
        ("GET", ["rest", "api", "2", "attachment", id]) => {
            let found = st.issues.iter().flat_map(|i| &i.attachments).find(|a| id.parse() == Ok(a.0));
            match found {
                Some((id, name, bytes)) => ok(st.attachment_json(*id, name, bytes.len())),
                None => refused(404, &["The attachment does not exist."], json!({})),
            }
        }
        ("GET", ["secure", "attachment", id, _name]) => {
            match st.issues.iter().flat_map(|i| &i.attachments).find(|a| id.parse() == Ok(a.0)) {
                Some(a) => ResponseTemplate::new(200).set_body_raw(a.2.clone(), "text/plain"),
                None => ResponseTemplate::new(404),
            }
        }
        ("GET", ["rest", "pat", "latest", "tokens"]) => match st.list_tokens {
            TokenRoute::Refused(status) => refused(status, &["no"], json!({})),
            TokenRoute::Unreadable => ResponseTemplate::new(200).set_body_string("<html></html>"),
            TokenRoute::Works => ok(Value::Array(
                st.tokens_of(user)
                    .iter()
                    .map(|t| token_json(t))
                    .collect(),
            )),
        },
        ("POST", ["rest", "pat", "latest", "tokens"]) => create_token(st, user, &body(r)),
        ("DELETE", ["rest", "pat", "latest", "tokens", id]) => match st.delete_token {
            TokenRoute::Refused(status) => refused(status, &["no"], json!({})),
            _ => {
                // 204 also for an id that does not exist.
                if let Some(t) = st
                    .tokens
                    .iter_mut()
                    .find(|t| id.parse() == Ok(t.id) && t.user == user)
                {
                    t.active = false;
                }
                no_content()
            }
        },
        _ => ResponseTemplate::new(404),
    }
}

fn token_json(t: &JiraToken) -> Value {
    let mut v = json!({"id": t.id, "name": t.name, "createdAt": "2026-11-28T00:00:00.000+00:00"});
    if let Some(e) = &t.expiring_at {
        v["expiringAt"] = json!(e);
    }
    v
}

fn create_token(st: &mut JiraState, user: &str, b: &Value) -> ResponseTemplate {
    let failure = |status: u16, error: &str| {
        ResponseTemplate::new(status).set_body_json(
            json!({"exception": "java.lang.IllegalArgumentException", "error": error}),
        )
    };
    if let TokenRoute::Refused(status) = st.create_token {
        return failure(status, "no");
    }
    let name = b["name"].as_str().unwrap_or_default();
    if name.is_empty() || name.chars().count() > 40 {
        return failure(400, "Token name can not be greater than 40 characters");
    }
    let days = b["expirationDuration"].as_i64();
    if let (Some(d), Some(max)) = (days, st.max_lifetime_days)
        && d > max
    {
        return failure(
            400,
            &format!("Token expiry length cannot exceed {max} days"),
        );
    }
    if st.tokens_of(user).len() >= 10 {
        return failure(
            403,
            "You can't create more than 10 tokens. Delete one of your existing tokens to create a new one.",
        );
    }
    let token = st.new_token(user, name, days);
    if st.create_token == TokenRoute::Unreadable {
        return ResponseTemplate::new(201)
            .set_body_json(json!({"id": token.id, "name": token.name}));
    }
    let mut v = token_json(&token);
    v["rawToken"] = json!(token.value);
    created(v)
}

/// The visibility a comment body asks for, checked as Jira checks it. `Ok(None)`: no key or
/// `null`.
fn visibility_of(
    st: &JiraState,
    user: &str,
    v: &Value,
) -> Result<Option<(String, String)>, Box<ResponseTemplate>> {
    let Some(v) = v.get("visibility").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let level = |message: &str| Box::new(refused(400, &[], json!({"commentLevel": message})));
    let kind = v["type"].as_str().unwrap_or_default();
    let value = v["value"].as_str().unwrap_or_default();
    let list = match kind {
        "role" => &st.roles,
        "group" if st.groups_enabled => &st.groups,
        "group" => return Err(level("Group level visibility has been disabled.")),
        _ => return Err(Box::new(ResponseTemplate::new(400))),
    };
    match list.iter().find(|(n, _)| n == value) {
        None => Err(level(&format!("Role with id: {value} does not exist."))),
        Some((_, members)) if !members.iter().any(|m| m == user) => Err(level(&format!(
            "You are currently not a member of the {kind}: {value}."
        ))),
        Some(_) => Ok(Some((kind.to_owned(), value.to_owned()))),
    }
}

fn check_body(b: &Value) -> Result<&str, Box<ResponseTemplate>> {
    let refuse = |message: &str| Box::new(refused(400, &[], json!({"comment": message})));
    let text = b["body"].as_str().unwrap_or_default();
    if text.is_empty() {
        return Err(refuse("Comment body can not be empty!"));
    }
    if text.chars().count() > TEXT_LIMIT {
        return Err(refuse(
            "The entered text is too long. It exceeds the allowed limit of 32767 characters.",
        ));
    }
    Ok(text)
}

fn post_comment(st: &mut JiraState, user: &str, issue: u64, b: &Value) -> ResponseTemplate {
    let text = match check_body(b) {
        Ok(t) => t.to_owned(),
        Err(e) => return *e,
    };
    let visibility = match visibility_of(st, user, b) {
        Ok(v) => v.filter(|_| !st.ignores_visibility),
        Err(e) => return *e,
    };
    let id = st.comment_visible(
        issue,
        user,
        &text,
        visibility.as_ref().map(|(t, v)| (t.as_str(), v.as_str())),
    );
    match st.comment_of(id) {
        Some(c) => created(st.comment_json(c, false)),
        None => ResponseTemplate::new(500),
    }
}

/// As the real server: no `visibility` key keeps the restriction; `null` removes it.
fn put_comment(st: &mut JiraState, user: &str, c: &JiraComment, b: &Value) -> ResponseTemplate {
    if c.author != user {
        return refused(
            403,
            &["You do not have the permission to edit this comment."],
            json!({}),
        );
    }
    let text = match check_body(b) {
        Ok(t) => t.to_owned(),
        Err(e) => return *e,
    };
    let visibility = match b.get("visibility") {
        None => c.visibility.clone(),
        Some(_) => match visibility_of(st, user, b) {
            Ok(v) => v.filter(|_| !st.ignores_visibility),
            Err(e) => return *e,
        },
    };
    st.edit_comment_by(c.id, user, &text);
    if let Some(x) = st.comments.iter_mut().find(|x| x.id == c.id) {
        x.visibility = visibility;
    }
    match st.comment_of(c.id) {
        Some(c) => ok(st.comment_json(c, false)),
        None => ResponseTemplate::new(500),
    }
}

fn issue_by(st: &JiraState, id_or_key: &str) -> Option<JiraIssue> {
    st.issues
        .iter()
        .find(|i| i.id.to_string() == id_or_key || i.key == id_or_key)
        .cloned()
}

/// The two JQL queries the connector writes.
fn search(st: &mut JiraState, user: &str, q: &HashMap<String, String>) -> ResponseTemplate {
    let jql = q.get("jql").cloned().unwrap_or_default();
    let since = jql
        .split_once("updated >= \"")
        .and_then(|(_, rest)| rest.split('"').next())
        .and_then(|s| NaiveDateTime::parse_from_str(s, "%Y/%m/%d %H:%M").ok());
    let Some(since) = since else {
        return refused(400, &["Error in the JQL Query"], json!({}));
    };
    // Read in the searching account's time zone.
    let zone: chrono_tz::Tz = st
        .users
        .get(user)
        .and_then(|u| u.time_zone.parse().ok())
        .unwrap_or(chrono_tz::UTC);
    let since = zone
        .from_local_datetime(&since)
        .earliest()
        .map(|t| t.with_timezone(&Utc))
        .unwrap_or_default();
    let mut found: Vec<JiraIssue> = st
        .issues
        .iter()
        .filter(|i| i.updated >= since)
        .cloned()
        .collect();
    if let Some((_, rest)) = jql.split_once("project in (") {
        let keys: Vec<&str> = rest
            .split(')')
            .next()
            .unwrap_or_default()
            .split(',')
            .map(|k| k.trim().trim_matches('"'))
            .collect();
        for key in &keys {
            if !st.projects.values().any(|p| p.visible && p.key == *key) {
                return refused(
                    400,
                    &[&format!(
                        "The value '{key}' does not exist for the field 'project'."
                    )],
                    json!({}),
                );
            }
        }
        found.retain(|i| {
            st.projects
                .get(&i.project)
                .is_some_and(|p| keys.contains(&p.key.as_str()))
        });
    } else if jql.contains("assignee = currentUser()") {
        found.retain(|i| i.assignee.as_deref() == Some(user));
    } else {
        return refused(400, &["Error in the JQL Query"], json!({}));
    }
    found.sort_by_key(|i| (i.updated, i.id));
    let start: usize = q.get("startAt").and_then(|s| s.parse().ok()).unwrap_or(0);
    let max: usize = q
        .get("maxResults")
        .and_then(|s| s.parse().ok())
        .unwrap_or(50);
    let fields: Vec<&str> = q
        .get("fields")
        .map(|f| f.split(',').collect())
        .unwrap_or_default();
    let changelog = q.get("expand").is_some_and(|e| e.contains("changelog"));
    let page: Vec<Value> = found
        .iter()
        .skip(start)
        .take(max)
        .map(|i| st.issue_json(i, &fields, changelog))
        .collect();
    ok(json!({"startAt": start, "maxResults": max, "total": found.len(), "issues": page}))
}

/// The wiremock Jira.
pub struct FakeJira {
    server: MockServer,
    state: Arc<Mutex<JiraState>>,
}

impl FakeJira {
    pub async fn start() -> Self {
        let server = MockServer::start().await;
        let state = Arc::new(Mutex::new(JiraState::default()));
        Mock::given(any())
            .respond_with(Responder(state.clone()))
            .mount(&server)
            .await;
        Self { server, state }
    }

    /// Where the connector's requests go.
    pub fn uri(&self) -> String {
        self.server.uri()
    }

    pub fn state(&self) -> MutexGuard<'_, JiraState> {
        lock(&self.state)
    }

    /// The whole path of every request received, a base path included.
    pub async fn paths(&self) -> Vec<String> {
        self.server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .map(|r| r.url.path().to_owned())
            .collect()
    }

    pub fn add_user(&self, name: &str, key: &str, display_name: &str) {
        self.state().users.insert(
            name.to_owned(),
            JiraUser {
                name: name.to_owned(),
                key: key.to_owned(),
                display_name: display_name.to_owned(),
                time_zone: "Etc/UTC".to_owned(),
            },
        );
    }

    pub fn add_project(&self, id: u64, key: &str) {
        self.state().projects.insert(
            id,
            JiraProject {
                id,
                key: key.to_owned(),
                visible: true,
            },
        );
    }
}
