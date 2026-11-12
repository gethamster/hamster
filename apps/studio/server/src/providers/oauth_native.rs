//! Subscription sign-in through the providers' unmodified native clients, run
//! in Studio or, on a hosted installation, in a short-lived sign-in sandbox
//! ([`super::oauth_sandbox`]).
use super::oauth_sandbox::{self, Member, Placed};
use crate::error::{AppError, AppResult};
use crate::sandbox_access::{SignInCommand, SignInExec, SignInOutput};
use futures::StreamExt;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    future::Future,
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            fs::{DirBuilderExt, PermissionsExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    sync::LazyLock,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader, unix::AsyncFd},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{mpsc, oneshot},
};

const START_TIMEOUT: Duration = Duration::from_secs(30);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);
/// How long a pasted code waits for the client to accept or reject it. Past it the
/// code reads as taken: the status poll reports the token or the client's exit, and a
/// rejection that comes later ends the attempt with an error, since its new link can
/// no longer reach the member.
const CODE_TIMEOUT: Duration = Duration::from_secs(30);
/// Pause between a pasted code and its Enter, so the client ends the paste first.
const PASTE_SETTLE: Duration = Duration::from_millis(500);
const MAX_CODE: usize = 4096;
const MAX_OUTPUT: usize = 262_144;
const MAX_AUTH: usize = 65_536;

/// The completion future owns its client process and private authentication files.
/// Dropping it cancels the entire owned process group without logging credentials.
type LoginCompletion = Pin<Box<dyn Future<Output = AppResult<BTreeMap<String, String>>> + Send>>;

pub(super) struct NativeLogin {
    pub authorization_url: String,
    pub user_code: Option<String>,
    /// Set when the member pastes a code from the provider's page back into Studio.
    pub code_entry: Option<CodeEntry>,
    pub completion: LoginCompletion,
}

/// What became of a pasted code once the sign-in client read it.
pub(super) enum CodeOutcome {
    /// The client took the code; the attempt's status reports the result.
    Submitted,
    /// The client rejected the code and restarted; sign in again at `authorization_url`.
    Retry {
        authorization_url: String,
        message: &'static str,
    },
}

type CodeRequest = (String, oneshot::Sender<AppResult<CodeOutcome>>);

/// Delivers pasted codes to the sign-in client that owns the attempt, waiting up to
/// `wait` for its verdict.
pub(super) struct CodeEntry {
    codes: mpsc::Sender<CodeRequest>,
    wait: Duration,
}

impl CodeEntry {
    pub(super) async fn submit(&self, code: String) -> AppResult<CodeOutcome> {
        let (reply, outcome) = oneshot::channel();
        self.codes
            .send((code, reply))
            .await
            .map_err(|_| unavailable("This sign-in has stopped. Start again."))?;
        match tokio::time::timeout(self.wait, outcome).await {
            Ok(Ok(result)) => result,
            // The client closed or is still working; the status poll reports the result.
            _ => Ok(CodeOutcome::Submitted),
        }
    }
}

/// A sign-in that runs its client in a sandbox placed for `attempt`.
pub(super) struct SandboxStart {
    pub pool: sqlx::PgPool,
    pub attempt: uuid::Uuid,
    pub member: Member,
}

/// Start a browser login without reading or changing the user's existing CLI login.
/// `hosted` means the member's browser cannot reach a loopback listener on this host.
/// With `sandbox`, the client runs in a sign-in sandbox instead of in Studio.
pub(super) async fn start(
    library: &str,
    hosted: bool,
    sandbox: Option<SandboxStart>,
) -> AppResult<NativeLogin> {
    let limit = if sandbox.is_some() {
        oauth_sandbox::START_TIMEOUT
    } else {
        START_TIMEOUT
    };
    tokio::time::timeout(limit, async {
        match (library, sandbox) {
            ("codex", None) => codex().await,
            ("codex", Some(sandbox)) => codex_in_sandbox(sandbox).await,
            ("claude-code", None) => {
                let binary = executable("SYSTEM_CLAUDE_BINARY", "claude")?;
                claude(binary, hosted, CODE_TIMEOUT).await
            }
            ("claude-code", Some(sandbox)) => claude_in_sandbox(sandbox, CODE_TIMEOUT).await,
            _ => Err(AppError::Invalid(
                "This provider has no native sign-in flow.".into(),
            )),
        }
    })
    .await
    .map_err(|_| unavailable("The sign-in client did not start. Try again."))?
}

fn unavailable(message: &str) -> AppError {
    AppError::Unavailable(message.to_owned())
}

fn executable(setting: &str, fallback: &str) -> AppResult<PathBuf> {
    let runnable = |path: &Path| {
        path.metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    };
    let configured = std::env::var_os(setting).map(PathBuf::from);
    // The pinned client ships beside Studio: `/usr/local/bin` in the image, `studio/bin` in
    // the native payload.
    let shipped = || {
        let studio = std::env::current_exe().ok()?;
        Some(studio.parent()?.join(fallback)).filter(|path| runnable(path))
    };
    let path = configured.or_else(shipped).or_else(|| {
        std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|directory| directory.join(fallback))
                .find(|path| runnable(path))
        })
    });
    path.and_then(|path| path.canonicalize().ok())
        .filter(|path| runnable(path))
        .ok_or_else(|| {
            AppError::NotConfigured(format!(
                "Install {fallback} on this System host to sign in."
            ))
        })
}

struct PrivateDirectory(PathBuf);

impl PrivateDirectory {
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for PrivateDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn private_directory() -> AppResult<PrivateDirectory> {
    let path = std::env::temp_dir().join(format!("system-provider-login-{}", uuid::Uuid::new_v4()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .map_err(|_| unavailable("Could not prepare private sign-in storage."))?;
    Ok(PrivateDirectory(path))
}

fn private_script(directory: &Path, name: &str, content: &[u8]) -> AppResult<PathBuf> {
    let path = directory.join(name);
    std::fs::write(&path, content)
        .and_then(|()| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)))
        .map_err(|_| unavailable("Could not prepare the sign-in client."))?;
    Ok(path)
}

/// Hosts `claude setup-token` may send the member to. Claude Code 2.1.3xx moved
/// sign-in to `claude.com/cai/oauth/authorize`; older clients use the others.
const CLAUDE_AUTHORIZATION_HOSTS: &[&str] = &[
    "claude.com",
    "claude.ai",
    "console.anthropic.com",
    "platform.claude.com",
];

fn authorization_url(value: &str, hosts: &[&str]) -> AppResult<String> {
    let url = url::Url::parse(value)
        .map_err(|_| unavailable("The sign-in client returned an invalid authorization URL."))?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || !url.host_str().is_some_and(|host| hosts.contains(&host))
    {
        return Err(unavailable(
            "The sign-in client returned an unexpected authorization URL.",
        ));
    }
    Ok(url.to_string())
}

struct ClientProcess {
    child: Child,
    directory: PrivateDirectory,
    live_group: bool,
}

impl ClientProcess {
    fn spawn(mut command: Command, directory: PrivateDirectory) -> AppResult<Self> {
        command.as_std_mut().process_group(0);
        Self::spawn_owned(command, directory)
    }

