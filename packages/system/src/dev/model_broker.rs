//! The model broker every `cargo dev` stack runs: it holds the stack's model credential,
//! as the hosted broker does. Chief, the lifecycle owner and the sandboxes reach models only
//! through it, with Studio's budget on each call. The model path is AWS Bedrock with the
//! developer's own AWS sign-in when one is configured, or OpenRouter
//! (`DEV_MODEL_PROVIDER=openrouter`) with the OpenRouter key `.env` names. Only the broker
//! process receives that credential, because every child starts from a cleared environment
//! (`stack::command`). With neither, the stack has no installation model and runs no broker:
//! the person connects a provider in Studio's first-run setup, as on a Standalone install.
use super::{
    layout::{Layout, Ports, ports, slot},
    secrets::{private_dir, private_file, token},
};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use uuid::Uuid;

/// The developer's own OpenRouter key: Jev decisions on any stack, and the model path when
/// `DEV_MODEL_PROVIDER=openrouter`.
pub const KEY: &str = "MODEL_BROKER_INSTALL_OPENROUTER_API_KEY";
pub const DEV_MODEL_PROVIDER: &str = "DEV_MODEL_PROVIDER";
/// `DEV_MODEL_PROVIDER=none`: no installation model even with AWS configured.
const NO_PROVIDER: &str = "none";
/// The model a Standalone Mac install packages its agent with (`native-local-darwin-smoke.py`
/// requires `chatgpt`): only the fallback when Studio has no model choice for a call.
const STANDALONE_AGENT_MODEL: (&str, &str) = ("chatgpt", "gpt-6.1-sol");
pub const DEV_BEDROCK_REGION: &str = "DEV_BEDROCK_REGION";
pub const DEV_BEDROCK_MODEL_ID: &str = "DEV_BEDROCK_MODEL_ID";
pub const DEFAULT_BEDROCK_REGION: &str = "us-west-2";
pub const DEFAULT_BEDROCK_MODEL_ID: &str = "us.anthropic.claude-sonnet-4-6";
/// The one model a platform OpenRouter connection may serve (Studio's `platform.rs` and
/// the broker's `config.rs` both refuse any other).
pub const OPENROUTER_MODEL_ID: &str = "particle-ai/particle-1";
const BEDROCK_PROVIDER: &str = "anthropic.messages";
const OPENROUTER_PROVIDER: &str = "openrouter.chat";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BedrockConfig {
    pub region: String,
    pub model_id: String,
}

/// Where the stack's model calls go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelPath {
    Bedrock(BedrockConfig),
    OpenRouter,
}

impl ModelPath {
    /// The agent's `SYSTEM_AGENT_MODEL_PROVIDER` and `SYSTEM_AGENT_MODEL_ID`.
    pub fn agent_model(&self) -> (&'static str, &str) {
        match self {
            Self::Bedrock(cfg) => ("bedrock", &cfg.model_id),
            Self::OpenRouter => ("openrouter", OPENROUTER_MODEL_ID),
        }
    }

    fn connection_provider(&self) -> &'static str {
        match self {
            Self::Bedrock(_) => BEDROCK_PROVIDER,
            Self::OpenRouter => OPENROUTER_PROVIDER,
        }
    }
}

/// Artifacts returned by [`prepare`] for wiring Studio, Chief, and `minion-owner`.
pub struct Prepared {
    pub authority: String,
    pub ingress_token_file: PathBuf,
    pub ca_file: PathBuf,
}

/// Whether `.env` names the developer's OpenRouter key.
pub fn openrouter_key_present() -> bool {
    env::var_os(KEY).is_some_and(|key| !key.is_empty())
}

/// Whether `.env` or the shell names an AWS sign-in (a profile or exported keys).
fn aws_configured() -> bool {
    aws_configured_from(
        env::var("AWS_PROFILE").ok().as_deref(),
        env::var("AWS_ACCESS_KEY_ID").ok().as_deref(),
    )
}

/// A blank value (`AWS_PROFILE=` in `.env`) names nothing.
fn aws_configured_from(profile: Option<&str>, access_key: Option<&str>) -> bool {
    [profile, access_key]
        .into_iter()
        .any(|value| value.is_some_and(|value| !value.trim().is_empty()))
}

/// Ends each Bedrock sign-in error: the way to start without Bedrock.
const WITHOUT_BEDROCK: &str = "To start without Bedrock and choose a provider in Studio's \
     first-run setup instead, set DEV_MODEL_PROVIDER=none";

