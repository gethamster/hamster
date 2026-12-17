//! The model broker for Studio's decision calls (Jev through OpenRouter) and local
//! AWS Bedrock routing (`DEV_MODEL_PROVIDER=bedrock`). It runs only when `.env` names an
//! install OpenRouter key or enables Bedrock dev mode; without either, `cargo dev` builds
//! and starts nothing more. Only the broker process receives provider or AWS credentials,
//! because every child starts from a cleared environment (`stack::command`).
use super::{
    layout::{Layout, Ports, ports, slot},
    secrets::{private_dir, private_file, token},
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};
use uuid::Uuid;

pub const KEY: &str = "MODEL_BROKER_INSTALL_OPENROUTER_API_KEY";
pub const DEV_MODEL_PROVIDER: &str = "DEV_MODEL_PROVIDER";
pub const DEV_BEDROCK_REGION: &str = "DEV_BEDROCK_REGION";
pub const DEV_BEDROCK_MODEL_ID: &str = "DEV_BEDROCK_MODEL_ID";
pub const DEFAULT_BEDROCK_REGION: &str = "us-west-2";
pub const DEFAULT_BEDROCK_MODEL_ID: &str = "us.anthropic.claude-sonnet-4-6";
const BEDROCK_PROVIDER: &str = "anthropic.messages";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BedrockConfig {
    pub region: String,
    pub model_id: String,
}

/// Artifacts returned by [`prepare`] for wiring Studio, Chief, and `minion-owner`.
pub struct Prepared {
    pub authority: String,
    pub ingress_token_file: PathBuf,
    pub ca_file: PathBuf,
}

/// Whether `.env` names an install OpenRouter key for Jev decision calls.
pub fn openrouter_key_present() -> bool {
    env::var_os(KEY).is_some_and(|key| !key.is_empty())
}

/// Parses and validates local Bedrock configuration from the process environment.
/// Returns `Ok(None)` when `DEV_MODEL_PROVIDER` is unset, empty, or `"vertex"`.
pub fn bedrock() -> Result<Option<BedrockConfig>> {
    bedrock_from_vars(
        env::var(DEV_MODEL_PROVIDER).ok().as_deref(),
        env::var(DEV_BEDROCK_REGION).ok().as_deref(),
        env::var("AWS_REGION").ok().as_deref(),
        env::var(DEV_BEDROCK_MODEL_ID).ok().as_deref(),
    )
}

