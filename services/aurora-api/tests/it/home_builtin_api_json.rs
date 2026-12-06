#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (FIX-360, D-582, C-1272) The `api.json` of every built-in app reaches an agent's home, byte for
//! byte, however large it is: the real package (every file of its folder under `plugins/builtin/`)
//! is installed through the admin route, an agent holds a full grant on a connection of each app,
//! the API renders the sync (`home::render`) and the supervisor's real `HomeProjector` installs it.
//! The expected file comes from the real renderer, at full access, from the snapshot the registry
//! compiled. P6-GL2-7 found GitLab 2.0.0's (337 KB as a sync entry) missing from the home.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use crate::common::*;
use crate::plugins_lifecycle::setup;
use aurora_api::domains::plugins::registry;
use aurora_db::repo::hosted::HomeSyncClaim;
use aurora_registry::Manifest;
use aurora_registry::app_folder::{AppAccount, AppSkills, GrantAccess, SkillLine};
use aurora_supervisor::home::{HomeConfig, HomeProjector, PartOutcome};
use uuid::Uuid;

/// A scratch home removed on drop; the projection leaves read-only folders behind.
struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        fn open(p: &Path) {
            let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755));
            for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    open(&e.path());
                }
            }
        }
        open(&self.0);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Package {
    dir: PathBuf,
    /// The manifest, as an administrator of this test trusts its publisher.
    yaml: String,
    /// `(archive path, bytes, executable)`.
    files: Vec<(String, Vec<u8>, bool)>,
}

fn collect(dir: &Path, rel: &str, out: &mut Vec<(String, Vec<u8>, bool)>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        let path = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        if rel.is_empty() && matches!(name.as_str(), "hooks" | "overlay") {
            // The hooks' Rust sources and the operations overlay (a build input of
            // `agent/*/operations.json`): not package files.
            continue;
        }
        if e.file_type().unwrap().is_dir() {
            collect(&e.path(), &path, out);
        } else if path != "plugin.yaml" {
            let exec = e.metadata().unwrap().permissions().mode() & 0o111 != 0;
            out.push((path, std::fs::read(e.path()).unwrap(), exec));
        }
    }
}

/// Every package under `plugins/builtin/`, with every file of its folder.
fn builtin_packages() -> Vec<Package> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/builtin");
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&root)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("plugin.yaml").is_file())
        .collect();
    dirs.sort();
    dirs.into_iter()
        .map(|dir| {
            let yaml = std::fs::read_to_string(dir.join("plugin.yaml"))
                .unwrap()
                .replace("publisher: aurora", "publisher: acme");
            let mut files = Vec::new();
            collect(&dir, "", &mut files);
            // The built hooks module is not in the repository: a package with hooks gets the
            // fixture's compiled component (hooks do not shape an app's `api.json`).
            if yaml.lines().any(|l| l.starts_with("  hooks: [")) {
                files.push(("hooks.wasm".to_owned(), crate::connect::hooks_wasm(), false));
            }
            Package { dir, yaml, files }
        })
        .collect()
}

