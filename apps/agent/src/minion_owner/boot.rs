//! One generation's boot files: binding and derived key. They live owner-only
//! on the host until uploaded.
use super::{config::Config, state::private_file};
use crate::execution::ExecutionConfig;
use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::Value;
use std::{path::PathBuf, time::Duration};

/// The `binding.json` the in-sandbox agent validates (see `crate::minion`).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Binding {
    pub binding_id: String,
    kind: &'static str,
    thread_id: Option<String>,
    workspace_id: String,
    provider: &'static str,
    sandbox_id: String,
    sandbox_name: String,
    generation: i64,
}

const RELAY_URL: &str = "http://127.0.0.1:18786/";

fn field(activation: &Value, name: &str) -> Result<String> {
    activation[name]
        .as_str()
        .map(str::to_owned)
        .with_context(|| format!("activation omitted {name}"))
}

impl Binding {
    pub fn thread(activation: &Value, sandbox: &str, name: &str, generation: i64) -> Result<Self> {
        Ok(Self {
            binding_id: field(activation, "bindingId")?,
            kind: "thread",
            thread_id: Some(field(activation, "threadId")?),
            workspace_id: field(activation, "workspaceId")?,
            provider: "openshell",
            sandbox_id: sandbox.into(),
            sandbox_name: name.into(),
            generation,
        })
    }

    pub fn workspace(
        activation: &Value,
        project: &str,
        sandbox: &str,
        name: &str,
        generation: i64,
    ) -> Result<Self> {
        Ok(Self {
            binding_id: field(activation, "bindingId")?,
            kind: "workspace",
            thread_id: None,
            workspace_id: project.into(),
            provider: "openshell",
            sandbox_id: sandbox.into(),
            sandbox_name: name.into(),
            generation,
        })
    }
}

impl Binding {
    pub fn sandbox_id(&self) -> &str {
        &self.sandbox_id
    }
    /// The thread a minion binding serves; `None` for a team workspace.
    pub fn thread_id(&self) -> Option<&str> {
        self.thread_id.as_deref()
    }
}

/// Writes a thread's bound knowledge under `knowledge/`; returns whether any file was written.
/// Paths come from System and are checked again here so nothing escapes the directory.
pub fn write_knowledge(files: &Files, bundle: &Value) -> Result<bool> {
    let root = files.path("knowledge");
    let mut written = false;
    for file in bundle["files"].as_array().into_iter().flatten() {
        let path = file["path"].as_str().context("bundle file path")?;
        anyhow::ensure!(
            !path.is_empty()
                && !path.starts_with('/')
                && path
                    .split('/')
                    .all(|part| !part.is_empty() && part != "." && part != ".."),
            "unsafe knowledge path"
        );
        let target = root.join(path);
        std::fs::create_dir_all(target.parent().context("knowledge parent")?)?;
        std::fs::write(
            &target,
            file["content"].as_str().context("bundle file content")?,
        )?;
        written = true;
    }
    Ok(written)
}

/// Writes a thread's code checkpoint under `code/`: System's receipt and each part,
/// checked against its own digest. The entry's restore verifies the whole archive.
pub fn write_code_checkpoint(files: &Files, receipt: &Value, parts: &[Value]) -> Result<()> {
    use base64::Engine;
    use sha2::Digest;
    let count = receipt["parts"].as_u64().context("checkpoint part count")?;
    anyhow::ensure!(
        (1..=crate::code_checkpoint::MAX_PARTS as u64).contains(&count)
            && parts.len() as u64 == count,
        "checkpoint part count differs"
    );
    let root = files.path("code");
    std::fs::create_dir_all(&root)?;
    for (index, part) in parts.iter().enumerate() {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(part["data"].as_str().context("checkpoint part data")?)?;
        anyhow::ensure!(
            bytes.len() <= crate::code_checkpoint::PART_BYTES
                && Some(format!("{:x}", sha2::Sha256::digest(&bytes)).as_str())
                    == part["sha256"].as_str(),
            "checkpoint part {index} is corrupt"
        );
        std::fs::write(root.join(format!("part-{index:04}")), bytes)?;
    }
    std::fs::write(root.join("checkpoint.json"), serde_json::to_vec(receipt)?)?;
    Ok(())
}

/// A private directory of boot files, removed when dropped.
pub struct Files {
    directory: PathBuf,
    names: Vec<&'static str>,
}

