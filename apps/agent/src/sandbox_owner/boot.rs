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
    pub fn generation(&self) -> i64 {
        self.generation
    }
    /// The thread a delivery sandbox binding serves; `None` for a team workspace.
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
pub fn write_code_checkpoint(
    files: &Files,
    receipt: &Value,
    parts: &[Value],
    directories: Option<&[String]>,
) -> Result<()> {
    use base64::Engine;
    use sha2::Digest;
    let count = receipt["parts"].as_u64().context("checkpoint part count")?;
    anyhow::ensure!(
        (1..=crate::code_checkpoint::MAX_PARTS as u64).contains(&count)
            && parts.len() as u64 == count,
        "checkpoint part count differs"
    );
    let mut archive = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(part["data"].as_str().context("checkpoint part data")?)?;
        anyhow::ensure!(
            bytes.len() <= crate::code_checkpoint::PART_BYTES
                && Some(format!("{:x}", sha2::Sha256::digest(&bytes)).as_str())
                    == part["sha256"].as_str(),
            "checkpoint part {index} is corrupt"
        );
        archive.extend_from_slice(&bytes);
    }
    anyhow::ensure!(
        receipt["size"].as_u64() == Some(archive.len() as u64)
            && receipt["digest"].as_str() == Some(&format!("{:x}", sha2::Sha256::digest(&archive))),
        "checkpoint archive is corrupt"
    );
    let mut receipt = receipt.clone();
    if let Some(directories) = directories
        && let Some(filtered) = crate::code_checkpoint::restrict(&archive, directories)?
    {
        archive = filtered;
        receipt["digest"] = serde_json::json!(format!("{:x}", sha2::Sha256::digest(&archive)));
        receipt["size"] = serde_json::json!(archive.len());
    }
    let root = files.path("code");
    std::fs::create_dir_all(&root)?;
    let size = crate::code_checkpoint::PART_BYTES;
    receipt["parts"] = serde_json::json!(archive.len().div_ceil(size));
    for (index, bytes) in archive.chunks(size).enumerate() {
        std::fs::write(root.join(format!("part-{index:04}")), bytes)?;
    }
    std::fs::write(root.join("checkpoint.json"), serde_json::to_vec(&receipt)?)?;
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
    let session = system_identity::proof::SigningKey::derive_p384(key, "system-to-agent")?;
    Ok((
        session.public_key(),
        serde_json::from_value(activation["systemPrincipal"].clone())?,
    ))
}

/// The member's non-secret Codex account. OpenShell does not project custom
/// provider profile config into the sandbox, so Studio sends it with activation.
/// The boot `coding.json`, when this Studio's activation says whether it offers the
/// built-in coding session.
fn hosted_coding(activation: &Value) -> Option<Vec<u8>> {
    let offered = activation["hostedCoding"].as_bool()?;
    serde_json::to_vec(&serde_json::json!({"hostedCoding": offered})).ok()
}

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
    let execution = std::fs::read(config.root.join("execution.json")).context("execution.json")?;
    prepare_with_execution(config, binding, activation, &execution)
}

