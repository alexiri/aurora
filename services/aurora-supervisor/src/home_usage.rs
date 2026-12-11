//! How much the computer's saved files take (FIX-376, D-597, C-1279).
//!
//! Measured inside the sandbox, the one place that sees the home the same way on every backend.
//! **For display only**: the supervisor runs as the agent's uid, so the agent can change what is
//! reported; nothing may decide on it (any limit measures from the runner).
//!
//! The measurer only reads. It never follows a symlink (every directory is opened from its
//! parent's descriptor with `O_NOFOLLOW`, and entries are `lstat`ed), never leaves the home's
//! filesystem (a directory on another device is not entered), and never changes anything: no
//! write, no `chmod` (a directory it may not read is left out and the result says so).

use std::collections::HashSet;
use std::ffi::OsStr;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::time::{Duration, Instant};

use aurora_protocol::runner::{HomeUsage, HomeUsageMethod};
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags};
use rustix::io::Errno;

/// How deep the walk goes; deeper is left out and the result is not complete.
const MAX_DEPTH: usize = 64;
/// How many entries the clock is looked at after.
const CLOCK_EVERY: u64 = 512;

/// What stops a walk early.
#[derive(Debug, Clone, Copy)]
pub struct Bounds {
    pub max_entries: u64,
    pub max_wall: Duration,
}

impl Default for Bounds {
    fn default() -> Self {
        Self {
            max_entries: 2_000_000,
            max_wall: Duration::from_secs(300),
        }
    }
}

/// When a measurement is due (D-597): two minutes after the first home sync of a boot, then every
/// thirty minutes while the computer runs, and once after a turn ends when the last one is older
/// than fifteen minutes; never during a turn's first minute.
#[derive(Debug, Clone, Copy)]
pub struct Schedule {
    pub first_delay: Duration,
    pub every: Duration,
    pub after_turn_older_than: Duration,
    pub turn_quiet: Duration,
    /// How often the supervisor looks at the clock; `None`: every 15 seconds.
    pub tick: Option<Duration>,
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            tick: None,
            first_delay: Duration::from_secs(120),
            every: Duration::from_secs(30 * 60),
            after_turn_older_than: Duration::from_secs(15 * 60),
            turn_quiet: Duration::from_secs(60),
        }
    }
}

/// The scheduler's state; pure, so the rules are tested with made-up instants.
#[derive(Debug, Default)]
pub struct Clock {
    synced_at: Option<Instant>,
    last: Option<Instant>,
    turn_ended: bool,
    newest_turn_start: Option<Instant>,
    running: bool,
}

impl Clock {
    /// The first home sync of the boot (later ones change nothing).
    pub fn synced(&mut self, now: Instant) {
        self.synced_at.get_or_insert(now);
    }

    pub fn turn_started(&mut self, now: Instant) {
        self.newest_turn_start = Some(now);
    }

    pub fn turn_ended(&mut self) {
        self.turn_ended = true;
    }

    /// Whether to start a measurement now; when it says so, one is considered running.
    pub fn due(&mut self, now: Instant, s: &Schedule) -> bool {
        if self.running {
            return false;
        }
        let Some(synced) = self.synced_at else {
            return false;
        };
        if self
            .newest_turn_start
            .is_some_and(|t| now.saturating_duration_since(t) < s.turn_quiet)
        {
            return false;
        }
        let due = match self.last {
            None => now.saturating_duration_since(synced) >= s.first_delay,
            Some(last) => {
                let age = now.saturating_duration_since(last);
                age >= s.every || (self.turn_ended && age >= s.after_turn_older_than)
            }
        };
        if due {
            self.running = true;
            self.turn_ended = false;
        }
        due
    }

    /// The measurement started by [`Clock::due`] is over.
    pub fn finished(&mut self, now: Instant) {
        self.running = false;
        self.last = Some(now);
    }
}

