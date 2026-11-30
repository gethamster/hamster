//! Operator-owned provider profiles every enrolled workspace needs.
//!
//! Studio writes providers of these types (a member's `github-user-<member>`, a
//! project's installation token) but sandbox access never lets it read or import
//! their profiles. Enrollment imports each one a gateway's workspace lacks and
//! never changes one that is already stored: a release that edits a profile
//! still updates the stored copy as an operator step. Linking a member's GitHub
//! account imports them too, for a workspace enrolled before they existed.
//!
//! This lowering is hand-ported from OpenShell's profile parser
//! (`openshell-providers` `parse_profile_yaml`, which its CLI imports with) and
//! must track it. OpenShell is Copyright NVIDIA CORPORATION & AFFILIATES, licensed
//! under the Apache License, Version 2.0 (see `../proto/LICENSE`).
use crate::{
    ApiError,
    proto::openshell::{
        sandbox::v1::{
            L7Allow, L7Rule, NetworkAccessPreset, NetworkBinary, NetworkEndpoint,
            NetworkEnforcementMode,
        },
        v1::*,
    },
    store::Binding,
};
use axum::http::StatusCode;
use serde::Deserialize;
use std::sync::LazyLock;
use tonic::transport::Channel;

/// The profile files Studio's examples define, compiled in so the Access build
/// imports exactly the profiles of its own System commit.
const FILES: [(&str, &str); 2] = [
    (
        system_github_authority::USER_PROVIDER_TYPE,
        include_str!("../../../apps/studio/server/examples/thread-minion/github-user.profile.yaml"),
    ),
    (
        system_github_authority::REPO_PROVIDER_TYPE,
        include_str!(
            "../../../apps/studio/server/examples/thread-minion/github-installation.profile.yaml"
        ),
    ),
];

/// Recorded as each import's source, which the gateway reports in diagnostics.
const SOURCE: &str = "system-sandbox-access";

static PROFILES: LazyLock<Result<Vec<ProviderProfile>, String>> = LazyLock::new(|| {
    FILES
        .iter()
        .map(|(id, text)| {
            let profile = parse(text).map_err(|error| format!("{id}: {error}"))?;
            if profile.id != *id {
                return Err(format!("{id}: the file names profile '{}'", profile.id));
            }
            Ok(profile)
        })
        .collect()
});

/// Imports each fixed profile the workspace lacks on this client's gateway.
pub(crate) async fn ensure(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
) -> Result<(), ApiError> {
    let profiles = PROFILES.as_ref().map_err(|error| {
        tracing::error!(%error, "fixed provider profiles are invalid");
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "fixed_profiles_invalid")
    })?;
    for profile in profiles {
        if stored(client, binding, &profile.id).await? {
            continue;
        }
        let response = match client
            .import_provider_profiles(ImportProviderProfilesRequest {
                workspace_scope: crate::provision::scope(&binding.workspace_id),
                profiles: vec![ProviderProfileImportItem {
                    profile: Some(profile.clone()),
                    source: SOURCE.into(),
                }],
                request_id: String::new(),
            })
            .await
        {
            Ok(response) => response.into_inner(),
            // Current gateways refuse a duplicate with a diagnostic (below); this
            // guards a gateway that answers with the status instead. Either way the
            // profile must then be visible.
            Err(error) if error.code() == tonic::Code::AlreadyExists => {
                ImportProviderProfilesResponse::default()
            }
            Err(error) => {
                tracing::warn!(code = ?error.code(), profile = %profile.id, workspace = %binding.workspace_id, "provider profile import failed");
                return Err(ApiError(
                    StatusCode::BAD_GATEWAY,
                    "provider_profile_import_failed",
                ));
            }
        };
        // The gateway refuses an id it already stores ("already exists") without
        // touching it; a concurrent enrollment that imported it first is success.
        if !response.imported && !stored(client, binding, &profile.id).await? {
            let diagnostics: Vec<_> = response
                .diagnostics
                .iter()
                .map(|d| format!("{} {}: {}", d.severity, d.field, d.message))
                .collect();
            tracing::warn!(profile = %profile.id, workspace = %binding.workspace_id, ?diagnostics, "provider profile import refused");
            return Err(ApiError(
                StatusCode::BAD_GATEWAY,
                "provider_profile_import_refused",
            ));
        }
    }
    Ok(())
}

async fn stored(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    id: &str,
) -> Result<bool, ApiError> {
    match client
        .get_provider_profile(GetProviderProfileRequest {
            workspace_scope: crate::provision::scope(&binding.workspace_id),
            id: id.into(),
        })
        .await
    {
        Ok(response) if response.get_ref().profile.is_some() => Ok(true),
        Ok(_) => {
            tracing::warn!(profile = %id, workspace = %binding.workspace_id, "provider profile lookup returned no profile");
            Err(ApiError(
                StatusCode::BAD_GATEWAY,
                "invalid_provider_profile_response",
            ))
        }
        Err(error) if error.code() == tonic::Code::NotFound => Ok(false),
        Err(error) => {
            tracing::warn!(code = ?error.code(), profile = %id, workspace = %binding.workspace_id, "provider profile lookup failed");
            Err(ApiError(
                StatusCode::BAD_GATEWAY,
                "provider_profile_lookup_failed",
            ))
        }
    }
}

