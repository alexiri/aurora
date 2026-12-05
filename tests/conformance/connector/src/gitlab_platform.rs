//! A wiremock GitLab with state: the REST and GraphQL routes the GitLab connector uses, shaped
//! like the answers recorded from GitLab CE 19.5.9 (docs/26): the to-do list and who gets a
//! to-do, notes and discussions, award emoji, uploads, tokens and their rotation.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::NaiveDate;
use serde_json::{Value, json};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// The server address the integration is configured with (item URLs are on it).
pub const SERVER: &str = "https://tracker.test";

#[derive(Debug, Clone)]
pub struct GlUser {
    pub id: u64,
    pub username: String,
    pub name: String,
    pub bot: bool,
}

#[derive(Debug, Clone)]
pub struct GlToken {
    pub user: u64,
    pub scopes: Vec<String>,
    pub expires_at: Option<String>,
    pub active: bool,
}

#[derive(Debug, Clone)]
pub struct GlProject {
    pub id: u64,
    pub path: String,
    pub visibility: String,
}

#[derive(Debug, Clone)]
pub struct GlItem {
    /// `Issue`, `MergeRequest` or `Commit`.
    pub kind: String,
    pub project: u64,
    pub id: u64,
    pub iid: u64,
    pub sha: String,
    pub title: String,
    pub description: String,
    pub author: u64,
    pub web_url: String,
    pub created_at: String,
    /// When anything about it last changed, if after it was made.
    pub updated_at: Option<String>,
    pub awards: Vec<(u64, String, u64)>,
}

#[derive(Debug, Clone)]
pub struct GlNote {
    pub id: u64,
    pub author: u64,
    pub body: String,
    pub created_at: String,
    /// When it was last edited, if it was (anyone with the right to: not only its author).
    pub updated_at: Option<String>,
    pub system: bool,
    /// An internal (confidential) note: only project members with the right role read it.
    pub internal: bool,
    /// The `internal` of the request that made it, when it asked for one.
    pub asked_internal: Option<bool>,
    /// `(award id, name, user)`.
    pub awards: Vec<(u64, String, u64)>,
    /// A diff note's `position`, as GitLab sends it.
    pub position: Option<Value>,
    /// `LegacyDiffNote`: a commit comment with no position, listed with its line by the
    /// commit comments route as `(path, line, line type)`.
    pub legacy_line: Option<(String, u32, String)>,
}

#[derive(Debug, Clone)]
pub struct GlDiscussion {
    pub item: u64,
    pub id: String,
    pub notes: Vec<GlNote>,
}

#[derive(Debug, Clone)]
pub struct GlTodo {
    pub id: u64,
    pub user: u64,
    pub action: String,
    pub author: u64,
    pub item: u64,
    pub note: Option<u64>,
    pub done: bool,
    /// A target of a kind or place the connector does not handle (an epic).
    pub target_type: Option<String>,
    pub created_at: String,
    /// When it last changed, if after it was made (a to-do put back to pending).
    pub updated_at: Option<String>,
}

/// The newest commit of the merge request `id`.
pub fn mr_head(id: u64) -> String {
    format!("{id:040x}")
}

/// How the rotate route answers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Rotation {
    #[default]
    Works,
    Missing,
    Forbidden,
}

#[derive(Debug, Default)]
pub struct GlState {
    pub today: Option<NaiveDate>,
    /// The longest lifetime a rotation may ask for, in days.
    pub max_lifetime_days: Option<i64>,
    pub rotation: Rotation,
    pub users: BTreeMap<u64, GlUser>,
    /// `(path, members)`.
    pub groups: Vec<(String, Vec<u64>)>,
    pub tokens: HashMap<String, GlToken>,
    pub projects: BTreeMap<u64, GlProject>,
    pub items: Vec<GlItem>,
    pub discussions: Vec<GlDiscussion>,
    pub todos: Vec<GlTodo>,
    pub uploads: HashMap<(u64, String, String), Vec<u8>>,
    /// `(method, path with query, the token's user)` of every request.
    pub requests: Vec<(String, String, Option<u64>)>,
    /// `(method, path fragment, status, times)`.
    pub failures: Vec<(String, String, u16, u32)>,
    /// Names whose lookup fails with `500`.
    pub lookup_broken: bool,
    /// What a token's read of itself answers (`200`) instead of its record.
    pub token_self: Option<Value>,
    /// Discussions a listing leaves out (past a page cap, or not listed yet); reading one by
    /// its id still works.
    pub hidden_discussions: std::collections::HashSet<String>,
    /// A GitLab that takes a note asking to be internal and makes it a public one.
    pub ignores_internal: bool,
    /// How long the rotate route waits before it answers (the token is rotated at once).
    pub rotate_delay: Option<std::time::Duration>,
    next: u64,
    clock: u64,
}