/// The stack's installation model, from `.env` and the shell: `DEV_MODEL_PROVIDER` when
/// set, otherwise Bedrock when AWS is configured. `None` leaves the choice to the person in
/// Studio's first-run setup.
pub fn selected() -> Result<Option<ModelPath>> {
    select_from_vars(
        env::var(DEV_MODEL_PROVIDER).ok().as_deref(),
        env::var(DEV_BEDROCK_REGION).ok().as_deref(),
        env::var("AWS_REGION").ok().as_deref(),
        env::var(DEV_BEDROCK_MODEL_ID).ok().as_deref(),
        openrouter_key_present(),
        aws_configured(),
    )
}

/// The agent's `SYSTEM_AGENT_MODEL_PROVIDER` and `SYSTEM_AGENT_MODEL_ID`: the installation
/// model, or with none the model a Standalone install packages.
pub fn agent_model(path: Option<&ModelPath>) -> (&'static str, &str) {
    path.map_or(STANDALONE_AGENT_MODEL, ModelPath::agent_model)
}

fn select_from_vars(
    provider: Option<&str>,
    dev_region: Option<&str>,
    aws_region: Option<&str>,
    model_id: Option<&str>,
    openrouter_key: bool,
    aws_configured: bool,
) -> Result<Option<ModelPath>> {
    match provider.map(str::trim).unwrap_or_default() {
        "" if !aws_configured => return Ok(None),
        NO_PROVIDER => return Ok(None),
        "" | "bedrock" => {}
        "openrouter" if openrouter_key => return Ok(Some(ModelPath::OpenRouter)),
        "openrouter" => bail!("{DEV_MODEL_PROVIDER}=openrouter needs {KEY} in .env"),
        other => bail!(
            "{DEV_MODEL_PROVIDER} must be `bedrock`, `openrouter` or `{NO_PROVIDER}`, not `{other}`"
        ),
    }
    let region = dev_region
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| aws_region.map(str::trim).filter(|value| !value.is_empty()))
        .unwrap_or(DEFAULT_BEDROCK_REGION)
        .to_owned();
    let model_id = model_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_BEDROCK_MODEL_ID)
        .to_owned();
    validate_bedrock(&region, &model_id)?;
    Ok(Some(ModelPath::Bedrock(BedrockConfig { region, model_id })))
}

/// Matches `apps/studio/server/src/model_access/platform.rs` (`Binding::validate`).
pub fn validate_bedrock(region: &str, model_id: &str) -> Result<()> {
    let parts: Vec<_> = region.split('-').collect();
    let valid_region = (3..=4).contains(&parts.len())
        && region.len() <= 32
        && parts[..parts.len() - 1]
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_lowercase()))
        && parts
            .last()
            .is_some_and(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()));
    if !valid_region {
        bail!("invalid Bedrock region `{region}`");
    }
    let valid_model = model_id
        .strip_prefix("us.")
        .unwrap_or(model_id)
        .strip_prefix("anthropic.claude-")
        .is_some_and(|rest| !rest.is_empty())
        && model_id.len() <= 128
        && model_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b));
    if !valid_model {
        bail!(
            "invalid Bedrock model ID `{model_id}`: must start with `anthropic.claude-` or \
             `us.anthropic.claude-` and use only ASCII alphanumeric, `-`, `.`, `_` (no `:0`)"
        );
    }
    Ok(())
}

/// The developer's AWS sign-in the broker calls Bedrock with: a profile (`AWS_PROFILE`,
/// such as an SSO profile), or short-lived keys already exported in the shell.
enum AwsSignIn {
    Profile(String),
    Environment,
}

fn aws_sign_in() -> Result<AwsSignIn> {
    let profile = env::var("AWS_PROFILE")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if let Some(profile) = profile {
        validate_aws_profile(&profile).map_err(|error| anyhow!("{error}. {WITHOUT_BEDROCK}"))?;
        return Ok(AwsSignIn::Profile(profile));
    }
    if aws_configured_from(None, env::var("AWS_ACCESS_KEY_ID").ok().as_deref()) {
        return Ok(AwsSignIn::Environment);
    }
    bail!(
        "{}",
        missing_sign_in(env::var_os("GOOGLE_CLOUD_PROJECT").is_some())
    )
}

