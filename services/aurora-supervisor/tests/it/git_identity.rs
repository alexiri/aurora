//! (FIX-337, D-559) The sandbox's default git identity: `/run/aurora/gitconfig`, written at boot
//! from `AURORA_GIT_NAME` / `AURORA_GIT_EMAIL` and included by the image's `/etc/gitconfig`. It is
//! system-level configuration, so every identity the agent or a repository sets wins. The name is a
//! person's choice and therefore untrusted: it can never add configuration of its own.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use crate::common::TempDir;
use aurora_supervisor::boot::write_git_identity;
use aurora_supervisor::spawn::command;

const IMAGE_GITCONFIG: &str = include_str!("../../../../images/sandbox/etc/gitconfig");
const EMAIL: &str = "agent-00000000-0000-0000-0000-000000000003@noreply.aurora.example.org";

/// `git` with `system` as the system configuration and `home` as the home; success and stdout.
fn git(home: &Path, system: &Path, cwd: &Path, args: &[&str]) -> (bool, String) {
    let mut c = command(
        "git",
        [
            ("HOME", home.as_os_str()),
            ("XDG_CONFIG_HOME", home.as_os_str()),
            ("GIT_CONFIG_SYSTEM", system.as_os_str()),
        ],
    );
    for k in [
        "GIT_CONFIG_NOSYSTEM",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_DIR",
        "GIT_AUTHOR_NAME",
        "GIT_AUTHOR_EMAIL",
        "GIT_COMMITTER_NAME",
        "GIT_COMMITTER_EMAIL",
        "EMAIL",
    ] {
        c.env_remove(k);
    }
    let o = c.current_dir(cwd).args(args).output().unwrap();
    (
        o.status.success(),
        String::from_utf8_lossy(&o.stdout).into_owned(),
    )
}

/// Every `key=value` of one configuration file, as git reads it (NUL-separated).
fn listed(dir: &Path, file: &Path) -> Vec<String> {
    let (ok, out) = git(
        dir,
        Path::new("/dev/null"),
        dir,
        &["config", "--file", file.to_str().unwrap(), "--list", "-z"],
    );
    assert!(ok, "git cannot read the written file");
    out.split_terminator('\0').map(str::to_owned).collect()
}

#[test]
fn the_identity_is_written_quoted_with_mode_0644() {
    let tmp = TempDir::new();
    let d = tmp.path();
    let f = d.join("gitconfig");
    let name = r#"Dan "the" \ Agent # ; [core] \n"#;
    write_git_identity(&f, Some(name), Some(EMAIL)).unwrap();
    assert_eq!(
        std::fs::read_to_string(&f).unwrap(),
        format!(
            "[user]\n\tname = \"Dan \\\"the\\\" \\\\ Agent # ; [core] \\\\n\"\n\temail = \"{EMAIL}\"\n"
        )
    );
    assert_eq!(
        std::fs::metadata(&f).unwrap().permissions().mode() & 0o777,
        0o644
    );
    assert_eq!(
        listed(d, &f),
        [format!("user.name\n{name}"), format!("user.email\n{EMAIL}")]
    );
}

#[test]
fn a_hostile_name_or_address_adds_no_configuration() {
    let tmp = TempDir::new();
    let d = tmp.path();
    let f = d.join("gitconfig");
    for hostile in [
        "x\n[core]\n\tsshCommand = evil",
        "x\r\n[alias]\r\n\tco = !evil",
        "x\"\n[core]\n\thooksPath = /tmp\n#",
        "x\\\n[core]\n\tpager = evil",
        "x\\",
        "x\"",
        "x\u{0}y\t\u{8}\u{1b}[include]",
    ] {
        write_git_identity(&f, Some(hostile), Some(hostile)).unwrap();
        let entries = listed(d, &f);
        let value: String = hostile.chars().filter(|c| !c.is_control()).collect();
        assert_eq!(
            entries,
            [
                format!("user.name\n{value}"),
                format!("user.email\n{value}")
            ],
            "{hostile:?}"
        );
    }
}

#[test]
fn without_both_values_no_file_is_written() {
    let tmp = TempDir::new();
    let d = tmp.path();
    let f = d.join("gitconfig");
    for (n, e) in [
        (None, None),
        (Some("A"), None),
        (None, Some(EMAIL)),
        (Some(""), Some(EMAIL)),
        (Some("A"), Some("\n")),
    ] {
        write_git_identity(&f, n, e).unwrap();
        assert!(!f.exists(), "{n:?} {e:?}");
    }
}

/// The image turns the Git LFS filters on system-wide, exactly as `git lfs install --system`
/// writes them, so every clone gets real files; and it names no credential helper, credential or
/// proxy of its own: LFS requests go where `git`'s go.
#[test]
fn the_image_turns_the_lfs_filters_on_and_nothing_else() {
    let tmp = TempDir::new();
    let d = tmp.path();
    let f = d.join("etc-gitconfig");
    std::fs::write(&f, IMAGE_GITCONFIG).unwrap();
    let mut entries = listed(d, &f);
    entries.sort();
    assert_eq!(
        entries,
        [
            "filter.lfs.clean\ngit-lfs clean -- %f",
            "filter.lfs.process\ngit-lfs filter-process",
            "filter.lfs.required\ntrue",
            "filter.lfs.smudge\ngit-lfs smudge -- %f",
            "include.path\n/run/aurora/gitconfig",
        ]
    );
}

#[test]
fn it_is_the_lowest_priority_identity() {
    let tmp = TempDir::new();
    let d = tmp.path();
    let included = d.join("run-gitconfig");
    // The image's own system file, pointed at the temp dir.
    assert!(IMAGE_GITCONFIG.contains("path = /run/aurora/gitconfig"));
    let system = d.join("etc-gitconfig");
    std::fs::write(
        &system,
        IMAGE_GITCONFIG.replace("/run/aurora/gitconfig", included.to_str().unwrap()),
    )
    .unwrap();
    let home = d.join("home");
    let repo = d.join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    let ident = || git(&home, &system, &repo, &["var", "GIT_AUTHOR_IDENT"]);

    // No file (an older API): the include is ignored and git works as before, without an identity.
    assert!(git(&home, &system, &repo, &["init", "-q"]).0);
    assert!(git(&home, &system, &repo, &["config", "--list"]).0);

    write_git_identity(&included, Some("Daneel Olivaw"), Some(EMAIL)).unwrap();
    let (ok, out) = ident();
    assert!(
        ok && out.starts_with(&format!("Daneel Olivaw <{EMAIL}> ")),
        "{out}"
    );
    // A first commit works with nothing else set.
    assert!(
        git(
            &home,
            &system,
            &repo,
            &["commit", "-q", "--allow-empty", "-m", "first"]
        )
        .0
    );

    // The agent's own global setting wins ...
    std::fs::write(home.join(".gitconfig"), "[user]\n\temail = global@x.io\n").unwrap();
    let (_, out) = ident();
    assert!(out.starts_with("Daneel Olivaw <global@x.io> "), "{out}");
    // ... and a repository's wins over both.
    assert!(
        git(
            &home,
            &system,
            &repo,
            &["config", "user.email", "repo@x.io"]
        )
        .0
    );
    let (_, out) = ident();
    assert!(out.starts_with("Daneel Olivaw <repo@x.io> "), "{out}");
}
