//! (P5-GUIDE-6, `docs/24 §10a`) `list`, `search` and `describe` for app targets. Pure functions of
//! the parsed `api.json` files: no network, no model. Every line is one line, bounded.
use aurora_core::limits::AGENT_CLI_PREVIEW_MAX;

use super::api::{ApiDoc, AppFolder, Found, Operation, Pagination, Param};
use super::request::FILE_ARGS_HELP;
use super::text::{bound, name, oneline};

const SUMMARY_MAX: usize = 100;

/// (FIX-377) The most hits `search --limit` keeps; pages walk through them.
pub const SEARCH_LIMIT_MAX: usize = 200;

/// (FIX-336) Ends the summary of a catalogue entry in `list` and `search`.
const PATTERN_MARK: &str = " · pattern: call with --path";

fn pattern_mark(op: &Operation) -> &'static str {
    if op.is_catalogue() { PATTERN_MARK } else { "" }
}

fn access_cell(doc: &ApiDoc, op: &Operation) -> String {
    if op.access.is_empty() {
        return String::new();
    }
    let first = op.access.values().next();
    if op.access.values().all(|v| Some(v) == first) && doc.accounts.len() <= 1 {
        return format!(" [{}]", oneline(first.map_or("", String::as_str), 20));
    }
    format!(
        " [{}]",
        op.access
            .iter()
            .map(|(k, v)| format!("{}: {}", oneline(k, 8), oneline(v, 20)))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn accounts_cell(doc: &ApiDoc) -> String {
    doc.accounts
        .iter()
        .map(|a| format!("{}={}", oneline(&a.letter, 8), oneline(&a.label, 40)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `list` without a target: one line per connected app.
#[must_use]
pub fn list_apps(apps: &[AppFolder]) -> String {
    if apps.is_empty() {
        return "no connected apps in .aurora/apps/\n".to_owned();
    }
    let mut o = String::new();
    for a in apps {
        match &a.api {
            Ok(d) => {
                let ops = d.operations.len();
                o.push_str(&format!(
                    "{} — {} · accounts: {} · {} operation{}, {} skill{}\n",
                    oneline(&d.app.id, 48),
                    oneline(&d.app.name, 60),
                    accounts_cell(d),
                    ops,
                    if ops == 1 { "" } else { "s" },
                    d.skills.len(),
                    if d.skills.len() == 1 { "" } else { "s" },
                ));
            }
            Err(e) => o.push_str(&format!("{} — {}\n", oneline(&a.id, 48), oneline(e, 120))),
        }
    }
    bound_lines(
        &o,
        AGENT_CLI_PREVIEW_MAX,
        "find the others with `aurora-agent search <words>`, then `aurora-agent list <app>`",
    )
}

/// A line of `list` and `search` must never grow past this (the name is never what is cut).
const LINE_MAX: usize = 400;

/// (FIX-377) One operation as a listing line: `<prefix><id> <METHOD> <path> — <summary>…`. The id
/// is whole; when the line is too long the summary is cut first, then the path.
fn op_line(prefix: &str, doc: &ApiDoc, op: &Operation) -> String {
    let id = name(&op.id);
    let method = oneline(&op.method, 8);
    let tail = format!("{}{}", pattern_mark(op), access_cell(doc, op));
    let mut path = oneline(&op.path, 80);
    let mut summary = oneline(&op.summary, SUMMARY_MAX);
    let fixed = prefix.chars().count()
        + id.chars().count()
        + method.chars().count()
        + tail.chars().count()
        + 6;
    let over = (fixed + path.chars().count() + summary.chars().count()).saturating_sub(LINE_MAX);
    if over > 0 {
        let keep = summary.chars().count().saturating_sub(over);
        summary = oneline(&summary, keep.max(1));
        if keep == 0 {
            summary.clear();
        }
        let over =
            (fixed + path.chars().count() + summary.chars().count()).saturating_sub(LINE_MAX);
        if over > 0 {
            path = oneline(&path, path.chars().count().saturating_sub(over).max(12));
        }
    }
    format!("{prefix}{id} {method} {path} — {summary}{tail}")
}

fn skill_line(prefix: &str, sk: &super::api::Skill) -> String {
    format!(
        "{prefix}skill {} — {}",
        name(&sk.name),
        oneline(&sk.description, SUMMARY_MAX)
    )
}

/// One argument of a command the agent is told to run, quoted when the shell would change it.
fn shell_word(w: &str) -> String {
    let w = oneline(w, usize::MAX);
    if !w.is_empty()
        && w.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-.:/@%+=,".contains(c))
    {
        w
    } else {
        format!("'{}'", w.replace('\'', "'\\''"))
    }
}

/// (FIX-377) A listing of `lines` (after `header`, which every page repeats) as the page that
/// starts at the 1-based line `from`, under [`AGENT_CLI_PREVIEW_MAX`]. A listing that fits whole
/// is printed as it is. A page that stops short ends with one line that counts what it showed and
/// names the command for the next (`next(from)`); the last page of a cut listing says it is the
/// end. `tail` follows the last line. A `from` past the end says how many lines there are.
fn page(
    header: &str,
    lines: &[String],
    tail: &str,
    from: usize,
    next: impl Fn(usize) -> String,
) -> String {
    let total = lines.len();
    let from = from.max(1);
    let count = |s: &str| s.chars().count();
    let whole = count(header) + lines.iter().map(|l| count(l) + 1).sum::<usize>() + count(tail);
    if from == 1 && whole <= AGENT_CLI_PREVIEW_MAX {
        let mut o = header.to_owned();
        for l in lines {
            o.push_str(l);
            o.push('\n');
        }
        o.push_str(tail);
        return o;
    }
    if from > total {
        return format!("nothing at --from {from}: the listing has {total} lines\n");
    }
    let reserve = count(&format!(
        "… lines {from}–{total} of {total}; next: {}\n",
        next(total + 1)
    )) + count(tail);
    let mut o = header.to_owned();
    let mut used = count(&o);
    let mut shown = 0usize;
    for l in &lines[from - 1..] {
        if shown > 0 && used + count(l) + 1 + reserve > AGENT_CLI_PREVIEW_MAX {
            break;
        }
        o.push_str(l);
        o.push('\n');
        used += count(l) + 1;
        shown += 1;
    }
    let last = from - 1 + shown;
    if last == total {
        o.push_str(tail);
        o.push_str(&format!("… lines {from}–{last} of {total} (the end)\n"));
    } else {
        o.push_str(&format!(
            "… lines {from}–{last} of {total}; next: {}\n",
            next(last + 1)
        ));
    }
    o
}

/// `list <app>`: its operations and skills, from the line `from` (1-based; the lines are the
/// operations, then the skills).
#[must_use]
pub fn list_app(doc: &ApiDoc, from: usize) -> String {
    let mut header = format!(
        "{} ({}) · accounts: {}\n",
        oneline(&doc.app.name, 60),
        oneline(&doc.app.id, 48),
        accounts_cell(doc)
    );
    if doc.truncated {
        header.push_str(
            "note: api.json was cut to fit its size limit; parameters of some operations are missing\n",
        );
    }
    let lines: Vec<String> = doc
        .operations
        .iter()
        .map(|op| op_line("", doc, op))
        .chain(doc.skills.iter().map(|s| skill_line("", s)))
        .collect();
    let id = shell_word(&doc.app.id);
    page(&header, &lines, "", from, |n| {
        format!("aurora-agent list {id} --from {n}")
    })
}

/// `s` cut at a line end to at most `max` characters; a cut ends with a line that counts what is
/// shown and says (`hint`) how to see the rest.
pub(super) fn bound_lines(s: &str, max: usize, hint: &str) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out = String::new();
    let mut shown = 0usize;
    let total = s.lines().count();
    for l in s.lines() {
        if out.chars().count() + l.chars().count() + 1 + hint.len() + 40 > max {
            break;
        }
        out.push_str(l);
        out.push('\n');
        shown += 1;
    }
    out.push_str(&format!("… {} of {total} lines shown; {hint}\n", shown));
    out
}

pub(super) fn score(terms: &[String], weighted: &[(&str, u32)]) -> u32 {
    let mut total = 0;
    for t in terms {
        // A term counts once, at the best field it appears in.
        let best = weighted
            .iter()
            .filter(|(h, _)| h.to_lowercase().contains(t.as_str()))
            .map(|(_, w)| *w)
            .max()
            .unwrap_or(0);
        total += best;
    }
    total
}

/// `search`: ranks operations, catalogue entries and app skills across apps (or one).
#[must_use]
pub fn search(
    apps: &[AppFolder],
    words: &[String],
    only: Option<&str>,
    limit: usize,
    from: usize,
) -> String {
    search_with(apps, &[], words, only, limit, from)
}

/// [`search`] with the platform tools ranked beside the apps' operations (P5-GUIDE-7): they are
/// in the ranking when `only` is none or `aurora`.
#[must_use]
pub fn search_with(
    apps: &[AppFolder],
    platform: &[aurora_protocol::tools::ToolDescriptor],
    words: &[String],
    only: Option<&str>,
    limit: usize,
    from: usize,
) -> String {
    let limit = limit.clamp(1, SEARCH_LIMIT_MAX);
    let terms: Vec<String> = words
        .iter()
        .flat_map(|w| w.split_whitespace())
        .map(str::to_lowercase)
        .collect();
    if terms.is_empty() {
        return "search: give one or more words\n".to_owned();
    }
    let mut hits: Vec<(u32, String, String, String)> = Vec::new();
    if only.is_none_or(|o| o == super::PLATFORM_TARGET) {
        hits.extend(super::platform::search_hits(platform, &terms));
    }
    for a in apps {
        let Ok(d) = &a.api else { continue };
        if only.is_some_and(|o| o != d.app.id) {
            continue;
        }
        for op in &d.operations {
            let tags = op.tags.join(" ");
            // (C-911) A webhook is found by its note and its slot names too.
            let notes = op.notes.as_deref().unwrap_or_default();
            let slots = if op.account.is_some() {
                op.body
                    .iter()
                    .flat_map(|b| b.fields.iter().map(|f| f.name.as_str()))
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                String::new()
            };
            let s = score(
                &terms,
                &[
                    (&op.id, 6),
                    (&tags, 4),
                    (&op.summary, 3),
                    (notes, 2),
                    (&slots, 2),
                    (&op.path, 2),
                    (&d.app.name, 1),
                ],
            );
            if s > 0 {
                hits.push((
                    s,
                    d.app.id.clone(),
                    op.id.clone(),
                    op_line(&format!("{} ", oneline(&d.app.id, 48)), d, op),
                ));
            }
        }
        // (C-1135) Skill names weigh 5, descriptions 3.
        for sk in &d.skills {
            let s = score(&terms, &[(&sk.name, 5), (&sk.description, 3)]);
            if s > 0 {
                hits.push((
                    s,
                    d.app.id.clone(),
                    format!("~{}", sk.name),
                    skill_line(&format!("{} ", oneline(&d.app.id, 48)), sk),
                ));
            }
        }
    }
    hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| (&a.1, &a.2).cmp(&(&b.1, &b.2))));
    if hits.is_empty() {
        return "no match; try other words or `aurora-agent list`\n".to_owned();
    }
    let total = hits.len();
    let lines: Vec<String> = hits.iter().take(limit).map(|h| h.3.clone()).collect();
    let tail = if total > limit {
        format!(
            "… {} more hits are not listed; raise --limit (at most {SEARCH_LIMIT_MAX}) or narrow the words\n",
            total - limit
        )
    } else {
        String::new()
    };
    let command: String = words
        .iter()
        .map(|w| shell_word(w))
        .chain(only.map(|t| format!("--in {}", shell_word(t))))
        .collect::<Vec<_>>()
        .join(" ");
    page("", &lines, &tail, from, |n| {
        format!("aurora-agent search {command} --limit {limit} --from {n}")
    })
}

fn param_line(p: &Param, desc_max: usize) -> String {
    let mut o = format!("  {} (", oneline(&p.name, 64));
    if let Some(l) = &p.location {
        o.push_str(&format!("{}, ", oneline(l, 8)));
    }
    o.push_str(&oneline(&p.ty, 12));
    if p.is_required() {
        o.push_str(", required");
    }
    o.push(')');
    if let Some(v) = &p.values {
        let vs: Vec<String> = v.iter().take(12).map(|x| oneline(&scalar(x), 30)).collect();
        o.push_str(&format!(" one of {}", vs.join("|")));
    }
    if let Some(d) = &p.default {
        o.push_str(&format!(" default {}", oneline(&scalar(d), 30)));
    }
    if desc_max > 0
        && let Some(d) = &p.description
    {
        o.push_str(&format!(" — {}", oneline(d, desc_max)));
    }
    o.push('\n');
    o
}

fn scalar(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The method writes (a body is expected).
fn writes(method: &str) -> bool {
    matches!(
        method.to_ascii_uppercase().as_str(),
        "POST" | "PUT" | "PATCH"
    )
}

/// (FIX-239, FIX-336) The command that calls a catalogue entry: its name with an explicit
/// `--path` (`*` shown as `<id>`), and a JSON body for a write. The method is the entry's; only an
/// entry with several methods (or none) names it.
pub(crate) fn catalogue_example(app: &str, op: &Operation) -> String {
    let method = oneline(&op.method, 8).to_ascii_uppercase();
    let mut o = format!("aurora-agent call {app} {}", name(&op.id));
    if op.methods.len() > 1 || method == "ANY" {
        o.push_str(&format!(" --method {method}"));
    }
    o.push_str(&format!(
        " --path {}",
        oneline(&op.path, 160).replace('*', "<id>")
    ));
    if writes(&method) || op.methods.iter().any(|m| writes(m)) {
        o.push_str(" field:=<json> … or --body @<file.json>");
    }
    let others: Vec<String> = op
        .methods
        .iter()
        .skip(1)
        .map(|m| oneline(m, 8).to_ascii_uppercase())
        .collect();
    if !others.is_empty() {
        o.push_str(&format!(" (--method may also be {})", others.join(" or ")));
    }
    o
}

fn example(app: &str, op: &Operation) -> String {
    if op.is_catalogue() {
        return catalogue_example(app, op);
    }
    let mut o = format!("aurora-agent call {app} {}", name(&op.id));
    // (FIX-239) A body no field describes (nested JSON) is passed whole.
    if writes(&op.method) && op.body.as_ref().is_some_and(|b| b.fields.is_empty()) {
        o.push_str(" --body @<file.json>");
    }
    for p in op
        .params
        .iter()
        .chain(op.body.iter().flat_map(|b| b.fields.iter()))
        .filter(|p| p.is_required())
    {
        if p.ty == "json" {
            // (C-911) A JSON field is passed with `:=`.
            o.push_str(&format!(" {}:=<json>", oneline(&p.name, 64)));
            continue;
        }
        let v = p
            .default
            .as_ref()
            .or_else(|| p.values.as_ref().and_then(|v| v.first()))
            .map_or_else(|| format!("<{}>", oneline(&p.ty, 12)), scalar);
        let v = if v.contains(char::is_whitespace) {
            format!("'{}'", oneline(&v, 40).replace('\'', ""))
        } else {
            oneline(&v, 40)
        };
        o.push_str(&format!(" {}={}", oneline(&p.name, 64), v));
    }
    o
}

fn describe_with(doc: &ApiDoc, op: &Operation, desc_max: usize) -> String {
    let host = op
        .host
        .clone()
        .or_else(|| {
            doc.accounts
                .iter()
                .find_map(|a| a.base_url.clone())
                .map(|u| u.trim_start_matches("https://").to_owned())
        })
        .unwrap_or_else(|| "(the account's host)".to_owned());
    let mut o = format!(
        "{} {} ({})\n{} https://{}{}\n",
        oneline(&doc.app.id, 48),
        name(&op.id),
        if op.is_catalogue() {
            "catalogue entry: call it with an explicit --path"
        } else {
            "package operation"
        },
        oneline(&op.method, 8),
        oneline(&host, 120),
        oneline(&op.path, 160),
    );
    if !op.summary.is_empty() {
        o.push_str(&format!("summary: {}\n", oneline(&op.summary, 200)));
    }
    if let Some(n) = op.notes.as_deref().filter(|n| !n.is_empty()) {
        o.push_str(&format!("notes: {}\n", oneline(n, 1000)));
    }
    if let Some(a) = &op.account {
        o.push_str(&format!(
            "account: {} (this operation is bound to it; --account is not needed)\n",
            oneline(a, 8)
        ));
    }
    match &op.tool {
        Some(t) => o.push_str(&format!("tool: {}\n", oneline(t, 64))),
        None => o.push_str("tool: none (a request that matches no catalogue operation)\n"),
    }
    if !op.access.is_empty() {
        o.push_str(&format!(
            "access (advisory): {}\n",
            op.access
                .iter()
                .map(|(k, v)| format!("{}: {}", oneline(k, 8), oneline(v, 20)))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if doc.truncated {
        o.push_str("note: api.json was cut to fit its size limit; parameters may be missing\n");
    }
    if !op.params.is_empty() {
        o.push_str("parameters:\n");
        for p in &op.params {
            o.push_str(&param_line(p, desc_max));
        }
    }
    if let Some(b) = &op.body {
        o.push_str(&format!("body ({}):\n", oneline(&b.content_type, 60)));
        for f in &b.fields {
            o.push_str(&param_line(f, desc_max));
        }
    }
    match &op.pagination {
        Some(Pagination::LinkHeader) => {
            o.push_str("pagination: Link header (--all follows rel=next)\n")
        }
        Some(Pagination::PageParam { param, start, .. }) => o.push_str(&format!(
            "pagination: page number in `{}` from {} (--all)\n",
            oneline(param, 40),
            start.unwrap_or(1)
        )),
        Some(Pagination::Cursor { param, next }) => o.push_str(&format!(
            "pagination: cursor in `{}` from {} (--all)\n",
            oneline(param, 40),
            oneline(next, 60)
        )),
        None => {}
    }
    if let Some(i) = &op.items {
        o.push_str(&format!("items at: {}\n", oneline(i, 60)));
    }
    o.push_str(&format!("example: {}\n", example(&doc.app.id, op)));
    if !op.params.is_empty() || op.body.as_ref().is_some_and(|b| !b.fields.is_empty()) {
        o.push_str(&format!("files: {FILE_ARGS_HELP}\n"));
    }
    // (C-911) A webhook can be checked without sending: the dry run shows the rendered body.
    if op.account.is_some() && op.params.iter().any(|p| p.name == "X-Aurora-Dry-Run") {
        o.push_str(&format!(
            "dry run (sends nothing): {} X-Aurora-Dry-Run=1\n",
            example(&doc.app.id, op)
        ));
    }
    o
}

/// What was asked of a lookup, for a message: `GET /x`, `/x` or the name.
fn asked(words: &[&str]) -> String {
    oneline(&words.join(" "), 200)
}

/// (FIX-377) Refusal when several operations match: one line each, `id METHOD path`, bounded.
pub(super) fn several(doc: &ApiDoc, words: &[&str], ops: &[&Operation]) -> String {
    let mut o = format!(
        "{}: {} operations match {:?}; name one by its id (exit 2):\n",
        oneline(&doc.app.id, 48),
        ops.len(),
        asked(words)
    );
    let mut shown = 0usize;
    for op in ops {
        let line = format!(
            "  {} {} {}\n",
            name(&op.id),
            oneline(&op.method, 8),
            oneline(&op.path, 80)
        );
        if shown > 0 && o.chars().count() + line.chars().count() + 40 > AGENT_CLI_PREVIEW_MAX {
            break;
        }
        o.push_str(&line);
        shown += 1;
    }
    if shown < ops.len() {
        o.push_str(&format!("  … and {} more\n", ops.len() - shown));
    }
    o
}

/// (FIX-377) Refusal when nothing matches: up to five near names, the `search` command for the
/// app and the way to page through everything.
pub(super) fn none_found(doc: &ApiDoc, words: &[&str], skills_too: bool) -> String {
    let app = oneline(&doc.app.id, 48);
    let near = doc.near(words);
    let mut o = format!(
        "{app}: no operation{} matches {:?}",
        if skills_too { " or skill" } else { "" },
        asked(words)
    );
    if !near.is_empty() {
        o.push_str(&format!(
            "; did you mean {}?",
            near.iter().map(|n| name(n)).collect::<Vec<_>>().join(", ")
        ));
    }
    o.push_str(&format!(
        "\nfind it with `aurora-agent search <words> --in {app}`; `aurora-agent list {app} --from N` pages through all {} lines\n",
        doc.operations.len() + doc.skills.len()
    ));
    bound(&o)
}

/// `describe <app> <name>`, `describe <app> <METHOD> <path>` or `describe <app> <path>`: an
/// operation (descriptions are dropped first when it would exceed the bound), or a skill.
pub fn describe(doc: &ApiDoc, words: &[&str]) -> Result<String, String> {
    let render = |op: &Operation| {
        for desc_max in [160, 60, 0] {
            let s = describe_with(doc, op, desc_max);
            if s.chars().count() <= AGENT_CLI_PREVIEW_MAX {
                return s;
            }
        }
        bound(&describe_with(doc, op, 0))
    };
    let skill = |sk: &super::api::Skill| {
        format!(
            "{} skill {} — {}\nRead it: /workspace/{}\n",
            oneline(&doc.app.id, 48),
            name(&sk.name),
            oneline(&sk.description, 120),
            oneline(&sk.path, 120),
        )
    };
    // An exact operation id first, then an exact skill name, as before.
    if let [n] = words
        && doc.operation(n).is_none()
        && let Some(sk) = doc.skills.iter().find(|s| s.name == *n)
    {
        return Ok(skill(sk));
    }
    match doc.find(words) {
        Found::One { op, .. } => Ok(render(op)),
        Found::Many(ops) => Err(several(doc, words, &ops)),
        Found::None => match words {
            [n] => doc
                .find_skill(n)
                .map(skill)
                .ok_or_else(|| none_found(doc, words, true)),
            _ => Err(none_found(doc, words, true)),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_core::limits::AGENT_CLI_NAME_MAX;

    pub fn fixture() -> Vec<AppFolder> {
        let json = serde_json::json!({
            "format": "aurora.app-api/1",
            "app": {"id": "indico", "name": "Indico", "version": "1"},
            "accounts": [{"letter": "A", "connection_id": "c_1", "label": "CERN Indico",
                          "base_url": "https://indico.example.test", "grant": "custom"}],
            "operations": [
              {"id": "search_rooms", "method": "GET", "path": "/rooms/api/rooms/search",
               "host": null, "summary": "Rooms free in a building for a time slot", "tags": ["rooms"],
               "params": [
                 {"name": "building", "in": "query", "required": true, "type": "string", "description": "Building number"},
                 {"name": "repeat_frequency", "in": "query", "required": true, "type": "string",
                  "enum": ["NEVER", "DAY"], "default": "NEVER"}],
               "body": null, "pagination": null, "items": "$", "tool": "search_rooms",
               "access": {"A": "allowed"}, "source": "package"},
              {"id": "book_room", "method": "POST", "path": "/rooms/api/rooms/{id}/book", "host": null,
               "summary": "Book a room", "tags": ["rooms", "booking"],
               "params": [{"name": "id", "in": "path", "required": true, "type": "integer"}],
               "body": {"content_type": "application/json", "fields": [
                 {"name": "reason", "type": "string", "required": true}]},
               "pagination": null, "items": null, "tool": null, "access": {"A": "blocked"}, "source": "package"},
              {"id": "list_events", "method": "GET", "path": "/events/*", "host": null,
               "summary": "Events", "tags": [], "params": [], "body": null, "pagination": null,
               "items": null, "tool": "list_events", "access": {"A": "approval"}, "source": "catalogue"}
            ],
            "skills": [{"name": "indico-book-free-room", "description": "Find a free room and book it", "path": ".claude/skills/indico-book-free-room/SKILL.md"}],
            "recipes": [],
            "untooled": {"A": "blocked"}
        });
        vec![
            AppFolder {
                id: "indico".into(),
                api: ApiDoc::parse(json.to_string().as_bytes()),
            },
            AppFolder {
                id: "dbapp".into(),
                api: Err("no api.json for this app; read .aurora/apps/dbapp/app.md".into()),
            },
        ]
    }

    #[test]
    fn list_shows_apps_and_operations() {
        let f = fixture();
        insta::assert_snapshot!("list_apps", list_apps(&f));
        insta::assert_snapshot!("list_app", list_app(f[0].api.as_ref().unwrap(), 1));
    }

    #[test]
    fn search_ranks_names_above_summaries_and_includes_skills() {
        let f = fixture();
        let s = search(&f, &["book".into(), "room".into()], None, 15, 1);
        insta::assert_snapshot!("search_book_room", &s);
        let first = s.lines().next().unwrap();
        assert!(first.contains("book_room"), "{first}");
        let limited = search(&f, &["room".into()], Some("indico"), 1, 1);
        assert!(
            limited.contains("1 more") || limited.lines().count() == 2,
            "{limited}"
        );
        assert!(search(&f, &["zzz".into()], None, 15, 1).starts_with("no match"));
        assert!(search(&f, &["rooms".into()], Some("other"), 15, 1).starts_with("no match"));
    }

    #[test]
    fn describe_lists_parameters_and_an_example() {
        let f = fixture();
        let d = f[0].api.as_ref().unwrap();
        insta::assert_snapshot!(
            "describe_search_rooms",
            describe(d, &["search_rooms"]).unwrap()
        );
        insta::assert_snapshot!("describe_book_room", describe(d, &["book_room"]).unwrap());
        let ev = describe(d, &["list_events"]).unwrap();
        assert!(ev.contains("explicit --path"), "{ev}");
        // (FIX-239) A catalogue entry's example is a command `call` accepts: its name with an
        // explicit --path; the method comes from the entry.
        assert!(
            ev.contains("example: aurora-agent call indico list_events --path /events/<id>\n"),
            "{ev}"
        );
        assert!(
            describe(d, &["indico-book-free-room"])
                .unwrap()
                .contains("Read it: /workspace/.claude/skills/indico-book-free-room/SKILL.md")
        );
        assert!(
            describe(d, &["book"])
                .unwrap_err()
                .contains("did you mean book_room")
        );
    }

    /// (FIX-336) An agent sees which entries are URI patterns before it calls one, and the
    /// example is the shortest command `call` accepts.
    #[test]
    fn a_pattern_entry_is_marked_and_its_example_is_the_named_command() {
        let json = serde_json::json!({
            "format": "aurora.app-api/1", "app": {"id": "demo", "name": "Demo", "version": "1"},
            "accounts": [{"letter": "A", "connection_id": "c_1", "label": "Demo", "grant": "full"}],
            "operations": [
              {"id": "make_note", "method": "POST", "path": "/v1/things/*/notes",
               "summary": "Comment on a thing", "access": {"A": "approval"}, "source": "catalogue"},
              {"id": "write_file", "method": "POST", "methods": ["POST", "PUT", "DELETE"],
               "path": "/v1/files/*", "summary": "Write a file", "access": {"A": "approval"},
               "source": "catalogue"},
              {"id": "read_things", "method": "GET", "path": "/v1/things",
               "summary": "Things", "access": {"A": "allowed"}, "source": "package"}
            ]
        });
        let d = ApiDoc::parse(json.to_string().as_bytes()).unwrap();
        let l = list_app(&d, 1);
        assert!(
            l.contains(
                "make_note POST /v1/things/*/notes — Comment on a thing · pattern: call with --path [approval]\n"
            ),
            "{l}"
        );
        assert!(
            l.contains("read_things GET /v1/things — Things [allowed]\n"),
            "{l}"
        );
        let folders = vec![AppFolder {
            id: "demo".into(),
            api: Ok(d.clone()),
        }];
        let s = search(&folders, &["comment".into()], None, 15, 1);
        assert_eq!(
            s,
            "demo make_note POST /v1/things/*/notes — Comment on a thing · pattern: call with --path [approval]\n"
        );
        let s = search(&folders, &["things".into()], None, 15, 1);
        assert!(
            s.lines()
                .any(|l| l == "demo read_things GET /v1/things — Things [allowed]"),
            "{s}"
        );
        let e = describe(&d, &["make_note"]).unwrap();
        assert!(
            e.contains(
                "example: aurora-agent call demo make_note --path /v1/things/<id>/notes field:=<json> … or --body @<file.json>\n"
            ),
            "{e}"
        );
        // An entry with several methods keeps --method and says which others it takes.
        let e = describe(&d, &["write_file"]).unwrap();
        assert!(
            e.contains(
                "example: aurora-agent call demo write_file --method POST --path /v1/files/<id> field:=<json> … or --body @<file.json> (--method may also be PUT or DELETE)\n"
            ),
            "{e}"
        );
    }

    /// (FIX-377) An app of 300 operations, each id different, a few with an id that is long.
    fn big_doc(extra: &[(&str, &str, &str)]) -> ApiDoc {
        let mut ops: Vec<_> = (0..300)
            .map(|i| {
                serde_json::json!({"id": format!("op_{i}"), "method": "GET",
                                   "path": format!("/items/{{id}}/part{i}"),
                                   "summary": format!("Does thing number {i}"), "source": "package"})
            })
            .collect();
        for (id, method, path) in extra {
            ops.push(serde_json::json!({"id": id, "method": method, "path": path,
                                        "summary": "x", "source": "package"}));
        }
        let json = serde_json::json!({
            "format": "aurora.app-api/1", "app": {"id": "big", "name": "Big", "version": "1"},
            "operations": ops
        });
        ApiDoc::parse(json.to_string().as_bytes()).unwrap()
    }

    /// Walks every page of a listing from the continuation lines alone: the next `--from`.
    fn walk(first: impl Fn(usize) -> String) -> Vec<String> {
        let (mut pages, mut from) = (Vec::new(), 1usize);
        loop {
            let p = first(from);
            assert!(p.chars().count() <= AGENT_CLI_PREVIEW_MAX, "{p}");
            let last = p.lines().last().unwrap().to_owned();
            pages.push(p);
            match last.rsplit_once("--from ") {
                Some((_, n)) if last.starts_with("… lines") && last.contains("; next:") => {
                    from = n.trim().parse().unwrap();
                }
                _ => return pages,
            }
            assert!(pages.len() < 100, "no end");
        }
    }

    #[test]
    fn list_pages_show_every_operation_once_and_each_cut_page_names_the_next() {
        let d = big_doc(&[]);
        let pages = walk(|n| list_app(&d, n));
        assert!(pages.len() > 1);
        let first = &pages[0];
        let last_line = first.lines().last().unwrap();
        assert!(
            last_line.starts_with("… lines 1–")
                && last_line.contains("of 300; next: aurora-agent list big --from "),
            "{last_line}"
        );
        eprintln!("{first}");
        // The header repeats on every page; the last page says it is the end.
        for p in &pages {
            assert!(p.starts_with("Big (big) · accounts: \n"), "{p}");
        }
        assert!(pages.last().unwrap().ends_with("of 300 (the end)\n"));
        let all: Vec<&str> = pages
            .iter()
            .flat_map(|p| p.lines())
            .filter_map(|l| l.split(' ').next())
            .filter(|w| w.starts_with("op_"))
            .collect();
        let want: Vec<String> = (0..300).map(|i| format!("op_{i}")).collect();
        assert_eq!(all, want.iter().map(String::as_str).collect::<Vec<_>>());
        // Past the end it says how long the listing is.
        assert_eq!(
            list_app(&d, 999),
            "nothing at --from 999: the listing has 300 lines\n"
        );
    }

    #[test]
    fn search_pages_walk_through_every_hit_up_to_the_limit() {
        let d = big_doc(&[]);
        let folders = vec![AppFolder {
            id: "big".into(),
            api: Ok(d),
        }];
        let words = vec!["thing".to_owned()];
        let pages = walk(|n| search(&folders, &words, Some("big"), 200, n));
        assert!(pages.len() > 1);
        let last_line = pages[0].lines().last().unwrap();
        assert!(
            last_line.contains("next: aurora-agent search thing --in big --limit 200 --from "),
            "{last_line}"
        );
        let ids: std::collections::BTreeSet<&str> = pages
            .iter()
            .flat_map(|p| p.lines())
            .filter(|l| l.starts_with("big op_"))
            .map(|l| l.split(' ').nth(1).unwrap())
            .collect();
        assert_eq!(ids.len(), 200);
        let count = pages
            .iter()
            .flat_map(|p| p.lines())
            .filter(|l| l.starts_with("big op_"))
            .count();
        assert_eq!(count, 200, "every hit exactly once");
        assert!(
            pages
                .last()
                .unwrap()
                .contains("100 more hits are not listed"),
            "{}",
            pages.last().unwrap()
        );
    }

    #[test]
    fn a_long_name_is_printed_whole_and_only_one_past_the_safety_bound_is_cut() {
        let long = format!("operation_{}", "x".repeat(80)); // 90 characters
        let huge = format!("huge_{}", "y".repeat(300));
        let d = big_doc(&[(&long, "GET", "/long"), (&huge, "GET", "/huge")]);
        assert_eq!(long.chars().count(), 90);
        // Whole in list (a page of it), search and describe.
        let l = list_app(&d, 301);
        assert!(l.contains(&format!("{long} GET /long")), "{l}");
        let folders = vec![AppFolder {
            id: "big".into(),
            api: Ok(d.clone()),
        }];
        let s = search(&folders, std::slice::from_ref(&long), None, 15, 1);
        assert!(s.contains(&format!("big {long} GET /long")), "{s}");
        assert!(
            describe(&d, &[&long])
                .unwrap()
                .contains(&format!("big {long} ("))
        );
        // Past AGENT_CLI_NAME_MAX it is cut and the cut form (without the dots) names it.
        let cut: String = huge.chars().take(AGENT_CLI_NAME_MAX).collect();
        let l = list_app(&d, 302);
        assert!(l.contains(&format!("{cut}… GET /huge")), "{l}");
        assert!(!l.contains(&huge));
        let desc = describe(&d, &[&cut]).unwrap();
        assert!(desc.contains(&format!("big {cut}… (")), "{desc}");
        assert!(describe(&d, &[&format!("{cut}…")]).is_ok());
        // A line stays short when the summary and the path are long: they are cut, not the name.
        let long_path = format!("/{}", "p".repeat(300));
        let d2 = big_doc(&[(&long, "GET", &long_path)]);
        let l = list_app(&d2, 301);
        let line = l.lines().find(|l| l.starts_with(&long)).unwrap();
        assert!(line.chars().count() <= LINE_MAX, "{line}");
    }

    #[test]
    fn lookup_by_method_and_path_and_its_errors() {
        let d = big_doc(&[
            ("get_mr", "GET", "/projects/{id}/merge_requests"),
            ("create_mr", "POST", "/projects/{id}/merge_requests"),
            ("Get_Thing", "GET", "/things/{thing_id}"),
        ]);
        let by = |w: &[&str]| describe(&d, w);
        for w in [
            &["GET", "/projects/{id}/merge_requests"][..],
            &["get", "/projects/{id}/merge_requests"],
            &["GET", "/projects/{project}/merge_requests"],
            &["GET", "/projects/42/merge_requests"],
            &["GET", "/projects/42/merge_requests/"],
            &["get_mr"],
        ] {
            let s = by(w).unwrap_or_else(|e| panic!("{w:?}: {e}"));
            assert!(
                s.starts_with("big get_mr (package operation)"),
                "{w:?}: {s}"
            );
        }
        // A path alone matches every method at it.
        let e = by(&["/projects/{id}/merge_requests"]).unwrap_err();
        assert!(e.contains("2 operations match"), "{e}");
        assert!(
            e.contains("get_mr GET /projects/{id}/merge_requests"),
            "{e}"
        );
        assert!(
            e.contains("create_mr POST /projects/{id}/merge_requests"),
            "{e}"
        );
        // A unique case-insensitive name describes it.
        assert!(by(&["GET_THING"]).unwrap().starts_with("big Get_Thing"));
        // A catalogue entry's `*` matches one segment.
        let json = serde_json::json!({
            "format": "aurora.app-api/1", "app": {"id": "demo", "name": "Demo", "version": "1"},
            "operations": [{"id": "make_note", "method": "POST", "path": "/v1/things/*/notes",
                            "summary": "n", "source": "catalogue"}]
        });
        let c = ApiDoc::parse(json.to_string().as_bytes()).unwrap();
        assert!(describe(&c, &["post", "/v1/things/7/notes"]).is_ok());
        assert!(describe(&c, &["POST", "/v1/things/7/8/notes"]).is_err());
        // Unknown: near names, the search command and the paging hint.
        let e = by(&["get_m"]).unwrap_err();
        assert!(e.contains("did you mean"), "{e}");
        let e = by(&["GET", "/projects/1/nothing"]).unwrap_err();
        assert!(
            e.contains("no operation or skill matches \"GET /projects/1/nothing\""),
            "{e}"
        );
        assert!(
            e.contains("`aurora-agent search <words> --in big`")
                && e.contains("`aurora-agent list big --from N` pages through all 303 lines"),
            "{e}"
        );
        let e = by(&["GET", "/projects"]).unwrap_err();
        assert!(e.contains("did you mean get_mr, create_mr?"), "{e}");
    }

    #[test]
    fn find_marks_what_may_be_called() {
        use super::super::api::Found;
        let d = big_doc(&[("Get_Thing", "GET", "/things/{thing_id}")]);
        assert!(matches!(
            d.find(&["Get_Thing"]),
            Found::One { exact: true, .. }
        ));
        assert!(matches!(
            d.find(&["get_thing"]),
            Found::One { exact: false, .. }
        ));
        assert!(matches!(
            d.find(&["GET", "/things/9"]),
            Found::One { exact: true, .. }
        ));
        assert!(matches!(d.find(&["PUT", "/things/9"]), Found::None));
    }

    #[test]
    fn describe_stays_under_the_bound_dropping_descriptions_first() {
        let long = "d".repeat(190);
        let params: Vec<_> = (0..40)
            .map(|i| {
                serde_json::json!({"name": format!("p{i}"), "in": "query", "type": "string", "description": long})
            })
            .collect();
        let json = serde_json::json!({
            "format": "aurora.app-api/1", "app": {"id": "big", "name": "Big", "version": "1"},
            "operations": [{"id": "op", "method": "GET", "path": "/x", "summary": "s", "params": params, "source": "package"}]
        });
        let d = ApiDoc::parse(json.to_string().as_bytes()).unwrap();
        let s = describe(&d, &["op"]).unwrap();
        assert!(
            s.chars().count() <= AGENT_CLI_PREVIEW_MAX,
            "{}",
            s.chars().count()
        );
        assert!(s.contains("p39"));
    }
}
