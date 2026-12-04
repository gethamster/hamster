//! Install and operate the two host applications from verified release resources.
use super::PreparedInstall;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    net::{SocketAddr, TcpListener},
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

type Environment = BTreeMap<String, String>;
#[path = "apps_environment_migration.rs"]
mod environment_migration;
#[path = "apps_local_auth.rs"]
pub(crate) mod local_auth;
#[path = "apps_owner_compat.rs"]
mod owner_compat;
#[path = "apps_retained_docker.rs"]
mod retained_docker;
#[path = "apps_secrets_key.rs"]
pub(crate) mod secrets_key;
#[path = "apps_service_identity.rs"]
pub(crate) mod service_identity;
#[derive(Serialize, Deserialize)]
struct Runtime {
    #[serde(default)]
    rustfs_oidc_config: Option<PathBuf>,
    organization_id: String,
    studio_url: String,
    native_url: String,
    postgres_name: String,
    postgres_image: String,
    #[serde(default)]
    native_deployment_id: String,
    studio_env: Environment,
    native_env: Environment,
    #[serde(default)]
    native_package_root: PathBuf,
    #[serde(default)]
    retained_native: Vec<RetainedNative>,
    #[serde(default)]
    processes: BTreeMap<String, Process>,
}
#[derive(Clone, Serialize, Deserialize)]
struct RetainedNative {
    package_root: PathBuf,
    deployment_id: String,
    url: String,
    environment: Environment,
}
#[derive(Serialize, Deserialize)]
struct Process {
    pid: u32,
    started: String,
    executable: String,
}

fn directory(p: &PreparedInstall) -> PathBuf {
    p.options.state.join("apps")
}
fn runtime_path(p: &PreparedInstall) -> PathBuf {
    directory(p).join("runtime.json")
}
fn read(p: &PreparedInstall) -> Result<Runtime> {
    let metadata = fs::symlink_metadata(runtime_path(p))?;
    ensure!(
        metadata.is_file() && metadata.permissions().mode() & 0o077 == 0,
        "application runtime configuration must be a private regular file"
    );
    Ok(serde_json::from_slice(&fs::read(runtime_path(p))?)?)
}
fn write(p: &PreparedInstall, r: &Runtime) -> Result<()> {
    environment_migration::persist(&runtime_path(p), &serde_json::to_value(r)?)
}
fn private_json(path: &Path, value: &Value) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(&serde_json::to_vec_pretty(value)?)?;
    Ok(())
}
fn private_directory(path: &Path) -> Result<()> {
    if path.exists() || path.is_symlink() {
        let metadata = fs::symlink_metadata(path)?;
        ensure!(
            metadata.is_dir() && !metadata.file_type().is_symlink(),
            "application state must not follow symlinks"
        );
    } else {
        fs::create_dir(path)?;
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}
fn application_environment(command: &mut Command, values: &Environment) {
    for (key, _) in std::env::vars_os() {
        if key.to_str().is_some_and(|key| {
            key.starts_with("STUDIO_")
                || key.starts_with("ADAM_")
                || key.starts_with("SYSTEM_AGENT_")
                || key == "SYSTEM_OBSERVATION_SPOOL"
                || key == "SYSTEM_PROVIDER_EXECUTION_SCOPE"
                || key == "OPENAI_API_KEY"
        }) {
            command.env_remove(key);
        }
    }
    command.envs(values);
}
pub(crate) fn input(p: &PreparedInstall) -> Result<Environment> {
    let values: Environment = if let Some(path) = &p.options.config {
        let metadata = fs::symlink_metadata(path)?;
        ensure!(
            metadata.is_file() && metadata.permissions().mode() & 0o077 == 0,
            "installation configuration must be a private regular file (0600)"
        );
        ensure!(
            metadata.len() <= 64 * 1024,
            "installation configuration is too large"
        );
        serde_json::from_slice(&fs::read(path)?).context("installation configuration must be a JSON object of environment setting names and string values")?
    } else {
        Environment::new()
    };
    let mut values = environment_migration::canonical(&values)?;
    let input_only = values.remove("SYSTEM_CONFIG_INPUT_ONLY");
    ensure!(
        input_only.as_deref().is_none_or(|value| value == "1"),
        "invalid private configuration input policy"
    );
    if input_only.is_some() {
        return Ok(values);
    }
    for key in [
        service_identity::INPUT,
        "STUDIO_GOOGLE_CLIENT_ID",
        "STUDIO_GOOGLE_CLIENT_SECRET",
        "STUDIO_BOOTSTRAP_SUBJECT",
        "STUDIO_LOCAL_AUTH",
        "STUDIO_LOCAL_SETUP_TOKEN_FILE",
        "STUDIO_FEDERATION_MODE",
        "STUDIO_OIDC_PROVIDERS_JSON",
        "SYSTEM_AGENT_CHATGPT_ACCESS_FILE",
        "OPENAI_API_KEY",
        "STUDIO_TUARA_API_KEY",
        "TUARA_API_KEY",
        "OPENROUTER_API_KEY",
        "SYSTEM_PROVIDER_EXECUTION_SCOPE",
    ] {
        if !values.contains_key(key)
            && let Ok(value) = std::env::var(key)
        {
            values.insert(key.into(), value);
        }
    }
    for key in local_auth::KEYS {
        if !values.contains_key(*key)
            && let Ok(value) = std::env::var(key)
        {
            values.insert((*key).into(), value);
        }
    }
    environment_migration::canonical(&values)
}
fn provider_execution_scope(
    values: &Environment,
    previous: Option<&Environment>,
) -> Result<String> {
    let scope = values
        .get("SYSTEM_PROVIDER_EXECUTION_SCOPE")
        .or_else(|| previous.and_then(|values| values.get("SYSTEM_PROVIDER_EXECUTION_SCOPE")))
        .map(String::as_str)
        .unwrap_or("process");
    ensure!(
        matches!(scope, "process" | "sandbox"),
        "SYSTEM_PROVIDER_EXECUTION_SCOPE must be process or sandbox"
    );
    Ok(scope.into())
}
fn secret() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}
fn base(p: &PreparedInstall) -> Result<u16> {
    (if p.options.scope == "standalone" {
        17300u16
    } else {
        17400u16
    })
    .checked_add(p.options.port_offset)
    .context("installation port offset exceeds available ports")
}
fn port(base: u16, offset: u16) -> Result<u16> {
    base.checked_add(offset)
        .context("installation port offset exceeds available ports")
}
fn origin(base: u16, offset: u16) -> Result<String> {
    Ok(format!("http://127.0.0.1:{}", port(base, offset)?))
}