fn bedrock_from_vars(
    provider: Option<&str>,
    dev_region: Option<&str>,
    aws_region: Option<&str>,
    model_id: Option<&str>,
) -> Result<Option<BedrockConfig>> {
    let provider = provider.map(str::trim).unwrap_or_default();
    if provider.is_empty() || provider == "vertex" {
        return Ok(None);
    }
    if provider != "bedrock" {
        bail!("{DEV_MODEL_PROVIDER} must be `vertex` or `bedrock`, not `{provider}`");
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
    Ok(Some(BedrockConfig { region, model_id }))
}

/// Matches `apps/studio/server/src/model_access/bedrock.rs:15-43`.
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

/// Whether the developer asked for the broker (OpenRouter install key or Bedrock dev mode).
pub fn wanted() -> bool {
    openrouter_key_present() || bedrock().ok().flatten().is_some()
}

/// The active `(provider, model_id)` pair for host compilation and sandbox agent builds.
pub fn active_model() -> Result<(&'static str, String)> {
    match bedrock()? {
        Some(cfg) => Ok(("bedrock", cfg.model_id)),
        None => Ok(("vertex", super::stack::MODEL.to_owned())),
    }
}

/// Derived platform connection ID matching `apps/studio/server/src/model_access/connections.rs`.
pub fn platform_connection_id(tenant: &str, org: Uuid) -> Uuid {
    Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!("model-connection/{BEDROCK_PROVIDER}/{tenant}/{org}").as_bytes(),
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
         credential_process = env {config_env} -u AWS_SHARED_CREDENTIALS_FILE \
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

/// Builds the broker's `config.json` value for either OpenRouter-only or Bedrock mode.
fn build_config_json(
    tenant: &str,
    org: Uuid,
    ports: Ports,
    ingress_sha256: &str,
    studio_ca_pem: &str,
    authority_file: &Path,
    bedrock: Option<&BedrockConfig>,
) -> Value {
    if let Some(cfg) = bedrock {
        let connection_id = platform_connection_id(tenant, org);
        json!({
            "tenants": [{
                "tenant_id": tenant,
                "ingress_token_sha256": ingress_sha256,
                "studio_url": format!("https://127.0.0.1:{}/", ports.studio_tls),
                "studio_ca_pem": studio_ca_pem,
                "studio_authority_file": authority_file,
                "connections": [{
                    "id": connection_id,
                    "revision": 1,
                    "verified": true,
                    "bedrock": { "region": cfg.region },
                    "models": [cfg.model_id],
                }],
            }],
        })
    } else {
        json!({
            "google_subject": "100000000000000000000",
            "google_email": "supabuild-dev-models@local.iam.gserviceaccount.com",
            "tenants": [{
                "tenant_id": tenant,
                "ingress_token_sha256": ingress_sha256,
                // Shape only: with no connections the broker never calls Studio.
                "studio_url": format!("https://127.0.0.1:{}/", ports.studio),
                "studio_ca_pem": studio_ca_pem,
                "studio_authority_file": authority_file,
                "connections": [],
            }],
        })
    }
}

/// Writes the broker's private configuration and returns its process and credentials.
/// A fresh authority and ingress token are minted on each start.
pub fn prepare(
    layout: &Layout,
    binary: &Path,
    organization: &str,
    bedrock: Option<&BedrockConfig>,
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
        bedrock,
    );

    // Made once and kept: the install's anonymous OpenRouter app id stays the same.
    let salt_file = dir.join("attribution-salt");
    if !salt_file.is_file() {
        private_file(&salt_file, token()?.as_bytes())?;
    }
    let salt = fs::read_to_string(&salt_file)?;
    let file = dir.join("config.json");
    private_file(&file, &serde_json::to_vec_pretty(&config)?)?;

    let mut broker = super::stack::command(binary);
    broker
        .env("MODEL_BROKER_CONFIG_FILE", &file)
        .env("MODEL_BROKER_BIND_PORT", ports().model_broker.to_string())
        .env("MODEL_BROKER_ATTRIBUTION_SALT", salt.trim());
    if let Some(key) = env::var_os(KEY).filter(|value| !value.is_empty()) {
        broker.env(KEY, key);
    }

    if let Some(cfg) = bedrock {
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
    let profile = env::var("AWS_PROFILE")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if let Some(profile) = profile {
        let aws_config_path = dir.join("aws-config");
        let outer_config = env::var("AWS_CONFIG_FILE").ok();
        let contents =
            render_aws_config(&profile, region, &aws_config_path, outer_config.as_deref())?;
        private_file(&aws_config_path, contents.as_bytes())?;
        broker
            .env("AWS_CONFIG_FILE", &aws_config_path)
            .env("AWS_PROFILE", "dev-bedrock")
            .env("AWS_SDK_LOAD_CONFIG", "1")
            .env("AWS_REGION", region);
    } else {
        for key in [
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
        ] {
            if let Some(value) = env::var_os(key).filter(|value| !value.is_empty()) {
                broker.env(key, value);
            }
        }
        broker.env("AWS_REGION", region);
    }
    Ok(())
}

/// Renders Studio's `STUDIO_BEDROCK_BINDING_JSON` value.
pub fn bedrock_binding_json(tenant: &str, cfg: &BedrockConfig) -> String {
    json!({
        "tenant_id": tenant,
        "platform_connection": "derived",
        "binding": {
            "region": cfg.region,
            "model_id": cfg.model_id,
        },
    })
    .to_string()
}

/// What Studio needs to call the broker (Bedrock admission and/or OpenRouter Jev).
pub fn studio_environment(
    authority: &str,
    bedrock: Option<&BedrockConfig>,
    policy_json: &str,
) -> Vec<(&'static str, String)> {
    studio_environment_for(
        authority,
        bedrock,
        policy_json,
        openrouter_key_present(),
        &slot().tenant(),
        ports(),
    )
}

fn studio_environment_for(
    authority: &str,
    bedrock: Option<&BedrockConfig>,
    policy_json: &str,
    openrouter_present: bool,
    tenant: &str,
    ports: Ports,
) -> Vec<(&'static str, String)> {
    let mut vars = Vec::new();
    if let Some(cfg) = bedrock {
        vars.push((
            "STUDIO_BEDROCK_BINDING_JSON",
            bedrock_binding_json(tenant, cfg),
        ));
        vars.push(("STUDIO_MODEL_TENANT_ID", tenant.to_owned()));
        vars.push(("STUDIO_MODEL_BROKER_AUTHORITY", authority.to_owned()));
        vars.push((
            "STUDIO_MODEL_INTERACTIVE_POLICY_JSON",
            policy_json.to_owned(),
        ));
    }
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

    #[test]
    fn hex_token_is_64_lowercase_hex_chars() {
        let a = hex_token_64().unwrap();
        let b = hex_token_64().unwrap();
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')));
        assert_ne!(a, b);
    }

    #[test]
    fn bedrock_env_defaults_and_validation() {
        assert_eq!(bedrock_from_vars(None, None, None, None).unwrap(), None);
        assert_eq!(
            bedrock_from_vars(Some("vertex"), None, None, None).unwrap(),
            None
        );
        assert!(bedrock_from_vars(Some("openai"), None, None, None).is_err());

        let defaults = bedrock_from_vars(Some("bedrock"), None, None, None)
            .unwrap()
            .unwrap();
        assert_eq!(defaults.region, "us-west-2");
        assert_eq!(defaults.model_id, "us.anthropic.claude-sonnet-4-6");

        let from_aws_region = bedrock_from_vars(Some("bedrock"), None, Some("us-east-1"), None)
            .unwrap()
            .unwrap();
        assert_eq!(from_aws_region.region, "us-east-1");

        let dev_region_wins = bedrock_from_vars(
            Some("bedrock"),
            Some("eu-west-1"),
            Some("us-east-1"),
            Some("anthropic.claude-sonnet-4-6"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(dev_region_wins.region, "eu-west-1");
        assert_eq!(dev_region_wins.model_id, "anthropic.claude-sonnet-4-6");

        // Invalid model IDs (including `:0` suffix, wrong prefix, URL injection).
        for bad in [
            "us.anthropic.claude-sonnet-4-6:0",
            "gemini-4-hydrogen",
            "anthropic.claude-",
            "us.anthropic.claude-x?key=1",
            "eu.anthropic.claude-sonnet-4-6",
        ] {
            assert!(
                bedrock_from_vars(Some("bedrock"), None, None, Some(bad)).is_err(),
                "expected invalid model `{bad}`"
            );
        }
        // Invalid regions.
        for bad in ["us-west-2.evil.test", "us-west", "US-WEST-2", "us-west-a"] {
            assert!(
                bedrock_from_vars(Some("bedrock"), Some(bad), None, None).is_err(),
                "expected invalid region `{bad}`"
            );
        }
    }

    #[test]
    fn platform_connection_id_matches_studio_uuid_v5_formula() {
        let org = Uuid::parse_str("11111111-2222-3333-4444-555555555555").unwrap();
        let expected = Uuid::new_v5(
            &Uuid::NAMESPACE_URL,
            b"model-connection/anthropic.messages/local-team/11111111-2222-3333-4444-555555555555",
        );
        assert_eq!(platform_connection_id("local-team", org), expected);
    }

    #[test]
    fn config_json_switches_between_openrouter_only_and_bedrock() {
        let org = Uuid::parse_str("11111111-2222-3333-4444-555555555555").unwrap();
        let ports = Slot::default().ports();
        let digest = sha256_hex(&"a".repeat(64));
        let auth_file = Path::new("/state/model-broker/studio-authority");

        let openrouter_only =
            build_config_json("local-team", org, ports, &digest, "CA", auth_file, None);
        assert!(openrouter_only.get("google_subject").is_some());
        assert!(openrouter_only.get("google_email").is_some());
        assert_eq!(
            openrouter_only["tenants"][0]["studio_url"],
            format!("https://127.0.0.1:{}/", ports.studio)
        );
        assert_eq!(
            openrouter_only["tenants"][0]["connections"]
                .as_array()
                .unwrap()
                .len(),
            0
        );

        let cfg = BedrockConfig {
            region: "us-west-2".into(),
            model_id: "us.anthropic.claude-sonnet-4-6".into(),
        };
        let bedrock = build_config_json(
            "local-team",
            org,
            ports,
            &digest,
            "CA",
            auth_file,
            Some(&cfg),
        );
        assert!(bedrock.get("google_subject").is_none());
        assert!(bedrock.get("google_email").is_none());
        assert_eq!(
            bedrock["tenants"][0]["studio_url"],
            format!("https://127.0.0.1:{}/", ports.studio_tls)
        );
        let conn = &bedrock["tenants"][0]["connections"][0];
        assert_eq!(conn["id"], json!(platform_connection_id("local-team", org)));
        assert_eq!(conn["revision"], 1);
        assert_eq!(conn["verified"], true);
        assert_eq!(conn["bedrock"]["region"], "us-west-2");
        assert_eq!(conn["models"], json!(["us.anthropic.claude-sonnet-4-6"]));
    }

    #[test]
    fn aws_config_validates_profile_and_guards_recursion() {
        let generated = Path::new("/state/model-broker/aws-config");

        // No outer AWS_CONFIG_FILE -> unsets both AWS_CONFIG_FILE and AWS_SHARED_CREDENTIALS_FILE.
        let text = render_aws_config("dev_sso-1.0", "us-west-2", generated, None).unwrap();
        assert!(text.contains("[profile dev-bedrock]\n"));
        assert!(text.contains("region = us-west-2\n"));
        assert!(text.contains(
            "credential_process = env -u AWS_CONFIG_FILE -u AWS_SHARED_CREDENTIALS_FILE \
             aws configure export-credentials --profile dev_sso-1.0 --format process\n"
        ));

        // Outer AWS_CONFIG_FILE preserved when distinct from generated path.
        let text = render_aws_config(
            "my-sso",
            "us-east-1",
            generated,
            Some("/Users/dev/.aws/custom config"),
        )
        .unwrap();
        assert!(text.contains("AWS_CONFIG_FILE='/Users/dev/.aws/custom config'"));
        assert!(text.contains("-u AWS_SHARED_CREDENTIALS_FILE"));

        // Recursion guard: if outer AWS_CONFIG_FILE points at our generated file, unset it.
        let text = render_aws_config(
            "dev-bedrock",
            "us-west-2",
            generated,
            Some("/state/model-broker/aws-config"),
        )
        .unwrap();
        assert!(text.contains("env -u AWS_CONFIG_FILE -u AWS_SHARED_CREDENTIALS_FILE"));

        // Invalid profiles rejected.
        for bad in ["", "foo bar", "foo;id", "../evil", "-flag", "a\nb"] {
            assert!(
                render_aws_config(bad, "us-west-2", generated, None).is_err(),
                "expected invalid profile `{bad}`"
            );
        }
    }

    #[test]
    fn studio_environment_supports_bedrock_openrouter_and_coexistence() {
        let ports = Slot::default().ports();
        let cfg = BedrockConfig {
            region: "us-west-2".into(),
            model_id: "us.anthropic.claude-sonnet-4-6".into(),
        };

        let openrouter_only =
            studio_environment_for("auth-1", None, "{}", true, "local-team", ports);
        assert_eq!(
            openrouter_only,
            vec![
                (
                    "STUDIO_VERTEX_BROKER_URL",
                    format!("http://127.0.0.1:{}", ports.model_broker)
                ),
                ("STUDIO_VERTEX_BROKER_AUTHORITY", "auth-1".into()),
            ]
        );

        let bedrock_only = studio_environment_for(
            "auth-2",
            Some(&cfg),
            "{\"max_calls\":100}",
            false,
            "local-team",
            ports,
        );
        assert_eq!(bedrock_only.len(), 4);
        assert!(
            bedrock_only
                .iter()
                .any(|(k, _)| *k == "STUDIO_BEDROCK_BINDING_JSON")
        );
        assert!(
            bedrock_only
                .iter()
                .any(|(k, v)| *k == "STUDIO_MODEL_TENANT_ID" && v == "local-team")
        );
        assert!(
            bedrock_only
                .iter()
                .any(|(k, v)| *k == "STUDIO_MODEL_BROKER_AUTHORITY" && v == "auth-2")
        );
        assert!(
            !bedrock_only
                .iter()
                .any(|(k, _)| *k == "STUDIO_VERTEX_BROKER_URL")
        );
        assert!(
            !bedrock_only
                .iter()
                .any(|(k, _)| *k == "STUDIO_VERTEX_BINDING_JSON")
        );

        let both = studio_environment_for("auth-3", Some(&cfg), "{}", true, "local-team", ports);
        assert_eq!(both.len(), 6);
        assert!(
            both.iter()
                .any(|(k, _)| *k == "STUDIO_BEDROCK_BINDING_JSON")
        );
        assert!(both.iter().any(|(k, _)| *k == "STUDIO_VERTEX_BROKER_URL"));
        assert!(
            both.iter()
                .any(|(k, v)| *k == "STUDIO_VERTEX_BROKER_AUTHORITY" && v == "auth-3")
        );
    }
}
