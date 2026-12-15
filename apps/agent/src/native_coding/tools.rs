//! The session's tools: a shell, file read, write and exact-string edit, and file and text
//! search with ripgrep. Their names and inputs follow Adam's tools, which the hosted model
//! already uses well, plus `edit_file`, which Adam has none of.
use super::history::{RESULT_BYTES, cap};
use adam::model::ToolSpec;
use adam_protocol::ToolResultOutput;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncReadExt;

const SHELL_TIMEOUT: Duration = Duration::from_secs(600);
const SHELL_TIMEOUT_MAX: u64 = 1800;
/// Bytes of each output stream a command keeps: its start and its end.
const STREAM_HEAD: usize = 8 * 1024;
const STREAM_TAIL: usize = 24 * 1024;
const READ_LINES: usize = 2000;
const LINE_CHARS: usize = 2000;
/// The largest file `read_file` and `edit_file` open.
const FILE_BYTES: u64 = 16 * 1024 * 1024;
const FOUND_FILES: usize = 200;

/// The session's own variables a shell command never gets: the Studio signing key, the
/// binding and the relay settings that let a process reserve and send hosted model calls.
pub(crate) const SESSION_ONLY: &[&str] = &[
    "SYSTEM_CALLBACK_SIGNING_KEY",
    "SYSTEM_AGENT_PRINCIPAL",
    "SYSTEM_MINION_CONFIG",
    "ADAM_STUDIO_TOOLS_URL",
    "SYSTEM_AGENT_MODEL_BROKER_RELAY",
    "SYSTEM_AGENT_NATIVE_BUDGETS",
    "SYSTEM_AGENT_MODEL_PROVIDER",
    "SYSTEM_AGENT_MODEL_ID",
    // OpenShell's Vertex provider, where the sandbox has no relay.
    "GOOGLE_VERTEX_AI_TOKEN",
    "GOOGLE_CLOUD_PROJECT",
    "VERTEX_AI_REGION",
];

/// The part of [`SESSION_ONLY`] only the relay route reads. Through OpenShell's Vertex
/// provider the gateway puts the credential on the request, so there the session gets none
/// of these and holds no secret.
pub(crate) const RELAY_ONLY: &[&str] = &[
    "SYSTEM_CALLBACK_SIGNING_KEY",
    "SYSTEM_AGENT_PRINCIPAL",
    "SYSTEM_MINION_CONFIG",
    "ADAM_STUDIO_TOOLS_URL",
    "SYSTEM_AGENT_NATIVE_BUDGETS",
];

/// What a coding harness's commands get beyond the sandbox defaults: Git and GitHub reach
/// their hosts with gateway placeholders, never real credentials.
const PASSED_ON: &[&str] = &[
    "PATH",
    "GIT_CONFIG_GLOBAL",
    "GH_TOKEN",
    "GITHUB_USER_TOKEN",
    "GITHUB_INSTALLATION_TOKEN",
    "GH_TELEMETRY",
    "IS_SANDBOX",
    "OSS_VERDICT_TRACE_THREAD",
];

/// The environment of the session's shell commands, from the session's own (`vars`): the
/// sandbox's scrubbed command environment (`sandbox_env::command_env`) with the session's
/// `HOME`, and only the [`PASSED_ON`] variables. Nothing in [`SESSION_ONLY`] reaches it.
pub(crate) fn shell_environment(
    vars: impl IntoIterator<Item = (String, String)>,
) -> Vec<(String, String)> {
    let vars: Vec<(String, String)> = vars.into_iter().collect();
    let home = vars
        .iter()
        .find(|(key, _)| key == "HOME")
        .map(|(_, home)| PathBuf::from(home));
    let passed = vars
        .iter()
        .filter(|(key, _)| PASSED_ON.contains(&key.as_str()))
        .cloned();
    let environment: Vec<(String, String)> =
        crate::sandbox_env::command_env(home.as_deref(), vars.clone())
            .into_iter()
            .chain(passed)
            .collect();
    debug_assert!(
        environment
            .iter()
            .all(|(key, _)| !SESSION_ONLY.contains(&key.as_str()))
    );
    environment
}

fn object(properties: Value, required: &[&str]) -> adam::JsonObject {
    json!({"type":"object","properties":properties,"required":required})
        .as_object()
        .cloned()
        .unwrap_or_default()
}