pub fn configure(p: &PreparedInstall) -> Result<()> {
    configure_environment(p, false)
}

/// Reuse application-owned auth, organization and session configuration for native services.
/// This prepares environment files only; PostgreSQL and application lifecycle stay with the caller.
pub fn configure_native(p: &PreparedInstall) -> Result<Value> {
    configure_environment(p, true)?;
    let runtime = read(p)?;
    let postgres: Value =
        serde_json::from_slice(&fs::read(directory(p).join("postgres-env.json"))?)?;
    Ok(
        json!({"releases":release_environment(&runtime.studio_env)?,"signals":signals_environment(&runtime.studio_env)?,
        "studio":runtime.studio_env,"agent":runtime.native_env,"postgres":postgres,
        "organizationId":runtime.organization_id,"studioUrl":runtime.studio_url}),
    )
}

fn studio_project_bindings(studio: &Environment) -> Result<BTreeMap<String, Value>> {
    let organization = studio
        .get("STUDIO_BOOTSTRAP_ORGANIZATION_ID")
        .context("Studio organization unavailable")?;
    let projects: BTreeMap<String, Value> = serde_json::from_str(
        studio
            .get("STUDIO_BACKEND_CREDENTIALS_JSON")
            .context("Studio project bindings unavailable")?,
    )?;
    for (project, binding) in &projects {
        ensure!(
            !project.is_empty()
                && binding["organizationId"].as_str() == Some(organization)
                && binding["tenantId"]
                    .as_str()
                    .is_some_and(|tenant| !tenant.is_empty()),
            "invalid Studio project authority binding"
        );
    }
    Ok(projects)
}

#[path = "component_connections/apps.rs"]
mod component_connection_owner;
pub(super) use component_connection_owner::{
    component_binding, component_environment, enroll_component,
};

fn maintenance_authority(values: &Environment, studio: &mut Environment) -> Result<()> {
    if let Some(token) = values.get("STUDIO_MAINTENANCE_AUTHORITY_TOKEN") {
        ensure!(
            (32..=4096).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_graphic()),
            "invalid explicit maintenance authority credential"
        );
        studio.insert("STUDIO_MAINTENANCE_AUTHORITY_TOKEN".into(), token.clone());
    }
    Ok(())
}

pub(crate) fn release_environment(studio: &Environment) -> Result<Environment> {
    let projects = studio_project_bindings(studio)?;
    let scopes: Vec<_> = projects
        .iter()
        .filter(|(_, binding)| {
            binding["releasesToken"]
                .as_str()
                .is_some_and(|token| !token.is_empty())
        })
        .map(|(project, binding)| json!([binding["tenantId"], project]))
        .collect();
    Ok(Environment::from([
        (
            "RELEASES_STUDIO_ACCEPTANCE_KEY".into(),
            studio
                .get("STUDIO_ACCEPTANCE_KEY")
                .context("Studio acceptance key unavailable")?
                .clone(),
        ),
        (
            "RELEASES_STUDIO_PROJECTS_JSON".into(),
            serde_json::to_string(&scopes)?,
        ),
    ]))
}

pub(crate) fn signals_environment(studio: &Environment) -> Result<Environment> {
    let projects = studio_project_bindings(studio)?;
    let base_url = studio
        .get("STUDIO_RELEASES_URL")
        .context("Studio Releases endpoint unavailable")?;
    let bindings = projects.iter().filter(|(_, binding)| binding["releasesToken"].as_str().is_some_and(|token| !token.is_empty())).map(|(project, binding)| {
        let token = binding["releasesToken"].as_str().filter(|token| !token.is_empty())
            .context("Studio Releases credential unavailable")?;
        Ok(json!({"tenant_id":binding["tenantId"],"project_id":project,"base_url":base_url,"token":token}))
    }).collect::<Result<Vec<_>>>()?;
    Ok(Environment::from([(
        "RELEASES_RESOLUTION_PROJECTS_JSON".into(),
        serde_json::to_string(&bindings)?,
    )]))
}

