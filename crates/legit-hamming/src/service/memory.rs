//! What memory the machine has left, and what this process holds, read from Linux's `/proc` and
//! cgroup files. Elsewhere, and where the files can't be read, each says it doesn't know.

use std::fs;
use std::path::{Path, PathBuf};

/// The bytes this process could still allocate without the kernel reclaiming more than its page
/// cache: the lowest of the machine's `MemAvailable` and, for its cgroup and each cgroup above it
/// with a memory limit, the limit less what that group uses besides inactive file pages. `None`
/// where none of them can be read.
///
/// ```
/// if let Some(bytes) = legit_hamming::service::available_memory() {
///     assert!(bytes > 0);
/// }
/// ```
#[must_use]
pub fn available_memory() -> Option<u64> {
    let machine = meminfo("MemAvailable:");
    match (machine, cgroup_available()) {
        (Some(machine), Some(group)) => Some(machine.min(group)),
        (machine, group) => machine.or(group),
    }
}

/// The bytes of this process's resident set, and the most it has held, `VmRSS` and `VmHWM` of
/// `/proc/self/status`. `None` where they can't be read.
///
/// ```
/// if let Some((now, peak)) = legit_hamming::service::process_rss() {
///     assert!(peak >= now);
/// }
/// ```
#[must_use]
pub fn process_rss() -> Option<(u64, u64)> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    Some((kib_field(&status, "VmRSS:")?, kib_field(&status, "VmHWM:")?))
}

fn meminfo(field: &str) -> Option<u64> {
    kib_field(&fs::read_to_string("/proc/meminfo").ok()?, field)
}

/// A `Name:   1234 kB` line's value, in bytes.
fn kib_field(text: &str, field: &str) -> Option<u64> {
    let line = text.lines().find(|line| line.starts_with(field))?;
    let kib: u64 = line[field.len()..].trim().trim_end_matches("kB").trim().parse().ok()?;
    kib.checked_mul(1024)
}

/// The memory left under this process's cgroup v2 limits, if any applies: its own group's and every
/// group's above it, whose limits bound it too. Only the unified hierarchy mounted at
/// `/sys/fs/cgroup` is read: on a host with cgroup v1 or a hybrid of both, no cgroup limit is read.
fn cgroup_available() -> Option<u64> {
    let membership = fs::read_to_string("/proc/self/cgroup").ok()?;
    cgroup_available_in(Path::new("/sys/fs/cgroup"), &membership)
}

/// The memory left under the tightest cgroup v2 limit on the path of the group `membership` (the
/// text of `/proc/self/cgroup`) names, from that group up to `root`, the mount, itself included:
/// the smallest of each limited group's limit less what the group uses besides inactive file
/// pages. In a container with its own cgroup namespace the group is `/`, and its limit is the
/// mount's own `memory.max`. A group without a limit (`max`), or whose files can't be read (the
/// host's root group has none), bounds nothing.
///
/// A path with a component that isn't a plain name (`..` or `.`), which would read outside the
/// mount or another group's files, reads no limit at all: `None`. A process whose group is outside
/// the cgroup namespace it runs in is shown such a path.
fn cgroup_available_in(root: &Path, membership: &str) -> Option<u64> {
    let path = membership.lines().find_map(|line| line.strip_prefix("0::"))?.trim();
    if path.split('/').any(|component| matches!(component, "." | "..")) {
        return None;
    }
    let group = PathBuf::from(path.trim_start_matches('/'));
    // The ancestors end with the empty path: the mount itself...
    group
        .ancestors()
        .filter_map(|level| group_available(&root.join(level)))
        .min()
}