    fn spawn_owned(mut command: Command, directory: PrivateDirectory) -> AppResult<Self> {
        command.kill_on_drop(true);
        let child = command.spawn().map_err(|error| {
            tracing::warn!(%error, "Could not spawn the subscription sign-in client");
            unavailable("Could not start the subscription sign-in client.")
        })?;
        Ok(Self {
            child,
            directory,
            live_group: true,
        })
    }

    fn stop_group(&mut self) {
        if self.live_group {
            if let Some(id) = self.child.id() {
                kill_owned_group(id);
            }
            self.live_group = false;
        }
    }

    async fn finish(&mut self) -> AppResult<std::process::ExitStatus> {
        // Kill before wait reaps the PID, so its process-group identity cannot be reused.
        self.stop_group();
        self.child
            .wait()
            .await
            .map_err(|_| unavailable("Could not close the sign-in client."))
    }
}

impl Drop for ClientProcess {
    fn drop(&mut self) {
        self.stop_group();
    }
}

#[allow(unsafe_code)]
fn kill_owned_group(id: u32) {
    if let Ok(id) = i32::try_from(id) {
        // SAFETY: spawn creates a distinct group with this still-unreaped child as
        // its leader. Callers stop the group before reaping and never signal it again.
        unsafe {
            libc::kill(-id, libc::SIGKILL);
        }
    }
}

/// Where Codex's app-server reads its JSON-RPC requests.
enum CodexInput {
    Local(ChildStdin),
    Sandbox(mpsc::Sender<Vec<u8>>),
}

/// Where Codex's app-server writes its JSON-RPC messages, one per line.
enum CodexOutput {
    Local(BufReader<ChildStdout>),
    Sandbox {
        output:
            futures::stream::BoxStream<'static, Result<SignInOutput, crate::sandbox_access::Error>>,
        buffer: Vec<u8>,
    },
}

async fn write_message(input: &mut CodexInput, message: Value) -> AppResult<()> {
    let mut bytes = serde_json::to_vec(&message)
        .map_err(|_| unavailable("Could not initialize Codex sign-in."))?;
    bytes.push(b'\n');
    let stopped = || unavailable("Codex sign-in stopped unexpectedly.");
    match input {
        CodexInput::Local(input) => input.write_all(&bytes).await.map_err(|_| stopped()),
        CodexInput::Sandbox(input) => input.send(bytes).await.map_err(|_| stopped()),
    }
}

/// The next line Codex printed, without its newline.
async fn line(output: &mut CodexOutput) -> AppResult<Vec<u8>> {
    let ended = || unavailable("Codex sign-in stopped before it completed.");
    let mut line = Vec::new();
    match output {
        CodexOutput::Local(output) => loop {
            let bytes = output
                .fill_buf()
                .await
                .map_err(|_| unavailable("Could not read Codex sign-in progress."))?;
            if bytes.is_empty() {
                return Err(ended());
            }
            let count = bytes
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(bytes.len(), |n| n + 1);
            if line.len() + count > MAX_OUTPUT {
                return Err(unavailable("Codex sign-in returned too much output."));
            }
            let complete = bytes[count - 1] == b'\n';
            line.extend_from_slice(&bytes[..count]);
            output.consume(count);
            if complete {
                return Ok(line);
            }
        },
        CodexOutput::Sandbox { output, buffer } => loop {
            if let Some(end) = buffer.iter().position(|byte| *byte == b'\n') {
                return Ok(buffer.drain(..=end).collect());
            }
            if buffer.len() > MAX_OUTPUT {
                return Err(unavailable("Codex sign-in returned too much output."));
            }
            match output.next().await {
                Some(Ok(SignInOutput::Stdout(bytes))) => buffer.extend_from_slice(&bytes),
                Some(Ok(SignInOutput::Stderr(_))) => {}
                Some(Ok(SignInOutput::Exit(_))) | None => return Err(ended()),
                Some(Err(_)) => {
                    return Err(unavailable("Could not read Codex sign-in progress."));
                }
            }
        },
    }
}

async fn message(output: &mut CodexOutput) -> AppResult<Value> {
    loop {
        let line = line(output).await?;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        return serde_json::from_slice(&line)
            .map_err(|_| unavailable("Codex sign-in returned an invalid response."));
    }
}

async fn response(output: &mut CodexOutput, id: i64) -> AppResult<Value> {
    loop {
        let value = message(output).await?;
        if value["id"].as_i64() == Some(id) {
            return value
                .get("result")
                .cloned()
                .ok_or_else(|| unavailable("Codex could not start this sign-in. Try again."));
        }
    }
}

async fn discard_output(output: impl AsyncRead + Unpin) -> AppResult<Vec<u8>> {
    let mut bytes = Vec::new();
    output
        .take((MAX_OUTPUT + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| unavailable("Could not read subscription sign-in progress."))?;
    if bytes.len() > MAX_OUTPUT {
        return Err(unavailable("The sign-in client returned too much output."));
    }
    Ok(bytes)
}

/// Where a sign-in sandbox keeps the Codex client's private files.
const SANDBOX_CODEX_HOME: &str = "/tmp/system-codex-sign-in";
/// Where a sign-in sandbox keeps the Claude client's private files.
const SANDBOX_CLAUDE_HOME: &str = "/tmp/system-claude-sign-in";

/// `codex app-server` in a sign-in sandbox, with its own empty `CODEX_HOME`.
fn sandbox_codex() -> SignInCommand {
    SignInCommand {
        command: vec![
            "/bin/sh".into(),
            "-c".into(),
            "umask 077 && mkdir -p \"$CODEX_HOME\" && exec /usr/local/bin/codex -c 'cli_auth_credentials_store=\"file\"' app-server".into(),
        ],
        environment: BTreeMap::from([("CODEX_HOME".to_owned(), SANDBOX_CODEX_HOME.to_owned())]),
        tty: false,
    }
}

/// The local client's pipes, or a sandbox exec's streams.
fn codex_streams(exec: SignInExec) -> (CodexInput, CodexOutput) {
    (
        CodexInput::Sandbox(exec.input),
        CodexOutput::Sandbox {
            output: exec.output,
            buffer: Vec::new(),
        },
    )
}

/// Read the installed client's catalog without reading the user's saved login.
/// With `sandbox`, the client runs in a sign-in sandbox.
pub(crate) async fn codex_models(sandbox: Option<SandboxStart>) -> AppResult<Vec<Value>> {
    let limit = if sandbox.is_some() {
        oauth_sandbox::START_TIMEOUT
    } else {
        START_TIMEOUT
    };
    tokio::time::timeout(limit, async {
        if let Some(sandbox) = sandbox {
            let mut placed = Placed::open(&sandbox.pool, sandbox.attempt, sandbox.member).await?;
            let (mut input, mut output) = codex_streams(placed.exec(sandbox_codex()).await?);
            let models = codex_catalog(&mut input, &mut output).await;
            drop((input, output));
            placed.close().await;
            return models;
        }
        let binary = executable("SYSTEM_CODEX_BINARY", "codex")?;
        let directory = private_directory()?;
        let mut command = Command::new(binary);
        command
            .args(["-c", "cli_auth_credentials_store=\"file\"", "app-server"])
            .current_dir(directory.path())
            .env("CODEX_HOME", directory.path())
            .env_remove("OPENAI_API_KEY")
            .env_remove("CODEX_API_KEY")
            .env_remove("CODEX_ACCESS_TOKEN")
            .env_remove("SYSTEM_CODEX_ACCESS_TOKEN")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut process = ClientProcess::spawn(command, directory)?;
        let mut input = CodexInput::Local(
            process
                .child
                .stdin
                .take()
                .ok_or_else(|| unavailable("Codex input is unavailable."))?,
        );
        let mut output = CodexOutput::Local(BufReader::new(
            process
                .child
                .stdout
                .take()
                .ok_or_else(|| unavailable("Codex output is unavailable."))?,
        ));
        let models = codex_catalog(&mut input, &mut output).await?;
        process.finish().await?;
        Ok(models)
    })
    .await
    .map_err(|_| unavailable("The Codex model catalog did not respond."))?
}

async fn codex_catalog(input: &mut CodexInput, output: &mut CodexOutput) -> AppResult<Vec<Value>> {
    write_message(input, json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"system","version":env!("CARGO_PKG_VERSION")}}})).await?;
    response(output, 1).await?;
    write_message(input, json!({"method":"initialized"})).await?;
    write_message(
        input,
        json!({"id":2,"method":"model/list","params":{"limit":100}}),
    )
    .await?;
    let result = response(output, 2).await?;
    Ok(result["data"]
        .as_array()
        .ok_or_else(|| unavailable("Codex returned an invalid model catalog."))?
        .iter()
        .filter(|model| model["hidden"] != true)
        .filter_map(|model| {
            let id = model["model"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 128)?;
            let name = model["displayName"]
                .as_str()
                .filter(|name| name.len() <= 256)
                .unwrap_or(id);
            Some(json!({"id":id,"name":name}))
        })
        .collect())
}

