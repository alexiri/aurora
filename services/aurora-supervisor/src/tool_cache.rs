//! The cache of one-off tool runs (`PIXI_CACHE_DIR`) lives in the agent's home and would grow
//! there for ever. At each boot, before the first agent process starts, a cache over its budget
//! is renamed aside and deleted in the background (`docs/12-supervisor-harness.md` §Process
//! model). Tools installed for good (`PIXI_HOME`) link their files into the cache with hard
//! links, so they keep working; they are never pruned.
//!
//! The tree is the agent's: everything here is done beneath the home's descriptor and follows no
//! link ([`crate::nofollow`]), and nothing is opened for reading but folders. An error is logged
//! and skipped: it never fails a boot.

use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::nofollow;

/// The cache folder, below the home (the image's `PIXI_CACHE_DIR`).
pub const CACHE_DIR: &str = ".cache/pixi";
/// [`CACHE_DIR`]'s folder and name.
const PARENT: &str = ".cache";
const NAME: &str = "pixi";
/// A cache that was set aside is `pixi.old-<boot short id>` until it is deleted.
const OLD_PREFIX: &str = "pixi.old-";
/// How many old caches one boot deletes; the rest wait for the next.
const OLD_MAX: usize = 1000;
/// A cache whose apparent size is over this is pruned.
pub const TOOL_CACHE_MAX: u64 = 2 * 1024 * 1024 * 1024;
/// … and so is one with more entries than this.
pub const TOOL_CACHE_MAX_ENTRIES: u64 = 200_000;

/// What the cache may hold.
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    pub max_bytes: u64,
    pub max_entries: u64,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            max_bytes: TOOL_CACHE_MAX,
            max_entries: TOOL_CACHE_MAX_ENTRIES,
        }
    }
}

/// The step the boot waits for: renames an over-budget cache aside. Returns the folders, below
/// `home`, that are to be deleted (that one, and any left over from an earlier boot).
pub fn set_aside(home: &Path, boot_id: Uuid, budget: Budget) -> Vec<PathBuf> {
    // A linked `.cache/pixi` goes as a link; what it points at is left alone. A linked `.cache`
    // stays: every open below refuses it, so nothing behind it is reached.
    if let Err(error) = nofollow::remove_link_beneath(home, Path::new(CACHE_DIR)) {
        tracing::warn!(%error, "a linked tool cache was not removed");
    }
    let parent = Path::new(PARENT);
    let mut old = match nofollow::names_beneath(home, parent, OLD_PREFIX, OLD_MAX) {
        Ok(names) => names.into_iter().map(|n| parent.join(n)).collect(),
        Err(error) => {
            tracing::warn!(%error, "old tool caches not listed");
            Vec::new()
        }
    };
    match nofollow::tree_exceeds_beneath(
        home,
        Path::new(CACHE_DIR),
        budget.max_bytes,
        budget.max_entries,
    ) {
        Ok(false) => {}
        Ok(true) => {
            // The last characters of the boot id are its random ones.
            let id = boot_id.simple().to_string();
            let aside = format!("{OLD_PREFIX}{}", &id[id.len() - 8..]);
            match nofollow::rename_beneath(home, parent, NAME, &aside) {
                Ok(()) => {
                    tracing::info!("the tool cache is over its budget and is being deleted");
                    let aside = parent.join(aside);
                    if !old.contains(&aside) {
                        old.push(aside);
                    }
                }
                Err(error) => tracing::warn!(%error, "the tool cache was not pruned"),
            }
        }
        Err(error) => tracing::warn!(%error, "the tool cache was not measured"),
    }
    old
}

/// Deletes what [`set_aside`] returned.
pub fn delete(home: &Path, folders: &[PathBuf]) {
    for rel in folders {
        if let Err(error) = nofollow::remove_tree_beneath(home, rel) {
            tracing::warn!(%error, "an old tool cache was not deleted");
        }
    }
}