impl Files {
    /// An empty private directory, for evals of what the owner places in a boot.
    #[cfg(test)]
    pub fn scratch(directory: PathBuf) -> Self {
        std::fs::create_dir_all(&directory).unwrap();
        Self {
            directory,
            names: vec![],
        }
    }
    /// Upload order; `ready` is always last.
    pub fn names(&self) -> &[&'static str] {
        &self.names
    }
    pub fn path(&self, name: &str) -> PathBuf {
        self.directory.join(name)
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

/// Single-quotes a value for the POSIX `.` in the sandbox entry script.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// Forward model selection only; the owner's broker transport and credentials stay on the host.
fn model_relay_environment(config: &ExecutionConfig) -> String {
    let provider = config.provider.name();
    [
        ("SYSTEM_AGENT_MODEL_BROKER_RELAY", "1".to_owned()),
        ("SYSTEM_AGENT_NATIVE_BUDGETS", "1".to_owned()),
        ("SYSTEM_AGENT_PROFILE", "studio".to_owned()),
        ("SYSTEM_AGENT_MODEL_PROVIDER", provider.to_owned()),
        ("SYSTEM_AGENT_MODEL_ID", config.model_id.clone()),
        (
            "SYSTEM_AGENT_CONTEXT_WINDOW_TOKENS",
            config.context_window_tokens.to_string(),
        ),
    ]
    .iter()
    .map(|(name, value)| format!("{name}={}\n", shell_quote(value)))
    .collect()
}

/// Public material the private ingress uses to verify Studio for one generation.
pub fn verifier(activation: &Value) -> Result<(String, system_identity::Principal)> {
    let key = activation["key"].as_str().context("activation key")?;
    let session = system_identity::proof::SigningKey::derive(key, "system-to-agent")?;
    Ok((
        session.public_key(),
        serde_json::from_value(activation["systemPrincipal"].clone())?,
    ))
}

/// The project's GitHub repositories (`owner/name:branch`, space separated) and
/// the git author for the member who started the thread. Names were validated
/// by Studio; anything else is dropped rather than passed to the shell.
fn repository_environment(activation: &Value) -> String {
    let safe = |value: &str, extra: &[u8]| {
        !value.is_empty()
            && value.len() <= 255
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b) || extra.contains(&b))
    };
    let repositories: Vec<String> = activation["repositories"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|repository| {
            if repository["provider"]
                .as_str()
                .is_some_and(|provider| provider != "github")
            {
                return None;
            }
            let name = repository["fullName"].as_str()?;
            let branch = repository["defaultBranch"].as_str()?;
            (safe(name, b"/") && name.matches('/').count() == 1 && safe(branch, b"/"))
                .then(|| format!("{name}:{branch}"))
        })
        .collect();
    if repositories.is_empty() {
        return String::new();
    }
    let mut environment = format!(
        "SYSTEM_REPOSITORIES={}\n",
        shell_quote(&repositories.join(" "))
    );
    let author = &activation["gitAuthor"];
    if let (Some(name), Some(email)) = (author["name"].as_str(), author["email"].as_str())
        && safe(name, b"")
        && safe(email, b"@+")
    {
        environment.push_str(&format!(
            "SYSTEM_GIT_AUTHOR_NAME={}\nSYSTEM_GIT_AUTHOR_EMAIL={}\n",
            shell_quote(name),
            shell_quote(email)
        ));
    }
    environment
}

/// A separately scoped Our Git credential serves one repository per project.
fn our_git_environment(activation: &Value) -> Result<String> {
    let repositories: Vec<&Value> = activation["repositories"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|repository| repository["provider"] == "our_git")
        .collect();
    if repositories.is_empty() {
        return Ok(String::new());
    }
    if repositories.len() != 1 {
        bail!("Our Git delivery requires one repository per project");
    }
    let repository = repositories[0];
    let name = repository["fullName"]
        .as_str()
        .context("Our Git repository name")?;
    let branch = repository["defaultBranch"]
        .as_str()
        .context("Our Git source branch")?;
    let remote = repository["remote"].as_str().context("Our Git remote")?;
    let safe = |value: &str| {
        !value.is_empty()
            && value.len() <= 255
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-._/".contains(&byte))
            && !value.starts_with(['-', '/'])
            && !value.ends_with(['.', '/'])
            && !value.contains("..")
            && !value.contains("//")
            && value
                .split('/')
                .all(|part| !part.starts_with('.') && !part.ends_with(".lock"))
    };
    let url = url::Url::parse(remote).context("Our Git remote URL")?;
    if !safe(name)
        || name.matches('/').count() != 1
        || !safe(branch)
        || remote.len() > 2048
        || remote
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte == b'|')
        || !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != format!("/{name}.git")
    {
        bail!("Invalid Our Git repository binding");
    }
    Ok(format!(
        "SYSTEM_OUR_GIT_REPOSITORIES={}\n",
        shell_quote(&format!("{name}|{branch}|{remote}"))
    ))
}