fn configure_environment(p: &PreparedInstall, native: bool) -> Result<()> {
    if runtime_path(p).exists() {
        let mut runtime = read(p)?;
        if super::container::enabled(p) {
            ensure!(
                runtime
                    .processes
                    .iter()
                    .all(|(name, process)| name == "native"
                        || name.starts_with("native-retained-")
                        || !alive(process)),
                "stop the recorded host applications before changing composition"
            );
        }
        let previous = serde_json::to_value(&runtime)?;
        let original_native = runtime.native_env.clone();
        let retained_count = runtime.retained_native.len();
        // Validate all renames before refresh can produce configuration effects.
        let studio = environment_migration::canonical(&runtime.studio_env)?;
        let native_environment = environment_migration::canonical(&runtime.native_env)?;
        runtime.studio_env = studio;
        runtime.native_env = native_environment;
        refresh(p, &mut runtime, native)?;
        // A superseded executable retains its original environment protocol.
        if let Some(retained) = runtime.retained_native.get_mut(retained_count) {
            retained.environment = original_native;
        }
        if super::container::enabled(p) {
            ensure!(
                !runtime.processes.get("native").is_some_and(alive),
                "stop the recorded current host agent before changing composition"
            );
        }
        if super::container::enabled(p) {
            super::container::configure(p, &runtime.studio_env, &runtime.native_env)?;
        }
        if previous != serde_json::to_value(&runtime)? {
            write(p, &runtime)?;
        }
        return Ok(());
    }
    let mut values = input(p)?;
    let provider_scope = provider_execution_scope(&values, None)?;
    if native && !local_auth::KEYS.iter().any(|key| values.contains_key(*key)) {
        values.insert(
            "SYSTEM_IDENTITY_CONFIG_FILE".into(),
            p.options
                .state
                .join("config/studio-identity/backend.json")
                .display()
                .to_string(),
        );
    }
    let base = base(p)?;
    let studio_loopback_url = origin(base, 10)?;
    let studio_url = values
        .get("STUDIO_PUBLIC_ORIGIN")
        .cloned()
        .unwrap_or_else(|| studio_loopback_url.clone());
    let studio_bind = format!("127.0.0.1:{}", port(base, 10)?);
    let local_enabled = local_auth::enabled(&p.options.scope, &values, &studio_url, &studio_bind)?;
    let google = local_auth::google_environment(&mut values, local_enabled)?;
    let execution = &p.manifest["applications"]["agent"][&p.options.scope]["execution"];
    let (model_key, _) = model_credential_kind(execution)?;
    let model = optional_model_credential(&values, model_key, &p.options.state)?;
    let native_url = origin(base, 16)?;
    let org = Uuid::new_v4().to_string();
    let revision = p.manifest["applications"]["agent"][&p.options.scope]["sourceRevision"]
        .as_str()
        .context("release is missing native application revision")?;
    let route = json!({org.clone():{"tenantId":org,"projectId":"system","runtimeUrl":format!("{native_url}/"),"applicationId":"system-agent","revision":revision}}).to_string();
    let credentials: Value =
        serde_json::from_slice(&fs::read(p.options.state.join("credentials.json"))?)?;
    let password = secret();
    let service_secret = secret();
    let mut project_credentials = project_credentials(&p.options.scope, &org, &credentials)?;
    repository_paths(p, &mut project_credentials, native);
    instance_signals(
        &mut project_credentials,
        &p.options.scope,
        &org,
        &credentials,
    )?;
    let mut studio_env = Environment::from([
        (
            "DATABASE_URL".into(),
            format!(
                "postgres://system:{password}@127.0.0.1:{}/studio",
                port(base, 13)?
            ),
        ),
        ("STUDIO_BIND".into(), studio_bind.clone()),
        ("STUDIO_PUBLIC_ORIGIN".into(), studio_url.clone()),
        (
            "STUDIO_WEB_DIR".into(),
            p.studio_root.join("web").to_string_lossy().into_owned(),
        ),
        ("STUDIO_INSTALLATION".into(), p.options.scope.clone()),
        ("SYSTEM_PROVIDER_EXECUTION_SCOPE".into(), provider_scope),
        ("STUDIO_BOOTSTRAP_ORGANIZATION_ID".into(), org.clone()),
        (
            "STUDIO_HARNESS_URL".into(),
            format!("{}/", origin(base, 0)?),
        ),
        (
            "STUDIO_HARNESS_SERVICE_SECRET".into(),
            service_secret.clone(),
        ),
        (
            "STUDIO_HARNESS_SERVICE_AUDIENCE".into(),
            "adam-studio".into(),
        ),
        ("STUDIO_HORDE_URL".into(), format!("{}/", origin(base, 2)?)),
        (
            "STUDIO_RELEASES_URL".into(),
            format!("{}/", origin(base, 3)?),
        ),
        (
            "STUDIO_SIGNALS_URL".into(),
            format!("{}/", origin(base, 4)?),
        ),
        (
            "STUDIO_BACKEND_CREDENTIALS_JSON".into(),
            project_credentials.to_string(),
        ),
        (
            "STUDIO_ACCEPTANCE_KEY".into(),
            credentials["acceptance"]
                .as_str()
                .context("core acceptance key unavailable")?
                .into(),
        ),
        ("STUDIO_ORGANIZATION_EXECUTION_JSON".into(), route.clone()),
    ]);
    studio_env.extend(google);
    studio_env.extend(local_auth::configure(
        &p.options.scope,
        &p.options.state,
        &values,
        &studio_url,
        &studio_bind,
    )?);
    for key in ["STUDIO_FEDERATION_MODE", "STUDIO_OIDC_PROVIDERS_JSON"] {
        if let Some(value) = values.get(key) {
            studio_env.insert(key.into(), value.clone());
        }
    }
    // Explicit existing Studio smoke mode is limited by Studio itself to loopback.
    // It is useful for isolated qualification and is never generated by installation.
    if let Some(token) = values.get("STUDIO_SMOKE_TOKEN") {
        studio_env.insert("STUDIO_SMOKE_TOKEN".into(), token.clone());
    }
    maintenance_authority(&values, &mut studio_env)?;
    private_directory(&directory(p))?;
    studio_env.insert(
        secrets_key::SETTING.into(),
        secrets_key::ensure(&directory(p))?
            .to_string_lossy()
            .into_owned(),
    );
    let native_state = directory(p).join("native");
    let mut native_env = Environment::from([
        (
            "SYSTEM_AGENT_STATE_DIR".into(),
            native_state.to_string_lossy().into_owned(),
        ),
        ("SYSTEM_AGENT_INTERNAL_SECRET".into(), secret()),
        (
            "SYSTEM_OBSERVATION_SPOOL".into(),
            directory(p)
                .join("observations")
                .to_string_lossy()
                .into_owned(),
        ),
        ("ADAM_OAUTH_SECRET".into(), secret()),
        ("ADAM_LOCAL_MODE".into(), "loopback-compose".into()),
        ("ADAM_PUBLIC_URL".into(), native_url.clone()),
        ("ADAM_STUDIO_TOOLS_URL".into(), studio_loopback_url),
        ("ADAM_STUDIO_SERVICE_SECRET".into(), service_secret),
        ("ADAM_STUDIO_SERVICE_AUDIENCE".into(), "adam-studio".into()),
        ("ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON".into(), route),
    ]);
    if let Some(model) = model {
        native_env.insert(model_key.into(), model);
    }
    if let Some(value) = values.get("SYSTEM_AGENT_NATIVE_BUDGETS") {
        ensure!(
            matches!(value.as_str(), "0" | "1"),
            "SYSTEM_AGENT_NATIVE_BUDGETS must be 0 or 1"
        );
        native_env.insert("SYSTEM_AGENT_NATIVE_BUDGETS".into(), value.clone());
    }
    private_directory(&directory(p))?;
    private_directory(&native_state)?;
    private_directory(&directory(p).join("observations"))?;
    let name = format!(
        "system-{}-{}-studio-postgres",
        p.options.scope, p.options.port_offset
    );
    let image = if native {
        String::new()
    } else {
        postgres_image(p)?
    };
    private_json(
        &directory(p).join("postgres-env.json"),
        &json!({"POSTGRES_USER":"system","POSTGRES_DB":"studio","POSTGRES_PASSWORD":password}),
    )?;
    write(
        p,
        &Runtime {
            rustfs_oidc_config: service_identity::selected(&values)?,
            organization_id: org,
            studio_url,
            native_url,
            postgres_name: name,
            postgres_image: image,
            native_deployment_id: deployment_id(p)?.to_owned(),
            studio_env,
            native_env,
            native_package_root: p.agent_root.clone(),
            retained_native: Vec::new(),
            processes: BTreeMap::new(),
        },
    )?;
    if super::container::enabled(p) {
        super::container::configure(p, &read(p)?.studio_env, &read(p)?.native_env)?;
    }
    Ok(())
}
fn deployment_id(p: &PreparedInstall) -> Result<&str> {
    p.manifest["applications"]["agent"][&p.options.scope]["nativeDeploymentId"]
        .as_str()
        .context("release is missing native deployment identity")
}
fn postgres_image(p: &PreparedInstall) -> Result<String> {
    let group = if super::container::enabled(p) {
        "core"
    } else {
        "workspace"
    };
    let image = p.manifest["images"][format!("{}/{group}/postgres", p.options.scope)]["imageId"]
        .as_str()
        .context("distribution does not contain a verified Studio PostgreSQL image ID")?;
    ensure!(
        image
            .strip_prefix("sha256:")
            .is_some_and(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit())),
        "invalid Studio PostgreSQL image ID"
    );
    Ok(image.into())
}
fn refresh(p: &PreparedInstall, r: &mut Runtime, native: bool) -> Result<()> {
    let mut values = input(p)?;
    let provider_scope = provider_execution_scope(&values, Some(&r.studio_env))?;
    r.studio_env
        .insert("SYSTEM_PROVIDER_EXECUTION_SCOPE".into(), provider_scope);
    if native
        && !local_auth::KEYS.iter().any(|key| values.contains_key(*key))
        && r.studio_env.contains_key("SYSTEM_IDENTITY_CONFIG_FILE")
    {
        values.insert(
            "SYSTEM_IDENTITY_CONFIG_FILE".into(),
            p.options
                .state
                .join("config/studio-identity/backend.json")
                .display()
                .to_string(),
        );
    }
    if let Some(path) = service_identity::selected(&values)? {
        r.rustfs_oidc_config = Some(path);
    }
    maintenance_authority(&values, &mut r.studio_env)?;
    // Installs from before encrypted app secrets get their key on the first refresh.
    r.studio_env.insert(
        secrets_key::SETTING.into(),
        secrets_key::ensure(&directory(p))?
            .to_string_lossy()
            .into_owned(),
    );
    let mut local_values = values.clone();
    for key in local_auth::KEYS {
        if !local_values.contains_key(*key)
            && let Some(value) = r.studio_env.get(*key)
        {
            local_values.insert((*key).into(), value.clone());
        }
    }
    let bind = r
        .studio_env
        .get("STUDIO_BIND")
        .context("Studio listener missing")?
        .clone();
    r.native_env
        .insert("ADAM_STUDIO_TOOLS_URL".into(), format!("http://{bind}"));
    let local = local_auth::configure(
        &p.options.scope,
        &p.options.state,
        &local_values,
        &r.studio_url,
        &bind,
    )?;
    r.studio_env.remove("STUDIO_LOCAL_AUTH");
    r.studio_env.remove("STUDIO_LOCAL_SETUP_TOKEN_FILE");
    r.studio_env.extend(local);
    let selected = deployment_id(p)?;
    let revision = p.manifest["applications"]["agent"][&p.options.scope]["sourceRevision"]
        .as_str()
        .context("native application revision unavailable")?;
    let route: Value =
        serde_json::from_str(&r.native_env["ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON"])?;
    let changed_owner = route[&r.organization_id]["revision"] != revision;
    if r.native_deployment_id.is_empty()
        && let Some(process) = r.processes.get("native")
    {
        let manifest = Path::new(&process.executable)
            .parent()
            .and_then(Path::parent)
            .context("invalid installed native path")?
            .join("manifest.json");
        let manifest: Value = serde_json::from_slice(&fs::read(manifest)?)?;
        r.native_deployment_id = manifest["artifacts"]["nativeDeploymentId"]
            .as_str()
            .context("installed native deployment identity unavailable")?
            .into();
    }
    if changed_owner && super::container::enabled(p) {
        retained_docker::validate_owner_update(p, r)?;
    }
    owner_compat::capture(p, r)?;
    if changed_owner && native {
        replace_owner(r, route, revision)?;
    } else if changed_owner {
        retain_owner(p, r, route, revision)?;
    } else if !r.native_deployment_id.is_empty() && r.native_deployment_id != selected {
        let explicit = values.get("ADAM_COMPATIBLE_DEPLOYMENTS_JSON").or_else(|| r.native_env.get("ADAM_COMPATIBLE_DEPLOYMENTS_JSON")).context("native deployment changed; supply the explicit ADAM_COMPATIBLE_DEPLOYMENTS_JSON compatibility list for retained sessions")?;
        let allowed: Vec<String> = serde_json::from_str(explicit)
            .context("native compatibility must be an array of deployment identities")?;
        ensure!(
            allowed.len() <= 32
                && allowed.contains(&r.native_deployment_id)
                && allowed
                    .iter()
                    .all(|v| v.starts_with("build:") && !v.contains('*')),
            "explicit compatibility must include the previous native deployment identity"
        );
        r.native_env
            .insert("ADAM_COMPATIBLE_DEPLOYMENTS_JSON".into(), explicit.clone());
    }
    if let Some(value) = values.get("SYSTEM_AGENT_NATIVE_BUDGETS") {
        ensure!(
            matches!(value.as_str(), "0" | "1"),
            "SYSTEM_AGENT_NATIVE_BUDGETS must be 0 or 1"
        );
        r.native_env
            .insert("SYSTEM_AGENT_NATIVE_BUDGETS".into(), value.clone());
    }
    let execution = &p.manifest["applications"]["agent"][&p.options.scope]["execution"];
    let (model_key, _) = model_credential_kind(execution)?;
    let model_credential = optional_model_credential(
        &Environment::from_iter(r.native_env.clone().into_iter().chain(values)),
        model_key,
        &p.options.state,
    )?;
    for key in [
        "OPENAI_API_KEY",
        "SYSTEM_AGENT_CHATGPT_ACCESS_FILE",
        "STUDIO_TUARA_API_KEY",
        "TUARA_API_KEY",
        "OPENROUTER_API_KEY",
    ] {
        r.native_env.remove(key);
    }
    if let Some(credential) = model_credential {
        r.native_env.insert(model_key.into(), credential);
    }
    let mut credentials: Value =
        serde_json::from_str(&r.studio_env["STUDIO_BACKEND_CREDENTIALS_JSON"])?;
    repository_paths(p, &mut credentials, native);
    let core: Value = serde_json::from_slice(&fs::read(p.options.state.join("credentials.json"))?)?;
    instance_signals(
        &mut credentials,
        &p.options.scope,
        &r.organization_id,
        &core,
    )?;
    r.studio_env.insert(
        "STUDIO_BACKEND_CREDENTIALS_JSON".into(),
        credentials.to_string(),
    );
    r.native_deployment_id = selected.into();
    r.native_package_root = p.agent_root.clone();
    if !native {
        r.postgres_image = postgres_image(p)?;
    }
    r.studio_env.insert(
        "STUDIO_WEB_DIR".into(),
        p.studio_root.join("web").to_string_lossy().into_owned(),
    );
    Ok(())
}