impl GlState {
    pub fn id(&mut self) -> u64 {
        self.next += 1;
        1000 + self.next
    }

    /// The real time, a millisecond apart so that what is made later sorts later.
    fn now(&mut self) -> String {
        self.clock += 1;
        let at = chrono::Utc::now() + chrono::Duration::milliseconds(self.clock as i64);
        at.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
    }

    pub fn today(&self) -> NaiveDate {
        self.today
            .unwrap_or_else(|| chrono::Utc::now().date_naive())
    }

    pub fn new_token(&mut self, user: u64, scopes: &[&str], expires_at: Option<String>) -> String {
        let value = format!("glpat-fake-{}", self.id());
        self.tokens.insert(
            value.clone(),
            GlToken {
                user,
                scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
                expires_at,
                active: true,
            },
        );
        value
    }

    pub fn item(&self, id: u64) -> Option<&GlItem> {
        self.items.iter().find(|i| i.id == id)
    }

    fn item_index(&self, project: u64, collection: &str, key: &str) -> Option<usize> {
        self.items.iter().position(|i| {
            i.project == project
                && match collection {
                    "issues" => i.kind == "Issue" && i.iid.to_string() == key,
                    "merge_requests" => i.kind == "MergeRequest" && i.iid.to_string() == key,
                    _ => i.kind == "Commit" && i.sha == key,
                }
        })
    }

    /// The notes of an item, oldest first, each with its discussion.
    pub fn notes_of(&self, item: u64) -> Vec<(String, GlNote)> {
        let mut out: Vec<(String, GlNote)> = self
            .discussions
            .iter()
            .filter(|d| d.item == item)
            .flat_map(|d| d.notes.iter().map(|n| (d.id.clone(), n.clone())))
            .collect();
        out.sort_by(|a, b| (&a.1.created_at, a.1.id).cmp(&(&b.1.created_at, b.1.id)));
        out
    }

    pub fn pending(&self, user: u64) -> usize {
        self.todos
            .iter()
            .filter(|t| t.user == user && !t.done)
            .count()
    }

    /// Reads of the to-do list.
    pub fn polls(&self) -> usize {
        self.requests
            .iter()
            .filter(|(m, p, _)| m == "GET" && p.starts_with("/api/v4/todos"))
            .count()
    }

    pub fn push_todo(
        &mut self,
        user: u64,
        action: &str,
        author: u64,
        item: u64,
        note: Option<u64>,
    ) {
        let id = self.id();
        let created_at = self.now();
        self.todos.push(GlTodo {
            id,
            user,
            action: action.to_owned(),
            author,
            item,
            note,
            done: false,
            target_type: None,
            created_at,
            updated_at: None,
        });
    }