/// Prepare from the same immutable grant bytes checked by explicit maintenance.
pub(super) fn prepare_with_execution(
    config: &Config,
    binding: &Binding,
    activation: &Value,
    execution: &[u8],
) -> Result<Files> {
    let key = activation["key"].as_str().context("activation key")?;
    let system: system_identity::Principal =
        serde_json::from_value(activation["systemPrincipal"].clone())?;
    let agent: system_identity::Principal =
        serde_json::from_value(activation["agentPrincipal"].clone())?;
    let session = system_identity::proof::SigningKey::derive_p384(key, "system-to-agent")?;
    let callback = system_identity::proof::SigningKey::derive_p384(key, "agent-to-system")?;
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
    let execution: Value = serde_json::from_slice(execution)?;
    let mut environment = [
        ("SYSTEM_SESSION_VERIFY_KEY", session.public_key()),
        ("SYSTEM_SESSION_PRINCIPAL", serde_json::to_string(&system)?),
        ("SYSTEM_CALLBACK_SIGNING_KEY", callback.encoded_seed()),
        ("SYSTEM_AGENT_PRINCIPAL", serde_json::to_string(&agent)?),
        ("ADAM_STUDIO_TOOLS_URL", crate::system_relay::url()),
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
            format!("{}internal/agent/oauth/vault", crate::system_relay::url()),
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
    if std::env::var_os("SYSTEM_AGENT_OPENSHELL_VERTEX_PROVIDER").is_some() {
        let execution = ExecutionConfig::from_env()?;
        for (name, value) in [
            ("SYSTEM_AGENT_PROFILE", "studio"),
            ("SYSTEM_AGENT_MODEL_PROVIDER", "vertex"),
            ("SYSTEM_AGENT_MODEL_ID", execution.model_id.as_str()),
            ("SYSTEM_AGENT_NATIVE_BUDGETS", "0"),
        ] {
            environment.push_str(&format!("{name}={}\n", shell_quote(value)));
        }
        for name in ["GOOGLE_CLOUD_PROJECT", "VERTEX_AI_REGION"] {
            if let Ok(value) = std::env::var(name) {
                environment.push_str(&format!("{name}={}\n", shell_quote(&value)));
            }
        }
    } else if crate::model_broker::owner_config()?.is_some() {
        environment.push_str(&model_relay_environment(&ExecutionConfig::from_env()?));
    }
    // Only the installation operator admits reviewed prior builds. Project variables
    // cannot set ADAM_* values, and an omitted list keeps Adam's current-build default.
    if let Some(deployments) = std::env::var_os(adam::serve::COMPATIBLE_DEPLOYMENTS_ENV) {
        let deployments = deployments
            .into_string()
            .map_err(|_| anyhow::anyhow!("ADAM_COMPATIBLE_DEPLOYMENTS_JSON must be UTF-8"))?;
        environment.push_str(&format!(
            "{}={}\n",
            adam::serve::COMPATIBLE_DEPLOYMENTS_ENV,
            shell_quote(&deployments)
        ));
    }
    environment.push_str(&codex_account_environment(activation));
    environment.push_str(&project_environment(activation)?);
    private_file(&files.path("binding.json"), &serde_json::to_vec(binding)?)?;
    private_file(&files.path("minion.env"), environment.as_bytes())?;
    // binding.json is uploaded first and `ready` last (see `Owner::boot`).
    let mut names = vec!["binding.json", "minion.env"];
    if let Some(repositories) = activation["restoreRepositories"]
        .as_array()
        .filter(|r| !r.is_empty())
    {
        let mut repositories = repositories.clone();
        for repository in &mut repositories {
            repository["gitAuthor"] = activation["gitAuthor"].clone();
        }
        private_file(
            &files.path("repositories.json"),
            &serde_json::to_vec(&repositories)?,
        )?;
        names.push("repositories.json");
    }
    if binding.thread_id().is_some()
        && let Some(scope) = conversation_session(activation)?
    {
        private_file(&files.path("session.json"), &serde_json::to_vec(&scope)?)?;
        names.push("session.json");
    }
    // Whether the built-in coding session may start, for a coding call that comes before
    // the first provider refresh publishes it.
    if binding.thread_id().is_some()
        && let Some(coding) = hosted_coding(activation)
    {
        private_file(&files.path("coding.json"), &coding)?;
        names.push("coding.json");
    }
    private_file(
        &files.path("ready"),
        binding.generation.to_string().as_bytes(),
    )?;
    names.push("ready");
    files.names = names;
    Ok(files)
}

/// The organization execution grant as a generation boots with it. The agent accepts
/// only conversations stamped with the application revision of the grant it booted with.
pub struct Grant {
    /// SHA-256 of the whole grant.
    pub sha256: String,
    /// SHA-256 of the grant without its application revisions and runtime URLs: the
    /// organizations and their tenants, projects and applications. The runtime URL is
    /// the host Agent's address. No sandbox uses it, and a Standalone install moves the
    /// Agent to another port with every Agent revision.
    pub scope_sha256: String,
    /// The application revision, when every organization's grant names the same one.
    pub revision: Option<String>,
}

impl Grant {
    pub fn read(root: &std::path::Path) -> anyhow::Result<Self> {
        use sha2::Digest;
        type Grants = std::collections::BTreeMap<String, std::collections::BTreeMap<String, Value>>;
        let digest = |bytes: &[u8]| format!("{:x}", sha2::Sha256::digest(bytes));
        let bytes = std::fs::read(root.join("execution.json")).context("execution.json")?;
        let sha256 = digest(&bytes);
        // A grant of another shape has no revision to set apart: any change replaces it.
        let Ok(mut grants) = serde_json::from_slice::<Grants>(&bytes) else {
            return Ok(Self {
                scope_sha256: sha256.clone(),
                sha256,
                revision: None,
            });
        };
        let mut revisions: Vec<Option<Value>> = grants
            .values_mut()
            .map(|grant| {
                grant.remove("runtimeUrl");
                grant.remove("revision")
            })
            .collect();
        revisions.dedup();
        let revision = match revisions.as_slice() {
            [Some(Value::String(revision))] if !revision.is_empty() => Some(revision.clone()),
            _ => None,
        };
        Ok(Self {
            sha256,
            scope_sha256: digest(&serde_json::to_vec(&grants)?),
            revision,
        })
    }

    /// True when a serving workspace needs a new generation to work under this grant.
    /// `booted` is the grant its generation booted with. `booted_scope` is given only
    /// while System signs for the application revision that generation booted with:
    /// then a grant that differs only in its revisions and runtime URLs keeps the
    /// generation, which a release would otherwise end in the middle of a turn. Any
    /// other change, or a generation System signs another revision for, boots the next
    /// generation.
    pub fn replaces(&self, booted: Option<&str>, booted_scope: Option<&str>) -> bool {
        booted != Some(self.sha256.as_str()) && booted_scope != Some(self.scope_sha256.as_str())
    }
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

/// The agent serves once its Eve health route answers successfully through the
/// forwarded port. Any other answer (including the 404 of a route the agent does not
/// serve, or a tunnel error status) is not readiness: Studio starts delivering as soon
/// as the owner reports a generation ready. `Duration::ZERO` probes once.
pub async fn healthy(http: &reqwest::Client, port: u16, within: Duration) -> Result<()> {
    let mut pauses = probe_pauses(within);
    let started = std::time::Instant::now();
    let mut probes = 0u32;
    loop {
        let probe = http
            .get(format!("http://127.0.0.1:{port}/eve/v1/health"))
            .timeout(Duration::from_secs(2))
            .send()
            .await;
        probes += 1;
        if probe.is_ok_and(|response| response.status().is_success()) {
            tracing::info!(
                target: "step_timing",
                flow = "boot",
                step = "agent_health",
                port,
                probes,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "step timing"
            );
            return Ok(());
        }
        let Some(pause) = pauses.next() else { break };
        tokio::time::sleep(jittered(pause, super::backoff::jitter())).await;
    }
    bail!("agent on port {port} did not become ready")
}

/// How often the owner asks a sandbox whether the agent of a waiting generation stopped.
/// A healthy agent serves in about 16 s, so this adds one or two commands to a start.
pub const STOP_CHECK: Duration = Duration::from_secs(10);

/// Prints what `apps/agent/sandbox/entry.sh` recorded when the agent of generation `$1`
/// stopped. Prints nothing while that agent runs, or before the entry took that boot.
pub const STOPPED_SCRIPT: &str = r#"current=/sandbox/.system-minion/current
[ "$(cat "$current/ready" 2>/dev/null)" = "$1" ] || exit 0
cat "$current/stopped" 2>/dev/null || true"#;

/// The agent of a waiting generation stopped before it served. Holds what the entry
/// recorded: the exit status, then the agent's startup error when it wrote one.
#[derive(Debug)]
pub struct AgentStopped(String);

impl AgentStopped {
    pub fn from_report(report: &str) -> Self {
        let cause = report
            .lines()
            .map(|line| line.trim().replace(char::is_control, " "))
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(": ");
        Self(cause)
    }
}

impl std::fmt::Display for AgentStopped {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "the agent stopped before it served: {}", self.0)
    }
}

