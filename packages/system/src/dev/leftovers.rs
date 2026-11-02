//! Processes a previous `cargo dev` left running. Each child runs in its own process
//! group, so a killed terminal or crashed supervisor leaves them holding the stack's
//! ports and state. Only processes this checkout or its gateway started are stopped;
//! anything else on those ports is reported by the port check instead.
use super::layout::{Layout, ports};
use std::{
    collections::BTreeSet,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

/// Ports the stack's own processes bind; Postgres and RustFS are containers.
const PROCESS_PORTS: [u16; 6] = [
    ports::GATEWAY,
    ports::STUDIO,
    ports::CHIEF,
    ports::INGRESS,
    ports::SANDBOX_ACCESS,
    ports::WEB,
];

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
    for port in PROCESS_PORTS {
        candidates.extend(pids(Command::new("lsof").args([
            "-t",
            "-nP",
            &format!("-iTCP:{port}"),
            "-sTCP:LISTEN",
        ])));
    }
    candidates.extend(pids(
        Command::new("pgrep")
            .arg("-f")
            .arg(layout.state.as_os_str()),
    ));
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
    use super::started_by;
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
}
