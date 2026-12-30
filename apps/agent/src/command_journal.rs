//! Stable tool-call receipts prevent shell replay after a sandbox runtime move.
use anyhow::{Context, Result, ensure};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};

const OUTPUT_LIMIT: usize = 64 * 1024 * 1024;
const MODEL_OUTPUT_LIMIT: usize = 64 * 1024;
/// The longest a shell command runs before it is stopped. A command that never ends
/// (a server started in the foreground) would otherwise hold its turn for good.
const COMMAND_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30 * 60);
/// How long output is still read after the shell has exited. A process the command left
/// running (a server, a browser) can keep the shell's output open, and the output then
/// never ends although the command did.
///
/// Foundry, 11 November 2026: `agent-browser open ... | tail -5` left a browser running
/// that held the pipe. The command's own timeouts added up to 150 seconds; the tool call
/// had no result an hour later and nothing ended the turn.
const OUTPUT_GRACE: std::time::Duration = std::time::Duration::from_secs(5);
const DEADLINE_NOTE: &str = "The command did not finish within 30 minutes and was stopped. Run a long command in the background with its output in a file (`command >file 2>&1 &`), then read the file.";
const OPEN_OUTPUT_NOTE: &str = "The command exited, but a process it started still holds its output open, so output after this point is not shown. Start a background process with its output in a file (`command >file 2>&1 &`).";

static RUNNING: AtomicU32 = AtomicU32::new(0);

/// The shell commands of this agent that have not ended. A process that a command left
/// running does not count.
pub fn running() -> u32 {
    RUNNING.load(Ordering::SeqCst)
}

/// One running command, until it is dropped, however the command's call ends.
struct Running(&'static AtomicU32);

impl Running {
    fn start(count: &'static AtomicU32) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Deserialize, Serialize)]
struct Receipt {
    version: u32,
    fingerprint: String,
    result: Option<Value>,
    error: Option<String>,
}

struct Attempt {
    path: PathBuf,
    receipt: Receipt,
    _lock: File,
}
enum Begin {
    Execute(Attempt),
    Replayed(Value),
    Interrupted(Value),
}

impl Attempt {
    fn begin(root: &Path, session: &str, call: &str, input: &Value) -> Result<Begin> {
        ensure!(
            !session.is_empty() && !call.is_empty(),
            "stable tool invocation identity required"
        );
        let key = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(session, call))?)
        );
        let directory = root.join("commands");
        fs::create_dir_all(&directory)?;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(directory.join(format!("{key}.lock")))?;
        lock.try_lock()
            .context("tool invocation is already running")?;
        let path = directory.join(format!("{key}.json"));
        let fingerprint = format!("{:x}", Sha256::digest(serde_json::to_vec(input)?));
        if path.exists() {
            let receipt: Receipt = serde_json::from_slice(&fs::read(&path)?)?;
            ensure!(
                receipt.version == 1 && receipt.fingerprint == fingerprint,
                "tool invocation arguments changed"
            );
            if let Some(result) = receipt.result {
                return Ok(Begin::Replayed(result));
            }
            if let Some(error) = receipt.error {
                anyhow::bail!("{error}");
            }
            // The original process died after its intent was durable. This call must
            // resolve as interrupted, even if the previous side effect did complete.
            let stdout = output(&path.with_extension("stdout"))?;
            let mut stderr = output(&path.with_extension("stderr"))?;
            stderr.push_str("\nCommand interrupted during sandbox replacement; it was not replayed. Inspect the preserved workspace before choosing the next command.");
            return Ok(Begin::Interrupted(
                json!({"exitCode":125,"stdout":stdout,"stderr":stderr,"truncated":false}),
            ));
        }
        let attempt = Self {
            path,
            receipt: Receipt {
                version: 1,
                fingerprint,
                result: None,
                error: None,
            },
            _lock: lock,
        };
        attempt.save()?;
        Ok(Begin::Execute(attempt))
    }
    fn save(&self) -> Result<()> {
        let temporary = self
            .path
            .with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temporary)?;
        file.write_all(&serde_json::to_vec(&self.receipt)?)?;
        file.sync_all()?;
        fs::rename(&temporary, &self.path)?;
        File::open(self.path.parent().context("receipt parent")?)?.sync_all()?;
        Ok(())
    }
    fn complete(mut self, result: &Result<Value>) -> Result<()> {
        match result {
            Ok(value) => self.receipt.result = Some(value.clone()),
            Err(error) => self.receipt.error = Some(error.to_string()),
        }
        self.save()
    }
    fn stream(&self, name: &str) -> Result<File> {
        Ok(OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.path.with_extension(name))?)
    }
}

