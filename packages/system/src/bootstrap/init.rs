//! Declarative trust bootstrap. Product-owned state is never opened here.
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{fs, path::Path};

use base64::{Engine, engine::general_purpose::STANDARD};
use fs2::FileExt;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    time::{Duration, Instant},
};

const MAX_FILE: u64 = 1024 * 1024;
pub(crate) mod bridge;
mod offset;
mod telemetry;
#[cfg(test)]
pub(crate) use offset::text as offset_text;
const REQUIRED: &[&str] = &[
    "discover.env",
    "discover-runs.env",
    "deliver.env",
    "release.env",
    "release.json",
    "signals.env",
    "bridge.json",
    "walgit.toml",
    "store.env",
    "discover-provider.env",
];

pub fn initialize(scope: &str, state: &Path) -> Result<Value> {
    initialize_selected(scope, state, None, offset::Profile::Docker)
}

pub(crate) fn initialize_native_for_install(
    scope: &str,
    state: &Path,
    offset: u16,
) -> Result<Value> {
    initialize_selected(scope, state, Some(offset), offset::Profile::Native)
}

fn initialize_selected(
    scope: &str,
    state: &Path,
    requested: Option<u16>,
    profile: offset::Profile,
) -> Result<Value> {
    let source = match scope {
        "standalone" => include_str!("init/standalone.json"),
        "local" => include_str!("init/local.json"),
        _ => bail!("scope must be standalone or local"),
    };
    reject_symlink(state)?;
    // Resolve the nearest existing parent before creating any directories.
    let absolute = if state.is_absolute() {
        state.to_owned()
    } else {
        std::env::current_dir()?.join(state)
    };
    let mut parent = absolute.as_path();
    let mut missing = Vec::new();
    while !parent.exists() {
        missing.push(
            parent
                .file_name()
                .ok_or_else(|| anyhow::anyhow!("invalid state path"))?
                .to_owned(),
        );
        parent = parent
            .parent()
            .ok_or_else(|| anyhow::anyhow!("invalid state path"))?;
    }
    let mut resolved = parent.canonicalize()?;
    for part in missing.iter().rev() {
        resolved.push(part);
    }
    let mut normalized = std::path::PathBuf::new();
    for component in resolved.components() {
        match component {
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            std::path::Component::CurDir => {}
            other => normalized.push(other.as_os_str()),
        }
    }
    let resolved = normalized;
    reject_symlink(&resolved)?;
    check_outside_checkout(&resolved, Path::new(env!("SYSTEM_REPOSITORY_ROOT")))?;
    private_dir(&resolved)?;
    reject_symlink(&resolved.join(".stack.lock"))?;
    let lease = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(resolved.join(".stack.lock"))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    while lease.try_lock_exclusive().is_err() {
        if Instant::now() >= deadline {
            bail!("installation lease is held by another operation");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let result = initialize_locked(scope, &resolved, source, requested, profile);
    let _ = FileExt::unlock(&lease);
    result
}

fn check_outside_checkout(state: &Path, checkout: &Path) -> Result<()> {
    // Installed binaries can outlive the build checkout (for example /build in a container).
    let checkout = checkout
        .canonicalize()
        .unwrap_or_else(|_| checkout.to_owned());
    if state.starts_with(checkout) {
        bail!("state must be outside the checkout");
    }
    Ok(())
}

fn initialize_locked(
    scope: &str,
    state: &Path,
    source: &str,
    requested: Option<u16>,
    profile: offset::Profile,
) -> Result<Value> {
    let selection = offset::select(scope, state, requested, profile)?;
    private_dir(&state.join("config"))?;
    private_dir(&state.join("config/policies"))?;
    let credentials_path = state.join("credentials.json");
    reject_symlink(&credentials_path)?;
    let existing = credentials_path.exists();
    let mut credentials = if existing {
        read_json(&credentials_path)?
    } else {
        json!({"scope":scope})
    };
    if credentials.get("scope").and_then(Value::as_str) != Some(scope) {
        bail!("state directory belongs to another scope");
    }
    if existing {
        for file in REQUIRED {
            let path = state.join("config").join(file);
            reject_symlink(&path)?;
            if !path.is_file() && !(selection.recovering && !path.exists()) {
                bail!(
                    "existing configuration is incomplete; restore it rather than rotating credentials"
                );
            }
        }
    }
    let original_credentials = credentials.clone();
    complete_credentials(&mut credentials, scope, existing)?;
    let templates: Value = serde_json::from_str(source)?;
    let mut files = BTreeMap::new();
    for (name, template) in templates
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("invalid bootstrap templates"))?
    {
        let path = state.join(name);
        reject_symlink(&path)?;
        let content = template["content"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("invalid bootstrap template"))?;
        let expanded = expand(content, &credentials)?;
        files.insert(
            name.clone(),
            (expanded, template["mode"].as_u64().unwrap_or(0o600) as u32),
        );
    }
    let pristine = files.clone();
    for (content, _) in files.values_mut() {
        *content = offset::text(content, scope, selection.port)?;
    }
    if existing {
        reconcile_existing(state, scope, &mut files, &pristine, selection.pending)?;
    }
    selection.begin(scope, state)?;
    if !existing || credentials != original_credentials {
        write_json(&credentials_path, &credentials, 0o600)?;
    }
    for (name, (content, mode)) in files {
        atomic_write(&state.join(name), &content, mode)?;
    }
    selection.finish(scope, state)?;
    Ok(json!({"scope":scope,"initialized":true,"state_dir":state}))
}

fn random_bytes(length: usize) -> Result<Vec<u8>> {
    let mut bytes = vec![0; length];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}
fn token() -> Result<String> {
    Ok(random_bytes(48)?
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}
fn complete_credentials(value: &mut Value, scope: &str, existing: bool) -> Result<()> {
    let object = value
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("invalid credentials"))?;
    for key in [
        "human",
        "agent",
        "release",
        "signals",
        "git",
        "store-access",
        "store-secret",
        "attestation",
        "acceptance",
    ] {
        if !object.contains_key(key) {
            if existing {
                bail!("existing credentials are incomplete; restore the original credentials");
            }
            let value = if ["attestation", "acceptance"].contains(&key) {
                STANDARD.encode(random_bytes(32)?)
            } else {
                token()?
            };
            object.insert(key.to_owned(), json!(value));
        }
    }
    let git = object["git"].clone();
    object.entry("git_operator").or_insert(git);
    if !object.contains_key("clickstack_session") {
        object.insert("clickstack_session".into(), json!(token()?));
    }
    if !object.contains_key("signals_delivery") {
        object.insert("signals_delivery".into(), json!(token()?));
    }
    if scope == "standalone" && !object.contains_key("signals_preview") {
        object.insert("signals_preview".into(), json!(token()?));
    }
    // Studio's own principals on a native installation's Git service (Our Git), added
    // to an existing installation too, so a refresh or update gives it Our Git.
    let studio = object
        .entry("git_studio")
        .or_insert(json!({}))
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("invalid credential group"))?;
    for principal in ["source", "delivery", "read", "member"] {
        if !studio.contains_key(principal) {
            studio.insert(principal.into(), json!(token()?));
        }
    }
    for group in ["bridge", "git_release", "git_upstream", "git_proxy"] {
        let accounts = object
            .entry(group)
            .or_insert(json!({}))
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("invalid credential group"))?;
        let projects: &[&str] = if group == "bridge" {
            &["hello", "calculator", "notes", "system"]
        } else if scope == "local" {
            &["hello", "calculator", "notes"]
        } else {
            &["system"]
        };
        for project in projects {
            if !accounts.contains_key(*project) {
                if existing && group == "bridge" {
                    bail!("existing bridge credentials are incomplete");
                }
                accounts.insert((*project).into(), json!(token()?));
            }
        }
    }
    Ok(())
}
fn expand(source: &str, credentials: &Value) -> Result<String> {
    let mut rest = source;
    let mut result = String::new();
    while let Some((before, after)) = rest.split_once("@{") {
        result.push_str(before);
        let (key, tail) = after
            .split_once('}')
            .ok_or_else(|| anyhow::anyhow!("invalid template placeholder"))?;
        let replacement = if key == "delivery-admin-token" {
            token()?
        } else {
            let (hash, path) = key
                .strip_prefix("sha256:")
                .map(|p| (true, p))
                .unwrap_or((false, key));
            let mut value = credentials;
            for part in path.split('.') {
                value = value
                    .get(part)
                    .ok_or_else(|| anyhow::anyhow!("missing template credential"))?;
            }
            let secret = value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("invalid template credential"))?;
            if secret.is_empty()
                || !secret
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_=+/".contains(&byte))
            {
                bail!("credential is not safe for declarative configuration");
            }
            if hash {
                format!("{:x}", Sha256::digest(secret.as_bytes()))
            } else {
                secret.into()
            }
        };
        result.push_str(&replacement);
        rest = tail;
    }
    result.push_str(rest);
    Ok(result)
}
fn reject_symlink(path: &Path) -> Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        bail!("bootstrap does not follow configuration symlinks");
    }
    Ok(())
}
fn private_dir(path: &Path) -> Result<()> {
    reject_symlink(path)?;
    fs::create_dir_all(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}
fn read_text(path: &Path) -> Result<String> {
    reject_symlink(path)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| anyhow::anyhow!("cannot read bootstrap configuration"))?;
    let mut result = String::new();
    file.take(MAX_FILE + 1)
        .read_to_string(&mut result)
        .map_err(|_| anyhow::anyhow!("cannot read bootstrap configuration"))?;
    if result.len() as u64 > MAX_FILE {
        bail!("bootstrap configuration exceeds size limit");
    }
    Ok(result)
}
fn read_json(path: &Path) -> Result<Value> {
    serde_json::from_str(&read_text(path)?)
        .map_err(|_| anyhow::anyhow!("invalid bootstrap JSON configuration"))
}
fn write_json(path: &Path, value: &Value, mode: u32) -> Result<()> {
    atomic_write(path, &(serde_json::to_string_pretty(value)? + "\n"), mode)
}
fn atomic_write(path: &Path, content: &str, mode: u32) -> Result<()> {
    reject_symlink(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("invalid bootstrap path"))?;
    private_dir(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    temp.write_all(content.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .map_err(|_| anyhow::anyhow!("cannot publish bootstrap configuration"))?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

// Only installation-owned compatibility fields are reconciled. Operator values,
// account enrollment, runtime capacity and component-owned data stay untouched.
fn reconcile_existing(
    state: &Path,
    scope: &str,
    files: &mut BTreeMap<String, (String, u32)>,
    pristine: &BTreeMap<String, (String, u32)>,
    migrate_defaults: bool,
) -> Result<()> {
    let identities: Value = serde_json::from_str(&files["project-map.json"].0)?;
    for (name, (content, _)) in files.iter_mut() {
        let path = state.join(name);
        if !path.exists() {
            continue;
        }
        let original = read_text(&path)?;
        let expected = content.clone();
        *content = match name.as_str() {
            "project-map.json" | "config/git-proxy.json" => expected,
            "config/bridge.json" => bridge::reconcile(&original, &expected, &identities)?,
            "config/discover.env" | "config/discover-runs.env" => {
                let mut grants: Value =
                    serde_json::from_str(&env_value(&original, "ADAM_RUNS_GRANTS_JSON")?)
                        .map_err(|_| anyhow::anyhow!("invalid bootstrap grants"))?;
                for grant in grants
                    .as_array_mut()
                    .ok_or_else(|| anyhow::anyhow!("invalid bootstrap grants"))?
                {
                    grant["project_id"] = json!(canonical(
                        &identities,
                        grant["project_id"].as_str().unwrap_or("")
                    )?);
                    if grant["subject"] == format!("{scope}-operator") {
                        let previous = grant["roles"]
                            .as_array()
                            .ok_or_else(|| anyhow::anyhow!("operator roles must be a list"))?;
                        let mut roles =
                            vec![json!("operator"), json!("approver"), json!("release")];
                        for role in previous {
                            if !roles.contains(role) {
                                roles.push(role.clone());
                            }
                        }
                        grant["roles"] = json!(roles);
                    }
                }
                let mut values = BTreeMap::from([(
                    "ADAM_RUNS_GRANTS_JSON".into(),
                    serde_json::to_string(&grants)?,
                )]);
                for key in [
                    "ADAM_BROWSER_PUBLIC_ORIGIN",
                    "ADAM_BROWSER_PREVIEW_ORIGINS_JSON",
                ] {
                    let old = env_value(&original, key).ok();
                    if old.is_none()
                        || migrate_defaults
                            && old.as_ref().is_some_and(|value| {
                                env_value(&pristine[name].0, key)
                                    .is_ok_and(|default| env_equal(key, value, &default))
                            })
                    {
                        values.insert(key.into(), env_value(&expected, key)?);
                    }
                }
                if name == "config/discover-runs.env" {
                    for key in [
                        "ADAM_RUNS_OBSERVATIONS_URL",
                        "ADAM_RUNS_OBSERVATIONS_TENANT_TOKENS_JSON",
                    ] {
                        values.insert(key.into(), env_value(&expected, key)?);
                    }
                    for key in [
                        "ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON",
                        "ADAM_RUNS_PROJECT_REPOSITORIES_JSON",
                    ] {
                        values.insert(key.into(), env_value(&expected, key)?);
                    }
                }
                merge_env(&original, &values, &[])?
            }
            "config/release.json" => {
                let mut release: Value = serde_json::from_str(&original)
                    .map_err(|_| anyhow::anyhow!("invalid release configuration"))?;
                let before = release.clone();
                let defaults: Value = serde_json::from_str(&pristine[name].0)?;
                let selected: Value = serde_json::from_str(&expected)?;
                for project in release["projects"]
                    .as_array_mut()
                    .ok_or_else(|| anyhow::anyhow!("invalid release projects"))?
                {
                    let identity =
                        canonical(&identities, project["project_id"].as_str().unwrap_or(""))?;
                    let slug = identities
                        .as_object()
                        .unwrap()
                        .iter()
                        .find(|(_, v)| v.as_str() == Some(&identity))
                        .unwrap()
                        .0;
                    project["project_id"] = json!(identity);
                    if migrate_defaults {
                        offset::reconcile_project(project, &defaults, &selected)?;
                    }
                    project["atomic_git_http"] = json!(true);
                    project["git_bearer_token_env"] =
                        json!(format!("RELEASES_WALGIT_TOKEN_{}", slug.to_uppercase()));
                    if scope == "standalone" {
                        project["required_checks"] =
                            json!([["docker", "build", "--target", "checks", "."]]);
                    }
                }
                if release == before {
                    original
                } else {
                    serde_json::to_string_pretty(&release)? + "\n"
                }
            }
            "config/release.env" | "config/store.env" => {
                let prefixes: &[&str] = if name == "config/release.env" {
                    &["WALGIT_TOKEN=", "RELEASES_WALGIT_TOKEN"]
                } else {
                    &["WALGIT_TOKEN"]
                };
                let mut values = BTreeMap::new();
                for line in expected
                    .lines()
                    .filter(|line| prefixes.iter().any(|prefix| line.starts_with(prefix)))
                {
                    if let Some((key, _)) = line.split_once('=') {
                        values.insert(key.into(), env_value(&expected, key)?);
                    }
                }
                merge_env(&original, &values, prefixes)?
            }
            "config/signals.env" => telemetry::reconcile_env(&original, &expected)?,
            "config/walgit.toml" => {
                let tokens = expected
                    .lines()
                    .find(|line| line.starts_with("tokens = "))
                    .ok_or_else(|| anyhow::anyhow!("missing token declaration"))?;
                if original
                    .lines()
                    .filter(|line| line.starts_with("tokens = "))
                    .count()
                    != 1
                {
                    bail!("ambiguous WALGIT token configuration");
                }
                original
                    .replace("auto_create_on_push = true", "auto_create_on_push = false")
                    .lines()
                    .map(|line| {
                        if line.starts_with("tokens = ") {
                            tokens
                        } else {
                            line
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
                    + "\n"
            }
            _ => original,
        };
    }
    Ok(())
}
fn canonical(identities: &Value, identity: &str) -> Result<String> {
    identities
        .as_object()
        .unwrap()
        .iter()
        .find(|(slug, id)| *slug == identity || id.as_str() == Some(identity))
        .and_then(|(_, value)| value.as_str())
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("project is outside the configured installation"))
}
fn env_value(content: &str, key: &str) -> Result<String> {
    let values: Vec<_> = content
        .lines()
        .filter_map(|line| line.strip_prefix(&format!("{key}=")))
        .collect();
    if values.len() != 1 {
        bail!("missing or ambiguous bootstrap environment setting");
    }
    let value = values[0];
    Ok(value
        .strip_prefix('\'')
        .and_then(|value| value.strip_suffix('\''))
        .unwrap_or(value)
        .into())
}
fn env_equal(key: &str, old: &str, new: &str) -> bool {
    old == new
        || key.ends_with("_JSON")
            && serde_json::from_str::<Value>(old)
                .ok()
                .zip(serde_json::from_str::<Value>(new).ok())
                .is_some_and(|(old, new)| old == new)
}

fn merge_env(
    original: &str,
    values: &BTreeMap<String, String>,
    prefixes: &[&str],
) -> Result<String> {
    let matching = values
        .iter()
        .all(|(key, value)| env_value(original, key).is_ok_and(|old| env_equal(key, &old, value)));
    let extras = original.lines().any(|line| {
        prefixes.iter().any(|prefix| line.starts_with(prefix))
            && !values
                .keys()
                .any(|key| line.starts_with(&format!("{key}=")))
    });
    if matching && !extras {
        return Ok(original.into());
    }
    let mut lines: Vec<String> = original
        .lines()
        .filter(|line| {
            !prefixes.iter().any(|prefix| line.starts_with(prefix))
                && !values
                    .keys()
                    .any(|key| line.starts_with(&format!("{key}=")))
        })
        .map(str::to_owned)
        .collect();
    for (key, value) in values {
        if value.contains(['\n', '\r', '\'']) {
            bail!("unsafe bootstrap environment value");
        }
        let preserved = env_value(original, key)
            .ok()
            .filter(|old| env_equal(key, old, value));
        let value = preserved.as_deref().unwrap_or(value);
        lines.push(format!("{key}='{value}'"));
    }
    Ok(lines.join("\n") + "\n")
}

#[cfg(test)]
#[path = "init/tests.rs"]
mod tests;
