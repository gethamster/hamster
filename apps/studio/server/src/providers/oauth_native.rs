//! Local subscription sign-in through the providers' unmodified native clients.
use crate::error::{AppError, AppResult};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    future::Future,
    io::Read,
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
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader, unix::AsyncFd},
    process::{Child, ChildStdin, ChildStdout, Command},
};

const START_TIMEOUT: Duration = Duration::from_secs(30);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_OUTPUT: usize = 262_144;
const MAX_AUTH: usize = 65_536;

/// The completion future owns its client process and private authentication files.
/// Dropping it cancels the entire owned process group without logging credentials.
type LoginCompletion = Pin<Box<dyn Future<Output = AppResult<BTreeMap<String, String>>> + Send>>;

pub(super) struct NativeLogin {
    pub authorization_url: String,
    pub user_code: Option<String>,
    pub completion: LoginCompletion,
}

/// Start a browser login without reading or changing the user's existing CLI login.
pub(super) async fn start(library: &str) -> AppResult<NativeLogin> {
    tokio::time::timeout(START_TIMEOUT, async {
        match library {
            "codex" => codex().await,
            "claude-code" => claude().await,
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
    let path = configured.or_else(|| {
        std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|directory| directory.join(fallback))
                .find(|path| runnable(path))
        })
    });
    path.and_then(|path| path.canonicalize().ok())
        .filter(|path| runnable(path))
        .ok_or_else(|| {
            unavailable(&format!(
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

async fn write_message(input: &mut ChildStdin, message: Value) -> AppResult<()> {
    let mut bytes = serde_json::to_vec(&message)
        .map_err(|_| unavailable("Could not initialize Codex sign-in."))?;
    bytes.push(b'\n');
    input
        .write_all(&bytes)
        .await
        .map_err(|_| unavailable("Codex sign-in stopped unexpectedly."))
}

async fn message(output: &mut BufReader<ChildStdout>) -> AppResult<Value> {
    loop {
        let mut line = Vec::new();
        loop {
            let bytes = output
                .fill_buf()
                .await
                .map_err(|_| unavailable("Could not read Codex sign-in progress."))?;
            if bytes.is_empty() {
                return Err(unavailable("Codex sign-in stopped before it completed."));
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
                break;
            }
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        return serde_json::from_slice(&line)
            .map_err(|_| unavailable("Codex sign-in returned an invalid response."));
    }
}

async fn response(output: &mut BufReader<ChildStdout>, id: i64) -> AppResult<Value> {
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

/// Read the installed client's catalog without reading the user's saved login.
pub(crate) async fn codex_models() -> AppResult<Vec<Value>> {
    tokio::time::timeout(START_TIMEOUT, async {
        let binary = executable("SYSTEM_CODEX_BINARY", "codex")?;
        let directory = private_directory()?;
        let mut command = Command::new(binary);
        command.args(["-c", "cli_auth_credentials_store=\"file\"", "app-server"])
            .current_dir(directory.path()).env("CODEX_HOME", directory.path())
            .env_remove("OPENAI_API_KEY").env_remove("CODEX_API_KEY")
            .env_remove("CODEX_ACCESS_TOKEN").env_remove("SYSTEM_CODEX_ACCESS_TOKEN")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut process = ClientProcess::spawn(command, directory)?;
        let mut input = process.child.stdin.take().ok_or_else(|| unavailable("Codex input is unavailable."))?;
        let mut output = BufReader::new(process.child.stdout.take().ok_or_else(|| unavailable("Codex output is unavailable."))?);
        write_message(&mut input, json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"system","version":env!("CARGO_PKG_VERSION")}}})).await?;
        response(&mut output, 1).await?;
        write_message(&mut input, json!({"method":"initialized"})).await?;
        write_message(&mut input, json!({"id":2,"method":"model/list","params":{"limit":100}})).await?;
        let result = response(&mut output, 2).await?;
        let models = result["data"].as_array().ok_or_else(|| unavailable("Codex returned an invalid model catalog."))?
            .iter().filter(|model| model["hidden"] != true).filter_map(|model| {
                let id = model["model"].as_str().filter(|id| !id.is_empty() && id.len()<=128)?;
                let name = model["displayName"].as_str().filter(|name| name.len()<=256).unwrap_or(id);
                Some(json!({"id":id,"name":name,"contextWindowTokens":32000}))
            }).collect();
        process.finish().await?;
        Ok(models)
    }).await.map_err(|_| unavailable("The Codex model catalog did not respond."))?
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
    let mut input = process
        .child
        .stdin
        .take()
        .ok_or_else(|| unavailable("Codex input is unavailable."))?;
    let mut output = BufReader::new(
        process
            .child
            .stdout
            .take()
            .ok_or_else(|| unavailable("Codex output is unavailable."))?,
    );
    let error_output = process
        .child
        .stderr
        .take()
        .ok_or_else(|| unavailable("Codex output is unavailable."))?;
    let errors = PrivateOutput(tokio::spawn(discard_output(error_output)));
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
            let auth_path = process.directory.path().join("auth.json");
            let file = tokio::fs::File::open(auth_path)
                .await
                .map_err(|_| unavailable("Codex did not save this sign-in."))?;
            let mut auth = String::new();
            file.take((MAX_AUTH + 1) as u64)
                .read_to_string(&mut auth)
                .await
                .map_err(|_| unavailable("Could not read this Codex sign-in."))?;
            if auth.len() > MAX_AUTH {
                return Err(unavailable("Codex sign-in data exceeds the size limit."));
            }
            process.finish().await?;
            drop(errors);
            Ok(BTreeMap::from([("authJson".to_owned(), auth)]))
        };
        tokio::time::timeout(LOGIN_TIMEOUT, complete)
            .await
            .map_err(|_| unavailable("Codex sign-in expired. Try again."))?
    });
    Ok(NativeLogin {
        authorization_url,
        user_code: Some(user_code),
        completion,
    })
}

