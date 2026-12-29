//! Coding-session supervision inside a thread minion's sandbox (ADR 0005/0006).
//!
//! The minion chooses actions; this module executes them deterministically.
//! Launch intent is persisted before any process starts, operation IDs replay
//! their original receipt, and changed arguments conflict. Claude Code sessions
//! get a pre-assigned native ID so an uncertain launch is reconciled, never
//! blindly repeated. Subscription credentials reach only the coding process.
use self::memory::kills as oom_kills;
use crate::client::StudioClient;
use anyhow::{Context, bail, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub mod wind_down;

pub(crate) mod memory;

const ROOT: &str = "/sandbox/.coding";
const APP: &str = "/sandbox/app";
/// The repositories checked out on demand in this thread.
const REPOSITORIES: &str = "/sandbox/repos";

/// Use the current checkout, the parent of sibling checkouts, or the prepared application.
fn workspace(repositories: &Path, app: &Path) -> PathBuf {
    let cloned: Vec<PathBuf> = std::fs::read_dir(repositories)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.join(".git").is_dir())
        .collect();
    match cloned.as_slice() {
        [] => app.into(),
        [only] => only.clone(),
        _ => repositories.into(),
    }
}
/// The sandbox's supervised-work state directory and code workspace.
pub(crate) fn sandbox_dirs() -> (PathBuf, PathBuf) {
    (
        ROOT.into(),
        workspace(Path::new(REPOSITORIES), Path::new(APP)),
    )
}
const OUTPUT_LIMIT: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Harness {
    Claude,
    Codex,
    Cursor,
    /// The built-in coding session (`native_coding`): the installation's own model (hosted,
    /// or a connected provider's), no subscription.
    Native,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Input {
    Start {
        operation_id: String,
        harness: Harness,
        prompt: String,
        #[serde(default)]
        wait_seconds: Option<u64>,
    },
    Steer {
        operation_id: String,
        attempt_id: String,
        message: String,
        #[serde(default)]
        wait_seconds: Option<u64>,
    },
    Inspect {
        attempt_id: String,
        #[serde(default)]
        wait_seconds: Option<u64>,
    },
    Cancel {
        operation_id: String,
        attempt_id: String,
    },
}

/// Longest a start, a steer or an `inspect` waits for a running session to stop. Every
/// return while the session still runs costs the minion a model call with its whole
/// context, so a session of twenty minutes costs four calls at this limit and ten at 120 s.
const INSPECT_WAIT_MAX_SECS: u64 = 300;

/// The largest task or message one turn of a session takes.
const TASK_MAX_BYTES: usize = 32_000;

/// An inspect's wait: none by default, at most `INSPECT_WAIT_MAX_SECS`.
fn inspect_wait(seconds: Option<u64>) -> std::time::Duration {
    std::time::Duration::from_secs(seconds.unwrap_or(0).min(INSPECT_WAIT_MAX_SECS))
}

/// The minion's tool. It inspects and cancels; `delivery_run` starts and steers, so a
/// session always gets its task from code and its harness from the member's request.
/// Anthropic requires an object root; the tagged enum still validates strictly.
///
/// Foundry, 12 November 2026: a minion whose Codex session could not connect started a
/// Claude session by hand for a member who had no Claude subscription. It failed in seven
/// seconds, outside the sequence that reports why.
pub fn tool_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["action","attempt_id"],"properties":{
        "action":{"type":"string","enum":["inspect","cancel"]},
        "operation_id":{"type":"string","description":"Required for cancel, and only for it: a stable ID; retry an uncertain result with the same ID."},
        "attempt_id":{"type":"string","description":"The attemptId a delivery_run result named."},
        "wait_seconds":{"type":"integer","minimum":0,"maximum":INSPECT_WAIT_MAX_SECS,"description":"Only for inspect: wait up to this many seconds while the session runs, returning as soon as it stops. Omit to return at once."}
    }})
}

