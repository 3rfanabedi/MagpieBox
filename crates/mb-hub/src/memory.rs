//! How much memory the hub's service uses, from its own control group
//! (cgroup v2): the programs' own memory (the hub, restic, rclone, dump
//! tools), the file cache charged to it, and its soft limit.
//!
//! `mb-hub.service` sets `MemoryHigh=`: above it the kernel evicts the
//! service's file cache first (files a backup read once and will not read
//! again), so the hub does not fill the machine's RAM with cache. Programs
//! are only slowed down when their own memory reaches the limit, which
//! [`MemoryUse::near_limit`] reports early.

use mb_proto::MemoryUse;
use std::path::{Path, PathBuf};

/// The cgroup v2 path of this process, from `/proc/self/cgroup`
/// (`0::/system.slice/mb-hub.service`).
pub fn cgroup_path(proc_self_cgroup: &str) -> Option<&str> {
    proc_self_cgroup
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .map(str::trim)
        .filter(|p| p.starts_with('/'))
}

/// One counter of `memory.stat` (`anon 51249152`).
pub fn stat_field(memory_stat: &str, name: &str) -> Option<u64> {
    memory_stat.lines().find_map(|l| {
        let (k, v) = l.split_once(' ')?;
        (k == name).then(|| v.trim().parse().ok()).flatten()
    })
}

/// `memory.high`: a number of bytes, or `max` for no limit.
pub fn limit(memory_high: &str) -> Option<u64> {
    match memory_high.trim() {
        "max" | "" => None,
        n => n.parse().ok(),
    }
}

/// From the contents of the control group's files.
pub fn parse(memory_stat: &str, memory_high: &str) -> Option<MemoryUse> {
    Some(MemoryUse {
        program_bytes: stat_field(memory_stat, "anon")?
            + stat_field(memory_stat, "kernel").unwrap_or(0),
        cache_bytes: stat_field(memory_stat, "file")?,
        limit_bytes: limit(memory_high),
    })
}

fn group_dir() -> Option<PathBuf> {
    let own = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let rel = cgroup_path(&own)?;
    let dir = Path::new("/sys/fs/cgroup").join(rel.trim_start_matches('/'));
    dir.join("memory.stat").exists().then_some(dir)
}

/// The service's memory now; `None` without cgroup v2 memory accounting.
pub fn current() -> Option<MemoryUse> {
    let dir = group_dir()?;
    let stat = std::fs::read_to_string(dir.join("memory.stat")).ok()?;
    let high = std::fs::read_to_string(dir.join("memory.high")).unwrap_or_default();
    parse(&stat, &high)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_service_memory_is_read_from_its_control_group() {
        assert_eq!(
            cgroup_path("0::/system.slice/mb-hub.service\n"),
            Some("/system.slice/mb-hub.service")
        );
        assert_eq!(cgroup_path("1:name=systemd:/x\n"), None);
        let stat = "anon 50331648\nfile 10485760000\nkernel 4194304\nfile_mapped 1\n";
        let m = parse(stat, "2147483648\n").unwrap();
        assert_eq!(m.program_bytes, 54_525_952);
        assert_eq!(m.cache_bytes, 10_485_760_000);
        assert_eq!(m.limit_bytes, Some(2 << 30));
        assert!(!m.near_limit());
        assert_eq!(parse(stat, "max\n").unwrap().limit_bytes, None);
        assert!(parse("file 1\n", "max").is_none());
        // Programs at 80 % of the limit: the hub says so before they slow down.
        let busy = parse("anon 1800000000\nfile 1\n", "2147483648").unwrap();
        assert!(busy.near_limit());
        assert!(
            !parse("anon 1800000000\nfile 1\n", "max")
                .unwrap()
                .near_limit()
        );
    }
}
