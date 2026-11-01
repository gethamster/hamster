use super::{
    candidate_lock, manifest_hash, registry, validate_association,
    validation::{self, image_parts, text},
};
use crate::bootstrap::runtime;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
};
fn read(path: &Path) -> Result<Value> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 4 * 1024 * 1024,
        "promotion input exceeds limit"
    );
    Ok(serde_json::from_slice(&bytes)?)
}
fn atomic(path: &Path, value: &Value) -> Result<()> {
    let parent = path.parent().context("parent directory required")?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist(path)
        .map_err(|_| anyhow::anyhow!("cannot persist promotion state"))?;
    File::open(parent)?.sync_all()?;
    Ok(())
}
fn command(args: &[&str]) -> Result<String> {
    runtime::docker(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}
fn fetch_release(state: &Path, key: &str, origin: &str) -> Result<Value> {
    ensure!(validation::key(key), "invalid release key");
    let credentials = read(&state.join("credentials.json"))?;
    ensure!(
        credentials["scope"] == "standalone",
        "Studio state mismatch"
    );
    let project = uuid::Uuid::parse_str(&crate::component_catalog::project_id(
        "standalone",
        "system",
    ))?;
    let response = registry::client()?
        .get(format!("{origin}/v1/releases/{key}"))
        .query(&[
            ("tenant_id", "standalone"),
            ("project_id", &project.to_string()),
        ])
        .bearer_auth(text(&credentials, "release")?)
        .send()?;
    Ok(serde_json::from_slice(&registry::metadata(response)?)?)
}
trait Effects {
    fn copy(&self, build: &Value) -> Result<String>;
    fn prepare(&self, image: &str) -> Result<()>;
    fn deploy(&self, state: &Path, component: &str, image: &str) -> Result<()>;
    fn health(&self, state: &Path) -> Result<Value>;
}
struct Native;
impl Effects for Native {
    fn copy(&self, build: &Value) -> Result<String> {
        registry::copy_artifact(build)
    }
    fn prepare(&self, image: &str) -> Result<()> {
        command(&["pull", image])?;
        Ok(())
    }
    fn deploy(&self, state: &Path, component: &str, image: &str) -> Result<()> {
        runtime::deploy_component_locked(state, component, image)?;
        let container = runtime::scoped_container("local", component)?;
        verify_running(&container, image, command)?;
        Ok(())
    }
    fn health(&self, state: &Path) -> Result<Value> {
        runtime::status_locked("local", state)
    }
}
fn verify_running(
    container: &str,
    image: &str,
    command: impl Fn(&[&str]) -> Result<String>,
) -> Result<()> {
    let info: Value = serde_json::from_str(&command(&[
        "inspect",
        "--format",
        r#"{"configured":{{json .Config.Image}},"image_id":{{json .Image}},"running":{{json .State.Running}}}"#,
        container,
    ])?)?;
    let actual: Value = serde_json::from_str(&command(&[
        "image",
        "inspect",
        "--format",
        "{{json .Id}}",
        image,
    ])?)?;
    ensure!(
        info["configured"] == image && info["image_id"] == actual && info["running"] == true,
        "running component differs from promoted artifact"
    );
    Ok(())
}

pub fn promote(
    studio: &Path,
    local: &Path,
    component: &str,
    release_key: &str,
    build: &Value,
    expected_hash: &str,
    promotion_key: &str,
) -> Result<Value> {
    promote_with(
        studio,
        local,
        component,
        release_key,
        build,
        expected_hash,
        promotion_key,
        "http://127.0.0.1:17303",
        &Native,
    )
}
#[allow(clippy::too_many_arguments)]
fn promote_with(
    studio: &Path,
    local: &Path,
    component: &str,
    release_key: &str,
    build: &Value,
    expected_hash: &str,
    promotion_key: &str,
    origin: &str,
    effects: &impl Effects,
) -> Result<Value> {
    ensure!(
        validation::key(promotion_key) && validation::hex(expected_hash, 64),
        "invalid promotion key or manifest hash"
    );
    let release = fetch_release(studio, release_key, origin)?;
    ensure!(
        release["idempotency_key"] == release_key,
        "release identity changed"
    );
    let association = validate_association(component, &release, build)?;
    let request_hash = manifest_hash(
        &json!({"component":component,"release":release,"build":build,"expected_manifest_hash":expected_hash}),
    )?;
    runtime::with_state_lease("local", local, |state| {
        promote_locked(
            state,
            component,
            build,
            expected_hash,
            promotion_key,
            &request_hash,
            &association,
            effects,
        )
    })
}
#[allow(clippy::too_many_arguments)]
fn promote_locked(
    state: &Path,
    component: &str,
    build: &Value,
    expected_hash: &str,
    key: &str,
    request_hash: &str,
    association: &Value,
    effects: &impl Effects,
) -> Result<Value> {
    let current = read(&state.join("images.json"))?;
    let observed_hash = manifest_hash(&current)?;
    let (_, repository, digest) = image_parts(text(build, "image")?)?;
    let image = format!("127.0.0.1:17450/{repository}@{digest}");
    let path = state.join("promotions").join(format!("{key}.json"));
    let prior = if path.exists() {
        Some(read(&path)?)
    } else {
        None
    };
    if let Some(prior) = &prior {
        ensure!(
            prior["request_hash"] == request_hash,
            "promotion key already bound to another request"
        );
        ensure!(
            prior["previous_manifest_hash"] == observed_hash
                || prior["manifest_hash"] == observed_hash,
            "Local manifest changed during promotion"
        );
        if prior["state"] == "succeeded" {
            ensure!(
                prior["manifest_hash"] == observed_hash,
                "Local manifest changed after promotion"
            );
            return Ok(prior.clone());
        }
        ensure!(
            ["pending", "retryable_failure"]
                .iter()
                .any(|s| prior["state"] == *s),
            "unknown promotion state"
        );
    } else {
        ensure!(
            observed_hash == expected_hash,
            "Local manifest changed before promotion"
        );
    }
    let candidate = candidate_lock(&current, component, &image)?;
    let mut record=prior.unwrap_or(json!({"schema_version":1,"promotion_key":key,"request_hash":request_hash,"component":component,"previous_manifest_hash":expected_hash,"manifest_hash":manifest_hash(&candidate)?,"image":image,"association":association}));
    record["state"] = json!("pending");
    atomic(&path, &record)?;
    let result = (|| -> Result<Value> {
        runtime::check_host_disk(state)?;
        ensure!(
            effects.copy(build)? == image,
            "copied artifact identity differs"
        );
        effects.prepare(&image)?;
        ensure!(
            manifest_hash(&read(&state.join("images.json"))?)? == observed_hash,
            "Local manifest changed during preparation"
        );
        atomic(&state.join("images.json"), &candidate)?;
        effects.deploy(state, component, &image)?;
        let health = effects.health(state)?;
        ensure!(
            health["all_endpoints_healthy"] == true,
            "Local health verification failed"
        );
        Ok(health)
    })();
    match result {
        Ok(health) => {
            record["state"] = json!("succeeded");
            record["health"] = health.get("endpoints").cloned().unwrap_or(json!({}));
            record.as_object_mut().unwrap().remove("reason");
        }
        Err(_) => {
            record["state"] = json!("retryable_failure");
            record["reason"] =
                json!("artifact preparation, deployment, or health verification failed");
        }
    }
    atomic(&path, &record)?;
    Ok(record)
}
pub fn artifact_admission(scope: &str, state: &Path) -> Result<Value> {
    artifact_admission_with(scope, state, |scope| {
        let container = runtime::scoped_container(scope, "registry")?;
        command(&["exec", &container, "du", "-sk", "/var/lib/registry"])
    })
}
fn artifact_admission_with(
    scope: &str,
    state: &Path,
    usage: impl Fn(&str) -> Result<String>,
) -> Result<Value> {
    ensure!(["local", "standalone"].contains(&scope), "invalid scope");
    let credentials = read(&state.join("credentials.json"))?;
    ensure!(credentials["scope"] == scope, "state scope mismatch");
    let policy = read(&state.join("config/artifact-policy.json"))?;
    admission(scope, &policy, &usage(scope)?)
}
fn admission(scope: &str, policy: &Value, output: &str) -> Result<Value> {
    let maximum = policy["max_registry_bytes"]
        .as_u64()
        .context("invalid registry limit")?;
    let estimate = policy["estimated_publish_bytes"]
        .as_u64()
        .context("invalid publish estimate")?;
    ensure!(
        estimate > 0 && estimate < maximum,
        "invalid artifact admission policy"
    );
    let parts = output.split_whitespace().collect::<Vec<_>>();
    ensure!(
        parts.len() == 2 && parts[1] == "/var/lib/registry",
        "invalid registry size result"
    );
    let used = parts[0]
        .parse::<u64>()?
        .checked_mul(1024)
        .context("registry size overflow")?;
    Ok(
        json!({"scope":scope,"admitted":used.checked_add(estimate).is_some_and(|n|n<=maximum),"registry_bytes":used,"estimated_publish_bytes":estimate,"max_registry_bytes":maximum}),
    )
}
#[cfg(test)]
#[path = "runtime_tests.rs"]
mod tests;