/// The `coding_session` tool: [`execute`] for the two actions a model may take.
pub async fn supervise(client: StudioClient, input: Input) -> anyhow::Result<Value> {
    ensure!(
        matches!(input, Input::Inspect { .. } | Input::Cancel { .. }),
        "coding_session only inspects and cancels a session. To start one, to pass on a \
         member's words, or to use another harness, call delivery_run with a new operationId, \
         the words as message, and harness when the request names one."
    );
    execute(client, input).await
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Operation {
    attempt_id: String,
    turn: u32,
    kind: String,
    fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Attempt {
    attempt_id: String,
    harness: Harness,
    native_session_id: Option<String>,
    turns: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Turn {
    #[serde(default)]
    helper_command_id: Option<String>,
    pid: Option<u32>,
    generation: u64,
    started_at: Option<u64>,
    exit_code: Option<i32>,
    exit_signal: Option<i32>,
    cancelled: bool,
    observed_at: Option<u64>,
    #[serde(default)]
    pgid: Option<i32>,
    #[serde(default)]
    cancel_requested_at: Option<u64>,
    /// Observed result of a cancel: terminated, or not_terminated with errno.
    #[serde(default)]
    cancel_outcome: Option<String>,
    /// Memory evidence captured at exit, before a later command can change it.
    #[serde(default)]
    memory_stop: Option<String>,
    /// The sandbox's out-of-memory kill count when the turn started, so a kill during
    /// the turn can be told from one before it.
    #[serde(default)]
    oom_kills_at_start: Option<u64>,
    /// The turn stopped because the sandbox is moving to one that can run Docker: the
    /// workspace helper ended it with exit 125 and holds a Docker request for its command.
    #[serde(default)]
    docker_move: bool,
}

/// Register every coding harness with the workspace helper so detached process groups
/// are included in the owner's quiescence proof.
fn managed_harness_command(
    command: tokio::process::Command,
    id: &str,
) -> anyhow::Result<tokio::process::Command> {
    let original = command.as_std();
    let args: Vec<String> = std::iter::once(original.get_program())
        .chain(original.get_args())
        .map(|part| {
            part.to_str()
                .map(str::to_owned)
                .context("coding command must be UTF-8")
        })
        .collect::<anyhow::Result<_>>()?;
    let mut managed = tokio::process::Command::new("/usr/local/bin/kata-workspace");
    managed
        .args(["run", id, &serde_json::to_string(&args)?])
        .env_clear();
    for (key, value) in original.get_envs() {
        if let Some(value) = value {
            managed.env(key, value);
        }
    }
    if let Some(directory) = original.get_current_dir() {
        managed.current_dir(directory);
    }
    managed
        .stdin(std::process::Stdio::null())
        .kill_on_drop(false);
    Ok(managed)
}

const OTLP_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";
const OTLP_TRACES_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT";
const OTLP_PROTOCOL: &str = "OTEL_EXPORTER_OTLP_PROTOCOL";
const OTLP_TRACES_PROTOCOL: &str = "OTEL_EXPORTER_OTLP_TRACES_PROTOCOL";

/// Standard OTLP trace export settings Claude Code may take from the agent's own
/// environment. The agent never invents an endpoint.
const OTLP_EXPORT: &[&str] = &[
    OTLP_ENDPOINT,
    OTLP_TRACES_ENDPOINT,
    OTLP_PROTOCOL,
    OTLP_TRACES_PROTOCOL,
];

/// OTLP headers can carry credentials, and the coding process runs repository code
/// with permissions skipped, so these never reach it, not even from the snapshot.
const OTLP_HEADERS: &[&str] = &[
    "OTEL_EXPORTER_OTLP_HEADERS",
    "OTEL_EXPORTER_OTLP_TRACES_HEADERS",
];

/// An OTLP endpoint that carries no credential, by the rule the agent's own
/// telemetry applies: http(s), a host, and no user information, query or fragment.
fn plain_endpoint(endpoint: &str) -> bool {
    url::Url::parse(endpoint).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

/// The OTLP export settings of the agent's environment (`vars`, normally
/// `std::env::vars()`), only when they name a plain OTLP endpoint, such as the one
/// OpenShell's agent trace relay injects.
fn plain_otlp(
    vars: impl IntoIterator<Item = (String, String)>,
) -> Option<std::collections::BTreeMap<String, String>> {
    let agent: std::collections::BTreeMap<String, String> = vars
        .into_iter()
        .filter(|(key, value)| !value.is_empty() && OTLP_EXPORT.contains(&key.as_str()))
        .collect();
    if !agent.contains_key(OTLP_ENDPOINT) && !agent.contains_key(OTLP_TRACES_ENDPOINT) {
        return None;
    }
    for key in [OTLP_ENDPOINT, OTLP_TRACES_ENDPOINT] {
        if agent
            .get(key)
            .is_some_and(|endpoint| !plain_endpoint(endpoint))
        {
            tracing::warn!(
                variable = key,
                "coding sessions and validation commands get no trace context: the OTLP endpoint is not a plain http(s) URL"
            );
            return None;
        }
    }
    Some(agent)
}

/// Trace context for a coding process: its Studio thread, and for Claude Code,
/// trace export tagged with the thread and coding attempt so its spans group with
/// the thread's work. Empty unless [`plain_otlp`] finds a plain OTLP endpoint.
fn trace_context(
    harness: Harness,
    thread: uuid::Uuid,
    attempt: &str,
    vars: impl IntoIterator<Item = (String, String)>,
) -> Vec<(String, String)> {
    let Some(agent) = plain_otlp(vars) else {
        return Vec::new();
    };
    let base = agent.get(OTLP_ENDPOINT);
    let traces = agent.get(OTLP_TRACES_ENDPOINT);
    let mut env = vec![("OSS_VERDICT_TRACE_THREAD".to_owned(), thread.to_string())];
    // Only Claude Code exports its own traces. Codex and Cursor would hand OTLP
    // settings to the commands they run, so instrumented repository code (tests of
    // an LLM application, say) would send its spans tagged as this delivery's.
    if harness != Harness::Claude {
        return env;
    }
    env.extend(
        OTLP_EXPORT
            .iter()
            .filter_map(|key| Some(((*key).to_owned(), agent.get(*key)?.clone()))),
    );
    // Only the context, never the agent's own attributes: one malformed inherited
    // entry makes Claude Code drop every attribute, the thread with it. A UUID and a
    // `valid_id` contain only baggage-safe characters, so nothing needs escaping.
    env.push((
        "OTEL_RESOURCE_ATTRIBUTES".into(),
        format!("verdict.thread.id={thread},verdict.run.id={attempt}"),
    ));
    // Claude Code exports only when enabled; send traces, not metrics or logs.
    for (key, value) in [
        ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
        ("CLAUDE_CODE_ENHANCED_TELEMETRY_BETA", "1"),
        ("OTEL_TRACES_EXPORTER", "otlp"),
        ("OTEL_METRICS_EXPORTER", "none"),
        ("OTEL_LOGS_EXPORTER", "none"),
    ] {
        env.push((key.into(), value.into()));
    }
    let protocol = agent.get(OTLP_TRACES_PROTOCOL).or(agent.get(OTLP_PROTOCOL));
    if protocol.is_none() {
        env.push((OTLP_PROTOCOL.into(), "http/json".into()));
    }
    // OTLP/HTTP appends the signal path to a base endpoint; gRPC uses it as is.
    if let Some(base) = base
        && traces.is_none()
        && protocol.is_none_or(|protocol| protocol != "grpc")
    {
        env.push((
            OTLP_TRACES_ENDPOINT.into(),
            format!("{}/v1/traces", base.trim_end_matches('/')),
        ));
    }
    env
}

/// The trace context for an attempt in `thread`, the thread minion's binding; a
/// binding without a thread adds nothing.
fn attempt_trace(
    attempt: &Attempt,
    thread: Option<uuid::Uuid>,
    vars: impl IntoIterator<Item = (String, String)>,
) -> Vec<(String, String)> {
    thread.map_or_else(Vec::new, |thread| {
        trace_context(attempt.harness, thread, &attempt.attempt_id, vars)
    })
}

/// The trace context for a validation command in `thread`: its Studio thread alone,
/// by the rule a Codex or Cursor session gets it, since the command runs repository
/// code too. A binding without a thread adds nothing.
pub(crate) fn validation_trace(
    thread: Option<uuid::Uuid>,
    vars: impl IntoIterator<Item = (String, String)>,
) -> Vec<(String, String)> {
    match thread {
        Some(thread) if plain_otlp(vars).is_some() => {
            vec![("OSS_VERDICT_TRACE_THREAD".to_owned(), thread.to_string())]
        }
        _ => Vec::new(),
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn fingerprint(value: &Value) -> String {
    format!("{:x}", Sha256::digest(value.to_string().as_bytes()))
}

fn valid_id(id: &str) -> anyhow::Result<()> {
    ensure!(
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.')),
        "Use a bounded operation or attempt ID"
    );
    Ok(())
}

/// File-backed supervisor state; one root per thread environment.
pub struct Supervisor {
    root: PathBuf,
    app: PathBuf,
    generation: u64,
    /// The broker scope of the turn that starts or steers a session, which a built-in
    /// coding session reserves its model calls in (`StudioClient::for_coding_session`).
    scope: Option<Value>,
    /// For a built-in coding session, the model it runs on (`coding_model::read`). For a
    /// subscription, the thread's model, of which only the web search setting is read.
    model: Option<Value>,
}

impl Supervisor {
    pub fn in_sandbox() -> anyhow::Result<Self> {
        let binding = crate::minion::binding()?
            .filter(|b| b.kind == "thread")
            .context("Coding sessions run only inside a thread environment")?;
        Ok(Self {
            root: sandbox_dirs().0,
            app: sandbox_dirs().1,
            generation: binding.generation,
            scope: None,
            model: None,
        })
    }

    #[cfg(test)]
    fn at(root: &Path, app: &Path, generation: u64) -> Self {
        Self {
            root: root.into(),
            app: app.into(),
            generation,
            scope: None,
            model: None,
        }
    }

    fn read<T: serde::de::DeserializeOwned>(&self, path: &Path) -> anyhow::Result<Option<T>> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn write<T: Serialize>(&self, path: &Path, value: &T) -> anyhow::Result<()> {
        std::fs::create_dir_all(path.parent().context("state path")?)?;
        let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let bytes = serde_json::to_vec(value)?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temporary)?;
        let result = file
            .write_all(&bytes)
            .and_then(|()| file.sync_all())
            .and_then(|()| std::fs::rename(&temporary, path));
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        Ok(result?)
    }

    /// Serializes every Turn/attempt read-modify-write. Lives at the root because
    /// running_attempts treats each entry under attempts/ as an attempt.
    fn lock(&self) -> anyhow::Result<std::fs::File> {
        std::fs::create_dir_all(&self.root)?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.root.join("state.lock"))?;
        lock.lock()?;
        Ok(lock)
    }

    fn operation_path(&self, id: &str) -> PathBuf {
        self.root.join("operations").join(format!("{id}.json"))
    }
    fn attempt_dir(&self, id: &str) -> PathBuf {
        self.root.join("attempts").join(id)
    }
    fn turn_path(&self, attempt: &str, turn: u32) -> PathBuf {
        self.attempt_dir(attempt).join(format!("turn-{turn}.json"))
    }
    fn output_path(&self, attempt: &str, turn: u32) -> PathBuf {
        self.attempt_dir(attempt).join(format!("turn-{turn}.jsonl"))
    }

    fn attempt(&self, id: &str) -> anyhow::Result<Attempt> {
        valid_id(id)?;
        self.read(&self.attempt_dir(id).join("attempt.json"))?
            .context("Unknown coding attempt")
    }

    /// Record intent before effects. A replay returns the original receipt; a
    /// changed request under the same operation ID conflicts.
    fn admit(&self, id: &str, operation: Operation) -> anyhow::Result<Option<Operation>> {
        valid_id(id)?;
        let path = self.operation_path(id);
        if let Some(prior) = self.read::<Operation>(&path)? {
            ensure!(
                prior.kind == operation.kind && prior.fingerprint == operation.fingerprint,
                "This operation ID already names a different coding request"
            );
            return Ok(Some(prior));
        }
        self.write(&path, &operation)?;
        Ok(None)
    }

    fn alive(&self, turn: &Turn) -> bool {
        // A process from an earlier provider generation died with that sandbox start.
        turn.generation == self.generation
            && turn.exit_code.is_none()
            && turn.exit_signal.is_none()
            && turn
                .pid
                .is_some_and(|pid| unsafe { libc::kill(pid as i32, 0) } == 0)
    }

    pub fn any_running(&self) -> anyhow::Result<bool> {
        Ok(!self.running_attempts()?.is_empty())
    }

    /// Attempts whose latest turn's process is alive in this generation.
    fn running_attempts(&self) -> anyhow::Result<Vec<String>> {
        let dir = self.root.join("attempts");
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Ok(Vec::new());
        };
        let mut running = Vec::new();
        for entry in entries {
            let id = entry?.file_name().to_string_lossy().into_owned();
            if self.attempt_running(&id)? {
                running.push(id);
            }
        }
        Ok(running)
    }

    /// Persisted attempts, including sessions that stopped before this process started.
    fn attempts(&self) -> anyhow::Result<Vec<String>> {
        let entries = match std::fs::read_dir(self.root.join("attempts")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        entries
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect()
    }

    /// Whether the attempt's latest turn is a live process of this generation.
    fn attempt_running(&self, id: &str) -> anyhow::Result<bool> {
        let attempt = self.attempt(id)?;
        let latest = self.read::<Turn>(&self.turn_path(id, attempt.turns))?;
        Ok(latest.is_some_and(|turn| self.alive(&turn)))
    }

    fn command(
        &self,
        attempt: &Attempt,
        resume: bool,
        text: &str,
    ) -> anyhow::Result<tokio::process::Command> {
        let thread = crate::minion::binding()
            .ok()
            .flatten()
            .and_then(|binding| binding.thread_id);
        self.command_with(
            attempt.harness,
            attempt.native_session_id.as_deref(),
            resume,
            text,
            crate::sandbox_env::environment(),
            &attempt_trace(attempt, thread, std::env::vars()),
        )
    }

    /// The coding process: the snapshot's environment (never its OTLP headers), then
    /// the agent's own, then the trace context from [`trace_context`], which wins.
    fn command_with(
        &self,
        harness: Harness,
        session: Option<&str>,
        resume: bool,
        text: &str,
        snapshot: &[(String, String)],
        trace: &[(String, String)],
    ) -> anyhow::Result<tokio::process::Command> {
        let mut command;
        match harness {
            Harness::Claude => {
                command = tokio::process::Command::new("/usr/local/bin/claude");
                command.args([
                    "-p",
                    text,
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--dangerously-skip-permissions",
                ]);
                command.args([
                    "--mcp-config",
                    &serde_json::json!({"mcpServers":{"hamster-web":{
                        "command":"/usr/local/bin/system-agent", "args":["web-tools"]
                    }}})
                    .to_string(),
                ]);
                command.args([
                    "--disallowedTools",
                    if self.model.as_ref().is_some_and(|m| m["webSearch"] == true) {
                        "WebFetch"
                    } else {
                        "WebSearch,WebFetch"
                    },
                ]);
                let session = session.context("Claude sessions need a native ID")?;
                command.args([if resume { "--resume" } else { "--session-id" }, session]);
            }
            Harness::Codex => {
                command = tokio::process::Command::new("/usr/local/bin/system-agent");
                command.args([
                    "coding-exec",
                    "codex",
                    "-c",
                    "mcp_servers.hamster-web.command=\"/usr/local/bin/system-agent\"",
                    "-c",
                    "mcp_servers.hamster-web.args=[\"web-tools\"]",
                    "-c",
                    if self.model.as_ref().is_some_and(|m| m["webSearch"] == true) {
                        "web_search=\"live\""
                    } else {
                        "web_search=\"disabled\""
                    },
                ]);
                command.arg("exec");
                if lesson_hooks_available() {
                    // Codex runs only hooks it has persisted trust for, and the coding home is
                    // new each session; the lesson hooks are System's own, written below.
                    command.arg("--dangerously-bypass-hook-trust");
                }
                if resume {
                    command.args([
                        "resume",
                        session.context("Codex has not reported its session")?,
                    ]);
                }
                command.args([
                    "--json",
                    "--skip-git-repo-check",
                    "--dangerously-bypass-approvals-and-sandbox",
                    text,
                ]);
            }
            Harness::Cursor => {
                command = tokio::process::Command::new("/usr/local/bin/system-agent");
                command.args([
                    "coding-exec",
                    "cursor",
                    "--print",
                    "--output-format",
                    "json",
                    "--force",
                    "--trust",
                    "--workspace",
                ]);
                command.arg(&self.app);
                if resume {
                    command.args([
                        "--resume",
                        session.context("Cursor has not reported its session")?,
                    ]);
                }
                command.arg(text);
            }
            Harness::Native => {
                command = tokio::process::Command::new("/usr/local/bin/system-agent");
                let session = session.context("Built-in coding sessions need a native ID")?;
                command.args([
                    "coding-exec",
                    "native",
                    if resume { "--resume" } else { "--session-id" },
                    session,
                    "--state",
                ]);
                command.arg(self.root.join("native").join(session));
                if let Some(scope) = &self.scope {
                    command.args(["--scope", &scope.to_string()]);
                }
                if let Some(model) = &self.model {
                    command.args(["--model", &model.to_string()]);
                }
                command.arg("--").arg(text);
            }
        }
        let home = self.root.join("home");
        std::fs::create_dir_all(&home)?;
        install_lesson_hooks(harness, &home, &self.root.join("codex-home"));
        command
            .current_dir(&self.app)
            .env_clear()
            .envs(
                snapshot
                    .iter()
                    .filter(|(key, _)| {
                        !OTLP_HEADERS
                            .iter()
                            .any(|header| key.eq_ignore_ascii_case(header))
                    })
                    .map(|(key, value)| (key, value)),
            )
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("HOME", &home)
            .env("CODEX_HOME", self.root.join("codex-home"))
            .env("IS_SANDBOX", "1")
            .env("DISABLE_AUTOUPDATER", "1")
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            // gh 2.103.2 sends telemetry by default to a host the thread policy denies.
            .env("GH_TELEMETRY", "0")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(false);
        // Keep the provider's egress trust and proxy settings; nothing else is inherited.
        command.envs(crate::sandbox_env::egress_trust(std::env::vars()));
        // Git reaches GitHub with credential placeholders only: the gateway
        // substitutes the project's installation token or the member's own.
        for key in ["GITHUB_USER_TOKEN", "GITHUB_INSTALLATION_TOKEN"] {
            if let Some(value) = crate::provider_environment::var(key)? {
                if key == "GITHUB_USER_TOKEN" {
                    command.env("GH_TOKEN", &value);
                }
                command.env(key, value);
            }
        }
        if let Some(config) = std::env::var_os("GIT_CONFIG_GLOBAL") {
            command.env("GIT_CONFIG_GLOBAL", config);
        }
        // The coding process uses the member's subscription only; never the
        // installation API key that the minion's own model client uses. Read the
        // refreshed snapshot, so a subscription connected after boot reaches it.
        let snapshot = |key: &str| match key {
            "CURSOR_AUTH_TOKEN" => Ok(std::env::var(key).ok()),
            _ => crate::provider_environment::var(key),
        };
        command.envs(subscription_env(harness, snapshot)?);
        if harness == Harness::Native {
            command.envs(native_env(std::env::vars()));
            if native_route() != crate::native_coding::Route::Relay {
                command.envs(session_key(
                    self.model.as_ref(),
                    crate::provider_environment::var,
                )?);
            }
        }
        command.envs(trace.iter().map(|(key, value)| (key, value)));
        Ok(command)
    }

    async fn launch(&self, attempt: &Attempt, turn: u32, text: &str) -> anyhow::Result<Turn> {
        let path = self.turn_path(&attempt.attempt_id, turn);
        if let Some(prior) = self.read::<Turn>(&path)? {
            // Launch already recorded by an earlier call; never start it twice.
            return Ok(prior);
        }
        let output = self.output_path(&attempt.attempt_id, turn);
        if output.exists() {
            // Intent and output exist but no launch record: the outcome is
            // uncertain. Report reconciliation instead of starting duplicate work.
            let turn = Turn {
                generation: self.generation,
                ..Default::default()
            };
            self.write(&path, &turn)?;
            return Ok(turn);
        }
        let mut command = self.command(attempt, turn > 1, text)?;
        let helper_command_id = if crate::minion::active()
            && std::env::var("SYSTEM_AGENT_SANDBOX_RUNTIME").as_deref() == Ok("standard")
        {
            let digest =
                Sha256::digest(format!("{}/{turn}/{}", attempt.attempt_id, self.generation));
            let mut bytes = [0u8; 16];
            bytes.copy_from_slice(&digest[..16]);
            let id = uuid::Uuid::from_bytes(bytes).to_string();
            command = managed_harness_command(command, &id)?;
            Some(id)
        } else {
            None
        };
        // Seed the hooks before spawn so even a short command sees the baseline.
        let armed = oom_kills()
            .is_some_and(|kills| self.write(&self.root.join(memory::MARK), &kills).is_ok());
        let file = std::fs::File::create(&output)?;
        command.stdout(file.try_clone()?).stderr(file);
        if helper_command_id.is_none() {
            unsafe {
                command.pre_exec(|| {
                    // SAFETY: setsid only changes this pre-exec child's process session.
                    // Helper-managed commands create and pin their own controller group.
                    if libc::setsid() < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        let mut child = command.spawn()?;
        let record = Turn {
            helper_command_id,
            pid: child.id(),
            // Observed, not assumed: cancellation evidence depends on it.
            pgid: child
                .id()
                .map(|pid| unsafe { libc::getpgid(pid as i32) })
                .filter(|g| *g > 0),
            generation: self.generation,
            started_at: Some(now()),
            oom_kills_at_start: oom_kills(),
            ..Default::default()
        };
        self.write(&path, &record)?;
        let (root, app, generation) = (self.root.clone(), self.app.clone(), self.generation);
        tokio::spawn(async move {
            if let Ok(status) = child.wait().await {
                use std::os::unix::process::ExitStatusExt;
                let at_exit = memory::kills();
                let supervisor = Supervisor {
                    root,
                    app,
                    generation,
                    scope: None,
                    model: None,
                };
                match supervisor.lock() {
                    Ok(_guard) => {
                        if let Ok(Some(mut turn)) = supervisor.read::<Turn>(&path) {
                            // A command hook may already have told the session. If
                            // the marker could not be created, use the turn record.
                            let missed = if armed {
                                memory::take(&supervisor.root, at_exit).is_some()
                            } else {
                                memory::increased(turn.oom_kills_at_start, at_exit)
                            };
                            if missed {
                                turn.memory_stop = Some(memory::notice(memory::limit(), ""));
                            }
                            turn.docker_move = status.code() == Some(DOCKER_MOVE_EXIT)
                                && docker_move_requested(turn.helper_command_id.as_deref()).await;
                            turn.exit_code = status.code();
                            turn.exit_signal = status.signal();
                            turn.observed_at = Some(now());
                            let _ = supervisor.write(&path, &turn);
                        }
                    }
                    Err(error) => {
                        tracing::warn!(error = %format!("{error:#}"), "coding turn exit could not be recorded");
                    }
                }
            }
        });
        Ok(record)
    }

    pub async fn start(
        &self,
        operation_id: &str,
        harness: Harness,
        prompt: &str,
    ) -> anyhow::Result<Value> {
        ensure!(!prompt.trim().is_empty(), "The coding task is empty.");
        ensure!(
            prompt.len() <= TASK_MAX_BYTES,
            "Nothing started: the coding task is {} bytes and at most {TASK_MAX_BYTES} fit. \
             Call again with a shorter message that names documents and files instead of \
             copying them.",
            prompt.len()
        );
        ensure!(
            self.app.is_dir(),
            "Neither project repositories nor application source are prepared in this thread environment"
        );
        let attempt_id = format!("att-{}", &fingerprint(&json!([operation_id]))[..16]);
        let fp = fingerprint(&json!({"harness":harness,"prompt":prompt}));
        let operation = Operation {
            attempt_id: attempt_id.clone(),
            turn: 1,
            kind: "start".into(),
            fingerprint: fp,
        };
        let replay = self.admit(operation_id, operation)?.is_some();
        let dir = self.attempt_dir(&attempt_id);
        // Held through launch so a parallel start sees this attempt's turn record.
        let guard = self.lock()?;
        let attempt = match self.read::<Attempt>(&dir.join("attempt.json"))? {
            Some(attempt) => attempt,
            None => {
                ensure!(
                    !self.any_running()?,
                    "One primary coding session is already running"
                );
                let attempt = Attempt {
                    attempt_id: attempt_id.clone(),
                    harness,
                    native_session_id: matches!(harness, Harness::Claude | Harness::Native)
                        .then(|| uuid::Uuid::new_v4().to_string()),
                    turns: 1,
                };
                self.write(&dir.join("attempt.json"), &attempt)?;
                attempt
            }
        };
        self.launch(&attempt, 1, prompt).await?;
        drop(guard);
        let mut receipt = self
            .inspect(&attempt_id)
            .map_err(|error| applied(&attempt_id, error))?;
        receipt["replayed"] = json!(replay);
        Ok(receipt)
    }

    pub async fn steer(
        &self,
        operation_id: &str,
        attempt_id: &str,
        message: &str,
    ) -> anyhow::Result<Value> {
        ensure!(
            !message.trim().is_empty() && message.len() <= TASK_MAX_BYTES,
            "Provide a bounded steer"
        );
        let guard = self.lock()?;
        let mut attempt = self.attempt(attempt_id)?;
        let fp = fingerprint(&json!({"attempt":attempt_id,"message":message}));
        let next = attempt.turns + 1;
        let prior = self.read::<Operation>(&self.operation_path(operation_id))?;
        let turn = match prior {
            Some(prior) => {
                ensure!(
                    prior.kind == "steer" && prior.fingerprint == fp,
                    "This operation ID already names a different coding request"
                );
                prior.turn
            }
            None => {
                let latest = self.read::<Turn>(&self.turn_path(attempt_id, attempt.turns))?;
                ensure!(
                    latest.as_ref().is_none_or(|t| !self.alive(t)),
                    "The session is still working; inspect and steer after it finishes"
                );
                ensure!(
                    !self.any_running()?,
                    "One primary coding session is already running"
                );
                attempt = self.sync_session(attempt)?;
                ensure!(
                    attempt.native_session_id.is_some(),
                    "The native session has not been established; inspect before steering"
                );
                self.admit(
                    operation_id,
                    Operation {
                        attempt_id: attempt_id.into(),
                        turn: next,
                        kind: "steer".into(),
                        fingerprint: fp,
                    },
                )?;
                attempt.turns = next;
                self.write(&self.attempt_dir(attempt_id).join("attempt.json"), &attempt)?;
                next
            }
        };
        self.launch(&attempt, turn, message).await?;
        drop(guard);
        self.inspect(attempt_id)
            .map_err(|error| applied(attempt_id, error))
    }

    pub async fn cancel(&self, operation_id: &str, attempt_id: &str) -> anyhow::Result<Value> {
        let attempt = self.attempt(attempt_id)?;
        let fp = fingerprint(&json!({"attempt":attempt_id}));
        self.admit(
            operation_id,
            Operation {
                attempt_id: attempt_id.into(),
                turn: attempt.turns,
                kind: "cancel".into(),
                fingerprint: fp,
            },
        )?;
        let path = self.turn_path(attempt_id, attempt.turns);
        let turn = self.read::<Turn>(&path)?.unwrap_or_default();
        if let Some(id) = turn.helper_command_id.as_deref()
            && self.alive(&turn)
            && turn.cancel_outcome.is_none()
        {
            let status = tokio::process::Command::new("/usr/local/bin/kata-workspace")
                .args(["kill", id])
                .status()
                .await?;
            ensure!(
                status.success(),
                "coding process cancellation was not verified"
            );
            {
                let _guard = self.lock()?;
                let mut current = self.read::<Turn>(&path)?.unwrap_or(turn);
                current.cancel_requested_at = Some(now());
                current.cancelled = true;
                current.cancel_outcome = Some("terminated".into());
                self.write(&path, &current)?;
            }
            return self.inspect(attempt_id);
        }
        if self.alive(&turn) && turn.cancel_outcome.is_none() {
            let pid = turn.pid.unwrap_or_default() as i32;
            // Signal the process group and the process itself; never assume success.
            let signal = |sig| {
                let group = unsafe { libc::kill(-pid, sig) };
                let process = unsafe { libc::kill(pid, sig) };
                (
                    group == 0,
                    process == 0,
                    std::io::Error::last_os_error().raw_os_error(),
                )
            };
            let first = signal(libc::SIGTERM);
            let gone = |s: &Self| -> anyhow::Result<bool> {
                Ok(!s.alive(&s.read::<Turn>(&path)?.unwrap_or_default()))
            };
            let mut stopped = false;
            for _ in 0..50 {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                if gone(self)? {
                    stopped = true;
                    break;
                }
            }
            let mut forced = None;
            if !stopped {
                forced = Some(signal(libc::SIGKILL));
                for _ in 0..30 {
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    if gone(self)? {
                        stopped = true;
                        break;
                    }
                }
            }
            let _guard = self.lock()?;
            let mut current = self.read::<Turn>(&path)?.unwrap_or(turn);
            current.cancel_requested_at = Some(now());
            current.cancelled = stopped;
            current.cancel_outcome = Some(if stopped {
                "terminated".into()
            } else {
                format!("not_terminated term={first:?} kill={forced:?}")
            });
            self.write(&path, &current)?;
        }
        self.inspect(attempt_id)
    }

    /// Adopt the native session ID reported by the harness (Codex reports it).
    /// Callers hold the root lock.
    fn sync_session(&self, mut attempt: Attempt) -> anyhow::Result<Attempt> {
        if attempt.native_session_id.is_none() {
            for turn in 1..=attempt.turns {
                if let Some(id) = summarize(&self.output_path(&attempt.attempt_id, turn))?.session {
                    attempt.native_session_id = Some(id);
                    self.write(
                        &self.attempt_dir(&attempt.attempt_id).join("attempt.json"),
                        &attempt,
                    )?;
                    break;
                }
            }
        }
        Ok(attempt)
    }

    pub fn inspect(&self, attempt_id: &str) -> anyhow::Result<Value> {
        let attempt = {
            let _guard = self.lock()?;
            self.sync_session(self.attempt(attempt_id)?)?
        };
        let turn = self
            .read::<Turn>(&self.turn_path(attempt_id, attempt.turns))?
            .unwrap_or_default();
        self.snapshot(&attempt, &turn, true)
    }

    /// The watcher only reads atomically published records. It must not wait for the
    /// launcher's lock or rescan a live session's whole transcript every minute.
    fn snapshot(&self, attempt: &Attempt, turn: &Turn, full: bool) -> anyhow::Result<Value> {
        let attempt_id = &attempt.attempt_id;
        valid_id(attempt_id)?;
        let output = self.output_path(attempt_id, attempt.turns);
        let summary = if full || attempt.native_session_id.is_none() || !self.alive(turn) {
            summarize(&output)?
        } else {
            Summary::default()
        };
        let state = if turn.pid.is_none() {
            "uncertain_launch"
        } else if self.alive(turn) {
            "running"
        } else if turn.cancelled {
            "cancelled"
        } else if turn.cancel_outcome.is_some() {
            "cancel_failed"
        } else if turn.generation != self.generation
            && turn.exit_code.is_none()
            // A sandbox stop sends SIGTERM and the agent may still record it: the session was
            // well. Any other signal, the out-of-memory killer's for one, ended it by itself.
            && turn.exit_signal.is_none_or(|signal| signal == libc::SIGTERM)
        {
            "interrupted"
        } else if summary.error
            || turn.exit_code.is_some_and(|c| c != 0)
            // A process ended by a signal has no exit code and did not finish.
            || turn.exit_signal.is_some()
        {
            "failed"
        } else if turn.exit_code.is_none() && turn.exit_signal.is_none() {
            "exited_unobserved"
        } else {
            "idle"
        };
        let metadata = std::fs::metadata(&output).ok();
        let heartbeat = metadata
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        // Growth of this size is the session's progress; liveness alone is not. Cursor
        // (`--output-format json`) prints only when its turn ends, so it gives no size
        // and System counts each of its reports as progress.
        let output_bytes =
            (attempt.harness != Harness::Cursor).then(|| metadata.map_or(0, |m| m.len()));
        if summary.session.is_some() && attempt.native_session_id.is_some() {
            ensure!(
                summary.session == attempt.native_session_id,
                "Native session identity changed"
            );
        }
        let mut result = json!({"attemptId":attempt_id,"harness":attempt.harness,"nativeSessionId":attempt.native_session_id.as_ref().or(summary.session.as_ref()),
            "turn":attempt.turns,"state":state,"pid":turn.pid,"generation":turn.generation,
            "exitCode":turn.exit_code,"exitSignal":turn.exit_signal,"cancelled":turn.cancelled,
            "cancelOutcome":turn.cancel_outcome,"pgid":turn.pgid,
            "heartbeatAt":heartbeat,"outputBytes":output_bytes,"events":summary.events,"completed":summary.completed,
            "lastMessage":summary.last_message,
            "note":"A heartbeat or exit is liveness, not validation or delivery."});
        if let Some(moving) = docker_move(turn, self.generation) {
            result["dockerMove"] = json!(moving);
        }
        if let Some(reason) = &turn.memory_stop {
            result["memoryStop"] = json!(reason);
        }
        if state == "failed" {
            // A later command's kill cannot explain this turn's exit.
            let out_of_memory = turn.memory_stop.is_some();
            result["lastError"] = json!(failure_reason(
                summary.last_error,
                turn.exit_code,
                turn.exit_signal,
                out_of_memory
            ));
        }
        Ok(result)
    }

    /// The result of a start or steer after waiting for its turn: the session's state
    /// when it stops or `wait` ends, so a short turn costs the caller one call, not two.
    /// With no wait, or a launch that is not running, the result is returned as it is.
    pub async fn waited(&self, started: Value, wait: std::time::Duration) -> anyhow::Result<Value> {
        let attempt = started["attemptId"].as_str().map(str::to_owned);
        match attempt {
            Some(attempt) if !wait.is_zero() && started["state"] == "running" => {
                let mut settled = self.inspect_waiting(&attempt, wait).await?;
                // Keep what only the launch reports.
                if let Some(replayed) = started.get("replayed") {
                    settled["replayed"] = replayed.clone();
                }
                Ok(settled)
            }
            _ => Ok(started),
        }
    }

    /// Wait while the session runs, checking its process every second, then inspect
    /// once: when it stops or `wait` ends.
    pub async fn inspect_waiting(
        &self,
        attempt_id: &str,
        wait: std::time::Duration,
    ) -> anyhow::Result<Value> {
        let deadline = tokio::time::Instant::now() + wait;
        // The exit watcher records the status just after the process is reaped;
        // until then the turn reads as exited_unobserved. Give it a few ticks.
        let mut unobserved = 0;
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline || !self.attempt_running(attempt_id)? {
                let result = self.inspect(attempt_id)?;
                unobserved += 1;
                if now >= deadline || result["state"] != "exited_unobserved" || unobserved > 3 {
                    return Ok(result);
                }
            }
            tokio::time::sleep((deadline - now).min(std::time::Duration::from_secs(1))).await;
        }
    }
}

#[derive(Default)]
struct Summary {
    session: Option<String>,
    events: usize,
    completed: bool,
    error: bool,
    last_message: Option<String>,
    /// What the session's process said about a failure: an error event's message, or
    /// the last lines it wrote that are not events (a crash prints those).
    last_error: Option<String>,
}

/// Why a failed turn stopped. A process ended by a signal says so first: what it
/// printed last is then only its last output, not the cause.
///
/// Foundry, 26 November 2026: the sandbox's memory limit killed rustc and then Codex
/// during a Studio test build (exit 137). The thread reported "Codex could not run:
/// ERROR codex_core::tools::router: error=write_stdin failed: Unknown process id", the
/// last log line Codex had printed, and moved off Codex.
fn failure_reason(
    said: Option<String>,
    exit_code: Option<i32>,
    exit_signal: Option<i32>,
    out_of_memory: bool,
) -> String {
    let signal = exit_signal.or(exit_code.filter(|code| *code > 128).map(|code| code - 128));
    if signal == Some(libc::SIGKILL) && out_of_memory {
        // What it printed last is unrelated to the kill, and misleads.
        return "The sandbox ran out of memory, and the system ended the session's \
                process. A build or test used more memory than the sandbox has: build \
                fewer jobs at a time (for example CARGO_BUILD_JOBS=1) or a narrower target."
            .to_owned();
    }
    let cause = signal.map(|signal| format!("The session's process was ended by signal {signal}."));
    match (cause, said) {
        (Some(cause), Some(said)) => format!("{cause} Its last output: {said}"),
        (Some(cause), None) => format!("{cause} It printed no error."),
        (None, Some(said)) => said,
        (None, None) => match exit_code {
            Some(code) => {
                format!("The session's process exited with code {code} and printed no error.")
            }
            None => "The session's process ended and printed no error.".to_owned(),
        },
    }
}

/// The workspace helper's exit code for a command it stopped because the command asked
/// for Docker (`kata-workspace run`). Other failures can exit 125 too: only a Docker
/// request the helper holds for the command makes it a move.
const DOCKER_MOVE_EXIT: i32 = 125;

/// Whether the workspace helper holds a Docker request for this helper-run command, by
/// `kata-workspace capability <id>`, which prints the request or `null`. Asked once, when
/// the turn's exit is recorded, because the request is gone once the move is done.
async fn docker_move_requested(command_id: Option<&str>) -> bool {
    let Some(command_id) = command_id else {
        return false;
    };
    let output = tokio::process::Command::new("/usr/local/bin/kata-workspace")
        .args(["capability", command_id])
        .stdin(std::process::Stdio::null())
        .output()
        .await;
    match output {
        Ok(output) if output.status.success() => docker_request_names(&output.stdout, command_id),
        Ok(output) => {
            tracing::warn!(
                status = %output.status,
                stderr = %String::from_utf8_lossy(&output.stderr),
                "The workspace helper did not say whether a Docker move is pending"
            );
            false
        }
        Err(error) => {
            tracing::warn!(error = %error, "The workspace helper could not be asked about a Docker move");
            false
        }
    }
}

/// Whether the helper's `capability` answer is a Docker request for `command_id`.
fn docker_request_names(answer: &[u8], command_id: &str) -> bool {
    serde_json::from_slice::<Option<Value>>(answer)
        .ok()
        .flatten()
        .is_some_and(|request| {
            request["version"] == 1
                && request["capability"] == "docker"
                && request["command_id"] == command_id
        })
}

/// `pending` while the turn's own sandbox generation still runs, so the move is still to
/// come; `moved` once a later generation reads it, so the session can continue there.
fn docker_move(turn: &Turn, generation: u64) -> Option<&'static str> {
    let moving = if turn.generation == generation {
        "pending"
    } else {
        "moved"
    };
    (turn.docker_move && turn.exit_code == Some(DOCKER_MOVE_EXIT)).then_some(moving)
}

/// Characters of a failure's own words returned to the minion.
const ERROR_CHARS: usize = 600;

fn tail(text: &str, limit: usize) -> String {
    let characters: Vec<char> = text.chars().collect();
    characters[characters.len().saturating_sub(limit)..]
        .iter()
        .collect()
}

/// Characters of a session's final message kept from its start and from its end.
const REPORT_PART: usize = 2000;

/// A session's final message for the minion: whole when it fits, otherwise its start and
/// its end. A report opens with what was found and changed and closes with the commit and
/// the commands run, and the minion needs both.
///
/// Foundry, 11 November 2026: only the last 1,500 characters were kept, so a report
/// arrived starting mid-sentence without its cause, changed files or commit, and the
/// minion read them back with `git log` and `git diff` in its own shell.
fn report(message: &str) -> String {
    let characters: Vec<char> = message.chars().collect();
    if characters.len() <= REPORT_PART * 2 {
        return message.to_owned();
    }
    let omitted = characters.len() - REPORT_PART * 2;
    let part = |part: &[char]| part.iter().collect::<String>();
    format!(
        "{}\n[{omitted} characters left out]\n{}",
        part(&characters[..REPORT_PART]),
        part(&characters[characters.len() - REPORT_PART..])
    )
}

/// Bounded projection of harness stream events; raw output stays in the sandbox.
fn summarize(path: &Path) -> anyhow::Result<Summary> {
    let mut summary = Summary::default();
    let Ok(file) = std::fs::File::open(path) else {
        return Ok(summary);
    };
    use std::io::{BufRead, Read};
    let mut plain: std::collections::VecDeque<String> = Default::default();
    let mut said = None;
    for line in std::io::BufReader::new(file.take(OUTPUT_LIMIT)).lines() {
        let line = line?;
        let Ok(event) = serde_json::from_str::<Value>(&line) else {
            // Not an event: what the process itself printed, a crash message for example.
            if !line.trim().is_empty() {
                if plain.len() == 5 {
                    plain.pop_front();
                }
                plain.push_back(tail(line.trim_end(), ERROR_CHARS));
            }
            continue;
        };
        summary.events += 1;
        let text = |v: &Value| v.as_str().map(report);
        match event["type"].as_str() {
            Some("system") if event["subtype"] == "init" => {
                summary.session = event["session_id"].as_str().map(Into::into)
            }
            Some("result") => {
                if summary.session.is_none() {
                    summary.session = event["session_id"].as_str().map(Into::into);
                }
                summary.completed = true;
                summary.error = event["is_error"] == true;
                // A failed result says why: the built-in coding session writes a sentence
                // for the person there.
                if summary.error {
                    said = event["result"]
                        .as_str()
                        .filter(|text| !text.trim().is_empty())
                        .map(|text| tail(text, ERROR_CHARS))
                        .or(said);
                }
                summary.last_message = text(&event["result"]).or(summary.last_message);
            }
            Some("thread.started") => summary.session = event["thread_id"].as_str().map(Into::into),
            Some("item.completed") if event["item"]["type"] == "agent_message" => {
                summary.last_message = text(&event["item"]["text"])
            }
            // Codex reports a dropped stream as `error` events while it reconnects, and
            // a turn that then completes recovered from them.
            //
            // Foundry, 12 November 2026: Codex lost its websocket mid-turn, wrote
            // "Reconnecting... 5/5", fell back to HTTPS and finished each turn with a
            // report that it was blocked on a dependency. Each turn read as failed, so
            // the report was never read and the thread told its members three harnesses
            // could not connect.
            Some("turn.completed") => {
                summary.completed = true;
                summary.error = false;
                said = None;
            }
            Some("turn.failed" | "error") => {
                summary.error = true;
                said = [
                    &event["message"],
                    &event["error"]["message"],
                    &event["error"],
                ]
                .into_iter()
                .find_map(|value| value.as_str())
                .map(|message| tail(message, ERROR_CHARS))
                .or(said);
            }
            _ => {}
        }
    }
    // What the process printed outside its events explains a turn that did not complete.
    summary.last_error = said.or_else(|| {
        (!summary.completed && !plain.is_empty())
            .then(|| tail(&Vec::from(plain).join("\n"), ERROR_CHARS))
    });
    Ok(summary)
}

/// Installs lightweight local lesson-trigger hooks for Claude Code and Codex inside a delivery
/// sandbox when `/sandbox/knowledge/lesson-index.json` is present. Purely additive and silent
/// on failure so older Studios or missing indexes never block a coding session.
fn lesson_hooks_available() -> bool {
    Path::new("/sandbox/knowledge/lesson-index.json").exists()
}

fn install_lesson_hooks(harness: Harness, home: &Path, codex_home: &Path) {
    if !lesson_hooks_available() {
        return;
    }
    let pre_cmd = "/usr/local/bin/system-agent knowledge match-hook --phase pre";
    let post_cmd = "/usr/local/bin/system-agent knowledge match-hook --phase post";
    match harness {
        Harness::Claude => {
            let dir = home.join(".claude");
            let path = dir.join("settings.json");
            let _ = std::fs::create_dir_all(&dir);
            let mut root: Value = std::fs::read_to_string(&path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_else(|| json!({}));
            if let Some(obj) = root.as_object_mut() {
                obj.entry("hooks").or_insert_with(|| {
                    json!({
                        "PreToolUse": [{
                            "matcher": "^(Bash|Edit|Write|MultiEdit|NotebookEdit)$",
                            "hooks": [{"type": "command", "command": pre_cmd, "timeout": 5}]
                        }],
                        "PostToolUse": [{
                            "matcher": "^Bash$",
                            "hooks": [{"type": "command", "command": post_cmd, "timeout": 5}]
                        }],
                        // Claude Code reports a failing command here, not to PostToolUse.
                        "PostToolUseFailure": [{
                            "matcher": "^Bash$",
                            "hooks": [{"type": "command", "command": post_cmd, "timeout": 5}]
                        }]
                    })
                });
                if let Ok(text) = serde_json::to_string_pretty(&root) {
                    let _ = std::fs::write(&path, text);
                }
            }
        }
        Harness::Codex => {
            let _ = std::fs::create_dir_all(codex_home);
            let path = codex_home.join("hooks.json");
            if !path.exists() {
                let doc = json!({
                    "hooks": {
                        "PreToolUse": [{
                            "matcher": "^(Bash|apply_patch|Edit|Write)$",
                            "hooks": [{"type": "command", "command": pre_cmd, "timeout": 5}]
                        }],
                        "PostToolUse": [{
                            "matcher": "^Bash$",
                            "hooks": [{"type": "command", "command": post_cmd, "timeout": 5}]
                        }]
                    }
                });
                if let Ok(text) = serde_json::to_string_pretty(&doc) {
                    let _ = std::fs::write(&path, text);
                }
            }
        }
        Harness::Cursor | Harness::Native => {}
    }
}

/// What a built-in coding session needs from the supervisor's environment (`vars`, normally
/// `std::env::vars()`) to reserve and send hosted model calls through the sandbox relay, and
/// nothing else ([`crate::native_coding::SESSION_ONLY`]). Its shell commands never get these.
/// The member's subscription credentials a harness's process gets, read with `snapshot`.
/// The built-in session uses none, so it gets none.
fn subscription_env(
    harness: Harness,
    snapshot: impl Fn(&str) -> anyhow::Result<Option<String>>,
) -> anyhow::Result<Vec<(String, String)>> {
    if harness == Harness::Native {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    for key in [
        "CLAUDE_CODE_OAUTH_TOKEN",
        "SYSTEM_CODEX_ACCESS_TOKEN",
        "CODEX_ACCOUNT_ID",
        "CURSOR_AUTH_TOKEN",
    ] {
        if let Some(value) = snapshot(key)? {
            found.push((key.to_owned(), value));
        }
    }
    Ok(found)
}

/// The credential reference a built-in coding session needs for its `model`, read with
/// `snapshot` (the refreshed provider environment): an OpenShell placeholder, never the key
/// itself. The relay route needs none: the broker holds the key.
fn session_key(
    model: Option<&Value>,
    snapshot: impl Fn(&str) -> anyhow::Result<Option<String>>,
) -> anyhow::Result<Vec<(String, String)>> {
    let Some(key) = model
        .and_then(|model| model["provider"].as_str())
        .and_then(crate::model_selection::coding_key)
    else {
        return Ok(Vec::new());
    };
    Ok(snapshot(key)?
        .filter(|reference| !reference.is_empty())
        .map(|reference| (key.to_owned(), reference))
        .into_iter()
        .collect())
}

/// The thread's model and web search setting, for the subscriptions' sessions: the Settings
/// choice Studio's `model.selection` returns, else the packaged model this agent runs on.
async fn delivery_model(client: &StudioClient) -> anyhow::Result<Value> {
    let packaged = crate::coding_model::packaged()?;
    let answer = client
        .execute(
            "model.selection",
            json!({"role":"delivery","model":packaged.clone(),"webSearchCapable":true,"endpointCapable":true}),
        )
        .await
        .context("The thread's model could not be read")?;
    let mut selected = match &answer["selection"] {
        Value::Null => packaged,
        selection => selection.clone(),
    };
    selected["webSearch"] = json!(answer["webSearch"] == true);
    Ok(selected)
}

fn native_route() -> crate::native_coding::Route {
    crate::native_coding::route(|key| std::env::var(key).ok())
}

fn native_env(vars: impl IntoIterator<Item = (String, String)>) -> Vec<(String, String)> {
    let session: Vec<(String, String)> = vars
        .into_iter()
        .filter(|(key, _)| crate::native_coding::SESSION_ONLY.contains(&key.as_str()))
        .collect();
    let relay = session
        .iter()
        .any(|(key, value)| key == "SYSTEM_AGENT_MODEL_BROKER_RELAY" && value == "1");
    session
        .into_iter()
        .filter(|(key, _)| relay || !crate::native_coding::RELAY_ONLY.contains(&key.as_str()))
        .collect()
}

/// Live processes are normally reported about once a minute, independently of
/// captures; reports or inspections that take longer slow that cadence.
const CAPTURE_TICK_SECS: u64 = 10;

/// Cheap local evidence, so a throttled heartbeat need not parse harness output.
#[derive(PartialEq, Eq)]
struct Observation {
    turn: u32,
    record: Turn,
    running: bool,
    output_modified: Option<std::time::SystemTime>,
    output_len: Option<u64>,
}

#[derive(Default)]
struct CaptureWatcher {
    accepted: std::collections::HashMap<String, (Observation, String, tokio::time::Instant)>,
    observed: std::collections::HashMap<String, (u32, String)>,
}

impl CaptureWatcher {
    /// Failed callbacks do not update the accepted-report cache. Retry from freshly
    /// read metadata, never by replaying a cached running receipt.
    async fn report<F, Fut>(
        &mut self,
        supervisor: &Supervisor,
        at: tokio::time::Instant,
        mut record: F,
    ) -> anyhow::Result<(bool, bool)>
    where
        F: FnMut(Value) -> Fut,
        Fut: Future<Output = anyhow::Result<()>>,
    {
        let mut running = false;
        let mut settled = false;
        for id in supervisor.attempts()? {
            // The attempt is published before its turn. An incomplete launch or
            // a damaged old attempt must not hide other sessions on every tick.
            let read = || -> anyhow::Result<_> {
                let attempt = supervisor.attempt(&id)?;
                ensure!(attempt.attempt_id == id, "Coding attempt identity changed");
                let turn = supervisor.read::<Turn>(&supervisor.turn_path(&id, attempt.turns))?;
                Ok((attempt, turn))
            };
            let (attempt, turn) = match read() {
                Ok((attempt, Some(turn))) => (attempt, turn),
                Ok((_, None)) => continue,
                Err(error) => {
                    tracing::warn!(%error, attempt = %id, "coding observation could not be read");
                    continue;
                }
            };
            let live = supervisor.alive(&turn);
            running |= live;
            let output = std::fs::metadata(supervisor.output_path(&id, attempt.turns)).ok();
            let observation = Observation {
                turn: attempt.turns,
                record: turn,
                running: live,
                output_modified: output.as_ref().and_then(|m| m.modified().ok()),
                output_len: output.map(|m| m.len()),
            };
            let accepted = self.accepted.get(&id);
            let changed = accepted.is_none_or(|(prior, _, _)| {
                prior.turn != observation.turn
                    || prior.record != observation.record
                    || prior.running != live
            });
            let due = if live {
                changed
                    || accepted.is_none_or(|(_, _, reported)| {
                        at.duration_since(*reported).as_secs()
                            >= crate::code_checkpoint::RUNNING_INTERVAL_SECS
                    })
            } else {
                accepted.is_none_or(|(prior, _, _)| prior != &observation)
            };
            if !due {
                continue;
            }
            let result = match supervisor.snapshot(&attempt, &observation.record, false) {
                Ok(result) => result,
                Err(error) => {
                    tracing::warn!(error = %format!("{error:#}"), attempt = %id, "coding observation could not be inspected");
                    continue;
                }
            };
            let state = result["state"].as_str().context("coding state")?.to_owned();
            // Settled captures follow local transitions, not callback acceptance:
            // a dropped terminal report must not refresh checkpoints forever.
            if self.observed.get(&id).is_none_or(|(turn, prior_state)| {
                *turn != observation.turn || prior_state != &state
            }) {
                settled |= !live;
                self.observed
                    .insert(id.clone(), (observation.turn, state.clone()));
            }
            // Late output or metadata changes are not renewed evidence of work
            // when the accepted non-live turn/state remains unchanged.
            if !live
                && let Some((prior, prior_state, reported)) = accepted
                && prior.turn == observation.turn
                && prior_state == &state
            {
                let reported = *reported;
                self.accepted.insert(id, (observation, state, reported));
                continue;
            }
            let within = std::time::Duration::from_secs(CAPTURE_TICK_SECS);
            match tokio::time::timeout(within, record(result))
                .await
                .context("Studio did not answer the coding report within one tick")
                .and_then(|sent| sent)
            {
                Ok(()) => {
                    self.accepted.insert(id, (observation, state, at));
                }
                Err(error) => {
                    tracing::warn!(error = %format!("{error:#}"), attempt = %id, "coding observation was not reported");
                }
            }
        }
        Ok((running, settled))
    }
}

#[derive(Default)]
struct CaptureSchedule {
    task: Option<tokio::task::JoinHandle<anyhow::Result<Value>>>,
    settled_pending: bool,
}

impl CaptureSchedule {
    async fn update(
        &mut self,
        running: bool,
        settled: bool,
        start: impl FnOnce(bool) -> tokio::task::JoinHandle<anyhow::Result<Value>>,
    ) {
        self.settled_pending |= settled;
        if self.task.as_ref().is_some_and(|task| task.is_finished()) {
            match self.task.take().expect("finished capture").await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    tracing::warn!(error = %format!("{error:#}"), "periodic code checkpoint failed")
                }
                Err(error) => {
                    tracing::warn!(error = %error, "periodic code checkpoint task failed")
                }
            }
        }
        if self.task.is_none() && (running || self.settled_pending) {
            let settled = std::mem::take(&mut self.settled_pending);
            self.task = Some(start(settled));
        }
    }
}

/// Observe process liveness on the existing capture tick. One in-flight capture
/// cannot delay heartbeats; a stop during capture retains its settled-save intent.
fn watch_captures(client: &StudioClient) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let client = client.clone();
        tokio::spawn(async move {
            let mut watcher = CaptureWatcher::default();
            let mut captures = CaptureSchedule::default();
            let mut knowledge: Option<tokio::task::JoinHandle<()>> = None;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(CAPTURE_TICK_SECS)).await;
                let supervisor = match Supervisor::in_sandbox() {
                    Ok(supervisor) => supervisor,
                    Err(error) => {
                        tracing::warn!(error = %format!("{error:#}"), "coding capture watcher cannot read sessions");
                        continue;
                    }
                };
                let generation = supervisor.generation;
                // One scan owns the fetch log offsets. A slow batch must neither hold
                // up coding reports nor start another scan at the same offsets.
                if knowledge.as_ref().is_none_or(|task| task.is_finished()) {
                    let root = supervisor.root.clone();
                    knowledge = Some(tokio::spawn(async move {
                        if let Ok(Some(scope)) = crate::minion::session()
                            && let Ok(runtime) = StudioClient::from_minion_session(&scope)
                        {
                            crate::knowledge_use::report(&runtime, &root, generation).await;
                        }
                    }));
                }
                let observed = watcher
                    .report(&supervisor, tokio::time::Instant::now(), |result| {
                        let client = &client;
                        async move { record(client, generation, None, &result).await }
                    })
                    .await;
                let (running, settled) = match observed {
                    Ok(observed) => observed,
                    Err(error) => {
                        tracing::warn!(error = %format!("{error:#}"), "coding capture watcher cannot read sessions");
                        continue;
                    }
                };
                captures
                    .update(running, settled, |settled| {
                        let client = client.clone();
                        tokio::spawn(async move {
                            crate::code_checkpoint::save(&client, settled).await
                        })
                    })
                    .await;
            }
        });
    });
}

/// Record an attempt's observable state in System.
async fn record(
    client: &StudioClient,
    generation: u64,
    operation: Option<String>,
    result: &Value,
) -> anyhow::Result<()> {
    client
        .execute("team.coding", coding_report(generation, operation, result))
        .await?;
    Ok(())
}

/// The `team.coding` body for an inspected attempt. System counts a report as progress
/// when its turn, state, generation or `outputBytes` changed, and always when it has no
/// `outputBytes`, as every Cursor report does (`team_work/minion.rs`).
fn coding_report(generation: u64, operation: Option<String>, result: &Value) -> Value {
    json!({"operationId":operation,"attemptId":result["attemptId"],
        "harness":result["harness"],"nativeSessionId":result["nativeSessionId"],"turn":result["turn"],
        "state":result["state"],"generation":generation,"exitCode":result["exitCode"],
        "cancelled":result["cancelled"],"outputBytes":result["outputBytes"]})
}

/// A start, steer or cancel had its effect on `attempt_id`, and what followed failed:
/// inspecting or waiting on the turn, System recording it, or an uncertain launch. Only
/// the same operation ID may follow it, never other work in its place: a replay reports
/// the same turn and launches nothing. Holds the failure, because a tool error shows the
/// model only the outermost message.
#[derive(Debug)]
pub(crate) struct Applied {
    pub(crate) attempt_id: String,
    pub(crate) failure: String,
}

impl std::fmt::Display for Applied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "The coding session took this request, but what followed failed: {}. Never start \
             other work in its place: repeat this operation ID, or inspect attempt {}",
            self.failure, self.attempt_id
        )
    }
}