/// `Admin::upload_with_exec`, naming the package and the answer when the upload is refused.
async fn upload(
    h: &Harness,
    admin: &crate::plugins_lifecycle::Admin<'_>,
    yaml: &str,
    files: &[(&str, &[u8])],
    exec: &[&str],
    name: &str,
) -> serde_json::Value {
    use http_body_util::BodyExt as _;
    use tower::ServiceExt as _;
    let boundary = "XBOUNDARYX";
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"package\"; filename=\"p.aurora-plugin\"\r\nContent-Type: application/gzip\r\n\r\n"
    )
    .into_bytes();
    let mut b = aurora_registry::builder::PackageBuilder::new(yaml);
    for (p, d) in files {
        b.set_file_exec(p, d, exec.contains(p));
    }
    b.sign(
        &admin.key,
        &aurora_registry::builder::PackageBuilder::key_id(&admin.key),
    );
    body.extend_from_slice(&b.build().unwrap());
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let req = http::Request::builder()
        .method(http::Method::POST)
        .uri("/v1/admin/plugins")
        .header("cookie", &admin.cookie)
        .header("origin", ORIGIN)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(axum::body::Body::from(body))
        .unwrap();
    let res = h.app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(status, 201, "{name}: {}", String::from_utf8_lossy(&bytes));
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn every_builtin_apps_api_json_reaches_the_home_byte_for_byte() {
    let h = Harness::new().await;
    let admin = setup(&h).await;
    let packages = builtin_packages();
    assert!(packages.len() >= 15, "{} packages", packages.len());
    for p in &packages {
        let refs: Vec<(&str, &[u8])> = p
            .files
            .iter()
            .map(|(f, b, _)| (f.as_str(), b.as_slice()))
            .collect();
        let exec: Vec<&str> = p
            .files
            .iter()
            .filter(|(_, _, x)| *x)
            .map(|(f, _, _)| f.as_str())
            .collect();
        let name = p.dir.file_name().unwrap().to_string_lossy();
        let v = upload(&h, &admin, &p.yaml, &refs, &exec, &name).await;
        assert_eq!(
            v["status"], "pending_approval",
            "{name}: {} {}",
            v["violations"], v["status_reason"]
        );
        let (s, b) = admin.act(&v["id"], "approve").await;
        assert_eq!(s, 200, "{name}: {b}");
    }
    let snap = registry::active_typed(&h.state).await.unwrap().unwrap();
    let org = h.org().await;
    let ws = h.workspace(org).await;

    let mut report = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    let mut n = 0;
    for p in &packages {
        let manifest = Manifest::parse(&p.yaml, "99.0.0").unwrap();
        let version = manifest.package.version.to_string();
        for app in &manifest.apps {
            n += 1;
            let id = app.about.id.as_str();
            let entry = snap.apps.iter().find(|a| a.app_id == id).unwrap();
            let agent = Uuid::now_v7();
            sqlx::query("INSERT INTO agents (id, org_id, workspace_id, handle, name, kind, harness, effort, brief) VALUES ($1,$2,$3,$4,'Ada','hosted','fake','medium','')")
                .bind(agent).bind(org).bind(ws).bind(format!("a{n}")).execute(h.pool()).await.unwrap();
            let conn = Uuid::now_v7();
            sqlx::query("INSERT INTO app_connections (id, org_id, workspace_id, app_id, package_id, app_version, label, status, credentials_ref) VALUES ($1,$2,$3,$4,$5,$6,'acct','active','REF')")
                .bind(conn).bind(org).bind(ws).bind(id).bind(&manifest.package.id).bind(&version)
                .execute(h.pool()).await.unwrap();
            sqlx::query("INSERT INTO grants (id, workspace_id, agent_id, connection_id, mode) VALUES ($1,$2,$3,$4,'full')")
                .bind(Uuid::now_v7()).bind(ws).bind(agent).bind(conn).execute(h.pool()).await.unwrap();

            // What the real renderer makes at full access: the account, the operations file of the
            // package and the app's skills as the home lists them.
            let operations = app
                .agent
                .as_ref()
                .and_then(|a| a.operations.as_ref())
                .map(|f| {
                    let bytes = std::fs::read(p.dir.join(format!("agent/{id}/{f}"))).unwrap();
                    aurora_registry::operations::parse(&bytes).unwrap()
                });
            let ids = [id.to_owned()];
            let merged = aurora_api::domains::skills::app_skills::merge(
                aurora_api::domains::skills::app_skills::candidates(&snap, &ids),
                &Default::default(),
            );
            let skills = AppSkills {
                lines: merged
                    .winners
                    .iter()
                    .map(|w| SkillLine {
                        name: w.skill.name.clone(),
                        description: w.skill.description.clone(),
                        shadowed_by: None,
                    })
                    .collect(),
                left_out: false,
                skills_dir: ".claude/skills".into(),
            };
            let accounts = [AppAccount {
                id: conn.to_string(),
                label: "acct".into(),
                host: entry
                    .instances
                    .as_ref()
                    .and_then(|i| i.default_host.clone()),
                base_path: None,
                service: None,
                access: GrantAccess::Full,
                webhook: None,
            }];
            let expected = aurora_registry::app_folder::render_with_operations(
                entry,
                &[],
                &accounts,
                &version,
                &skills,
                operations.as_ref(),
            )
            .api_json;

            let claim = HomeSyncClaim {
                sandbox_id: Uuid::now_v7(),
                boot_id: Uuid::now_v7(),
                agent_id: agent,
                generation: 1,
                harness_id: None,
            };
            let mut c = h.pool().acquire().await.unwrap();
            let parts = aurora_api::domains::hosted::home::render(&h.state, &mut c, &claim)
                .await
                .unwrap();
            for part in &parts {
                let wire = serde_json::to_string(part).unwrap();
                assert!(
                    wire.len() <= aurora_protocol::runner::MAX_HOME_SYNC_PART,
                    "{id}"
                );
            }
            let path = format!(".aurora/apps/{id}/api.json");
            let pieces: usize = parts
                .iter()
                .filter(|p| p.part.kind.as_str() == "file_pieces")
                .flat_map(|p| p.part.entries.iter())
                .filter(|e| e["path"] == path)
                .count();

            let home =
                Home(std::env::temp_dir().join(format!("aurora-api-json-{}", Uuid::now_v7())));
            std::fs::create_dir_all(&home.0).unwrap();
            let mut projector = HomeProjector::new(HomeConfig {
                root: home.0.clone(),
                skills_dir: Some(".claude/skills".into()),
                instruction_files: vec!["AGENTS.md".into()],
                pg: None,
                agent_cli: false,
            });
            let mut outcome = PartOutcome::Staged;
            for part in &parts {
                outcome = projector.apply_part(part).unwrap();
            }
            assert_eq!(outcome, PartOutcome::ReadyToCommit(1), "{id}");
            projector.commit(1).unwrap();

            let installed = std::fs::read(home.0.join(&path)).ok();
            match &expected {
                Some(want) => {
                    report.push(format!(
                        "{id}: api.json {} bytes ({} as an entry), {pieces} pieces",
                        want.len(),
                        serde_json::to_string(want).unwrap().len()
                    ));
                    match installed {
                        None => failures.push(format!("{id}: no api.json in the home")),
                        Some(got) if got != want.as_bytes() => {
                            failures.push(format!("{id}: the installed api.json differs"));
                        }
                        Some(_) => {
                            let mode = std::fs::metadata(home.0.join(&path))
                                .unwrap()
                                .permissions()
                                .mode();
                            assert_eq!(mode & 0o777, 0o444, "{id}");
                        }
                    }
                }
                None => assert!(installed.is_none(), "{id}: an api.json nobody renders"),
            }
            if id == "gitlab" && pieces < 2 {
                failures.push(format!(
                    "gitlab: its api.json must travel in pieces, got {pieces}"
                ));
            }
        }
    }
    eprintln!("api.json of the built-in apps:\n{}", report.join("\n"));
    assert!(report.iter().any(|r| r.starts_with("gitlab:")));
    assert!(report.iter().any(|r| r.starts_with("github:")));
    assert!(failures.is_empty(), "{failures:#?}");
}