fn model_credential_kind(execution: &Value) -> Result<(&'static str, &'static str)> {
    match execution["modelProvider"].as_str() {
        Some("chatgpt") => Ok((
            "SYSTEM_AGENT_CHATGPT_ACCESS_FILE",
            "ChatGPT access-only credential file (absolute path)",
        )),
        Some("openai") => Ok(("OPENAI_API_KEY", "OpenAI API key")),
        Some("tuara") => Ok(("TUARA_API_KEY", "Tuara API key")),
        Some("openrouter") => Ok(("OPENROUTER_API_KEY", "OpenRouter API key")),
        _ => anyhow::bail!("unsupported packaged model provider"),
    }
}
fn optional_model_credential(
    values: &Environment,
    key: &str,
    state: &Path,
) -> Result<Option<String>> {
    let Some(credential) = values.get(key) else {
        return Ok(None);
    };
    validate_model_credential(key, credential)?;
    ensure!(
        !credential.chars().any(char::is_control),
        "{key} must contain no control characters"
    );
    if key.ends_with("FILE") {
        let file = Path::new(credential);
        let metadata = fs::symlink_metadata(file)?;
        ensure!(
            file.is_absolute() && metadata.is_file() && metadata.permissions().mode() & 0o077 == 0,
            "ChatGPT owner access must be an explicit private regular file outside the installation"
        );
        ensure!(
            !file.canonicalize()?.starts_with(state),
            "ChatGPT credential owner must remain outside installation state"
        );
    }
    Ok(Some(credential.clone()))
}
fn validate_model_credential(key: &str, credential: &str) -> Result<()> {
    ensure!(
        !credential.trim().is_empty(),
        "configure {key} explicitly before selecting this provider"
    );
    if matches!(key, "TUARA_API_KEY" | "OPENROUTER_API_KEY") {
        ensure!(
            credential.len() <= 48 * 1024 && credential.bytes().all(|byte| byte.is_ascii_graphic()),
            "{key} must be a private valid API key"
        );
    }
    Ok(())
}
fn recorded_package(p: &PreparedInstall, r: &Runtime) -> Result<PathBuf> {
    let package = if !r.native_package_root.as_os_str().is_empty() {
        r.native_package_root.clone()
    } else if let Some(process) = r.processes.get("native") {
        Path::new(&process.executable)
            .parent()
            .and_then(Path::parent)
            .context("installed native package path unavailable")?
            .to_path_buf()
    } else {
        let receipt: Value =
            serde_json::from_slice(&fs::read(p.options.state.join("installation.json"))?)?;
        PathBuf::from(
            receipt["agentRoot"]
                .as_str()
                .context("installed native package path unavailable")?,
        )
    };
    let package = package.canonicalize()?;
    ensure!(
        package.starts_with(p.options.state.canonicalize()?),
        "retained native package must belong to this installation"
    );
    Ok(package)
}
/// Native installations run one Agent per state and replace its authored owner in place:
/// the update host has stopped the previous owner before it starts this configuration,
/// so the same listener and state now serve the new revision. Studio and the Agent route
/// the organization to it, and Studio moves conversations stamped with the previous
/// revision to it (`integrations::current_owner`). The new owner admits none of the
/// previous build's runs, so an operator's compatibility list for them is dropped. The
/// update journal restores the previous configuration, revision included, on rollback.
fn replace_owner(r: &mut Runtime, route: Value, revision: &str) -> Result<()> {
    let studio: Value = serde_json::from_str(
        r.studio_env
            .get("STUDIO_ORGANIZATION_EXECUTION_JSON")
            .context("Studio organization route missing")?,
    )?;
    ensure!(
        studio == route,
        "Studio and the Agent route the organization to different native owners"
    );
    let mut next = route;
    next.get_mut(&r.organization_id)
        .and_then(Value::as_object_mut)
        .context("native organization route missing")?
        .insert("revision".into(), json!(revision));
    let next = next.to_string();
    r.studio_env
        .insert("STUDIO_ORGANIZATION_EXECUTION_JSON".into(), next.clone());
    r.native_env
        .insert("ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON".into(), next);
    r.native_env.remove("ADAM_COMPATIBLE_DEPLOYMENTS_JSON");
    Ok(())
}
fn retain_owner(p: &PreparedInstall, r: &mut Runtime, route: Value, revision: &str) -> Result<()> {
    let package = recorded_package(p, r)?;
    let manifest: Value = serde_json::from_slice(&fs::read(package.join("manifest.json"))?)?;
    ensure!(
        manifest["application"]["revision"] == route[&r.organization_id]["revision"]
            && manifest["artifacts"]["nativeDeploymentId"] == r.native_deployment_id,
        "retained native package identity differs from recorded owner"
    );
    let index = r.retained_native.len();
    if let Some(process) = r.processes.remove("native") {
        r.processes
            .insert(format!("native-retained-{index}"), process);
    }
    r.retained_native.push(RetainedNative {
        package_root: package,
        deployment_id: r.native_deployment_id.clone(),
        url: r.native_url.clone(),
        environment: r.native_env.clone(),
    });
    if !r
        .studio_env
        .contains_key("STUDIO_RETAINED_ORGANIZATION_EXECUTION_JSON")
    {
        let mut old = route[&r.organization_id].clone();
        let object = old
            .as_object_mut()
            .context("invalid retained native route")?;
        let revision = object
            .remove("revision")
            .context("retained revision missing")?;
        object.insert("applicationRevision".into(), revision);
        r.studio_env.insert(
            "STUDIO_RETAINED_ORGANIZATION_EXECUTION_JSON".into(),
            json!({&r.organization_id:old}).to_string(),
        );
    }
    if super::container::enabled(p) {
        let mut map: BTreeMap<String, String> = serde_json::from_str(
            r.studio_env
                .get("STUDIO_RETAINED_RUNTIME_TRANSPORT_JSON")
                .map(String::as_str)
                .unwrap_or("{}"),
        )?;
        let old = url::Url::parse(&r.native_url)?;
        ensure!(
            old.scheme() == "http"
                && old.host_str().is_some_and(|host| host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback()))
                && old.port().is_some()
                && old.username().is_empty()
                && old.password().is_none()
                && old.query().is_none()
                && old.fragment().is_none()
                && old.path() == "/",
            "retained transport must be canonical loopback HTTP"
        );
        let source = format!("{}/", r.native_url.trim_end_matches('/'));
        map.insert(
            source,
            format!("http://host.docker.internal:{}/", old.port().unwrap()),
        );
        r.studio_env.insert(
            "STUDIO_RETAINED_RUNTIME_TRANSPORT_JSON".into(),
            serde_json::to_string(&map)?,
        );
    }
    r.native_url = origin(
        base(p)?,
        17u16
            .checked_add(u16::try_from(index)?)
            .context("retained listener ports exhausted")?,
    )?;
    let mut next = route;
    next[&r.organization_id]["revision"] = json!(revision);
    next[&r.organization_id]["runtimeUrl"] = json!(format!("{}/", r.native_url));
    r.studio_env.insert(
        "STUDIO_ORGANIZATION_EXECUTION_JSON".into(),
        next.to_string(),
    );
    r.native_env.insert(
        "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON".into(),
        next.to_string(),
    );
    r.native_env
        .insert("ADAM_PUBLIC_URL".into(), r.native_url.clone());
    r.native_env.remove("ADAM_COMPATIBLE_DEPLOYMENTS_JSON");
    let root = directory(p).join(format!("native-owner-{}", index + 1));
    private_directory(&root)?;
    let observations = directory(p).join(format!("observations-owner-{}", index + 1));
    private_directory(&observations)?;
    r.native_env.insert(
        "SYSTEM_AGENT_STATE_DIR".into(),
        root.to_string_lossy().into_owned(),
    );
    r.native_env.insert(
        "SYSTEM_OBSERVATION_SPOOL".into(),
        observations.to_string_lossy().into_owned(),
    );
    Ok(())
}
/// Checked host bindings consumed by the composition renderer after configuration.
pub fn composition(p: &PreparedInstall) -> Result<Value> {
    let r = read(p)?;
    let mut result = json!({
        "native_port":url::Url::parse(&r.native_url)?.port().context("native listener port missing")?,
        "native_state_root":r.native_env["SYSTEM_AGENT_STATE_DIR"],
        "native_observation_root":r.native_env["SYSTEM_OBSERVATION_SPOOL"],
    });
    if let Some(path) = &r.rustfs_oidc_config {
        result["rustfs_oidc"] = service_identity::composition(path, &p.options.state)?;
    }
    if let Some(local) = local_auth::mount_metadata(&p.options.scope, &r.studio_env, &r.studio_url)?
    {
        result["studio_local_auth"] = local;
    }
    Ok(result)
}