/// The boot's prune: [`set_aside`] now, [`delete`] in the background (the returned handle). The
/// delete has a plain thread of its own: a sandbox that stops does not wait for it (a blocking
/// task would hold the runtime's shutdown), and the next boot deletes what is left.
pub async fn prune_at_boot(home: PathBuf, boot_id: Uuid) -> Option<std::thread::JoinHandle<()>> {
    let budget = Budget::default();
    let root = home.clone();
    let folders = tokio::task::spawn_blocking(move || set_aside(&root, boot_id, budget))
        .await
        .unwrap_or_default();
    if folders.is_empty() {
        return None;
    }
    std::thread::Builder::new()
        .name("tool-cache-delete".to_owned())
        .spawn(move || delete(&home, &folders))
        .inspect_err(|error| tracing::warn!(%error, "the old tool cache was not deleted"))
        .ok()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    use std::path::Path;

    use super::*;

    /// A scratch folder with a `home` in it and room beside it for what is outside the home.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("tool-cache-{}", Uuid::now_v7().simple()));
            fs::create_dir_all(dir.join("home")).unwrap();
            Self(dir)
        }
        fn home(&self) -> PathBuf {
            self.0.join("home")
        }
        /// A folder outside the home with one file of 4 bytes.
        fn outside(&self) -> PathBuf {
            let outside = self.0.join("outside");
            fs::create_dir_all(outside.join("pixi")).unwrap();
            fs::write(outside.join("pixi/keep"), "keep").unwrap();
            outside
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn cache_file(home: &Path, name: &str, len: u64) -> PathBuf {
        let path = home.join(CACHE_DIR).join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        // Sparse: only the apparent size counts, so a "3 GiB" file costs nothing here.
        fs::File::create(&path).unwrap().set_len(len).unwrap();
        path
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut out: Vec<String> = fs::read_dir(dir)
            .map(|d| {
                d.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        out.sort();
        out
    }

    fn prune(home: &Path, budget: Budget) -> Vec<PathBuf> {
        let folders = set_aside(home, Uuid::now_v7(), budget);
        delete(home, &folders);
        folders
    }

    fn small(max_bytes: u64, max_entries: u64) -> Budget {
        Budget {
            max_bytes,
            max_entries,
        }
    }

    #[test]
    fn the_budget_is_two_gib_or_200_000_entries() {
        let b = Budget::default();
        assert_eq!((b.max_bytes, b.max_entries), (2_147_483_648, 200_000));
    }

    #[test]
    fn under_budget_nothing_changes() {
        let s = Scratch::new();
        let file = cache_file(&s.home(), "pkgs/a/lib", TOOL_CACHE_MAX - 1);
        assert!(prune(&s.home(), Budget::default()).is_empty());
        assert!(file.exists());
        assert_eq!(names(&s.home().join(".cache")), ["pixi"]);
        // No cache, and no home at all, are no error either.
        let empty = Scratch::new();
        assert!(prune(&empty.home(), Budget::default()).is_empty());
        assert!(prune(&empty.home().join("missing"), Budget::default()).is_empty());
    }

    /// A sparse file counts with its apparent size. The rename happens before the boot goes on;
    /// the delete takes the folder away. Installed tools, hard-linked to the cache, stay.
    #[test]
    fn over_budget_the_folder_is_renamed_and_deleted() {
        let s = Scratch::new();
        let home = s.home();
        let tool = cache_file(&home, "pkgs/a/bin/tool", 10);
        fs::create_dir_all(home.join(".pixi/envs/a/bin")).unwrap();
        let installed = home.join(".pixi/envs/a/bin/tool");
        fs::hard_link(&tool, &installed).unwrap();
        cache_file(&home, "pkgs/big", 3 * 1024 * 1024 * 1024);
        let boot = Uuid::now_v7();
        let folders = set_aside(&home, boot, Budget::default());
        let id = boot.simple().to_string();
        let short = &id[24..];
        let aside = format!("pixi.old-{short}");
        assert_eq!(folders, [Path::new(".cache").join(&aside)]);
        assert_eq!(names(&home.join(".cache")), [aside]);
        delete(&home, &folders);
        assert!(names(&home.join(".cache")).is_empty());
        assert_eq!(fs::metadata(&installed).unwrap().len(), 10);
    }

    #[test]
    fn too_many_entries_count_as_over_budget() {
        let s = Scratch::new();
        for n in 0..5 {
            cache_file(&s.home(), &format!("d/{n}"), 0);
        }
        // `d` and its five files: six entries.
        assert!(prune(&s.home(), small(100, 6)).is_empty());
        assert_eq!(prune(&s.home(), small(100, 5)).len(), 1);
        assert!(!s.home().join(CACHE_DIR).exists());
    }

    /// A file with several names in the cache takes its room once.
    #[test]
    fn a_hard_linked_file_is_counted_once() {
        let s = Scratch::new();
        let first = cache_file(&s.home(), "pkgs/a", 60);
        fs::create_dir_all(s.home().join(CACHE_DIR).join("envs")).unwrap();
        fs::hard_link(&first, s.home().join(CACHE_DIR).join("envs/a")).unwrap();
        assert!(prune(&s.home(), small(100, 100)).is_empty());
        assert_eq!(prune(&s.home(), small(59, 100)).len(), 1);
    }

    /// `.cache/pixi` as a link is removed as a link; what it points at is not measured, renamed
    /// or deleted.
    #[test]
    fn a_linked_cache_is_removed_as_a_link_and_its_target_left_alone() {
        let s = Scratch::new();
        let outside = s.outside();
        let link = s.home().join(CACHE_DIR);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(outside.join("pixi"), &link).unwrap();
        assert!(prune(&s.home(), small(1, 1)).is_empty());
        assert!(
            fs::symlink_metadata(&link).is_err(),
            "the link is still there"
        );
        assert_eq!(names(&outside), ["pixi"]);
        assert_eq!(names(&outside.join("pixi")), ["keep"]);
    }

    /// A linked `.cache` is the agent's own arrangement for its other caches: it stays, and
    /// nothing behind it is measured, renamed or deleted (the opens refuse a link).
    #[test]
    fn a_linked_dot_cache_stays_and_nothing_behind_it_is_touched() {
        let s = Scratch::new();
        let outside = s.outside();
        fs::create_dir_all(outside.join("pixi.old-aaaa")).unwrap();
        let link = s.home().join(".cache");
        symlink(&outside, &link).unwrap();
        assert!(prune(&s.home(), small(1, 1)).is_empty());
        assert!(
            fs::symlink_metadata(&link).unwrap().is_symlink(),
            "the link is gone"
        );
        assert_eq!(names(&outside), ["pixi", "pixi.old-aaaa"]);
        assert_eq!(names(&outside.join("pixi")), ["keep"]);
    }

    /// Nothing below the cache is followed: not when measuring, and not when deleting.
    #[test]
    fn a_link_inside_the_cache_is_neither_measured_nor_followed() {
        let s = Scratch::new();
        let outside = s.outside();
        fs::write(outside.join("pixi/keep"), [0u8; 4096]).unwrap();
        cache_file(&s.home(), "own", 1);
        symlink(&outside, s.home().join(CACHE_DIR).join("out")).unwrap();
        assert!(prune(&s.home(), small(1000, 100)).is_empty());
        assert_eq!(prune(&s.home(), small(0, 100)).len(), 1);
        assert!(names(&s.home().join(".cache")).is_empty());
        assert_eq!(fs::metadata(outside.join("pixi/keep")).unwrap().len(), 4096);
    }

    #[test]
    fn a_fifo_in_the_cache_does_not_block() {
        let s = Scratch::new();
        cache_file(&s.home(), "d/file", 10);
        for name in ["d/fifo", "fifo"] {
            rustix::fs::mknodat(
                rustix::fs::CWD,
                s.home().join(CACHE_DIR).join(name),
                rustix::fs::FileType::Fifo,
                rustix::fs::Mode::from_raw_mode(0o600),
                0,
            )
            .unwrap();
        }
        let home = s.home();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(prune(&home, small(5, 100)).len()));
        let pruned = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("blocked on a FIFO");
        assert_eq!(pruned, 1);
        assert!(names(&s.home().join(".cache")).is_empty());
    }

    /// What an earlier boot did not finish deleting goes too, whatever it is by now: a folder
    /// (with read-only folders in it), a file, or a link, whose target stays.
    #[test]
    fn leftover_old_folders_are_removed() {
        let s = Scratch::new();
        let home = s.home();
        let outside = s.outside();
        let cache = home.join(".cache");
        fs::create_dir_all(cache.join("pixi.old-aaaa/ro")).unwrap();
        fs::write(cache.join("pixi.old-aaaa/ro/f"), "x").unwrap();
        fs::set_permissions(
            cache.join("pixi.old-aaaa/ro"),
            fs::Permissions::from_mode(0o500),
        )
        .unwrap();
        fs::write(cache.join("pixi.old-file"), "x").unwrap();
        symlink(&outside, cache.join("pixi.old-link")).unwrap();
        // Not ours: left alone, like a cache within its budget.
        fs::create_dir_all(cache.join("pip")).unwrap();
        cache_file(&home, "f", 1);
        assert_eq!(prune(&home, Budget::default()).len(), 3);
        assert_eq!(names(&cache), ["pip", "pixi"]);
        assert_eq!(names(&outside.join("pixi")), ["keep"]);
    }

    #[test]
    fn a_tree_too_deep_to_measure_counts_as_over_budget() {
        let s = Scratch::new();
        let mut deep = s.home().join(CACHE_DIR);
        for _ in 0..70 {
            deep.push("d");
        }
        fs::create_dir_all(&deep).unwrap();
        assert_eq!(prune(&s.home(), Budget::default()).len(), 1);
        assert!(names(&s.home().join(".cache")).is_empty());
    }

    /// A rename and a delete that fail are logged and skipped: the boot goes on.
    #[tokio::test]
    async fn a_failing_delete_does_not_fail_the_boot() {
        if rustix::process::getuid().is_root() {
            return; // Root ignores the folder's mode.
        }
        let s = Scratch::new();
        let home = s.home();
        cache_file(&home, "big", TOOL_CACHE_MAX + 1);
        let cache = home.join(".cache");
        fs::create_dir_all(cache.join("pixi.old-stuck")).unwrap();
        fs::write(cache.join("pixi.old-stuck/f"), "x").unwrap();
        // Nothing can be renamed or removed in `.cache` itself.
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o500)).unwrap();
        let task = prune_at_boot(home.clone(), Uuid::now_v7()).await;
        task.expect("the leftover is to be deleted")
            .join()
            .expect("the delete does not panic");
        assert_eq!(names(&cache), ["pixi", "pixi.old-stuck"]);
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o700)).unwrap();
    }
}