    /// Who a text tags, as GitLab files to-dos: a user by name (`directly_addressed` at the
    /// start of the text), every member of a mentioned group (`mentioned`). Unlike GitLab, the
    /// author's own mention files one too, so a connector's own echo guard is exercised.
    fn tag(&mut self, text: &str, author: u64, item: u64, note: Option<u64>) {
        let names: Vec<(usize, String)> = text
            .match_indices('@')
            .map(|(i, _)| {
                let name: String = text[i + 1..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                    .collect();
                (i, name)
            })
            .collect();
        let mut tagged: Vec<(u64, &str)> = Vec::new();
        for (at, name) in names {
            if let Some(u) = self
                .users
                .values()
                .find(|u| u.username.eq_ignore_ascii_case(&name))
            {
                let action = if at == 0 {
                    "directly_addressed"
                } else {
                    "mentioned"
                };
                tagged.push((u.id, action));
            }
            if let Some((_, members)) = self.groups.iter().find(|(g, _)| *g == name) {
                tagged.extend(members.iter().map(|m| (*m, "mentioned")));
            }
        }
        for (user, action) in tagged {
            self.push_todo(user, action, author, item, note);
        }
    }

    /// A new item; its description tags like a comment.
    #[allow(clippy::too_many_arguments)]
    pub fn add_item(
        &mut self,
        kind: &str,
        project: u64,
        id: u64,
        iid: u64,
        title: &str,
        description: &str,
        author: u64,
    ) {
        let path = self
            .projects
            .get(&project)
            .map(|p| p.path.clone())
            .unwrap_or_default();
        let (sha, collection, key) = match kind {
            "MergeRequest" => (String::new(), "merge_requests", iid.to_string()),
            "Commit" => {
                let sha = format!("{id:040x}");
                (sha.clone(), "commit", sha)
            }
            _ => (String::new(), "work_items", iid.to_string()),
        };
        let created_at = self.now();
        self.items.push(GlItem {
            kind: kind.to_owned(),
            project,
            id,
            iid,
            sha,
            title: title.to_owned(),
            description: description.to_owned(),
            author,
            web_url: format!("{SERVER}/{path}/-/{collection}/{key}"),
            created_at,
            updated_at: None,
            awards: Vec::new(),
        });
        self.tag(description, author, id, None);
    }

    /// A person's (or anyone's) comment: a new discussion of one note, which tags.
    pub fn comment(&mut self, item: u64, author: u64, body: &str) -> (u64, String) {
        let note = self.id();
        let discussion = format!("{note:040x}");
        let created_at = self.now();
        self.discussions.push(GlDiscussion {
            item,
            id: discussion.clone(),
            notes: vec![GlNote {
                id: note,
                author,
                body: body.to_owned(),
                created_at,
                updated_at: None,
                system: false,
                internal: false,
                asked_internal: None,
                awards: Vec::new(),
                position: None,
                legacy_line: None,
            }],
        });
        self.tag(body, author, item, Some(note));
        (note, discussion)
    }

    /// [`Self::comment`] on a line of the diff.
    pub fn comment_on_line(
        &mut self,
        item: u64,
        author: u64,
        body: &str,
        position: Value,
    ) -> (u64, String) {
        let (note, discussion) = self.comment(item, author, body);
        if let Some(n) = self.note_mut(note) {
            n.position = Some(position);
        }
        (note, discussion)
    }

    /// An answer in `discussion`; as GitLab does, it takes the discussion's visibility and
    /// carries a copy of its position (CE 19.5.9).
    pub fn reply(&mut self, discussion: &str, author: u64, body: &str) -> u64 {
        let id = self.id();
        let created_at = self.now();
        let Some(i) = self.discussions.iter().position(|d| d.id == discussion) else {
            return 0;
        };
        let (item, internal, position) = {
            let d = &self.discussions[i];
            let first = d.notes.first();
            (
                d.item,
                first.is_some_and(|n| n.internal),
                first.and_then(|n| n.position.clone()),
            )
        };
        self.discussions[i].notes.push(GlNote {
            id,
            author,
            body: body.to_owned(),
            created_at,
            updated_at: None,
            system: false,
            internal,
            asked_internal: None,
            awards: Vec::new(),
            position,
            legacy_line: None,
        });
        self.tag(body, author, item, Some(id));
        id
    }

    /// [`Self::comment`] as an internal note.
    pub fn comment_internal(&mut self, item: u64, author: u64, body: &str) -> (u64, String) {
        let (note, discussion) = self.comment(item, author, body);
        if let Some(n) = self.note_mut(note) {
            n.internal = true;
        }
        (note, discussion)
    }

    /// Someone (a Maintainer may edit anyone's) rewrites a note. No to-do is made.
    pub fn edit_note(&mut self, note: u64, body: &str) {
        let at = self.now();
        if let Some(n) = self.note_mut(note) {
            n.body = body.to_owned();
            n.updated_at = Some(at);
        }
    }

    /// Someone who may edit the item changes its description (or anything else of it).
    pub fn edit_description(&mut self, item: u64, description: &str) {
        let at = self.now();
        if let Some(i) = self.items.iter_mut().find(|i| i.id == item) {
            i.description = description.to_owned();
            i.updated_at = Some(at);
        }
    }

    pub fn note_mut(&mut self, note: u64) -> Option<&mut GlNote> {
        self.discussions
            .iter_mut()
            .flat_map(|d| d.notes.iter_mut())
            .find(|n| n.id == note)
    }

    // ------------------------------------------------------------ JSON

    fn user_json(&self, id: u64) -> Value {
        self.users.get(&id).map_or(
            Value::Null,
            |u| json!({"id": u.id, "username": u.username, "name": u.name, "state": "active"}),
        )
    }

    fn user_record(&self, id: u64) -> Value {
        let mut v = self.user_json(id);
        if let Some(u) = self.users.get(&id) {
            v["bot"] = json!(u.bot);
        }
        v
    }

    fn note_json(&self, n: &GlNote) -> Value {
        let kind = match (&n.position, &n.legacy_line) {
            (Some(_), _) => json!("DiffNote"),
            (None, Some(_)) => json!("LegacyDiffNote"),
            (None, None) => Value::Null,
        };
        let mut v = json!({"id": n.id, "body": n.body, "author": self.user_json(n.author),
               "created_at": n.created_at, "system": n.system,
               "updated_at": n.updated_at.as_ref().unwrap_or(&n.created_at),
               "internal": n.internal, "confidential": n.internal, "type": kind});
        if let Some(p) = &n.position {
            v["position"] = p.clone();
        }
        v
    }

    fn discussion_json(&self, d: &GlDiscussion) -> Value {
        json!({"id": d.id, "individual_note": d.notes.len() == 1,
               "notes": d.notes.iter().map(|n| self.note_json(n)).collect::<Vec<_>>()})
    }

    fn item_json(&self, i: &GlItem) -> Value {
        if i.kind == "Commit" {
            return json!({"id": i.sha, "title": i.title, "message": i.description,
                          "author_name": self.users.get(&i.author).map(|u| u.name.clone()),
                          "created_at": i.created_at, "web_url": i.web_url});
        }
        let mut v = json!({"id": i.id, "iid": i.iid, "project_id": i.project, "title": i.title,
               "description": i.description, "author": self.user_json(i.author),
               "created_at": i.created_at, "web_url": i.web_url, "state": "opened",
               "updated_at": i.updated_at.as_ref().unwrap_or(&i.created_at)});
        if i.kind == "MergeRequest" {
            v["draft"] = json!(false);
            v["source_branch"] = json!("feature");
            v["target_branch"] = json!("main");
            v["sha"] = json!(mr_head(i.id));
        }
        v
    }

    fn todo_json(&self, t: &GlTodo) -> Value {
        let item = self.item(t.item);
        let target = item.map_or(Value::Null, |i| self.item_json(i));
        let url = item.map(|i| i.web_url.clone()).unwrap_or_default();
        let url = match t.note {
            Some(n) => format!("{url}#note_{n}"),
            None => url,
        };
        let project = item.and_then(|i| self.projects.get(&i.project));
        let kind = t
            .target_type
            .clone()
            .or_else(|| item.map(|i| i.kind.clone()))
            .unwrap_or_default();
        json!({"id": t.id, "action_name": t.action, "author": self.user_json(t.author),
               "project": project.map(|p| json!({"id": p.id, "path_with_namespace": p.path,
                   "name": p.path.rsplit('/').next()})),
               "target_type": kind, "target": target, "target_url": url,
               "body": item.map(|i| i.title.clone()), "state": "pending",
               "created_at": t.created_at,
               "updated_at": t.updated_at.as_ref().unwrap_or(&t.created_at)})
    }
}

#[derive(Clone)]
struct Responder(Arc<Mutex<GlState>>);

fn ok(v: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(v)
}

fn created(v: Value) -> ResponseTemplate {
    ResponseTemplate::new(201).set_body_json(v)
}

fn refuse(status: u16, message: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({"message": message}))
}

