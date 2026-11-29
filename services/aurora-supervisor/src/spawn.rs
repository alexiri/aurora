//! The only place a child process is created (SEC-34, decision I-23).
//!
//! The supervisor cannot remove `AURORA_BOOT` from its own environment (no `unsafe`), so every
//! child starts from a **rebuilt** environment: `env_clear()`, then the supervisor's container
//! environment (`docs/11-runner-sandboxes.md` §The boot document: TZ, HOME, proxy and CA
//! variables, and the snapshot's app `env` entries) and per-spawn additions, each passed through
//! the same secret filter. `AURORA_BOOT*`, platform credentials (`aub_`/`aup_`) and
//! secret-shaped names with a non-placeholder value never reach a child.
//!
//! Enforcement against bypass: `clippy.toml` (this crate) lists `Command::new` as a disallowed
//! method, and the `no_direct_spawn` test below greps the sources.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::ops::{Deref, DerefMut};
use std::sync::{Mutex, MutexGuard, OnceLock};

/// (FIX-138) The one `PATH` of the image: the agent's own tools (`npm -g`, `/workspace/.local`;
/// then the executables of its gems and of `pixi global install`), the harness wrappers
/// (`/opt/aurora/bin`), then the system.
/// Keep identical to the image's `ENV PATH`, `/etc/profile.d/aurora.sh` (bash) and `/etc/zshenv`
/// (zsh); a turn and the terminal use it too.
pub const IMAGE_PATH: &str = "/workspace/.local/bin:/workspace/.local/share/gem/bin:\
                              /workspace/.pixi/bin:/opt/aurora/bin:/usr/local/bin:/usr/bin:/bin";
const DEFAULT_PATH: &str = IMAGE_PATH;
/// (FIX-298) Where `gem install` and `bundle install` write: the home, so gems need no root and
/// persist with it. The image's `ENV GEM_HOME`; its `bin` is on [`IMAGE_PATH`].
const DEFAULT_GEM_HOME: &str = "/workspace/.local/share/gem";
/// (D-517) pixi's installed tools (`PIXI_HOME`, whose `bin` is on [`IMAGE_PATH`]) and its cache
/// (`PIXI_CACHE_DIR`, `crate::tool_cache` prunes it at boot). The image's `ENV`.
const DEFAULT_PIXI_HOME: &str = "/workspace/.pixi";
const DEFAULT_PIXI_CACHE_DIR: &str = "/workspace/.cache/pixi";
/// Credential stand-in that is safe to pass (`adapters::claude_code::config::PLACEHOLDER`).
const PLACEHOLDER: &str = "aurora-placeholder";

/// Whether a variable may reach a child: never the boot document, never a platform
/// credential (`aub_`/`aup_`), and no secret-shaped name unless the value is the placeholder.
fn may_pass(key: &str, value: &str) -> bool {
    let k = key.to_ascii_uppercase();
    if k.starts_with("AURORA_BOOT") || PLATFORM_PREFIXES.iter().any(|p| value.starts_with(p)) {
        return false;
    }
    // (P4-LLM-5) Claude Code's "skip auth" switches end in `_AUTH` but carry the flag `1`, not a credential:
    // without them the CLI looks for AWS/Google credentials the sandbox must never hold.
    if SKIP_AUTH_SWITCHES.contains(&k.as_str()) {
        return value == "1";
    }
    let secret_name = SECRET_SUFFIXES.iter().any(|s| k.ends_with(s))
        || ["TOKEN", "SECRET", "PASSWORD", "DATABASE_URL", "DB_URL"].contains(&k.as_str());
    !secret_name || value == PLACEHOLDER
}

/// The exact names of Claude Code's provider "skip auth" switches (value `1` only).
const SKIP_AUTH_SWITCHES: [&str; 2] = [
    "CLAUDE_CODE_SKIP_BEDROCK_AUTH",
    "CLAUDE_CODE_SKIP_VERTEX_AUTH",
];