/// Marks `error` as following an effect on `attempt_id`, once.
fn applied(attempt_id: &str, error: anyhow::Error) -> anyhow::Error {
    if error.is::<Applied>() {
        return error;
    }
    let failure = format!("{error:#}");
    error.context(Applied {
        attempt_id: attempt_id.to_owned(),
        failure,
    })
}

/// Best-effort activity after launch; missing metadata must not fail the session.
async fn record_started_activity(
    client: &StudioClient,
    input: &Input,
    started: &Value,
    model: Option<&Value>,
) {
    // Use the model passed to the process, not the supervising Delivery agent's
    // selection on hosted routes. The same attempt always writes the same entry.
    if let Input::Start { harness, .. } = input
        && started["state"] != "uncertain_launch"
        && let Some(attempt_id) = started["attemptId"].as_str()
    {
        let name = match harness {
            Harness::Claude => "Claude Code".to_owned(),
            Harness::Codex => "Codex".to_owned(),
            Harness::Cursor => "Cursor".to_owned(),
            Harness::Native => model
                .and_then(|model| model["modelId"].as_str())
                .map_or_else(
                    || "Built-in coding session".to_owned(),
                    |model| format!("Built-in coding session ({model})"),
                ),
        };
        if let Err(error) = client
            .execute(
                "team.comment",
                json!({
                    "operationId": format!("coding-agent:{attempt_id}"),
                    "body": format!("Coding session started: {name}.")
                }),
            )
            .await
        {
            tracing::warn!(%error, "the coding session's activity could not be recorded");
        }
    }
}

