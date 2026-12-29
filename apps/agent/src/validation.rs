//! Validation commands executed and recorded by the thread environment's runtime.
//!
//! The Delivery model names a command; this module runs it in the code workspace
//! and records what actually happened: argv, exit code, the git revisions it ran
//! against and the toolchain that ran it. A missing toolchain is recorded without
//! running anything, so it surfaces before completion instead of being described
//! as a pass. Studio accepts a completion only when it cites passing records.
use crate::client::StudioClient;
use crate::coding::memory;
mod behavior;
pub mod review;
pub(crate) mod scope;
use anyhow::{Context, bail, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};

/// The same minimal search path coding sessions get.
pub const SANDBOX_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
const TIMEOUT: Duration = Duration::from_secs(30 * 60);
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(1);
const OUTPUT_TAIL: usize = 4000;
const OUTPUT_BYTES: usize = 8000;
const DIAGNOSTIC_CHARS: usize = 256;
const MAX_ARGS: usize = 64;

/// Run one validation command in this thread's code workspace.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Run {
    /// Stable ID; a retry with the same ID and command returns the original record.
    pub operation_id: String,
    /// The command as argv, e.g. ["npm","test"] or ["python3","-m","pytest"].
    pub command: Vec<String>,
    /// An absolute checkout path returned by repository_checkout.
    #[serde(default)]
    pub directory: Option<PathBuf>,
    /// System-provided frozen verdict contract, when this command judges a delivery.
    #[serde(skip)]
    pub frozen_contract_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revision {
    pub commit: String,
    /// The commit's tree: its content, whatever history led to it. Empty in a record
    /// stored before trees were recorded.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tree: String,
    pub dirty: bool,
}

/// What the runtime observed. Every field is produced here, never by the model.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    pub operation_id: String,
    pub command: Vec<String>,
    pub exit_code: Option<i32>,
    pub missing_toolchain: Option<String>,
    pub revisions: BTreeMap<String, Revision>,
    pub environment: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict_payload: Option<Value>,
    pub output_tail: String,
    pub started_at: u64,
    pub finished_at: u64,
}