/// The start error with no AWS sign-in; a developer still carrying the old Google
/// settings learns they no longer do anything.
fn missing_sign_in(google_settings: bool) -> String {
    let mut message = format!(
        "{DEV_MODEL_PROVIDER}=bedrock calls AWS Bedrock with your own AWS sign-in: set \
         AWS_PROFILE in .env to the profile you sign in with (for example an SSO profile; \
         `aws configure list-profiles` lists them), set {DEV_MODEL_PROVIDER}=openrouter with \
         {KEY}, or remove {DEV_MODEL_PROVIDER} to choose a provider in Studio's first-run \
         setup. See apps/cli/README.md"
    );
    if google_settings {
        message.push_str(
            ". GOOGLE_CLOUD_PROJECT and SUPABUILD_SANDBOX_PROVISIONER (the old Vertex \
             settings) are no longer used; remove them from .env or your dev.env",
        );
    }
    message
}

/// Stops before any build when the stack's model credential cannot work: Bedrock needs a
/// live AWS sign-in (credentials are checked, never printed).
pub fn preflight(path: &ModelPath) -> Result<()> {
    let ModelPath::Bedrock(bedrock) = path else {
        return Ok(());
    };
    check_sign_in(Command::new("aws"), &aws_sign_in()?, &bedrock.region)
}

/// The shell credential variables. With `AWS_PROFILE` set, the broker gets only the
/// profile (its environment is cleared), so the profile check drops these too.
const SHELL_KEYS: [&str; 3] = [
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
];

/// Asks the AWS CLI (`aws`) whether the credentials the broker will use work now. A
/// profile must hand out credentials; keys exported in the shell must still be accepted
/// by AWS (in the Bedrock region, as STS is regional), so expired session keys stop the
/// start instead of the first model call. Output is discarded: only the CLI's last error
/// line is shown.
fn check_sign_in(mut command: Command, sign_in: &AwsSignIn, region: &str) -> Result<()> {
    match sign_in {
        AwsSignIn::Profile(profile) => {
            for key in SHELL_KEYS {
                command.env_remove(key);
            }
            command
                .args(["configure", "export-credentials", "--profile", profile])
                .args(["--format", "process"])
        }
        AwsSignIn::Environment => command.args(["sts", "get-caller-identity", "--region", region]),
    };
    let output = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .context("the AWS CLI (`aws`) is required for Bedrock; install it and sign in")?;
    if output.status.success() {
        return Ok(());
    }
    let reason = String::from_utf8_lossy(&output.stderr)
        .lines()
        .rfind(|line| !line.trim().is_empty())
        .unwrap_or_default()
        .trim()
        .to_owned();
    match sign_in {
        AwsSignIn::Profile(profile) => bail!(
            "AWS profile `{profile}` has no live sign-in ({reason}). Run `aws sso login \
             --profile {profile}` (or sign in to that profile your usual way) and start again. \
             {WITHOUT_BEDROCK}"
        ),
        AwsSignIn::Environment => bail!(
            "The AWS CLI could not use the keys exported in your shell (AWS_ACCESS_KEY_ID; \
             {reason}). \
             Session keys expire: export fresh ones, or set AWS_PROFILE to a profile you sign \
             in to, and start again. {WITHOUT_BEDROCK}"
        ),
    }
}

/// Derived platform connection ID matching `apps/studio/server/src/model_access/connections.rs`.
pub fn platform_connection_id(tenant: &str, org: Uuid, provider: &str) -> Uuid {
    Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!("model-connection/{provider}/{tenant}/{org}").as_bytes(),
    )
}

