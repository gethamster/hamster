//! Private application configuration for the explicit host-Docker candidate.
use super::{PreparedInstall, archive};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::{collections::BTreeMap, fs};

type Environment = BTreeMap<String, String>;

pub(super) fn status(studio_url: &str, native_url: &str, organization: &str) -> Result<Value> {
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(2))
        .build()?;
    let healthy = |url: String| {
        client
            .get(url)
            .send()
            .is_ok_and(|response| response.status().is_success())
    };
    let studio = healthy(format!("{studio_url}/healthz"));
    let native = healthy(format!("{native_url}/"));
    Ok(
        serde_json::json!({"studioUrl":studio_url,"organizationId":organization,"studioRunning":studio,"nativeRunning":native,"ready":studio&&native,"managedBy":"compose"}),
    )
}

pub(super) fn enabled(p: &PreparedInstall) -> bool {
    p.manifest["compositionProfile"] == "host-docker"
}

pub(super) fn configure_release(p: &PreparedInstall) -> Result<()> {
    if !enabled(p) {
        return Ok(());
    }
    let path = p.options.state.join("config/release.json");
    let original: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let mut selected = original.clone();
    let base: u16 = match p.options.scope.as_str() {
        "local" => 17400,
        "standalone" => 17300,
        _ => anyhow::bail!("invalid release installation scope"),
    };
    let registry_port = base
        .checked_add(p.options.port_offset)
        .and_then(|port| port.checked_add(50))
        .ok_or_else(|| anyhow::anyhow!("release registry port is out of range"))?;
    let projects = selected["projects"]
        .as_array_mut()
        .ok_or_else(|| anyhow::anyhow!("release projects must be an array"))?;
    for project in projects {
        let Some(target) = project
            .get_mut("docker_compose")
            .filter(|value| !value.is_null())
        else {
            continue;
        };
        let target = target
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("invalid Docker release target"))?;
        target.insert(
            "daemon_url".into(),
            Value::from("unix:///var/run/docker.sock"),
        );
        target.insert(
            "registry_transport".into(),
            Value::from(format!("127.0.0.1:{registry_port}")),
        );
        target.insert("health_host".into(), Value::from("host.docker.internal"));
        if p.options.port_offset != 0 {
            let name = target
                .get("project_name")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow::anyhow!("release target project name is missing"))?;
            let suffix = format!("-install-{}", p.options.port_offset);
            if !name.ends_with(&suffix) {
                target.insert(
                    "project_name".into(),
                    Value::from(format!("{name}{suffix}")),
                );
            }
        }
    }
    if selected != original {
        archive::private_write(&path, &serde_json::to_vec_pretty(&selected)?)?;
    }
    Ok(())
}

pub(super) fn docker_configuration(p: &PreparedInstall) -> Result<Value> {
    docker_configuration_with_default(p, std::path::Path::new("/var/run/docker.sock"))
}

pub(super) fn docker_configuration_with_default(
    p: &PreparedInstall,
    default_socket: &std::path::Path,
) -> Result<Value> {
    let path = p.options.state.join("images.json");
    let lock = match fs::symlink_metadata(&path) {
        Ok(_) => super::release::read_private_json(&path)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let workspace = p.options.state.join("workspaces");
            archive::private_directory(&workspace)?;
            serde_json::json!({"docker":{"socket":default_socket,"workspace_root":workspace}})
        }
        Err(error) => return Err(error.into()),
    };
    crate::bootstrap::render::host_paths(&lock, &p.options.state).map_err(|_| {
        anyhow::anyhow!(
            "configure a valid owning Docker socket and workspace in private images.json"
        )
    })?;
    Ok(lock["docker"].clone())
}

pub(super) fn docker_arguments(p: &PreparedInstall, arguments: Vec<String>) -> Result<Vec<String>> {
    if enabled(p) {
        let configuration = docker_configuration(p)?;
        Ok([
            vec![
                "--host".into(),
                format!(
                    "unix://{}",
                    configuration["socket"].as_str().expect("validated socket")
                ),
            ],
            arguments,
        ]
        .concat())
    } else {
        Ok(arguments)
    }
}