impl Record {
    pub fn passed(&self) -> bool {
        self.exit_code == Some(0)
            && self.missing_toolchain.is_none()
            && self.environment["verdictTrusted"] != false
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The executable `program` resolves to on `path`, if any.
pub fn resolve(program: &str, path: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let executable = |p: &Path| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if program.contains('/') {
        let p = PathBuf::from(program);
        return executable(&p).then_some(p);
    }
    std::env::split_paths(path)
        .map(|dir| dir.join(program))
        .find(|p| executable(p))
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("PATH", SANDBOX_PATH)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Commit, tree and tracked-file cleanliness (test caches and other untracked
/// output do not count) of the workspace repository, or of each repository
/// directly under it when the workspace holds several.
pub fn revisions(workspace: &Path) -> BTreeMap<String, Revision> {
    let repositories: Vec<PathBuf> = if workspace.join(".git").exists() {
        vec![workspace.into()]
    } else {
        std::fs::read_dir(workspace)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.join(".git").exists())
            .collect()
    };
    repositories
        .into_iter()
        .filter_map(|repo| {
            let commit = git(&repo, &["rev-parse", "HEAD"])?.trim().to_owned();
            let tree = git(&repo, &["rev-parse", "HEAD^{tree}"])?.trim().to_owned();
            let dirty = !git(&repo, &["status", "--porcelain", "--untracked-files=no"])?
                .trim()
                .is_empty();
            Some((
                repo.display().to_string(),
                Revision {
                    commit,
                    tree,
                    dirty,
                },
            ))
        })
        .collect()
}

/// A byte- and character-bounded tail. Eviction never shifts the retained output.
struct Tail {
    chars: VecDeque<char>,
    bytes: usize,
}

impl Tail {
    fn new() -> Self {
        Self {
            chars: VecDeque::with_capacity(OUTPUT_TAIL),
            bytes: 0,
        }
    }

    fn push(&mut self, ch: char) {
        while self.chars.len() == OUTPUT_TAIL || self.bytes + ch.len_utf8() > OUTPUT_BYTES {
            self.bytes -= self.chars.pop_front().unwrap().len_utf8();
        }
        self.chars.push_back(ch);
        self.bytes += ch.len_utf8();
    }
}

/// A short prefix plus counters, even for an arbitrarily long unterminated line.
struct Prefix {
    text: String,
    chars: usize,
    last_nonwhite: usize,
    limit: usize,
}

impl Prefix {
    fn new(limit: usize) -> Self {
        Self {
            text: String::with_capacity(limit * 4),
            chars: 0,
            last_nonwhite: 0,
            limit,
        }
    }

    fn push(&mut self, ch: char) {
        if self.chars == 0 && ch.is_whitespace() {
            return;
        }
        if self.chars < self.limit {
            self.text.push(ch);
        }
        self.chars = self.chars.saturating_add(1);
        if !ch.is_whitespace() {
            self.last_nonwhite = self.chars;
        }
    }

    fn clear(&mut self) {
        self.text.clear();
        self.chars = 0;
        self.last_nonwhite = 0;
    }

    fn name(&self, quotes: bool) -> String {
        let text = self.text.trim_end();
        let text = if quotes {
            text.trim_matches(['\'', '"'])
        } else {
            text
        };
        let truncated = self.last_nonwhite > self.limit || text.chars().count() > DIAGNOSTIC_CHARS;
        let mut name: String = text
            .chars()
            .take(DIAGNOSTIC_CHARS - usize::from(truncated))
            .collect();
        if truncated {
            name.push('…');
        }
        name
    }
}
fn tool_name(program: &str) -> String {
    let mut chars = program.chars();
    let mut name: String = chars.by_ref().take(DIAGNOSTIC_CHARS).collect();
    if chars.next().is_some() {
        name.pop();
        name.push('…');
    }
    name
}

struct Diagnostics {
    segment: Prefix,
    previous: Prefix,
    has_previous: bool,
    colon: bool,
    marker: usize,
    module: Prefix,
    in_module: bool,
    shell: Option<String>,
    python: Option<String>,
}

impl Diagnostics {
    const MODULE: &str = "No module named ";

    fn new() -> Self {
        Self {
            segment: Prefix::new(DIAGNOSTIC_CHARS + 20),
            previous: Prefix::new(DIAGNOSTIC_CHARS + 20),
            has_previous: false,
            colon: false,
            marker: 0,
            module: Prefix::new(DIAGNOSTIC_CHARS + Self::MODULE.len() + 2),
            in_module: false,
            shell: None,
            python: None,
        }
    }

    fn push(&mut self, ch: char) {
        if ch == '\n' {
            self.line();
            return;
        }
        if self.shell.is_none() {
            if self.colon && ch == ' ' {
                self.colon = false;
                std::mem::swap(&mut self.previous, &mut self.segment);
                self.has_previous = true;
                self.segment.clear();
            } else {
                if self.colon {
                    self.segment.push(':');
                }
                self.colon = ch == ':';
                if !self.colon {
                    self.segment.push(ch);
                }
            }
        }
        if self.python.is_none() {
            self.marker = if Self::MODULE.as_bytes()[self.marker] as char == ch {
                self.marker + 1
            } else {
                usize::from(ch == 'N')
            };
            if self.in_module {
                self.module.push(ch);
            }
            if self.marker == Self::MODULE.len() {
                self.marker = 0;
                if self.in_module {
                    // split(...).nth(1) ends at a second marker on the same line.
                    if self.module.chars <= self.module.limit {
                        self.module
                            .text
                            .truncate(self.module.text.len() - Self::MODULE.len());
                        self.module.last_nonwhite = self.module.text.trim_end().chars().count();
                    }
                    self.python = Some(self.module.name(true));
                } else {
                    self.in_module = true;
                }
            }
        }
    }

    fn line(&mut self) {
        if self.colon {
            self.segment.push(':');
            self.colon = false;
        }
        if self.shell.is_none()
            && self.segment.last_nonwhite <= self.segment.limit
            && matches!(
                self.segment.text.trim_end(),
                "command not found" | "not found"
            )
            && self.has_previous
        {
            self.shell = Some(self.previous.name(false));
        }
        if self.python.is_none() && self.in_module {
            self.python = Some(self.module.name(true));
        }
        self.segment.clear();
        self.previous.clear();
        self.has_previous = false;
        self.marker = 0;
        self.module.clear();
        self.in_module = false;
    }
}

#[derive(Clone, Copy)]
enum Purpose {
    Command,
    Version,
    Verdict,
}

enum Stream {
    Verdict {
        text: String,
        truncated: bool,
    },
    Command {
        tail: Tail,
        diagnostics: Diagnostics,
    },
    Version {
        prefix: Prefix,
        done: bool,
    },
}

impl Stream {
    fn new(purpose: Purpose) -> Self {
        match purpose {
            Purpose::Verdict => Self::Verdict {
                text: String::new(),
                truncated: false,
            },
            Purpose::Command => Self::Command {
                tail: Tail::new(),
                diagnostics: Diagnostics::new(),
            },
            Purpose::Version => Self::Version {
                prefix: Prefix::new(200),
                done: false,
            },
        }
    }

    fn text(&mut self, text: &str) {
        match self {
            Self::Verdict {
                text: retained,
                truncated,
            } => {
                for ch in text.chars() {
                    let ch = if ch == '\0' { '\u{fffd}' } else { ch };
                    if retained.len() + ch.len_utf8() <= 1024 * 1024 {
                        retained.push(ch);
                    } else {
                        *truncated = true;
                    }
                }
            }
            Self::Command { tail, diagnostics } => {
                for ch in text.chars() {
                    let ch = if ch == '\0' { '\u{fffd}' } else { ch };
                    tail.push(ch);
                    diagnostics.push(ch);
                }
            }
            Self::Version { prefix, done } => {
                for ch in text.chars() {
                    if *done {
                        break;
                    }
                    if ch == '\n' {
                        *done = prefix.last_nonwhite != 0;
                        if !*done {
                            prefix.clear();
                        }
                    } else {
                        prefix.push(if ch == '\0' { '\u{fffd}' } else { ch });
                    }
                }
            }
        }
    }

    fn done(&self) -> bool {
        matches!(self, Self::Version { done: true, .. })
    }

    fn command(&self) -> (&Tail, &Diagnostics) {
        let Self::Command { tail, diagnostics } = self else {
            unreachable!("command capture requires command accumulators");
        };
        (tail, diagnostics)
    }

    fn version(&self) -> &Prefix {
        let Self::Version { prefix, .. } = self else {
            unreachable!("version capture requires a version accumulator");
        };
        prefix
    }
}

async fn drain(mut pipe: impl AsyncRead + Unpin, purpose: Purpose) -> std::io::Result<Stream> {
    let mut stream = Stream::new(purpose);
    // Preserve an incomplete UTF-8 sequence at the front between reads.
    let mut bytes = [0u8; 4096];
    let mut pending = 0;
    loop {
        let read = pipe.read(&mut bytes[pending..]).await?;
        let end = pending + read;
        let mut start = 0;
        while start < end && !stream.done() {
            match std::str::from_utf8(&bytes[start..end]) {
                Ok(text) => {
                    stream.text(text);
                    start = end;
                }
                Err(error) => {
                    let valid = start + error.valid_up_to();
                    stream.text(std::str::from_utf8(&bytes[start..valid]).unwrap());
                    start = valid;
                    if let Some(length) = error.error_len() {
                        stream.text("\u{fffd}");
                        start += length;
                    } else if read == 0 {
                        stream.text("\u{fffd}");
                        start = end;
                    } else {
                        break;
                    }
                }
            }
        }
        if stream.done() {
            pending = 0;
        } else {
            pending = end - start;
            bytes.copy_within(start..end, 0);
        }
        if read == 0 {
            if let Stream::Command { diagnostics, .. } = &mut stream {
                diagnostics.line();
            }
            return Ok(stream);
        }
    }
}

/// Keep the direct child unreaped while its original group can receive a signal.
struct Child {
    child: tokio::process::Child,
    group: Option<libc::pid_t>,
}

impl Drop for Child {
    fn drop(&mut self) {
        if let Some(group) = self.group.take() {
            // SAFETY: the unreaped direct child reserves this original group ID.
            unsafe { libc::kill(-group, libc::SIGKILL) };
        }
    }
}

struct Captured {
    status: std::process::ExitStatus,
    stdout: Stream,
    stderr: Stream,
}

impl Captured {
    fn missing(&self, program: &str) -> Option<String> {
        let (_, stdout) = self.stdout.command();
        let (_, stderr) = self.stderr.command();
        let code = self.status.code();
        if code == Some(127) {
            return Some(
                stdout
                    .shell
                    .as_ref()
                    .or(stderr.shell.as_ref())
                    .cloned()
                    .unwrap_or_else(|| tool_name(program)),
            );
        }
        if code.is_some_and(|code| code != 0) {
            return stdout.python.as_ref().or(stderr.python.as_ref()).cloned();
        }
        None
    }

    fn tail(&self) -> String {
        let (stdout, _) = self.stdout.command();
        let (stderr, _) = self.stderr.command();
        let chars = stdout.chars.iter().chain(&stderr.chars);
        let mut bytes = 0;
        let count = chars
            .clone()
            .rev()
            .take(OUTPUT_TAIL)
            .take_while(|ch| {
                if bytes + ch.len_utf8() > OUTPUT_BYTES {
                    return false;
                }
                bytes += ch.len_utf8();
                true
            })
            .count();
        let skip = stdout.chars.len() + stderr.chars.len() - count;
        let mut text = String::with_capacity(bytes);
        text.extend(chars.skip(skip));
        text
    }
}

async fn capture(
    command: &mut tokio::process::Command,
    within: Duration,
    purpose: Purpose,
) -> anyhow::Result<Option<Captured>> {
    let child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()?;
    let group = child
        .id()
        .context("The validation child has no process ID")?;
    let mut owned = Child {
        child,
        group: Some(group.try_into()?),
    };
    let stdout = owned.child.stdout.take().context("validation stdout")?;
    let stderr = owned.child.stderr.take().context("validation stderr")?;
    let result = tokio::time::timeout(within, async {
        let (stdout, stderr) = tokio::try_join!(drain(stdout, purpose), drain(stderr, purpose))?;
        let status = owned.child.wait().await?;
        owned.group = None;
        Ok::<_, std::io::Error>(Captured {
            status,
            stdout,
            stderr,
        })
    })
    .await;
    match result {
        Ok(Ok(out)) => Ok(Some(out)),
        failure => {
            // Consume group authority before any exact-child API can reap its PID.
            let group_signal = owned.group.take().map(|group| {
                // SAFETY: the direct child is still unreaped and reserves this ID.
                if unsafe { libc::kill(-group, libc::SIGKILL) } == -1 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
            let direct_signal = owned.child.start_kill();
            let cleanup = tokio::time::timeout(CLEANUP_TIMEOUT, owned.child.wait()).await;
            if failure.is_err() && matches!(&cleanup, Ok(Ok(_))) {
                return Ok(None);
            }
            let original = match failure {
                Err(error) => anyhow::Error::new(error).context("Validation command timed out"),
                Ok(Err(error)) => error.into(),
                Ok(Ok(_)) => unreachable!(),
            };
            match cleanup {
                Ok(Ok(_)) => Err(original),
                cleanup => Err(original.context(format!(
                    "Validation child cleanup failed within one second: {cleanup:?}; \
                     group signal: {group_signal:?}; exact-child signal: {direct_signal:?}"
                ))),
            }
        }
    }
}

async fn version(program: &Path) -> Option<String> {
    let mut command = tokio::process::Command::new(program);
    command
        .arg("--version")
        .env_clear()
        .envs(crate::sandbox_env::command_env(None, std::env::vars()))
        .env("PATH", SANDBOX_PATH);
    let out = capture(&mut command, VERSION_TIMEOUT, Purpose::Version)
        .await
        .ok()??;
    [out.stdout.version(), out.stderr.version()]
        .into_iter()
        .find(|line| line.last_nonwhite != 0)
        .map(|line| {
            if line.last_nonwhite > line.limit {
                line.text.clone()
            } else {
                line.text.trim_end().to_owned()
            }
        })
}

fn os() -> String {
    let pretty = std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                .map(|v| v.trim_matches('"').to_owned())
        });
    format!(
        "{} ({} {})",
        pretty.unwrap_or_else(|| std::env::consts::OS.into()),
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}

fn valid(input: &Run) -> anyhow::Result<()> {
    let id = &input.operation_id;
    ensure!(
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.')),
        "Use a bounded operation ID"
    );
    ensure!(
        !input.command.is_empty()
            && input.command.len() <= MAX_ARGS
            && !input.command[0].trim().is_empty()
            && input
                .command
                .iter()
                .all(|a| !a.contains('\0') && a.len() <= 4096),
        "Provide the validation command as a bounded argv list"
    );
    Ok(())
}

fn record_path(root: &Path, id: &str) -> PathBuf {
    root.join("validations").join(format!("{id}.json"))
}

fn load(root: &Path, id: &str) -> anyhow::Result<Option<Record>> {
    match std::fs::read(record_path(root, id)) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn store(root: &Path, record: &Record) -> anyhow::Result<()> {
    let path = record_path(root, &record.operation_id);
    let dir = path.parent().context("validation state path")?;
    std::fs::create_dir_all(dir)?;
    let temporary = dir.join(format!(".{}.tmp", record.operation_id));
    std::fs::write(&temporary, serde_json::to_vec(record)?)?;
    std::fs::File::open(&temporary)?.sync_all()?;
    std::fs::rename(temporary, path)?;
    Ok(())
}

/// Execute `input` in `workspace` (state under `root`) with `trace` added to its
/// environment, and record the outcome.
/// A replay of the same operation returns the stored record without rerunning.
pub async fn run(
    root: &Path,
    workspace: &Path,
    path: &str,
    trace: &[(String, String)],
    input: &Run,
) -> anyhow::Result<Record> {
    run_with_scope(root, workspace, path, trace, input, None).await
}

async fn run_with_scope(
    root: &Path,
    workspace: &Path,
    path: &str,
    trace: &[(String, String)],
    input: &Run,
    scope_status: Option<&Value>,
) -> anyhow::Result<Record> {
    valid(input)?;
    let directory = input.directory.as_deref().unwrap_or(workspace);
    ensure!(
        directory == workspace
            || (directory.parent() == Some(workspace)
                && directory
                    .symlink_metadata()
                    .is_ok_and(|entry| entry.is_dir())
                && directory.join(".git").is_dir()),
        "Use a repository path returned by repository_checkout"
    );
    let working_directory = directory.display().to_string();
    if let Some(prior) = load(root, &input.operation_id)? {
        ensure!(
            prior.operation_id == input.operation_id
                && prior.command == input.command
                && prior.environment["workingDirectory"] == working_directory,
            "This operation ID already names a different validation command or directory"
        );
        if let Some(status) = scope_status
            && input.command.get(1).is_some_and(|action| action == "run")
        {
            scope::verify_replay(&prior)?;
            scope::verify_freeze(&prior, scope::receipt(status)?)?;
        }
        return Ok(prior);
    }
    if let Some(status) = scope_status {
        return scope::execute(root, workspace, directory, trace, input, status).await;
    }
    if input.command.len() == 3
        && verdict_binary(&input.command)
        && input.command[1] == "run"
        && input.command[2] == "--all"
    {
        return run_report(root, workspace, directory, path, trace, input).await;
    }
    let revisions = revisions(workspace);
    let program = &input.command[0];
    let started_at = now();
    let mut environment = json!({"os":os(),"workingDirectory":working_directory,"path":path});
    let (exit_code, missing_toolchain, output) = match resolve(program, path) {
        None => (None, Some(tool_name(program)), String::new()),
        Some(executable) => {
            environment["toolchain"] = json!(executable.display().to_string());
            environment["toolchainVersion"] = json!(version(&executable).await);
            let mut command = tokio::process::Command::new(&executable);
            command
                .args(&input.command[1..])
                .current_dir(directory)
                .env_clear()
                .envs(crate::sandbox_env::command_env(
                    Some(&root.join("home")),
                    std::env::vars(),
                ))
                .envs(trace.iter().cloned())
                .env("PATH", path)
                .env("CI", "1");
            let before = memory::kills();
            match capture(&mut command, TIMEOUT, Purpose::Command)
                .await
                .context("Run the validation command")?
            {
                Some(out) => {
                    let text = out.tail();
                    if memory::increased(before, memory::kills()) {
                        // A pipeline may hide a killed compiler behind a successful
                        // final stage. Preserve its status without certifying the run.
                        environment["memoryStop"] = json!(memory::notice(memory::limit(), &text));
                        environment["commandExitCode"] = json!(out.status.code());
                        (out.status.code().filter(|code| *code != 0), None, text)
                    } else {
                        match out.missing(program) {
                            Some(tool) => (None, Some(tool), text),
                            None => (out.status.code(), None, text),
                        }
                    }
                }
                None => {
                    environment["timedOut"] = json!(true);
                    (
                        None,
                        None,
                        format!("Timed out after {}s", TIMEOUT.as_secs()),
                    )
                }
            }
        }
    };
    let record = Record {
        operation_id: input.operation_id.clone(),
        command: input.command.clone(),
        exit_code,
        missing_toolchain,
        revisions,
        environment,
        verdict_payload: None,
        output_tail: output,
        started_at,
        finished_at: now(),
    };
    store(root, &record)?;
    Ok(record)
}

fn report_tail(text: &str) -> String {
    let mut tail = Tail::new();
    for ch in text.chars() {
        tail.push(ch);
    }
    tail.chars.iter().collect()
}

async fn read_reports(database: &Path) -> Option<Value> {
    let mut reader = tokio::process::Command::new("/usr/bin/python3");
    reader
        .arg("-I")
        .arg("-c")
        // The accepted guard checks this manifest-relative path as well as the embedded reader.
        .arg(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/validation/verdict_sqlite.py"
        )))
        .arg(database)
        .env_clear();

    match capture(&mut reader, VERSION_TIMEOUT, Purpose::Verdict).await {
        Ok(Some(out)) if out.status.success() => match out.stdout {
            Stream::Verdict {
                text,
                truncated: false,
            } => serde_json::from_str::<Value>(&text).ok(),
            _ => None,
        },
        _ => None,
    }
}

// Only an absent standing file and an absent or empty change directory prove
// there are no contracts. Treat links, unexpected entries and I/O errors as
// indetermined so a broken setup never looks like an empty one.
fn no_contract_roots_with(
    directory: &Path,
    read_changes: &impl Fn(&Path) -> std::io::Result<bool>,
) -> bool {
    use std::io::ErrorKind;
    fn absent(path: &Path) -> bool {
        matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == ErrorKind::NotFound)
    }
    fn empty(root: &Path, read_changes: &impl Fn(&Path) -> std::io::Result<bool>) -> bool {
        match std::fs::symlink_metadata(root) {
            Err(e) if e.kind() == ErrorKind::NotFound => return true,
            Ok(metadata) if metadata.file_type().is_dir() => {}
            _ => return false,
        }
        if !absent(&root.join("contract.toml")) {
            return false;
        }
        let changes = root.join("changes");
        match std::fs::symlink_metadata(&changes) {
            Err(e) if e.kind() == ErrorKind::NotFound => true,
            Ok(metadata) if metadata.file_type().is_dir() => {
                read_changes(&changes).unwrap_or(false)
            }
            _ => false,
        }
    }
    [".oss-verdict", ".verdict"]
        .iter()
        .all(|name| empty(&directory.join(name), read_changes))
}

fn no_contract_roots(directory: &Path) -> bool {
    no_contract_roots_with(directory, &|path| {
        Ok(std::fs::read_dir(path)?.next().is_none())
    })
}

/// Run a report against a disposable local store. The recorded argv remains stable.
async fn run_report(
    root: &Path,
    workspace: &Path,
    directory: &Path,
    path: &str,
    trace: &[(String, String)],
    input: &Run,
) -> anyhow::Result<Record> {
    let started_at = now();
    let before = scope::observed(workspace, directory);
    let checkout = directory.display().to_string();
    let mut environment =
        json!({"os":os(), "workingDirectory":directory.display().to_string(), "path":path});
    let mut exit_code = None;
    let mut missing_toolchain = None;
    let mut output_tail = String::new();
    let mut verdict_payload = None;
    if let Some(executable) = resolve(&input.command[0], path) {
        if before.get(&checkout).is_none_or(|revision| revision.dirty) {
            let record = Record {
                operation_id: input.operation_id.clone(),
                command: input.command.clone(),
                exit_code: None,
                missing_toolchain: None,
                revisions: before,
                environment,
                verdict_payload: None,
                output_tail: "Verdict did not run because the checkout is not clean.".into(),
                started_at,
                finished_at: now(),
            };
            store(root, &record)?;
            return Ok(record);
        }
        let temp = tempfile::tempdir()?;
        let store_url = format!("sqlite://{}", temp.path().join("verdict.db").display());
        let command = |args: &[&str]| {
            let mut c = tokio::process::Command::new(&executable);
            c.args(args)
                .current_dir(directory)
                .env_clear()
                .envs(crate::sandbox_env::command_env(
                    Some(&root.join("home")),
                    std::env::vars(),
                ))
                .envs(trace.iter().cloned())
                .env("PATH", path)
                .env("CI", "1")
                .env("OSS_VERDICT_STORE", &store_url)
                .env("XDG_CACHE_HOME", temp.path())
                .env_remove("OSS_VERDICT_SERVER")
                .env_remove("OSS_VERDICT_TOKEN")
                .kill_on_drop(true);
            c
        };
        let freeze = capture(
            &mut command(&["freeze", "--all"]),
            TIMEOUT,
            Purpose::Verdict,
        )
        .await;
        match freeze {
            Ok(Some(frozen)) if frozen.status.success() => {
                let mut judge = command(&["run", "--all", "--format", "json"]);
                let comparison = behavior::prepare(&mut judge);
                match capture(&mut judge, TIMEOUT, Purpose::Verdict).await {
                    Ok(Some(out)) => {
                        exit_code = out.status.code();
                        let Stream::Verdict {
                            text: stderr,
                            truncated,
                        } = out.stderr
                        else {
                            unreachable!()
                        };
                        let mut payload = Vec::<Value>::new();
                        // Progress and check output share stderr with JSON verdict objects.
                        let mut offset = 0;
                        while let Some(relative) = stderr[offset..].find('{') {
                            let start = offset + relative;
                            let mut stream = serde_json::Deserializer::from_str(&stderr[start..])
                                .into_iter::<Value>();
                            match stream.next() {
                                Some(Ok(value)) => {
                                    offset = start + stream.byte_offset();
                                    if value.get("decision").is_some()
                                        && value.get("obligations").is_some()
                                    {
                                        payload.push(value);
                                    }
                                }
                                _ => offset = start + 1,
                            }
                        }
                        let reports = read_reports(&temp.path().join("verdict.db")).await;
                        output_tail = report_tail(&stderr);
                        let consistent =
                            reports
                                .as_ref()
                                .and_then(Value::as_array)
                                .is_some_and(|reports| {
                                    !payload.is_empty() && reports.len() == payload.len()
                                });
                        if !truncated && consistent {
                            let mut complete = json!({"verdicts":payload, "reports":reports});
                            behavior::attach(comparison, &mut complete);
                            if complete.to_string().len() <= 900_000 {
                                verdict_payload = Some(complete);
                            } else {
                                output_tail = "Verdict evidence is too large to record.".into();
                            }
                        } else if !payload.is_empty() {
                            output_tail = "Verdict evidence could not be collected.".into();
                        }
                    }
                    Err(e) => {
                        output_tail = format!("Verdict could not run: {e}");
                    }
                    Ok(None) => {
                        output_tail = "Verdict timed out.".into();
                    }
                }
            }
            Ok(Some(out)) => {
                exit_code = out.status.code();
                let Stream::Verdict { text: stderr, .. } = out.stderr else {
                    unreachable!()
                };
                output_tail = report_tail(&stderr);
                if exit_code == Some(3)
                    && input.frozen_contract_path.is_none()
                    && no_contract_roots(directory)
                {
                    environment["verdictStatus"] = json!("no_contract");
                }
            }
            Err(e) => {
                output_tail = format!("Verdict freeze could not run: {e}");
            }
            Ok(None) => {
                output_tail = "Verdict freeze timed out.".into();
            }
        }
    } else {
        missing_toolchain = Some("oss-verdict".into());
    }
    let after = scope::observed(workspace, directory);
    let revisions = if before == after {
        before
    } else {
        BTreeMap::new()
    };
    let record = Record {
        operation_id: input.operation_id.clone(),
        command: input.command.clone(),
        exit_code,
        missing_toolchain,
        revisions,
        environment,
        verdict_payload,
        output_tail,
        started_at,
        finished_at: now(),
    };
    store(root, &record)?;
    Ok(record)
}

/// Refuse to cite a run unless it ran on committed code that still matches the
/// workspace: evidence from uncommitted changes to tracked files, or from before
/// the final change, does not validate what is delivered.
pub fn ensure_current(root: &Path, workspace: &Path, ids: &[String]) -> anyhow::Result<()> {
    let current = revisions(workspace);
    for id in ids {
        let record = load(root, id)?
            .with_context(|| format!("Validation run {id} was not recorded in this environment"))?;
        if !record.passed() {
            match &record.missing_toolchain {
                Some(tool) => bail!(
                    "Validation run {id} did not run: `{tool}` is not installed in this environment"
                ),
                None => bail!(
                    "Validation run {id} did not pass (exit code {:?})",
                    record.exit_code
                ),
            }
        }
        ensure!(
            record.revisions == current,
            "Validation run {id} ran against {:?}, but the workspace is now at {:?}; rerun validation on the current revision",
            record.revisions,
            current
        );
        let dirty: Vec<&str> = record
            .revisions
            .iter()
            .filter(|(_, r)| r.dirty)
            .map(|(path, _)| path.as_str())
            .collect();
        ensure!(
            dirty.is_empty(),
            "Validation run {id} ran with uncommitted changes in {}; commit them (and push them if the repository has a remote), then run validation again",
            dirty.join(", ")
        );
    }
    Ok(())
}

fn verdict_binary(command: &[String]) -> bool {
    command.first().is_some_and(|program| {
        program == "/sandbox/.system-agent/bin/oss-verdict"
            || program.rsplit('/').next() == Some("oss-verdict")
    })
}

fn verdict_enabled(status: &Value) -> bool {
    matches!(status["verdictMode"].as_str(), Some("report" | "enforce"))
}

fn verdict_command(command: &[String]) -> bool {
    command
        .first()
        .is_some_and(|program| program == "/sandbox/.system-agent/bin/oss-verdict")
        && command
            .get(1)
            .is_some_and(|subcommand| matches!(subcommand.as_str(), "freeze" | "run"))
}

fn verdict_contract_source(line: &str) -> Option<&str> {
    line.strip_prefix("verdict: contract source: ")
        .or_else(|| line.strip_prefix("oss-verdict: contract source: "))
}

fn verdict_hash_matches(output: &str, pin: Option<&str>) -> bool {
    let hashes: Vec<&str> = output
        .lines()
        .filter_map(|line| {
            verdict_contract_source(line)
                .and_then(|line| line.rsplit_once(" sha256:").map(|(_, hash)| hash))
        })
        .collect();
    pin.is_some_and(|pin| pin.len() == 64 && hashes.as_slice() == [pin])
}

fn frozen_contract(path: Option<&Path>) -> Option<&Path> {
    path.filter(|path| path.is_file())
}

fn missing_contract_record(input: &Run, workspace: &Path) -> Record {
    let started = now();
    Record {
        operation_id: input.operation_id.clone(),
        command: input.command.clone(),
        exit_code: None,
        missing_toolchain: None,
        revisions: revisions(workspace),
        environment: json!({"workingDirectory":input.directory.as_deref().unwrap_or(workspace).display().to_string(),"verdictTrusted":false,"outcome":"untrusted","verdictStatus":"no_contract"}),
        verdict_payload: None,
        output_tail: "no frozen contract supplied".into(),
        started_at: started,
        finished_at: now(),
    }
}

/// Tool entry: run, then record the observed execution in System.
pub async fn execute(client: StudioClient, input: Run) -> anyhow::Result<Value> {
    let binding = crate::minion::binding()?
        .filter(|b| b.kind == "thread")
        .context("Validation runs only inside a thread environment")?;
    let mut input = input;
    valid(&input)?;
    let mut scope_status = None;
    let mut verdict_pin = None;
    let mut verdict_context = None;
    if verdict_binary(&input.command) {
        let status = client.execute("team.get", json!({})).await?;
        verdict_context =
            Some(json!({"model":status["codingModel"],"harness":status["codingAgent"]}));
        if !verdict_enabled(&status) {
            return Ok(
                json!({"skipped":true,"passed":false,"note":"Verdict is off for this project."}),
            );
        }
        if scope::required(&status) && verdict_command(&input.command) {
            if input.frozen_contract_path.is_some() {
                if input.command[1] == "freeze"
                    && let Ok(saved) = scope::receipt(&status)
                {
                    let (root, _) = crate::coding::sandbox_dirs();
                    return Ok(scope::reuse_freeze_result(&root, &status, saved));
                }
                scope_status = Some(status);
            } else {
                ensure!(
                    input.command[1..] == ["run", "--all"] && status["verdictMode"] == "report",
                    "Only delivery_run can validate the accepted task contract"
                );
            }
        } else if verdict_command(&input.command)
            && status["verdictMode"] == "enforce"
            && input.command.get(1).is_some_and(|s| s == "run")
        {
            verdict_pin = status["scopeBinding"]["scope"]["contentSha256"]
                .as_str()
                .map(str::to_owned);
            if let Some(contract) = frozen_contract(input.frozen_contract_path.as_deref()) {
                input.command.push("--contract".into());
                input.command.push(contract.to_string_lossy().into_owned());
            } else {
                let (root, workspace) = crate::coding::sandbox_dirs();
                let record = missing_contract_record(&input, &workspace);
                let record = if let Some(prior) = load(&root, &input.operation_id)? {
                    ensure!(
                        prior.command == record.command
                            && prior.output_tail == record.output_tail
                            && prior.environment["workingDirectory"]
                                == record.environment["workingDirectory"],
                        "This operation ID already names a different validation command or directory"
                    );
                    prior
                } else {
                    record
                };
                store(&root, &record)?;
                let mut report = serde_json::to_value(&record)?;
                report["generation"] = json!(binding.generation);
                client.execute("team.validation", report).await?;
                return Ok(
                    json!({"passed":false,"outcome":"untrusted","outputTail":"no frozen contract supplied"}),
                );
            }
        }
    }
    let (root, workspace) = crate::coding::sandbox_dirs();
    let trace = crate::coding::validation_trace(binding.thread_id, std::env::vars());
    let mut record = run_with_scope(
        &root,
        &workspace,
        SANDBOX_PATH,
        &trace,
        &input,
        scope_status.as_ref(),
    )
    .await?;
    if let Some(context) = verdict_context {
        record.environment["model"] = context["model"].clone();
        record.environment["harness"] = context["harness"].clone();
        store(&root, &record)?;
    }
    if scope_status.is_none()
        && input.frozen_contract_path.is_some()
        && verdict_command(&input.command)
    {
        let trusted = verdict_hash_matches(&record.output_tail, verdict_pin.as_deref());
        record.environment["verdictTrusted"] = json!(trusted);
        if !trusted {
            record.environment["outcome"] = json!("untrusted");
            record.environment["reason"] =
                json!("contract hash is missing or differs from the bound scope");
        }
        store(&root, &record)?;
    }
    let mut report = serde_json::to_value(&record)?;
    report["generation"] = json!(binding.generation);
    client.execute("team.validation", report).await?;
    if scope_status.is_some() && record.command[1] == "freeze" && record.passed() {
        // Studio must have attributed the receipt to this scope before Start.
        let status = client.execute("team.get", json!({})).await?;
        let saved = scope::receipt(&status)?;
        ensure!(
            saved["environment"]["verdictStoreSha256"] == record.environment["verdictStoreSha256"],
            "The recorded freeze differs from this sandbox's snapshot"
        );
        scope::remember_freeze(&root, &status, saved);
    }
    let mut result = serde_json::to_value(&record)?;
    result["passed"] = json!(record.passed());
    result["note"] = json!(match &record.missing_toolchain {
        Some(tool) => format!(
            "`{tool}` is not installed in this thread's environment, so nothing was validated. Record that with team_progress and ask; do not complete."
        ),
        None if record.environment["memoryStop"].is_string() => {
            record.environment["memoryStop"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        }
        None if record.passed() => {
            "Recorded. Cite this operationId in team_complete validationRuns.".into()
        }
        None => "The command did not pass. Fix the cause and run validation again.".into(),
    });
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_contract_checkout(files: &[(&str, &str)]) -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        for (path, content) in files {
            let file = temp.path().join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, content).unwrap();
        }
        for args in [
            vec!["init", "-q"],
            vec!["add", "--all"],
            vec![
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-qm",
                "fixture",
            ],
        ] {
            assert!(
                std::process::Command::new("git")
                    .current_dir(temp.path())
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        temp
    }

    async fn no_contract_run_with_scope(
        temp: &tempfile::TempDir,
        frozen_contract_path: Option<PathBuf>,
    ) -> Record {
        use std::os::unix::fs::PermissionsExt;
        let bin = tempfile::tempdir().unwrap();
        let executable = bin.path().join("oss-verdict");
        std::fs::write(&executable, "#!/bin/sh\nexit 3\n").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let input = Run {
            operation_id: "report".into(),
            command: vec![
                executable.to_string_lossy().into_owned(),
                "run".into(),
                "--all".into(),
            ],
            directory: None,
            frozen_contract_path,
        };
        run_report(
            temp.path(),
            temp.path(),
            temp.path(),
            SANDBOX_PATH,
            &[],
            &input,
        )
        .await
        .unwrap()
    }

    async fn no_contract_run(temp: &tempfile::TempDir) -> Record {
        no_contract_run_with_scope(temp, None).await
    }

    #[tokio::test]
    async fn no_contract_frozen_path_cannot_be_labelled_absent() {
        let temp = no_contract_checkout(&[]);
        let record =
            no_contract_run_with_scope(&temp, Some(temp.path().join("missing-scope.md"))).await;
        assert_eq!(record.exit_code, Some(3));
        assert_ne!(record.environment["verdictStatus"], "no_contract");
    }

    const TEST_CONTRACT: &str = r#"project="sample"
thread="fixture"
version=1
[[check]]
id="check"
run="true"
[[obligation]]
id="works"
claim="works"
falsifier="fails"
check="check"
"#;

    #[tokio::test]
    async fn no_contract_scoped_failure_never_uses_report_label() {
        let temp = no_contract_checkout(&[]);
        let state = tempfile::tempdir().unwrap();
        let input = Run {
            operation_id: "scoped-failure".into(),
            command: vec![
                "/sandbox/.system-agent/bin/oss-verdict".into(),
                "run".into(),
                "--contract".into(),
                "/sandbox/knowledge/missing.md".into(),
            ],
            directory: None,
            frozen_contract_path: None,
        };
        let status =
            json!({"scopeBinding":{"scope":{"path":"missing.md","contentSha256":"a".repeat(64)}}});
        let record = run_with_scope(
            state.path(),
            temp.path(),
            SANDBOX_PATH,
            &[],
            &input,
            Some(&status),
        )
        .await
        .unwrap();
        assert!(!record.passed());
        assert_ne!(record.environment["verdictStatus"], "no_contract");
        assert!(record.output_tail.contains("accepted scope"));
    }

    #[tokio::test]
    async fn no_contract_clean_checkout_without_roots() {
        let temp = no_contract_checkout(&[]);
        let record = no_contract_run(&temp).await;
        assert_eq!(record.exit_code, Some(3), "{}", record.output_tail);
        assert_eq!(record.environment["verdictStatus"], "no_contract");
    }

    #[tokio::test]
    async fn no_contract_clean_checkout_with_contracts() {
        for root in [".oss-verdict", ".verdict"] {
            for (standing, change) in [(true, false), (false, true), (true, true)] {
                let standing_path = format!("{root}/contract.toml");
                let change_path = format!("{root}/changes/example/contract.toml");
                let mut files = Vec::new();
                if standing {
                    files.push((standing_path.as_str(), TEST_CONTRACT));
                }
                if change {
                    files.push((change_path.as_str(), TEST_CONTRACT));
                }
                let temp = no_contract_checkout(&files);
                let record = no_contract_run(&temp).await;
                assert_ne!(
                    record.environment["verdictStatus"], "no_contract",
                    "{root}: {}",
                    record.output_tail
                );
                assert_eq!(record.exit_code, Some(3));
            }
        }
        for root in [".oss-verdict", ".verdict"] {
            let standing = format!("{root}/contract.toml");
            let change = format!("{root}/changes/duplicate/contract.toml");
            let temp =
                no_contract_checkout(&[(&standing, TEST_CONTRACT), (&change, TEST_CONTRACT)]);
            assert_ne!(
                no_contract_run(&temp).await.environment["verdictStatus"],
                "no_contract"
            );
        }
        let temp = no_contract_checkout(&[
            (".oss-verdict/contract.toml", TEST_CONTRACT),
            (".verdict/contract.toml", TEST_CONTRACT),
        ]);
        assert_ne!(
            no_contract_run(&temp).await.environment["verdictStatus"],
            "no_contract"
        );
    }

    #[tokio::test]
    async fn no_contract_broken_roots_remain_errors() {
        for root in [".oss-verdict", ".verdict"] {
            for (suffix, body) in [
                ("contract.toml", "bad = ["),
                ("changes/example/contract.toml", "bad = ["),
                ("changes/example/other", "incomplete"),
                ("changes/.gitkeep", ""),
                ("changes", "not a directory"),
            ] {
                let path = format!("{root}/{suffix}");
                let temp = no_contract_checkout(&[(&path, body)]);
                let record = no_contract_run(&temp).await;
                assert_ne!(record.environment["verdictStatus"], "no_contract", "{path}");
                assert_eq!(record.exit_code, Some(3));
            }
        }
    }

    #[test]
    fn no_contract_rejects_broken_links_and_unreadable_roots() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        for name in [".oss-verdict", ".verdict"] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join(name);
            std::fs::create_dir(&root).unwrap();
            symlink("missing", root.join("contract.toml")).unwrap();
            assert!(!no_contract_roots(temp.path()));
            std::fs::remove_file(root.join("contract.toml")).unwrap();
            std::fs::create_dir(root.join("changes")).unwrap();
            std::fs::set_permissions(root.join("changes"), std::fs::Permissions::from_mode(0o000))
                .unwrap();
            let probe = std::fs::read_dir(root.join("changes"));
            if probe.is_err() {
                assert!(!no_contract_roots(temp.path()));
            }
            assert!(!no_contract_roots_with(temp.path(), &|_| Err(
                std::io::ErrorKind::PermissionDenied.into()
            )));
            std::fs::set_permissions(root.join("changes"), std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
    }

    #[tokio::test]
    async fn verdict_stub_reports_matching_missing_and_mismatched_hashes() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let stub = temp.path().join("verdict-stub");
        std::fs::write(&stub, "#!/bin/sh\nprintf '%s\\n' \"$1\" >&2\n").unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let pin = "a".repeat(64);
        for (id, output, expected) in [
            (
                "match",
                format!("oss-verdict: contract source: scope.md sha256:{pin}"),
                true,
            ),
            (
                "public",
                format!("verdict: contract source: scope.md sha256:{pin}"),
                true,
            ),
            (
                "duplicate",
                format!(
                    "verdict: contract source: scope.md sha256:{pin}\noss-verdict: contract source: scope.md sha256:{pin}"
                ),
                false,
            ),
            (
                "wrong_scope",
                format!(
                    "verdict: contract source: scope.md sha256:{}",
                    "b".repeat(64)
                ),
                false,
            ),
            ("missing", String::new(), false),
            (
                "mismatch",
                format!(
                    "oss-verdict: contract source: scope.md sha256:{}",
                    "b".repeat(64)
                ),
                false,
            ),
        ] {
            let input = Run {
                operation_id: id.into(),
                command: vec![stub.display().to_string(), output],
                directory: None,
                frozen_contract_path: None,
            };
            let mut record = run(temp.path(), temp.path(), SANDBOX_PATH, &[], &input)
                .await
                .unwrap();
            record.environment["verdictTrusted"] =
                json!(verdict_hash_matches(&record.output_tail, Some(&pin)));
            store(temp.path(), &record).unwrap();
            assert_eq!(load(temp.path(), id).unwrap().unwrap().passed(), expected);
        }
    }

    #[tokio::test]
    async fn report_freezes_and_captures_json_from_stderr() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let executable = temp.path().join("oss-verdict");
        let script = r#"#!/bin/sh
printf '%s\n' "$*" >> calls
printf '%s\n' "$OSS_VERDICT_STORE" >> stores
if [ "$1" = freeze ]; then
python3 - <<'PYSQL'
import os, sqlite3
c=sqlite3.connect(os.environ['OSS_VERDICT_STORE'].removeprefix('sqlite://'))
c.executescript("""
CREATE TABLE eval_contracts(id INTEGER, digest TEXT, obligations TEXT);
CREATE TABLE verdicts(id INTEGER, contract_id INTEGER, artifact_digest TEXT, decision TEXT);
CREATE TABLE verdict_obligations(id INTEGER, verdict_id INTEGER, obligation_id TEXT, state TEXT, evidence_ids TEXT, reason TEXT);
CREATE TABLE evidence(id INTEGER, contract_id INTEGER, artifact_digest TEXT, observation TEXT, limitations TEXT);
INSERT INTO eval_contracts VALUES(1,'contract-hash','[{"id":"o1","claim":"works","falsifier":"breaks"}]');
INSERT INTO verdicts VALUES(1,1,'artifact-hash','reject');
INSERT INTO verdict_obligations VALUES(1,1,'o1','contradicted','[1]',NULL);
INSERT INTO evidence VALUES(1,1,'artifact-hash','{"result":"fail","exit_code":1,"output_tail":"failed"}','[]');
""")
c.commit()
PYSQL
fi
if [ "$1" = run ]; then
  printf '%s' '{"subjects":["old","new"],"compared":1,"changed":1,"unchanged":0,"differences":[{"input":"cart","before":{"label":"Passed"},"after":{"label":"Unbound"}}],"unresolved":[]}' > "$HAMSTER_BEHAVIOR_REPORT"
  echo '{"decision":"reject","obligations":[]}' >&2
  exit 1
fi
"#;
        std::fs::write(&executable, script).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        for args in [
            &["init", "-q"][..],
            &["add", "oss-verdict"][..],
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-qm",
                "fixture",
            ][..],
        ] {
            assert!(
                std::process::Command::new("git")
                    .current_dir(temp.path())
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let input = Run {
            operation_id: "report".into(),
            command: vec![
                executable.display().to_string(),
                "run".into(),
                "--all".into(),
            ],
            directory: None,
            frozen_contract_path: None,
        };
        let record = run(temp.path(), temp.path(), SANDBOX_PATH, &[], &input)
            .await
            .unwrap();
        assert_eq!(record.exit_code, Some(1));
        let payload = record.verdict_payload.unwrap();
        assert_eq!(
            payload["behavior"]["differences"][0]["after"]["label"],
            "Unbound"
        );
        assert_eq!(payload["verdicts"][0]["decision"], "reject");
        assert_eq!(
            payload["reports"][0]["contract"]["obligations"][0]["claim"],
            "works"
        );
        assert_eq!(
            payload["reports"][0]["evidence"][0]["observation"]["output_tail"],
            "failed"
        );
        assert!(record.output_tail.contains("reject"));
        assert_eq!(
            std::fs::read_to_string(temp.path().join("calls")).unwrap(),
            "freeze --all\nrun --all --format json\n"
        );
        let stores = std::fs::read_to_string(temp.path().join("stores")).unwrap();
        let stores: Vec<_> = stores.lines().collect();
        assert_eq!(stores[0], stores[1]);
        assert!(!std::path::Path::new(stores[0].strip_prefix("sqlite://").unwrap()).exists());
    }

    #[tokio::test]
    async fn report_without_binary_is_recorded_as_missing() {
        let temp = tempfile::tempdir().unwrap();
        let input = Run {
            operation_id: "report-missing".into(),
            command: vec!["/missing/oss-verdict".into(), "run".into(), "--all".into()],
            directory: None,
            frozen_contract_path: None,
        };
        let record = run(temp.path(), temp.path(), SANDBOX_PATH, &[], &input)
            .await
            .unwrap();
        assert_eq!(record.exit_code, None);
        assert_eq!(record.missing_toolchain.as_deref(), Some("oss-verdict"));
        assert_eq!(
            load(temp.path(), "report-missing")
                .unwrap()
                .unwrap()
                .missing_toolchain,
            record.missing_toolchain
        );
    }

    #[test]
    fn missing_frozen_contract_is_not_usable() {
        assert!(frozen_contract(None).is_none());
        let temp = tempfile::tempdir().unwrap();
        assert!(frozen_contract(Some(&temp.path().join("missing"))).is_none());
        let input = Run {
            operation_id: "missing".into(),
            command: vec!["oss-verdict".into(), "run".into()],
            directory: None,
            frozen_contract_path: None,
        };
        let record = missing_contract_record(&input, temp.path());
        assert_eq!(record.output_tail, "no frozen contract supplied");
        assert_eq!(record.environment["outcome"], "untrusted");
        assert!(!record.passed());
    }

    #[test]
    fn verdict_command_detects_direct_freeze_and_run() {
        let command = |subcommand: &str| {
            vec![
                "/sandbox/.system-agent/bin/oss-verdict".to_owned(),
                subcommand.to_owned(),
            ]
        };
        assert!(verdict_command(&command("freeze")));
        assert!(verdict_command(&command("run")));
        assert!(!verdict_command(&command("show")));
        assert!(!verdict_command(&["cargo".into(), "test".into()]));
    }

    #[test]
    fn verdict_binary_and_mode_default_off() {
        assert!(verdict_binary(&[
            "/sandbox/.system-agent/bin/oss-verdict".into(),
            "run".into()
        ]));
        assert!(verdict_binary(&[
            "/sandbox/.system-agent/bin/oss-verdict".into(),
            "show".into()
        ]));
        assert!(verdict_binary(&["oss-verdict".into(), "freeze".into()]));
        assert!(!verdict_binary(&["cargo".into(), "test".into()]));
        assert!(!verdict_enabled(&json!({})));
        assert!(!verdict_enabled(&json!({"verdictMode": null})));
        assert!(!verdict_enabled(&json!({"verdictMode": "off"})));
        assert!(!verdict_enabled(&json!({"verdictMode": "invalid"})));
        assert!(verdict_enabled(&json!({"verdictMode": "report"})));
        assert!(verdict_enabled(&json!({"verdictMode": "enforce"})));
    }

    /// Run only the test binary in a disposable cgroup, never the build.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires a dedicated 256 MiB cgroup v2 container without swap and with python3"]
    async fn memory_stop_behind_a_successful_pipe_is_not_a_pass() {
        assert_eq!(memory::limit(), Some(256 << 20));
        for name in ["memory.swap.max", "memory.oom.group"] {
            assert_eq!(
                std::fs::read_to_string(format!("/sys/fs/cgroup/{name}"))
                    .unwrap()
                    .trim(),
                "0"
            );
        }
        let temp = tempfile::tempdir().unwrap();
        let input = Run {
            operation_id: "masked-kill".into(),
            command: vec![
                "sh".into(),
                "-c".into(),
                "python3 -c 'a = bytearray(384 * 1024**2)' | cat".into(),
            ],
            directory: None,
            frozen_contract_path: None,
        };
        let root = temp.path();
        let record = tokio::time::timeout(
            Duration::from_secs(30),
            run(root, root, SANDBOX_PATH, &[], &input),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(record.environment["commandExitCode"], 0);
        assert!(!record.passed());
        assert!(
            record.environment["memoryStop"]
                .as_str()
                .unwrap()
                .contains("256 MiB")
        );
        let count = memory::kills().unwrap();
        let replay = run(root, root, SANDBOX_PATH, &[], &input).await.unwrap();
        assert_eq!(replay.environment, record.environment);
        assert_eq!(memory::kills(), Some(count));
    }

    #[tokio::test]
    async fn validation_runs_in_one_checkout_and_rejects_a_different_retry_directory() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("repos");
        let first = workspace.join("first");
        let second = workspace.join("second");
        for directory in [&first, &second] {
            std::fs::create_dir_all(directory.join(".git")).unwrap();
        }
        let input = Run {
            operation_id: "check-first".into(),
            command: vec!["pwd".into()],
            directory: Some(first.clone()),
            frozen_contract_path: None,
        };
        let record = run(temp.path(), &workspace, SANDBOX_PATH, &[], &input)
            .await
            .unwrap();
        assert!(record.passed());
        assert_eq!(
            record.environment["workingDirectory"],
            first.to_str().unwrap()
        );
        let retry = Run {
            directory: Some(second),
            ..input
        };
        assert!(
            run(temp.path(), &workspace, SANDBOX_PATH, &[], &retry)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn validation_commands_get_the_trace_context() {
        const THREAD: &str = "6f1c2a4e-0b7d-4c55-9a3e-2d8f1b6c7e90";
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("app");
        std::fs::create_dir_all(&workspace).unwrap();
        let input = Run {
            operation_id: "trace-thread".into(),
            command: vec![
                "sh".into(),
                "-c".into(),
                "printf %s \"$OSS_VERDICT_TRACE_THREAD\"".into(),
            ],
            directory: None,
            frozen_contract_path: None,
        };
        let trace = [("OSS_VERDICT_TRACE_THREAD".to_owned(), THREAD.to_owned())];
        let record = run(temp.path(), &workspace, SANDBOX_PATH, &trace, &input)
            .await
            .unwrap();
        assert!(record.passed());
        assert_eq!(record.output_tail, THREAD);
    }

    #[test]
    fn a_revision_stored_before_trees_loads_and_reports_unchanged() {
        let stored = json!({"commit": "a".repeat(40), "dirty": false});
        let revision: Revision = serde_json::from_value(stored.clone()).unwrap();
        assert!(revision.tree.is_empty());
        assert_eq!(serde_json::to_value(&revision).unwrap(), stored);
    }

    #[tokio::test]
    async fn missing_toolchain_is_read_from_not_found_exits() {
        for (script, program, expected) in [
            (
                "printf 'sh: 1: pytest: not found\\n'; exit 127",
                "sh",
                Some("pytest"),
            ),
            (
                "printf 'bash: pytest: command not found'; exit 127",
                "bash",
                Some("pytest"),
            ),
            (
                "printf '/usr/bin/python3: No module named pytest'; exit 1",
                "python3",
                Some("pytest"),
            ),
            ("printf '1 failed'; exit 1", "npm", None),
            ("printf 'No module named x'", "npm", None),
        ] {
            let mut command = tokio::process::Command::new("/bin/sh");
            command.args(["-c", script]);
            let out = capture(&mut command, Duration::from_secs(5), Purpose::Command)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(out.missing(program).as_deref(), expected);
        }
    }

    async fn reaped(pid: i32) -> bool {
        for _ in 0..100 {
            // SAFETY: WNOWAIT observes this fixture child without consuming its status.
            let result = unsafe {
                let mut status = std::mem::zeroed();
                libc::waitid(
                    libc::P_PID,
                    pid as libc::id_t,
                    &mut status,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if result == -1 {
                assert_eq!(
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(libc::ECHILD)
                );
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    #[tokio::test]
    async fn escaped_child_obeys_timeout_and_cancellation() {
        for cancelled in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let pid_path = temp.path().join("pid");
            let mut guardian = tokio::process::Command::new("/bin/cat")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .process_group(0)
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let group = i32::try_from(guardian.id().unwrap()).unwrap();
            let mut command = tokio::process::Command::new("/bin/sh");
            command.args([
                "-c",
                &format!("echo $$ > '{}'; exec /bin/sleep 30", pid_path.display()),
            ]);
            // SAFETY: the callback only joins the live, test-owned guardian group.
            unsafe {
                command.pre_exec(move || {
                    if libc::setpgid(0, group) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let mut run = Box::pin(capture(
                &mut command,
                Duration::from_millis(300),
                Purpose::Command,
            ));
            let pid = tokio::time::timeout(Duration::from_secs(1), async {
                loop {
                    if let Ok(text) = std::fs::read_to_string(&pid_path)
                        && let Ok(pid) = text.trim().parse::<i32>()
                    {
                        break pid;
                    }
                    tokio::select! {
                        result = &mut run => panic!("fixture exited before readiness: {}", result.is_ok()),
                        _ = tokio::time::sleep(Duration::from_millis(5)) => {}
                    }
                }
            })
            .await
            .unwrap();
            // SAFETY: the fixture is live and its direct child has not been reaped.
            assert_eq!(unsafe { libc::getpgid(pid) }, group);
            let result = if cancelled {
                None
            } else {
                Some(tokio::time::timeout(Duration::from_secs(2), &mut run).await)
            };
            drop(run);
            let child_reaped = reaped(pid).await;
            let guardian_survived = guardian.try_wait().unwrap().is_none();
            drop(guardian.stdin.take());
            tokio::time::timeout(Duration::from_secs(1), guardian.wait())
                .await
                .unwrap()
                .unwrap();
            eprintln!(
                "escaped cancelled={cancelled} reaped={child_reaped} guardian_survived={guardian_survived} returned={}",
                result.as_ref().is_none_or(|r| r.is_ok())
            );
            assert!(child_reaped, "escaped exact child was not reaped");
            assert!(guardian_survived, "capture signaled the guardian group");
            if let Some(result) = result {
                assert!(
                    result
                        .expect("capture exceeded deadline plus cleanup grace")
                        .unwrap()
                        .is_none()
                );
            }
        }
    }

    #[tokio::test]
    async fn pipe_eof_without_child_exit_still_obeys_the_deadline() {
        let mut command = tokio::process::Command::new("/bin/sh");
        command.args(["-c", "exec 1>&- 2>&-; exec /bin/sleep 30"]);
        assert!(
            tokio::time::timeout(
                Duration::from_secs(2),
                capture(&mut command, Duration::from_millis(100), Purpose::Command),
            )
            .await
            .expect("capture exceeded deadline plus cleanup grace")
            .unwrap()
            .is_none()
        );
    }

    /// A process that ended but is not yet reaped (a zombie). An orphan goes to the
    /// nearest subreaper, not to this test, and that one may not reap it soon.
    ///
    /// Foundry, 26 November 2026: in a delivery sandbox the workspace process controller
    /// is a subreaper that reaps only its own command, so killed fixture descendants
    /// stayed zombies and these tests exited 101 with "fixture process survived".
    fn zombie(pid: i32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit_once(')')
                .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'))
        })
    }

    async fn gone(pid: i32) -> bool {
        for _ in 0..100 {
            // SAFETY: signal zero only checks the exact fixture PID.
            if unsafe { libc::kill(pid, 0) } == -1 || zombie(pid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    #[tokio::test]
    async fn timeout_and_cancellation_stop_the_owned_child_and_descendant() {
        for cancelled in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let pids = temp.path().join("pids");
            let script = format!(
                "sleep 30 & printf '%s %s' \"$$\" \"$!\" > '{}'; wait",
                pids.display()
            );
            let mut command = tokio::process::Command::new("/bin/sh");
            command.args(["-c", &script]);
            let mut run = Box::pin(capture(
                &mut command,
                Duration::from_millis(500),
                Purpose::Command,
            ));
            let ids = loop {
                let ids: Vec<i32> = std::fs::read_to_string(&pids)
                    .unwrap_or_default()
                    .split_whitespace()
                    .filter_map(|id| id.parse().ok())
                    .collect();
                if ids.len() == 2 {
                    break ids;
                }
                tokio::select! {
                    result = &mut run => panic!("fixture exited before PID receipt: {}", result.is_ok()),
                    _ = tokio::time::sleep(Duration::from_millis(5)) => {}
                }
            };
            if cancelled {
                drop(run);
            } else {
                assert!(run.await.unwrap().is_none());
            }
            assert_eq!(ids.len(), 2);
            for pid in ids {
                assert!(gone(pid).await, "fixture process {pid} survived");
            }
        }
    }

    #[tokio::test]
    async fn child_exit_without_pipe_eof_still_obeys_the_deadline() {
        let temp = tempfile::tempdir().unwrap();
        let pid = temp.path().join("pid");
        let mut command = tokio::process::Command::new("/bin/sh");
        command.args(["-c", &format!("sleep 30 & echo $! > '{}'", pid.display())]);
        assert!(
            capture(&mut command, Duration::from_millis(500), Purpose::Command)
                .await
                .unwrap()
                .is_none()
        );
        let pid = std::fs::read_to_string(pid)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(gone(pid).await);
    }

    #[tokio::test]
    async fn drain_preserves_utf8_across_reads_and_replaces_invalid_bytes_at_eof() {
        use tokio::io::AsyncWriteExt;

        let (mut writer, reader) = tokio::io::duplex(1);
        let write = async move {
            for byte in b"A\xf0\x9f\x98\x80\0\xff\xfeZ\xf0\x9f" {
                writer.write_all(&[*byte]).await.unwrap();
            }
        };
        let (_, stream) = tokio::join!(write, drain(reader, Purpose::Command));
        let stream = stream.unwrap();
        let (tail, _) = stream.command();
        assert_eq!(
            tail.chars.iter().collect::<String>(),
            "A😀\u{fffd}\u{fffd}\u{fffd}Z\u{fffd}"
        );
    }

    #[tokio::test]
    async fn version_probe_drains_both_pipes_but_keeps_the_first_nonempty_line() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let program = temp.path().join("version-tool");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\nprintf '\\n  bounded-tool 1  \\n'; \
                 chunk='{}'; i=0; while [ \"$i\" -lt 1024 ]; do \
                 printf '%s' \"$chunk\"; printf '%s' \"$chunk\" >&2; i=$((i+1)); done",
                "x".repeat(1024)
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), version(&program))
                .await
                .expect("version probe did not drain both pipes")
                .as_deref(),
            Some("bounded-tool 1")
        );
    }
}
