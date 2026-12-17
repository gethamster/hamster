//! Processes a previous `cargo dev` left running. Each child runs in its own process
//! group, so a killed terminal or crashed supervisor leaves them holding the stack's
//! ports and state. Only processes this checkout or its gateway started are stopped;
//! anything else on those ports is reported by the port check instead. A stack in
//! another slot uses other ports and another state directory, so it is never stopped.
use super::layout::{Layout, ports};
use std::{
    collections::BTreeSet,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

/// Ports the stack's own processes bind; Postgres and RustFS are containers.
fn process_ports() -> [u16; 9] {
    let ports = ports();
    [
        ports.gateway,
        ports.studio,
        ports.chief,
        ports.ingress,
        ports.sandbox_access,
        ports.web,
        ports.model_broker,
        ports.model_broker_tls,
        ports.studio_tls,
    ]
}

pub fn stop(layout: &Layout) {
    let leftovers = find(layout);
    if leftovers.is_empty() {
        return;
    }
    for (pid, args) in &leftovers {
        eprintln!(
            "[dev] stopping a previous stack's process {pid}: {}",
            brief(args)
        );
        signal(*pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && leftovers.iter().any(|(pid, _)| alive(*pid)) {
        thread::sleep(Duration::from_millis(200));
    }
    for (pid, args) in leftovers.iter().filter(|(pid, _)| alive(*pid)) {
        eprintln!(
            "[dev] process {pid} did not stop; killing it: {}",
            brief(args)
        );
        signal(*pid, libc::SIGKILL);
    }
}

fn find(layout: &Layout) -> Vec<(i32, String)> {
    let mut candidates = BTreeSet::new();
    for port in process_ports() {
        candidates.extend(pids(Command::new("lsof").args([
            "-t",
            "-nP",
            &format!("-iTCP:{port}"),
            "-sTCP:LISTEN",
        ])));
    }
    // pgrep matches text, so `.../dev` also finds slot 1's `.../dev-1`; keep only
    // processes that name a path inside this stack's state directory.
    let in_state: BTreeSet<i32> = pids(
        Command::new("pgrep")
            .arg("-f")
            .arg(layout.state.as_os_str()),
    )
    .into_iter()
    .filter(|pid| arguments(*pid).is_some_and(|args| names_path_in(&args, &layout.state)))
    .collect();
    candidates.extend(in_state);
    let own = std::process::id() as i32;
    candidates
        .into_iter()
        .filter(|pid| *pid != own)
        .filter_map(|pid| arguments(pid).map(|args| (pid, args)))
        .filter(|(_, args)| started_by(args, &layout.system, &layout.openshell_gateway))
        .collect()
}

/// Whether a command line is one of this checkout's programs (Studio, Chief, ingress,
/// owner, the web dev server) or the stack's OpenShell gateway.
fn started_by(args: &str, system: &Path, gateway: &Path) -> bool {
    args.split_whitespace()
        .next()
        .is_some_and(|program| Path::new(program) == gateway)
        || args
            .split_whitespace()
            .any(|word| Path::new(word).starts_with(system))
}

/// Whether a command line names `dir` or a path inside it (by path component).
fn names_path_in(args: &str, dir: &Path) -> bool {
    args.split_whitespace()
        .any(|word| Path::new(word).starts_with(dir))
}

fn pids(command: &mut Command) -> Vec<i32> {
    command
        .output()
        .map(|output| {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| line.trim().parse().ok())
                .collect()
        })
        .unwrap_or_default()
}

fn arguments(pid: i32) -> Option<String> {
    let output = Command::new("ps")
        .args(["-o", "args=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let args = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (output.status.success() && !args.is_empty()).then_some(args)
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// Signals the process's group when it leads one (as the supervisor's children do).
fn signal(pid: i32, signal: libc::c_int) {
    // SAFETY: getpgid and kill take plain integers and have no memory-safety preconditions.
    unsafe {
        let target = if libc::getpgid(pid) == pid { -pid } else { pid };
        libc::kill(target, signal);
    }
}

fn brief(args: &str) -> String {
    let mut text: String = args.chars().take(120).collect();
    if args.chars().count() > 120 {
        text.push('…');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::{names_path_in, started_by};
    use std::path::Path;

    #[test]
    fn only_this_checkout_and_its_gateway_count() {
        let system = Path::new("/src/system");
        let gateway = Path::new("/state/bin/openshell-gateway");
        for ours in [
            "/src/system/apps/agent/target/debug/system-agent serve --cwd /state/chief",
            "/src/system/apps/studio/server/target/debug/examples/local_team",
            "node /src/system/apps/studio/web/node_modules/.bin/vite --host 127.0.0.1",
            "/state/bin/openshell-gateway --config /state/gateway.toml",
        ] {
            assert!(started_by(ours, system, gateway), "{ours}");
        }
        for theirs in [
            "tail -f /state/logs/studio.log",
            "/other/system/apps/agent/target/debug/system-agent serve",
            "/usr/local/bin/postgres -D /var/lib/postgresql/data",
            "/src/systematic/bin/tool",
        ] {
            assert!(!started_by(theirs, system, gateway), "{theirs}");
        }
    }

    #[test]
    fn another_slots_state_directory_does_not_count() {
        let state = Path::new("/home/me/.local/share/supabuild/dev");
        assert!(names_path_in(
            "/src/system/apps/agent/target/debug/system-agent minion-owner --runtime /home/me/.local/share/supabuild/dev",
            state
        ));
        assert!(names_path_in(
            "x --config /home/me/.local/share/supabuild/dev/gateway.toml",
            state
        ));
        assert!(!names_path_in(
            "x --config /home/me/.local/share/supabuild/dev-1/gateway.toml",
            state
        ));
    }
}