pub(super) fn studio_environment(input: &Environment) -> Result<Environment> {
    let mut result = input.clone();
    if let Some(api) = input.get("STUDIO_ZITADEL_API_URL") {
        result.insert(
            "STUDIO_ZITADEL_API_URL".into(),
            super::apps::local_auth::container_api_url(api)?,
        );
    }
    let mut database = url::Url::parse(
        input
            .get("DATABASE_URL")
            .ok_or_else(|| anyhow::anyhow!("missing Studio database URL"))?,
    )?;
    database.set_host(Some("postgres"))?;
    database
        .set_port(Some(5432))
        .map_err(|_| anyhow::anyhow!("invalid Studio database URL"))?;
    result.insert("DATABASE_URL".into(), database.to_string());
    result.remove("STUDIO_HORDE_URL");
    for (key, value) in [
        (
            "STUDIO_HARNESS_URL",
            "http://discover.system.svc.cluster.local:3000/",
        ),
        (
            "STUDIO_RELEASES_URL",
            "http://release.system.svc.cluster.local:8082/",
        ),
        (
            "STUDIO_SIGNALS_URL",
            "http://signals.system.svc.cluster.local:8080/",
        ),
        ("STUDIO_WEB_DIR", "/app/web"),
        ("STUDIO_BIND", "0.0.0.0:8080"),
        ("STUDIO_LOCAL_MODE", "loopback-compose"),
    ] {
        result.insert(key.into(), value.into());
    }
    if input
        .get("STUDIO_LOCAL_AUTH")
        .is_some_and(|value| matches!(value.as_str(), "true" | "1"))
    {
        ensure!(
            input.contains_key("STUDIO_LOCAL_SETUP_TOKEN_FILE"),
            "local setup capability file is missing"
        );
        result.insert(
            "STUDIO_LOCAL_SETUP_TOKEN_FILE".into(),
            "/run/studio-local-setup-token".into(),
        );
    }
    // The container cannot see the host's key file, so its environment carries the keys.
    if let Some(path) = result.remove("STUDIO_SECRETS_KEYS_FILE") {
        let keys = std::fs::read_to_string(&path).map_err(|error| {
            anyhow::anyhow!("app secret key file unavailable: {}", error.kind())
        })?;
        result.insert("STUDIO_SECRETS_KEYS".into(), keys.trim().into());
    }
    result
        .entry("STUDIO_RUNTIME_OWNER_ALIASES_JSON".into())
        .or_insert_with(|| "[]".into());
    Ok(result)
}

pub(super) fn raw_environment(values: &Environment) -> Result<String> {
    let mut text = String::new();
    for (key, value) in values {
        ensure!(
            !key.is_empty()
                && key.bytes().enumerate().all(|(index, byte)| byte == b'_'
                    || byte.is_ascii_alphabetic()
                    || (index > 0 && byte.is_ascii_digit())),
            "invalid application environment key"
        );
        ensure!(
            !value.contains(['\n', '\r', '\0']),
            "application environment cannot contain line breaks or NUL"
        );
        text.push_str(&format!("{key}={value}\n"));
    }
    Ok(text)
}