/// The memory left under the limit of the cgroup in `dir`, if it has one.
fn group_available(dir: &Path) -> Option<u64> {
    let limit: u64 = fs::read_to_string(dir.join("memory.max")).ok()?.trim().parse().ok()?;
    let current: u64 = fs::read_to_string(dir.join("memory.current"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let inactive_file = fs::read_to_string(dir.join("memory.stat"))
        .ok()
        .and_then(|stat| {
            stat.lines()
                .find_map(|line| line.strip_prefix("inactive_file "))
                .and_then(|value| value.trim().parse::<u64>().ok())
        })
        .unwrap_or(0);
    Some(limit.saturating_sub(current.saturating_sub(inactive_file)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A group's `memory.max`, `memory.current` and `inactive_file`, or none for a group without
    /// the files.
    type Files<'a> = Option<(&'a str, u64, u64)>;

    /// A cgroup v2 hierarchy under a scratch root, each group with its files.
    fn hierarchy(name: &str, groups: &[(&str, Files<'_>)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("legit-hamming-cgroup-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (group, files) in groups {
            let dir = root.join(group);
            fs::create_dir_all(&dir).expect("a group");
            if let Some((max, current, inactive)) = files {
                fs::write(dir.join("memory.max"), format!("{max}\n")).expect("written");
                fs::write(dir.join("memory.current"), format!("{current}\n")).expect("written");
                fs::write(dir.join("memory.stat"), format!("anon 1\ninactive_file {inactive}\n")).expect("written");
            }
        }
        root
    }

    #[test]
    fn the_tightest_limit_on_the_group_s_path_wins() {
        // The service's own group has no limit; the slice above it does, and the one above that a
        // looser one...
        let root = hierarchy(
            "ancestors",
            &[
                ("system.slice", Some(("8000", 1000, 0))),
                ("system.slice/hamming.slice", Some(("3000", 1500, 500))),
                ("system.slice/hamming.slice/worker.service", Some(("max", 900, 0))),
            ],
        );
        let membership = "0::/system.slice/hamming.slice/worker.service\n";
        assert_eq!(cgroup_available_in(&root, membership), Some(3000 - (1500 - 500)));
        // ...the group's own limit wins when it is the tightest...
        fs::write(
            root.join("system.slice/hamming.slice/worker.service/memory.max"),
            "1000\n",
        )
        .expect("written");
        assert_eq!(cgroup_available_in(&root, membership), Some(100));
        // ...a limit on the mount itself, a cgroup namespace's root, bounds its nested groups...
        fs::write(root.join("memory.max"), "2000\n").expect("written");
        fs::write(root.join("memory.current"), "1900\n").expect("written");
        assert_eq!(cgroup_available_in(&root, membership), Some(100));
        fs::write(root.join("memory.current"), "1950\n").expect("written");
        assert_eq!(cgroup_available_in(&root, membership), Some(50));
        // ...and a container whose namespace makes its group `/` reads the mount's own limit...
        let namespaced = hierarchy("namespaced", &[("", Some(("4096", 1024, 24)))]);
        assert_eq!(cgroup_available_in(&namespaced, "0::/\n"), Some(4096 - 1000));
        // ...and with no limit anywhere, or no cgroup v2 line, none applies.
        let unlimited = hierarchy("unlimited", &[("a", Some(("max", 1, 0))), ("a/b", None)]);
        assert_eq!(cgroup_available_in(&unlimited, "0::/a/b\n"), None);
        assert_eq!(cgroup_available_in(&unlimited, "1:memory:/a/b\n"), None);
        assert_eq!(cgroup_available_in(&unlimited, "0::/\n"), None);
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&unlimited);
        let _ = fs::remove_dir_all(&namespaced);
    }

    #[test]
    fn a_path_that_leaves_the_mount_reads_no_limit() {
        // A limit beside the mount, and one in it, that a `..` or `.` would reach...
        let outside = hierarchy("outside", &[("mount", None), ("other", Some(("1000", 10, 0)))]);
        let mount = outside.join("mount");
        fs::write(mount.join("memory.max"), "5000\n").expect("written");
        fs::write(mount.join("memory.current"), "100\n").expect("written");
        assert_eq!(cgroup_available_in(&mount, "0::/\n"), Some(4900));
        // ...is never read, and neither is the mount's own: no limit at all.
        for membership in [
            "0::/../other\n",
            "0::/a/../../other\n",
            "0::/./a\n",
            "0::/a/./b\n",
            "0::/..\n",
        ] {
            assert_eq!(cgroup_available_in(&mount, membership), None, "{membership}");
        }
        let _ = fs::remove_dir_all(&outside);
    }
}