fn not_found() -> ResponseTemplate {
    refuse(404, "404 Not Found")
}

fn body(r: &Request) -> Value {
    serde_json::from_slice(&r.body).unwrap_or(Value::Null)
}

impl Respond for Responder {
    fn respond(&self, r: &Request) -> ResponseTemplate {
        let mut st = lock(&self.0);
        let method = r.method.to_string();
        let path = r.url.path().to_owned();
        let query: HashMap<String, String> = r.url.query_pairs().into_owned().collect();
        let token = r
            .headers
            .get("private-token")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let user = token
            .as_ref()
            .and_then(|t| st.tokens.get(t))
            .filter(|t| t.active)
            .map(|t| t.user);
        let full = match r.url.query() {
            Some(q) => format!("{path}?{q}"),
            None => path.clone(),
        };
        st.requests.push((method.clone(), full, user));
        if let Some(f) = st
            .failures
            .iter_mut()
            .find(|f| f.0 == method && path.contains(&f.1) && f.3 > 0)
        {
            f.3 -= 1;
            return refuse(f.2, "injected");
        }
        let Some(me) = user else {
            return refuse(401, "401 Unauthorized");
        };
        let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        let answer = route(
            &mut st,
            &method,
            &parts,
            &query,
            r,
            me,
            token.unwrap_or_default(),
        );
        match st.rotate_delay {
            Some(delay) if path.ends_with("/self/rotate") => answer.set_delay(delay),
            _ => answer,
        }
    }
}