// The subset of OpenShell's profile YAML these files use, lowered as OpenShell's
// `ProviderTypeProfile::to_proto` lowers it. Unknown fields are refused, so a
// profile edit that needs more of the format fails this crate's tests instead of
// importing a different profile than the file describes.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileFile {
    id: String,
    display_name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    credentials: Vec<CredentialFile>,
    #[serde(default)]
    endpoints: Vec<EndpointFile>,
    #[serde(default)]
    binaries: Vec<String>,
    version: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialFile {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    env_vars: Vec<String>,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    auth_style: String,
    #[serde(default)]
    header_name: String,
    refresh: Option<RefreshFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RefreshFile {
    strategy: String,
    #[serde(default)]
    token_url: String,
    refresh_before: Option<String>,
    #[serde(default)]
    material: Vec<MaterialFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MaterialFile {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    secret: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EndpointFile {
    host: String,
    port: u32,
    #[serde(default)]
    protocol: String,
    #[serde(default)]
    access: String,
    #[serde(default)]
    enforcement: String,
    rules: Option<Vec<RuleFile>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleFile {
    allow: AllowFile,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AllowFile {
    method: String,
    path: String,
}

pub(super) fn parse(text: &str) -> Result<ProviderProfile, String> {
    let file: ProfileFile = serde_yaml::from_str(text).map_err(|error| error.to_string())?;
    if file.version != 1 {
        return Err(format!("unsupported profile version {}", file.version));
    }
    let category = match file.category.as_str() {
        "" | "other" => ProviderProfileCategory::Other,
        "source_control" => ProviderProfileCategory::SourceControl,
        "inference" => ProviderProfileCategory::Inference,
        other => return Err(format!("unsupported category '{other}'")),
    };
    let credentials = file
        .credentials
        .into_iter()
        .map(|credential| {
            Ok(ProviderProfileCredential {
                name: credential.name,
                description: credential.description,
                env_vars: credential.env_vars,
                required: credential.required,
                auth_style: credential.auth_style,
                header_name: credential.header_name,
                refresh: credential.refresh.map(refresh).transpose()?,
                ..Default::default()
            })
        })
        .collect::<Result<_, String>>()?;
    let endpoints = file
        .endpoints
        .into_iter()
        .map(endpoint)
        .collect::<Result<_, String>>()?;
    Ok(ProviderProfile {
        id: file.id,
        display_name: file.display_name,
        description: file.description,
        category: category as i32,
        inference_capable: category == ProviderProfileCategory::Inference,
        credentials,
        endpoints,
        binaries: file
            .binaries
            .into_iter()
            .map(|path| NetworkBinary { path })
            .collect(),
        ..Default::default()
    })
}

fn refresh(file: RefreshFile) -> Result<ProviderCredentialRefresh, String> {
    let strategy = match file.strategy.as_str() {
        "oauth2_refresh_token" => ProviderCredentialRefreshStrategy::Oauth2RefreshToken,
        "oauth2_client_credentials" => ProviderCredentialRefreshStrategy::Oauth2ClientCredentials,
        other => return Err(format!("unsupported refresh strategy '{other}'")),
    };
    let refresh_before = file
        .refresh_before
        .map(|value| {
            value
                .parse::<prost_types::Duration>()
                .map_err(|_| format!("invalid refresh_before '{value}'"))
        })
        .transpose()?;
    Ok(ProviderCredentialRefresh {
        strategy: strategy as i32,
        token_url: file.token_url,
        refresh_before,
        material: file
            .material
            .into_iter()
            .map(|material| ProviderCredentialRefreshMaterial {
                name: material.name,
                description: material.description,
                required: material.required,
                secret: material.secret,
            })
            .collect(),
        ..Default::default()
    })
}

fn endpoint(file: EndpointFile) -> Result<NetworkEndpoint, String> {
    let access = match file.access.as_str() {
        "" => NetworkAccessPreset::Unspecified,
        "read-only" => NetworkAccessPreset::ReadOnly,
        "read-write" => NetworkAccessPreset::ReadWrite,
        "full" => NetworkAccessPreset::Full,
        other => return Err(format!("unsupported endpoint access '{other}'")),
    };
    let enforcement = match file.enforcement.as_str() {
        "" => NetworkEnforcementMode::Unspecified,
        "enforce" => NetworkEnforcementMode::Enforce,
        "audit" => NetworkEnforcementMode::Audit,
        other => return Err(format!("unsupported endpoint enforcement '{other}'")),
    };
    // OpenShell refuses an empty rule list, which would deny all traffic.
    let rules = match file.rules {
        Some(rules) if rules.is_empty() => return Err("empty endpoint rules".into()),
        rules => rules.unwrap_or_default(),
    };
    Ok(NetworkEndpoint {
        host: file.host,
        port: file.port,
        protocol: file.protocol,
        access: access as i32,
        enforcement: enforcement as i32,
        rules: rules
            .into_iter()
            .map(|rule| L7Rule {
                allow: Some(L7Allow {
                    method: rule.allow.method,
                    path: rule.allow.path,
                    ..Default::default()
                }),
            })
            .collect(),
        ..Default::default()
    })
}

#[cfg(test)]
#[path = "fixed_profiles_tests.rs"]
mod tests;