/// The member's non-secret Codex account. OpenShell does not project custom
/// provider profile config into the sandbox, so Studio sends it with activation.
fn codex_account_environment(activation: &Value) -> String {
    match activation["codexAccountId"].as_str() {
        Some(account) if crate::provider_environment::valid_account(account) => {
            format!("CODEX_ACCOUNT_ID={}\n", shell_quote(account))
        }
        _ => String::new(),
    }
}

fn project_environment(activation: &Value) -> Result<String> {
    let Some(snapshot) = activation
        .get("projectVariables")
        .filter(|value| !value.is_null())
    else {
        return Ok(String::new());
    };
    if snapshot["schemaVersion"] != 1 {
        bail!("Unsupported project variable snapshot");
    }
    let values = snapshot["values"]
        .as_object()
        .context("Project variable values missing")?;
    if values.len() > 256 {
        bail!("Too many project variables");
    }
    let mut bytes = 0usize;
    let mut output = String::new();
    for (name, value) in values {
        let mut letters = name.bytes();
        if name.len() > 128
            || !letters
                .next()
                .is_some_and(|byte| byte.is_ascii_uppercase() || byte == b'_')
            || !letters
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
            || [
                "SYSTEM_",
                "STUDIO_",
                "ADAM_",
                "LD_",
                "DYLD_",
                "GIT_",
                "GITHUB_",
                "OUR_GIT_",
                "OPENAI_",
                "ANTHROPIC_",
                "CLAUDE_",
                "CODEX_",
                "CURSOR_",
                "OPENROUTER_",
                "TUARA_",
                "AWS_",
                "GOOGLE_",
                "VERTEX_",
                "AZURE_",
                "NODE_",
                "PYTHON",
            ]
            .iter()
            .any(|prefix| name.starts_with(prefix))
            || [
                "PATH",
                "HOME",
                "SHELL",
                "ENV",
                "BASH_ENV",
                "CODEX_ACCOUNT_ID",
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "ALL_PROXY",
                "NO_PROXY",
                "SSL_CERT_FILE",
                "SSL_CERT_DIR",
                "REQUESTS_CA_BUNDLE",
                "CURL_CA_BUNDLE",
            ]
            .contains(&name.as_str())
        {
            bail!("Project variable conflicts with the delivery runtime");
        }
        let value = value.as_str().context("Project variable is not text")?;
        bytes = bytes.saturating_add(name.len()).saturating_add(value.len());
        if value.len() > 65_536 || value.contains('\0') || bytes > 1024 * 1024 {
            bail!("Project variables exceed the delivery allowance");
        }
        output.push_str(&format!("{name}={}\n", shell_quote(value)));
    }
    Ok(output)
}