/// What a Codex sign-in runs in: a process in Studio, or a sign-in sandbox.
enum CodexHost {
    Local {
        process: ClientProcess,
        _errors: PrivateOutput,
    },
    Sandbox(Placed),
}

impl CodexHost {
    /// The `auth.json` the client saved once its sign-in completed.
    async fn saved_login(&self) -> AppResult<String> {
        let auth = match self {
            Self::Local { process, .. } => {
                let file = tokio::fs::File::open(process.directory.path().join("auth.json"))
                    .await
                    .map_err(|_| unavailable("Codex did not save this sign-in."))?;
                let mut auth = String::new();
                file.take((MAX_AUTH + 1) as u64)
                    .read_to_string(&mut auth)
                    .await
                    .map_err(|_| unavailable("Could not read this Codex sign-in."))?;
                auth
            }
            Self::Sandbox(placed) => {
                let (code, bytes) = placed
                    .capture(SignInCommand {
                        command: vec![
                            "/bin/sh".into(),
                            "-c".into(),
                            "cat \"$CODEX_HOME/auth.json\"".into(),
                        ],
                        environment: BTreeMap::from([(
                            "CODEX_HOME".to_owned(),
                            SANDBOX_CODEX_HOME.to_owned(),
                        )]),
                        tty: false,
                    })
                    .await?;
                if code != 0 {
                    return Err(unavailable("Codex did not save this sign-in."));
                }
                String::from_utf8(bytes)
                    .map_err(|_| unavailable("Could not read this Codex sign-in."))?
            }
        };
        if auth.len() > MAX_AUTH {
            return Err(unavailable("Codex sign-in data exceeds the size limit."));
        }
        Ok(auth)
    }

    async fn finish(&mut self) -> AppResult<()> {
        match self {
            Self::Local { process, .. } => process.finish().await.map(|_| ()),
            Self::Sandbox(placed) => {
                placed.close().await;
                Ok(())
            }
        }
    }
}

async fn codex() -> AppResult<NativeLogin> {
    let binary = executable("SYSTEM_CODEX_BINARY", "codex")?;
    let directory = private_directory()?;
    let mut command = Command::new(binary);
    command
        .args(["-c", "cli_auth_credentials_store=\"file\"", "app-server"])
        .current_dir(directory.path())
        .env("CODEX_HOME", directory.path())
        .env_remove("OPENAI_API_KEY")
        .env_remove("CODEX_API_KEY")
        .env_remove("CODEX_ACCESS_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut process = ClientProcess::spawn(command, directory)?;
    let input = CodexInput::Local(
        process
            .child
            .stdin
            .take()
            .ok_or_else(|| unavailable("Codex input is unavailable."))?,
    );
    let output = CodexOutput::Local(BufReader::new(
        process
            .child
            .stdout
            .take()
            .ok_or_else(|| unavailable("Codex output is unavailable."))?,
    ));
    let error_output = process
        .child
        .stderr
        .take()
        .ok_or_else(|| unavailable("Codex output is unavailable."))?;
    let errors = PrivateOutput(tokio::spawn(discard_output(error_output)));
    let host = CodexHost::Local {
        process,
        _errors: errors,
    };
    codex_login(input, output, host, LOGIN_TIMEOUT).await
}

async fn codex_in_sandbox(sandbox: SandboxStart) -> AppResult<NativeLogin> {
    let placed = Placed::open(&sandbox.pool, sandbox.attempt, sandbox.member).await?;
    let (input, output) = codex_streams(placed.exec(sandbox_codex()).await?);
    codex_login(
        input,
        output,
        CodexHost::Sandbox(placed),
        oauth_sandbox::LIFETIME,
    )
    .await
}

/// Starts Codex's device sign-in; the completion waits for it and returns `auth.json`.
async fn codex_login(
    mut input: CodexInput,
    mut output: CodexOutput,
    mut host: CodexHost,
    window: Duration,
) -> AppResult<NativeLogin> {
    write_message(&mut input, json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"system","version":env!("CARGO_PKG_VERSION")}}})).await?;
    response(&mut output, 1).await?;
    write_message(&mut input, json!({"method":"initialized"})).await?;
    write_message(
        &mut input,
        json!({"id":2,"method":"account/login/start","params":{"type":"chatgptDeviceCode"}}),
    )
    .await?;
    let started = response(&mut output, 2).await?;
    let authorization_url = authorization_url(
        started["verificationUrl"].as_str().unwrap_or_default(),
        &["auth.openai.com"],
    )?;
    let user_code = started["userCode"]
        .as_str()
        .filter(|value| !value.is_empty() && value.len() <= 128)
        .ok_or_else(|| unavailable("Codex returned no sign-in code."))?
        .to_owned();
    let login_id = started["loginId"]
        .as_str()
        .ok_or_else(|| unavailable("Codex returned no sign-in identifier."))?
        .to_owned();
    let completion = Box::pin(async move {
        // Keep stdin open while app-server waits for device authorization.
        let _input = input;
        let complete = async {
            loop {
                let value = message(&mut output).await?;
                if value["method"] == "account/login/completed"
                    && value["params"]["loginId"] == login_id
                {
                    if value["params"]["success"] != true {
                        return Err(unavailable("Codex sign-in was not completed. Try again."));
                    }
                    break;
                }
            }
            let auth = host.saved_login().await?;
            host.finish().await?;
            Ok(BTreeMap::from([("authJson".to_owned(), auth)]))
        };
        tokio::time::timeout(window, complete)
            .await
            .map_err(|_| unavailable("Codex sign-in expired. Try again."))?
    });
    Ok(NativeLogin {
        authorization_url,
        user_code: Some(user_code),
        code_entry: None,
        completion,
    })
}