/// The tools as the model sees them.
pub(crate) fn specs() -> Vec<ToolSpec> {
    let path = |what: &str| json!({"type":"string","description":what});
    let mut specs: Vec<ToolSpec> = [
        (
            "bash",
            "Run a shell command in the workspace. Returns its exit code and the start and end of its output. It stops after timeoutSeconds (default 600).",
            object(
                json!({"command":{"type":"string","description":"The shell command."},
                    "timeoutSeconds":{"type":"integer","minimum":1,"maximum":SHELL_TIMEOUT_MAX}}),
                &["command"],
            ),
        ),
        (
            "read_file",
            "Read a text file. Each line starts with `<line>: `. Reads up to 2000 lines from offset (1-based); use offset and limit for more.",
            object(
                json!({"filePath":path("Absolute path, or a path relative to the workspace."),
                    "offset":{"type":"integer","minimum":1},"limit":{"type":"integer","minimum":1}}),
                &["filePath"],
            ),
        ),
        (
            "write_file",
            "Write a whole file, creating it and its directories or replacing it. To change part of an existing file, use edit_file.",
            object(
                json!({"filePath":path("Absolute path, or a path relative to the workspace."),
                    "content":{"type":"string"}}),
                &["filePath", "content"],
            ),
        ),
        (
            "edit_file",
            "Replace exact text in a file. oldString must occur exactly once, unless replaceAll is true. Copy it from the file without the `<line>: ` prefixes read_file adds.",
            object(
                json!({"filePath":path("Absolute path, or a path relative to the workspace."),
                    "oldString":{"type":"string"},"newString":{"type":"string"},
                    "replaceAll":{"type":"boolean"}}),
                &["filePath", "oldString", "newString"],
            ),
        ),
        (
            "glob",
            "Find files whose path matches a glob pattern, such as **/*.rs. Ignored files (.gitignore) are left out.",
            object(
                json!({"pattern":{"type":"string"},"path":path("Directory to search. Default: the workspace.")}),
                &["pattern"],
            ),
        ),
        (
            "grep",
            "Search file contents with a regular expression (ripgrep). Returns matching lines with file and line number.",
            object(
                json!({"pattern":{"type":"string"},"path":path("File or directory to search. Default: the workspace."),
                    "include":{"type":"string","description":"Glob of files to search, such as *.rs."}}),
                &["pattern"],
            ),
        ),
    ]
    .into_iter()
    .map(|(name, description, schema)| ToolSpec::function(name, Some(description.into()), schema))
    .collect();
    specs.extend(crate::web_research::tools().into_iter().map(|tool| {
        ToolSpec::function(
            tool["name"].as_str().unwrap().to_owned(),
            tool["description"].as_str().map(str::to_owned),
            tool["inputSchema"].as_object().unwrap().clone(),
        )
    }));
    specs
}

/// A tool's result for the model.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Output {
    pub(crate) value: Value,
    pub(crate) error: bool,
}

impl Output {
    fn ok(value: Value) -> Self {
        Self {
            value,
            error: false,
        }
    }
    fn error(message: impl Into<String>) -> Self {
        Self {
            value: json!(message.into()),
            error: true,
        }
    }

    /// The result as the history keeps it, within [`RESULT_BYTES`].
    pub(crate) fn into_result(self) -> ToolResultOutput {
        match (self.error, self.value) {
            (true, Value::String(message)) => ToolResultOutput::ErrorText {
                value: cap(&message, RESULT_BYTES),
            },
            (_, value) => {
                let text = value.to_string();
                if text.len() <= RESULT_BYTES {
                    ToolResultOutput::Json { value }
                } else {
                    ToolResultOutput::Text {
                        value: cap(&text, RESULT_BYTES),
                    }
                }
            }
        }
    }
}

pub(crate) struct Tools {
    workspace: PathBuf,
    environment: Vec<(String, String)>,
    /// The process group of every command this session started.
    groups: std::sync::Mutex<Vec<u32>>,
    lesson_index: PathBuf,
    lesson_state: PathBuf,
}

impl Tools {
    pub(crate) fn new(workspace: PathBuf, environment: Vec<(String, String)>) -> Self {
        Self {
            workspace,
            environment,
            groups: std::sync::Mutex::default(),
            lesson_index: PathBuf::from(crate::lesson_match::DEFAULT_INDEX),
            lesson_state: PathBuf::from(crate::lesson_match::DEFAULT_STATE),
        }
    }

    #[cfg(test)]
    fn with_lesson_paths(mut self, index: PathBuf, state: PathBuf) -> Self {
        self.lesson_index = index;
        self.lesson_state = state;
        self
    }

