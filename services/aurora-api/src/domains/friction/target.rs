//! (P6-FRIC-1A, C-1193, D-527(c), (e), SEC-181 (1)) What a report is about. [`resolve`] is the
//! only resolver: a name resolves only against what **this agent** can use now (the apps its home
//! lists, its catalogue, its effective skills), so every other name, whether it exists elsewhere
//! or not, is the same [`TargetError::Unknown`].

use crate::domains::hosted::home::granted_connections_pooled;
use crate::domains::skills::{app_skills, service as skills};
use crate::domains::tools::ToolCallContext;
use aurora_core::ApiError;
use aurora_db::DbError;
use aurora_db::repo::{agents, friction, hosted};
use aurora_registry::snapshot::{AppEntry, Snapshot};
use chrono::{DateTime, Utc};
use uuid::Uuid;

/// The one refusal (C-1193). It never says whether the target exists elsewhere.
pub const UNKNOWN_MESSAGE: &str = "There is nothing by that name that you can report on. Name an app operation (`<app>/<operation>`), an app, a platform tool (`aurora/<name>`), `aurora-agent`, an app or library skill (`skill/<name>`), or `sandbox`.";

/// The seven kinds of target (C-1195).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    AppOperation,
    App,
    PlatformTool,
    AuroraAgent,
    AppSkill,
    LibrarySkill,
    Sandbox,
}

impl Kind {
    pub const ALL: [Self; 7] = [
        Self::AppOperation,
        Self::App,
        Self::PlatformTool,
        Self::AuroraAgent,
        Self::AppSkill,
        Self::LibrarySkill,
        Self::Sandbox,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AppOperation => "app_operation",
            Self::App => "app",
            Self::PlatformTool => "platform_tool",
            Self::AuroraAgent => "aurora_agent",
            Self::AppSkill => "app_skill",
            Self::LibrarySkill => "library_skill",
            Self::Sandbox => "sandbox",
        }
    }
}

/// Which of this turn's failures are evidence of a report on a target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvidenceOf {
    /// Requests to the app, of one catalogue tool only when given.
    Requests { app: String, tool: Option<String> },
    /// Failed platform tool calls, of one tool only when given.
    ToolCalls(Option<String>),
    /// Nothing the platform records belongs to this target.
    Nothing,
}

/// A target the agent can use, with what the server adds to its report (D-527(e)).
#[derive(Debug, Clone)]
pub struct ResolvedTarget {
    pub kind: Kind,
    /// The canonical name, e.g. `<app>/<operation>`.
    pub target: String,
    /// `aurora`, `addon:<id>`, `publisher:<name>` or `library:<url>`.
    pub maintainer: String,
    pub version: String,
    /// A library skill: when its version was pinned.
    pub version_at: Option<DateTime<Utc>>,
    pub package_id: Option<String>,
    pub library_id: Option<Uuid>,
    pub evidence: EvidenceOf,
}

#[derive(Debug)]
pub enum TargetError {
    /// Nothing this agent can use has that name.
    Unknown,
    /// The platform could not look.
    Failed(ApiError),
}

impl From<ApiError> for TargetError {
    fn from(e: ApiError) -> Self {
        Self::Failed(e)
    }
}

impl From<DbError> for TargetError {
    fn from(e: DbError) -> Self {
        Self::Failed(e.into())
    }
}

/// Aurora itself, at this release.
fn aurora(kind: Kind, target: String, evidence: EvidenceOf) -> ResolvedTarget {
    ResolvedTarget {
        kind,
        target,
        maintainer: "aurora".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        version_at: None,
        package_id: None,
        library_id: None,
        evidence,
    }
}

/// Resolves `target` in the order of C-1193.
pub async fn resolve(ctx: &ToolCallContext, target: &str) -> Result<ResolvedTarget, TargetError> {
    if let Some(tool) = target.strip_prefix("aurora/") {
        let catalogue = crate::domains::tools::catalogue(&ctx.state, ctx.agent.agent_id).await?;
        if !catalogue.iter().any(|t| t.name == tool) {
            return Err(TargetError::Unknown);
        }
        return Ok(aurora(
            Kind::PlatformTool,
            target.to_owned(),
            EvidenceOf::ToolCalls(Some(tool.to_owned())),
        ));
    }
    if target == "aurora-agent" {
        return Ok(aurora(
            Kind::AuroraAgent,
            target.to_owned(),
            EvidenceOf::ToolCalls(None),
        ));
    }
    if target == "sandbox" {
        return Ok(aurora(
            Kind::Sandbox,
            target.to_owned(),
            EvidenceOf::Nothing,
        ));
    }
    let agent = agents::get(&ctx.agent.pool, ctx.agent.agent_id)
        .await?
        .ok_or(TargetError::Unknown)?;
    if let Some(name) = target.strip_prefix("skill/") {
        return skill(ctx, &agent, name).await;
    }
    let (app_id, operation) = match target.split_once('/') {
        Some((a, o)) => (a, Some(o)),
        None => (target, None),
    };
    app(ctx, &agent, app_id, operation).await
}

