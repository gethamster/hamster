use super::*;
use prost::Message;
use std::collections::BTreeMap;
use system_provider_library::{connection_id, connection_name, profile_id, profile_name};

#[cfg(test)]
#[path = "library_tests.rs"]
mod tests;

fn map(message: &DynamicMessage, name: &str) -> anyhow::Result<BTreeMap<String, String>> {
    let Some(Value::Map(values)) = message.get_field_by_name(name).as_deref().cloned() else {
        bail!("missing map")
    };
    values
        .into_iter()
        .map(|(key, value)| match (key, value) {
            (prost_reflect::MapKey::String(key), Value::String(value)) => Ok((key, value)),
            _ => bail!("invalid map"),
        })
        .collect()
}
impl Policy {
    pub(super) fn accept_library(
        &mut self,
        target: &DynamicMessage,
    ) -> anyhow::Result<Option<Operation>> {
        let mut our_git_profile_config = None;
        let name = match self.method.as_str() {
            "GetProviderProfile" | "DeleteProviderProfile" => {
                closed(
                    target,
                    if self.method == "GetProviderProfile" {
                        &["id", "workspace_scope"]
                    } else {
                        &["id", "workspace_scope", "allow_missing", "request_id"]
                    },
                )?;
                let name = text(target, "id")?;
                connection_name(profile_id(&name).context("only connection-owned profiles")?)
            }
            "ImportProviderProfiles" => {
                closed(target, &["profiles", "workspace_scope", "request_id"])?;
                let field = target
                    .get_field_by_name("profiles")
                    .context("missing profile")?;
                let Value::List(items) = field.as_ref() else {
                    bail!("invalid profile list")
                };
                ensure!(items.len() == 1, "one connection profile required");
                let Value::Message(item) = &items[0] else {
                    bail!("invalid profile")
                };
                closed(item, &["profile"])?;
                let profile = nested(item, "profile")?;
                system_provider_library::wire::validate_profile_for_scope(
                    &profile.encode_to_vec(),
                    self.owner.provider_execution_scope,
                )
                .map_err(anyhow::Error::msg)?;
                let name = text(&profile, "id")?;
                connection_name(profile_id(&name).context("invalid profile")?)
            }
            "UpdateProviderProfiles" => {
                closed(
                    target,
                    &[
                        "id",
                        "profile",
                        "expected_resource_version",
                        "workspace_scope",
                        "request_id",
                    ],
                )?;
                let id = text(target, "id")?;
                let version = target.get_field_by_name("expected_resource_version");
                ensure!(
                    matches!(version.as_deref(), Some(Value::U64(value)) if *value > 0),
                    "profile update requires a resource version"
                );
                let item = nested(target, "profile")?;
                closed(&item, &["profile"])?;
                let profile = nested(&item, "profile")?;
                ensure!(text(&profile, "id")? == id, "profile target changed");
                let annotations = map(&profile, "annotations")?;
                let library = annotations.get("system.library").map(String::as_str);
                // Only recipes whose hosts do not come from configuration: an
                // update can then never move a stored credential to another host.
                // Model recipes changed only in the process scope.
                let scope = self.owner.provider_execution_scope;
                ensure!(
                    library.is_some_and(|library| library == "our-git"
                        || (system_provider_library::FIXED_MODEL_HOSTS.contains(&library)
                            && scope == system_provider_library::ExecutionScope::Process)),
                    "unsupported provider recipe upgrade"
                );
                system_provider_library::wire::validate_profile_for_scope(
                    &profile.encode_to_vec(),
                    self.owner.provider_execution_scope,
                )
                .map_err(anyhow::Error::msg)?;
                if library == Some("our-git") {
                    our_git_profile_config = Some(serde_json::from_str(
                        annotations
                            .get("system.config")
                            .context("missing Our Git configuration")?,
                    )?);
                }
                connection_name(profile_id(&id).context("invalid profile")?)
            }
            "ConfigureProviderRefresh" => {
                closed(
                    target,
                    &[
                        "provider",
                        "credential_key",
                        "strategy",
                        "material",
                        "secret_material_keys",
                        "expiration_time",
                        "workspace_scope",
                        "request_id",
                    ],
                )?;
                let name = text(target, "provider")?;
                ensure!(connection_id(&name).is_some(), "only library providers");
                let key = text(target, "credential_key")?;
                let strategy = match target.get_field_by_name("strategy").as_deref() {
                    Some(Value::EnumNumber(value)) => *value,
                    _ => 0,
                };
                let material = map(target, "material")?;
                let expected: &[&str] = match (key.as_str(), strategy) {
                    ("SYSTEM_CODEX_ACCESS_TOKEN", 3) => &["client_id", "refresh_token"],
                    ("CURSOR_AUTH_TOKEN", 7) => &["api_key"],
                    ("GOOGLE_OAUTH_ACCESS_TOKEN", 3) => {
                        &["client_id", "client_secret", "refresh_token"]
                    }
                    ("GOOGLE_OAUTH_ACCESS_TOKEN", 5) => &["client_email", "private_key"],
                    _ => bail!("unsupported refresh strategy"),
                };
                ensure!(
                    material.len() == expected.len()
                        && material
                            .iter()
                            .all(|(key, value)| expected.contains(&key.as_str())
                                && !value.is_empty()
                                && value.len() <= 65_536),
                    "invalid refresh material"
                );
                if key == "SYSTEM_CODEX_ACCESS_TOKEN" {
                    ensure!(
                        material.get("client_id").map(String::as_str)
                            == Some("app_EMoamEEZ73f0CkXaXp7hrann"),
                        "invalid Codex client"
                    );
                }
                let secret_keys = strings(target, "secret_material_keys")?;
                ensure!(
                    secret_keys.len() == expected.len()
                        && secret_keys
                            .iter()
                            .all(|key| expected.contains(&key.as_str())),
                    "refresh material must be secret"
                );
                name
            }
            "RotateProviderCredential" | "GetProviderRefreshStatus" | "DeleteProviderRefresh" => {
                closed(
                    target,
                    if self.method == "DeleteProviderRefresh" {
                        &[
                            "provider",
                            "credential_key",
                            "workspace_scope",
                            "request_id",
                            "allow_missing",
                        ]
                    } else if self.method == "RotateProviderCredential" {
                        &[
                            "provider",
                            "credential_key",
                            "workspace_scope",
                            "request_id",
                        ]
                    } else {
                        &["provider", "credential_key", "workspace_scope"]
                    },
                )?;
                let name = text(target, "provider")?;
                ensure!(connection_id(&name).is_some(), "only library providers");
                ensure!(
                    [
                        "SYSTEM_CODEX_ACCESS_TOKEN",
                        "CURSOR_AUTH_TOKEN",
                        "GOOGLE_OAUTH_ACCESS_TOKEN"
                    ]
                    .contains(&text(target, "credential_key")?.as_str()),
                    "unsupported refresh credential"
                );
                name
            }
            "GetProviderCredentials" => {
                closed(
                    target,
                    &[
                        "name",
                        "workspace_scope",
                        "credential_keys",
                        "minimum_remaining_lifetime",
                    ],
                )?;
                let name = text(target, "name")?;
                ensure!(connection_id(&name).is_some(), "only library providers");
                let keys = strings(target, "credential_keys")?;
                ensure!(keys.len() == 1, "one credential key required");
                ensure!(
                    [
                        "OPENAI_API_KEY",
                        "ANTHROPIC_API_KEY",
                        "OPENROUTER_API_KEY",
                        "TUARA_API_KEY",
                    ]
                    .contains(&keys[0].as_str()),
                    "unsupported export credential"
                );
                if target.has_field_by_name("minimum_remaining_lifetime") {
                    let lifetime = nested(target, "minimum_remaining_lifetime")?;
                    let seconds = match lifetime.get_field_by_name("seconds").as_deref() {
                        Some(Value::I64(value)) => *value,
                        _ => 0,
                    };
                    let nanos = match lifetime.get_field_by_name("nanos").as_deref() {
                        Some(Value::I32(value)) => *value,
                        _ => 0,
                    };
                    ensure!(
                        (30..=3600).contains(&seconds) && nanos == 0,
                        "invalid credential lifetime"
                    );
                }
                name
            }
            "DeleteProvider" => {
                let name = text(target, "name")?;
                if connection_id(&name).is_none() {
                    return Ok(None);
                }
                closed(
                    target,
                    &["name", "workspace_scope", "allow_missing", "request_id"],
                )?;
                name
            }
            "CreateProvider" | "UpdateProvider" => {
                let provider = nested(target, "provider")?;
                let metadata = nested(&provider, "metadata")?;
                let name = text(&metadata, "name")?;
                let Some(id) = connection_id(&name) else {
                    return Ok(None);
                };
                closed(
                    target,
                    if self.method == "UpdateProvider" {
                        &[
                            "provider",
                            "workspace_scope",
                            "request_id",
                            "credential_expiration_times",
                        ]
                    } else {
                        &["provider", "workspace_scope", "request_id"]
                    },
                )?;
                closed(&metadata, &["name"])?;
                closed(
                    &provider,
                    &[
                        "metadata",
                        "type",
                        "credentials",
                        "config",
                        "profile_workspace",
                    ],
                )?;
                ensure!(
                    text(&provider, "profile_workspace")? == self.workspace,
                    "profile workspace mismatch"
                );
                let kind = text(&provider, "type").unwrap_or_default();
                ensure!(
                    kind == profile_name(id)
                        || (self.method == "UpdateProvider" && kind.is_empty()),
                    "wrong connection profile"
                );
                let config = map(&provider, "config")?;
                let library = config
                    .get("SYSTEM_PROVIDER_LIBRARY")
                    .context("missing library entry")?;
                let method = config
                    .get("SYSTEM_PROVIDER_METHOD")
                    .context("missing provider method")?;
                let public = serde_json::from_str(
                    config
                        .get("SYSTEM_PROVIDER_CONFIGURATION")
                        .context("missing public configuration")?,
                )?;
                let resolved = system_provider_library::resolve_for_scope(
                    library,
                    method,
                    id,
                    &public,
                    self.owner.provider_execution_scope,
                )
                .map_err(anyhow::Error::msg)?;
                ensure!(
                    config == resolved.config,
                    "configuration differs from library recipe"
                );
                let credentials = map(&provider, "credentials")?;
                ensure!(
                    credentials
                        .iter()
                        .all(|(key, value)| resolved.credentials.contains(key)
                            && !value.is_empty()
                            && value.len() <= 65_536),
                    "unsupported provider credentials"
                );
                if let Some(Value::Map(expirations)) = target
                    .get_field_by_name("credential_expiration_times")
                    .as_deref()
                {
                    let now = i64::try_from(
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)?
                            .as_secs(),
                    )?;
                    for (key, value) in expirations {
                        let prost_reflect::MapKey::String(key) = key else {
                            bail!("invalid credential expiration key")
                        };
                        ensure!(
                            credentials.contains_key(key),
                            "expiration requires a replaced credential"
                        );
                        let Value::Message(timestamp) = value else {
                            bail!("invalid credential expiration")
                        };
                        let seconds = match timestamp.get_field_by_name("seconds").as_deref() {
                            Some(Value::I64(value)) => *value,
                            _ => 0,
                        };
                        let nanos = match timestamp.get_field_by_name("nanos").as_deref() {
                            Some(Value::I32(value)) => *value,
                            _ => 0,
                        };
                        ensure!(
                            seconds > now
                                && seconds <= now + 366 * 24 * 3600
                                && (0..1_000_000_000).contains(&nanos),
                            "invalid credential expiration"
                        );
                    }
                }
                name
            }
            _ => return Ok(None),
        };
        let operation = Operation {
            action: "credential",
            sandbox_ref: name,
            method: self.method.clone(),
            request_id: None,
            update_profile: None,
            our_git_profile_config,
            providers: Vec::new(),
            workload_template: None,
            forward_port: None,
        };
        self.operation = Some(operation.clone());
        Ok(Some(operation))
    }
}
