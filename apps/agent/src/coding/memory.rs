//! The kernel counts kills for the whole sandbox. A pipeline can still exit zero.
//! Never infer the victim from the command line or a nonzero exit alone.
use std::io::{Read, Seek, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub(crate) const MARK: &str = "memory-kills";

pub(crate) fn kills() -> Option<u64> {
    let events = std::fs::read_to_string("/sys/fs/cgroup/memory.events").ok()?;
    events.lines().find_map(|line| {
        line.strip_prefix("oom_kill ")
            .and_then(|count| count.trim().parse().ok())
    })
}

pub(crate) fn increased(before: Option<u64>, after: Option<u64>) -> bool {
    before.zip(after).is_some_and(|(a, b)| b > a)
}

pub(crate) fn limit() -> Option<u64> {
    std::fs::read_to_string("/sys/fs/cgroup/memory.max")
        .ok()?
        .trim()
        .parse()
        .ok()
}

pub(crate) fn notice(bytes: Option<u64>, output: &str) -> String {
    let limit = match bytes {
        Some(n) if n.is_multiple_of(1 << 30) => format!(" The limit is {} GiB.", n >> 30),
        Some(n) if n.is_multiple_of(1 << 20) => format!(" The limit is {} MiB.", n >> 20),
        Some(n) => format!(" The limit is {n} bytes."),
        None => String::new(),
    };
    let stopped = if output
        .lines()
        .any(|line| line.contains("rustc ") && line.contains("signal: 9, SIGKILL"))
    {
        "The system stopped rustc."
    } else {
        "The system stopped a process in this sandbox."
    };
    format!(
        "The sandbox ran out of memory.{limit} {stopped} Check the output even if the shell reported success. Before retrying, reduce memory use by running fewer jobs at once (CARGO_BUILD_JOBS=1) or choosing a smaller target."
    )
}

/// The launcher seeds the count before the process starts. The built-in tool and
/// the subscription and Pi hooks share it, including across background completions.
/// A missing or reset counter is not evidence of a kill.
pub(crate) fn take(root: &Path, current: Option<u64>) -> Option<()> {
    let current = current?;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(root.join(MARK))
        .ok()?;
    file.try_lock().ok()?;
    let mut text = String::new();
    (&mut file).take(32).read_to_string(&mut text).ok()?;
    let before = text.trim().parse().ok();
    if !increased(before, Some(current)) {
        return None;
    }
    file.rewind().ok()?;
    write!(file, "{current}").ok()?;
    Some(())
}
