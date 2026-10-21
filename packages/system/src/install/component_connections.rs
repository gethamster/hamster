//! Explicit, private installation configuration for a registered owning component.
use super::{apps, container};
use crate::{Client, Manifest, component_catalog};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
use uuid::Uuid;
pub(super) mod files;

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Identity {
    schema_version: u32,
    organization: String,
    project: String,
    slug: String,
    repository: PathBuf,
    registration: String,
    checkout_device: u64,
    checkout_inode: u64,
    metadata_device: u64,
    metadata_inode: u64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Enrollment {
    identity: Identity,
    token: String,
}
struct Context {
    state: PathBuf,
    manifest: Manifest,
    identity: Identity,
}
impl Context {
    fn load(scope: &str, state: &Path, slug: &str) -> Result<Self> {
        let state = crate::native_profile::paths::state(state, false)?.canonicalize()?;
        let mut manifest = component_catalog::manifest_for(scope, &state, &[slug.into()])?;
        let installed = files::read(&state, "installation.json")?;
        ensure!(
            installed["schemaVersion"] == 1
                && installed["scope"] == scope
                && installed["manifest"]["compositionProfile"] == "host-docker",
            "component connections require the installed Foundry host-Docker profile"
        );
        let profile = files::read(&state, "installation-profile.json")?;
        ensure!(
            profile["schemaVersion"] == 1 && profile["profile"] == "docker",
            "installation profile differs"
        );
        let offset = installed["portOffset"]
            .as_u64()
            .context("installed port offset missing")?;
        let port = 17307u16
            .checked_add(offset.try_into()?)
            .context("installed setup port overflow")?;
        manifest.endpoint = format!("http://127.0.0.1:{port}");
        let project = manifest.operations[0].payload["projects"][0]["id"]
            .as_str()
            .context("catalog project missing")?
            .to_owned();
        let repository_slug = manifest.operations[0].payload["projects"][0]["repository_slug"]
            .as_str()
            .context("catalog repository missing")?;
        let repository =
            crate::native_profile::paths::under(&state, &format!("workspaces/{repository_slug}"))?;
        let checkout = fs::symlink_metadata(&repository)?;
        let metadata_path = crate::native_profile::paths::under(
            &state,
            &format!("workspaces/{repository_slug}/.git"),
        )?;
        let metadata = fs::symlink_metadata(&metadata_path)?;
        ensure!(
            checkout.is_dir() && metadata.is_dir(),
            "component checkout must have independent ordinary Git metadata"
        );
        for name in ["commondir", "gitdir"] {
            match fs::symlink_metadata(metadata_path.join(name)) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
                Ok(_) => anyhow::bail!("component checkout cannot use indirect Git metadata"),
            }
        }
        let (organization, _) = apps::component_environment(&state)?;
        ensure!(
            Uuid::parse_str(&organization).is_ok_and(|id| id.to_string() == organization),
            "installed organization identity invalid"
        );
        let identity = Identity {
            schema_version: 1,
            organization,
            project,
            slug: slug.into(),
            repository,
            registration: crate::operation_id(&manifest.installation_id, &manifest.operations[0])?,
            checkout_device: checkout.dev(),
            checkout_inode: checkout.ino(),
            metadata_device: metadata.dev(),
            metadata_inode: metadata.ino(),
        };
        Ok(Self {
            state,
            manifest,
            identity,
        })
    }
    fn receipt(&self) -> String {
        format!("config/component-connections/{}.json", self.identity.slug)
    }
}
fn hash(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}
fn binding(enrollment: &Enrollment) -> Value {
    let id = &enrollment.identity;
    json!({"organizationId":id.organization,"tenantId":"foundry","repo":id.repository,"hordeToken":enrollment.token})
}
fn bridge_configuration(mut config: Value, enrollment: &Enrollment) -> Result<Value> {
    let rows = config["projects"]
        .as_array_mut()
        .context("bridge project grants unavailable")?;
    ensure!(
        !rows.is_empty() && rows.len() <= 1024,
        "invalid bridge project count"
    );
    let mut seen = std::collections::BTreeSet::new();
    for grant in rows.iter() {
        let id = grant["project_id"]
            .as_str()
            .context("bridge project missing")?;
        let digest = grant["token_sha256"]
            .as_str()
            .context("bridge token hash missing")?;
        ensure!(
            !id.is_empty()
                && seen.insert(id)
                && digest.len() == 64
                && digest.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid or duplicate bridge project grant"
        );
    }
    let expected =
        json!({"project_id":enrollment.identity.project,"token_sha256":hash(&enrollment.token)});
    if let Some(existing) = rows
        .iter()
        .find(|row| row["project_id"] == enrollment.identity.project)
    {
        ensure!(
            *existing == expected,
            "component bridge credential already has a different binding"
        );
    } else {
        ensure!(rows.len() < 1024, "bridge project grant limit reached");
        rows.push(expected);
    }
    Ok(config)
}

