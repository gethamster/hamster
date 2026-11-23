//! Studio starts Our Git as its own child process, so one program serves Git in local
//! development, an own instance and a hosted tenant. `STUDIO_OUR_GIT_PROGRAM` names the
//! Git service program and `STUDIO_GIT_AUTH_URL` the address it listens on; without
//! both Studio starts nothing. The service listens where `STUDIO_GIT_AUTH_URL` points and takes its tokens from Studio's own token settings.
//! Its storage settings (`WALGIT__STORE__*`, `WALGIT__CACHE__*`) pass through unchanged.
//!
//! The child shares Studio's memory limit, and a container that reaches its limit is
//! stopped whole. A watchdog therefore stops the child when the container nears its
//! limit, and a cap on parallel Git work slows how fast it can get there. A memory
//! ceiling per process is not used: the service reserves over 1 GiB of address space
//! on a filled store and stops itself under any useful ceiling.
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::process::{Child, Command};

const LOG_TARGET: &str = "studio::our_git_child";
/// The watchdog stops the child when the container uses this share of its limit.
const WATCHDOG_PERCENT: u64 = 80;
const WATCHDOG_INTERVAL: Duration = Duration::from_millis(200);
pub(crate) const FIRST_RESTART_DELAY: Duration = Duration::from_millis(500);
pub(crate) const MAX_RESTART_DELAY: Duration = Duration::from_secs(30);
/// A child that ran this long had a sound start: the next restart is quick again.
pub(crate) const SETTLED: Duration = Duration::from_secs(60);
const CGROUP: &str = "/sys/fs/cgroup";

struct Settings {
    program: PathBuf,
    listen: SocketAddr,
    cgroup: PathBuf,
}

/// Start the supervisor when this installation asks Studio to run Our Git.
pub fn start() -> anyhow::Result<Option<tokio::task::JoinHandle<()>>> {
    let Some(program) = std::env::var_os("STUDIO_OUR_GIT_PROGRAM").filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    // The image always names the program. An installation turns Our Git on by naming
    // the address it must listen on.
    let Ok(auth) = std::env::var("STUDIO_GIT_AUTH_URL") else {
        return Ok(None);
    };
    let url = url::Url::parse(&auth)?;
    let listen = url
        .socket_addrs(|| None)?
        .into_iter()
        .find(|address| address.ip().is_loopback())
        .ok_or_else(|| anyhow::anyhow!("STUDIO_GIT_AUTH_URL must name a loopback address"))?;
    let settings = Settings {
        program: program.into(),
        listen,
        cgroup: CGROUP.into(),
    };
    Ok(Some(tokio::spawn(supervise(settings))))
}