pub(super) fn configure(
    p: &PreparedInstall,
    studio: &Environment,
    native: &Environment,
) -> Result<()> {
    let postgres_state = p.options.state.join("apps/postgres");
    if postgres_state.exists() || postgres_state.is_symlink() {
        let metadata = fs::symlink_metadata(&postgres_state)?;
        ensure!(
            metadata.is_dir() && !metadata.file_type().is_symlink(),
            "PostgreSQL state must be a regular directory"
        );
    } else {
        archive::private_directory(&postgres_state)?;
    }
    let studio = studio_environment(studio)?;
    for (name, environment) in [
        ("release", super::apps::release_environment(&studio)?),
        ("signals", super::apps::signals_environment(&studio)?),
    ] {
        let path = p.options.state.join(format!("config/{name}.env"));
        let original = fs::read_to_string(&path)?;
        let mut configured = original
            .lines()
            .filter(|line| {
                line.split_once('=')
                    .is_none_or(|(key, _)| !environment.contains_key(key.trim()))
            })
            .map(|line| format!("{line}\n"))
            .collect::<String>();
        configured.push_str(&raw_environment(&environment)?);
        if configured != original {
            archive::private_write(&path, configured.as_bytes())?;
        }
    }
    let mut native = native.clone();
    let state = native_state(p, &native, "SYSTEM_AGENT_STATE_DIR")?;
    let observations = native_state(p, &native, "SYSTEM_OBSERVATION_SPOOL")?;
    let home = state.join("home");
    archive::private_directory(&home)?;
    native.insert("HOME".into(), home.to_string_lossy().into_owned());
    // Docker resolves SDK bind sources in the host's filesystem namespace.
    for (key, path) in [
        ("SYSTEM_AGENT_STATE_DIR", state),
        ("SYSTEM_OBSERVATION_SPOOL", observations),
    ] {
        native.insert(key.into(), path.to_string_lossy().into_owned());
    }
    native.insert(
        "ADAM_STUDIO_TOOLS_URL".into(),
        "http://studio.system.svc.cluster.local:8080".into(),
    );
    // The native public origin and execution route are authenticated logical identities.
    if let Some(owner) = native.get("SYSTEM_AGENT_CHATGPT_ACCESS_FILE") {
        let metadata = fs::symlink_metadata(owner)?;
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            metadata.is_file() && metadata.permissions().mode() & 0o077 == 0,
            "ChatGPT access owner must be a private regular file"
        );
        archive::private_write(
            &p.options.state.join("apps/chatgpt-access.json"),
            &fs::read(owner)?,
        )?;
        native.insert(
            "SYSTEM_AGENT_CHATGPT_ACCESS_FILE".into(),
            "/config/chatgpt-access.json".into(),
        );
    } else {
        // The fixed read-only mount also exists for the explicit API-key profile.
        prepare_discovery_owner_mount(&p.options.state.join("apps/chatgpt-access.json"))?;
    }
    let postgres: Environment =
        serde_json::from_slice(&fs::read(p.options.state.join("apps/postgres-env.json"))?)?;
    for (name, values) in [
        ("studio", studio),
        ("native-agent", native),
        ("postgres", postgres),
    ] {
        archive::private_write(
            &p.options.state.join(format!("config/{name}.env")),
            raw_environment(&values)?.as_bytes(),
        )?;
    }
    Ok(())
}

pub(super) fn prepare_discovery_owner_mount(path: &std::path::Path) -> Result<()> {
    use std::{
        fs::OpenOptions,
        io::{ErrorKind, Write},
        os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    };
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(mut file) => {
            file.write_all(b"{}\n")?;
            file.sync_all()?;
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            // Discovery may borrow this independently owned mount. Validate its
            // filesystem boundary without reading, replacing or renewing access.
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)?;
            let metadata = file.metadata()?;
            ensure!(
                metadata.is_file()
                    && metadata.permissions().mode() & 0o077 == 0
                    && metadata.uid() == unsafe { libc::geteuid() }
                    && metadata.nlink() == 1
                    && metadata.len() <= 64 * 1024,
                "Discovery access mount must be a private owner regular file within 64 KiB"
            );
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn native_state(
    p: &PreparedInstall,
    native: &Environment,
    key: &str,
) -> Result<std::path::PathBuf> {
    let path = std::path::PathBuf::from(
        native
            .get(key)
            .ok_or_else(|| anyhow::anyhow!("missing native state directory"))?,
    );
    let resolved = path.canonicalize()?;
    let relative = path.strip_prefix(&p.options.state)?;
    let state = p.options.state.canonicalize()?;
    ensure!(
        path.is_absolute()
            && relative
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)))
            && resolved == state.join(relative)
            && resolved.is_dir()
            && resolved.starts_with(state.join("apps")),
        "native state must be a real directory inside the installation applications"
    );
    Ok(path)
}