fn route(
    st: &mut GlState,
    method: &str,
    parts: &[&str],
    query: &HashMap<String, String>,
    r: &Request,
    me: u64,
    token: String,
) -> ResponseTemplate {
    match (method, parts) {
        ("GET", ["api", "v4", "version"]) => ok(json!({"version": "19.5.9"})),
        ("GET", ["api", "v4", "user"]) => ok(st.user_record(me)),
        ("GET", ["api", "v4", "users"]) => {
            if st.lookup_broken {
                return refuse(500, "broken");
            }
            let name = query.get("username").cloned().unwrap_or_default();
            let found: Vec<Value> = st
                .users
                .values()
                .filter(|u| u.username.eq_ignore_ascii_case(&name))
                .map(|u| st.user_json(u.id))
                .collect();
            ok(json!(found))
        }
        ("GET", ["api", "v4", "users", id]) => match id.parse() {
            Ok(id) if st.users.contains_key(&id) => ok(st.user_record(id)),
            _ => not_found(),
        },
        ("GET", ["api", "v4", "personal_access_tokens", "self"]) => {
            if let Some(answer) = st.token_self.clone() {
                return ok(answer);
            }
            let t = &st.tokens[&token];
            ok(json!({"scopes": t.scopes, "expires_at": t.expires_at, "active": t.active}))
        }
        ("DELETE", ["api", "v4", "personal_access_tokens", "self"]) => {
            if let Some(t) = st.tokens.get_mut(&token) {
                t.active = false;
            }
            ResponseTemplate::new(204)
        }
        ("POST", ["api", "v4", "personal_access_tokens", "self", "rotate"]) => {
            rotate(st, &token, r)
        }
        ("GET", ["api", "v4", "todos"]) => {
            let list: Vec<Value> = st
                .todos
                .iter()
                .rev()
                .filter(|t| t.user == me && !t.done)
                .map(|t| st.todo_json(t))
                .collect();
            ok(json!(list))
        }
        ("POST", ["api", "v4", "todos", id, "mark_as_done"]) => {
            match st
                .todos
                .iter_mut()
                .find(|t| t.user == me && t.id.to_string() == *id)
            {
                Some(t) => {
                    t.done = true;
                    created(json!({"id": t.id, "state": "done"}))
                }
                None => not_found(),
            }
        }
        ("POST", ["api", "graphql"]) => graphql(st, r),
        ("GET", ["api", "v4", "projects", p]) => {
            match p.parse().ok().and_then(|p: u64| st.projects.get(&p)) {
                Some(p) => ok(json!({"id": p.id, "path_with_namespace": p.path,
                                     "visibility": p.visibility})),
                None => not_found(),
            }
        }
        ("POST", ["api", "v4", "projects", p, "uploads"]) => {
            let Ok(project) = p.parse::<u64>() else {
                return not_found();
            };
            let text = String::from_utf8_lossy(&r.body).into_owned();
            let name = text
                .split_once("filename=\"")
                .and_then(|(_, rest)| rest.split_once('"'))
                .map_or("file", |(n, _)| n)
                .replace(' ', "_");
            let content = text
                .split_once("\r\n\r\n")
                .and_then(|(_, rest)| rest.rsplit_once("\r\n--"))
                .map_or("", |(c, _)| c)
                .as_bytes()
                .to_vec();
            let secret = format!("{:032x}", st.id());
            st.uploads
                .insert((project, secret.clone(), name.clone()), content);
            created(
                json!({"alt": name, "url": format!("/uploads/{secret}/{name}"),
                           "markdown": format!("[{name}](/uploads/{secret}/{name})")}),
            )
        }
        ("GET", ["api", "v4", "projects", p, "uploads", secret, name]) => {
            let key = (
                p.parse().unwrap_or(0),
                (*secret).to_owned(),
                (*name).to_owned(),
            );
            match st.uploads.get(&key) {
                Some(b) => ResponseTemplate::new(200)
                    .set_body_bytes(b.clone())
                    .insert_header("content-type", "application/octet-stream"),
                None => not_found(),
            }
        }
        (
            _,
            [
                "api",
                "v4",
                "projects",
                p,
                "repository",
                "commits",
                sha,
                rest @ ..,
            ],
        ) => item_route(st, method, p, "commit", sha, rest, query, r, me),
        (
            _,
            [
                "api",
                "v4",
                "projects",
                p,
                collection @ ("issues" | "merge_requests"),
                iid,
                rest @ ..,
            ],
        ) => item_route(st, method, p, collection, iid, rest, query, r, me),
        _ => not_found(),
    }
}

