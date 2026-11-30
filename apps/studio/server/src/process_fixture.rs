//! Whether a process a test started is still running.

/// True while `pid` runs. A process that ended but is not yet reaped (a zombie) does
/// not run, although `kill(pid, 0)` still succeeds for it.
///
/// A killed orphan goes to the nearest subreaper, not to the test. In a delivery
/// sandbox that is the workspace process controller, which reaps only its own command,
/// so orphans stay zombies there for the life of the sandbox (Foundry, 26 November 2026).
pub(crate) fn running(pid: i32) -> bool {
    #[allow(unsafe_code)]
    // SAFETY: signal 0 only checks that the exact process exists.
    let exists = unsafe { libc::kill(pid, 0) } == 0;
    exists && !zombie(pid)
}

fn zombie(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit_once(')')
            .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'))
    })
}
