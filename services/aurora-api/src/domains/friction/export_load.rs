//! (P6-FRIC-1B, C-1203, D-527(g), SEC-181 (5)) What Copy feedback is made of, loaded under one
//! dashboard's visibility: the issue as its page shows it, the reports whose text the dashboard
//! may read ([`visibility::export_reports`]), and for each target where it is described and where
//! it is fixed.

use super::dto::{ToolProblemIssue, ToolProblemVersionCount};
use super::export::{Affected, Input, Occurrences, Report};
use super::public_url;
use super::visibility::{self, Viewer};
use crate::app::AppState;
use aurora_core::ApiError;
use aurora_db::repo::friction_triage::{self as repo, TargetFact};
use aurora_registry::manifest::ToolItem;
use aurora_registry::operations::OperationsFile;
use aurora_registry::snapshot::{AppEntry, Snapshot};
use uuid::Uuid;

/// Readable reports loaded at most, newest first; older ones count as over the limit.
const LOADED_MAX: i64 = 20_000;

/// Aurora's own repository: the build's `AURORA_SOURCE_URL`, else the workspace's `repository`.
fn aurora_source_url() -> Option<String> {
    let url = option_env!("AURORA_SOURCE_URL")
        .filter(|u| !u.is_empty())
        .unwrap_or(env!("CARGO_PKG_REPOSITORY"));
    public_url(url)
}

/// The commit this build was made from (`AURORA_BUILD_COMMIT` at compile time), when the build
/// says it. The workspace's crate version is no release of Aurora and is never printed.
fn build_commit() -> Option<&'static str> {
    option_env!("AURORA_BUILD_COMMIT").filter(|c| !c.is_empty())
}

/// The `maintained by:` text of what Aurora itself maintains: a built-in package (`directory`
/// and, when the instance has it, its installed `version`), else the build's `commit`.
fn aurora_maintains(
    aurora: String,
    package: Option<(&str, Option<&str>)>,
    commit: Option<&str>,
) -> String {
    match (package, commit) {
        (Some((dir, version)), _) => {
            let version = version.map_or_else(String::new, |v| format!(", version {v}"));
            format!("{aurora}, directory plugins/builtin/{dir}{version}")
        }
        (None, Some(c)) => format!("{aurora}, commit {c}"),
        (None, None) => aurora,
    }
}

/// `what, <address>`, or `what` alone when there is no address to show.
fn at(what: String, address: Option<String>) -> String {
    match address {
        Some(a) => format!("{what}, {a}"),
        None => what,
    }
}

/// The repository of an addon manifest's address: the raw-file address of a forge as the
/// repository's page, anything else without the manifest's file name.
fn repository_of(manifest_url: &str) -> Option<String> {
    let url = public_url(manifest_url)?;
    if let Some(rest) = url.strip_prefix("https://raw.githubusercontent.com/") {
        let mut parts = rest.split('/');
        if let (Some(owner), Some(repo)) = (parts.next(), parts.next()) {
            return Some(format!("https://github.com/{owner}/{repo}"));
        }
    }
    if let Some((project, _)) = url.split_once("/-/raw/") {
        return Some(project.to_owned());
    }
    Some(
        url.strip_suffix("/aurora-addons.yaml")
            .map_or_else(|| url.clone(), str::to_owned),
    )
}

/// The app a target belongs to: its name for an app and an operation, the shipping app for an
/// app skill.
fn app_of<'a>(snap: Option<&'a Snapshot>, kind: &str, target: &str) -> Option<&'a AppEntry> {
    let snap = snap?;
    match kind {
        "app" | "app_operation" => {
            let id = target.split_once('/').map_or(target, |(a, _)| a);
            snap.apps.iter().find(|a| a.app_id == id)
        }
        "app_skill" => {
            let name = target.strip_prefix("skill/")?;
            snap.apps.iter().find(|a| {
                a.agent
                    .as_ref()
                    .is_some_and(|g| g.skills.iter().any(|s| s.name == name))
            })
        }
        _ => None,
    }
}

fn catalogue(app: &AppEntry) -> impl Iterator<Item = &ToolItem> {
    app.tools.iter().flat_map(|t| {
        [t.read.as_ref(), t.write.as_ref()]
            .into_iter()
            .flatten()
            .flat_map(|g| g.items.iter())
    })
}