fn output(path: &Path) -> Result<String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(e.into()),
    };
    Ok(
        String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(MODEL_OUTPUT_LIMIT)..])
            .into_owned(),
    )
}

fn root() -> Result<PathBuf> {
    let binding =
        std::env::var_os("SYSTEM_MINION_CONFIG").context("delivery sandbox binding unavailable")?;
    let binding = Path::new(&binding);
    ensure!(
        binding.is_absolute(),
        "delivery sandbox binding must be absolute"
    );
    Ok(binding
        .parent()
        .and_then(Path::parent)
        .context("delivery sandbox state directory missing")?
        .to_path_buf())
}

/// Wrap a side-effecting native tool with a receipt bound to its stable invocation ID.
pub async fn native<F, Fut>(ctx: &dyn adam::ToolContext, input: &Value, execute: F) -> Result<Value>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<Value>>,
{
    if !crate::minion::active() {
        return execute().await;
    }
    let attempt = match Attempt::begin(&root()?, &ctx.session().id, ctx.call_id(), input)? {
        Begin::Replayed(value) => return Ok(value),
        Begin::Interrupted(value) => anyhow::bail!(
            "{}",
            value["stderr"].as_str().unwrap_or("command interrupted")
        ),
        Begin::Execute(attempt) => attempt,
    };
    let result = execute().await;
    attempt.complete(&result)?;
    result
}

async fn capture(
    mut stream: adam::BoxStream<'_, Result<bytes::Bytes, adam::BoxError>>,
    mut file: File,
) -> Result<Vec<u8>> {
    let mut collected = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(anyhow::Error::from_boxed)?;
        ensure!(
            collected.len().saturating_add(chunk.len()) <= OUTPUT_LIMIT,
            "command output limit exceeded"
        );
        file.write_all(&chunk)?;
        file.sync_data()?;
        collected.extend_from_slice(&chunk);
    }
    Ok(collected)
}

/// The last [`MODEL_OUTPUT_LIMIT`] bytes of collected output, and whether more came before.
fn tail(bytes: &[u8]) -> (String, bool) {
    (
        String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(MODEL_OUTPUT_LIMIT)..])
            .into_owned(),
        bytes.len() > MODEL_OUTPUT_LIMIT,
    )
}

/// The same for output that was written to `path` but whose reading was given up.
fn tail_of(path: &Path) -> Result<(String, bool)> {
    let longer = fs::metadata(path).is_ok_and(|file| file.len() > MODEL_OUTPUT_LIMIT as u64);
    Ok((output(path)?, longer))
}