/// A skill of the agent's effective set (C-1133): an app skill, or one from a library. The
/// agent's, workspace's and organization's own skills are not (their authors already read them).
async fn skill(
    ctx: &ToolCallContext,
    agent: &agents::AgentRow,
    name: &str,
) -> Result<ResolvedTarget, TargetError> {
    let effective = skills::effective(&ctx.agent.pool, agent).await?;
    if let Some(own) = effective.items.iter().find(|i| i.view.row.name == name) {
        let row = &own.view.row;
        let (Some(library), Some(commit)) = (row.library_id, row.library_commit_sha.clone()) else {
            return Err(TargetError::Unknown);
        };
        let url = friction::library_url(&ctx.agent.pool, library)
            .await?
            .ok_or(TargetError::Unknown)?;
        return Ok(ResolvedTarget {
            kind: Kind::LibrarySkill,
            target: format!("skill/{name}"),
            // A library's address is a checked clone URL; one that isn't would be left out.
            maintainer: format!(
                "library:{}",
                crate::domains::friction::public_url(&url).unwrap_or_default()
            ),
            version: commit,
            version_at: row.library_pinned_at,
            package_id: None,
            library_id: Some(library),
            evidence: EvidenceOf::Nothing,
        });
    }
    let apps = app_skills::effective_of(&ctx.state, agent, &effective).await?;
    let found = apps
        .items
        .iter()
        .find(|s| s.skill.name == name)
        .ok_or(TargetError::Unknown)?;
    let snap = snapshot(ctx).await?;
    let entry = snap
        .apps
        .iter()
        .find(|a| a.app_id == found.app_id)
        .ok_or(TargetError::Unknown)?;
    package_target(
        ctx,
        &snap,
        entry,
        Kind::AppSkill,
        format!("skill/{name}"),
        EvidenceOf::Nothing,
    )
    .await
}

/// An app the agent's home lists (`24 §7`), or one operation of it.
async fn app(
    ctx: &ToolCallContext,
    agent: &agents::AgentRow,
    app_id: &str,
    operation: Option<&str>,
) -> Result<ResolvedTarget, TargetError> {
    let listed =
        granted_connections_pooled(&ctx.state, agent.id, agent.org_id, agent.workspace_id).await?;
    let of_app: Vec<&hosted::HomeAppConn> = listed.iter().filter(|c| c.app_id == app_id).collect();
    if of_app.is_empty() {
        return Err(TargetError::Unknown);
    }
    let snap = snapshot(ctx).await?;
    let entry = snap
        .apps
        .iter()
        .find(|a| a.app_id == app_id)
        .ok_or(TargetError::Unknown)?;
    let Some(operation) = operation else {
        return package_target(
            ctx,
            &snap,
            entry,
            Kind::App,
            app_id.to_owned(),
            EvidenceOf::Requests {
                app: app_id.to_owned(),
                tool: None,
            },
        )
        .await;
    };
    let file = operations_of(ctx, entry).await?;
    // The host `api.json` computes an operation's catalogue tool with: the first account's.
    let host = of_app.iter().find_map(|c| {
        c.instance_host
            .clone()
            .or_else(|| c.tenant_host.clone())
            .or_else(|| {
                entry
                    .instances
                    .as_ref()
                    .and_then(|i| i.default_host.clone())
            })
    });
    let tool = aurora_registry::app_folder::operation_tool(entry, file.as_ref(), host, operation)
        .ok_or(TargetError::Unknown)?;
    let evidence = match tool {
        Some(tool) => EvidenceOf::Requests {
            app: app_id.to_owned(),
            tool: Some(tool),
        },
        // No catalogue tool covers it, so no logged request can be told to be this operation's.
        None => EvidenceOf::Nothing,
    };
    package_target(
        ctx,
        &snap,
        entry,
        Kind::AppOperation,
        format!("{app_id}/{operation}"),
        evidence,
    )
    .await
}

async fn snapshot(ctx: &ToolCallContext) -> Result<Snapshot, TargetError> {
    crate::domains::plugins::registry::active_typed(&ctx.state)
        .await?
        .ok_or(TargetError::Unknown)
}

/// The package's operations file, if it has a readable one (as `api.json` reads it).
async fn operations_of(
    ctx: &ToolCallContext,
    app: &AppEntry,
) -> Result<Option<aurora_registry::operations::OperationsFile>, TargetError> {
    let Some(r) = app.agent.as_ref().and_then(|a| a.operations.as_ref()) else {
        return Ok(None);
    };
    let bytes = aurora_db::repo::plugins::get_agent_blob(&ctx.agent.pool, &r.sha256).await?;
    Ok(bytes.and_then(|b| aurora_registry::operations::parse(&b).ok()))
}

/// Who maintains what a package ships: Aurora, the addon source it came from, else its
/// publisher (`publisher` when the installed row is gone).
pub(super) fn maintainer_of(origin: Option<friction::PackageOrigin>, publisher: &str) -> String {
    match origin {
        Some(o) if o.source == "builtin" => "aurora".to_owned(),
        Some(o) if o.source == "addon" && o.source_id.is_some() => {
            format!("addon:{}", o.source_id.unwrap_or_default())
        }
        Some(o) => format!("publisher:{}", o.publisher),
        None => format!("publisher:{publisher}"),
    }
}

/// Maintainer and version of something an app package ships (D-527(e)).
async fn package_target(
    ctx: &ToolCallContext,
    snap: &Snapshot,
    app: &AppEntry,
    kind: Kind,
    target: String,
    evidence: EvidenceOf,
) -> Result<ResolvedTarget, TargetError> {
    let package = snap
        .packages
        .iter()
        .find(|p| p.package_id == app.package_id)
        .ok_or(TargetError::Unknown)?;
    let origin = friction::package_origin(
        &ctx.agent.pool,
        &package.package_id,
        &package.version,
        &package.digest,
    )
    .await?;
    let maintainer = maintainer_of(origin, &package.publisher);
    Ok(ResolvedTarget {
        kind,
        target,
        maintainer,
        version: package.version.clone(),
        version_at: None,
        package_id: Some(package.package_id.clone()),
        library_id: None,
        evidence,
    })
}