async fn operations_file(
    state: &AppState,
    app: &AppEntry,
) -> Result<Option<OperationsFile>, ApiError> {
    let Some(r) = app.agent.as_ref().and_then(|a| a.operations.as_ref()) else {
        return Ok(None);
    };
    let bytes = aurora_db::repo::plugins::get_agent_blob(&state.pool, &r.sha256).await?;
    Ok(bytes.and_then(|b| aurora_registry::operations::parse(&b).ok()))
}

/// `METHOD /path/{template} — description` from the catalogue (never a requested path), and the
/// catalogue tool the operation is.
fn operation_line(
    app: &AppEntry,
    ops: Option<&OperationsFile>,
    name: &str,
) -> (Option<String>, Option<String>) {
    let mapped = aurora_registry::app_folder::operation_tool(app, ops, None, name).flatten();
    if let Some(op) = ops
        .iter()
        .flat_map(|o| &o.operations)
        .find(|o| o.id == name)
    {
        return (
            Some(format!("{} {} \u{2014} {}", op.method, op.path, op.summary)),
            mapped,
        );
    }
    let line = catalogue(app).find(|t| t.id == name).map(|t| {
        format!(
            "{} {} \u{2014} {}",
            t.methods.join("/"),
            t.path,
            t.description.as_deref().unwrap_or(&t.name)
        )
    });
    (line, mapped)
}

/// Whether `text` holds `id` as a whole name, not as part of a longer one.
fn names(text: &str, id: &str) -> bool {
    let part = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    text.match_indices(id).any(|(at, _)| {
        !text[..at].chars().next_back().is_some_and(part)
            && !text[at + id.len()..].chars().next().is_some_and(part)
    })
}