/// (FIX-114, SEC-34) Every platform token prefix (`aurora_core::token::TokenPrefix`): a value
/// that starts with one is a platform credential whatever the variable is called.
const PLATFORM_PREFIXES: [&str; 20] = [
    "aug_", "aub_", "auc_", "auk_", "auo_", "aur_", "aun_", "aut_", "auw_", "aus_", "aui_", "aup_",
    "auh_", "aud_", "aul_", "auv_", "aux_", "auy_", "auf_", "auz_",
];

/// Secret-shaped name endings (upper-cased): token/secret/password/key/credential(s)/DSN/pass/
/// pwd/auth/apikey.
const SECRET_SUFFIXES: [&str; 12] = [
    "_TOKEN",
    "_SECRET",
    "_PASSWORD",
    "_KEY",
    "_CREDENTIALS",
    "_CREDENTIAL",
    "_DSN",
    "_PASS",
    "_PWD",
    "_AUTH",
    "_APIKEY",
    "_DATABASE_URL",
];

/// The complete environment of a child: the filtered supervisor environment, then `extra`
/// (later entries win; rejected entries are dropped).
pub fn child_env<K, V>(extra: impl IntoIterator<Item = (K, V)>) -> Vec<(OsString, OsString)>
where
    K: AsRef<OsStr>,
    V: AsRef<OsStr>,
{
    let mut env: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(k, v)| match (k.to_str(), v.to_str()) {
            (Some(ks), Some(vs)) => may_pass(ks, vs),
            _ => false,
        })
        .collect();
    for (name, default) in [
        ("PATH", DEFAULT_PATH),
        ("GEM_HOME", DEFAULT_GEM_HOME),
        ("PIXI_HOME", DEFAULT_PIXI_HOME),
        ("PIXI_CACHE_DIR", DEFAULT_PIXI_CACHE_DIR),
    ] {
        if !env.iter().any(|(k, _)| k == name) {
            env.push((name.into(), default.into()));
        }
    }
    for (k, v) in extra {
        let (Some(ks), Some(vs)) = (k.as_ref().to_str(), v.as_ref().to_str()) else {
            continue;
        };
        if !may_pass(ks, vs) {
            continue;
        }
        env.retain(|(ek, _)| ek != k.as_ref());
        env.push((k.as_ref().to_owned(), v.as_ref().to_owned()));
    }
    env
}

/// `std::process::Command` with a scrubbed environment.
#[allow(clippy::disallowed_methods)]
pub fn command<K, V>(
    program: impl AsRef<OsStr>,
    extra: impl IntoIterator<Item = (K, V)>,
) -> std::process::Command
where
    K: AsRef<OsStr>,
    V: AsRef<OsStr>,
{
    let mut c = std::process::Command::new(program);
    c.env_clear().envs(child_env(extra));
    c
}

/// `tokio::process::Command` with a scrubbed environment.
#[allow(clippy::disallowed_methods)]
pub fn tokio_command<K, V>(
    program: impl AsRef<OsStr>,
    extra: impl IntoIterator<Item = (K, V)>,
) -> tokio::process::Command
where
    K: AsRef<OsStr>,
    V: AsRef<OsStr>,
{
    let mut c = tokio::process::Command::new(program);
    c.env_clear().envs(child_env(extra));
    c
}

/// The pids of the children a handle of this process owns, each with how many handles hold it
/// (a pid is reused once its child was waited for, maybe before that handle is dropped).
fn owned() -> MutexGuard<'static, HashMap<u32, usize>> {
    static OWNED: OnceLock<Mutex<HashMap<u32, usize>>> = OnceLock::new();
    OWNED
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// A child of this process and the mark that it has an owner: while this lives, the orphan
/// reaper ([`crate::process::spawn_reaper`]) leaves the pid alone, so that the exit status
/// reaches the owner and the pid stays the child's until the owner waits for it.
#[derive(Debug)]
pub struct OwnedChild {
    // (Declared first: the handle is dropped before the mark.)
    child: tokio::process::Child,
    _mark: Mark,
}

#[derive(Debug)]
struct Mark(Option<u32>);