/// Configure private inputs only; never start services or admit work.
pub fn run(action: &str, scope: &str, state: &Path, slug: &str) -> Result<Value> {
    run_with(action, scope, state, slug, |manifest| {
        files::bytes(state, "config/delivery-admin-token")?;
        let reports = Client::new(manifest)?.status(manifest)?;
        ensure!(
            reports.len() == 1 && reports[0].state == "succeeded",
            "owning component registration must succeed before connecting it"
        );
        Ok(())
    })
}
fn run_with(
    action: &str,
    scope: &str,
    state: &Path,
    slug: &str,
    registration: impl FnOnce(&Manifest) -> Result<()>,
) -> Result<Value> {
    ensure!(
        ["enroll", "status"].contains(&action),
        "expected component connection enroll or status"
    );
    let ctx = Context::load(scope, state, slug)?;
    let _lock = files::lock(&ctx.state, action == "enroll")?;
    registration(&ctx.manifest)?;
    ensure!(
        Context::load(scope, &ctx.state, slug)?.identity == ctx.identity,
        "component identity changed during registration readback"
    );
    let path = ctx.receipt();
    let existing = files::optional(&ctx.state, &path)?;
    if existing.is_none() && action == "status" {
        return Ok(report(&ctx.identity, false));
    }
    let enrollment = match existing {
        Some(value) => {
            let retained: Enrollment =
                serde_json::from_value(value).context("invalid component connection receipt")?;
            ensure!(
                retained.identity == ctx.identity,
                "component connection identity changed; preserve the original binding"
            );
            ensure!(
                retained.token.len() == 64 && retained.token.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid component connection credential"
            );
            retained
        }
        None => Enrollment {
            identity: ctx.identity,
            token: format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()),
        },
    };
    // Validate every target before retaining a token. Its receipt then survives
    // interruptions between independently rendered owner files.
    let bridge = files::read(&ctx.state, "config/bridge.json")?;
    let configured_bridge = bridge_configuration(bridge.clone(), &enrollment)?;
    let (_, studio) = apps::component_environment(&ctx.state)?;
    let configured_studio =
        apps::component_binding(&studio, &enrollment.identity.project, &binding(&enrollment))?;
    let rendered = container::raw_environment(&container::studio_environment(&configured_studio)?)?;
    let previous_render = files::bytes(&ctx.state, "config/studio.env")?;
    if action == "enroll" {
        if files::optional(&ctx.state, &path)?.is_none() {
            files::write(&ctx.state, &path, &serde_json::to_vec(&enrollment)?)?;
        }
        checkpoint("receipt")?;
        files::write(
            &ctx.state,
            "config/bridge.json",
            &serde_json::to_vec(&configured_bridge)?,
        )?;
        checkpoint("bridge")?;
        let persisted = apps::enroll_component(
            &ctx.state,
            &enrollment.identity.project,
            &binding(&enrollment),
        )?;
        checkpoint("runtime")?;
        let current_render =
            container::raw_environment(&container::studio_environment(&persisted)?)?;
        files::write(&ctx.state, "config/studio.env", current_render.as_bytes())?;
        checkpoint("render")?;
    }
    let configured = action == "enroll"
        || (bridge == configured_bridge
            && studio == configured_studio
            && previous_render == rendered.as_bytes());
    Ok(report(&enrollment.identity, configured))
}
fn report(id: &Identity, configured: bool) -> Value {
    json!({"component":id.slug,"organizationId":id.organization,"tenantId":"foundry",
        "backendProjectId":id.project,"repository":id.repository,"registrationId":id.registration,
        "configured":configured,"reloadRequired":true,"activationVerified":false,"services":["horde"]})
}
#[cfg(not(test))]
fn checkpoint(_phase: &str) -> Result<()> {
    Ok(())
}
#[cfg(test)]
thread_local! { static FAIL_AFTER: std::cell::RefCell<Option<&'static str>> = const { std::cell::RefCell::new(None) }; }
#[cfg(test)]
thread_local! { static AFTER_BRIDGE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) }; }
#[cfg(test)]
fn checkpoint(phase: &str) -> Result<()> {
    if phase == "bridge" {
        AFTER_BRIDGE.with(|hook| {
            if let Some(action) = hook.borrow_mut().take() {
                action();
            }
        });
    }
    ensure!(
        FAIL_AFTER.with(|fail| fail.borrow().is_none_or(|value| value != phase)),
        "simulated component configuration interruption"
    );
    Ok(())
}
#[cfg(test)]
mod tests;