pub fn prepare(config: &Config, binding: &Binding, activation: &Value) -> Result<Files> {
    let key = activation["key"].as_str().context("activation key")?;
    let system: system_identity::Principal =
        serde_json::from_value(activation["systemPrincipal"].clone())?;
    let agent: system_identity::Principal =
        serde_json::from_value(activation["agentPrincipal"].clone())?;
    let session = system_identity::proof::SigningKey::derive(key, "system-to-agent")?;
    let callback = system_identity::proof::SigningKey::derive(key, "agent-to-system")?;
    let directory = config
        .root
        .join(format!(".boot-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir(&directory)?;
    std::fs::set_permissions(
        &directory,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )?;
    let mut files = Files {
        directory,
        names: vec![],
    };
    let execution = std::fs::read(config.root.join("execution.json")).context("execution.json")?;
    let execution: Value = serde_json::from_slice(&execution)?;
    let mut environment = [
        ("SYSTEM_SESSION_VERIFY_KEY", session.public_key()),
        ("SYSTEM_SESSION_PRINCIPAL", serde_json::to_string(&system)?),
        ("SYSTEM_CALLBACK_SIGNING_KEY", callback.encoded_seed()),
        ("SYSTEM_AGENT_PRINCIPAL", serde_json::to_string(&agent)?),
        ("ADAM_STUDIO_TOOLS_URL", RELAY_URL.to_owned()),
        (
            "ADAM_PUBLIC_URL",
            format!("http://127.0.0.1:{}", super::AGENT_PORT),
        ),
        (
            "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON",
            execution.to_string(),
        ),
        // The OAuth vault stays on the host (ADR 0008): no token, vault or secret in the sandbox.
        (
            "ADAM_OAUTH_VAULT_URL",
            format!(
                "{}/internal/agent/oauth/vault",
                RELAY_URL.trim_end_matches('/')
            ),
        ),
        ("ADAM_OAUTH_VAULT_TOKEN", "gateway-relay".to_owned()),
        (
            "ADAM_OAUTH_VAULT_HEADERS_JSON",
            serde_json::json!({ "x-system-minion-binding": binding.binding_id }).to_string(),
        ),
    ]
    .iter()
    .map(|(name, value)| format!("{name}={}\n", shell_quote(value)))
    .collect::<String>();
    if crate::model_broker::owner_config()?.is_some() {
        environment.push_str(&model_relay_environment(&ExecutionConfig::from_env()?));
    }
    environment.push_str(&repository_environment(activation));
    environment.push_str(&our_git_environment(activation)?);
    if let Some(thread) = binding.thread_id() {
        let id = uuid::Uuid::parse_str(thread).context("thread source branch identity")?;
        environment.push_str(&format!(
            "SYSTEM_SOURCE_BRANCH={}\n",
            shell_quote(&format!("threads/{id}"))
        ));
    }
    environment.push_str(&codex_account_environment(activation));
    environment.push_str(&project_environment(activation)?);
    private_file(&files.path("binding.json"), &serde_json::to_vec(binding)?)?;
    private_file(&files.path("minion.env"), environment.as_bytes())?;
    let mut names = vec!["binding.json", "minion.env"];
    private_file(
        &files.path("ready"),
        binding.generation.to_string().as_bytes(),
    )?;
    names.push("ready");
    files.names = names;
    Ok(files)
}

/// Digest of the organization execution grant a generation boots with. The agent
/// accepts only conversations stamped with this grant's application revision.
pub fn execution_sha256(root: &std::path::Path) -> anyhow::Result<String> {
    use sha2::Digest;
    let bytes = std::fs::read(root.join("execution.json")).context("execution.json")?;
    Ok(format!("{:x}", sha2::Sha256::digest(bytes)))
}

/// A serving workspace whose generation booted with another (or an unrecorded)
/// execution grant refuses every new conversation Studio stamps with the current
/// grant, so it must boot its next generation.
pub fn grant_changed(booted: Option<&str>, current: &str) -> bool {
    booted != Some(current)
}

/// How long a boot waits for its agent to answer before it gives up. The failed
/// boot then retries under the owner's per-subject lifecycle backoff.
pub const READY_WITHIN: Duration = Duration::from_secs(240);

/// Readiness probe pacing. Each probe opens a new tunnel connection, which is one
/// ForwardTcp operation from the tenant's 120/min sandbox access budget. A fixed
/// 500 ms pause let one broken sandbox spend ~96 of them per minute and starve the
/// tenant's lifecycle calls, so the pause doubles to a cap, jittered.
const FIRST_PROBE_PAUSE: Duration = Duration::from_millis(500);
const PROBE_PAUSE_CAP: Duration = Duration::from_secs(10);

/// The agent serves once its Eve health route answers successfully through the
/// forwarded port. Any other answer (including the 404 of a route the agent does not
/// serve, or a tunnel error status) is not readiness: Studio starts delivering as soon
/// as the owner reports a generation ready.
pub async fn healthy(http: &reqwest::Client, port: u16) -> bool {
    http.get(format!("http://127.0.0.1:{port}/eve/v1/health"))
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

/// Waits up to `within` for [`healthy`], with backed-off probes.
pub async fn ready(http: &reqwest::Client, port: u16, within: Duration) -> Result<()> {
    if until_ready(within, super::backoff::jitter, || healthy(http, port)).await {
        return Ok(());
    }
    bail!(
        "agent on port {port} did not become ready within {}s",
        within.as_secs()
    )
}

/// Probes until one succeeds or the next pause would pass `within`. Pauses run
/// from FIRST_PROBE_PAUSE doubling to PROBE_PAUSE_CAP, jittered into their upper half.
async fn until_ready<P, F>(within: Duration, mut jitter: impl FnMut() -> f64, mut probe: P) -> bool
where
    P: FnMut() -> F,
    F: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + within;
    let mut pause = FIRST_PROBE_PAUSE;
    loop {
        if probe().await {
            return true;
        }
        let wait = pause.mul_f64(0.5 + 0.5 * jitter().clamp(0.0, 1.0));
        if tokio::time::Instant::now() + wait >= deadline {
            return false;
        }
        tokio::time::sleep(wait).await;
        pause = (pause * 2).min(PROBE_PAUSE_CAP);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn project_variables_are_literal_and_cannot_replace_runtime_authority() {
        let value = "quoted '\n$(exit 7); literal";
        let environment = super::project_environment(&serde_json::json!({"projectVariables":{"schemaVersion":1,"values":{"APP_VALUE":value}}})).unwrap();
        let output = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{environment}printf '%s' \"$APP_VALUE\""))
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, value.as_bytes());
        for name in [
            "SYSTEM_AGENT_PRINCIPAL",
            "ADAM_OAUTH_VAULT_TOKEN",
            "GIT_AUTHOR_NAME",
            "GITHUB_USER_TOKEN",
            "GITHUB_INSTALLATION_TOKEN",
            "OUR_GIT_TOKEN",
            "OUR_GIT_REMOTE",
            "HOME",
            "CODEX_ACCOUNT_ID",
            "OPENAI_BASE_URL",
            "HTTP_PROXY",
            "SSL_CERT_FILE",
        ] {
            assert!(super::project_environment(&serde_json::json!({"projectVariables":{"schemaVersion":1,"values":{name:"override"}}})).is_err());
        }
        assert!(
            super::project_environment(
                &serde_json::json!({"projectVariables":{"schemaVersion":2,"values":{}}})
            )
            .is_err()
        );
        assert_eq!(
            super::project_environment(&serde_json::json!({})).unwrap(),
            ""
        );
    }

    #[test]
    fn codex_account_reaches_minion_env_only_when_valid() {
        let line =
            super::codex_account_environment(&serde_json::json!({"codexAccountId": "acct-123"}));
        assert_eq!(line, "CODEX_ACCOUNT_ID='acct-123'\n");
        for invalid in [
            serde_json::json!({}),
            serde_json::json!({"codexAccountId": "has space"}),
            serde_json::json!({"codexAccountId": ""}),
        ] {
            assert_eq!(super::codex_account_environment(&invalid), "");
        }
    }

    #[tokio::test]
    async fn readiness_requires_a_successful_eve_health_answer() {
        use axum::{Router, http::StatusCode, routing::get};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route(
                    "/eve/v1/health",
                    get(|| async { StatusCode::SERVICE_UNAVAILABLE }),
                ),
            )
            .await
            .unwrap()
        });
        let http = reqwest::Client::new();
        assert!(
            !super::healthy(&http, port).await,
            "an error status is not ready"
        );
        server.abort();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route("/eve/v1/health", get(|| async { "ok" })),
            )
            .await
            .unwrap()
        });
        assert!(super::healthy(&http, port).await);
        server.abort();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route("/healthz", get(|| async { "ok" })),
            )
            .await
            .unwrap()
        });
        assert!(
            !super::healthy(&http, port).await,
            "a 404 health route is not ready"
        );
        server.abort();
    }

    #[test]
    fn a_workspace_boots_again_when_its_execution_grant_changes() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("execution.json"),
            br#"{"org":{"revision":"a"}}"#,
        )
        .unwrap();
        let booted = super::execution_sha256(root.path()).unwrap();
        assert!(!super::grant_changed(Some(&booted), &booted));
        std::fs::write(
            root.path().join("execution.json"),
            br#"{"org":{"revision":"b"}}"#,
        )
        .unwrap();
        let current = super::execution_sha256(root.path()).unwrap();
        assert!(super::grant_changed(Some(&booted), &current));
        // A generation booted before grants were recorded is refreshed once.
        assert!(super::grant_changed(None, &current));
    }
    use super::*;
    use serde_json::json;

    #[test]
    fn knowledge_is_written_inside_its_directory_only() {
        let files = Files {
            directory: tempfile::tempdir().unwrap().keep(),
            names: vec![],
        };
        let bundle = json!({"files":[{"path":"decisions/0001-files.md","content":"accepted"}]});
        assert!(write_knowledge(&files, &bundle).unwrap());
        assert_eq!(
            std::fs::read_to_string(files.path("knowledge/decisions/0001-files.md")).unwrap(),
            "accepted"
        );
        assert!(!write_knowledge(&files, &json!({"files": []})).unwrap());
        for path in ["../escape.md", "/etc/passwd", "a/../../b.md"] {
            let hostile = json!({"files":[{"path":path,"content":"x"}]});
            assert!(write_knowledge(&files, &hostile).is_err(), "{path}");
        }
    }

    #[test]
    fn values_survive_posix_sourcing() {
        assert_eq!(shell_quote("plain"), "'plain'");
        assert_eq!(shell_quote(r#"{"a":"it's"}"#), r#"'{"a":"it'\''s"}'"#);
    }

    #[test]
    fn broker_minion_keeps_the_owners_model_and_context_without_credentials() {
        let mut execution =
            ExecutionConfig::parse("studio", "vertex", Some("gemini-4-argon")).unwrap();
        execution.context_window_tokens = 96_000;
        let environment = model_relay_environment(&execution);
        for assignment in [
            "SYSTEM_AGENT_MODEL_PROVIDER='vertex'",
            "SYSTEM_AGENT_MODEL_ID='gemini-4-argon'",
            "SYSTEM_AGENT_CONTEXT_WINDOW_TOKENS='96000'",
            "SYSTEM_AGENT_MODEL_BROKER_RELAY='1'",
            "SYSTEM_AGENT_NATIVE_BUDGETS='1'",
            "SYSTEM_AGENT_PROFILE='studio'",
        ] {
            assert!(
                environment.lines().any(|line| line == assignment),
                "{assignment}"
            );
        }
        assert_eq!(environment.lines().count(), 6);
        for forbidden in [
            "KEY",
            "TOKEN_FILE",
            "CA_FILE",
            "BROKER_URL",
            "CREDENTIAL",
            "FEDERATION_JSON",
        ] {
            assert!(!environment.contains(forbidden), "{forbidden}");
        }
        let explicit = ExecutionConfig::parse("studio", "openai", Some("gpt-exact-model")).unwrap();
        let environment = model_relay_environment(&explicit);
        assert!(environment.contains("SYSTEM_AGENT_MODEL_PROVIDER='openai'\n"));
        assert!(environment.contains("SYSTEM_AGENT_MODEL_ID='gpt-exact-model'\n"));
    }

    #[test]
    fn bindings_match_the_minion_contract() {
        let activation = json!({"bindingId": "b", "threadId": "t", "workspaceId": "w", "key": "k"});
        let thread =
            serde_json::to_value(Binding::thread(&activation, "s", "tm-x", 2).unwrap()).unwrap();
        assert_eq!(thread["kind"], "thread");
        assert!(thread.get("caFile").is_none());
        assert!(
            thread.get("key").is_none(),
            "the key travels only in minion.env"
        );
        let workspace =
            serde_json::to_value(Binding::workspace(&activation, "p", "s", "tw-x", 1).unwrap())
                .unwrap();
        assert_eq!(workspace["threadId"], Value::Null);
        assert_eq!(workspace["workspaceId"], "p");
    }
}

#[cfg(test)]
mod repository_tests {
    use super::*;

    #[test]
    fn our_git_boot_keeps_the_exact_remote_and_rejects_retargeting() {
        let mut activation = serde_json::json!({"repositories":[{"provider":"our_git","fullName":"org/project","defaultBranch":"main","remote":"https://git.example/org/project.git"}]});
        assert_eq!(repository_environment(&activation), "");
        assert_eq!(
            our_git_environment(&activation).unwrap(),
            "SYSTEM_OUR_GIT_REPOSITORIES='org/project|main|https://git.example/org/project.git'\n"
        );
        for remote in [
            "https://git.example/other/project.git",
            "https://token@git.example/org/project.git",
            "https://git.example/org/project.git?token=x",
            "https://git.example/org/project.git\n",
        ] {
            activation["repositories"][0]["remote"] = serde_json::json!(remote);
            assert!(our_git_environment(&activation).is_err(), "{remote:?}");
        }
        activation["repositories"][0]["remote"] =
            serde_json::json!("https://git.example/org/project.git");
        activation["repositories"][0]["defaultBranch"] =
            serde_json::json!("main|https://other.example");
        assert!(our_git_environment(&activation).is_err());
    }

    #[test]
    fn repositories_reach_the_entry_only_when_shell_safe() {
        let activation = serde_json::json!({
            "repositories": [
                {"fullName": "acme/web", "defaultBranch": "main"},
                {"fullName": "acme/api", "defaultBranch": "release/2026"},
                {"fullName": "acme/x;rm -rf /", "defaultBranch": "main"},
                {"fullName": "noslash", "defaultBranch": "main"},
            ],
            "gitAuthor": {"name": "octo-cat", "email": "42+octo-cat@users.noreply.github.com"},
        });
        assert_eq!(
            repository_environment(&activation),
            "SYSTEM_REPOSITORIES='acme/web:main acme/api:release/2026'\nSYSTEM_GIT_AUTHOR_NAME='octo-cat'\nSYSTEM_GIT_AUTHOR_EMAIL='42+octo-cat@users.noreply.github.com'\n"
        );
        assert_eq!(
            repository_environment(&serde_json::json!({"repositories": []})),
            ""
        );
    }
}

#[cfg(test)]
mod readiness_tests {
    use std::time::Duration;

    /// A probe that always fails, counting attempts and when each ran.
    fn failing(
        calls: &std::cell::RefCell<Vec<Duration>>,
    ) -> impl FnMut() -> std::future::Ready<bool> + '_ {
        let start = tokio::time::Instant::now();
        move || {
            calls.borrow_mut().push(start.elapsed());
            std::future::ready(false)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_unanswering_agent_is_probed_with_backoff_then_given_up() {
        let calls = std::cell::RefCell::new(Vec::new());
        // Worst case: jitter always picks the shortest pause.
        let ready = super::until_ready(super::READY_WITHIN, || 0.0, failing(&calls)).await;
        assert!(!ready, "the wait gives up");
        let calls = calls.into_inner();
        let elapsed = *calls.last().unwrap();
        assert!(elapsed <= super::READY_WITHIN && elapsed >= Duration::from_secs(230));
        let first_minute = calls
            .iter()
            .filter(|at| **at < Duration::from_secs(60))
            .count();
        // The old fixed 500 ms pause made 120 here (~96/min with RPC latency);
        // the shortest jittered pauses make 17.
        assert!(
            first_minute <= 20,
            "{first_minute} probes in the first minute"
        );
        assert!(
            calls.len() <= 60,
            "{} probes in the whole wait",
            calls.len()
        );
        let pauses: Vec<_> = calls.windows(2).map(|w| w[1] - w[0]).collect();
        assert_eq!(pauses[0], Duration::from_millis(250));
        assert!(
            pauses.windows(2).all(|w| w[1] >= w[0]),
            "pauses never shrink"
        );
        assert_eq!(*pauses.last().unwrap(), super::PROBE_PAUSE_CAP / 2);
    }

    #[tokio::test(start_paused = true)]
    async fn jitter_spreads_pauses_into_their_upper_half() {
        let calls = std::cell::RefCell::new(Vec::new());
        assert!(!super::until_ready(Duration::from_secs(60), || 1.0, failing(&calls)).await);
        let calls = calls.into_inner();
        let pauses: Vec<_> = calls.windows(2).map(|w| w[1] - w[0]).collect();
        assert_eq!(
            pauses[..6],
            [500, 1000, 2000, 4000, 8000, 10000].map(Duration::from_millis)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_wait_ends_at_the_first_successful_probe() {
        let mut probes = 0;
        let ready = super::until_ready(
            super::READY_WITHIN,
            || 0.5,
            || {
                probes += 1;
                std::future::ready(probes == 3)
            },
        )
        .await;
        assert!(ready);
        assert_eq!(probes, 3);
    }
}