/// Undoes the octal escapes of a `mountinfo` path (`\040` is a space).
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 4], 8)
        {
            out.push(v);
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether `statfs` of `home` says what the home holds, from the text of `/proc/self/mountinfo`:
/// only when the mount at `home` is a whole filesystem (its root is `/`, a block-device volume) or
/// a CephFS share (its `statfs` is the share's quota usage). A mount of a sub-folder of a bigger
/// filesystem (a Podman volume's bind, a local-path or `hostPath` volume, an NFS subdirectory)
/// would report the whole disk, and a home that is no mount point has no filesystem of its own.
/// The last line for the mount point wins: later mounts shadow earlier ones.
pub(crate) fn statfs_says_the_homes_size(mountinfo: &str, home: &str) -> bool {
    let mut found = false;
    for line in mountinfo.lines() {
        let f: Vec<&str> = line.split(' ').collect();
        // id parent major:minor root mount-point options [optional…] - fstype source super-options
        let Some(dash) = f.iter().position(|x| *x == "-") else {
            continue;
        };
        if dash < 6 || dash + 1 >= f.len() {
            continue;
        }
        if unescape(f[4]) == home {
            found = unescape(f[3]) == "/" || f[dash + 1] == "ceph";
        }
    }
    found
}

/// Measures `home`: `statfs` when `statfs_says_the_homes_size`, otherwise a walk.
pub fn measure(home: &Path, bounds: Bounds, measured_at: String) -> io::Result<HomeUsage> {
    let dir = open_root(home)?;
    let stat = rustix::fs::fstat(&dir)?;
    let parent = rustix::fs::statat(&dir, "..", AtFlags::empty())?;
    // The same device as the parent: no mount of its own, no need to read the mount table.
    let own = stat.st_dev != parent.st_dev && {
        let real = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
        std::fs::read_to_string("/proc/self/mountinfo")
            .is_ok_and(|m| statfs_says_the_homes_size(&m, &real.to_string_lossy()))
    };
    if own {
        let v = rustix::fs::fstatvfs(&dir)?;
        let unit = if v.f_frsize == 0 {
            v.f_bsize
        } else {
            v.f_frsize
        };
        return Ok(HomeUsage {
            used_bytes: v.f_blocks.saturating_sub(v.f_bfree).saturating_mul(unit),
            capacity_bytes: Some(v.f_blocks.saturating_mul(unit)),
            method: HomeUsageMethod::Filesystem,
            complete: true,
            measured_at,
        });
    }
    let (used, complete) = walk_tree(&dir, stat.st_dev, bounds)?;
    Ok(HomeUsage {
        used_bytes: used,
        capacity_bytes: None,
        method: HomeUsageMethod::Walk,
        complete,
        measured_at,
    })
}

fn open_root(home: &Path) -> io::Result<OwnedFd> {
    Ok(rustix::fs::open(
        home,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?)
}

/// The sum of `st_blocks × 512` of the root and everything below it on `device`, and whether the
/// walk saw all of it. Exposed to the tests with an arbitrary `device`.
pub(crate) fn walk_tree(root: &OwnedFd, device: u64, bounds: Bounds) -> io::Result<(u64, bool)> {
    struct Walk {
        device: u64,
        bounds: Bounds,
        started: Instant,
        seen: u64,
        bytes: u64,
        complete: bool,
        halted: bool,
        linked: HashSet<(u64, u64)>,
    }
    impl Walk {
        /// Counts one entry; true once a bound was reached (and from then on).
        fn stop(&mut self) -> bool {
            if self.halted {
                return true;
            }
            self.seen += 1;
            if self.seen > self.bounds.max_entries
                || (self.seen.is_multiple_of(CLOCK_EVERY)
                    && self.started.elapsed() >= self.bounds.max_wall)
            {
                self.complete = false;
                self.halted = true;
            }
            self.halted
        }
    }
    fn walk(dir: &OwnedFd, w: &mut Walk, depth: usize) {
        let entries = match Dir::read_from(dir) {
            Ok(e) => e,
            Err(_) => {
                w.complete = false;
                return;
            }
        };
        for entry in entries {
            let Ok(entry) = entry else {
                w.complete = false;
                return;
            };
            let name = OsStr::from_bytes(entry.file_name().to_bytes());
            if name == "." || name == ".." {
                continue;
            }
            if w.stop() {
                return;
            }
            // `lstat`: a link is its own entry, never its target.
            let stat = match rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(s) => s,
                // Gone since it was listed.
                Err(Errno::NOENT) => continue,
                Err(_) => {
                    w.complete = false;
                    continue;
                }
            };
            let kind = FileType::from_raw_mode(stat.st_mode);
            if kind == FileType::Directory {
                // Another filesystem: a mount is not the home's.
                if stat.st_dev != w.device {
                    continue;
                }
                w.bytes = w.bytes.saturating_add(blocks(&stat));
                if depth + 1 >= MAX_DEPTH {
                    w.complete = false;
                    continue;
                }
                // `O_NOFOLLOW`: a directory swapped for a link since the `lstat` is refused.
                match rustix::fs::openat(
                    dir,
                    name,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                ) {
                    Ok(child) => walk(&child, w, depth + 1),
                    Err(_) => w.complete = false,
                }
                continue;
            }
            #[allow(clippy::useless_conversion)] // `st_nlink` is narrower on aarch64.
            let names = u64::from(stat.st_nlink);
            if names > 1
                && kind != FileType::Symlink
                && !w.linked.insert((stat.st_dev, stat.st_ino))
            {
                continue;
            }
            w.bytes = w.bytes.saturating_add(blocks(&stat));
        }
    }
    fn blocks(s: &rustix::fs::Stat) -> u64 {
        u64::try_from(s.st_blocks).unwrap_or(0).saturating_mul(512)
    }
    let first = rustix::fs::fstat(root)?;
    let mut w = Walk {
        device,
        bounds,
        started: Instant::now(),
        seen: 0,
        bytes: blocks(&first),
        complete: true,
        halted: false,
        linked: HashSet::new(),
    };
    walk(root, &mut w, 0);
    Ok((w.bytes, w.complete))
}

/// Measures on its own thread at the lowest CPU priority (a pooled thread would keep it), and
/// never longer than the bounds say. `None` when the home cannot be opened.
pub async fn measure_niced(home: std::path::PathBuf, bounds: Bounds) -> Option<HomeUsage> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let spawned = std::thread::Builder::new()
        .name("home-usage".into())
        .spawn(move || {
            // On Linux this lowers this thread's priority only. I/O priority has no portable call
            // here; the walk is bounded in time and entries instead.
            let _ = rustix::process::nice(19);
            let at = now_rfc3339();
            let r = measure(&home, bounds, at);
            if let Err(error) = &r {
                tracing::debug!(%error, "home usage not measured");
            }
            let _ = tx.send(r.ok());
        });
    if spawned.is_err() {
        return None;
    }
    rx.await.ok().flatten()
}