pub(super) fn retained_composition(p: &PreparedInstall, template: &mut Value) -> Result<()> {
    retained_docker::augment(p, template)
}
pub(super) fn validate_retained_stop(p: &PreparedInstall) -> Result<()> {
    retained_docker::validate_stop(p)
}

fn repository_paths(p: &PreparedInstall, credentials: &mut Value, native: bool) {
    for (slug, project) in canonical_projects(&p.options.scope) {
        let legacy = format!("/workspace/{slug}");
        if let Some(grant) = credentials.get_mut(*project).and_then(Value::as_object_mut)
            && grant
                .get("repo")
                .is_none_or(|repo| repo.is_null() || (native && repo.as_str() == Some(&legacy)))
        {
            let path = if native {
                p.options
                    .state
                    .join("workspaces")
                    .join(slug)
                    .to_string_lossy()
                    .into_owned()
            } else {
                legacy
            };
            grant.insert("repo".into(), json!(path));
        }
    }
}
fn canonical_projects(scope: &str) -> &'static [(&'static str, &'static str)] {
    if scope == "standalone" {
        &[("system", "cf138992-6bec-59f7-bbe8-8218a9ed3312")]
    } else {
        &[
            ("hello", "4799c098-902d-5c45-b4b2-c92b1e283c8d"),
            ("calculator", "cab20146-a0c4-5e58-9287-f89a94366a5a"),
            ("notes", "89f7f1f2-e3d8-5800-a328-92ec7cf68673"),
        ]
    }
}
/// Studio's key for this instance's own Signals connection (`INSTANCE_SIGNALS` in
/// `studio-core`). With it, a Studio project that has no repository binding reads its
/// telemetry as its own Signals project under the install's tenant, so the Signals page,
/// alerts and MCP signals work on a local install once `system signals on` runs.
const INSTANCE_SIGNALS: &str = "system-operations";

