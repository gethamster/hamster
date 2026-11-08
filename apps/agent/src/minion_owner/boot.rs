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

/// Writes `previews.json`: the previous generation's previews, each with its start command,
/// for the runtime to start again. Returns how many, and writes nothing when there are none.
pub fn write_previews(files: &Files, activation: &Value) -> Result<usize> {
    let previews: Vec<crate::preview::Restorable> = activation["previews"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|preview| serde_json::from_value(preview.clone()).ok())
        .filter(|preview: &crate::preview::Restorable| preview.validate().is_ok())
        .collect();
    if !previews.is_empty() {
        private_file(
            &files.path(crate::preview_runtime::PREVIEWS),
            &serde_json::to_vec(&previews)?,
        )?;
    }
    Ok(previews.len())
}

/// The thread conversation's scope, so the runtime can call Studio outside a turn.
fn conversation_session(activation: &Value) -> Result<Option<crate::minion::Session>> {
    let Some(scope) = activation.get("session").filter(|s| s.is_object()) else {
        return Ok(None);
    };
    let mut scope = scope.clone();
    scope["conversationId"] = activation["conversationId"].clone();
    let session: crate::minion::Session = serde_json::from_value(scope)?;
    session.validate()?;
    Ok(Some(session))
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

/// The project's GitHub repositories (`owner/name:branch`, space separated).
/// Names were validated by Studio; anything else is dropped rather than passed
/// to the shell.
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
    format!(
        "SYSTEM_REPOSITORIES={}\n",
        shell_quote(&repositories.join(" "))
    )
}