/// Tool entry: execute, then record the attempt's observable state in System.
pub async fn execute(client: StudioClient, input: Input) -> anyhow::Result<Value> {
    let mut supervisor = Supervisor {
        scope: Some(client.broker_scope()),
        ..Supervisor::in_sandbox()?
    };
    // Read on start and steer: built-in coding's own model, or the installation's search
    // choice for a subscription. Inspect and cancel need no model setup.
    let harness = match &input {
        Input::Start { harness, .. } => Some(*harness),
        Input::Steer { attempt_id, .. } => Some(supervisor.attempt(attempt_id)?.harness),
        Input::Cancel { .. } | Input::Inspect { .. } => None,
    };
    supervisor.model = match harness {
        Some(Harness::Native) => Some(crate::coding_model::read(&client, native_route()).await?),
        Some(_) => Some(delivery_model(&client).await?),
        None => None,
    };
    watch_captures(&client);
    let (operation, started, wait) = match &input {
        Input::Start {
            operation_id,
            harness,
            prompt,
            wait_seconds,
        } => (
            Some(operation_id.clone()),
            supervisor.start(operation_id, *harness, prompt).await?,
            inspect_wait(*wait_seconds),
        ),
        Input::Steer {
            operation_id,
            attempt_id,
            message,
            wait_seconds,
        } => (
            Some(operation_id.clone()),
            supervisor.steer(operation_id, attempt_id, message).await?,
            inspect_wait(*wait_seconds),
        ),
        Input::Cancel {
            operation_id,
            attempt_id,
        } => (
            Some(operation_id.clone()),
            supervisor.cancel(operation_id, attempt_id).await?,
            std::time::Duration::ZERO,
        ),
        Input::Inspect {
            attempt_id,
            wait_seconds,
        } => (
            None,
            supervisor
                .inspect_waiting(attempt_id, inspect_wait(*wait_seconds))
                .await?,
            std::time::Duration::ZERO,
        ),
    };
    record_started_activity(&client, &input, &started, supervisor.model.as_ref()).await;
    // Start, steer and cancel had their effect on this attempt; inspect has none.
    let effect = operation.is_some();
    let attempt = started["attemptId"].as_str().map(str::to_owned);
    let reported: anyhow::Result<Value> = async move {
        let mut result = supervisor.waited(started, wait).await?;
        record(&client, supervisor.generation, operation, &result).await?;
        // Code leaves the sandbox after every supervised step, so a replacement
        // continues from here. A failed checkpoint is reported, never fatal.
        let settled = result["state"] != "running";
        result["codeCheckpoint"] = crate::code_checkpoint::save(&client, settled)
            .await
            .unwrap_or_else(|error| json!({"saved":false,"error":format!("{error:#}")}));
        if effect && result["state"] == "uncertain_launch" {
            bail!(
                "Coding launch outcome is uncertain; inspect attempt {} instead of starting new work",
                result["attemptId"]
            );
        }
        Ok(result)
    }
    .await;
    match attempt {
        Some(attempt) if effect => reported.map_err(|error| applied(&attempt, error)),
        _ => reported,
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn activity_without_an_attempt_id_never_fails_a_launched_session() {
        use super::{Harness, Input, record_started_activity};
        use crate::client::StudioClient;
        use serde_json::json;
        let server = wiremock::MockServer::start().await;
        let _env = crate::budgets::smoke::StudioEnvironment::start(&server.uri()).await;
        let client = StudioClient::for_tests_at(&server.uri());
        let input = Input::Start {
            operation_id: "start-1".into(),
            harness: Harness::Claude,
            prompt: "Fix the tabs.".into(),
            wait_seconds: None,
        };
        for started in [
            json!({"state":"running"}),
            json!({"state":"running","attemptId":null}),
        ] {
            record_started_activity(&client, &input, &started, None).await;
        }
        assert!(server.received_requests().await.unwrap().is_empty());

        // A rejected comment is equally non-fatal after a confirmed launch.
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(wiremock::ResponseTemplate::new(400))
            .expect(1)
            .mount(&server)
            .await;
        record_started_activity(
            &client,
            &input,
            &json!({"state":"running","attemptId":"att-1"}),
            None,
        )
        .await;
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert!(String::from_utf8_lossy(&requests[0].body).contains("coding-agent:att-1"));
    }

    #[test]
    fn a_failed_turn_reports_what_its_process_said() {
        use super::summarize;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("turn.jsonl");
        // A crash prints lines that are not events after the last event.
        std::fs::write(
            &path,
            "{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s\"}\n{\"type\":\"assistant\"}\n\nFATAL ERROR: Reached heap limit\nAborted (core dumped)\n",
        )
        .unwrap();
        let summary = summarize(&path).unwrap();
        assert_eq!(summary.events, 2);
        assert_eq!(
            summary.last_error.as_deref(),
            Some("FATAL ERROR: Reached heap limit\nAborted (core dumped)")
        );
        // An error event's own message is preferred to other output.
        std::fs::write(
            &path,
            "stray line\n{\"type\":\"error\",\"message\":\"rate limited\"}\n",
        )
        .unwrap();
        let summary = summarize(&path).unwrap();
        assert!(summary.error);
        assert_eq!(summary.last_error.as_deref(), Some("rate limited"));
        // A process that printed nothing gives no words to pass on.
        std::fs::write(&path, "{\"type\":\"assistant\"}\n").unwrap();
        assert_eq!(summarize(&path).unwrap().last_error, None);
    }
    #[test]
    fn a_killed_turn_says_it_was_killed_before_what_it_printed() {
        use super::failure_reason;
        let logged =
            || Some("ERROR codex_core::tools::router: error=write_stdin failed".to_owned());
        // Foundry: the memory limit killed Codex; its last log line is not the cause.
        let reason = failure_reason(logged(), Some(137), None, true);
        assert!(
            reason.starts_with("The sandbox ran out of memory"),
            "{reason}"
        );
        assert!(!reason.contains("write_stdin"), "{reason}");
        assert_eq!(
            failure_reason(logged(), Some(137), None, false),
            "The session's process was ended by signal 9. Its last output: \
             ERROR codex_core::tools::router: error=write_stdin failed"
        );
        assert_eq!(
            failure_reason(None, None, Some(9), false),
            "The session's process was ended by signal 9. It printed no error."
        );
        // A process that exited on its own is explained by what it said.
        assert_eq!(
            failure_reason(logged(), Some(1), None, true),
            logged().unwrap()
        );
        assert_eq!(
            failure_reason(None, Some(1), None, false),
            "The session's process exited with code 1 and printed no error."
        );
    }

    #[test]
    fn a_turn_ended_by_a_signal_failed() {
        use super::{Attempt, Harness, Supervisor, Turn};
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        let s = Supervisor::at(&dir.path().join("coding"), &app, 1);
        let attempt = Attempt {
            attempt_id: "att-killed".into(),
            harness: Harness::Codex,
            native_session_id: None,
            turns: 1,
        };
        s.write(&s.attempt_dir("att-killed").join("attempt.json"), &attempt)
            .unwrap();
        // Launched directly, a killed process has a signal and no exit code.
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        s.write(
            &s.turn_path("att-killed", 1),
            &Turn {
                pid: Some(pid),
                generation: 1,
                exit_signal: Some(9),
                ..Default::default()
            },
        )
        .unwrap();
        let seen = s.inspect("att-killed").unwrap();
        assert_eq!(seen["state"], "failed");
        assert!(
            seen["lastError"]
                .as_str()
                .is_some_and(|error| error.contains("signal 9")),
            "{seen}"
        );
        // After a sleep the next generation still sees that failure, but not in a session
        // the sandbox's own stop ended, which resumes.
        let woken = Supervisor::at(&dir.path().join("coding"), &app, 2);
        assert_eq!(woken.inspect("att-killed").unwrap()["state"], "failed");
        s.write(
            &s.turn_path("att-killed", 1),
            &Turn {
                pid: Some(pid),
                generation: 1,
                exit_signal: Some(libc::SIGTERM),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(woken.inspect("att-killed").unwrap()["state"], "interrupted");
    }

    /// A turn the workspace helper stopped for a Docker request, inspected by the
    /// supervisor of sandbox generation `generation`.
    fn inspect_exit_125(docker_move: bool, generation: u64) -> serde_json::Value {
        use super::{Attempt, Harness, Supervisor, Turn};
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        let root = dir.path().join("coding");
        let first = Supervisor::at(&root, &app, 1);
        let attempt = Attempt {
            attempt_id: "att-docker".into(),
            harness: Harness::Claude,
            native_session_id: None,
            turns: 1,
        };
        first
            .write(
                &first.attempt_dir("att-docker").join("attempt.json"),
                &attempt,
            )
            .unwrap();
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        first
            .write(
                &first.turn_path("att-docker", 1),
                &Turn {
                    helper_command_id: Some("6f1c2d4e-0000-4000-8000-000000000125".into()),
                    pid: Some(pid),
                    generation: 1,
                    exit_code: Some(125),
                    docker_move,
                    ..Default::default()
                },
            )
            .unwrap();
        Supervisor::at(&root, &app, generation)
            .inspect("att-docker")
            .unwrap()
    }

    #[test]
    fn a_turn_stopped_for_a_docker_move_says_the_move_is_pending_then_done() {
        let pending = inspect_exit_125(true, 1);
        // Studio's coding states stay as they are: the move is a field of its own.
        assert_eq!(pending["state"], "failed");
        assert_eq!(pending["dockerMove"], "pending");
        let moved = inspect_exit_125(true, 2);
        assert_eq!(moved["dockerMove"], "moved");
    }

    #[test]
    fn an_exit_125_without_a_docker_request_is_a_plain_failure() {
        let seen = inspect_exit_125(false, 1);
        assert_eq!(seen["state"], "failed");
        assert!(seen.get("dockerMove").is_none(), "{seen}");
        assert!(
            seen["lastError"]
                .as_str()
                .is_some_and(|error| error.contains("code 125")),
            "{seen}"
        );
    }

    #[test]
    fn only_the_helpers_docker_request_for_the_same_command_is_a_move() {
        use super::docker_request_names;
        let id = "6f1c2d4e-0000-4000-8000-000000000125";
        let request = format!(r#"{{"version":1,"capability":"docker","command_id":"{id}"}}"#);
        assert!(docker_request_names(request.as_bytes(), id));
        assert!(!docker_request_names(b"null", id));
        assert!(!docker_request_names(b"", id));
        assert!(!docker_request_names(
            request.as_bytes(),
            "0a1b2c3d-0000-4000-8000-000000000000"
        ));
        assert!(!docker_request_names(
            request.replace("docker", "gpu").as_bytes(),
            id
        ));
    }

    #[test]
    fn a_turn_that_completes_after_reconnecting_did_not_fail() {
        use super::summarize;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("turn.jsonl");
        let reconnecting = "{\"type\":\"error\",\"message\":\"Reconnecting... 5/5 (stream disconnected before completion: websocket closed by server before response.completed)\"}\n";
        let fell_back = "{\"type\":\"item.completed\",\"item\":{\"type\":\"error\",\"message\":\"Falling back from WebSockets to HTTPS transport.\"}}\n";
        let said = "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"Blocked by dependency access.\"}}\n";
        // What Codex wrote on Foundry: a notice outside its events, the reconnects, the
        // fallback, the work, and the end of the turn.
        std::fs::write(
            &path,
            format!(
                "Reading additional input from stdin...\n{{\"type\":\"thread.started\",\"thread_id\":\"t-1\"}}\n{reconnecting}{fell_back}{said}{{\"type\":\"turn.completed\"}}\n"
            ),
        )
        .unwrap();
        let summary = summarize(&path).unwrap();
        assert!(summary.completed && !summary.error);
        assert_eq!(summary.last_error, None);
        assert_eq!(
            summary.last_message.as_deref(),
            Some("Blocked by dependency access.")
        );
        // A turn that ends on the dropped stream did fail, and says so.
        std::fs::write(
            &path,
            format!("{reconnecting}{{\"type\":\"turn.failed\",\"error\":{{\"message\":\"stream disconnected before completion\"}}}}\n"),
        )
        .unwrap();
        let summary = summarize(&path).unwrap();
        assert!(summary.error && !summary.completed);
        assert_eq!(
            summary.last_error.as_deref(),
            Some("stream disconnected before completion")
        );
    }

    #[test]
    fn the_minions_tool_offers_only_inspect_and_cancel() {
        let schema = super::tool_schema();
        assert_eq!(
            schema["properties"]["action"]["enum"],
            serde_json::json!(["inspect", "cancel"])
        );
        for start_only in ["harness", "prompt", "message"] {
            assert!(schema["properties"][start_only].is_null(), "{start_only}");
        }
    }

    #[test]
    fn start_and_steer_accept_a_wait() {
        use super::Input;
        let start: Input = serde_json::from_value(serde_json::json!({"action":"start",
            "operation_id":"o","harness":"claude","prompt":"p","wait_seconds":120}))
        .unwrap();
        assert!(matches!(
            start,
            Input::Start {
                wait_seconds: Some(120),
                ..
            }
        ));
        let steer: Input = serde_json::from_value(
            serde_json::json!({"action":"steer","operation_id":"o","attempt_id":"a","message":"m"}),
        )
        .unwrap();
        assert!(matches!(
            steer,
            Input::Steer {
                wait_seconds: None,
                ..
            }
        ));
    }
    #[test]
    fn a_long_final_report_keeps_its_start_and_its_end() {
        use super::{REPORT_PART, report};
        let short = "Fixed the effect in ReleaseBuilds.tsx. Commit 38ac880c.";
        assert_eq!(report(short), short);
        let long = format!(
            "CAUSE {} {} COMMIT 38ac880c",
            "a".repeat(REPORT_PART),
            "é".repeat(REPORT_PART * 2)
        );
        let kept = report(&long);
        assert!(kept.starts_with("CAUSE aaa"), "{}", &kept[..40]);
        assert!(kept.ends_with("COMMIT 38ac880c"));
        let omitted = long.chars().count() - REPORT_PART * 2;
        assert!(kept.contains(&format!("[{omitted} characters left out]")));
        assert_eq!(
            kept.chars().count(),
            REPORT_PART * 2
                + format!("\n[{omitted} characters left out]\n")
                    .chars()
                    .count()
        );
    }
    #[test]
    fn capture_watcher_reuses_the_existing_capture_bound() {
        use super::CAPTURE_TICK_SECS;
        const {
            assert!(
                crate::code_checkpoint::RUNNING_INTERVAL_SECS + CAPTURE_TICK_SECS <= 70,
                "captures stay inside the bound"
            )
        };
    }

    fn persisted_attempt(s: &Supervisor, id: &str, number: u32, turn: Turn) {
        s.write(
            &s.attempt_dir(id).join("attempt.json"),
            &Attempt {
                attempt_id: id.into(),
                harness: Harness::Codex,
                native_session_id: Some(format!("session-{id}")),
                turns: number,
            },
        )
        .unwrap();
        s.write(&s.turn_path(id, number), &turn).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn capture_watcher_outlives_a_stuck_report_and_a_busy_launcher() {
        let dir = tempfile::tempdir().unwrap();
        let s = Supervisor::at(dir.path(), dir.path(), 3);
        let mut watcher = CaptureWatcher::default();
        let mut turn = Turn {
            generation: 3,
            pid: Some(std::process::id()),
            ..Default::default()
        };
        persisted_attempt(&s, "att-busy", 1, turn.clone());
        std::fs::create_dir(s.attempt_dir("att-incomplete")).unwrap();
        let _busy = s.lock().unwrap();
        let at = tokio::time::Instant::now();
        let tick = std::time::Duration::from_secs(CAPTURE_TICK_SECS);
        let observed = watcher
            .report(&s, at, |_| std::future::pending())
            .await
            .unwrap();
        assert_eq!(observed, (true, false));
        assert!(at.elapsed() < tick * 2);
        assert!(watcher.accepted.is_empty());

        turn.exit_signal = Some(libc::SIGKILL);
        persisted_attempt(&s, "att-busy", 1, turn);
        let observed = watcher
            .report(&s, at + tick, |result| {
                assert_eq!(result["state"], "failed");
                std::future::ready(Ok(()))
            })
            .await
            .unwrap();
        assert_eq!(observed, (false, true));
        assert_eq!(watcher.accepted["att-busy"].1, "failed");
    }

    #[tokio::test]
    async fn capture_watcher_retries_a_dropped_terminal_callback_until_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let s = Supervisor::at(&dir.path().join("coding"), &dir.path().join("no-repos"), 3);
        let mut watcher = CaptureWatcher::default();
        let at = tokio::time::Instant::now();
        persisted_attempt(
            &s,
            "att-retry",
            1,
            Turn {
                generation: 3,
                pid: Some(std::process::id()),
                ..Default::default()
            },
        );
        watcher
            .report(&s, at, |_| std::future::ready(Ok(())))
            .await
            .unwrap();
        persisted_attempt(
            &s,
            "att-retry",
            1,
            Turn {
                generation: 3,
                pid: Some(std::process::id()),
                exit_code: Some(1),
                ..Default::default()
            },
        );
        let mut reports = Vec::new();
        let observed = watcher
            .report(&s, at, |result| {
                reports.push(result);
                std::future::ready(Err(anyhow::anyhow!("dropped callback")))
            })
            .await
            .unwrap();
        assert_eq!(observed, (false, true));
        assert_eq!(reports[0]["state"], "failed");
        watcher
            .report(&s, at, |result| {
                reports.push(result);
                std::future::ready(Ok(()))
            })
            .await
            .unwrap();
        assert_eq!(reports.len(), 2, "failed callback must remain pending");
        assert_eq!(reports[1]["state"], "failed");
        watcher
            .report(&s, at, |_| async {
                panic!("accepted terminal state was resent")
            })
            .await
            .unwrap();
    }

    async fn wait_for_capture(captures: &CaptureSchedule) {
        while !captures.task.as_ref().unwrap().is_finished() {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn capture_watcher_reports_through_failed_and_hung_captures_then_saves_settled() {
        let dir = tempfile::tempdir().unwrap();
        let s = Supervisor::at(&dir.path().join("coding"), &dir.path().join("no-repos"), 3);
        persisted_attempt(
            &s,
            "att-capture",
            1,
            Turn {
                generation: 3,
                pid: Some(std::process::id()),
                ..Default::default()
            },
        );
        let mut watcher = CaptureWatcher::default();
        let mut captures = CaptureSchedule::default();
        let at = tokio::time::Instant::now();
        let mut reports = 0;
        let (running, settled) = watcher
            .report(&s, at, |result| {
                reports += 1;
                assert_eq!(result["state"], "running");
                std::future::ready(Ok(()))
            })
            .await
            .unwrap();
        let mut starts = 0;
        captures
            .update(running, settled, |settled| {
                starts += 1;
                assert!(!settled);
                tokio::spawn(async { Err(anyhow::anyhow!("capture failed")) })
            })
            .await;
        wait_for_capture(&captures).await;

        let (release, gate) = tokio::sync::oneshot::channel::<()>();
        let mut gate = Some(gate);
        for interval in 1..=3 {
            let seconds = interval * crate::code_checkpoint::RUNNING_INTERVAL_SECS;
            let (running, settled) = watcher
                .report(&s, at + std::time::Duration::from_secs(seconds), |result| {
                    reports += 1;
                    assert_eq!(result["state"], "running");
                    std::future::ready(Ok(()))
                })
                .await
                .unwrap();
            assert_eq!((running, settled), (true, false));
            captures
                .update(running, settled, |settled| {
                    starts += 1;
                    assert!(!settled);
                    let gate = gate.take().expect("only one capture may be in flight");
                    tokio::spawn(async move {
                        gate.await.unwrap();
                        Err(anyhow::anyhow!("slow capture failed"))
                    })
                })
                .await;
        }
        assert_eq!(
            reports, 4,
            "failed or hung captures cannot delay heartbeats"
        );
        assert_eq!(starts, 2, "a hung capture must not launch another capture");

        persisted_attempt(
            &s,
            "att-capture",
            1,
            Turn {
                generation: 3,
                pid: Some(std::process::id()),
                exit_code: Some(1),
                ..Default::default()
            },
        );
        let stopped_at = at
            + std::time::Duration::from_secs(
                3 * crate::code_checkpoint::RUNNING_INTERVAL_SECS + CAPTURE_TICK_SECS,
            );
        let (running, settled) = watcher
            .report(&s, stopped_at, |result| {
                assert_eq!(result["state"], "failed");
                std::future::ready(Ok(()))
            })
            .await
            .unwrap();
        assert_eq!((running, settled), (false, true));
        captures
            .update(running, settled, |_| {
                panic!("the running capture must finish before the settled capture")
            })
            .await;
        assert!(captures.settled_pending);

        release.send(()).unwrap();
        wait_for_capture(&captures).await;
        let (running, settled) = watcher
            .report(&s, stopped_at, |_| async {
                panic!("the accepted terminal state must not be renewed")
            })
            .await
            .unwrap();
        assert_eq!((running, settled), (false, false));
        captures
            .update(running, settled, |settled| {
                starts += 1;
                assert!(
                    settled,
                    "the stop observed in flight must retain settled intent"
                );
                tokio::spawn(async { Ok(Value::Null) })
            })
            .await;
        assert_eq!(starts, 3);
        assert!(!captures.settled_pending);
        wait_for_capture(&captures).await;
        captures
            .update(false, false, |_| {
                panic!("unchanged non-live attempts must not start another capture")
            })
            .await;
        assert!(captures.task.is_none());
    }

    #[tokio::test]
    async fn capture_watcher_terminal_callback_failures_do_not_refresh_checkpoints_forever() {
        let dir = tempfile::tempdir().unwrap();
        let s = Supervisor::at(&dir.path().join("coding"), &dir.path().join("no-repos"), 3);
        persisted_attempt(
            &s,
            "att-dropped",
            1,
            Turn {
                generation: 3,
                pid: Some(std::process::id()),
                exit_code: Some(1),
                ..Default::default()
            },
        );
        let mut watcher = CaptureWatcher::default();
        let mut captures = CaptureSchedule::default();
        let at = tokio::time::Instant::now();
        let mut attempts = 0;
        let mut checkpoints = 0;
        for tick in 0..=6 {
            // Output metadata can change without providing renewed evidence of work.
            std::fs::write(s.output_path("att-dropped", 1), "\n".repeat(tick + 1)).unwrap();
            let (running, settled) = watcher
                .report(
                    &s,
                    at + std::time::Duration::from_secs(tick as u64 * 3600),
                    |result| {
                        attempts += 1;
                        assert_eq!(result["state"], "failed");
                        std::future::ready(Err(anyhow::anyhow!("terminal callback unavailable")))
                    },
                )
                .await
                .unwrap();
            assert_eq!((running, settled), (false, tick == 0));
            captures
                .update(running, settled, |settled| {
                    assert!(settled);
                    checkpoints += 1;
                    tokio::spawn(async { Ok(json!({"saved":true})) })
                })
                .await;
            if captures.task.is_some() {
                wait_for_capture(&captures).await;
            }
        }
        assert_eq!(
            attempts, 7,
            "terminal callback remains pending until accepted"
        );
        assert_eq!(checkpoints, 1, "retries cannot renew checkpoint recency");
        assert!(captures.task.is_none());
        // A genuinely changed terminal state still earns its own settled capture.
        persisted_attempt(
            &s,
            "att-dropped",
            1,
            Turn {
                generation: 3,
                pid: Some(std::process::id()),
                exit_code: Some(0),
                ..Default::default()
            },
        );
        let observed = watcher
            .report(&s, at + std::time::Duration::from_secs(7 * 3600), |_| {
                std::future::ready(Ok(()))
            })
            .await
            .unwrap();
        assert_eq!(observed, (false, true));
    }

    #[tokio::test]
    async fn capture_watcher_reconciles_already_ended_and_uncertain_startup_attempts() {
        let dir = tempfile::tempdir().unwrap();
        let s = Supervisor::at(&dir.path().join("coding"), &dir.path().join("no-repos"), 3);
        persisted_attempt(
            &s,
            "att-ended",
            1,
            Turn {
                generation: 3,
                pid: Some(std::process::id()),
                exit_code: Some(0),
                ..Default::default()
            },
        );
        persisted_attempt(&s, "att-unknown", 1, Turn::default());
        let mut watcher = CaptureWatcher::default();
        let at = tokio::time::Instant::now();
        let mut states = Vec::new();
        let observed = watcher
            .report(&s, at, |result| {
                states.push(result["state"].as_str().unwrap().to_owned());
                std::future::ready(Ok(()))
            })
            .await
            .unwrap();
        states.sort();
        assert_eq!(states, ["idle", "uncertain_launch"]);
        assert_eq!(observed, (false, true));
        // Even a changed log must not renew an unchanged non-live WRITING state.
        std::fs::write(s.output_path("att-unknown", 1), "{\"type\":\"notice\"}\n").unwrap();
        watcher
            .report(&s, at + std::time::Duration::from_secs(120), |_| async {
                panic!("non-live accepted state was renewed")
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn capture_watcher_retries_the_latest_turn_not_a_cached_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let s = Supervisor::at(&dir.path().join("coding"), &dir.path().join("no-repos"), 3);
        persisted_attempt(
            &s,
            "att-latest",
            1,
            Turn {
                generation: 3,
                pid: Some(std::process::id()),
                exit_code: Some(1),
                ..Default::default()
            },
        );
        let mut watcher = CaptureWatcher::default();
        let at = tokio::time::Instant::now();
        watcher
            .report(&s, at, |_| {
                std::future::ready(Err(anyhow::anyhow!("dropped terminal callback")))
            })
            .await
            .unwrap();
        persisted_attempt(
            &s,
            "att-latest",
            2,
            Turn {
                generation: 3,
                pid: Some(std::process::id()),
                ..Default::default()
            },
        );
        watcher
            .report(&s, at, |result| {
                assert_eq!(result["turn"], 2);
                assert_eq!(result["state"], "running");
                std::future::ready(Ok(()))
            })
            .await
            .unwrap();
    }

    // Studio's postgres_silent_thread_is_recovered_or_stopped checks the other
    // half: a change in outputBytes on the same running turn breaks the silence.
    #[tokio::test]
    async fn capture_watcher_reports_a_background_wake_after_a_missed_heartbeat() {
        let dir = tempfile::tempdir().unwrap();
        let s = Supervisor::at(dir.path(), dir.path(), 3);
        persisted_attempt(
            &s,
            "att-background",
            1,
            Turn {
                generation: 3,
                pid: Some(std::process::id()),
                ..Default::default()
            },
        );
        let output = s.output_path("att-background", 1);
        let quiet = r#"{"type":"assistant"}"#;
        std::fs::write(&output, quiet).unwrap();
        let mut watcher = CaptureWatcher::default();
        let at = tokio::time::Instant::now();
        let mut reports = Vec::new();
        for seconds in [0, 23 * 60, 23 * 60 + CAPTURE_TICK_SECS] {
            if seconds > 23 * 60 {
                writeln!(
                    std::fs::OpenOptions::new()
                        .append(true)
                        .open(&output)
                        .unwrap(),
                    "\n{{\"type\":\"system\",\"subtype\":\"task_notification\"}}"
                )
                .unwrap();
            }
            watcher
                .report(&s, at + std::time::Duration::from_secs(seconds), |result| {
                    if seconds == 23 * 60 {
                        return std::future::ready(Err(anyhow::anyhow!("missed heartbeat")));
                    }
                    reports.push(coding_report(3, None, &result));
                    std::future::ready(Ok(()))
                })
                .await
                .unwrap();
        }
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0]["outputBytes"], quiet.len());
        assert!(reports[1]["outputBytes"].as_u64().unwrap() > quiet.len() as u64);
        assert_eq!(reports[1]["state"], "running");
        assert_eq!(reports[1]["turn"], 1);
    }

    #[tokio::test]
    async fn capture_watcher_heartbeats_a_quiet_live_pid_without_checkpoint_work() {
        let dir = tempfile::tempdir().unwrap();
        let s = Supervisor::at(&dir.path().join("coding"), &dir.path().join("no-repos"), 3);
        assert!(!s.app.exists(), "fixture has no repository to checkpoint");
        persisted_attempt(
            &s,
            "att-quiet",
            1,
            Turn {
                generation: 3,
                pid: Some(std::process::id()),
                ..Default::default()
            },
        );
        // What the process printed before it went quiet. Each report carries its
        // unchanged size, so Studio reads liveness apart from progress.
        let printed = "{\"type\":\"thread.started\",\"thread_id\":\"session-att-quiet\"}\n";
        std::fs::write(s.output_path("att-quiet", 1), printed).unwrap();
        let mut watcher = CaptureWatcher::default();
        let at = tokio::time::Instant::now();
        let mut reports = 0;
        for seconds in [
            0,
            CAPTURE_TICK_SECS,
            crate::code_checkpoint::RUNNING_INTERVAL_SECS,
        ] {
            let observed = watcher
                .report(&s, at + std::time::Duration::from_secs(seconds), |result| {
                    reports += 1;
                    assert_eq!(result["state"], "running");
                    assert_eq!(
                        coding_report(3, None, &result)["outputBytes"],
                        printed.len()
                    );
                    std::future::ready(Ok(()))
                })
                .await
                .unwrap();
            assert_eq!(observed, (true, false));
        }
        assert_eq!(
            reports, 2,
            "quiet live PID renews on the existing 60-second interval"
        );
        // A failed heartbeat is also retried against current state on the next tick.
        let due = at + std::time::Duration::from_secs(120);
        watcher
            .report(&s, due, |_| {
                std::future::ready(Err(anyhow::anyhow!("callback failed")))
            })
            .await
            .unwrap();
        persisted_attempt(
            &s,
            "att-quiet",
            1,
            Turn {
                generation: 3,
                pid: Some(std::process::id()),
                exit_code: Some(1),
                ..Default::default()
            },
        );
        watcher
            .report(&s, due, |result| {
                assert_eq!(
                    result["state"], "failed",
                    "never retry stale running evidence"
                );
                std::future::ready(Ok(()))
            })
            .await
            .unwrap();
        // Cursor prints only when its turn ends, so its report carries no size.
        let cursor = Attempt {
            attempt_id: "att-quiet".into(),
            harness: Harness::Cursor,
            native_session_id: Some("session-att-quiet".into()),
            turns: 1,
        };
        s.write(&s.attempt_dir("att-quiet").join("attempt.json"), &cursor)
            .unwrap();
        let inspected = s.inspect("att-quiet").unwrap();
        assert!(coding_report(3, None, &inspected)["outputBytes"].is_null());
    }

    #[test]
    fn coding_works_in_the_project_repositories_when_cloned() {
        let root = std::env::temp_dir().join(format!("coding-workspace-{}", std::process::id()));
        let (repos, app) = (root.join("repos"), root.join("app"));
        assert_eq!(super::workspace(&repos, &app), app);
        std::fs::create_dir_all(repos.join("web/.git")).unwrap();
        std::fs::create_dir_all(repos.join("partial")).unwrap();
        assert_eq!(super::workspace(&repos, &app), repos.join("web"));
        std::fs::create_dir_all(repos.join("api/.git")).unwrap();
        assert_eq!(super::workspace(&repos, &app), repos);
        std::fs::remove_dir_all(root).unwrap();
    }

    use super::*;
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;

    fn harness(dir: &Path, name: &str, body: &str) {
        let bin = dir.join(name);
        std::fs::write(&bin, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn replay_conflict_uncertain_launch_and_cancel_are_deterministic() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        let s = Supervisor::at(&dir.path().join("coding"), &app, 3);
        // Codex path avoids the fixed Claude binary; fake auth satisfies the guard.
        std::fs::create_dir_all(dir.path().join("coding/codex-home")).unwrap();
        std::fs::write(dir.path().join("coding/codex-home/auth.json"), "{}").unwrap();
        let operation = Operation {
            attempt_id: "att-x".into(),
            turn: 1,
            kind: "start".into(),
            fingerprint: "a".into(),
        };
        assert!(s.admit("op-1", operation.clone()).unwrap().is_none());
        assert_eq!(
            s.admit("op-1", operation.clone()).unwrap(),
            Some(operation.clone())
        );
        assert!(
            s.admit(
                "op-1",
                Operation {
                    fingerprint: "b".into(),
                    ..operation
                }
            )
            .is_err()
        );
        // Intent and output without a launch record: reported, never relaunched.
        let attempt = Attempt {
            attempt_id: "att-u".into(),
            harness: Harness::Codex,
            native_session_id: None,
            turns: 1,
        };
        s.write(&s.attempt_dir("att-u").join("attempt.json"), &attempt)
            .unwrap();
        std::fs::write(
            s.output_path("att-u", 1),
            "{\"type\":\"thread.started\",\"thread_id\":\"t-1\"}\n",
        )
        .unwrap();
        let turn = s.launch(&attempt, 1, "task").await.unwrap();
        assert!(turn.pid.is_none());
        let seen = s.inspect("att-u").unwrap();
        assert_eq!(seen["state"], "uncertain_launch");
        assert_eq!(
            seen["nativeSessionId"], "t-1",
            "native identity adopted from output"
        );
        // A live process group is cancelled and its outcome observed.
        harness(dir.path(), "sleeper", "sleep 30");
        let mut child = tokio::process::Command::new(dir.path().join("sleeper"));
        unsafe {
            child.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let mut child = child.spawn().unwrap();
        let pid = child.id();
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        let live = Attempt {
            attempt_id: "att-l".into(),
            harness: Harness::Codex,
            native_session_id: Some("t-2".into()),
            turns: 1,
        };
        s.write(&s.attempt_dir("att-l").join("attempt.json"), &live)
            .unwrap();
        s.write(
            &s.turn_path("att-l", 1),
            &Turn {
                pid,
                generation: 3,
                started_at: Some(now()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(s.any_running().unwrap());
        let cancelled = s.cancel("op-cancel", "att-l").await.unwrap();
        assert_eq!(cancelled["state"], "cancelled");
        assert!(!s.any_running().unwrap());
        // A previous generation's process is never reported as running.
        let later = Supervisor::at(&dir.path().join("coding"), &app, 4);
        later
            .write(
                &later.turn_path("att-l", 1),
                &Turn {
                    pid: Some(std::process::id()),
                    generation: 3,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(later.inspect("att-l").unwrap()["state"], "interrupted");
    }

    #[test]
    fn coding_process_gets_the_owned_dependency_environment() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        let s = Supervisor::at(&dir.path().join("coding"), &app, 3);
        let prepared = crate::sandbox_env::environment();
        let command = s
            .command_with(Harness::Codex, None, false, "task", prepared, &[])
            .unwrap();
        let env: std::collections::BTreeMap<_, _> = command
            .as_std()
            .get_envs()
            .map(|(k, v)| (k.to_owned(), v.map(|v| v.to_owned())))
            .collect();
        let get = |key: &str| env[std::ffi::OsStr::new(key)].clone().unwrap();
        assert_eq!(get("CARGO_HOME"), "/sandbox/.cargo");
        assert_eq!(get("PATH"), "/usr/local/bin:/usr/bin:/bin");
        assert_eq!(get("HOME"), dir.path().join("coding/home"));
        assert_eq!(get("CODEX_HOME"), dir.path().join("coding/codex-home"));
        // The same environment survives registration with the workspace helper.
        let managed = managed_harness_command(command, "att-env").unwrap();
        assert!(
            managed
                .as_std()
                .get_envs()
                .any(|(k, v)| k == "CARGO_HOME"
                    && v == Some(std::ffi::OsStr::new("/sandbox/.cargo")))
        );
    }

    #[test]
    fn a_built_in_session_runs_in_process_with_only_the_relay_environment() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        let s = Supervisor {
            scope: Some(json!({"sessionId":"s"})),
            ..Supervisor::at(&dir.path().join("coding"), &app, 3)
        };
        let command = s
            .command_with(Harness::Native, Some("id-1"), true, "task", &[], &[])
            .unwrap();
        let args: Vec<String> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let state = dir.path().join("coding/native/id-1").display().to_string();
        assert_eq!(
            args,
            [
                "coding-exec",
                "native",
                "--resume",
                "id-1",
                "--state",
                &state,
                "--scope",
                r#"{"sessionId":"s"}"#,
                "--",
                "task"
            ]
        );
        assert!(
            s.command_with(Harness::Native, None, false, "task", &[], &[])
                .is_err()
        );
        let agent = pairs(&[
            ("SYSTEM_CALLBACK_SIGNING_KEY", "key"),
            ("SYSTEM_AGENT_MODEL_BROKER_RELAY", "1"),
            ("SYSTEM_SESSION_VERIFY_KEY", "other"),
            ("ANTHROPIC_API_KEY", "secret"),
        ]);
        assert_eq!(
            native_env(agent),
            pairs(&[
                ("SYSTEM_CALLBACK_SIGNING_KEY", "key"),
                ("SYSTEM_AGENT_MODEL_BROKER_RELAY", "1"),
            ])
        );
        // Through OpenShell's Vertex provider the session gets no Studio key: it needs none.
        let gateway = pairs(&[
            ("SYSTEM_CALLBACK_SIGNING_KEY", "key"),
            ("SYSTEM_AGENT_PRINCIPAL", "{}"),
            ("SYSTEM_AGENT_MODEL_PROVIDER", "vertex"),
            ("GOOGLE_VERTEX_AI_TOKEN", "placeholder"),
        ]);
        assert_eq!(
            native_env(gateway),
            pairs(&[
                ("SYSTEM_AGENT_MODEL_PROVIDER", "vertex"),
                ("GOOGLE_VERTEX_AI_TOKEN", "placeholder"),
            ])
        );
        // The built-in session never gets the member's subscription credentials.
        let snapshot = |key: &str| anyhow::Ok(Some(format!("ref-{key}")));
        assert!(
            subscription_env(Harness::Native, snapshot)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            subscription_env(Harness::Claude, snapshot).unwrap().len(),
            4
        );
        // The subscription harnesses never get the session's key or relay settings.
        for harness in [Harness::Claude, Harness::Codex, Harness::Cursor] {
            let env = command_env(harness, &[], &[]);
            for key in crate::native_coding::SESSION_ONLY {
                assert!(!env.contains_key(*key), "{harness:?} {key}");
            }
        }
    }

    /// The session is told its model, and off the relay gets only that provider's credential
    /// reference.
    #[test]
    fn a_built_in_session_gets_its_model_and_only_its_key_reference() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        let model = json!({"provider":"openrouter","modelId":"openai/gpt-oss-120b"});
        let s = Supervisor {
            model: Some(model.clone()),
            ..Supervisor::at(&dir.path().join("coding"), &app, 3)
        };
        let command = s
            .command_with(Harness::Native, Some("id-1"), false, "task", &[], &[])
            .unwrap();
        let args: Vec<String> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let at = args.iter().position(|arg| arg == "--model").unwrap();
        assert_eq!(serde_json::from_str::<Value>(&args[at + 1]).unwrap(), model);
        let snapshot = |key: &str| anyhow::Ok(Some(format!("openshell:resolve:env:{key}")));
        assert_eq!(
            session_key(Some(&model), snapshot).unwrap(),
            pairs(&[(
                "OPENROUTER_API_KEY",
                "openshell:resolve:env:OPENROUTER_API_KEY"
            )])
        );
        let compatible = json!({"provider":"openai-compatible","modelId":"llama3"});
        assert_eq!(
            session_key(Some(&compatible), snapshot).unwrap()[0].0,
            "OPENAI_API_KEY"
        );
        assert!(session_key(None, snapshot).unwrap().is_empty());
        let vertex = json!({"provider":"vertex","modelId":"gemini"});
        assert!(session_key(Some(&vertex), snapshot).unwrap().is_empty());
        assert!(
            session_key(Some(&model), |_| anyhow::Ok(None))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_failed_result_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("turn-1.jsonl");
        std::fs::write(
            &output,
            "{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s\"}\n\
             {\"type\":\"result\",\"session_id\":\"s\",\"is_error\":true,\"result\":\"No credit left.\"}\n",
        )
        .unwrap();
        let summary = summarize(&output).unwrap();
        assert!(summary.error);
        assert_eq!(summary.last_error.as_deref(), Some("No credit left."));
    }

    const THREAD: &str = "6f1c2a4e-0b7d-4c55-9a3e-2d8f1b6c7e90";
    const ATTEMPT: &str = "att-0123456789abcdef";
    const CONTEXT: &str = "verdict.thread.id=6f1c2a4e-0b7d-4c55-9a3e-2d8f1b6c7e90,verdict.run.id=att-0123456789abcdef";
    const HEADERS: [&str; 2] = [
        "OTEL_EXPORTER_OTLP_HEADERS",
        "OTEL_EXPORTER_OTLP_TRACES_HEADERS",
    ];

    fn pairs(entries: &[(&str, &str)]) -> Vec<(String, String)> {
        entries
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn vars(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs(entries).into_iter().collect()
    }

    /// The coding process's environment, less its per-supervisor directories.
    fn command_env(
        harness: Harness,
        snapshot: &[(String, String)],
        trace: &[(String, String)],
    ) -> BTreeMap<String, String> {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        let s = Supervisor::at(&dir.path().join("coding"), &app, 3);
        let command = s
            .command_with(harness, Some("session-1"), false, "task", snapshot, trace)
            .unwrap();
        command
            .as_std()
            .get_envs()
            .filter(|(key, _)| *key != "HOME" && *key != "CODEX_HOME")
            .map(|(key, value)| {
                let text = |s: &std::ffi::OsStr| s.to_str().unwrap().to_owned();
                (text(key), value.map(text).unwrap_or_default())
            })
            .collect()
    }

    /// The variables the coding process gets beyond its usual environment when the
    /// agent's own environment is `agent`.
    fn trace_env(harness: Harness, agent: &[(&str, &str)]) -> BTreeMap<String, String> {
        let usual = command_env(harness, &[], &[]);
        let trace = trace_context(harness, THREAD.parse().unwrap(), ATTEMPT, pairs(agent));
        command_env(harness, &[], &trace)
            .into_iter()
            .filter(|(key, value)| usual.get(key) != Some(value))
            .collect()
    }

    /// Claude Code's trace context with the given OTLP settings.
    fn claude_with(otlp: &[(&str, &str)]) -> BTreeMap<String, String> {
        let mut expected = vars(&[
            ("OSS_VERDICT_TRACE_THREAD", THREAD),
            ("OTEL_RESOURCE_ATTRIBUTES", CONTEXT),
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("CLAUDE_CODE_ENHANCED_TELEMETRY_BETA", "1"),
            ("OTEL_TRACES_EXPORTER", "otlp"),
            ("OTEL_METRICS_EXPORTER", "none"),
            ("OTEL_LOGS_EXPORTER", "none"),
        ]);
        expected.extend(vars(otlp));
        expected
    }

    #[test]
    fn coding_process_environment_is_unchanged_without_an_agent_otlp_endpoint() {
        let agent = [
            (OTLP_ENDPOINT, ""),
            (OTLP_PROTOCOL, "http/protobuf"),
            (HEADERS[0], "authorization=Bearer%20x"),
            ("OTEL_RESOURCE_ATTRIBUTES", "deployment.environment=staging"),
        ];
        for harness in [
            Harness::Claude,
            Harness::Codex,
            Harness::Cursor,
            Harness::Native,
        ] {
            assert!(trace_env(harness, &agent).is_empty(), "{harness:?}");
            assert!(trace_env(harness, &[]).is_empty(), "{harness:?}");
        }
    }

    #[test]
    fn claude_exports_traces_to_the_agents_endpoint_tagged_with_the_thread() {
        let agent = [
            (OTLP_ENDPOINT, "http://192.0.0.8:4318/"),
            ("OTEL_RESOURCE_ATTRIBUTES", "deployment.environment=staging"),
            ("OTEL_SERVICE_NAME", "system-agent"),
            (HEADERS[0], "authorization=Bearer%20x"),
            (HEADERS[1], "authorization=Bearer%20y"),
        ];
        // Neither the agent's headers nor its own resource attributes are passed.
        assert_eq!(
            trace_env(Harness::Claude, &agent),
            claude_with(&[
                (OTLP_ENDPOINT, "http://192.0.0.8:4318/"),
                (OTLP_TRACES_ENDPOINT, "http://192.0.0.8:4318/v1/traces"),
                (OTLP_PROTOCOL, "http/json"),
            ])
        );
    }

    #[test]
    fn claude_keeps_a_given_http_protocol_and_still_derives_the_traces_path() {
        assert_eq!(
            trace_env(
                Harness::Claude,
                &[
                    (OTLP_ENDPOINT, "http://relay:4318"),
                    (OTLP_PROTOCOL, "http/protobuf")
                ]
            ),
            claude_with(&[
                (OTLP_ENDPOINT, "http://relay:4318"),
                (OTLP_TRACES_ENDPOINT, "http://relay:4318/v1/traces"),
                (OTLP_PROTOCOL, "http/protobuf"),
            ])
        );
    }

    #[test]
    fn claude_keeps_an_explicit_traces_endpoint() {
        assert_eq!(
            trace_env(
                Harness::Claude,
                &[
                    (OTLP_ENDPOINT, "http://relay:4318"),
                    (OTLP_TRACES_ENDPOINT, "http://traces:4318/custom")
                ]
            ),
            claude_with(&[
                (OTLP_ENDPOINT, "http://relay:4318"),
                (OTLP_TRACES_ENDPOINT, "http://traces:4318/custom"),
                (OTLP_PROTOCOL, "http/json"),
            ])
        );
    }

    #[test]
    fn claude_with_grpc_traces_gets_no_signal_path_or_default_protocol() {
        assert_eq!(
            trace_env(
                Harness::Claude,
                &[
                    (OTLP_ENDPOINT, "http://collector:4317"),
                    (OTLP_TRACES_PROTOCOL, "grpc")
                ]
            ),
            claude_with(&[
                (OTLP_ENDPOINT, "http://collector:4317"),
                (OTLP_TRACES_PROTOCOL, "grpc"),
            ])
        );
    }

    #[test]
    fn claude_traces_path_extends_a_base_endpoint_path() {
        for base in ["http://relay:4318/otlp", "http://relay:4318/otlp/"] {
            assert_eq!(
                trace_env(Harness::Claude, &[(OTLP_ENDPOINT, base)])[OTLP_TRACES_ENDPOINT],
                "http://relay:4318/otlp/v1/traces",
                "{base}"
            );
        }
    }

    #[test]
    fn endpoints_with_credentials_queries_or_other_schemes_add_nothing() {
        for endpoint in [
            "http://user:secret@relay:4318",
            "http://token@relay:4318",
            "http://relay:4318/?token=secret",
            "http://relay:4318/#secret",
            "grpc://relay:4317",
            "unix:///run/otlp.sock",
            "relay:4318",
        ] {
            for harness in [
                Harness::Claude,
                Harness::Codex,
                Harness::Cursor,
                Harness::Native,
            ] {
                for key in [OTLP_ENDPOINT, OTLP_TRACES_ENDPOINT] {
                    assert!(
                        trace_env(harness, &[(key, endpoint)]).is_empty(),
                        "{harness:?} {key}={endpoint}"
                    );
                }
                // One rejected endpoint withholds a plain one too.
                assert!(
                    trace_env(
                        harness,
                        &[
                            (OTLP_ENDPOINT, "http://relay:4318"),
                            (OTLP_TRACES_ENDPOINT, endpoint)
                        ]
                    )
                    .is_empty(),
                    "{harness:?} {endpoint}"
                );
            }
        }
    }

    #[test]
    fn codex_and_cursor_get_only_the_thread() {
        let agent = [
            (OTLP_ENDPOINT, "http://192.0.0.8:4318"),
            (OTLP_TRACES_ENDPOINT, "http://192.0.0.8:4318/v1/traces"),
            (OTLP_PROTOCOL, "http/protobuf"),
            ("OTEL_RESOURCE_ATTRIBUTES", "deployment.environment=staging"),
            (HEADERS[0], "authorization=Bearer%20x"),
            (HEADERS[1], "authorization=Bearer%20y"),
        ];
        for harness in [Harness::Codex, Harness::Cursor] {
            assert_eq!(
                trace_env(harness, &agent),
                vars(&[("OSS_VERDICT_TRACE_THREAD", THREAD)]),
                "{harness:?}"
            );
        }
    }

    #[test]
    fn snapshot_otlp_headers_are_dropped_and_the_trace_context_wins() {
        let snapshot = pairs(&[
            ("CARGO_HOME", "/sandbox/.cargo"),
            (HEADERS[0], "authorization=Bearer%20s"),
            (HEADERS[1], "authorization=Bearer%20t"),
            (OTLP_ENDPOINT, "http://snapshot:4318"),
            ("OTEL_RESOURCE_ATTRIBUTES", "verdict.thread.id=forged"),
            ("OSS_VERDICT_TRACE_THREAD", "forged"),
        ]);
        let agent = pairs(&[(OTLP_ENDPOINT, "http://192.0.0.8:4318")]);
        let trace = trace_context(Harness::Claude, THREAD.parse().unwrap(), ATTEMPT, agent);
        let none: &[(String, String)] = &[];
        for trace in [&trace[..], none] {
            let env = command_env(Harness::Claude, &snapshot, trace);
            assert_eq!(env["CARGO_HOME"], "/sandbox/.cargo");
            assert!(HEADERS.iter().all(|key| !env.contains_key(*key)));
        }
        let env = command_env(Harness::Claude, &snapshot, &trace);
        assert_eq!(env[OTLP_ENDPOINT], "http://192.0.0.8:4318");
        assert_eq!(env["OTEL_RESOURCE_ATTRIBUTES"], CONTEXT);
        assert_eq!(env["OSS_VERDICT_TRACE_THREAD"], THREAD);
    }

    #[test]
    fn launches_tag_the_attempt_with_the_bindings_thread() {
        let agent = || pairs(&[(OTLP_ENDPOINT, "http://192.0.0.8:4318")]);
        let thread = Some(THREAD.parse().unwrap());
        let attempt = Attempt {
            attempt_id: "att-fedcba9876543210".into(),
            harness: Harness::Claude,
            native_session_id: Some("session-1".into()),
            turns: 1,
        };
        assert!(attempt_trace(&attempt, None, agent()).is_empty());
        let trace: BTreeMap<_, _> = attempt_trace(&attempt, thread, agent())
            .into_iter()
            .collect();
        assert_eq!(
            trace["OTEL_RESOURCE_ATTRIBUTES"],
            format!("verdict.thread.id={THREAD},verdict.run.id=att-fedcba9876543210")
        );
        assert_eq!(trace["OSS_VERDICT_TRACE_THREAD"], THREAD);
        let codex = Attempt {
            harness: Harness::Codex,
            ..attempt
        };
        assert_eq!(
            attempt_trace(&codex, thread, agent()),
            pairs(&[("OSS_VERDICT_TRACE_THREAD", THREAD)])
        );
    }

    #[test]
    fn validation_commands_get_the_thread_by_the_coding_rule() {
        let agent = |endpoint| pairs(&[(OTLP_ENDPOINT, endpoint), (OTLP_PROTOCOL, "grpc")]);
        let thread = Some(THREAD.parse().unwrap());
        assert_eq!(
            validation_trace(thread, agent("http://192.0.0.8:4318")),
            pairs(&[("OSS_VERDICT_TRACE_THREAD", THREAD)])
        );
        assert!(validation_trace(None, agent("http://192.0.0.8:4318")).is_empty());
        assert!(validation_trace(thread, agent("http://user:secret@relay:4318")).is_empty());
        assert!(validation_trace(thread, pairs(&[])).is_empty());
    }

    #[tokio::test]
    async fn steer_refuses_while_another_attempt_is_running() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        let s = Supervisor::at(&dir.path().join("coding"), &app, 3);
        for id in ["att-a", "att-b"] {
            let attempt = Attempt {
                attempt_id: id.into(),
                harness: Harness::Codex,
                native_session_id: Some("t-1".into()),
                turns: 1,
            };
            s.write(&s.attempt_dir(id).join("attempt.json"), &attempt)
                .unwrap();
        }
        s.write(
            &s.turn_path("att-b", 1),
            &Turn {
                pid: Some(std::process::id()),
                generation: 3,
                ..Default::default()
            },
        )
        .unwrap();
        let err = s.steer("op-steer", "att-a", "more").await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "One primary coding session is already running"
        );
        assert_eq!(s.attempt("att-a").unwrap().turns, 1);
    }

    #[tokio::test]
    async fn a_steer_that_fails_after_its_turn_launched_is_applied() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        let s = Supervisor::at(&dir.path().join("coding"), &app, 3);
        let attempt = Attempt {
            attempt_id: "att-a".into(),
            harness: Harness::Codex,
            native_session_id: Some("t-1".into()),
            turns: 2,
        };
        s.write(&s.attempt_dir("att-a").join("attempt.json"), &attempt)
            .unwrap();
        // The steer was admitted and its turn launched, and the turn's output names
        // another native session, so the inspect after the launch fails.
        s.admit(
            "op-steer",
            Operation {
                attempt_id: "att-a".into(),
                turn: 2,
                kind: "steer".into(),
                fingerprint: fingerprint(&json!({"attempt":"att-a","message":"more"})),
            },
        )
        .unwrap();
        s.write(
            &s.turn_path("att-a", 2),
            &Turn {
                pid: Some(1),
                generation: 3,
                exit_code: Some(0),
                ..Default::default()
            },
        )
        .unwrap();
        std::fs::write(
            s.output_path("att-a", 2),
            "{\"type\":\"thread.started\",\"thread_id\":\"t-2\"}\n",
        )
        .unwrap();
        let error = s.steer("op-steer", "att-a", "more").await.unwrap_err();
        assert!(error.is::<Applied>(), "{error:#}");
        assert!(format!("{error:#}").contains("Native session identity changed"));
    }

    #[tokio::test]
    async fn inspect_waits_until_the_session_stops_or_the_wait_ends() {
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        let s = Supervisor::at(&dir.path().join("coding"), &app, 3);
        let running = |id: &str, pid: u32| {
            let attempt = Attempt {
                attempt_id: id.into(),
                harness: Harness::Codex,
                native_session_id: None,
                turns: 1,
            };
            s.write(&s.attempt_dir(id).join("attempt.json"), &attempt)
                .unwrap();
            s.write(
                &s.turn_path(id, 1),
                &Turn {
                    pid: Some(pid),
                    generation: 3,
                    ..Default::default()
                },
            )
            .unwrap();
        };
        // A session that ends after about a second (reaped, so it is gone).
        let mut child = std::process::Command::new("sleep")
            .arg("1")
            .spawn()
            .unwrap();
        running("att-ends", child.id());
        // Reap it, then record the exit a little later, as the exit watcher does;
        // the gap must not end the wait as exited_unobserved.
        let (root, app_dir) = (dir.path().join("coding"), app.clone());
        std::thread::spawn(move || {
            let status = child.wait().unwrap();
            std::thread::sleep(Duration::from_millis(1500));
            let watcher = Supervisor::at(&root, &app_dir, 3);
            let path = watcher.turn_path("att-ends", 1);
            let mut turn = watcher.read::<Turn>(&path).unwrap().unwrap();
            turn.exit_code = status.code();
            watcher.write(&path, &turn).unwrap();
        });
        let started = Instant::now();
        let seen = s
            .inspect_waiting("att-ends", Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(seen["state"], "idle");
        assert_eq!(seen["exitCode"], 0);
        assert!(started.elapsed() < Duration::from_secs(5), "returned late");
        // A session that keeps running: the wait ends at its limit.
        running("att-runs", std::process::id());
        let started = Instant::now();
        let seen = s
            .inspect_waiting("att-runs", Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(seen["state"], "running");
        assert!(started.elapsed() >= Duration::from_secs(1));
        // No wait, or zero, stays immediate; a longer wait is capped.
        assert_eq!(inspect_wait(None), Duration::ZERO);
        assert_eq!(inspect_wait(Some(0)), Duration::ZERO);
        assert_eq!(inspect_wait(Some(30)), Duration::from_secs(30));
        assert_eq!(
            inspect_wait(Some(900)),
            Duration::from_secs(INSPECT_WAIT_MAX_SECS)
        );
        let started = Instant::now();
        let seen = s
            .inspect_waiting("att-runs", inspect_wait(None))
            .await
            .unwrap();
        assert_eq!(seen["state"], "running");
        assert!(started.elapsed() < Duration::from_millis(500));
        let parsed: Input = serde_json::from_value(
            json!({"action":"inspect","attempt_id":"att-runs","wait_seconds":60}),
        )
        .unwrap();
        assert!(matches!(
            parsed,
            Input::Inspect {
                wait_seconds: Some(60),
                ..
            }
        ));
    }
}