/// Adds this instance's own Signals connection when the install has none. An entry an
/// operator or the tenant manager already wrote is kept as it is, and an install whose
/// core credentials hold no Signals token gets none instead of failing.
fn instance_signals(credentials: &mut Value, scope: &str, org: &str, core: &Value) -> Result<()> {
    let entries = credentials
        .as_object_mut()
        .context("Studio project bindings unavailable")?;
    let Some(token) = core["signals"].as_str().filter(|token| !token.is_empty()) else {
        return Ok(());
    };
    if entries.contains_key(INSTANCE_SIGNALS) {
        return Ok(());
    }
    entries.insert(
        INSTANCE_SIGNALS.into(),
        json!({"organizationId":org,"tenantId":scope,"signalsToken":token}),
    );
    Ok(())
}
fn project_credentials(scope: &str, org: &str, core: &Value) -> Result<Value> {
    let projects = canonical_projects(scope);
    let mut result = serde_json::Map::new();
    for (slug, uuid) in projects {
        result.insert((*uuid).into(),json!({"organizationId":org,"tenantId":scope,"repo":format!("/workspace/{slug}"),"hordeToken":core["bridge"][slug].as_str().context("core project token unavailable")?,"releasesToken":core["release"],"signalsToken":core["signals"]}));
    }
    Ok(Value::Object(result))
}