impl Drop for Mark {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            let mut g = owned();
            if let Some(n) = g.get_mut(&pid) {
                *n -= 1;
                if *n == 0 {
                    g.remove(&pid);
                }
            }
        }
    }
}

impl Deref for OwnedChild {
    type Target = tokio::process::Child;
    fn deref(&self) -> &Self::Target {
        &self.child
    }
}

impl DerefMut for OwnedChild {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.child
    }
}

impl OwnedChild {
    /// [`tokio::process::Child::wait_with_output`].
    pub async fn wait_with_output(self) -> std::io::Result<std::process::Output> {
        let Self { child, _mark } = self;
        child.wait_with_output().await
    }
}

/// The only way a tokio child is started: spawned and marked as owned in one step, so that the
/// reaper never sees it unmarked.
#[allow(clippy::disallowed_methods)]
pub fn spawn(cmd: &mut tokio::process::Command) -> std::io::Result<OwnedChild> {
    let mut g = owned();
    let child = cmd.spawn()?;
    let pid = child.id();
    if let Some(pid) = pid {
        *g.entry(pid).or_insert(0) += 1;
    }
    drop(g);
    Ok(OwnedChild {
        child,
        _mark: Mark(pid),
    })
}

/// Reaps the zombie child `pid` if no handle owns it (the orphan reaper's only wait).
pub(crate) fn reap_unowned(pid: i32) {
    // Held across the wait: no child can be spawned with this pid in between.
    let g = owned();
    if u32::try_from(pid).is_ok_and(|p| g.contains_key(&p)) {
        return;
    }
    if let Some(p) = rustix::process::Pid::from_raw(pid) {
        let _ = rustix::process::waitpid(Some(p), rustix::process::WaitOptions::NOHANG);
    }
}

