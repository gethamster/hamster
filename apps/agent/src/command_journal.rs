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
    sync::Arc,
};

const OUTPUT_LIMIT: usize = 64 * 1024 * 1024;
const MODEL_OUTPUT_LIMIT: usize = 64 * 1024;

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
    let binding = std::env::var_os("SYSTEM_MINION_CONFIG").context("minion binding unavailable")?;
    let binding = Path::new(&binding);
    ensure!(binding.is_absolute(), "minion binding must be absolute");
    Ok(binding
        .parent()
        .and_then(Path::parent)
        .context("minion state directory missing")?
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

/// The standard Bash schema and behavior with durable invocation receipts in minions.
pub fn bash() -> adam::Export {
    let base = adam::tools::bash();
    let mut definition = adam::ToolDefinition::new(
        base.description,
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
            let attempt = match Attempt::begin(&root()?, &ctx.session().id, ctx.call_id(), &input)? {
                Begin::Replayed(value) | Begin::Interrupted(value) => return Ok(value), Begin::Execute(attempt) => attempt,
            };
            let result = async {
                let process = sandbox.spawn(adam::SandboxSpawnOptions { abort:Some(ctx.abort().clone()), ..shell(parsed.command, crate::minion::thread_minion(), std::env::vars()) }).await.map_err(anyhow::Error::from_boxed)?;
                process.close_stdin().await.map_err(anyhow::Error::from_boxed)?;
                let (stdout, stderr, exit) = tokio::try_join!(capture(process.stdout(), attempt.stream("stdout")?), capture(process.stderr(), attempt.stream("stderr")?), async { process.wait().await.map_err(anyhow::Error::from_boxed) })?;
                let truncated = stdout.len() > MODEL_OUTPUT_LIMIT || stderr.len() > MODEL_OUTPUT_LIMIT;
                Ok(json!({"exitCode":exit,"stdout":String::from_utf8_lossy(&stdout[stdout.len().saturating_sub(MODEL_OUTPUT_LIMIT)..]),"stderr":String::from_utf8_lossy(&stderr[stderr.len().saturating_sub(MODEL_OUTPUT_LIMIT)..]),"truncated":truncated}))
            }.await;
            attempt.complete(&result)?;
            result
        }.await;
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
    adam::Export::Tool(Arc::new(crate::redaction::model_output(definition)))
}

/// A thread minion's shell gets the sandbox defaults, the coding `HOME`, and the egress
/// proxy and CA from `agent` (normally `std::env::vars()`), the same additions validation
/// and preview make, but not their `PATH=SANDBOX_PATH` pin or `CI=1`. The sandbox backend
/// keeps only PATH, LANG, LC_ALL, TERM and TMPDIR, and uid 10001 has no passwd entry, so
/// without these pnpm aborts with no home directory and no download gets past the proxy.
/// The team workspace image has none of the toolchains the defaults name.
fn shell(
    command: String,
    thread: bool,
    agent: impl IntoIterator<Item = (String, String)>,
) -> adam::SandboxSpawnOptions {
    let mut options = adam::SandboxRunOptions::shell(command);
    if thread {
        let (root, _) = crate::coding::sandbox_dirs();
        options.env = crate::sandbox_env::environment()
            .iter()
            .cloned()
            .chain([("HOME".into(), root.join("home").display().to_string())])
            .chain(crate::sandbox_env::egress_trust(agent))
            .collect();
    }
    options
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let Begin::Interrupted(result) =
            Attempt::begin(root.path(), "session", "call", &input).unwrap()
        else {
            panic!()
        };
        assert_eq!(result["exitCode"], 125);
        assert_eq!(result["stdout"], "already wrote file");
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
}