/// The app's skill and agent files (`skills/<app>/…`, `agent/<app>/…`) whose text names the
/// operation.
async fn documented_in(
    state: &AppState,
    app: &AppEntry,
    operation: &str,
) -> Result<Vec<String>, ApiError> {
    let Some(agent) = app.agent.as_ref() else {
        return Ok(Vec::new());
    };
    let id = &app.app_id;
    let mut files: Vec<(String, &str)> = Vec::new();
    if let Some(o) = &agent.operations {
        files.push((format!("agent/{id}/{}", o.file), &o.sha256));
    }
    for skill in &agent.skills {
        let dir = format!("skills/{id}/{}", skill.name);
        files.push((format!("{dir}/SKILL.md"), &skill.sha256));
        for f in &skill.files {
            if f.path != "SKILL.md" {
                files.push((format!("{dir}/{}", f.path), &f.sha256));
            }
        }
    }
    let mut out = Vec::new();
    for (path, sha) in files {
        let Some(bytes) = aurora_db::repo::plugins::get_agent_blob(&state.pool, sha).await? else {
            continue;
        };
        if std::str::from_utf8(&bytes).is_ok_and(|t| names(t, operation)) {
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}

/// What one target of the issue is made of, besides its catalogue entry.
struct Target<'a> {
    kind: &'a str,
    target: &'a str,
    maintainer: &'a str,
    fact: Option<&'a TargetFact>,
    /// What the instance has installed now.
    snap: Option<&'a Snapshot>,
}

/// Who maintains it, and where its source is.
async fn maintained_by(
    state: &AppState,
    viewer: Viewer,
    app: Option<&AppEntry>,
    t: &Target<'_>,
) -> Result<String, ApiError> {
    let package = t
        .fact
        .and_then(|f| f.package_id.clone())
        .or_else(|| app.map(|a| a.package_id.clone()));
    let (kind, rest) = t.maintainer.split_once(':').unwrap_or((t.maintainer, ""));
    let named = |what: &str| match &package {
        Some(p) => format!("{what} {p}"),
        None => what.to_owned(),
    };
    Ok(match kind {
        "addon" => {
            let source = match rest.parse::<Uuid>() {
                Ok(id) => repo::addon_location(&state.pool, id).await?,
                Err(_) => None,
            };
            match source {
                Some((homepage, url)) => at(
                    named("addon"),
                    homepage
                        .as_deref()
                        .and_then(public_url)
                        .or_else(|| repository_of(&url)),
                ),
                None => named("addon"),
            }
        }
        "publisher" => match &package {
            Some(p) => format!("publisher {rest}, package {p}"),
            None => format!("publisher {rest}"),
        },
        "library" => {
            let mut out = match public_url(rest) {
                Some(url) => format!("library {url}"),
                None => "library".to_owned(),
            };
            let name = t.target.strip_prefix("skill/").unwrap_or(t.target);
            if let Some(library) = t.fact.and_then(|f| f.library_id)
                && let Some(dir) =
                    repo::library_directory(&state.pool, viewer.org(), library, name).await?
            {
                let dir = if dir.is_empty() { ".".to_owned() } else { dir };
                out.push_str(&format!(", directory {dir}"));
            }
            if let Some(f) = t.fact {
                out.push_str(&format!(", commit {}", f.version));
            }
            out
        }
        _ => {
            let builtin = matches!(t.kind, "app" | "app_operation" | "app_skill");
            let aurora = at("Aurora".to_owned(), aurora_source_url());
            let package = package.as_deref().filter(|_| builtin).map(|p| {
                let version = t
                    .snap
                    .and_then(|s| s.packages.iter().find(|e| e.package_id == p))
                    .map(|e| e.version.as_str());
                (p, version)
            });
            aurora_maintains(aurora, package, build_commit())
        }
    })
}

/// One block per target the dashboard is shown.
async fn affected(
    state: &AppState,
    viewer: Viewer,
    issue: Uuid,
    shown: &ToolProblemIssue,
) -> Result<Vec<Affected>, ApiError> {
    let view = viewer.org();
    let facts = repo::target_facts(&state.pool, view, issue).await?;
    let evidence = repo::evidence_operations(&state.pool, view, issue).await?;
    let snap = crate::domains::plugins::registry::active_typed(state).await?;
    let mut seen: Vec<(String, String, String)> = Vec::new();
    for t in aurora_db::repo::friction::targets(&state.pool, view, &[issue]).await? {
        let key = (t.target_kind, t.target, t.maintainer);
        if !seen.contains(&key) {
            seen.push(key);
        }
    }
    // The page's `targets_detail` has one entry per `(kind, target, maintainer)` in this same
    // order; a name two maintainers have is told apart by which of them comes first.
    let versions_of = |at: usize, kind: &str, target: &str| -> Vec<ToolProblemVersionCount> {
        let nth = seen[..at]
            .iter()
            .filter(|(k, t, _)| k == kind && t == target)
            .count();
        shown
            .targets_detail
            .iter()
            .filter(|d| d.kind == kind && d.target == target)
            .nth(nth)
            .map(|d| d.versions.clone())
            .unwrap_or_default()
    };
    let mut out = Vec::with_capacity(seen.len());
    for (at, (kind, target, maintainer)) in seen.iter().enumerate() {
        let fact = facts
            .iter()
            .find(|f| f.target_kind == *kind && f.target == *target && f.maintainer == *maintainer);
        let app = app_of(snap.as_ref(), kind, target);
        let mut block = Affected {
            kind: kind.clone(),
            target: target.clone(),
            maintained_by: maintained_by(
                state,
                viewer,
                app,
                &Target {
                    kind,
                    target,
                    maintainer,
                    fact,
                    snap: snap.as_ref(),
                },
            )
            .await?,
            versions: versions_of(at, kind, target),
            ..Affected::default()
        };
        if kind == "app_operation"
            && let Some(app) = app
            && let Some((_, name)) = target.split_once('/')
        {
            let ops = operations_file(state, app).await?;
            let (line, tool) = operation_line(app, ops.as_ref(), name);
            block.operation = line;
            // The other operations of this app the evidence of its reports names.
            let of_app = format!("{}/", app.app_id);
            block.other_operations = evidence
                .iter()
                .filter(|(t, _)| *t == app.app_id || t.starts_with(&of_app))
                .map(|(_, op)| op.clone())
                .filter(|op| op != name && Some(op) != tool.as_ref())
                .collect();
            block.other_operations.sort();
            block.other_operations.dedup();
            block.documented_in = documented_in(state, app, name).await?;
        }
        out.push(block);
    }
    Ok(out)
}

/// What the dashboard's copy of the issue is made of; 404 unless the dashboard has it.
pub async fn load(state: &AppState, viewer: Viewer, id: Uuid) -> Result<Input, ApiError> {
    let shown = visibility::issue(&state.pool, viewer, id).await?;
    let row = &shown.row;
    let (reports, not_loaded) =
        visibility::export_reports(&state.pool, viewer, id, LOADED_MAX).await?;
    let fixed_in = row.resolved.as_ref().and_then(|r| match r.how.as_str() {
        "version" => r.version.clone(),
        "next_version" => Some("the next version".to_owned()),
        _ => None,
    });
    let occurrences = Occurrences {
        reports: row.counts.reports,
        repeats: row.counts.repeats,
        agents: row.counts.agents,
        workspaces: row.counts.workspaces,
        organizations: row.counts.organizations,
        global: row
            .global
            .as_ref()
            .map(|g| (g.reports, g.agents, g.organizations)),
        first_seen: Some(row.first_seen_at),
        last_seen: Some(row.last_seen_at),
        worked_around: shown.breakdown.outcome.worked_around,
        retried_ok: shown.breakdown.outcome.retried_ok,
        gave_up: shown.breakdown.outcome.gave_up,
        versions: shown.breakdown.versions.clone(),
        models: shown.breakdown.models.clone(),
        signals: shown.signals.clone(),
        failed_calls: shown
            .failed_calls
            .as_ref()
            .map(|f| (f.failed, f.recovered, f.unrecovered)),
    };
    let affected = affected(state, viewer, id, &shown).await?;
    Ok(Input {
        reference: row.reference.clone(),
        title: row.title.clone(),
        // An organization is shown no administrator's text (its description is null).
        description: shown.description.clone(),
        known_issue: None,
        category: row.category.clone(),
        status: row.status.clone(),
        fixed_in,
        regression: row.badges.iter().any(|b| b == "regressed"),
        affected,
        occurrences,
        reports: reports
            .into_iter()
            .map(|r| Report {
                category: r.category,
                outcome: r.outcome,
                tried: r.tried,
                happened: r.happened,
                workaround: r.workaround,
                version: r.version,
                harness: r.harness,
                model: r.model,
                flagged: r.flagged,
            })
            .collect(),
        not_shared: shown.reports_hidden.not_shared,
        deleted: shown.reports_hidden.deleted,
        not_loaded,
    })
}

#[cfg(test)]
mod tests {
    use super::{aurora_maintains, names, repository_of};

    #[test]
    fn aurora_names_a_packages_version_or_the_builds_commit_never_a_release() {
        let aurora = || "Aurora".to_owned();
        let dir = "Aurora, directory plugins/builtin/gitlab";
        assert_eq!(
            aurora_maintains(aurora(), Some(("gitlab", Some("1.8.0"))), Some("abc1234")),
            format!("{dir}, version 1.8.0")
        );
        assert_eq!(
            aurora_maintains(aurora(), Some(("gitlab", None)), Some("abc1234")),
            dir
        );
        assert_eq!(
            aurora_maintains(aurora(), None, Some("abc1234")),
            "Aurora, commit abc1234"
        );
        assert_eq!(aurora_maintains(aurora(), None, None), "Aurora");
    }

    #[test]
    fn the_repository_comes_from_the_manifests_address() {
        for (manifest, repo) in [
            (
                "https://raw.githubusercontent.com/cern/addons/HEAD/aurora-addons.yaml",
                "https://github.com/cern/addons",
            ),
            (
                "https://u:p@gitlab.example/g/sub/r/-/raw/HEAD/aurora-addons.yaml?t=1",
                "https://gitlab.example/g/sub/r",
            ),
            (
                "https://files.example/addons/aurora-addons.yaml",
                "https://files.example/addons",
            ),
        ] {
            assert_eq!(repository_of(manifest).as_deref(), Some(repo));
        }
    }

    #[test]
    fn an_operation_is_named_whole_or_not_at_all() {
        assert!(names("use `search_things`.", "search_things"));
        assert!(names("search_things", "search_things"));
        assert!(!names(
            "search_things_v2 and re-search_things",
            "search_things"
        ));
    }
}