    pub(crate) fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// One line describing a call, for its event.
    pub(crate) fn detail(name: &str, input: &Value) -> String {
        let field = match name {
            "bash" => "command",
            "glob" | "grep" => "pattern",
            "search_web" => "query",
            "fetch_url" => "url",
            _ => "filePath",
        };
        input[field].as_str().unwrap_or_default().to_owned()
    }

    fn path(&self, input: &Value, field: &str) -> Result<PathBuf, Output> {
        match input[field].as_str().filter(|path| !path.is_empty()) {
            Some(path) => Ok(self.workspace.join(path)),
            None => Err(Output::error(format!("{field} is missing."))),
        }
    }

    /// Runs one call. `cancel` stops a running command; the call then reports it stopped.
    pub(crate) async fn run(
        &self,
        name: &str,
        input: &Value,
        cancel: &adam::CancelToken,
    ) -> Output {
        let result = match name {
            "search_web" | "fetch_url" => crate::web_research::call(name, input)
                .await
                .map(Output::ok)
                .map_err(|error| Output::error(error.to_string())),
            "bash" => self.bash(input, cancel).await,
            "read_file" => self.read(input),
            "write_file" => self.write(input),
            "edit_file" => self.edit(input),
            "glob" => self.glob(input, cancel).await,
            "grep" => self.grep(input, cancel).await,
            other => Err(Output::error(format!(
                "There is no tool named {other}. Use one of: bash, read_file, write_file, edit_file, glob, grep, search_web, fetch_url."
            ))),
        };
        result.unwrap_or_else(|error| error)
    }