impl std::error::Error for AgentStopped {}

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
    fn the_hosted_coding_flag_boots_only_when_studio_sends_it() {
        assert_eq!(
            super::hosted_coding(&serde_json::json!({"hostedCoding": true})).unwrap(),
            br#"{"hostedCoding":true}"#
        );
        assert_eq!(
            super::hosted_coding(&serde_json::json!({"hostedCoding": false})).unwrap(),
            br#"{"hostedCoding":false}"#
        );
        assert!(super::hosted_coding(&serde_json::json!({})).is_none());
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
        let write = |grant: serde_json::Value| {
            std::fs::write(root.path().join("execution.json"), grant.to_string()).unwrap();
            super::Grant::read(root.path()).unwrap()
        };
        let grant = |url: &str, revision: &str| {
            serde_json::json!({"org": {"tenantId": "t", "projectId": "p", "runtimeUrl": url,
                "applicationId": "system-agent", "revision": revision}})
        };
        let booted = write(grant("http://127.0.0.1:1/", "source:a"));
        assert_eq!(booted.revision.as_deref(), Some("source:a"));
        let (full, scope) = (
            Some(booted.sha256.as_str()),
            Some(booted.scope_sha256.as_str()),
        );
        assert!(!booted.replaces(full, None));
        // A release changes the revision, and on a Standalone install the host Agent's
        // port with it: a generation System signs for stays.
        let released = write(grant("http://127.0.0.1:1/", "source:b"));
        assert!(!released.replaces(full, scope));
        assert!(!write(grant("http://127.0.0.1:2/", "source:b")).replaces(full, scope));
        // A generation System does not sign the booted revision for boots again, as
        // does one booted before grants were recorded.
        assert!(released.replaces(full, None));
        assert!(released.replaces(None, None));
        // Any other field still needs a new generation.
        let mut others = vec![serde_json::json!({"org": booted_grant(), "second": booted_grant()})];
        for (field, value) in [
            ("tenantId", "other"),
            ("projectId", "other"),
            ("applicationId", "other"),
        ] {
            let mut other = serde_json::json!({"org": booted_grant()});
            other["org"][field] = value.into();
            others.push(other);
        }
        for other in others {
            assert!(write(other.clone()).replaces(full, scope), "{other}");
        }
        // Organizations on different revisions name no single revision to record.
        let mut mixed = serde_json::json!({"org": booted_grant(), "second": booted_grant()});
        mixed["second"]["revision"] = "source:b".into();
        assert_eq!(write(mixed).revision, None);
        assert_eq!(write(serde_json::json!({})).revision, None);
        assert_eq!(write(serde_json::json!({"current": true})).revision, None);
    }
    fn booted_grant() -> serde_json::Value {
        serde_json::json!({"tenantId": "t", "projectId": "p",
            "runtimeUrl": "http://127.0.0.1:1/", "applicationId": "system-agent",
            "revision": "source:a"})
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
    fn broker_delivery_sandbox_keeps_the_owners_model_and_context_without_credentials() {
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
        let bedrock =
            ExecutionConfig::parse("studio", "bedrock", Some("us.anthropic.claude-sonnet-5-5"))
                .unwrap();
        let bedrock_environment = model_relay_environment(&bedrock);
        assert!(bedrock_environment.contains("SYSTEM_AGENT_MODEL_PROVIDER='bedrock'\n"));
        assert!(
            bedrock_environment
                .contains("SYSTEM_AGENT_MODEL_ID='us.anthropic.claude-sonnet-5-5'\n")
        );
        assert_eq!(bedrock_environment.lines().count(), 6);
        assert!(!bedrock_environment.contains("AWS_"));
        assert!(!bedrock_environment.contains("GOOGLE_"));
        let explicit = ExecutionConfig::parse("studio", "openai", Some("gpt-exact-model")).unwrap();
        let environment = model_relay_environment(&explicit);
        assert!(environment.contains("SYSTEM_AGENT_MODEL_PROVIDER='openai'\n"));
        assert!(environment.contains("SYSTEM_AGENT_MODEL_ID='gpt-exact-model'\n"));
    }

    #[test]
    fn bindings_match_the_sandbox_binding_contract() {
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