fn rotate(st: &mut GlState, token: &str, r: &Request) -> ResponseTemplate {
    match st.rotation {
        Rotation::Missing => return not_found(),
        Rotation::Forbidden => return refuse(403, "403 Forbidden"),
        Rotation::Works => {}
    }
    let old = st.tokens[token].clone();
    if !old.scopes.iter().any(|s| s == "api" || s == "self_rotate") {
        return ResponseTemplate::new(403).set_body_json(json!({"error": "insufficient_scope"}));
    }
    let today = st.today();
    let asked = body(r)
        .get("expires_at")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let max = st
        .max_lifetime_days
        .map(|d| today + chrono::Days::new(d as u64));
    let date = match &asked {
        Some(a) => match NaiveDate::parse_from_str(a, "%Y-%m-%d") {
            Ok(d) => d,
            Err(_) => return refuse(400, "400 Bad request - expires_at is invalid"),
        },
        None => today + chrono::Days::new(7),
    };
    if let Some(max) = max
        && date > max
    {
        return refuse(
            400,
            &format!("400 Bad request - Expiration date must be before {max}"),
        );
    }
    if let Some(t) = st.tokens.get_mut(token) {
        t.active = false;
    }
    let scopes: Vec<&str> = old.scopes.iter().map(String::as_str).collect();
    let new = st.new_token(old.user, &scopes, Some(date.to_string()));
    ok(json!({"token": new, "expires_at": date.to_string(), "active": true, "scopes": old.scopes}))
}

fn graphql(st: &GlState, r: &Request) -> ResponseTemplate {
    let request = body(r);
    let query = request["query"].as_str().unwrap_or_default();
    let gid = request["variables"]["id"].as_str().unwrap_or_default();
    let id: u64 = gid
        .rsplit('/')
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    let found = st.item(id);
    let data = if query.contains("mergeRequest(") {
        json!({"mergeRequest": found.filter(|i| i.kind == "MergeRequest")
            .map(|i| json!({"iid": i.iid.to_string(), "projectId": i.project}))})
    } else if query.contains("workItem(") {
        json!({"workItem": found.map(|i| json!({"iid": i.iid.to_string(),
            "project": {"id": format!("gid://gitlab/Project/{}", i.project)}}))})
    } else {
        json!({"issue": found.filter(|i| i.kind == "Issue")
            .map(|i| json!({"iid": i.iid.to_string(), "projectId": i.project}))})
    };
    ok(json!({"data": data}))
}