/// Owns a capture task so cancellation also closes its pipe.
struct PrivateOutput(tokio::task::JoinHandle<AppResult<Vec<u8>>>);

impl Drop for PrivateOutput {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[allow(unsafe_code)]
fn terminal() -> AppResult<(File, File)> {
    let mut master = -1;
    let mut slave = -1;
    let mut size = libc::winsize {
        ws_row: 100,
        ws_col: 4096,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: all pointers address initialized, live storage. No terminal name or
    // termios buffer is requested; successful descriptors are immediately owned.
    if unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::addr_of_mut!(size),
        )
    } != 0
    {
        return Err(unavailable(
            "Could not prepare the Claude sign-in terminal.",
        ));
    }
    // SAFETY: openpty returned two unique, open descriptors on success.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    for fd in [&master, &slave] {
        // SAFETY: the descriptor remains owned throughout this call. Close-on-exec
        // prevents either original descriptor leaking into the child process.
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            return Err(unavailable(
                "Could not protect the Claude sign-in terminal.",
            ));
        }
    }
    // SAFETY: the master is open and owned; F_GETFL/F_SETFL do not retain pointers.
    let flags = unsafe { libc::fcntl(master.as_raw_fd(), libc::F_GETFL) };
    if flags == -1
        || unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1
    {
        return Err(unavailable(
            "Could not prepare the Claude sign-in terminal.",
        ));
    }
    Ok((master.into(), slave.into()))
}

#[allow(unsafe_code)]
fn spawn_terminal(
    mut command: Command,
    directory: PrivateDirectory,
) -> AppResult<(ClientProcess, File)> {
    let (master, slave) = terminal()?;
    let input = slave
        .try_clone()
        .map_err(|_| unavailable("Could not prepare Claude input."))?;
    let error = slave
        .try_clone()
        .map_err(|_| unavailable("Could not prepare Claude output."))?;
    command
        .stdin(Stdio::from(input))
        .stdout(Stdio::from(slave))
        .stderr(Stdio::from(error));
    // SAFETY: this runs only async-signal-safe syscalls after fork. Stdio has
    // already been installed on fd 0; setsid makes this actual child the owned
    // session/group leader, and TIOCSCTTY makes its slave the controlling terminal.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1
                || libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as libc::c_ulong, 0) == -1
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok((ClientProcess::spawn_owned(command, directory)?, master))
}

#[allow(unsafe_code)]
fn async_terminal(master: File) -> AppResult<AsyncFd<File>> {
    // SAFETY: the File exclusively owns this open descriptor. The AsyncFd keeps
    // it alive, and no code can replace or close it before AsyncFd is dropped.
    unsafe { AsyncFd::register(master) }
        .map_err(|_| unavailable("Could not read Claude sign-in progress."))
}

/// The client's terminal: a local PTY master, or a sandbox exec with a terminal.
enum Pty {
    Local(AsyncFd<File>),
    Sandbox {
        input: mpsc::Sender<Vec<u8>>,
        output:
            futures::stream::BoxStream<'static, Result<SignInOutput, crate::sandbox_access::Error>>,
    },
}

/// The client's terminal and everything the client has printed so far.
struct Terminal {
    pty: Pty,
    output: Vec<u8>,
}

impl Terminal {
    fn local(master: File) -> AppResult<Self> {
        Ok(Self {
            pty: Pty::Local(async_terminal(master)?),
            output: Vec::new(),
        })
    }

    fn sandbox(exec: SignInExec) -> Self {
        Self {
            pty: Pty::Sandbox {
                input: exec.input,
                output: exec.output,
            },
            output: Vec::new(),
        }
    }

    fn append(&mut self, bytes: &[u8]) -> AppResult<bool> {
        if self.output.len() + bytes.len() > MAX_OUTPUT {
            return Err(unavailable("The sign-in client returned too much output."));
        }
        self.output.extend_from_slice(bytes);
        Ok(true)
    }

    /// Appends the next output; `false` once the client has closed its terminal.
    /// Cancel-safe: bytes are read and appended in the same poll.
    async fn read(&mut self) -> AppResult<bool> {
        let master = match &mut self.pty {
            Pty::Local(master) => master,
            Pty::Sandbox { output, .. } => {
                return match output.next().await {
                    Some(Ok(SignInOutput::Stdout(bytes) | SignInOutput::Stderr(bytes))) => {
                        self.append(&bytes)
                    }
                    Some(Ok(SignInOutput::Exit(_))) | None => Ok(false),
                    Some(Err(_)) => Err(unavailable("Could not read Claude sign-in progress.")),
                };
            }
        };
        let mut buffer = [0_u8; 4096];
        loop {
            let mut ready = master
                .readable()
                .await
                .map_err(|_| unavailable("Could not read Claude sign-in progress."))?;
            match ready.try_io(|fd| fd.get_ref().read(&mut buffer)) {
                Ok(Ok(0)) => return Ok(false),
                // Linux PTYs report EIO after the last slave closes.
                Ok(Err(error)) if error.raw_os_error() == Some(libc::EIO) => return Ok(false),
                Ok(Ok(count)) => return self.append(&buffer[..count]),
                Ok(Err(_)) => return Err(unavailable("Could not read Claude sign-in progress.")),
                Err(_) => continue,
            }
        }
    }

    /// Types `bytes` into the client's terminal.
    async fn write(&mut self, mut bytes: &[u8]) -> AppResult<()> {
        let master = match &mut self.pty {
            Pty::Local(master) => master,
            Pty::Sandbox { input, .. } => {
                return input
                    .send(bytes.to_vec())
                    .await
                    .map_err(|_| unavailable("Could not send the code to Claude."));
            }
        };
        while !bytes.is_empty() {
            let mut ready = master
                .writable()
                .await
                .map_err(|_| unavailable("Could not send the code to Claude."))?;
            match ready.try_io(|fd| fd.get_ref().write(bytes)) {
                Ok(Ok(count)) if count > 0 => bytes = &bytes[count..],
                Ok(_) => return Err(unavailable("Could not send the code to Claude.")),
                Err(_) => continue,
            }
        }
        Ok(())
    }
}

