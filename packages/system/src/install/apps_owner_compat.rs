//! Preserve identity from the former Linux host-Docker renderer without rewriting history.
use super::{Environment, PreparedInstall, Runtime};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::Read,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};
const KEY: &str = "STUDIO_RUNTIME_OWNER_ALIASES_JSON";
const DNS: &str = "http://discover.system.svc.cluster.local:17510/";
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Owner {
    runtime_url: String,
    application_id: String,
    application_revision: String,
}
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Profile {
    runtime_url: String,
    application_id: String,
    application_revision: String,
    tenant_id: String,
    project_id: String,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Alias {
    organization_id: String,
    profile: Profile,
    canonical_owner: Owner,
}
fn raw_environment(path: &Path) -> Result<Environment> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.permissions().mode() & 0o077 == 0
            && metadata.len() <= 128 * 1024,
        "prior native environment must be a bounded private regular file"
    );
    let mut raw = String::new();
    file.take(128 * 1024 + 1).read_to_string(&mut raw)?;
    ensure!(
        raw.len() <= 128 * 1024,
        "prior native environment is too large"
    );
    let mut values = Environment::new();
    for line in raw.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if matches!(
            key,
            "ADAM_PUBLIC_URL"
                | "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON"
                | "ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON"
        ) {
            ensure!(
                values.insert(key.into(), value.into()).is_none(),
                "prior native identity has duplicate settings"
            );
        }
    }
    super::environment_migration::canonical(&values)
}
fn canonical(raw: &str) -> Result<url::Url> {
    let url = url::Url::parse(raw)?;
    ensure!(
        url.scheme() == "http"
            && url.host_str() == Some("127.0.0.1")
            && url.port().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path() == "/",
        "native compatibility requires a canonical loopback owner"
    );
    Ok(url)
}
fn route(env: &Environment, org: &str) -> Result<Value> {
    // Read the persisted former name without changing the retained process's environment.
    let canonical = super::environment_migration::canonical(env)?;
    let routes: Value = serde_json::from_str(
        canonical
            .get("ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON")
            .context("native identity route is unavailable")?,
    )?;
    routes
        .get(org)
        .filter(|value| value.is_object())
        .cloned()
        .context("native identity organization is unavailable")
}
fn manifest(p: &PreparedInstall, root: &Path) -> Result<Value> {
    let root = root.canonicalize()?;
    ensure!(
        root.starts_with(p.options.state.canonicalize()?),
        "native compatibility package must belong to this installation"
    );
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(root.join("manifest.json"))?;
    ensure!(
        file.metadata()?.is_file() && file.metadata()?.len() <= 8 * 1024 * 1024,
        "native compatibility manifest is invalid"
    );
    Ok(serde_json::from_reader(file.take(8 * 1024 * 1024 + 1))?)
}
fn verify_owner(
    p: &PreparedInstall,
    root: &Path,
    deployment: &str,
    env: &Environment,
    url: &str,
    alias: &Alias,
) -> Result<()> {
    uuid::Uuid::parse_str(&alias.organization_id)
        .context("runtime owner compatibility organization is invalid")?;
    ensure!(
        [&alias.profile.tenant_id, &alias.profile.project_id]
            .iter()
            .all(|value| !value.is_empty()
                && value.len() <= 256
                && !value.chars().any(char::is_control))
            && !alias.profile.application_revision.is_empty()
            && alias.profile.application_revision.len() <= 512
            && !alias
                .profile
                .application_revision
                .chars()
                .any(char::is_control),
        "runtime owner compatibility namespace or revision is invalid"
    );
    let saved = route(env, &alias.organization_id)?;
    let package = manifest(p, root)?;
    ensure!(
        package["platform"]["os"] == "Linux"
            && package["platform"]["architecture"] == "aarch64"
            && package["application"]["revision"] == saved["revision"]
            && package["artifacts"]["nativeDeploymentId"] == deployment,
        "legacy runtime compatibility requires the exact prior Linux package identity"
    );
    let original = canonical(url)?;
    ensure!(
        canonical(
            env.get("ADAM_PUBLIC_URL")
                .context("native public origin is unavailable")?
        )? == original
            && canonical(&alias.canonical_owner.runtime_url)? == original
            && saved["runtimeUrl"]
                .as_str()
                .map(canonical)
                .transpose()?
                .as_ref()
                == Some(&original),
        "legacy runtime compatibility public identity differs from the saved owner"
    );
    ensure!(
        alias.profile.runtime_url == DNS
            && alias.profile.application_id == "system-agent"
            && alias.canonical_owner.application_id == "system-agent"
            && saved["applicationId"] == alias.profile.application_id
            && saved["revision"] == alias.profile.application_revision
            && alias.canonical_owner.application_revision == alias.profile.application_revision
            && saved["tenantId"] == alias.profile.tenant_id
            && saved["projectId"] == alias.profile.project_id,
        "legacy runtime compatibility namespace or revision differs from the saved owner"
    );
    Ok(())
}
fn verify_aliases(p: &PreparedInstall, r: &Runtime, aliases: &[Alias]) -> Result<()> {
    // A saved entry remains valid only while its immutable package and recorded owner remain installed.
    for (index, alias) in aliases.iter().enumerate() {
        uuid::Uuid::parse_str(&alias.organization_id)
            .context("runtime owner compatibility organization is invalid")?;
        ensure!(
            alias.organization_id == r.organization_id
                && !aliases[..index]
                    .iter()
                    .any(|prior| prior.organization_id == alias.organization_id
                        && prior.profile == alias.profile),
            "runtime owner compatibility is ambiguous or belongs to another organization"
        );
        if canonical(&r.native_url)?.as_str() == alias.canonical_owner.runtime_url {
            verify_owner(
                p,
                &super::recorded_package(p, r)?,
                &r.native_deployment_id,
                &r.native_env,
                &r.native_url,
                alias,
            )?;
        } else {
            let owner = r
                .retained_native
                .iter()
                .find(|owner| {
                    canonical(&owner.url).ok().as_ref().map(url::Url::as_str)
                        == Some(alias.canonical_owner.runtime_url.as_str())
                })
                .context("legacy runtime compatibility owner is no longer installed")?;
            verify_owner(
                p,
                &owner.package_root,
                &owner.deployment_id,
                &owner.environment,
                &owner.url,
                alias,
            )?;
        }
    }
    Ok(())
}
fn observed_alias(p: &PreparedInstall, r: &Runtime) -> Result<Option<Alias>> {
    let path = p.options.state.join("config/native-agent.env");
    if !path.exists() && !path.is_symlink() {
        return Ok(None);
    }
    let rendered = raw_environment(&path)?;
    let rendered_route = route(&rendered, &r.organization_id)?;
    if rendered_route["runtimeUrl"] != DNS {
        return Ok(None);
    }
    let saved = route(&r.native_env, &r.organization_id)?;
    let alias: Alias = serde_json::from_value(
        json!({"organizationId":r.organization_id,"profile":{"runtimeUrl":DNS,"applicationId":saved["applicationId"],"applicationRevision":saved["revision"],"tenantId":saved["tenantId"],"projectId":saved["projectId"]},"canonicalOwner":{"runtimeUrl":canonical(&r.native_url)?.as_str(),"applicationId":saved["applicationId"],"applicationRevision":saved["revision"]}}),
    )?;
    verify_owner(
        p,
        &super::recorded_package(p, r)?,
        &r.native_deployment_id,
        &r.native_env,
        &r.native_url,
        &alias,
    )?;
    ensure!(
        canonical(
            rendered
                .get("ADAM_PUBLIC_URL")
                .context("prior native public origin is unavailable")?
        )? == canonical(&r.native_url)?
            && ["applicationId", "revision", "tenantId", "projectId"]
                .iter()
                .all(|key| rendered_route[key] == saved[key]),
        "prior rendered native identity differs from the saved owner"
    );
    Ok(Some(alias))
}
pub(super) fn capture(p: &PreparedInstall, r: &mut Runtime) -> Result<()> {
    if !super::super::container::enabled(p) {
        return Ok(());
    }
    let raw = r.studio_env.get(KEY).map(String::as_str).unwrap_or("[]");
    ensure!(
        raw.len() <= 128 * 1024,
        "runtime owner compatibility is too large"
    );
    let mut aliases: Vec<Alias> =
        serde_json::from_str(raw).context("runtime owner compatibility is invalid")?;
    ensure!(
        aliases.len() <= 128,
        "too many runtime owner compatibility entries"
    );
    verify_aliases(p, r, &aliases)?;
    let Some(alias) = observed_alias(p, r)? else {
        return Ok(());
    };
    if let Some(prior) = aliases.iter().find(|prior| {
        prior.organization_id == alias.organization_id && prior.profile == alias.profile
    }) {
        ensure!(
            prior.canonical_owner == alias.canonical_owner,
            "legacy runtime compatibility is ambiguous"
        );
    } else {
        ensure!(
            aliases.len() < 128,
            "too many runtime owner compatibility entries"
        );
        aliases.push(alias);
    }
    let encoded = serde_json::to_string(&aliases)?;
    ensure!(
        encoded.len() <= 128 * 1024,
        "runtime owner compatibility is too large"
    );
    r.studio_env.insert(KEY.into(), encoded);
    Ok(())
}

#[cfg(test)]
mod environment_migration_tests {
    use super::*;

    #[test]
    fn old_retained_owner_route_is_read_without_changing_its_launch_environment() {
        let environment = Environment::from([(
            "ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON".into(),
            json!({"org":{"revision":"retained-old","tenantId":"same-tenant"}}).to_string(),
        )]);
        let original = environment.clone();
        assert_eq!(
            route(&environment, "org").unwrap()["revision"],
            "retained-old"
        );
        assert_eq!(environment, original);
        let mut conflict = environment;
        conflict.insert(
            "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON".into(),
            "{}".into(),
        );
        assert!(route(&conflict, "org").is_err());
    }
}