/// Waits for `process` and returns its result for the model. The wait ends at `deadline`
/// (the process is then killed and the result says so, with exit code 124 as `timeout`
/// gives), and output is read for at most `grace` after the exit. Either way the output
/// collected so far is returned: the files keep every chunk as it arrives.
async fn finish(
    process: &dyn adam::SandboxProcess,
    attempt: &Attempt,
    deadline: std::time::Duration,
    grace: std::time::Duration,
) -> Result<Value> {
    let (stdout_file, stderr_file) = (attempt.stream("stdout")?, attempt.stream("stderr")?);
    let outputs = async {
        tokio::try_join!(
            capture(process.stdout(), stdout_file),
            capture(process.stderr(), stderr_file)
        )
    };
    tokio::pin!(outputs);
    let mut read = None;
    let exited = {
        let wait = process.wait();
        let limit = tokio::time::sleep(deadline);
        tokio::pin!(wait, limit);
        loop {
            tokio::select! {
                exit = &mut wait => break Some(exit.map_err(anyhow::Error::from_boxed)?),
                done = &mut outputs, if read.is_none() => read = Some(done?),
                () = &mut limit => break None,
            }
        }
    };
    let (exit, mut note) = match exited {
        Some(exit) => (exit, None),
        None => {
            // Best effort: the result says the command was stopped either way.
            let _ = process.kill().await;
            (124, Some(DEADLINE_NOTE))
        }
    };
    if read.is_none() {
        match tokio::time::timeout(grace, &mut outputs).await {
            Ok(done) => read = Some(done?),
            Err(_) => note = note.or(Some(OPEN_OUTPUT_NOTE)),
        }
    }
    let ((stdout, long_stdout), (mut stderr, long_stderr)) = match read {
        Some((stdout, stderr)) => (tail(&stdout), tail(&stderr)),
        None => (
            tail_of(&attempt.path.with_extension("stdout"))?,
            tail_of(&attempt.path.with_extension("stderr"))?,
        ),
    };
    if let Some(note) = note {
        if !stderr.is_empty() && !stderr.ends_with('\n') {
            stderr.push('\n');
        }
        stderr.push_str(note);
    }
    Ok(
        json!({"exitCode":exit,"stdout":stdout,"stderr":stderr,"truncated":long_stdout || long_stderr}),
    )
}

/// The standard Bash schema and behavior with durable invocation receipts in minions.
pub fn bash() -> adam::Export {
    let base = adam::tools::bash();
    let mut definition = adam::ToolDefinition::new(
        format!(
            "{} A command is stopped after 30 minutes. Its result comes when it exits; a process it leaves running must write its output to a file, not to the command's output.",
            base.description
        ),
        base.input_schema,
        Arc::new(|input, ctx| {
            Box::pin(async move {
                let parsed: adam::tools::BashInput = serde_json::from_value(input.clone())
                    .map_err(|e| adam::ToolError::message(e.to_string()))?;
                let sandbox = ctx.get_sandbox().await.map_err(adam::ToolError::Other)?;
                if !crate::minion::active() {
                    let result = adam::tools::execute_bash_on_sandbox(sandbox.as_ref(), &parsed)
                        .await
                        .map_err(adam::ToolError::Other)?;
                    return Ok(adam::ToolOutcome::Value(
                        serde_json::to_value(result)
                            .map_err(|e| adam::ToolError::message(e.to_string()))?,
                    ));
                }
                let execute = async {
                    let attempt =
                        match Attempt::begin(&root()?, &ctx.session().id, ctx.call_id(), &input)? {
                            Begin::Replayed(value) | Begin::Interrupted(value) => return Ok(value),
                            Begin::Execute(attempt) => attempt,
                        };
                    let running = Running::start(&RUNNING);
                    let result = async {
                        let process = sandbox
                            .spawn(adam::SandboxSpawnOptions {
                                abort: Some(ctx.abort().clone()),
                                ..shell(
                                    parsed.command,
                                    crate::minion::thread_minion(),
                                    std::env::vars(),
                                )
                            })
                            .await
                            .map_err(anyhow::Error::from_boxed)?;
                        process
                            .close_stdin()
                            .await
                            .map_err(anyhow::Error::from_boxed)?;
                        finish(process.as_ref(), &attempt, COMMAND_DEADLINE, OUTPUT_GRACE).await
                    }
                    .await;
                    drop(running);
                    attempt.complete(&result)?;
                    result
                }
                .await;
                execute
                    .map(adam::ToolOutcome::Value)
                    .map_err(|e: anyhow::Error| crate::redaction::error(e))
            })
        }),
    );
    definition.output_schema = base.output_schema;
    definition.label = base.label;
    definition.available_in_subagents = base.available_in_subagents;
    // The receipt and the .stdout/.stderr files keep the raw output.
    adam::Export::Tool(Arc::new(crate::redaction::model_output_fenced(
        "bash", definition,
    )))
}