/// Where `claude setup-token` sends the member when it can also read a pasted
/// code: Claude's page shows `<code>#<state>` instead of redirecting to a
/// loopback listener this host's members may not reach.
#[derive(Debug, PartialEq)]
struct ManualLink {
    url: String,
    state: String,
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// The client hands its loopback link to `BROWSER` and prints the paste-code
/// link as an OSC 8 terminal hyperlink; returns the last such link printed.
fn claude_manual_link(output: &[u8]) -> Option<ManualLink> {
    let mut found = None;
    let mut rest = output;
    while let Some(start) = find(rest, b"\x1b]8;") {
        rest = &rest[start + 4..];
        let Some(parameters) = rest.iter().position(|byte| *byte == b';') else {
            break;
        };
        rest = &rest[parameters + 1..];
        let Some(end) = rest.iter().position(|byte| matches!(byte, 0x07 | 0x1b)) else {
            break;
        };
        if let Some(link) = std::str::from_utf8(&rest[..end]).ok().and_then(manual_link) {
            found = Some(link);
        }
        rest = &rest[end..];
    }
    found
}

fn manual_link(value: &str) -> Option<ManualLink> {
    let url = authorization_url(value, CLAUDE_AUTHORIZATION_HOSTS).ok()?;
    let parsed = url::Url::parse(&url).ok()?;
    let query = |name: &str| {
        parsed
            .query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    let redirect = url::Url::parse(&query("redirect_uri")?).ok()?;
    let state = query("state").filter(|state| !state.is_empty())?;
    (redirect.scheme() == "https").then_some(ManualLink { url, state })
}

/// Claude's page shows `<code>#<state>`; the state must match this attempt's link.
fn claude_code(value: &str, state: &str) -> AppResult<String> {
    let value = value.trim();
    let parts = value
        .split_once('#')
        .filter(|(code, pasted)| !code.is_empty() && !pasted.is_empty() && !pasted.contains('#'));
    let Some((_, pasted)) = parts
        .filter(|_| value.len() <= MAX_CODE && value.bytes().all(|byte| byte.is_ascii_graphic()))
    else {
        return Err(AppError::Invalid(
            "Paste the whole code from Claude.".into(),
        ));
    };
    if pasted != state {
        return Err(AppError::Invalid(
            "That code is from an earlier sign-in. Open sign-in again and paste the new code."
                .into(),
        ));
    }
    Ok(value.to_owned())
}

/// Claude rejected a pasted code in time to offer its new link.
const CLAUDE_CODE_REJECTED: &str =
    "Claude didn't accept that code. Open sign-in again and paste the new code.";
/// Claude rejected a pasted code after the member's wait ended, so its new link has
/// no one to reach.
const CLAUDE_CODE_REJECTED_LATE: &str = "Claude didn't accept that code. Start again.";

/// What the client printed after it read a pasted code.
enum Verdict {
    Waiting,
    Token,
    /// It rejected the code and now waits for Enter before starting over.
    Rejected,
    /// It started over with a new link.
    Restarted(ManualLink),
}

/// The client's words as a member would read them. It places words with cursor
/// movement instead of spaces and styles them inline, so raw bytes rarely contain
/// a phrase verbatim.
fn visible_text(output: &[u8]) -> String {
    let mut text = Vec::with_capacity(output.len());
    let mut index = 0;
    while index < output.len() {
        match (output[index], output.get(index + 1)) {
            (0x1b, Some(b'[')) => {
                let end = output[index + 2..]
                    .iter()
                    .position(|byte| (0x40..=0x7e).contains(byte))
                    .map_or(output.len(), |end| index + 2 + end);
                // Styling sits inside words; any other control sequence separates them.
                if output.get(end) != Some(&b'm') {
                    text.push(b' ');
                }
                index = end + 1;
            }
            (0x1b, Some(b']')) => {
                // Ends at BEL or at ESC \.
                index = output[index + 2..]
                    .iter()
                    .position(|byte| matches!(byte, 0x07 | 0x1b))
                    .map_or(output.len(), |end| {
                        index
                            + 2
                            + end
                            + if output[index + 2 + end] == 0x1b {
                                2
                            } else {
                                1
                            }
                    });
            }
            (0x1b, _) => index += 2,
            (byte, _) => {
                text.push(if byte.is_ascii_graphic() { byte } else { b' ' });
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn verdict(output: &[u8], restarting: bool) -> Verdict {
    let text = visible_text(output);
    if restarting {
        return match claude_manual_link(output) {
            Some(link) if text.contains("Paste code here") => Verdict::Restarted(link),
            _ => Verdict::Waiting,
        };
    }
    if claude_token(output).is_some() {
        Verdict::Token
    } else if text.contains("OAuth error") && text.contains("Press Enter") {
        Verdict::Rejected
    } else {
        Verdict::Waiting
    }
}

/// A pasted code waiting for the client's verdict; `from` is where its output starts.
struct Pending {
    reply: oneshot::Sender<AppResult<CodeOutcome>>,
    from: usize,
    restarting: bool,
}

async fn next_code(
    paste: &mut Option<(ManualLink, mpsc::Receiver<CodeRequest>)>,
) -> Option<CodeRequest> {
    match paste {
        Some((_, requests)) => requests.recv().await,
        None => std::future::pending().await,
    }
}

/// The `claude` version Studio pins in `provider-clients.json`, which its image build and
/// native payload place.
fn claude_pin() -> &'static str {
    static PIN: LazyLock<String> = LazyLock::new(|| {
        let pins: Value = serde_json::from_str(include_str!("../../../provider-clients.json"))
            .expect("provider-clients.json is JSON");
        pins["clients"]["claude"]["version"]
            .as_str()
            .expect("provider-clients.json pins claude's version")
            .to_owned()
    });
    &PIN
}

/// Hosted sign-in reads the pinned client's screen (its paste-code link, prompt and errors),
/// so it refuses any other `claude`: another version would fail in ways no test catches.
fn check_claude_version(succeeded: bool, reported: &[u8], at: &str) -> AppResult<()> {
    let reported = String::from_utf8_lossy(reported);
    let version = reported.split_whitespace().next().unwrap_or_default();
    let pin = claude_pin();
    if succeeded && version == pin {
        return Ok(());
    }
    tracing::warn!(
        at,
        version,
        pin,
        "Hosted Claude sign-in refused an unpinned client"
    );
    Err(AppError::NotConfigured(format!(
        "Hosted Claude sign-in needs Supabuild's pinned Claude {pin}. Point SYSTEM_CLAUDE_BINARY at it on this System host."
    )))
}

/// The sign-in sandbox's `claude` must be the pinned one too: its image is the
/// thread image, whose Claude Studio's pin follows.
async fn ensure_pinned_claude_in(placed: &Placed) -> AppResult<()> {
    let (code, stdout) = placed
        .capture(SignInCommand {
            command: vec!["/usr/local/bin/claude".into(), "--version".into()],
            environment: BTreeMap::from([(
                "CLAUDE_CONFIG_DIR".to_owned(),
                SANDBOX_CLAUDE_HOME.to_owned(),
            )]),
            tty: false,
        })
        .await?;
    check_claude_version(code == 0, &stdout, "provider sign-in sandbox")
}

async fn ensure_pinned_claude(binary: &Path, directory: &Path) -> AppResult<()> {
    let output = Command::new(binary)
        .arg("--version")
        .current_dir(directory)
        .env("CLAUDE_CONFIG_DIR", directory)
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|error| {
            tracing::warn!(%error, "Could not ask the Claude sign-in client its version");
            unavailable("Could not start the subscription sign-in client.")
        })?;
    check_claude_version(
        output.status.success(),
        &output.stdout,
        &binary.display().to_string(),
    )
}

/// What a Claude sign-in runs in: a process in Studio, or a sign-in sandbox.
enum ClaudeHost {
    Local(ClientProcess),
    Sandbox(Placed),
}

impl ClaudeHost {
    async fn finish(&mut self) -> AppResult<()> {
        match self {
            Self::Local(process) => process.finish().await.map(|_| ()),
            Self::Sandbox(placed) => {
                placed.close().await;
                Ok(())
            }
        }
    }
}

async fn claude(binary: PathBuf, hosted: bool, code_wait: Duration) -> AppResult<NativeLogin> {
    let directory = private_directory()?;
    if hosted {
        ensure_pinned_claude(&binary, directory.path()).await?;
    }
    let url_path = directory.path().join("authorization-url");
    let browser = private_script(directory.path(), "browser", b"#!/bin/sh\n[ \"$#\" -eq 1 ] || exit 1\nprintf '%s' \"$1\" > \"$SYSTEM_PROVIDER_AUTH_URL_FILE.tmp\" && mv \"$SYSTEM_PROVIDER_AUTH_URL_FILE.tmp\" \"$SYSTEM_PROVIDER_AUTH_URL_FILE\"\n")?;
    let mut command = Command::new(binary);
    command
        .arg("setup-token")
        .current_dir(directory.path())
        .env("CLAUDE_CONFIG_DIR", directory.path())
        .env("BROWSER", browser)
        .env("SYSTEM_PROVIDER_AUTH_URL_FILE", &url_path)
        .env("TERM", "xterm-256color")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN");
    let (process, master) = spawn_terminal(command, directory)?;
    let mut terminal = Terminal::local(master)?;
    let host = ClaudeHost::Local(process);
    if hosted {
        return claude_paste(terminal, host, code_wait, LOGIN_TIMEOUT).await;
    }
    let url = loop {
        if let Ok(value) = tokio::fs::read_to_string(&url_path).await
            && !value.is_empty()
        {
            break authorization_url(&value, CLAUDE_AUTHORIZATION_HOSTS)?;
        }
        if let Ok(more) = tokio::time::timeout(Duration::from_millis(100), terminal.read()).await
            && !more?
        {
            return Err(claude_closed());
        }
    };
    Ok(NativeLogin {
        authorization_url: url,
        user_code: None,
        code_entry: None,
        completion: claude_completion(terminal, host, None, LOGIN_TIMEOUT),
    })
}

/// `claude setup-token` in a sign-in sandbox: always the paste-code flow, since the
/// member's browser reaches no listener there.
async fn claude_in_sandbox(sandbox: SandboxStart, code_wait: Duration) -> AppResult<NativeLogin> {
    let placed = Placed::open(&sandbox.pool, sandbox.attempt, sandbox.member).await?;
    ensure_pinned_claude_in(&placed).await?;
    let exec = placed
        .exec(SignInCommand {
            command: vec![
                "/bin/sh".into(),
                "-c".into(),
                "umask 077 && mkdir -p \"$CLAUDE_CONFIG_DIR\" && exec /usr/local/bin/claude setup-token".into(),
            ],
            // No browser opens in the sandbox; the client then shows its paste-code link.
            environment: BTreeMap::from([
                ("CLAUDE_CONFIG_DIR".to_owned(), SANDBOX_CLAUDE_HOME.to_owned()),
                ("BROWSER".to_owned(), "/bin/true".to_owned()),
                ("TERM".to_owned(), "xterm-256color".to_owned()),
            ]),
            tty: true,
        })
        .await?;
    claude_paste(
        Terminal::sandbox(exec),
        ClaudeHost::Sandbox(placed),
        code_wait,
        oauth_sandbox::LIFETIME,
    )
    .await
}

fn claude_closed() -> AppError {
    unavailable("Claude could not open its sign-in flow. Try again.")
}

/// Waits for the client's paste-code link; the member pastes Claude's code back.
async fn claude_paste(
    mut terminal: Terminal,
    host: ClaudeHost,
    code_wait: Duration,
    window: Duration,
) -> AppResult<NativeLogin> {
    let link = loop {
        if let Some(link) = claude_manual_link(&terminal.output) {
            break link;
        }
        if !terminal.read().await? {
            return Err(claude_closed());
        }
    };
    let (codes, requests) = mpsc::channel(1);
    Ok(NativeLogin {
        authorization_url: link.url.clone(),
        user_code: None,
        code_entry: Some(CodeEntry {
            codes,
            wait: code_wait,
        }),
        completion: claude_completion(terminal, host, Some((link, requests)), window),
    })
}

/// Types pasted codes into the client, reads its verdicts, and returns its token.
fn claude_completion(
    mut terminal: Terminal,
    mut host: ClaudeHost,
    mut paste: Option<(ManualLink, mpsc::Receiver<CodeRequest>)>,
    window: Duration,
) -> LoginCompletion {
    Box::pin(async move {
        let complete = async {
            let mut pending: Option<Pending> = None;
            loop {
                tokio::select! {
                    more = terminal.read() => {
                        if !more? {
                            break;
                        }
                        let Some(waiting) = pending.as_mut() else { continue };
                        match verdict(&terminal.output[waiting.from..], waiting.restarting) {
                            Verdict::Waiting => {}
                            Verdict::Token => {
                                if let Some(waiting) = pending.take() {
                                    let _ = waiting.reply.send(Ok(CodeOutcome::Submitted));
                                }
                            }
                            Verdict::Rejected => {
                                waiting.from = terminal.output.len();
                                waiting.restarting = true;
                                terminal.write(b"\r").await?;
                            }
                            Verdict::Restarted(next) => {
                                if let (Some(waiting), Some((link, _))) = (pending.take(), paste.as_mut()) {
                                    *link = next;
                                    let retry = CodeOutcome::Retry {
                                        authorization_url: link.url.clone(),
                                        message: CLAUDE_CODE_REJECTED,
                                    };
                                    if waiting.reply.send(Ok(retry)).is_err() {
                                        return Err(AppError::Invalid(CLAUDE_CODE_REJECTED_LATE.into()));
                                    }
                                }
                            }
                        }
                    }
                    Some((code, reply)) = next_code(&mut paste), if pending.is_none() => {
                        let Some((link, _)) = paste.as_ref() else { continue };
                        match claude_code(&code, &link.state) {
                            Ok(code) => {
                                let from = terminal.output.len();
                                // Claude reads one write as a bracketed paste, so an Enter
                                // inside it becomes a newline in the field: send it alone.
                                terminal.write(code.as_bytes()).await?;
                                tokio::time::sleep(PASTE_SETTLE).await;
                                terminal.write(b"\r").await?;
                                pending = Some(Pending { reply, from, restarting: false });
                            }
                            Err(error) => {
                                let _ = reply.send(Err(error));
                            }
                        }
                    }
                }
            }
            let token = claude_token(&terminal.output)
                .ok_or_else(|| unavailable("Claude sign-in was not completed. Try again."))?;
            host.finish().await?;
            Ok(BTreeMap::from([("token".to_owned(), token)]))
        };
        tokio::time::timeout(window, complete)
            .await
            .map_err(|_| unavailable("Claude sign-in expired. Try again."))?
    })
}

fn claude_token(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    let start = text.find("sk-ant-oat01-")?;
    let token: String = text[start..]
        .chars()
        .take_while(|value| value.is_ascii_alphanumeric() || matches!(value, '-' | '_' | '.'))
        .collect();
    (token.len() > "sk-ant-oat01-".len()).then_some(token)
}

#[cfg(test)]
mod authorization_url_tests {
    use super::*;

    #[test]
    fn claude_sign_in_accepts_current_and_older_hosts_only() {
        for url in [
            "https://claude.com/cai/oauth/authorize?code=true",
            "https://claude.ai/oauth/authorize?code=true",
        ] {
            assert!(
                authorization_url(url, CLAUDE_AUTHORIZATION_HOSTS).is_ok(),
                "{url}"
            );
        }
        for url in [
            "http://claude.com/cai/oauth/authorize",
            "https://evil.claude.com.example/cai/oauth/authorize",
            "https://user@claude.com/cai/oauth/authorize",
        ] {
            assert!(
                authorization_url(url, CLAUDE_AUTHORIZATION_HOSTS).is_err(),
                "{url}"
            );
        }
    }
}

/// Writes a stand-in for `claude setup-token` that draws like 2.1.312 on a PTY: it
/// hands the loopback link to `BROWSER`, prints the paste-code link as an OSC 8
/// hyperlink and places words with cursor movement, accepts `good#<state>`, and
/// answers anything else with an OAuth error, then waits for Enter and starts over
/// with state `two`. `--version` reports the pin, as the pinned client does.
#[cfg(test)]
pub(super) fn fake_claude(directory: &Path) -> PathBuf {
    fake_claude_slow(directory, 0, 0)
}

/// [`fake_claude`] that takes `reject_after` seconds to reject a code and
/// `restart_after` seconds to offer its new link once Enter is pressed.
#[cfg(test)]
fn fake_claude_slow(directory: &Path, reject_after: u64, restart_after: u64) -> PathBuf {
    let path = directory.join("claude");
    std::fs::write(
        &path,
        r#"#!/bin/sh
[ "${1-}" = --version ] && { echo 'CLAUDE_PIN (Claude Code)'; exit 0; }
link() {
  "$BROWSER" "https://claude.com/cai/oauth/authorize?code=true&redirect_uri=http%3A%2F%2Flocalhost%3A40000%2Fcallback&state=$1"
  manual="https://claude.com/cai/oauth/authorize?code=true&redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback&state=$1"
  printf "Browser didn't open? Use the url below to sign in\r\n\033]8;id=a;%s\007%s\033]8;;\007\r\nPaste\033[8Gcode\033[13Ghere\033[18Gif\033[21Gprompted > " "$manual" "$manual"
}
state=one
link "$state"
while read -r line; do
  case "$line" in
    "good#$state") printf '\r\nsk-ant-oat01-fake_token\r\n'; exit 0 ;;
    *) sleep REJECT_DELAY; printf '\r\nOAuth error: Request failed with status code 400\r\n\033[38;5;153mPress \033[1mEnter\033[22m to retry.\033[39m\r\n'; read -r _; sleep RESTART_DELAY; state=two; link "$state" ;;
  esac
done
"#
        .replace("CLAUDE_PIN", claude_pin())
        .replace("REJECT_DELAY", &reject_after.to_string())
        .replace("RESTART_DELAY", &restart_after.to_string()),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    path
}

#[cfg(test)]
mod claude_tests {
    use super::*;

    const MANUAL: &str = "https://claude.com/cai/oauth/authorize?code=true&redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback&state=s1";

    #[test]
    fn manual_link_is_the_clients_https_redirect_hyperlink() {
        // Shaped like 2.1.312's output: a wrapped link repeats one hyperlink target.
        let output = format!(
            "Browser didn't open?\r\n\x1b]8;id=m4;{MANUAL}\x07https://claude.com/cai\x1b]8;;\x07\r\n\x1b]8;id=m4;{MANUAL}\x07/oauth\x1b]8;;\x07\r\nPaste code here if prompted > "
        );
        assert_eq!(
            claude_manual_link(output.as_bytes()),
            Some(ManualLink {
                url: MANUAL.into(),
                state: "s1".into()
            })
        );
        for target in [
            "https://claude.com/cai/oauth/authorize?redirect_uri=http%3A%2F%2Flocalhost%3A37009%2Fcallback&state=s1",
            "https://claude.com.example/cai/oauth/authorize?redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback&state=s1",
            "https://claude.com/cai/oauth/authorize?redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback",
        ] {
            let output = format!("\x1b]8;id=a;{target}\x07link\x1b]8;;\x07");
            assert_eq!(claude_manual_link(output.as_bytes()), None, "{target}");
        }
    }

    #[test]
    fn client_text_is_read_through_its_cursor_movement_and_styling() {
        let rejected = b"\x1b[2KOAuth error: Invalid code\r\n\x1b[38;5;153mPress \x1b[1mEnter\x1b[22m to retry.\x1b[39m\x1b[K";
        assert!(matches!(verdict(rejected, false), Verdict::Rejected));
        assert!(matches!(
            verdict(b"OAuth error: still deciding", false),
            Verdict::Waiting
        ));
        assert!(matches!(
            verdict(b"\r\nsk-ant-oat01-abc_123\r\n", false),
            Verdict::Token
        ));
        let restarted = format!(
            "Retrying…\r\n\x1b]8;id=b;{MANUAL}\x07link\x1b]8;;\x07\r\nPaste\x1b[8Gcode\x1b[13Ghere\x1b[18Gif\x1b[21Gprompted > "
        );
        assert!(matches!(
            verdict(restarted.as_bytes(), true),
            Verdict::Restarted(link) if link.state == "s1"
        ));
        assert!(matches!(
            verdict(&restarted.as_bytes()[..restarted.len() - 40], true),
            Verdict::Waiting
        ));
    }

    #[test]
    fn pasted_code_must_be_whole_printable_and_for_this_attempt() {
        assert_eq!(
            claude_code("  abc_-.123#s1\n", "s1").unwrap(),
            "abc_-.123#s1"
        );
        for pasted in [
            "abc",
            "#s1",
            "abc#",
            "a#b#s1",
            "abc\r#s1",
            "a\x1b[0m#s1",
            "a b#s1",
        ] {
            assert!(claude_code(pasted, "s1").is_err(), "{pasted:?}");
        }
        assert!(claude_code(&format!("{}#s1", "a".repeat(MAX_CODE)), "s1").is_err());
        let stale = claude_code("abc#s0", "s1").unwrap_err();
        assert!(matches!(stale, AppError::Invalid(message) if message.contains("earlier sign-in")));
    }

    #[tokio::test]
    async fn hosted_sign_in_types_the_pasted_code_into_the_client() {
        let directory = tempfile::tempdir().unwrap();
        let login = claude(fake_claude(directory.path()), true, CODE_TIMEOUT)
            .await
            .unwrap();
        assert!(
            login
                .authorization_url
                .contains("redirect_uri=https%3A%2F%2Fplatform.claude.com")
                && login.authorization_url.ends_with("state=one"),
            "{}",
            login.authorization_url
        );
        let entry = login.code_entry.unwrap();
        let completion = tokio::spawn(login.completion);
        assert!(matches!(
            entry.submit("good#stale".into()).await,
            Err(AppError::Invalid(_))
        ));
        // A rejected code restarts the client; the member signs in again at its new link.
        let CodeOutcome::Retry {
            authorization_url: url,
            ..
        } = entry.submit("bad#one".into()).await.unwrap()
        else {
            panic!("a rejected code must offer the client's new link");
        };
        assert!(url.ends_with("state=two"), "{url}");
        assert!(matches!(
            entry.submit("good#two".into()).await.unwrap(),
            CodeOutcome::Submitted
        ));
        let values = completion.await.unwrap().unwrap();
        assert_eq!(values["token"], "sk-ant-oat01-fake_token");
    }

    /// A short code wait so the late-verdict tests outlast it without waiting the
    /// production 30 seconds.
    const TEST_CODE_WAIT: Duration = Duration::from_secs(2);

    /// Runs a hosted sign-in whose client rejects `bad#one` and restarts with the given
    /// delays, and checks that a new link the member can no longer receive ends the attempt.
    async fn late_restart_ends_the_sign_in(reject_after: u64, restart_after: u64) {
        let directory = tempfile::tempdir().unwrap();
        let fake = fake_claude_slow(directory.path(), reject_after, restart_after);
        let login = claude(fake, true, TEST_CODE_WAIT).await.unwrap();
        let entry = login.code_entry.unwrap();
        let completion = tokio::spawn(login.completion);
        // The client is still deciding when the wait ends, so the paste reads as taken.
        assert!(matches!(
            entry.submit("bad#one".into()).await.unwrap(),
            CodeOutcome::Submitted
        ));
        // Its new link has no one to reach; the attempt's status must report that
        // rather than wait out the sign-in.
        let result = tokio::time::timeout(Duration::from_secs(20), completion)
            .await
            .expect("a late rejection must end the sign-in")
            .unwrap();
        assert!(
            matches!(&result, Err(AppError::Invalid(message)) if message == CLAUDE_CODE_REJECTED_LATE),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn a_rejection_after_the_code_wait_ends_the_sign_in_with_an_error() {
        late_restart_ends_the_sign_in(TEST_CODE_WAIT.as_secs() + 2, 0).await;
    }

    #[tokio::test]
    async fn a_restart_after_the_code_wait_ends_the_sign_in_with_an_error() {
        // The rejection arrives while the member still waits; the new link does not.
        late_restart_ends_the_sign_in(0, TEST_CODE_WAIT.as_secs() + 2).await;
    }

    #[tokio::test]
    async fn local_sign_in_keeps_the_loopback_link() {
        let directory = tempfile::tempdir().unwrap();
        let login = claude(fake_claude(directory.path()), false, CODE_TIMEOUT)
            .await
            .unwrap();
        assert!(
            login
                .authorization_url
                .contains("redirect_uri=http%3A%2F%2Flocalhost%3A40000"),
            "{}",
            login.authorization_url
        );
        assert!(login.code_entry.is_none());
    }

    #[tokio::test]
    async fn hosted_sign_in_refuses_a_client_other_than_the_pin() {
        let directory = tempfile::tempdir().unwrap();
        let fake = fake_claude(directory.path());
        let script = std::fs::read_to_string(&fake).unwrap();
        let pinned = format!("'{} (Claude Code)'", claude_pin());
        assert!(script.contains(&pinned));
        std::fs::write(&fake, script.replace(&pinned, "'0.0.0 (Claude Code)'")).unwrap();
        let refused = claude(fake.clone(), true, CODE_TIMEOUT).await.err();
        assert!(
            matches!(&refused, Some(AppError::NotConfigured(message)) if message.contains(claude_pin())),
            "{refused:?}"
        );
        // A local sign-in takes the loopback link and reads no paste-code screen.
        assert!(claude(fake, false, CODE_TIMEOUT).await.is_ok());
    }
}

#[cfg(test)]
mod sandbox_stream_tests {
    use super::*;

    fn exec(events: Vec<SignInOutput>) -> (SignInExec, mpsc::Receiver<Vec<u8>>) {
        let (input, typed) = mpsc::channel(8);
        let output = futures::stream::iter(events.into_iter().map(Ok)).boxed();
        (SignInExec { input, output }, typed)
    }

    #[tokio::test]
    async fn a_sandbox_terminal_reads_both_streams_until_exit_and_types_input() {
        let (exec, mut typed) = exec(vec![
            SignInOutput::Stdout(b"Paste code ".to_vec()),
            SignInOutput::Stderr(b"here".to_vec()),
            SignInOutput::Exit(0),
            SignInOutput::Stdout(b"after exit".to_vec()),
        ]);
        let mut terminal = Terminal::sandbox(exec);
        while terminal.read().await.expect("terminal output") {}
        assert_eq!(terminal.output, b"Paste code here");
        terminal.write(b"code#state").await.expect("typed");
        assert_eq!(typed.recv().await.expect("input"), b"code#state");
    }

    #[tokio::test]
    async fn codex_lines_from_a_sandbox_join_chunks_and_skip_stderr() {
        let (exec, _typed) = exec(vec![
            SignInOutput::Stdout(br#"{"id":1,"res"#.to_vec()),
            SignInOutput::Stderr(b"warning\n".to_vec()),
            SignInOutput::Stdout(b"ult\":{}}\n\n{\"id\":2,\"result\":{\"ok\":true}}\n".to_vec()),
            SignInOutput::Exit(0),
        ]);
        let (_input, mut output) = codex_streams(exec);
        assert_eq!(
            response(&mut output, 2).await.expect("response"),
            json!({"ok":true})
        );
        assert!(message(&mut output).await.is_err(), "the client exited");
    }
}
