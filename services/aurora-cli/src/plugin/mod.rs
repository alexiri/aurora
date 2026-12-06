//! `aurora plugin ...` (docs/09 §12): package development tooling. Everything here is
//! offline; validation, compilation and fixture runs reuse the registry and gateway code.

mod cmds;
mod hooktest;
mod openapi;
mod pack;
mod preview;

use anyhow::Result;
use clap::Subcommand;
use std::path::PathBuf;

pub use cmds::Reserved;

#[derive(Subcommand)]
pub enum PluginCmd {
    /// Scaffold a package directory.
    New {
        id: String,
        /// Parent directory (default: current).
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long, default_value = "example")]
        publisher: String,
    },
    /// Assemble `<id>-<version>.aurora-plugin` from a source directory.
    Build {
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Output file (default: `<id>-<version>.aurora-plugin` in the current directory).
        #[arg(long)]
        out: Option<PathBuf>,
        /// Sign with this key file (see `keygen`).
        #[arg(long)]
        key: Option<PathBuf>,
    },
    /// Run the linter (signature, manifest rules, wildcard proofs, zones, hooks).
    Validate {
        /// Package archive or source directory.
        package: PathBuf,
        /// Trust this public key file for the package's publisher.
        #[arg(long)]
        pubkey: Vec<PathBuf>,
        /// Accept a missing signature (dev only).
        #[arg(long)]
        allow_unsigned: bool,
        /// Extra reserved host pattern (repeatable; `*.aurora.internal` is always reserved).
        #[arg(long)]
        reserved_host: Vec<String>,
        /// Instance external URL; its host is reserved.
        #[arg(long)]
        external_url: Option<String>,
        /// App id of another package (the built-ins) that a skill name is checked against
        /// (repeatable; default: only this package's own apps, FIX-221).
        #[arg(long)]
        other_app_id: Vec<String>,
        #[arg(long, default_value = cmds::CORE_VERSION)]
        core_version: String,
    },
    /// Print the registry snapshot this package contributes.
    Compile { package: PathBuf },
    /// Validate, compile and run `tests/*.yaml` through the check-snapshot runner.
    Test {
        /// Package archive or source directory.
        package: PathBuf,
        /// Trust this public key file for the package's publisher (repeatable).
        #[arg(long)]
        pubkey: Vec<PathBuf>,
        /// Extra reserved host pattern (repeatable; `*.aurora.internal` is always reserved).
        #[arg(long)]
        reserved_host: Vec<String>,
        /// Instance external URL; its host is reserved.
        #[arg(long)]
        external_url: Option<String>,
        /// App id of another package that a skill name is checked against (repeatable).
        #[arg(long)]
        other_app_id: Vec<String>,
        #[arg(long, default_value = cmds::CORE_VERSION)]
        core_version: String,
    },
    /// Write `SIGNATURE` into an archive.
    Sign {
        package: PathBuf,
        #[arg(long)]
        key: PathBuf,
        /// Output (default: overwrite the input).
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Create an ed25519 key pair (`<out>` private, `<out>.pub` public).
    Keygen {
        #[arg(long)]
        out: PathBuf,
    },
    /// Render what an agent would get for a sample account: the files Aurora writes in
    /// `apps/<app_id>/` and the app's skills as projected into the skills folder, provenance
    /// line and modes included (docs/24 §10).
    Preview {
        /// Package archive or source directory.
        #[arg(default_value = ".")]
        package: PathBuf,
        /// One app of the package (default: every app).
        #[arg(long)]
        app: Option<String>,
        /// The sample account's grant: `custom` marks read tools allowed and write tools needing
        /// approval.
        #[arg(long, default_value = "custom", value_parser = ["full", "custom"])]
        access: String,
        /// Write `<out>/apps/<app_id>/<file>` and `<out>/skills/<name>/…` instead of printing.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Read a local OpenAPI 3.0/3.1 document, write `agent/<app>/operations.json` and print a
    /// `tools:` skeleton (docs/24 §10). Offline and deterministic.
    ImportOpenapi {
        /// The OpenAPI document (JSON or YAML).
        file: PathBuf,
        /// The app the files belong to (`agent/<app>/`).
        #[arg(long)]
        app: String,
        /// Host of the skeleton's tools (default: the first `servers[].url`).
        #[arg(long)]
        host: Option<String>,
        /// The package directory (default: the current one).
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// (apps whose tools have routes) The package's `plugin.yaml`: keep only the operations
        /// its named routes and read families reach (never a fallback tool or a refused path).
        #[arg(long)]
        manifest: Option<PathBuf>,
        /// With `--manifest`: the hand-kept operations file merged by method and path.
        #[arg(long)]
        overlay: Option<PathBuf>,
    },
    /// Render the setup guide and permissions table.
    Docs {
        package: PathBuf,
        #[arg(long, default_value = "md", value_parser = ["md", "html"])]
        format: String,
    },
}

pub fn run(cmd: PluginCmd) -> Result<i32> {
    match cmd {
        PluginCmd::New { id, dir, publisher } => cmds::new(&id, &dir, &publisher),
        PluginCmd::Build { dir, out, key } => cmds::build(&dir, out, key),
        PluginCmd::Validate {
            package,
            pubkey,
            allow_unsigned,
            reserved_host,
            external_url,
            other_app_id,
            core_version,
        } => cmds::validate(
            &package,
            &pubkey,
            allow_unsigned,
            &Reserved::new(reserved_host, external_url, other_app_id),
            &core_version,
        ),
        PluginCmd::Compile { package } => cmds::compile(&package),
        PluginCmd::Test {
            package,
            pubkey,
            reserved_host,
            external_url,
            other_app_id,
            core_version,
        } => cmds::test(
            &package,
            &pubkey,
            &Reserved::new(reserved_host, external_url, other_app_id),
            &core_version,
        ),
        PluginCmd::Sign { package, key, out } => cmds::sign(&package, &key, out),
        PluginCmd::Keygen { out } => cmds::keygen(&out),
        PluginCmd::Preview {
            package,
            app,
            access,
            out,
        } => preview::preview(&package, app.as_deref(), &access, out.as_deref()),
        PluginCmd::ImportOpenapi {
            file,
            app,
            host,
            dir,
            manifest,
            overlay,
        } => openapi::import(
            &file,
            &app,
            host.as_deref(),
            &dir,
            manifest.as_deref(),
            overlay.as_deref(),
        ),
        PluginCmd::Docs { package, format } => cmds::docs(&package, &format),
    }
}