/// The child's process group, stopped when the supervisor ends for any reason.
pub(crate) struct Group {
    pub(crate) child: Child,
    /// Kept from the start: a child that already exited no longer reports its id, and
    /// the Git processes it started may still run in its group.
    pub(crate) id: Option<u32>,
}
impl Group {
    pub(crate) fn stop(&mut self) {
        if let Some(id) = self.id.and_then(|id| libc::pid_t::try_from(id).ok()) {
            // The child leads its own group, so this also stops the processes it started.
            // A direct call: the Studio image has no `kill` program.
            #[allow(unsafe_code)]
            // SAFETY: killpg only sends a signal; it reads and writes no memory.
            unsafe {
                libc::killpg(id, libc::SIGKILL);
            }
        }
        let _ = self.child.start_kill();
    }
}
impl Drop for Group {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn supervise(settings: Settings) {
    let mut delay = FIRST_RESTART_DELAY;
    loop {
        // During an update the previous Studio still runs its Our Git on this address.
        // Both serve the same store, so use that one until it stops.
        if tokio::net::TcpStream::connect(settings.listen)
            .await
            .is_ok()
        {
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        }
        let started = Instant::now();
        match command(&settings).spawn() {
            Ok(child) => {
                tracing::info!(target: LOG_TARGET, address = %settings.listen, "Our Git started");
                let id = child.id();
                let mut group = Group { child, id };
                tokio::select! {
                    status = group.child.wait() => {
                        tracing::warn!(target: LOG_TARGET, ?status, "Our Git stopped; Studio restarts it");
                    }
                    used = near_limit(&settings.cgroup) => {
                        tracing::warn!(target: LOG_TARGET, used_mib = used / 1_048_576, "Our Git stopped by Studio: the container neared its memory limit");
                    }
                }
                group.stop();
                let _ = group.child.wait().await;
            }
            Err(error) => {
                tracing::error!(target: LOG_TARGET, %error, program = %settings.program.display(), "Our Git did not start");
            }
        }
        if started.elapsed() >= SETTLED {
            delay = FIRST_RESTART_DELAY;
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(MAX_RESTART_DELAY);
    }
}

fn command(settings: &Settings) -> Command {
    let member = studio_identity::auth::our_git_member_token();
    let mut command = Command::new(&settings.program);
    if let Some(token) = &member {
        command.env(MEMBER_TOKEN_ENV, token);
    }
    command
        .args(["serve", "--config", "/dev/null"])
        .env("WALGIT__SERVER__LISTEN", settings.listen.to_string())
        .env("WALGIT__SERVER__AUTO_CREATE_ON_PUSH", "false")
        .env("WALGIT__SERVER__AUTH__MODE", "token")
        .env("WALGIT__SERVER__AUTH__ANONYMOUS_READ", "false")
        .env("WALGIT__SERVER__AUTH__TOKENS", tokens(member.is_some()))
        .stdin(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    // Defaults an installation may override in Studio's environment. Fewer allocator
    // arenas hold less memory back. The two limits cap how many Git processes run at
    // once, so memory rises slowly enough for the watchdog to act.
    for (name, value) in [
        ("MALLOC_ARENA_MAX", "2"),
        ("WALGIT__SERVER__MAX_CONCURRENT_REQUESTS", "32"),
        ("WALGIT__SERVER__MAX_CONCURRENT_PER_REPO", "2"),
    ] {
        if std::env::var_os(name).is_none() {
            command.env(name, value);
        }
    }
    command
}

/// The principals Studio's Git checks know, each read from Studio's own setting: `source`
/// (the merger), `delivery`, `read`, and `member`, which carries members' pushes. `member`
/// is a write principal in no rule's bypass, so the Git service itself refuses it the base
/// branch and `threads/*`. Its token is Studio's own (`our_git_member_token`), set on the
/// child only, so no deployment holds a new secret.
const TOKENS: &str = r#"[{ principal = "source", token_env = "STUDIO_OUR_GIT_MERGE_TOKEN", write = true, admin = true }, { principal = "delivery", token_env = "STUDIO_OUR_GIT_DELIVERY_TOKEN", write = true, admin = false }, { principal = "read", token_env = "STUDIO_OUR_GIT_READ_TOKEN", write = false, admin = false }]"#;
const MEMBER_TOKEN_ENV: &str = "STUDIO_OUR_GIT_MEMBER_TOKEN";

fn tokens(member: bool) -> String {
    if !member {
        return TOKENS.to_owned();
    }
    format!(
        r#"{}, {{ principal = "member", token_env = "{MEMBER_TOKEN_ENV}", write = true, admin = false }}]"#,
        TOKENS.trim_end_matches(']')
    )
}

/// Resolves with the bytes in use once the container nears its memory limit. Never
/// resolves where there is no limit to read.
async fn near_limit(cgroup: &Path) -> u64 {
    loop {
        if let Some((used, limit)) = usage(cgroup)
            && used.saturating_mul(100) >= limit.saturating_mul(WATCHDOG_PERCENT)
        {
            return used;
        }
        tokio::time::sleep(WATCHDOG_INTERVAL).await;
    }
}

/// Memory the container cannot give back, and its limit. File pages do not count:
/// the system drops them before it stops anything, and a large clone or push fills
/// them to the limit. Memory-backed files (`shmem`) are file pages it cannot drop.
fn usage(cgroup: &Path) -> Option<(u64, u64)> {
    let read = |name: &str| std::fs::read_to_string(cgroup.join(name)).ok();
    let limit: u64 = read("memory.max")?.trim().parse().ok()?;
    let current: u64 = read("memory.current")?.trim().parse().ok()?;
    let stat = read("memory.stat")?;
    let field = |name: &str| {
        stat.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(0)
    };
    Some((
        current.saturating_sub(field("file")) + field("shmem"),
        limit,
    ))
}

#[cfg(test)]
#[path = "our_git_child_tests.rs"]
mod tests;