#[allow(clippy::too_many_arguments)]
fn item_route(
    st: &mut GlState,
    method: &str,
    project: &str,
    collection: &str,
    key: &str,
    rest: &[&str],
    query: &HashMap<String, String>,
    r: &Request,
    me: u64,
) -> ResponseTemplate {
    let project = project.parse().unwrap_or(0);
    let Some(index) = st.item_index(project, collection, key) else {
        return not_found();
    };
    let item = st.items[index].id;
    let text = || body(r)["body"].as_str().unwrap_or_default().to_owned();
    let name = || body(r)["name"].as_str().unwrap_or_default().to_owned();
    let internal = || body(r)["internal"].as_bool();
    let discussion = |st: &GlState, d: &str| {
        st.discussions
            .iter()
            .position(|x| x.item == item && x.id == d)
    };
    let note = |st: &GlState, n: &str| {
        st.discussions.iter().enumerate().find_map(|(d, x)| {
            (x.item == item)
                .then(|| x.notes.iter().position(|y| y.id.to_string() == n))?
                .map(|i| (d, i))
        })
    };
    match (method, rest) {
        ("GET", []) => ok(st.item_json(&st.items[index])),
        // A commit's comments, the one place a legacy diff comment's line is told.
        ("GET", ["comments"]) => ok(Value::Array(
            st.notes_of(item)
                .into_iter()
                .filter_map(|(_, n)| {
                    let (path, line, line_type) = n.legacy_line.clone()?;
                    Some(json!({"note": n.body, "path": path, "line": line,
                        "line_type": line_type, "author": st.user_json(n.author),
                        "created_at": n.created_at}))
                })
                .collect(),
        )),
        ("GET", ["discussions"]) => {
            let per: usize = query
                .get("per_page")
                .and_then(|v| v.parse().ok())
                .unwrap_or(20);
            let page: usize = query.get("page").and_then(|v| v.parse().ok()).unwrap_or(1);
            let all: Vec<&GlDiscussion> = st
                .discussions
                .iter()
                .filter(|d| d.item == item && !st.hidden_discussions.contains(&d.id))
                .collect();
            let pages = all.len().div_ceil(per).max(1);
            let list: Vec<Value> = all
                .into_iter()
                .skip((page - 1) * per)
                .take(per)
                .map(|d| st.discussion_json(d))
                .collect();
            ok(json!(list)).insert_header("x-total-pages", pages.to_string().as_str())
        }
        ("POST", ["discussions"]) => {
            let (_, d) = st.comment(item, me, &text());
            let made = discussion(st, &d).map(|i| st.discussion_json(&st.discussions[i]));
            created(made.unwrap_or(Value::Null))
        }
        ("GET", ["discussions", d]) => match discussion(st, d) {
            Some(i) => ok(st.discussion_json(&st.discussions[i])),
            None => refuse(404, "404 Discussion Not Found"),
        },
        ("POST", ["discussions", d, "notes"]) => match discussion(st, d) {
            Some(i) => {
                let id = st.id();
                let created_at = st.now();
                // GitLab gives a reply the visibility of its discussion.
                let n = GlNote {
                    id,
                    author: me,
                    body: text(),
                    created_at,
                    updated_at: None,
                    system: false,
                    internal: !st.ignores_internal
                        && st.discussions[i].notes.first().is_some_and(|n| n.internal),
                    asked_internal: internal(),
                    awards: Vec::new(),
                    position: st.discussions[i]
                        .notes
                        .first()
                        .and_then(|n| n.position.clone()),
                    legacy_line: None,
                };
                let v = st.note_json(&n);
                st.discussions[i].notes.push(n);
                created(v)
            }
            None => refuse(404, "404 Discussion Not Found"),
        },
        ("PUT", ["discussions", _, "notes", n]) | ("PUT", ["notes", n]) => match note(st, n) {
            Some((d, i)) => {
                st.discussions[d].notes[i].body = text();
                ok(st.note_json(&st.discussions[d].notes[i]))
            }
            None => not_found(),
        },
        ("DELETE", ["discussions", _, "notes", n]) | ("DELETE", ["notes", n]) => {
            match note(st, n) {
                Some((d, i)) => {
                    st.discussions[d].notes.remove(i);
                    if st.discussions[d].notes.is_empty() {
                        st.discussions.remove(d);
                    }
                    ResponseTemplate::new(204)
                }
                None => not_found(),
            }
        }
        ("POST", ["notes"]) => {
            let (n, _) = st.comment(item, me, &text());
            let ignored = st.ignores_internal;
            if let Some(made) = st.note_mut(n) {
                made.asked_internal = internal();
                made.internal = !ignored && made.asked_internal == Some(true);
            }
            let made =
                note(st, &n.to_string()).map(|(d, i)| st.note_json(&st.discussions[d].notes[i]));
            created(made.unwrap_or(Value::Null))
        }
        ("GET", ["notes", n]) => match note(st, n) {
            Some((d, i)) => ok(st.note_json(&st.discussions[d].notes[i])),
            None => not_found(),
        },
        (_, ["award_emoji", tail @ ..]) => {
            let id = st.id();
            let user = st.user_json(me);
            award(
                &mut st.items[index].awards,
                method,
                tail,
                name,
                (id, me),
                user,
            )
        }
        (_, ["notes", n, "award_emoji", tail @ ..]) => match note(st, n) {
            Some((d, i)) => {
                let id = st.id();
                let user = st.user_json(me);
                award(
                    &mut st.discussions[d].notes[i].awards,
                    method,
                    tail,
                    name,
                    (id, me),
                    user,
                )
            }
            None => not_found(),
        },
        _ => not_found(),
    }
}