/// The time now as RFC 3339 in UTC, seconds.
pub fn now_rfc3339() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::fs;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
    use std::path::PathBuf;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("aurora-usage-{}", uuid::Uuid::now_v7()));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn home(&self) -> PathBuf {
            let h = self.0.join("home");
            fs::create_dir_all(&h).unwrap();
            h
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            // A test may leave a folder unreadable.
            let _ = crate::spawn::command("chmod", std::iter::empty::<(&str, &str)>())
                .args(["-R", "u+rwX"])
                .arg(&self.0)
                .status();
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const MIB: usize = 1 << 20;

    fn walk(home: &Path, bounds: Bounds) -> HomeUsage {
        let dir = open_root(home).unwrap();
        let dev = rustix::fs::fstat(&dir).unwrap().st_dev;
        let (used, complete) = walk_tree(&dir, dev, bounds).unwrap();
        HomeUsage {
            used_bytes: used,
            capacity_bytes: None,
            method: HomeUsageMethod::Walk,
            complete,
            measured_at: String::new(),
        }
    }

    fn big(path: &Path) {
        fs::write(path, vec![7u8; MIB]).unwrap();
    }

    #[test]
    fn a_walk_sums_the_blocks_of_every_entry() {
        let t = Tmp::new();
        let h = t.home();
        fs::create_dir_all(h.join("a/b")).unwrap();
        big(&h.join("one"));
        big(&h.join("a/two"));
        big(&h.join("a/b/three"));
        let u = measure(&h, Bounds::default(), "t".into()).unwrap();
        assert_eq!(u.method, HomeUsageMethod::Walk);
        assert!(u.complete && u.capacity_bytes.is_none());
        assert!(u.used_bytes >= 3 * MIB as u64, "{}", u.used_bytes);
        assert!(
            u.used_bytes < 3 * MIB as u64 + 256 * 1024,
            "{}",
            u.used_bytes
        );
    }

    #[test]
    fn a_file_with_two_names_is_counted_once() {
        let t = Tmp::new();
        let h = t.home();
        big(&h.join("a"));
        fs::hard_link(h.join("a"), h.join("b")).unwrap();
        fs::create_dir_all(h.join("d")).unwrap();
        fs::hard_link(h.join("a"), h.join("d/c")).unwrap();
        let u = walk(&h, Bounds::default());
        assert!(u.used_bytes >= MIB as u64, "{}", u.used_bytes);
        assert!(
            u.used_bytes < 2 * MIB as u64,
            "counted twice: {}",
            u.used_bytes
        );
    }

    /// Security: a link is never followed, to a file or to a folder, inside or outside the home.
    #[test]
    fn a_symlink_is_never_followed() {
        let t = Tmp::new();
        let h = t.home();
        let outside = t.0.join("outside");
        fs::create_dir_all(outside.join("deep")).unwrap();
        for i in 0..4 {
            big(&outside.join(format!("f{i}")));
            big(&outside.join(format!("deep/g{i}")));
        }
        symlink(outside.join("f0"), h.join("to-file")).unwrap();
        symlink(&outside, h.join("to-dir")).unwrap();
        symlink("/", h.join("to-root")).unwrap();
        // A link inside the home to a big file inside the home: the file counts once.
        big(&h.join("real"));
        symlink(h.join("real"), h.join("alias")).unwrap();
        symlink("alias", h.join("alias2")).unwrap();
        let u = walk(&h, Bounds::default());
        assert!(u.complete);
        assert!(u.used_bytes >= MIB as u64, "{}", u.used_bytes);
        assert!(
            u.used_bytes < 2 * MIB as u64,
            "a link was followed: {}",
            u.used_bytes
        );
    }

    /// Security: a folder that is a link to a folder is refused even when it is raced in between
    /// the listing and the open; the open itself refuses links.
    #[test]
    fn a_link_where_a_folder_was_listed_is_refused_by_the_open() {
        let t = Tmp::new();
        let h = t.home();
        let outside = t.0.join("outside");
        fs::create_dir_all(&outside).unwrap();
        big(&outside.join("f"));
        symlink(&outside, h.join("d")).unwrap();
        let root = open_root(&h).unwrap();
        let r = rustix::fs::openat(
            &root,
            "d",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        );
        assert!(r.is_err(), "the folder open followed a link");
    }

    /// Security: a folder on another device (a mount) is not entered and not counted. The device
    /// the walk is told is the home's own for the root; every folder then looks like a mount.
    #[test]
    fn a_folder_on_another_device_is_not_entered() {
        let t = Tmp::new();
        let h = t.home();
        fs::create_dir_all(h.join("mnt")).unwrap();
        big(&h.join("mnt/inside"));
        big(&h.join("top"));
        let root = open_root(&h).unwrap();
        let dev = rustix::fs::fstat(&root).unwrap().st_dev;
        let (all, _) = walk_tree(&root, dev, Bounds::default()).unwrap();
        let (skipped, complete) = walk_tree(&root, dev.wrapping_add(1), Bounds::default()).unwrap();
        assert!(complete);
        assert!(all >= 2 * MIB as u64, "{all}");
        assert!(
            skipped < 2 * MIB as u64 && skipped >= MIB as u64,
            "the other device's folder was entered: {skipped} of {all}"
        );
    }

    /// Security, with a real mount point: `/proc` is a filesystem of its own below `/`, so the
    /// measurer uses `statfs` there and never walks it.
    #[test]
    fn a_home_that_is_its_own_filesystem_is_measured_by_statfs() {
        let proc = Path::new("/proc");
        if !proc.is_dir() {
            return;
        }
        let u = measure(proc, Bounds::default(), "t".into()).unwrap();
        assert_eq!(u.method, HomeUsageMethod::Filesystem);
        assert!(u.complete && u.capacity_bytes.is_some());
        // A tmpfs under /dev/shm (when it is a mount of its own) answers with a capacity.
        let shm = Path::new("/dev/shm");
        if shm.is_dir() {
            let on_own = fs::metadata(shm).unwrap().dev() != fs::metadata("/dev").unwrap().dev();
            let u = measure(shm, Bounds::default(), "t".into()).unwrap();
            if on_own {
                assert_eq!(u.method, HomeUsageMethod::Filesystem);
                let cap = u.capacity_bytes.unwrap();
                assert!(u.used_bytes <= cap, "{} > {cap}", u.used_bytes);
            }
        }
    }

    fn mi(root: &str, mount: &str, fstype: &str) -> String {
        format!("41 30 8:1 {root} {mount} rw,relatime shared:2 - {fstype} /dev/x rw\n")
    }

    /// The mount table decides: a sub-folder of a bigger filesystem is walked, never statfsed.
    #[test]
    fn only_a_whole_filesystem_or_a_cephfs_share_is_statfsed() {
        let yes = statfs_says_the_homes_size;
        // A block-device volume.
        assert!(yes(&mi("/", "/workspace", "ext4"), "/workspace"));
        // A CephFS (Manila) share: a sub-folder of the cluster, but its statfs is the quota.
        assert!(yes(
            &mi("/volumes/_nogroup/abc", "/workspace", "ceph"),
            "/workspace"
        ));
        // A Podman volume's directory on the host disk, on ext4 and on xfs.
        for t in ["ext4", "xfs"] {
            let m = mi(
                "/var/lib/containers/storage/volumes/x/_data",
                "/workspace",
                t,
            );
            assert!(!yes(&m, "/workspace"), "{t}");
        }
        // A local-path volume, and an NFS subdirectory.
        let m = mi("/opt/local-path-provisioner/pvc-x", "/workspace", "ext4");
        assert!(!yes(&m, "/workspace"));
        assert!(!yes(
            &mi("/export/home", "/workspace", "nfs4"),
            "/workspace"
        ));
        // Not a mount point, or another one.
        assert!(!yes("", "/workspace"));
        assert!(!yes(&mi("/", "/other", "ext4"), "/workspace"));
        assert!(!yes(&mi("/", "/workspace/sub", "ext4"), "/workspace"));
        // The last line for the mount point wins.
        let shadow = mi("/", "/workspace", "ext4") + &mi("/a/b", "/workspace", "ext4");
        assert!(!yes(&shadow, "/workspace"));
        let shadow = mi("/a/b", "/workspace", "ext4") + &mi("/", "/workspace", "ext4");
        assert!(yes(&shadow, "/workspace"));
        // Escaped spaces, and lines without the separator are ignored.
        assert!(yes(&mi("/", "/my\\040home", "ext4"), "/my home"));
        assert!(!yes("41 30 8:1 / /workspace rw junk\n", "/workspace"));
    }

    #[test]
    fn a_plain_folder_is_walked_not_statfsed() {
        let t = Tmp::new();
        let u = measure(&t.home(), Bounds::default(), "t".into()).unwrap();
        assert_eq!(u.method, HomeUsageMethod::Walk);
    }

    #[test]
    fn the_entry_bound_stops_the_walk_and_the_result_is_a_lower_bound() {
        let t = Tmp::new();
        let h = t.home();
        for i in 0..40 {
            big(&h.join(format!("f{i}")));
        }
        let all = walk(&h, Bounds::default());
        assert!(all.complete);
        let cut = walk(
            &h,
            Bounds {
                max_entries: 5,
                max_wall: Duration::from_secs(60),
            },
        );
        assert!(!cut.complete);
        assert!(cut.used_bytes > 0 && cut.used_bytes < all.used_bytes);
    }

    #[test]
    fn the_time_bound_stops_the_walk() {
        let t = Tmp::new();
        let h = t.home();
        for i in 0..(CLOCK_EVERY * 2) {
            fs::write(h.join(format!("f{i}")), b"x").unwrap();
        }
        let cut = walk(
            &h,
            Bounds {
                max_entries: u64::MAX,
                max_wall: Duration::ZERO,
            },
        );
        assert!(!cut.complete, "a zero wall time must stop the walk");
    }

    /// Security: nothing is written. A folder the walk cannot read is left out (not chmod-ed), and
    /// the tree's modes and times are the same afterwards.
    #[test]
    fn the_measurer_changes_nothing() {
        let t = Tmp::new();
        let h = t.home();
        fs::create_dir_all(h.join("locked/inner")).unwrap();
        big(&h.join("locked/inner/f"));
        big(&h.join("open"));
        symlink("open", h.join("link")).unwrap();
        fs::set_permissions(h.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        let snap = |p: &Path| {
            let m = fs::symlink_metadata(p).unwrap();
            (m.mode(), m.mtime(), m.mtime_nsec(), m.atime(), m.size())
        };
        let names = ["locked", "open", "link"];
        let before: Vec<_> = names.iter().map(|n| snap(&h.join(n))).collect();
        let before_home = snap(&h);
        let u = walk(&h, Bounds::default());
        let after: Vec<_> = names.iter().map(|n| snap(&h.join(n))).collect();
        assert_eq!(before, after);
        assert_eq!(before_home, snap(&h));
        assert_eq!(
            fs::symlink_metadata(h.join("locked")).unwrap().mode() & 0o777,
            0,
            "a folder's mode was changed"
        );
        // Not root: the locked folder could not be read, so the result says it is partial.
        if rustix::process::geteuid().as_raw() != 0 {
            assert!(!u.complete);
        }
        fs::set_permissions(h.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn the_walk_stops_at_the_depth_limit() {
        let t = Tmp::new();
        let mut p = t.home();
        for _ in 0..(MAX_DEPTH + 3) {
            p = p.join("d");
        }
        fs::create_dir_all(&p).unwrap();
        let u = walk(&t.home(), Bounds::default());
        assert!(!u.complete);
    }

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    #[test]
    fn the_schedule_follows_the_rules_of_the_decision() {
        let s = Schedule::default();
        let t0 = Instant::now();
        let mut c = Clock::default();
        // Nothing before the first sync.
        assert!(!c.due(t0, &s));
        c.synced(t0);
        c.synced(t0 + secs(50)); // a later sync changes nothing
        assert!(!c.due(t0 + secs(119), &s));
        // Two minutes after the first sync; only one at a time.
        assert!(c.due(t0 + secs(120), &s));
        assert!(!c.due(t0 + secs(121), &s));
        c.finished(t0 + secs(130));
        // Not again until 30 minutes after the last one.
        assert!(!c.due(t0 + secs(130 + 29 * 60), &s));
        assert!(c.due(t0 + secs(130 + 30 * 60), &s));
        c.finished(t0 + secs(2000));
        // A turn that ended: once, when the last one is older than 15 minutes.
        c.turn_started(t0 + secs(2100));
        c.turn_ended();
        assert!(!c.due(t0 + secs(2000 + 14 * 60), &s));
        assert!(c.due(t0 + secs(2000 + 15 * 60), &s));
        c.finished(t0 + secs(3000));
        assert!(!c.due(t0 + secs(3000 + 16 * 60), &s), "once per turn end");
    }

    #[test]
    fn nothing_is_measured_in_a_turns_first_minute() {
        let s = Schedule::default();
        let t0 = Instant::now();
        let mut c = Clock::default();
        c.synced(t0);
        c.turn_started(t0 + secs(100));
        assert!(!c.due(t0 + secs(150), &s), "a turn began 50 seconds ago");
        assert!(c.due(t0 + secs(160), &s));
    }
}