fn docker(args: &[&str]) -> Result<String> {
    let output = Command::new("docker").args(args).output()?;
    ensure!(
        output.status.success(),
        "application infrastructure operation failed; inspect installation logs"
    );
    Ok(String::from_utf8(output.stdout)?.trim().into())
}
fn ownership(p: &PreparedInstall) -> String {
    p.options.state.to_string_lossy().into_owned()
}
fn postgres(p: &PreparedInstall, r: &Runtime) -> Result<()> {
    let exists = Command::new("docker")
        .args([
            "inspect",
            "--format",
            "{{index .Config.Labels \"hamster.system.install-state\"}}",
            &r.postgres_name,
        ])
        .output()?;
    if exists.status.success() {
        ensure!(
            String::from_utf8(exists.stdout)?.trim() == ownership(p),
            "Studio PostgreSQL container belongs to another installation"
        );
        docker(&["start", &r.postgres_name])?;
    } else {
        let env: Environment =
            serde_json::from_slice(&fs::read(directory(p).join("postgres-env.json"))?)?;
        let mut text = String::new();
        for (k, v) in env {
            text.push_str(&format!("{k}={v}\n"));
        }
        let env_path = directory(p).join("postgres.env");
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&env_path)?;
        f.write_all(text.as_bytes())?;
        fs::create_dir_all(directory(p).join("postgres"))?;
        let bind = format!("127.0.0.1:{}:5432", port(base(p)?, 13)?);
        let volume = format!(
            "{}:/var/lib/postgresql",
            directory(p).join("postgres").display()
        );
        let label = format!("hamster.system.install-state={}", ownership(p));
        docker(&[
            "run",
            "--pull=never",
            "-d",
            "--name",
            &r.postgres_name,
            "--restart",
            "unless-stopped",
            "--label",
            &label,
            "--env-file",
            env_path.to_str().context("invalid state path")?,
            "-p",
            &bind,
            "-v",
            &volume,
            &r.postgres_image,
        ])?;
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if Command::new("docker")
            .args([
                "exec",
                &r.postgres_name,
                "pg_isready",
                "-h",
                "127.0.0.1",
                "-U",
                "system",
                "-d",
                "studio",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?
            .success()
        {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Studio PostgreSQL did not become ready"
        );
        thread::sleep(Duration::from_millis(500));
    }
}
fn process_signature(pid: u32) -> Option<(String, String)> {
    let output = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "lstart=", "-o", "command="])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let line = String::from_utf8(output.stdout).ok()?;
    let trimmed = line.trim();
    if trimmed.len() < 25 {
        return None;
    }
    Some((trimmed[..24].into(), trimmed[24..].trim().into()))
}
fn alive(process: &Process) -> bool {
    process_signature(process.pid).is_some_and(|(started, command)| {
        started == process.started
            && (command == process.executable
                || command.starts_with(&format!("{} ", process.executable)))
    })
}
fn stop_owned(process: &Process) -> Result<()> {
    if !alive(process) {
        return Ok(());
    }
    unsafe {
        ensure!(
            libc::kill(process.pid as i32, libc::SIGTERM) == 0,
            "cannot stop owned application process"
        );
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while alive(process) {
        ensure!(
            Instant::now() < deadline,
            "owned application is still stopping; retry installation shortly"
        );
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}
fn launch(
    p: &PreparedInstall,
    r: &mut Runtime,
    name: &str,
    mut cmd: Command,
    executable: &Path,
) -> Result<()> {
    if let Some(process) = r.processes.get(name)
        && alive(process)
    {
        if Path::new(&process.executable) == executable {
            return Ok(());
        }
        stop_owned(process)?;
    }
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(directory(p).join(format!("{name}.log")))?;
    cmd.stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .current_dir(directory(p));
    // A CLI exit does not terminate the installation's application sessions.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = cmd
        .spawn()
        .with_context(|| format!("cannot start {name}"))?;
    let pid = child.id();
    let expected = executable.to_string_lossy().into_owned();
    let deadline = Instant::now() + Duration::from_secs(10);
    let started = loop {
        if let Some((started, command)) = process_signature(pid)
            && (command == expected || command.starts_with(&format!("{expected} ")))
        {
            break started;
        }
        ensure!(
            Instant::now() < deadline,
            "{name} failed to start; inspect its installation log"
        );
        thread::sleep(Duration::from_millis(100));
    };
    r.processes.insert(
        name.into(),
        Process {
            pid,
            started,
            executable: expected,
        },
    );
    write(p, r)
}
fn ready(url: &str, path: &str) -> Result<()> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()?;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if client
            .get(format!("{url}{path}"))
            .send()
            .is_ok_and(|r| r.status().is_success())
        {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "application did not become ready; inspect installation logs"
        );
        thread::sleep(Duration::from_millis(300));
    }
}
fn start_retained(p: &PreparedInstall, r: &mut Runtime) -> Result<()> {
    for (index, owner) in r.retained_native.clone().into_iter().enumerate() {
        if retained_docker::lifecycle(p, &owner)? == retained_docker::Lifecycle::Compose {
            retained_docker::ready(p, &owner)?;
            continue;
        }
        let name = format!("native-retained-{index}");
        let selected_port = url::Url::parse(&owner.url)?
            .port()
            .context("retained native port missing")?;
        if !r.processes.get(&name).is_some_and(alive) {
            ensure!(
                TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], selected_port))).is_ok(),
                "retained native port is occupied by another process"
            );
        }
        let executable = owner.package_root.join("bin/system-agent");
        let mut cmd = Command::new("python3");
        cmd.arg(owner.package_root.join("bin/native_package.py"))
            .args(["launch", "--package"])
            .arg(&owner.package_root)
            .args([
                "--",
                "--host",
                "127.0.0.1",
                "--port",
                &selected_port.to_string(),
            ]);
        application_environment(&mut cmd, &owner.environment);
        launch(p, r, &name, cmd, &executable)?;
        ready(&owner.url, "/")?;
    }
    Ok(())
}
pub fn start(p: &PreparedInstall) -> Result<Value> {
    let mut r = read(p)?;
    start_retained(p, &mut r)?;
    if super::container::enabled(p) {
        ready(&r.studio_url, "/healthz")?;
        ready(&r.native_url, "/")?;
        return status(p);
    }
    let base = base(p)?;
    let native_port = url::Url::parse(&r.native_url)?
        .port()
        .context("native port missing")?;
    for (name, selected_port) in [("studio", port(base, 10)?), ("native", native_port)] {
        if !r.processes.get(name).is_some_and(alive) {
            ensure!(
                TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], selected_port))).is_ok(),
                "{name} port is occupied by another installation; choose --port-offset or stop its owner explicitly"
            );
        }
    }
    postgres(p, &r)?;
    let executable = p.studio_root.join("bin/studio");
    let mut cmd = Command::new(&executable);
    application_environment(&mut cmd, &r.studio_env);
    launch(p, &mut r, "studio", cmd, &executable)?;
    ready(&r.studio_url, "/healthz")?;
    let executable = p.agent_root.join("bin/system-agent");
    let mut cmd = Command::new("python3");
    cmd.arg(p.agent_root.join("bin/native_package.py"))
        .args(["launch", "--package"])
        .arg(&p.agent_root)
        .args([
            "--",
            "--host",
            "127.0.0.1",
            "--port",
            &native_port.to_string(),
        ]);
    application_environment(&mut cmd, &r.native_env);
    launch(p, &mut r, "native", cmd, &executable)?;
    ready(&r.native_url, "/")?;
    status(p)
}
pub fn status(p: &PreparedInstall) -> Result<Value> {
    let r = read(p)?;
    let mut retained = true;
    for (index, owner) in r.retained_native.iter().enumerate() {
        retained &= match retained_docker::lifecycle(p, owner)? {
            retained_docker::Lifecycle::Compose => retained_docker::running(p, owner)?,
            retained_docker::Lifecycle::Process => r
                .processes
                .get(&format!("native-retained-{index}"))
                .is_some_and(alive),
        };
    }
    if super::container::enabled(p) {
        let mut status =
            super::container::status(&r.studio_url, &r.native_url, &r.organization_id)?;
        status["retainedNativeRunning"] = json!(retained);
        status["ready"] = json!(status["ready"] == true && retained);
        return Ok(status);
    }
    let studio = r.processes.get("studio").is_some_and(alive);
    let native = r.processes.get("native").is_some_and(alive);
    Ok(
        json!({"studioUrl":r.studio_url,"organizationId":r.organization_id,"studioRunning":studio,"nativeRunning":native,"retainedNativeRunning":retained,"ready":studio&&native&&retained}),
    )
}
pub fn stop(p: &PreparedInstall) -> Result<Value> {
    if super::container::enabled(p) {
        retained_docker::validate_stop(p)?;
        let mut r = read(p)?;
        for process in r.processes.values() {
            stop_owned(process)?;
        }
        r.processes.clear();
        write(p, &r)?;
        return Ok(json!({"managedBy":"compose"}));
    }
    let mut r = read(p)?;
    for process in r.processes.values() {
        stop_owned(process)?;
    }
    r.processes.clear();
    write(p, &r)?;
    let exists = Command::new("docker")
        .args([
            "inspect",
            "--format",
            "{{index .Config.Labels \"hamster.system.install-state\"}}",
            &r.postgres_name,
        ])
        .output()?;
    if exists.status.success() {
        ensure!(
            String::from_utf8(exists.stdout)?.trim() == ownership(p),
            "Studio PostgreSQL container belongs to another installation"
        );
        docker(&["stop", &r.postgres_name])?;
    }
    status(p)
}

#[cfg(test)]
#[path = "apps_tests.rs"]
mod tests;