    fn command(&self, program: &str) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(program);
        command
            .current_dir(&self.workspace)
            .env_clear()
            .envs(self.environment.iter().map(|(key, value)| (key, value)))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        command
    }

    async fn bash(&self, input: &Value, cancel: &adam::CancelToken) -> Result<Output, Output> {
        let script = input["command"]
            .as_str()
            .filter(|command| !command.trim().is_empty())
            .ok_or_else(|| Output::error("command is missing."))?;
        let timeout = input["timeoutSeconds"]
            .as_u64()
            .map_or(SHELL_TIMEOUT, |seconds| {
                Duration::from_secs(seconds.clamp(1, SHELL_TIMEOUT_MAX))
            });
        let mut command = self.command("/bin/bash");
        command.arg("-c").arg(script);
        let ran = self.execute(command, timeout, cancel).await?;
        let mut out = json!({"exitCode":ran.code,"stdout":ran.stdout,"stderr":ran.stderr,
            "timedOut":ran.timed_out});
        let combined = format!("{}\n{}", ran.stdout, ran.stderr);
        if let Some(hint) = crate::lesson_match::match_shell_result(
            script,
            i64::from(ran.code.unwrap_or(-1)),
            &combined,
            &self.lesson_index,
            &self.lesson_state,
        ) {
            out["lessonHint"] = json!(hint);
        }
        Ok(Output::ok(out))
    }

    fn read(&self, input: &Value) -> Result<Output, Output> {
        let path = self.path(input, "filePath")?;
        let text = read_text(&path)?;
        let lines: Vec<&str> = text.split('\n').collect();
        let offset = input["offset"].as_u64().unwrap_or(1).max(1) as usize;
        let limit = input["limit"]
            .as_u64()
            .map_or(READ_LINES, |l| l as usize)
            .clamp(1, READ_LINES);
        let shown: Vec<String> = lines
            .iter()
            .enumerate()
            .skip(offset - 1)
            .take(limit)
            .map(|(index, line)| {
                let line: String = line.chars().take(LINE_CHARS).collect();
                format!("{}: {line}", index + 1)
            })
            .collect();
        let more = offset - 1 + shown.len() < lines.len();
        Ok(Output::ok(
            json!({"path":path.display().to_string(),"totalLines":lines.len(),
            "content":cap(&shown.join("\n"), RESULT_BYTES - 512),"more":more}),
        ))
    }

    fn write(&self, input: &Value) -> Result<Output, Output> {
        let path = self.path(input, "filePath")?;
        let content = input["content"]
            .as_str()
            .ok_or_else(|| Output::error("content is missing."))?;
        let existed = path.exists();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| failed("create", parent, &error))?;
        }
        std::fs::write(&path, content).map_err(|error| failed("write", &path, &error))?;
        let mut out =
            json!({"path":path.display().to_string(),"bytes":content.len(),"created":!existed});
        let rel = path.strip_prefix(&self.workspace).unwrap_or(&path);
        if let Some(hint) = crate::lesson_match::match_file_edit(
            &rel.to_string_lossy(),
            &self.lesson_index,
            &self.lesson_state,
        ) {
            out["lessonHint"] = json!(hint);
        }
        Ok(Output::ok(out))
    }

    fn edit(&self, input: &Value) -> Result<Output, Output> {
        let path = self.path(input, "filePath")?;
        let (Some(old), Some(new)) = (input["oldString"].as_str(), input["newString"].as_str())
        else {
            return Err(Output::error("oldString and newString are both required."));
        };
        let all = input["replaceAll"].as_bool().unwrap_or(false);
        let text = read_text(&path)?;
        let edited = replace(&text, old, new, all)
            .map_err(|problem| Output::error(format!("{} {problem}", path.display())))?;
        std::fs::write(&path, edited.text).map_err(|error| failed("write", &path, &error))?;
        let mut out = json!({"path":path.display().to_string(),"replacements":edited.count});
        let rel = path.strip_prefix(&self.workspace).unwrap_or(&path);
        if let Some(hint) = crate::lesson_match::match_file_edit(
            &rel.to_string_lossy(),
            &self.lesson_index,
            &self.lesson_state,
        ) {
            out["lessonHint"] = json!(hint);
        }
        Ok(Output::ok(out))
    }

    async fn glob(&self, input: &Value, cancel: &adam::CancelToken) -> Result<Output, Output> {
        let pattern = input["pattern"]
            .as_str()
            .filter(|pattern| !pattern.is_empty())
            .ok_or_else(|| Output::error("pattern is missing."))?;
        let base = self.base(input);
        let mut command = self.command("rg");
        command
            .args(["--files", "--hidden", "--glob", "!.git", "--glob", pattern])
            .arg(&base);
        let ran = self.execute(command, SHELL_TIMEOUT, cancel).await?;
        searched(&ran)?;
        let mut files: Vec<&str> = ran.stdout.lines().filter(|line| !line.is_empty()).collect();
        files.sort_unstable();
        let total = files.len();
        files.truncate(FOUND_FILES);
        Ok(Output::ok(
            json!({"path":base.display().to_string(),"count":total,
            "files":files,"truncated":total > FOUND_FILES || ran.truncated}),
        ))
    }

    async fn grep(&self, input: &Value, cancel: &adam::CancelToken) -> Result<Output, Output> {
        let pattern = input["pattern"]
            .as_str()
            .filter(|pattern| !pattern.is_empty())
            .ok_or_else(|| Output::error("pattern is missing."))?;
        let base = self.base(input);
        let mut command = self.command("rg");
        command.args([
            "--line-number",
            "--no-heading",
            "--color",
            "never",
            "--hidden",
            "--glob",
            "!.git",
        ]);
        if let Some(include) = input["include"].as_str().filter(|glob| !glob.is_empty()) {
            command.args(["--glob", include]);
        }
        command.arg("--regexp").arg(pattern).arg(&base);
        let ran = self.execute(command, SHELL_TIMEOUT, cancel).await?;
        searched(&ran)?;
        Ok(Output::ok(json!({"path":base.display().to_string(),
            "matches":ran.stdout.lines().count(),"content":ran.stdout,"truncated":ran.truncated})))
    }

    fn base(&self, input: &Value) -> PathBuf {
        input["path"]
            .as_str()
            .filter(|path| !path.is_empty())
            .map_or_else(|| self.workspace.clone(), |path| self.workspace.join(path))
    }
}

/// An exact-string replacement.
pub(crate) struct Edited {
    pub(crate) text: String,
    pub(crate) count: usize,
}

/// `text` with `old` replaced by `new`: once, where `old` occurs exactly once, or everywhere
/// when `all`. `Err` says what to change in the call.
pub(crate) fn replace(text: &str, old: &str, new: &str, all: bool) -> Result<Edited, String> {
    if old.is_empty() {
        return Err(
            "oldString is empty. To create or replace a whole file, use write_file.".into(),
        );
    }
    if old == new {
        return Err("oldString and newString are the same, so nothing changes.".into());
    }
    let count = text.matches(old).count();
    match count {
        0 => Err("does not contain oldString. Read the file again and copy the exact text, without the `<line>: ` prefixes.".into()),
        1 => Ok(Edited { text: text.replacen(old, new, 1), count }),
        _ if all => Ok(Edited { text: text.replace(old, new), count }),
        _ => Err(format!(
            "contains oldString {count} times. Add surrounding lines so it occurs once, or set replaceAll to true."
        )),
    }
}