/// The git author for the member who started the thread, for commits to any
/// provider's repository. A display name may contain spaces or non-ASCII
/// letters; the shell quoting keeps it literal, so only control characters and
/// unexpected email bytes are dropped.
fn author_environment(activation: &Value) -> String {
    let has_repositories = activation["repositories"]
        .as_array()
        .is_some_and(|repositories| !repositories.is_empty());
    let author = &activation["gitAuthor"];
    let (Some(name), Some(email)) = (author["name"].as_str(), author["email"].as_str()) else {
        return String::new();
    };
    let name = name.trim();
    let valid_name = !name.is_empty() && name.len() <= 255 && !name.chars().any(char::is_control);
    let valid_email = email.len() <= 255
        && email.matches('@').count() == 1
        && !email.starts_with('@')
        && !email.ends_with('@')
        && email
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.@+".contains(&b));
    if !has_repositories || !valid_name || !valid_email {
        return String::new();
    }
    format!(
        "SYSTEM_GIT_AUTHOR_NAME={}\nSYSTEM_GIT_AUTHOR_EMAIL={}\n",
        shell_quote(name),
        shell_quote(email)
    )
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
            format!("http://127.0.0.1:{}", system_identity::AGENT_PORT),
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
    environment.push_str(&author_environment(activation));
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
    // binding.json is uploaded first and `ready` last (see `Owner::boot`).
    let mut names = vec!["binding.json", "minion.env"];
    if binding.thread_id().is_some()
        && let Some(scope) = conversation_session(activation)?
    {
        private_file(&files.path("session.json"), &serde_json::to_vec(&scope)?)?;
        names.push("session.json");
    }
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

/// How long a booted generation's agent has to answer its health route.
pub const READY_WITHIN: Duration = Duration::from_secs(150);
const FIRST_PAUSE: Duration = Duration::from_millis(500);
const PAUSE_CAP: Duration = Duration::from_secs(5);

/// Pauses between readiness probes within `within`: 0.5 s doubling to a 5 s cap.
/// Each probe opens a ForwardTcp stream through sandbox access, which counts against
/// the tenant's operation budget, so a sandbox that never serves must not probe at a
/// fixed fast rate.
fn probe_pauses(within: Duration) -> impl Iterator<Item = Duration> {
    let mut pause = FIRST_PAUSE;
    let mut waited = Duration::ZERO;
    std::iter::from_fn(move || {
        let next = pause;
        waited = waited.checked_add(next).filter(|total| *total <= within)?;
        pause = (pause * 2).min(PAUSE_CAP);
        Some(next)
    })
}

/// Spreads a pause over 75% to 125% of itself (`unit` in [0, 1)), so owners that
/// boot together do not probe in step. The mean, and so the total wait, is kept.
fn jittered(pause: Duration, unit: f64) -> Duration {
    pause.mul_f64(0.75 + 0.5 * unit.clamp(0.0, 1.0))
}

/// A ready agent still serves while its Eve health route answers successfully
/// through the forwarded port. Any other answer (including the 404 of a route the
/// agent does not serve, or a tunnel error status) is not serving. Readiness also
/// needs the agent's binding: see [`served`]. `Duration::ZERO` probes once.
pub async fn healthy(http: &reqwest::Client, port: u16, within: Duration) -> Result<()> {
    let mut pauses = probe_pauses(within);
    loop {
        let probe = http
            .get(format!("http://127.0.0.1:{port}/eve/v1/health"))
            .timeout(Duration::from_secs(2))
            .send()
            .await;
        if probe.is_ok_and(|response| response.status().is_success()) {
            return Ok(());
        }
        let Some(pause) = pauses.next() else { break };
        tokio::time::sleep(jittered(pause, super::backoff::jitter())).await;
    }
    bail!("agent on port {port} did not become ready")
}

/// The binding a booted generation's agent loaded, from its minion health route
/// (`crate::minion::HEALTH_PATH`) through the forwarded port, probed like
/// [`healthy`] until the agent answers. `None`: the agent answers, but without that
/// route (404), as an agent from a thread image older than it does. Such a
/// generation is refused, never published without its binding: Studio starts
/// delivering as soon as the owner reports a generation ready.
pub async fn served(
    http: &reqwest::Client,
    port: u16,
    within: Duration,
) -> Result<Option<crate::minion::Health>> {
    let mut pauses = probe_pauses(within);
    loop {
        let probe = http
            .get(format!(
                "http://127.0.0.1:{port}{}",
                crate::minion::HEALTH_PATH
            ))
            .timeout(Duration::from_secs(2))
            .send()
            .await;
        match probe {
            Ok(response) if response.status() == reqwest::StatusCode::NOT_FOUND => {
                return Ok(None);
            }
            Ok(response) if response.status().is_success() => {
                return response.json().await.map(Some).context("minion health");
            }
            _ => {}
        }
        let Some(pause) = pauses.next() else { break };
        tokio::time::sleep(jittered(pause, super::backoff::jitter())).await;
    }
    bail!("agent on port {port} did not become ready")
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

    #[test]
    fn a_sandbox_that_never_serves_is_probed_with_backoff() {
        let pauses: Vec<_> = super::probe_pauses(super::READY_WITHIN).collect();
        // The fixed 500 ms schedule probed 240 times (about 96 ForwardTcp calls a
        // minute); the backoff probes at most 35 times in the same window.
        let probes = pauses.len() + 1;
        assert!(probes <= 35, "{probes} probes");
        assert_eq!(
            pauses[..4],
            [500, 1000, 2000, 4000].map(Duration::from_millis)
        );
        assert!(
            pauses[4..]
                .iter()
                .all(|pause| *pause == Duration::from_secs(5))
        );
        assert!(pauses.iter().sum::<Duration>() <= super::READY_WITHIN);
        let per_minute = 60.0 * probes as f64 / super::READY_WITHIN.as_secs_f64();
        assert!(per_minute < 15.0, "{per_minute} probes a minute");
        assert_eq!(super::probe_pauses(Duration::ZERO).count(), 0);
    }

    #[test]
    fn readiness_pauses_are_jittered_around_their_mean() {
        let pause = Duration::from_secs(4);
        assert_eq!(super::jittered(pause, 0.0), Duration::from_secs(3));
        assert_eq!(super::jittered(pause, 0.5), pause);
        assert_eq!(super::jittered(pause, 1.0), Duration::from_secs(5));
    }

    #[tokio::test]
    async fn a_serving_agent_answers_its_eve_health_route() {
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
            super::healthy(&http, port, Duration::from_secs(1))
                .await
                .is_err(),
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
        assert!(
            super::healthy(&http, port, Duration::from_secs(1))
                .await
                .is_ok()
        );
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
            super::healthy(&http, port, Duration::from_secs(1))
                .await
                .is_err(),
            "a 404 health route is not ready"
        );
        server.abort();
    }

    #[tokio::test]
    async fn readiness_reads_the_binding_the_agent_reports() {
        use axum::{Json, Router, http::StatusCode, routing::get};
        let health = crate::minion::Health {
            binding_id: uuid::Uuid::from_u128(4),
            generation: 4,
        };
        let reported = health.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route(
                    crate::minion::HEALTH_PATH,
                    get(move || async move { Json(reported) }),
                ),
            )
            .await
            .unwrap()
        });
        let http = reqwest::Client::new();
        assert_eq!(
            super::served(&http, port, Duration::from_secs(1))
                .await
                .unwrap(),
            Some(health)
        );
        server.abort();
        // An older agent answers Eve health but not the minion health route.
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
        assert_eq!(
            super::served(&http, port, Duration::from_secs(1))
                .await
                .unwrap(),
            None,
            "an agent without the route reports no binding"
        );
        server.abort();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route(
                    crate::minion::HEALTH_PATH,
                    get(|| async { StatusCode::SERVICE_UNAVAILABLE }),
                ),
            )
            .await
            .unwrap()
        });
        assert!(
            super::served(&http, port, Duration::from_secs(1))
                .await
                .is_err(),
            "an error status is not ready"
        );
        server.abort();
    }

    #[test]
    fn the_entry_reads_the_binding_generation_as_written() {
        // entry.sh compares the ready marker with `"generation":<n>` in binding.json.
        let activation = serde_json::json!({"bindingId": "b", "workspaceId": "w"});
        let binding = super::Binding::workspace(&activation, "p", "s", "tw-x", 12).unwrap();
        let written = serde_json::to_string(&binding).unwrap();
        assert!(written.contains(r#""generation":12}"#), "{written}");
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

    #[test]
    fn the_conversation_session_reaches_the_boot_only_when_studio_names_one() {
        let ids: Vec<String> = (0..4).map(|_| uuid::Uuid::new_v4().to_string()).collect();
        let mut activation = json!({"conversationId": ids[0]});
        assert!(conversation_session(&activation).unwrap().is_none());
        activation["session"] = json!({"organizationId": ids[1], "actorId": ids[2],
            "externalGrantId": ids[3], "sessionId": "harness-session"});
        let placed =
            serde_json::to_value(conversation_session(&activation).unwrap().unwrap()).unwrap();
        assert_eq!(placed["conversationId"], ids[0]);
        assert_eq!(placed["externalGrantId"], ids[3]);
        assert_eq!(placed["sessionId"], "harness-session");
        activation["session"]["sessionId"] = json!("");
        assert!(conversation_session(&activation).is_err());
    }
}

#[cfg(test)]
mod repository_tests {
    use super::*;

    #[test]
    fn our_git_boot_keeps_the_exact_remote_and_rejects_retargeting() {
        let mut activation = serde_json::json!({"repositories":[{"provider":"our_git","fullName":"org/project","defaultBranch":"main","remote":"https://git.example/org/project.git"}]});
        assert_eq!(repository_environment(&activation), "");
        activation["gitAuthor"] =
            serde_json::json!({"name":"Ada O'Neil","email":"ada@example.com"});
        assert_eq!(
            author_environment(&activation),
            "SYSTEM_GIT_AUTHOR_NAME='Ada O'\\''Neil'\nSYSTEM_GIT_AUTHOR_EMAIL='ada@example.com'\n"
        );
        activation["gitAuthor"]["name"] = serde_json::json!("Ada\nSYSTEM_X=1");
        assert_eq!(author_environment(&activation), "");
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
            "SYSTEM_REPOSITORIES='acme/web:main acme/api:release/2026'\n"
        );
        assert_eq!(
            author_environment(&activation),
            "SYSTEM_GIT_AUTHOR_NAME='octo-cat'\nSYSTEM_GIT_AUTHOR_EMAIL='42+octo-cat@users.noreply.github.com'\n"
        );
        assert_eq!(
            repository_environment(&serde_json::json!({"repositories": []})),
            ""
        );
    }
}