/// A thread minion's shell gets [`crate::sandbox_env::command_env`] with the coding `HOME`
/// and the egress trust of `agent` (normally `std::env::vars()`), the same additions
/// validation and preview make, but not their `PATH=SANDBOX_PATH` pin or `CI=1`. The team
/// workspace image has none of the toolchains the defaults name.
fn shell(
    command: String,
    thread: bool,
    agent: impl IntoIterator<Item = (String, String)>,
) -> adam::SandboxSpawnOptions {
    let mut options = adam::SandboxRunOptions::shell(command);
    if thread {
        let (root, _) = crate::coding::sandbox_dirs();
        options.env = crate::sandbox_env::command_env(Some(&root.join("home")), agent)
            .into_iter()
            .collect();
    }
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_command_counts_until_its_call_ends_even_when_that_is_given_up() {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = || COUNT.load(Ordering::SeqCst);
        let first = Running::start(&COUNT);
        let given_up = tokio::spawn(async {
            let _second = Running::start(&COUNT);
            std::future::pending::<()>().await;
        });
        while count() < 2 {
            tokio::task::yield_now().await;
        }
        given_up.abort();
        assert!(given_up.await.unwrap_err().is_cancelled());
        assert_eq!(count(), 1);
        drop(first);
        assert_eq!(count(), 0);
    }

    #[test]
    fn thread_shell_carries_home_egress_trust_and_the_sandbox_defaults() {
        let agent = || {
            [
                ("HOME", "/agent"),
                ("HTTPS_PROXY", "http://egress:3128"),
                ("SSL_CERT_FILE", "/etc/egress/ca.pem"),
                ("NODE_EXTRA_CA_CERTS", "/etc/egress/ca.pem"),
                ("GITHUB_INSTALLATION_TOKEN", "secret"),
            ]
            .map(|(key, value)| (key.to_string(), value.to_string()))
        };
        let options = shell("agent-browser open about:blank".into(), true, agent());
        assert_eq!(
            options.shell_command(),
            Some("agent-browser open about:blank")
        );
        let get = |key: &str| options.env.get(key).map(String::as_str);
        for (key, value) in crate::sandbox_env::DEFAULTS {
            assert_eq!(get(key), Some(*value), "{key}");
        }
        assert_eq!(get("HOME"), Some("/sandbox/.coding/home"));
        assert_eq!(get("HTTPS_PROXY"), Some("http://egress:3128"));
        assert_eq!(get("YARN_HTTPS_PROXY"), Some("http://egress:3128"));
        assert_eq!(get("SSL_CERT_FILE"), Some("/etc/egress/ca.pem"));
        assert_eq!(get("NODE_EXTRA_CA_CERTS"), Some("/etc/egress/ca.pem"));
        assert_eq!(get("GITHUB_INSTALLATION_TOKEN"), None);
        assert!(shell("true".into(), false, agent()).env.is_empty());
    }

    /// Waits until every call that ended in `root` has given up its lock.
    fn ended_calls_are_free(root: &Path) {
        for file in fs::read_dir(root.join("commands")).unwrap() {
            let path = file.unwrap().path();
            if path.extension().is_some_and(|kind| kind == "lock") {
                crate::test_locks::wait_until_free(&path);
            }
        }
    }

    #[test]
    fn replay_returns_receipt_but_a_new_call_can_repeat_the_same_command() {
        let root = tempfile::tempdir().unwrap();
        let input = json!({"command":"side-effect"});
        let Begin::Execute(first) =
            Attempt::begin(root.path(), "session", "call-1", &input).unwrap()
        else {
            panic!()
        };
        let result = json!({"exitCode":0,"stdout":"done","stderr":"","truncated":false});
        first.complete(&Ok(result.clone())).unwrap();
        ended_calls_are_free(root.path());
        let Begin::Replayed(replayed) =
            Attempt::begin(root.path(), "session", "call-1", &input).unwrap()
        else {
            panic!()
        };
        assert_eq!(replayed, result);
        assert!(matches!(
            Attempt::begin(root.path(), "session", "call-2", &input).unwrap(),
            Begin::Execute(_)
        ));
    }
    #[test]
    fn interrupted_call_never_reexecutes_and_keeps_partial_output() {
        let root = tempfile::tempdir().unwrap();
        let input = json!({"command":"write; docker build ."});
        let Begin::Execute(attempt) =
            Attempt::begin(root.path(), "session", "call", &input).unwrap()
        else {
            panic!()
        };
        attempt
            .stream("stdout")
            .unwrap()
            .write_all(b"already wrote file")
            .unwrap();
        drop(attempt);
        ended_calls_are_free(root.path());
        let Begin::Interrupted(result) =
            Attempt::begin(root.path(), "session", "call", &input).unwrap()
        else {
            panic!()
        };
        assert_eq!(result["exitCode"], 125);
        assert_eq!(result["stdout"], "already wrote file");
        ended_calls_are_free(root.path());
        assert!(
            Attempt::begin(
                root.path(),
                "session",
                "call",
                &json!({"command":"different"})
            )
            .is_err()
        );
    }

    /// A process whose shell exits with `exit` (never, when `None`) and whose output
    /// either ends or stays open after its first chunk, as when a child keeps the pipe.
    struct Process {
        exit: Option<i32>,
        output_ends: bool,
        killed: std::sync::atomic::AtomicBool,
    }
    type Reply<'a, T> =
        std::pin::Pin<Box<dyn std::future::Future<Output = Result<T, adam::BoxError>> + Send + 'a>>;
    impl adam::SandboxProcess for Process {
        fn stdout(&self) -> adam::BoxStream<'_, Result<bytes::Bytes, adam::BoxError>> {
            let first = futures::stream::iter([Ok(bytes::Bytes::from_static(b"started\n"))]);
            if self.output_ends {
                Box::pin(first)
            } else {
                Box::pin(first.chain(futures::stream::pending()))
            }
        }
        fn stderr(&self) -> adam::BoxStream<'_, Result<bytes::Bytes, adam::BoxError>> {
            Box::pin(futures::stream::empty())
        }
        fn write_stdin(&self, _: bytes::Bytes) -> Reply<'_, ()> {
            Box::pin(async { Ok(()) })
        }
        fn close_stdin(&self) -> Reply<'_, ()> {
            Box::pin(async { Ok(()) })
        }
        fn wait(&self) -> Reply<'_, i32> {
            Box::pin(async move {
                match self.exit {
                    Some(exit) => Ok(exit),
                    None => std::future::pending().await,
                }
            })
        }
        fn kill(&self) -> Reply<'_, ()> {
            self.killed.store(true, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
    }
    async fn finished(exit: Option<i32>, output_ends: bool) -> (Value, bool) {
        let root = tempfile::tempdir().unwrap();
        let Begin::Execute(attempt) =
            Attempt::begin(root.path(), "session", "call", &json!({"command":"x"})).unwrap()
        else {
            panic!()
        };
        let process = Process {
            exit,
            output_ends,
            killed: Default::default(),
        };
        let result = finish(&process, &attempt, COMMAND_DEADLINE, OUTPUT_GRACE)
            .await
            .unwrap();
        (
            result,
            process.killed.load(std::sync::atomic::Ordering::SeqCst),
        )
    }
    #[tokio::test(start_paused = true)]
    async fn a_command_that_exits_returns_its_output_as_before() {
        let (result, killed) = finished(Some(3), true).await;
        assert_eq!(
            result,
            json!({"exitCode":3,"stdout":"started\n","stderr":"","truncated":false})
        );
        assert!(!killed);
    }
    #[tokio::test(start_paused = true)]
    async fn output_a_left_running_process_holds_open_does_not_hold_the_turn() {
        let started = tokio::time::Instant::now();
        let (result, killed) = finished(Some(0), false).await;
        assert_eq!(started.elapsed(), OUTPUT_GRACE);
        assert_eq!(result["exitCode"], 0);
        assert_eq!(result["stdout"], "started\n");
        assert_eq!(result["stderr"], OPEN_OUTPUT_NOTE);
        // The command ended by itself: nothing is killed.
        assert!(!killed);
    }
    #[tokio::test(start_paused = true)]
    async fn a_command_that_never_ends_is_stopped_at_the_deadline_with_what_it_printed() {
        let started = tokio::time::Instant::now();
        let (result, killed) = finished(None, false).await;
        assert_eq!(started.elapsed(), COMMAND_DEADLINE + OUTPUT_GRACE);
        assert_eq!(result["exitCode"], 124);
        assert_eq!(result["stdout"], "started\n");
        assert_eq!(result["stderr"], DEADLINE_NOTE);
        assert!(killed);
    }
}