/// Generates a 64-character lowercase hexadecimal token from 32 random bytes.
/// (`secrets::token()` is 43-char base64 and fails `apps/agent/src/model_broker.rs:329`.)
pub fn hex_token_64() -> Result<String> {
    let mut bytes = [0u8; 32];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn sha256_hex(input: &str) -> String {
    Sha256::digest(input.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Validates an AWS profile name against `[A-Za-z0-9._-]+` (no leading `-`).
pub fn validate_aws_profile(profile: &str) -> Result<()> {
    if profile.is_empty()
        || profile.starts_with('-')
        || !profile
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        bail!("invalid AWS_PROFILE `{profile}`: must match [A-Za-z0-9._-]+");
    }
    Ok(())
}

/// Renders the private `aws-config` file for `AWS_PROFILE` forwarding, guarding against
/// recursion into our own generated file while preserving an outer `AWS_CONFIG_FILE` if set.
/// The broker's AWS SDK has no SSO support, so the AWS CLI hands it the profile's
/// short-lived credentials (`credential_process`), asked again as they expire.
pub fn render_aws_config(
    profile: &str,
    region: &str,
    generated_path: &Path,
    outer_aws_config: Option<&str>,
) -> Result<String> {
    validate_aws_profile(profile)?;
    let outer = outer_aws_config
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .filter(|value| Path::new(value) != generated_path);
    let config_env = match outer {
        Some(path) => {
            if path.bytes().any(|b| matches!(b, b'\n' | b'\r' | b'\0')) {
                bail!("AWS_CONFIG_FILE contains invalid control characters");
            }
            format!("AWS_CONFIG_FILE={}", shell_quote(path))
        }
        None => "-u AWS_CONFIG_FILE".to_owned(),
    };
    Ok(format!(
        "[profile dev-bedrock]\n\
         region = {region}\n\
         credential_process = env -u AWS_SHARED_CREDENTIALS_FILE {config_env} \
         aws configure export-credentials --profile {profile} --format process\n"
    ))
}

fn shell_quote(value: &str) -> String {
    if value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/._:@+-".contains(&b))
    {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

/// The broker's `config.json`: the stack's one tenant with its one platform connection.
/// The broker reaches Studio's `/internal/models/*` through the loopback TLS proxy.
fn build_config_json(
    tenant: &str,
    org: Uuid,
    ports: Ports,
    ingress_sha256: &str,
    studio_ca_pem: &str,
    authority_file: &Path,
    path: &ModelPath,
) -> Value {
    let id = platform_connection_id(tenant, org, path.connection_provider());
    let connection = match path {
        ModelPath::Bedrock(cfg) => json!({
            "id": id, "revision": 1, "verified": true,
            "bedrock": { "region": cfg.region },
            "models": [cfg.model_id],
        }),
        ModelPath::OpenRouter => json!({
            "id": id, "revision": 1, "verified": true,
            "openrouter": true,
            "models": [OPENROUTER_MODEL_ID],
        }),
    };
    json!({
        "tenants": [{
            "tenant_id": tenant,
            "ingress_token_sha256": ingress_sha256,
            "studio_url": format!("https://127.0.0.1:{}/", ports.studio_tls),
            "studio_ca_pem": studio_ca_pem,
            "studio_authority_file": authority_file,
            "connections": [connection],
        }],
    })
}

/// Writes the broker's private configuration and returns its process and credentials.
/// A fresh authority and ingress token are minted on each start.
pub fn prepare(
    layout: &Layout,
    binary: &Path,
    organization: &str,
    path: &ModelPath,
) -> Result<(Command, Prepared)> {
    super::gateway::ensure_pki(layout)?;
    let dir = layout.path("model-broker");
    private_dir(&dir)?;

    let authority = token()?;
    let authority_file = dir.join("studio-authority");
    private_file(&authority_file, authority.as_bytes())?;

    let ingress_token = hex_token_64()?;
    let ingress_token_file = dir.join("ingress-token");
    private_file(&ingress_token_file, ingress_token.as_bytes())?;
    let ingress_sha256 = sha256_hex(&ingress_token);

    let ca_file = layout.path("tls/ca.crt");
    let studio_ca_pem = fs::read_to_string(&ca_file)?;
    let org = Uuid::parse_str(organization)
        .with_context(|| format!("invalid organization UUID `{organization}`"))?;
    let tenant = slot().tenant();
    let config = build_config_json(
        &tenant,
        org,
        ports(),
        &ingress_sha256,
        &studio_ca_pem,
        &authority_file,
        path,
    );

    // Made once and kept: the install's anonymous OpenRouter app id stays the same.
    let salt_file = dir.join("attribution-salt");
    if !salt_file.is_file() {
        private_file(&salt_file, token()?.as_bytes())?;
    }
    let salt = fs::read_to_string(&salt_file)?;
    let file = dir.join("config.json");
    private_file(&file, &serde_json::to_vec_pretty(&config)?)?;
    // Completion receipts for Studio wait here; an OpenRouter connection needs it.
    let outbox = dir.join("outbox");
    private_dir(&outbox)?;

    let mut broker = super::stack::command(binary);
    broker
        .env("MODEL_BROKER_CONFIG_FILE", &file)
        .env("MODEL_BROKER_BIND_PORT", ports().model_broker.to_string())
        .env("MODEL_BROKER_OUTBOX_DIR", &outbox)
        .env("MODEL_BROKER_ATTRIBUTION_SALT", salt.trim());
    // Always as the install's own key: the developer pays OpenRouter, so the broker asks no
    // billing service. Under the platform key's name it would leave the tenant out.
    if let Some(key) = env::var_os(KEY).filter(|value| !value.is_empty()) {
        broker.env(KEY, key);
    }
    if let ModelPath::Bedrock(cfg) = path {
        apply_aws_credentials(&mut broker, &dir, &cfg.region)?;
    }

    Ok((
        broker,
        Prepared {
            authority,
            ingress_token_file,
            ca_file,
        },
    ))
}

fn apply_aws_credentials(broker: &mut Command, dir: &Path, region: &str) -> Result<()> {
    match aws_sign_in()? {
        AwsSignIn::Profile(profile) => {
            let aws_config_path = dir.join("aws-config");
            let outer_config = env::var("AWS_CONFIG_FILE").ok();
            let contents =
                render_aws_config(&profile, region, &aws_config_path, outer_config.as_deref())?;
            private_file(&aws_config_path, contents.as_bytes())?;
            broker
                .env("AWS_CONFIG_FILE", &aws_config_path)
                .env("AWS_PROFILE", "dev-bedrock")
                .env("AWS_SDK_LOAD_CONFIG", "1");
        }
        AwsSignIn::Environment => {
            for key in SHELL_KEYS {
                if let Some(value) = env::var_os(key).filter(|value| !value.is_empty()) {
                    broker.env(key, value);
                }
            }
        }
    }
    broker.env("AWS_REGION", region);
    Ok(())
}

/// Studio's installation (platform) binding: `STUDIO_BEDROCK_BINDING_JSON` or
/// `STUDIO_OPENROUTER_BINDING_JSON`.
fn platform_binding(tenant: &str, path: &ModelPath) -> (&'static str, String) {
    let (name, binding) = match path {
        ModelPath::Bedrock(cfg) => (
            "STUDIO_BEDROCK_BINDING_JSON",
            json!({"region": cfg.region, "model_id": cfg.model_id}),
        ),
        ModelPath::OpenRouter => (
            "STUDIO_OPENROUTER_BINDING_JSON",
            json!({"model_id": OPENROUTER_MODEL_ID}),
        ),
    };
    let value = json!({
        "tenant_id": tenant,
        "platform_connection": "derived",
        "binding": binding,
    });
    (name, value.to_string())
}

/// What Studio needs to admit model calls through the broker, and Jev decisions when
/// `.env` names an OpenRouter key.
pub fn studio_environment(
    authority: &str,
    path: &ModelPath,
    policy_json: &str,
) -> Vec<(&'static str, String)> {
    studio_environment_for(
        authority,
        path,
        policy_json,
        openrouter_key_present(),
        &slot().tenant(),
        ports(),
    )
}

fn studio_environment_for(
    authority: &str,
    path: &ModelPath,
    policy_json: &str,
    openrouter_present: bool,
    tenant: &str,
    ports: Ports,
) -> Vec<(&'static str, String)> {
    let mut vars = vec![
        platform_binding(tenant, path),
        ("STUDIO_MODEL_TENANT_ID", tenant.to_owned()),
        ("STUDIO_MODEL_BROKER_AUTHORITY", authority.to_owned()),
        (
            "STUDIO_MODEL_INTERACTIVE_POLICY_JSON",
            policy_json.to_owned(),
        ),
    ];
    if openrouter_present {
        vars.push((
            "STUDIO_VERTEX_BROKER_URL",
            format!("http://127.0.0.1:{}", ports.model_broker),
        ));
        vars.push(("STUDIO_VERTEX_BROKER_AUTHORITY", authority.to_owned()));
    }
    vars
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dev::layout::Slot;

    fn bedrock(region: &str, model: &str) -> ModelPath {
        ModelPath::Bedrock(BedrockConfig {
            region: region.into(),
            model_id: model.into(),
        })
    }

    /// A stand-in `aws` under its own file name (rewriting one file that another test's
    /// fork may still hold open can fail with ETXTBSY on Linux). It records its arguments
    /// and whether shell keys reached it in `<name>.args`, then runs `script`. The command
    /// carries a shell key, as a developer's shell might.
    fn fake_aws(dir: &Path, name: &str, script: &str) -> (Command, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let aws = dir.join(name);
        let args = dir.join(format!("{name}.args"));
        fs::write(
            &aws,
            format!(
                "#!/bin/sh\necho \"$@ keys=${{AWS_ACCESS_KEY_ID:-none}}\" > '{}'\n{script}\n",
                args.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&aws, fs::Permissions::from_mode(0o755)).unwrap();
        let mut command = Command::new(&aws);
        command.env("AWS_ACCESS_KEY_ID", "AKIATESTSHELLKEY");
        (command, args)
    }

    #[test]
    fn preflight_checks_shell_keys_with_sts_and_stops_on_expired_ones() {
        let dir = tempfile::tempdir().unwrap();
        let (expired, args) = fake_aws(
            dir.path(),
            "aws-expired",
            "echo 'An error occurred (ExpiredToken) when calling the GetCallerIdentity \
             operation: The security token included in the request is expired' >&2; exit 254",
        );
        let error = check_sign_in(expired, &AwsSignIn::Environment, "us-west-2")
            .unwrap_err()
            .to_string();
        assert_eq!(
            fs::read_to_string(args).unwrap().trim(),
            "sts get-caller-identity --region us-west-2 keys=AKIATESTSHELLKEY"
        );
        assert!(
            error.contains("The AWS CLI could not use the keys exported in your shell"),
            "{error}"
        );
        assert!(error.contains("ExpiredToken"), "{error}");
        assert!(error.contains("DEV_MODEL_PROVIDER=none"), "{error}");

        let (live, _) = fake_aws(
            dir.path(),
            "aws-live",
            "echo '{\"Account\":\"hidden\"}'; exit 0",
        );
        check_sign_in(live, &AwsSignIn::Environment, "us-west-2").unwrap();

        // With AWS_PROFILE and shell keys both set, the broker uses the profile only, so
        // the check runs the profile with the shell keys removed.
        let (profile, args) = fake_aws(
            dir.path(),
            "aws-profile",
            "echo 'Token has expired' >&2; exit 255",
        );
        let error = check_sign_in(profile, &AwsSignIn::Profile("dev-sso".into()), "us-west-2")
            .unwrap_err()
            .to_string();
        assert_eq!(
            fs::read_to_string(args).unwrap().trim(),
            "configure export-credentials --profile dev-sso --format process keys=none"
        );
        assert!(error.contains("aws sso login --profile dev-sso"), "{error}");
        assert!(error.contains("DEV_MODEL_PROVIDER=none"), "{error}");
    }

    #[test]
    fn missing_sign_in_says_the_vertex_settings_are_unused() {
        assert!(!missing_sign_in(false).contains("GOOGLE_CLOUD_PROJECT"));
        let message = missing_sign_in(true);
        assert!(message.contains("set AWS_PROFILE"), "{message}");
        assert!(
            message.contains("GOOGLE_CLOUD_PROJECT and SUPABUILD_SANDBOX_PROVISIONER"),
            "{message}"
        );
        assert!(message.contains("no longer used"), "{message}");
        assert!(message.contains("first-run setup"), "{message}");
    }

    #[test]
    fn hex_token_is_64_lowercase_hex_chars() {
        let a = hex_token_64().unwrap();
        let b = hex_token_64().unwrap();
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')));
        assert_ne!(a, b);
    }

    #[test]
    fn bedrock_is_the_default_with_aws_and_openrouter_needs_its_key() {
        let defaults = Some(bedrock("us-west-2", "us.anthropic.claude-sonnet-4-6"));
        let select = |provider, model, openrouter, aws| {
            select_from_vars(provider, None, None, model, openrouter, aws)
        };
        assert_eq!(select(None, None, false, true).unwrap(), defaults);
        assert_eq!(select(Some("bedrock"), None, true, true).unwrap(), defaults);
        // Chosen explicitly, Bedrock stays the path (the preflight then names the sign-in).
        assert_eq!(
            select(Some("bedrock"), None, false, false).unwrap(),
            defaults
        );
        assert_eq!(
            select(Some("openrouter"), None, true, false).unwrap(),
            Some(ModelPath::OpenRouter)
        );
        assert!(select(Some("openrouter"), None, false, true).is_err());
        for retired in ["vertex", "openai"] {
            assert!(select(Some(retired), None, true, true).is_err());
        }

        assert_eq!(
            select_from_vars(None, None, Some("us-east-1"), None, false, true).unwrap(),
            Some(bedrock("us-east-1", "us.anthropic.claude-sonnet-4-6"))
        );
        assert_eq!(
            select_from_vars(
                None,
                Some("eu-west-1"),
                Some("us-east-1"),
                Some("anthropic.claude-sonnet-4-6"),
                false,
                true,
            )
            .unwrap(),
            Some(bedrock("eu-west-1", "anthropic.claude-sonnet-4-6"))
        );

        for bad in [
            "us.anthropic.claude-sonnet-4-6:0",
            "gemini-4-hydrogen",
            "anthropic.claude-",
            "us.anthropic.claude-x?key=1",
            "eu.anthropic.claude-sonnet-4-6",
        ] {
            assert!(
                select(None, Some(bad), false, true).is_err(),
                "expected invalid model `{bad}`"
            );
        }
        for bad in ["us-west-2.evil.test", "us-west", "US-WEST-2", "us-west-a"] {
            assert!(
                select_from_vars(None, Some(bad), None, None, false, true).is_err(),
                "expected invalid region `{bad}`"
            );
        }
    }

    #[test]
    fn aws_is_configured_by_a_profile_or_shell_keys_never_by_blanks() {
        assert!(aws_configured_from(Some("dev-sso"), None));
        assert!(aws_configured_from(None, Some("ASIATESTKEY")));
        assert!(aws_configured_from(Some(""), Some("ASIATESTKEY")));
        for (profile, key) in [(None, None), (Some(""), None), (Some("  "), Some(""))] {
            assert!(!aws_configured_from(profile, key), "{profile:?} {key:?}");
        }
        // An invalid profile still counts, so its start error names it.
        assert!(aws_configured_from(Some("-bad"), None));
        let error = validate_aws_profile("-bad")
            .map_err(|error| anyhow!("{error}. {WITHOUT_BEDROCK}"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("DEV_MODEL_PROVIDER=none"), "{error}");
    }

    /// The fallback is the model the Standalone agent starts with: the smoke check that
    /// qualifies a Standalone Mac release requires `chatgpt`, and the agent's own default
    /// for `chatgpt` names the model. A change to either shows up here; `check_scope.py`
    /// (`SYSTEM_PINNED_AGENT_PATHS`) runs this test for a change to the agent's file.
    #[test]
    fn the_fallback_agent_model_is_the_standalone_one() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let smoke = fs::read_to_string(root.join("scripts/native-local-darwin-smoke.py")).unwrap();
        let (provider, model) = STANDALONE_AGENT_MODEL;
        assert!(
            smoke.contains(&format!(
                "execution.get(\"modelProvider\") != \"{provider}\""
            )),
            "the Standalone smoke check no longer requires `{provider}`"
        );
        let execution = fs::read_to_string(root.join("apps/agent/src/execution.rs")).unwrap();
        assert!(
            execution.contains(&format!("ChatGpt = \"{provider}\"")),
            "the agent no longer names its ChatGPT provider `{provider}`"
        );
        let default = execution
            .split_once("fn default_model(self)")
            .and_then(|(_, body)| body.lines().find(|line| line.contains("Self::ChatGpt")))
            .and_then(|line| line.split('"').nth(1));
        assert_eq!(
            default,
            Some(model),
            "the agent's default `{provider}` model is no longer `{model}`"
        );
    }

    #[test]
    fn without_aws_the_person_chooses_a_provider_in_studio() {
        // No AWS sign-in and no provider named: no installation model, whatever the key.
        for openrouter in [false, true] {
            assert_eq!(
                select_from_vars(None, None, None, None, openrouter, false).unwrap(),
                None
            );
            assert_eq!(
                select_from_vars(Some(" "), None, None, None, openrouter, false).unwrap(),
                None
            );
        }
        // `none` asks for the first-run choice even with AWS configured.
        assert_eq!(
            select_from_vars(Some("none"), None, None, None, true, true).unwrap(),
            None
        );
        // The agent then starts with the model a Standalone install packages.
        assert_eq!(agent_model(None), ("chatgpt", "gpt-6.1-sol"));
        assert_eq!(
            agent_model(Some(&ModelPath::OpenRouter)),
            ("openrouter", OPENROUTER_MODEL_ID)
        );
    }

    #[test]
    fn platform_connection_id_matches_studio_uuid_v5_formula() {
        let org = Uuid::parse_str("11111111-2222-3333-4444-555555555555").unwrap();
        let expected = Uuid::new_v5(
            &Uuid::NAMESPACE_URL,
            b"model-connection/anthropic.messages/local-team/11111111-2222-3333-4444-555555555555",
        );
        assert_eq!(
            platform_connection_id("local-team", org, BEDROCK_PROVIDER),
            expected
        );
    }

    #[test]
    fn config_has_one_platform_connection_for_the_selected_path() {
        let org = Uuid::parse_str("11111111-2222-3333-4444-555555555555").unwrap();
        let ports = Slot::default().ports();
        let digest = sha256_hex(&"a".repeat(64));
        let auth_file = Path::new("/state/model-broker/studio-authority");
        let config = |path: &ModelPath| {
            build_config_json("local-team", org, ports, &digest, "CA", auth_file, path)
        };

        let bedrock = config(&bedrock("us-west-2", "us.anthropic.claude-sonnet-4-6"));
        assert!(bedrock.get("google_subject").is_none());
        assert_eq!(
            bedrock["tenants"][0]["studio_url"],
            format!("https://127.0.0.1:{}/", ports.studio_tls)
        );
        let conn = &bedrock["tenants"][0]["connections"][0];
        assert_eq!(
            conn["id"],
            json!(platform_connection_id("local-team", org, BEDROCK_PROVIDER))
        );
        assert_eq!(conn["verified"], true);
        assert_eq!(conn["bedrock"]["region"], "us-west-2");
        assert_eq!(conn["models"], json!(["us.anthropic.claude-sonnet-4-6"]));

        let router = config(&ModelPath::OpenRouter);
        let conn = &router["tenants"][0]["connections"][0];
        assert_eq!(
            conn["id"],
            json!(platform_connection_id(
                "local-team",
                org,
                OPENROUTER_PROVIDER
            ))
        );
        assert_eq!(conn["openrouter"], true);
        assert!(conn.get("bedrock").is_none());
        assert_eq!(conn["models"], json!([OPENROUTER_MODEL_ID]));
    }

    #[test]
    fn aws_config_validates_profile_and_guards_recursion() {
        let generated = Path::new("/state/model-broker/aws-config");

        let text = render_aws_config("dev_sso-1.0", "us-west-2", generated, None).unwrap();
        assert!(text.contains("[profile dev-bedrock]\n"));
        assert!(text.contains("region = us-west-2\n"));
        assert!(text.contains(
            "credential_process = env -u AWS_SHARED_CREDENTIALS_FILE -u AWS_CONFIG_FILE \
             aws configure export-credentials --profile dev_sso-1.0 --format process\n"
        ));

        let text = render_aws_config(
            "my-sso",
            "us-east-1",
            generated,
            Some("/Users/dev/.aws/custom config"),
        )
        .unwrap();
        assert!(text.contains(concat!(
            "credential_process = env -u AWS_SHARED_CREDENTIALS_FILE ",
            "AWS_CONFIG_FILE='/Users/dev/.aws/custom config' ",
            "aws configure export-credentials --profile my-sso --format process\n"
        )));

        let text = render_aws_config(
            "dev-bedrock",
            "us-west-2",
            generated,
            Some("/state/model-broker/aws-config"),
        )
        .unwrap();
        assert!(text.contains("env -u AWS_SHARED_CREDENTIALS_FILE -u AWS_CONFIG_FILE"));

        for bad in ["", "foo bar", "foo;id", "../evil", "-flag", "a\nb"] {
            assert!(
                render_aws_config(bad, "us-west-2", generated, None).is_err(),
                "expected invalid profile `{bad}`"
            );
        }
    }

    #[test]
    fn studio_gets_the_platform_binding_and_jev_only_with_a_key() {
        let ports = Slot::default().ports();
        let policy = "{\"max_calls\":100}";
        let names =
            |vars: &[(&'static str, String)]| vars.iter().map(|(k, _)| *k).collect::<Vec<_>>();

        let bedrock_vars = studio_environment_for(
            "auth-1",
            &bedrock("us-west-2", "us.anthropic.claude-sonnet-4-6"),
            policy,
            false,
            "local-team",
            ports,
        );
        assert_eq!(
            names(&bedrock_vars),
            [
                "STUDIO_BEDROCK_BINDING_JSON",
                "STUDIO_MODEL_TENANT_ID",
                "STUDIO_MODEL_BROKER_AUTHORITY",
                "STUDIO_MODEL_INTERACTIVE_POLICY_JSON",
            ]
        );
        let binding: Value = serde_json::from_str(&bedrock_vars[0].1).unwrap();
        assert_eq!(binding["platform_connection"], "derived");
        assert_eq!(binding["binding"]["region"], "us-west-2");

        let router_vars = studio_environment_for(
            "auth-2",
            &ModelPath::OpenRouter,
            policy,
            true,
            "local-team",
            ports,
        );
        assert_eq!(
            names(&router_vars),
            [
                "STUDIO_OPENROUTER_BINDING_JSON",
                "STUDIO_MODEL_TENANT_ID",
                "STUDIO_MODEL_BROKER_AUTHORITY",
                "STUDIO_MODEL_INTERACTIVE_POLICY_JSON",
                "STUDIO_VERTEX_BROKER_URL",
                "STUDIO_VERTEX_BROKER_AUTHORITY",
            ]
        );
        let binding: Value = serde_json::from_str(&router_vars[0].1).unwrap();
        assert_eq!(binding["binding"], json!({"model_id": OPENROUTER_MODEL_ID}));
    }
}