/// Owns a capture task so cancellation also closes its pipe or PTY master.
struct PrivateOutput(tokio::task::JoinHandle<AppResult<Vec<u8>>>);

impl PrivateOutput {
    async fn finish(&mut self) -> AppResult<Vec<u8>> {
        (&mut self.0)
            .await
            .map_err(|_| unavailable("The sign-in client stopped unexpectedly."))?
    }
}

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

async fn capture_terminal(master: File) -> AppResult<Vec<u8>> {
    let terminal = async_terminal(master)?;
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 4096];
    loop {
        let mut ready = terminal
            .readable()
            .await
            .map_err(|_| unavailable("Could not read Claude sign-in progress."))?;
        match ready.try_io(|fd| fd.get_ref().read(&mut buffer)) {
            Ok(Ok(0)) => return Ok(bytes),
            // Linux PTYs report EIO after the last slave closes.
            Ok(Err(error)) if error.raw_os_error() == Some(libc::EIO) => return Ok(bytes),
            Ok(Ok(count)) if bytes.len() + count <= MAX_OUTPUT => {
                bytes.extend_from_slice(&buffer[..count])
            }
            Ok(Ok(_)) => return Err(unavailable("The sign-in client returned too much output.")),
            Ok(Err(_)) => return Err(unavailable("Could not read Claude sign-in progress.")),
            Err(_) => continue,
        }
    }
}

async fn claude() -> AppResult<NativeLogin> {
    let binary = executable("SYSTEM_CLAUDE_BINARY", "claude")?;
    let directory = private_directory()?;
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
    let (mut process, master) = spawn_terminal(command, directory)?;
    let mut output = PrivateOutput(tokio::spawn(capture_terminal(master)));
    let authorization_url = loop {
        if let Ok(value) = tokio::fs::read_to_string(&url_path).await
            && !value.is_empty()
        {
            break authorization_url(&value, CLAUDE_AUTHORIZATION_HOSTS)?;
        }
        if output.0.is_finished() {
            return Err(unavailable(
                "Claude could not open its sign-in flow. Try again.",
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let completion = Box::pin(async move {
        let complete = async {
            let bytes = output.finish().await?;
            let token = claude_token(&bytes)
                .ok_or_else(|| unavailable("Claude sign-in was not completed. Try again."))?;
            process.finish().await?;
            Ok(BTreeMap::from([("token".to_owned(), token)]))
        };
        tokio::time::timeout(LOGIN_TIMEOUT, complete)
            .await
            .map_err(|_| unavailable("Claude sign-in expired. Try again."))?
    });
    Ok(NativeLogin {
        authorization_url,
        user_code: None,
        completion,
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
