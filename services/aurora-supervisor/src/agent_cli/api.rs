//! (P5-GUIDE-6, `docs/24 §5.4`, C-652) The in-sandbox reader of `api.json`. The supervisor does
//! not depend on `aurora-registry`, so the shape is declared here, tolerant of unknown keys (a
//! newer API may add some) and strict about the `format` string. Nothing here is trusted for
//! anything but help: the gateway decides every request.
use std::collections::BTreeMap;
use std::path::Path;

use aurora_core::limits::AGENT_CLI_NAME_MAX;
use serde::Deserialize;
use serde_json::Value;

pub const FORMAT: &str = "aurora.app-api/1";

#[derive(Debug, Clone, Deserialize)]
pub struct ApiDoc {
    pub format: String,
    pub app: AppInfo,
    #[serde(default)]
    pub accounts: Vec<Account>,
    #[serde(default)]
    pub operations: Vec<Operation>,
    /// (C-1135) The app's projected skills; `recipes` of an older file is no longer read.
    #[serde(default)]
    pub skills: Vec<Skill>,
    #[serde(default)]
    pub untooled: BTreeMap<String, String>,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AppInfo {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Account {
    pub letter: String,
    pub connection_id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub base_url: Option<String>,
    /// (D-467) The instance base path (`/sub`) put before every path sent to the account; absent
    /// in a file from an older registry.
    #[serde(default)]
    pub base_path: Option<String>,
    #[serde(default)]
    pub grant: String,
}

/// A skill of the app in the agent's skills folder (C-1135): `path` is home-relative.
#[derive(Debug, Clone, Deserialize)]
pub struct Skill {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Operation {
    pub id: String,
    pub method: String,
    /// (FIX-336) Every method of a catalogue entry that has more than one; empty otherwise.
    #[serde(default)]
    pub methods: Vec<String>,
    pub path: String,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub params: Vec<Param>,
    #[serde(default)]
    pub body: Option<Body>,
    #[serde(default)]
    pub pagination: Option<Pagination>,
    #[serde(default)]
    pub items: Option<String>,
    /// (lane review 2026-11-25) Response projection: only these `$`-paths stay in the answer.
    #[serde(default)]
    pub project: Option<Vec<String>>,
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub access: BTreeMap<String, String>,
    #[serde(default)]
    pub source: String,
    /// (C-911) The account letter this operation is bound to (a webhook), else absent.
    #[serde(default)]
    pub account: Option<String>,
    /// (C-911) The person's note for the agent (a webhook), else absent.
    #[serde(default)]
    pub notes: Option<String>,
}

impl Operation {
    #[must_use]
    pub fn is_catalogue(&self) -> bool {
        self.source == "catalogue"
    }

    /// (FIX-377) The operation takes this HTTP method (any case): its own, one of a catalogue
    /// entry's `methods`, or any when the entry says `ANY`.
    #[must_use]
    pub fn has_method(&self, method: &str) -> bool {
        self.method.eq_ignore_ascii_case(method)
            || self.method.eq_ignore_ascii_case("ANY")
            || self.methods.iter().any(|m| m.eq_ignore_ascii_case(method))
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Param {
    pub name: String,
    /// `path`, `query` or `header`; absent for a body field.
    #[serde(default, rename = "in")]
    pub location: Option<String>,
    #[serde(default)]
    pub required: Option<bool>,
    #[serde(default, rename = "type")]
    pub ty: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, rename = "enum")]
    pub values: Option<Vec<Value>>,
    #[serde(default)]
    pub default: Option<Value>,
}

impl Param {
    #[must_use]
    pub fn is_required(&self) -> bool {
        self.required.unwrap_or(false)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Body {
    pub content_type: String,
    #[serde(default)]
    pub fields: Vec<Param>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "style", rename_all = "snake_case")]
pub enum Pagination {
    LinkHeader,
    PageParam {
        param: String,
        #[serde(default)]
        start: Option<u8>,
        #[serde(default)]
        size_param: Option<String>,
    },
    Cursor {
        param: String,
        next: String,
    },
}

impl ApiDoc {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let doc: Self = serde_json::from_slice(bytes).map_err(|e| format!("not valid: {e}"))?;
        if doc.format != FORMAT {
            return Err(format!(
                "unknown format {:?} (this aurora-agent reads {FORMAT})",
                doc.format
            ));
        }
        Ok(doc)
    }

    #[must_use]
    pub fn operation(&self, id: &str) -> Option<&Operation> {
        self.operations.iter().find(|o| o.id == id)
    }

    /// (FIX-377) The one lookup `describe` and `call` share: `[name]` (an id, a unique
    /// case-insensitive name, or the cut form of a long one), `[path]` (starts with `/`) or
    /// `[method, path]`. `exact` is true only for an exact id or for a method and path that
    /// matched one operation; `call` runs nothing else.
    #[must_use]
    pub fn find(&self, words: &[&str]) -> Found<'_> {
        let ops: Vec<&Operation> = match words {
            [method, path] => self
                .operations
                .iter()
                .filter(|o| o.has_method(method) && path_matches(&o.path, path))
                .collect(),
            [w] => {
                if let Some(o) = self.operation(w) {
                    return Found::One { op: o, exact: true };
                }
                if w.starts_with('/') {
                    let v: Vec<&Operation> = self
                        .operations
                        .iter()
                        .filter(|o| path_matches(&o.path, w))
                        .collect();
                    return match v.as_slice() {
                        [] => Found::None,
                        [o] => Found::One {
                            op: o,
                            exact: false,
                        },
                        _ => Found::Many(v),
                    };
                }
                let v: Vec<&Operation> = self
                    .operations
                    .iter()
                    .filter(|o| o.id.eq_ignore_ascii_case(w))
                    .collect();
                let v = if v.is_empty() {
                    self.operations
                        .iter()
                        .filter(|o| cut_form_of(&o.id, w))
                        .collect()
                } else {
                    v
                };
                return match v.as_slice() {
                    [] => Found::None,
                    [o] => Found::One {
                        op: o,
                        exact: false,
                    },
                    _ => Found::Many(v),
                };
            }
            _ => return Found::None,
        };
        match ops.as_slice() {
            [] => Found::None,
            [o] => Found::One { op: o, exact: true },
            _ => Found::Many(ops),
        }
    }

    /// (FIX-377) A skill by its exact name, else by a unique case-insensitive name, else by the
    /// cut form of a long one.
    #[must_use]
    pub fn find_skill(&self, name: &str) -> Option<&Skill> {
        fn unique(v: Vec<&Skill>) -> Option<&Skill> {
            if let [s] = v.as_slice() {
                Some(*s)
            } else {
                None
            }
        }
        self.skills
            .iter()
            .find(|s| s.name == name)
            .or_else(|| {
                unique(
                    self.skills
                        .iter()
                        .filter(|s| s.name.eq_ignore_ascii_case(name))
                        .collect(),
                )
            })
            .or_else(|| {
                unique(
                    self.skills
                        .iter()
                        .filter(|s| cut_form_of(&s.name, name))
                        .collect(),
                )
            })
    }

    /// (FIX-377) Up to five operation ids near what was asked: an id and the name contain one
    /// another (case-insensitively), or an operation's path contains the given path.
    #[must_use]
    pub fn near(&self, words: &[&str]) -> Vec<&str> {
        let (name, path) = match words {
            [_, p] => (None, Some(*p)),
            [w] if w.starts_with('/') => (None, Some(*w)),
            [w] => (Some(*w), None),
            _ => (None, None),
        };
        let name = name.map(str::to_lowercase).filter(|n| !n.is_empty());
        self.operations
            .iter()
            .filter(|o| {
                let id = o.id.to_lowercase();
                name.as_ref()
                    .is_some_and(|n| id.contains(n.as_str()) || n.contains(id.as_str()))
                    || path.is_some_and(|p| !p.is_empty() && o.path.contains(p))
            })
            .map(|o| o.id.as_str())
            .take(5)
            .collect()
    }

    /// An account by letter (case-insensitive) or connection id.
    #[must_use]
    pub fn account(&self, key: &str) -> Option<&Account> {
        self.accounts
            .iter()
            .find(|a| a.connection_id == key || a.letter.eq_ignore_ascii_case(key))
    }
}

/// (FIX-377) What [`ApiDoc::find`] found.
#[derive(Debug)]
pub enum Found<'a> {
    One { op: &'a Operation, exact: bool },
    Many(Vec<&'a Operation>),
    None,
}

/// `name` is the cut form of `id`: an id longer than `AGENT_CLI_NAME_MAX` is printed cut to that
/// many characters (and `…`), and the cut form without the `…` names it.
fn cut_form_of(id: &str, name: &str) -> bool {
    let name = name.trim_end_matches('…');
    id.chars().count() > AGENT_CLI_NAME_MAX
        && name.chars().count() == AGENT_CLI_NAME_MAX
        && id.starts_with(name)
}

/// `{name}` of a path segment is one parameter whatever its name.
fn normalize_params(seg: &str) -> String {
    let mut out = String::new();
    let mut open = false;
    for c in seg.chars() {
        match c {
            '{' if !open => {
                open = true;
                out.push_str("{}");
            }
            '}' if open => open = false,
            _ if open => {}
            _ => out.push(c),
        }
    }
    out
}

/// One segment of an operation's path template against one segment of the given path: equal, a
/// catalogue `*`, or a `{param}` (alone or between literals) standing for any text.
fn segment_matches(template: &str, given: &str) -> bool {
    if template == given || template == "*" && !given.is_empty() {
        return true;
    }
    let t = normalize_params(template);
    if t == normalize_params(given) {
        return true;
    }
    if !t.contains("{}") {
        return false;
    }
    // Literals between the parameters, in order; each parameter takes at least one character.
    let parts: Vec<&str> = t.split("{}").collect();
    let Some(inner) = given
        .strip_prefix(parts[0])
        .and_then(|r| r.strip_suffix(parts[parts.len() - 1]))
    else {
        return false;
    };
    let mut pos = 0usize;
    for lit in &parts[1..parts.len() - 1] {
        let Some(at) = inner.get(pos + 1..).and_then(|r| r.find(lit)) else {
            return false;
        };
        pos += 1 + at + lit.len();
    }
    inner.len() > pos
}

/// (FIX-377) `given` is the operation's own path template: every segment equals the template's,
/// or is a parameter in braces (any name) where the template has one, or `*` where it has `*`.
/// A concrete value in a parameter's place is not the template (its value would be lost).
#[must_use]
pub fn path_is_template(template: &str, given: &str) -> bool {
    let trim = |p: &str| {
        let t = p.trim_end_matches('/');
        if t.is_empty() {
            "/".to_owned()
        } else {
            t.to_owned()
        }
    };
    let (t, g) = (trim(template), trim(given));
    let (ts, gs): (Vec<&str>, Vec<&str>) = (t.split('/').collect(), g.split('/').collect());
    ts.len() == gs.len()
        && ts
            .iter()
            .zip(&gs)
            .all(|(a, b)| a == b || normalize_params(a) == normalize_params(b))
}

/// (FIX-377) An operation's path template against a path the agent wrote: exact, or segment by
/// segment with `{param}` and `*` matching any one segment.
fn path_matches(template: &str, given: &str) -> bool {
    let given = given.split(['?', '#']).next().unwrap_or_default();
    let norm = |p: &str| {
        let t = p.trim_end_matches('/');
        if t.is_empty() {
            "/".to_owned()
        } else {
            t.to_owned()
        }
    };
    let (t, g) = (norm(template), norm(given));
    if t == g {
        return true;
    }
    let (ts, gs): (Vec<&str>, Vec<&str>) = (t.split('/').collect(), g.split('/').collect());
    ts.len() == gs.len() && ts.iter().zip(&gs).all(|(a, b)| segment_matches(a, b))
}

/// One app folder: its id and, when it has one, the parsed `api.json`.
#[derive(Debug)]
pub struct AppFolder {
    pub id: String,
    pub api: Result<ApiDoc, String>,
}

/// Reads every `<apps_dir>/<id>/api.json` (sorted by id). A folder without the file is listed with
/// an error saying so (a database app, an older API): the caller points to `app.md`.
#[must_use]
pub fn load_all(apps_dir: &Path) -> Vec<AppFolder> {
    let Ok(rd) = std::fs::read_dir(apps_dir) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = rd
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    ids.sort();
    ids.into_iter()
        .map(|id| {
            let p = apps_dir.join(&id).join("api.json");
            let api = match std::fs::read(&p) {
                Ok(b) => ApiDoc::parse(&b),
                Err(_) => Err(format!(
                    "no api.json for this app; read .aurora/apps/{id}/app.md"
                )),
            };
            AppFolder { id, api }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (C-1135) The `ApiDoc` of the release before P5-APPSKILL-2, as it was (it read `recipes` and
    /// knew nothing of `skills`). The new `api.json` must still parse with it: an `aurora-agent` one
    /// release older keeps working against a newer API.
    #[derive(Debug, Deserialize)]
    #[allow(dead_code)]
    struct OldApiDoc {
        format: String,
        app: AppInfo,
        #[serde(default)]
        accounts: Vec<Account>,
        #[serde(default)]
        operations: Vec<Operation>,
        #[serde(default)]
        recipes: Vec<OldRecipe>,
        #[serde(default)]
        untooled: BTreeMap<String, String>,
        #[serde(default)]
        truncated: bool,
    }

    #[derive(Debug, Deserialize)]
    #[allow(dead_code)]
    struct OldRecipe {
        file: String,
        #[serde(default)]
        title: String,
    }

    fn new_json() -> serde_json::Value {
        serde_json::json!({
            "format": "aurora.app-api/1",
            "app": {"id": "indico", "name": "Indico", "version": "1"},
            "accounts": [], "operations": [],
            "skills": [{"name": "indico-book", "description": "Book a room",
                        "path": ".claude/skills/indico-book/SKILL.md"}],
            "recipes": [], "untooled": {}
        })
    }

    #[test]
    fn the_new_api_json_parses_with_the_previous_releases_struct_and_with_this_one() {
        let bytes = new_json().to_string().into_bytes();
        let old: OldApiDoc = serde_json::from_slice(&bytes).unwrap();
        assert!(old.recipes.is_empty(), "{old:?}");
        let new = ApiDoc::parse(&bytes).unwrap();
        assert_eq!(new.skills.len(), 1);
        assert_eq!(new.skills[0].name, "indico-book");
        assert_eq!(new.skills[0].path, ".claude/skills/indico-book/SKILL.md");
        // A file of the previous release (recipes, no skills) still parses here: no skills, no crash.
        let prev = serde_json::json!({
            "format": "aurora.app-api/1",
            "app": {"id": "x", "name": "X", "version": "1"},
            "recipes": [{"file": "a.md", "title": "A"}]
        });
        let doc = ApiDoc::parse(prev.to_string().as_bytes()).unwrap();
        assert!(doc.skills.is_empty());
    }
}