/// Replaces this process with `program` under a fully scrubbed environment (FIX-054): the
/// PTY bootstrap (`crate::pty`) has already made the session and taken the controlling
/// terminal and arranges its own stdio, so the shell is exec'd in-process — a spawned
/// child would inherit the supervisor's session and lose the ctty work. Safe: std's
/// `CommandExt::exec` performs the `execve` itself; rustix's own `execvp` is a panic stub
/// (its `not_implemented` module), and `pre_exec` is `unsafe` (forbidden here).
///
/// Lives here because [`no_direct_spawn`] allows process creation only in this file, and
/// `exec` is that primitive. Diverges on success (never returns); on failure the error is
/// returned (and the bootstrap reports a dead shell). Note `CommandExt::exec` returns the
/// error itself, not a `Result`, and never returns on success.
#[allow(clippy::disallowed_methods)]
pub fn exec(shell: &str, args: &[String], env: Vec<(OsString, OsString)>) -> std::io::Error {
    use std::os::unix::process::CommandExt as _;
    std::process::Command::new(shell)
        .args(args)
        .env_clear()
        .envs(env)
        .exec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_filtered() {
        assert!(!may_pass("AURORA_BOOT", "x"));
        assert!(!may_pass("FOO", "aub_123"));
        assert!(!may_pass("DEPLOY_TOKEN", "real-value"));
        assert!(may_pass("ANTHROPIC_AUTH_TOKEN", PLACEHOLDER));
        assert!(may_pass("HTTPS_PROXY", "http://127.0.0.1:3128"));
        let env = child_env([("AURORA_BOOT", "s"), ("MY_APP", "1")]);
        assert!(env.iter().all(|(k, _)| k != "AURORA_BOOT"));
        assert!(env.iter().any(|(k, v)| k == "MY_APP" && v == "1"));
        assert!(env.iter().any(|(k, _)| k == "PATH"));
    }

    /// (P4-LLM-5) The Bedrock/Vertex skip-auth flags reach the child, with the value `1` only; other `_AUTH` names still do not.
    #[test]
    fn skip_auth_switches_pass_with_the_flag_only() {
        for n in [
            "CLAUDE_CODE_SKIP_BEDROCK_AUTH",
            "CLAUDE_CODE_SKIP_VERTEX_AUTH",
        ] {
            assert!(may_pass(n, "1"), "{n}");
            assert!(!may_pass(n, "real-value"), "{n}");
        }
        assert!(!may_pass("CLAUDE_CODE_SKIP_OTHER_AUTH", "1"));
        let env = child_env([("CLAUDE_CODE_SKIP_BEDROCK_AUTH", "1")]);
        assert!(
            env.iter()
                .any(|(k, v)| k == "CLAUDE_CODE_SKIP_BEDROCK_AUTH" && v == "1")
        );
    }

    /// (FIX-298, D-517) A child gets a gem home and pixi's two folders inside the agent's home,
    /// and the one `PATH` finds the gems' executables and then the tools `pixi global install`
    /// put there, right after the agent's own `~/.local/bin`.
    #[test]
    fn a_child_gets_the_tool_homes_and_the_path_that_finds_their_executables() {
        let env = child_env([("PATH", IMAGE_PATH)]);
        let get = |name: &str| {
            env.iter()
                .find(|(k, _)| k == name)
                .and_then(|(_, v)| v.to_str())
                .map(str::to_owned)
        };
        // The supervisor's own value (the image's `ENV`) wins; without one, the image's.
        let want =
            std::env::var("GEM_HOME").unwrap_or_else(|_| "/workspace/.local/share/gem".to_owned());
        assert_eq!(get("GEM_HOME"), Some(want));
        for (name, default) in [
            ("PIXI_HOME", "/workspace/.pixi"),
            ("PIXI_CACHE_DIR", "/workspace/.cache/pixi"),
        ] {
            let want = std::env::var(name).unwrap_or_else(|_| default.to_owned());
            assert_eq!(get(name), Some(want), "{name}");
        }
        // The cache the boot prunes is the one the children use.
        assert_eq!(
            format!("/workspace/{}", crate::tool_cache::CACHE_DIR),
            "/workspace/.cache/pixi"
        );
        assert_eq!(
            get("PATH").as_deref(),
            Some(
                "/workspace/.local/bin:/workspace/.local/share/gem/bin:/workspace/.pixi/bin:\
                 /opt/aurora/bin:/usr/local/bin:/usr/bin:/bin"
            )
        );
        // `GEM_PATH` stays unset, so RubyGems still finds the system's default gems.
        assert_eq!(get("GEM_PATH"), std::env::var("GEM_PATH").ok());
    }

    /// (FIX-114) Every added name suffix and every platform token prefix is refused.
    #[test]
    fn extended_secret_names_and_prefixes_are_filtered() {
        for name in [
            "DATABASE_URL",
            "REPORTING_DSN",
            "DB_PASS",
            "DB_PWD",
            "SERVICE_AUTH",
            "VENDOR_APIKEY",
            "CLOUD_CREDENTIAL",
            "LEGACY_CREDENTIALS",
        ] {
            assert!(!may_pass(name, "real-value"), "{name}");
            assert!(may_pass(name, PLACEHOLDER), "{name} with the placeholder");
        }
        for prefix in PLATFORM_PREFIXES {
            assert!(!may_pass("ANY_NAME", &format!("{prefix}abc")), "{prefix}");
        }
        assert!(may_pass("EDITOR", "vim"));
        assert!(may_pass("LANG", "C.UTF-8"));
    }

    /// No source file other than this one may create a process directly.
    #[test]
    fn no_direct_spawn() {
        fn walk(dir: &std::path::Path, hits: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, hits);
                } else if p.extension().is_some_and(|x| x == "rs")
                    && p.file_name().is_some_and(|n| n != "spawn.rs")
                {
                    let s = std::fs::read_to_string(&p).unwrap();
                    let needle = ["Command", "::new("].concat();
                    if s.contains(&needle) {
                        hits.push(p.display().to_string());
                    }
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut hits = Vec::new();
        walk(&root.join("src"), &mut hits);
        walk(&root.join("tests"), &mut hits);
        assert!(hits.is_empty(), "use crate::spawn instead: {hits:?}");
    }
}