fn failed(action: &str, path: &Path, error: &std::io::Error) -> Output {
    Output::error(format!("Could not {action} {}: {error}.", path.display()))
}

fn read_text(path: &Path) -> Result<String, Output> {
    let metadata = std::fs::metadata(path).map_err(|error| failed("read", path, &error))?;
    if !metadata.is_file() {
        return Err(Output::error(format!("{} is not a file.", path.display())));
    }
    if metadata.len() > FILE_BYTES {
        return Err(Output::error(format!(
            "{} is larger than 16 MiB. Use bash with head, tail or sed to read part of it.",
            path.display()
        )));
    }
    let bytes = std::fs::read(path).map_err(|error| failed("read", path, &error))?;
    String::from_utf8(bytes)
        .map_err(|_| Output::error(format!("{} is not UTF-8 text.", path.display())))
}

/// ripgrep's exit codes: 0 found, 1 found nothing, 2 an error.
fn searched(ran: &Ran) -> Result<(), Output> {
    match ran.code {
        Some(0 | 1) => Ok(()),
        _ => Err(Output::error(format!(
            "The search failed: {}",
            cap(ran.stderr.trim(), 2000)
        ))),
    }
}

/// A finished command.
pub(crate) struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    timed_out: bool,
    truncated: bool,
}

/// A stream's first [`STREAM_HEAD`] and last [`STREAM_TAIL`] bytes, as read so far.
#[derive(Default)]
struct Captured {
    head: Vec<u8>,
    tail: std::collections::VecDeque<u8>,
    dropped: usize,
}

impl Captured {
    fn push(&mut self, bytes: &[u8]) {
        let into_head = bytes.len().min(STREAM_HEAD - self.head.len());
        self.head.extend_from_slice(&bytes[..into_head]);
        self.tail.extend(&bytes[into_head..]);
        let over = self.tail.len().saturating_sub(STREAM_TAIL);
        self.tail.drain(..over);
        self.dropped += over;
    }

    fn text(&self) -> (String, bool) {
        let head = String::from_utf8_lossy(&self.head).into_owned();
        let tail =
            String::from_utf8_lossy(&self.tail.iter().copied().collect::<Vec<_>>()).into_owned();
        if self.dropped == 0 {
            (head + &tail, false)
        } else {
            (
                format!("{head}\n[{} bytes left out]\n{tail}", self.dropped),
                true,
            )
        }
    }
}

type Shared = std::sync::Arc<std::sync::Mutex<Captured>>;

/// Reads `stream` into `into` until it closes.
async fn capture(mut stream: impl tokio::io::AsyncRead + Unpin, into: Shared) {
    let mut buffer = [0u8; 8192];
    while let Ok(read) = stream.read(&mut buffer).await {
        if read == 0 {
            break;
        }
        into.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(&buffer[..read]);
    }
}

/// Sends `SIGKILL` to the process group `group` leads.
fn kill_group(group: Option<u32>) {
    if let Some(group) = group.and_then(|pid| i32::try_from(pid).ok()) {
        // SAFETY: kill takes plain integers; a negative pid names the command's own group.
        unsafe { libc::kill(-group, libc::SIGKILL) };
    }
}

