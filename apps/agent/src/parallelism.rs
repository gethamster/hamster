//! How many CPUs this process may use, and the thread counts that follow from it.
//!
//! A sandbox with a CPU quota still reports every CPU of its host: the quota limits time,
//! not what `nproc` answers. A runtime or a tool that starts one thread for each CPU then
//! starts far more than the sandbox can run, and every thread takes one of the sandbox's
//! process slots.
//!
//! Foundry, 11 November 2026: a thread sandbox had 4 CPUs and 2,048 process slots on a host
//! with 192 CPUs. Four idle processes of ours held 816 worker threads. A browser test beside
//! a coding session then reached the limit (`pids.events` counted 11 refusals): Chrome could
//! not fork its helper, and the coding agent's process aborted with exit code 134, twice.
use std::path::Path;

/// Worker threads for this process's async runtime when it has all the CPUs it sees.
const RUNTIME_THREADS: usize = 16;

/// CPUs a quota of `quota` microseconds for each `period` allows, rounded up.
fn quota_cpus(quota: &str, period: &str) -> Option<usize> {
    let (quota, period) = (
        quota.trim().parse::<u64>().ok()?,
        period.trim().parse::<u64>().ok()?,
    );
    (quota > 0 && period > 0).then(|| quota.div_ceil(period).max(1) as usize)
}

/// The CPU quota of the control group at `root`, when it has one. Version 2 keeps it in
/// `cpu.max` (`max` for none); version 1 in `cpu/cpu.cfs_quota_us` (`-1` for none).
fn quota(root: &Path) -> Option<usize> {
    if let Ok(max) = std::fs::read_to_string(root.join("cpu.max")) {
        let mut parts = max.split_whitespace();
        return quota_cpus(parts.next()?, parts.next()?);
    }
    quota_cpus(
        &std::fs::read_to_string(root.join("cpu/cpu.cfs_quota_us")).ok()?,
        &std::fs::read_to_string(root.join("cpu/cpu.cfs_period_us")).ok()?,
    )
}

fn reported() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from)
}

/// CPUs this process may use: its quota when that is below what the system reports.
pub fn cpus() -> usize {
    limited().unwrap_or_else(reported)
}

/// The quota, when it is below what the system reports: the case in which a tool that
/// counts CPUs counts too many.
pub fn limited() -> Option<usize> {
    quota(Path::new("/sys/fs/cgroup")).filter(|cpus| *cpus < reported())
}

/// Bound this process's async runtime before it starts: one worker for each CPU it may use,
/// at least two and at most [`RUNTIME_THREADS`]. A value the operator set stays.
///
/// Call it first in `main`, while the process has one thread.
pub fn bound_runtime() {
    const KEY: &str = "TOKIO_WORKER_THREADS";
    if std::env::var_os(KEY).is_none() {
        let threads = cpus().clamp(2, RUNTIME_THREADS);
        // SAFETY: called at the start of `main`, before any other thread exists.
        unsafe { std::env::set_var(KEY, threads.to_string()) };
    }
}

/// What tells the common build and test tools how many CPUs they have, for a command that
/// runs where the system reports more than the quota allows. Empty elsewhere: a tool on a
/// machine that reports its own CPUs needs no help.
pub fn tool_environment(limited: Option<usize>) -> Vec<(String, String)> {
    let Some(cpus) = limited else {
        return Vec::new();
    };
    let count = cpus.to_string();
    [
        ("CARGO_BUILD_JOBS", count.clone()),
        ("GOMAXPROCS", count.clone()),
        ("RAYON_NUM_THREADS", count.clone()),
        ("TOKIO_WORKER_THREADS", count.clone()),
        ("OMP_NUM_THREADS", count.clone()),
        ("MAKEFLAGS", format!("-j{count}")),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value))
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quota_is_read_from_either_control_group_version_and_rounded_up() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(quota(root.path()), None);
        std::fs::write(root.path().join("cpu.max"), "400000 100000\n").unwrap();
        assert_eq!(quota(root.path()), Some(4));
        std::fs::write(root.path().join("cpu.max"), "150000 100000\n").unwrap();
        assert_eq!(quota(root.path()), Some(2));
        std::fs::write(root.path().join("cpu.max"), "max 100000\n").unwrap();
        assert_eq!(quota(root.path()), None);

        let old = tempfile::tempdir().unwrap();
        std::fs::create_dir(old.path().join("cpu")).unwrap();
        std::fs::write(old.path().join("cpu/cpu.cfs_quota_us"), "-1\n").unwrap();
        std::fs::write(old.path().join("cpu/cpu.cfs_period_us"), "100000\n").unwrap();
        assert_eq!(quota(old.path()), None);
        std::fs::write(old.path().join("cpu/cpu.cfs_quota_us"), "200000\n").unwrap();
        assert_eq!(quota(old.path()), Some(2));
    }

    #[test]
    fn tools_are_told_the_count_only_where_the_system_reports_too_many() {
        assert!(tool_environment(None).is_empty());
        let told = tool_environment(Some(4));
        let get = |key: &str| told.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
        assert_eq!(get("CARGO_BUILD_JOBS"), Some("4"));
        assert_eq!(get("GOMAXPROCS"), Some("4"));
        assert_eq!(get("TOKIO_WORKER_THREADS"), Some("4"));
        assert_eq!(get("MAKEFLAGS"), Some("-j4"));
    }
}