fn award(
    awards: &mut Vec<(u64, String, u64)>,
    method: &str,
    tail: &[&str],
    name: impl Fn() -> String,
    (new_id, me): (u64, u64),
    my_json: Value,
) -> ResponseTemplate {
    match (method, tail) {
        ("GET", []) => ok(json!(
            awards
                .iter()
                .map(|(id, name, user)| {
                    let user = if *user == me {
                        my_json.clone()
                    } else {
                        json!({"id": user})
                    };
                    json!({"id": id, "name": name, "user": user})
                })
                .collect::<Vec<_>>()
        )),
        ("POST", []) => {
            let name = name();
            if awards.iter().any(|a| a.1 == name && a.2 == me) {
                return refuse(404, "404 Award Emoji Name has already been taken Not Found");
            }
            awards.push((new_id, name.clone(), me));
            created(json!({"id": new_id, "name": name}))
        }
        ("DELETE", [id]) => {
            let before = awards.len();
            awards.retain(|a| !(a.0.to_string() == *id && a.2 == me));
            if awards.len() < before {
                ResponseTemplate::new(204)
            } else {
                not_found()
            }
        }
        _ => not_found(),
    }
}

fn lock(m: &Mutex<GlState>) -> MutexGuard<'_, GlState> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The running wiremock GitLab and its state.
pub struct FakeGitlab {
    server: MockServer,
    state: Arc<Mutex<GlState>>,
}

impl FakeGitlab {
    pub async fn start() -> Self {
        let server = MockServer::start().await;
        let state = Arc::new(Mutex::new(GlState::default()));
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

    pub fn state(&self) -> MutexGuard<'_, GlState> {
        lock(&self.state)
    }

    pub fn add_user(&self, id: u64, username: &str, bot: bool) {
        self.state().users.insert(
            id,
            GlUser {
                id,
                username: username.to_owned(),
                name: format!("{} Tester", username.to_uppercase()),
                bot,
            },
        );
    }

    pub fn add_project(&self, id: u64, path: &str, visibility: &str) {
        self.state().projects.insert(
            id,
            GlProject {
                id,
                path: path.to_owned(),
                visibility: visibility.to_owned(),
            },
        );
    }
}