impl Tools {
    /// Kills every process the session's commands started and left running. A command runs
    /// in its own process group, which the supervisor's stop of the session does not reach.
    // ponytail: a group whose processes all exited is skipped by the kernel; its id could in
    // theory be reused by another group of this user before the stop. Check each group's
    // start time in /proc if that ever matters.
    pub(crate) fn stop(&self) {
        let groups = std::mem::take(
            &mut *self
                .groups
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        groups.into_iter().for_each(|group| kill_group(Some(group)));
    }

    /// Runs `command` in its own process group until it exits, `timeout` passes or `cancel`
    /// fires. A timed-out or cancelled command is killed with every process it started; a
    /// cancelled one reports the session stopped.
    async fn execute(
        &self,
        command: tokio::process::Command,
        timeout: Duration,
        cancel: &adam::CancelToken,
    ) -> Result<Ran, Output> {
        let mut command = command;
        let child = command
            .process_group(0)
            .spawn()
            .map_err(|error| Output::error(format!("The command could not start: {error}.")))?;
        if let Some(group) = child.id() {
            self.groups
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(group);
        }
        execute(child, timeout, cancel).await
    }
}

async fn execute(
    mut child: tokio::process::Child,
    timeout: Duration,
    cancel: &adam::CancelToken,
) -> Result<Ran, Output> {
    let group = child.id();
    let (out, err) = (Shared::default(), Shared::default());
    let readers = [
        tokio::spawn(capture(
            child.stdout.take().expect("piped stdout"),
            out.clone(),
        )),
        tokio::spawn(capture(
            child.stderr.take().expect("piped stderr"),
            err.clone(),
        )),
    ];
    let (code, timed_out) = tokio::select! {
        status = child.wait() => (status.ok().and_then(|status| status.code()), false),
        _ = tokio::time::sleep(timeout) => {
            kill_group(group);
            let _ = child.wait().await;
            (None, true)
        }
        _ = cancel.cancelled() => {
            kill_group(group);
            let _ = child.wait().await;
            readers.iter().for_each(tokio::task::JoinHandle::abort);
            return Err(Output::error("The session was stopped while this command ran."));
        }
    };
    // A background process the command left can hold its output open: stop reading soon
    // and keep what was read.
    for reader in readers {
        let abort = reader.abort_handle();
        if tokio::time::timeout(Duration::from_secs(2), reader)
            .await
            .is_err()
        {
            abort.abort();
        }
    }
    let snapshot = |shared: &Shared| {
        shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .text()
    };
    let ((stdout, cut_out), (stderr, cut_err)) = (snapshot(&out), snapshot(&err));
    Ok(Ran {
        code,
        stdout,
        stderr,
        timed_out,
        truncated: cut_out || cut_err,
    })
}

#[cfg(test)]
mod lesson_tests {
    use super::*;

    #[tokio::test]
    async fn native_tools_inject_area_and_error_lesson_hints_and_track_recovery() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("repo");
        std::fs::create_dir_all(&ws).unwrap();
        let index = tmp.path().join("lesson-index.json");
        let state = tmp.path().join("lessons-injected.json");
        std::fs::write(
            &index,
            serde_json::to_string(&json!({
                "revision": "rev-1",
                "count": 2,
                "lessons": [
                    {
                        "id": "9ca2cbbe-0000-4000-8000-000000000001",
                        "shortId": "9ca2cbbe",
                        "path": "lessons/sqlite-lock.md",
                        "title": "SQLite writer queue returns database is locked",
                        "paths": ["apps/studio/server"],
                        "errors": ["database is locked"],
                        "commands": [],
                        "fix": "Serialize SQLite writes through the single writer queue."
                    },
                    {
                        "id": "af1fd001-0000-4000-8000-000000000002",
                        "shortId": "af1fd001",
                        "path": "lessons/agent-area.md",
                        "title": "Native coding area note",
                        "paths": ["apps/agent/src"],
                        "errors": [],
                        "commands": [],
                        "fix": "Keep tool results compact."
                    }
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        let tools = Tools::new(ws.clone(), vec![("PATH".into(), "/usr/bin:/bin".into())])
            .with_lesson_paths(index, state.clone());
        let cancel = adam::CancelToken::new();

        // Area trigger on write_file.
        let written = tools
            .run(
                "write_file",
                &json!({"filePath": "apps/agent/src/demo.rs", "content": "fn main() {}"}),
                &cancel,
            )
            .await;
        assert!(!written.error);
        let hint = written.value["lessonHint"].as_str().expect("area hint");
        assert!(hint.contains("af1fd001"), "{hint}");

        // Error trigger on failing bash command.
        let failed = tools
            .run(
                "bash",
                &json!({"command": "echo 'Error: database is locked' >&2; exit 1"}),
                &cancel,
            )
            .await;
        let err_hint = failed.value["lessonHint"].as_str().expect("error hint");
        assert!(err_hint.contains("9ca2cbbe"), "{err_hint}");

        // Retried passing command records a recovery.
        let passed = tools
            .run(
                "bash",
                &json!({"command": "echo 'Error: database is locked' > /dev/null; exit 0"}),
                &cancel,
            )
            .await;
        assert!(passed.value.get("lessonHint").is_none());
        let (triggers, _, _) = crate::lesson_match::read_triggers(&state, 0, 0);
        assert!(
            triggers
                .iter()
                .any(|t| t["kind"] == "served" && t["via"] == "trigger:path")
        );
        assert!(
            triggers
                .iter()
                .any(|t| t["kind"] == "served" && t["via"] == "trigger:error")
        );
        assert!(
            triggers
                .iter()
                .any(|t| t["kind"] == "recovered" && t["via"] == "delivery")
        );
    }
}
