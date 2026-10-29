//! Render the declarative local installation without reading component state.
#[path = "render_local_auth.rs"]
mod local_auth;
use anyhow::{Result, anyhow, bail};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, path::Path};

const REQUIRED_IMAGES: &[&str] = &[
    "discover",
    "discover-runs",
    "deliver",
    "deliver-bridge",
    "release",
    "signals",
    "walgit",
    "rustfs",
    "aws-cli",
    "registry",
    "sandbox-docker",
    "clickhouse",
];
const HOST_IMAGES: &[&str] = &[
    "studio",
    "discover",
    "deliver",
    "release",
    "signals",
    "walgit",
    "postgres",
    "clickhouse",
];
const HOST_FOUNDATION_IMAGES: &[&str] = &["walgit", "postgres", "clickhouse"];
const HOST_FOUNDATION_SERVICES: &[&str] = &["walgit", "postgres", "clickhouse"];
const FOUNDATION_IMAGES: &[&str] = &["registry", "sandbox-docker"];
const FOUNDATION_SERVICES: &[&str] = &["registry", "sandbox-docker", "deploy-docker"];
const CONFIG_FILES: &[&str] = &[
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
    "git-proxy.json",
    "builder-daemon.json",
    "storage-policy.json",
    "registry-admission-token",
    "registry-admission.json",
    "signals-deliver-token",
    "operational-exporter.json",
];
const HOST_TEMPLATE: &str = include_str!(concat!(env!("OUT_DIR"), "/host-docker.template.json"));
const TEMPLATE: &str = include_str!(concat!(env!("OUT_DIR"), "/compose.template.json"));

pub fn render(scope: &str, state: &Path, lock: &Value, foundations_only: bool) -> Result<Value> {
    render_with_offset(scope, state, lock, foundations_only, 0)
}

/// Render a complete installation, optionally isolated alongside the default scope.
pub fn render_for_install(
    scope: &str,
    state: &Path,
    lock: &Value,
    port_offset: u16,
) -> Result<Value> {
    render_with_offset(scope, state, lock, false, port_offset)
}

fn render_with_offset(
    scope: &str,
    state: &Path,
    lock: &Value,
    foundations_only: bool,
    port_offset: u16,
) -> Result<Value> {
    let base = match scope {
        "foundry" => 17300,
        "local" => 17400,
        _ => bail!("scope must be foundry or local"),
    };
    let base = (base as u16)
        .checked_add(port_offset)
        .ok_or_else(|| anyhow!("installation port offset is out of range"))?;
    let images = validate_lock(lock, foundations_only)?;
    let state = state
        .canonicalize()
        .map_err(|_| anyhow!("cannot resolve installation state directory"))?;
    validate_state(scope, &state)?;
    let host = host_profile(lock)?;
    let host_paths = if host {
        Some(host_paths(lock, &state)?)
    } else {
        None
    };
    if host {
        for name in ["studio.env", "native-agent.env", "postgres.env"] {
            if !state.join("config").join(name).is_file() {
                bail!("missing private configuration file: {name}");
            }
        }
    }
    let template: Value = serde_json::from_str(if host { HOST_TEMPLATE } else { TEMPLATE })
        .map_err(|_| anyhow!("invalid embedded Compose template"))?;
    let selected = select_services(&template, images, foundations_only, host, lock)?;
    let native = if host {
        Some(native_paths(lock, &state, base)?)
    } else {
        None
    };
    let context = Expansion {
        images,
        scope,
        base,
        state: path_text(&state)?,
        host_paths: host_paths.as_ref(),
        native: native.as_ref(),
        clickstack: lock["features"]["clickstack"].as_bool().unwrap_or(false),
    };
    let mut expanded = context.expand(&selected)?;
    if host {
        local_auth::apply(scope, lock, &mut expanded)?;
        for service in ["deliver", "release"] {
            if expanded["services"].get(service).is_some() {
                if expanded["services"][service].get("environment").is_none() {
                    expanded["services"][service]["environment"] = json!({});
                }
                expanded["services"][service]["environment"]["DOCKER_HOST"] =
                    json!("unix:///var/run/docker.sock");
            }
        }
    }
    if port_offset != 0 {
        let name = format!("hamster-{scope}-install-{port_offset}");
        expanded["name"] = json!(name);
        if expanded["networks"].get("setup").is_some() {
            expanded["networks"]["setup"]["name"] = json!(format!("{name}-setup-api"));
        }
    }
    fingerprint_services(expanded, host)
}

struct NativePaths {
    state: std::path::PathBuf,
    observations: std::path::PathBuf,
    port: u16,
}

fn native_paths(lock: &Value, state: &Path, base: u16) -> Result<NativePaths> {
    let Some(runtime) = lock.get("application_runtime") else {
        return Ok(NativePaths {
            state: state.join("apps/native"),
            observations: state.join("apps/observations"),
            port: base
                .checked_add(16)
                .ok_or_else(|| anyhow!("invalid native port"))?,
        });
    };
    let resolve = |key: &str| -> Result<std::path::PathBuf> {
        let path = Path::new(
            runtime[key]
                .as_str()
                .ok_or_else(|| anyhow!("missing native state path"))?,
        );
        let resolved = path.canonicalize()?;
        if !path.is_absolute()
            || resolved != path
            || !resolved.is_dir()
            || !resolved.starts_with(state.join("apps"))
        {
            bail!("native state must be a real directory inside the installation applications");
        }
        Ok(resolved)
    };
    let port = runtime["native_port"]
        .as_u64()
        .and_then(|port| u16::try_from(port).ok())
        .filter(|port| *port != 0)
        .ok_or_else(|| anyhow!("invalid native port"))?;
    Ok(NativePaths {
        state: resolve("native_state_root")?,
        observations: resolve("native_observation_root")?,
        port,
    })
}

pub(crate) fn host_profile(lock: &Value) -> Result<bool> {
    match lock.get("composition_profile").and_then(Value::as_str) {
        None if lock.get("composition_profile").is_none() => Ok(false),
        Some("legacy") => Ok(false),
        Some("host-docker") => Ok(true),
        _ => bail!("unsupported composition profile"),
    }
}

pub(crate) struct HostPaths {
    pub socket: std::path::PathBuf,
    pub workspace: std::path::PathBuf,
}

pub(crate) fn host_paths(lock: &Value, state: &Path) -> Result<HostPaths> {
    use std::os::unix::fs::FileTypeExt;
    let resolve = |key: &str| -> Result<std::path::PathBuf> {
        let path = Path::new(
            lock["docker"][key]
                .as_str()
                .ok_or_else(|| anyhow!("host Docker configuration is incomplete"))?,
        );
        if !path.is_absolute() {
            bail!("host Docker paths must be absolute");
        }
        path.canonicalize()
            .map_err(|_| anyhow!("host Docker path is unavailable"))
    };
    let resolved_socket = resolve("socket")?;
    if !fs::metadata(&resolved_socket)?.file_type().is_socket() {
        bail!("host Docker endpoint must be a Unix socket");
    }
    let workspace = resolve("workspace_root")?;
    if path_text(&workspace)?
        .bytes()
        .any(|b| b == b',' || b.is_ascii_control())
    {
        bail!("host workspace path cannot contain mount separators or control characters");
    }
    let expected = state
        .join("workspaces")
        .canonicalize()
        .map_err(|_| anyhow!("private workspace is unavailable"))?;
    if workspace != expected || !workspace.is_dir() || !workspace.starts_with(state.canonicalize()?)
    {
        bail!("host workspace must be the private installation workspace");
    }
    let socket =
        std::path::PathBuf::from(lock["docker"]["socket"].as_str().expect("validated socket"));
    Ok(HostPaths { socket, workspace })
}

fn path_text(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| anyhow!("installation paths must contain valid UTF-8"))
}

fn valid_image(image: &str) -> bool {
    if let Some(digest) = image.strip_prefix("sha256:") {
        return digest.len() == 64
            && digest
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c));
    }
    let Some((name, digest)) = image.split_once("@sha256:") else {
        return false;
    };
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"./_:-".contains(&c))
        && digest.len() == 64
        && digest
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

pub(crate) fn validate_lock(lock: &Value, foundations_only: bool) -> Result<&Map<String, Value>> {
    if lock.get("schema_version") != Some(&json!(1)) {
        bail!("unsupported local image lock schema");
    }
    if lock.get("platform").and_then(Value::as_str) != Some("linux/arm64") {
        bail!("local images must be native linux/arm64");
    }
    let images = lock
        .get("images")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow!("local image lock is incomplete"))?;
    let host = host_profile(lock)?;
    let required = match (host, foundations_only) {
        (true, true) => HOST_FOUNDATION_IMAGES,
        (true, false) => HOST_IMAGES,
        (false, true) => FOUNDATION_IMAGES,
        (false, false) => REQUIRED_IMAGES,
    };
    if required.iter().any(|key| !images.contains_key(*key)) {
        bail!("local image lock is incomplete");
    }
    if images
        .values()
        .any(|image| !image.as_str().is_some_and(valid_image))
    {
        bail!("every local image must be pinned by SHA-256 digest");
    }
    if host {
        if lock["features"]["clickstack"].as_bool().unwrap_or(false) != images.contains_key("mongo")
        {
            bail!("host ClickStack feature and Mongo image must be supplied together");
        }
    } else if images.contains_key("clickstack") != images.contains_key("mongo") {
        bail!("ClickStack and Mongo must be supplied together");
    }
    Ok(images)
}

fn validate_state(scope: &str, state: &Path) -> Result<()> {
    for name in CONFIG_FILES {
        if !state.join("config").join(name).is_file() {
            bail!("missing private configuration file: {name}");
        }
    }
    let bytes = fs::read(state.join("credentials.json"))
        .map_err(|_| anyhow!("cannot read installation credentials"))?;
    let credentials: Value = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow!("invalid installation credentials JSON"))?;
    if credentials.get("scope").and_then(Value::as_str) != Some(scope) {
        bail!("state directory belongs to another scope");
    }
    Ok(())
}

fn select_services(
    template: &Value,
    images: &Map<String, Value>,
    foundations_only: bool,
    host: bool,
    lock: &Value,
) -> Result<Value> {
    let services = template["services"]
        .as_object()
        .ok_or_else(|| anyhow!("Compose template has no services"))?;
    let selected: Map<String, Value> = services
        .iter()
        .filter(|(name, _)| {
            if foundations_only {
                (if host {
                    HOST_FOUNDATION_SERVICES
                } else {
                    FOUNDATION_SERVICES
                })
                .contains(&name.as_str())
            } else {
                (if host {
                    lock["features"]["clickstack"].as_bool().unwrap_or(false)
                } else {
                    images.contains_key("clickstack")
                }) || !["clickstack", "mongo"].contains(&name.as_str())
            }
        })
        .map(|(name, service)| {
            let mut service = service.clone();
            if host && name == "mongo" && lock["features"]["clickstack"] == true {
                // Selection already opted this installation into ClickStack.
                // Compose must start Mongo with an ordinary `up` invocation.
                service.as_object_mut().unwrap().remove("profiles");
            }
            (name.clone(), service)
        })
        .collect();
    let volumes = if foundations_only {
        let used: BTreeSet<&str> = selected
            .values()
            .flat_map(|service| service["volumes"].as_array().into_iter().flatten())
            .filter(|mount| mount["type"] == "volume")
            .filter_map(|mount| mount["source"].as_str())
            .collect();
        used.into_iter()
            .map(|name| (name.to_owned(), json!({})))
            .collect()
    } else {
        template["volumes"]
            .as_object()
            .ok_or_else(|| anyhow!("Compose template has no volumes"))?
            .iter()
            .filter(|(name, _)| images.contains_key("mongo") || name.as_str() != "mongo-data")
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    };
    let mut result = template.clone();
    result["services"] = Value::Object(selected);
    result["volumes"] = Value::Object(volumes);
    Ok(result)
}

struct Expansion<'a> {
    images: &'a Map<String, Value>,
    scope: &'a str,
    state: &'a str,
    base: u16,
    host_paths: Option<&'a HostPaths>,
    native: Option<&'a NativePaths>,
    clickstack: bool,
}
impl Expansion<'_> {
    fn expand(&self, value: &Value) -> Result<Value> {
        match value {
            Value::String(text) => self.string(text).map(Value::String),
            Value::Array(values) => values
                .iter()
                .map(|value| self.expand(value))
                .collect::<Result<Vec<_>>>()
                .map(Value::Array),
            Value::Object(values) => values
                .iter()
                .map(|(key, value)| Ok((key.clone(), self.expand(value)?)))
                .collect::<Result<Map<_, _>>>()
                .map(Value::Object),
            _ => Ok(value.clone()),
        }
    }
    fn string(&self, text: &str) -> Result<String> {
        if let Some(name) = text.strip_prefix("$IMAGE:") {
            return self
                .images
                .get(name)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| anyhow!("missing image required by Compose template"));
        }
        let text = if let Some(paths) = self.host_paths {
            text.replace("$HOST_DOCKER_SOCKET", path_text(&paths.socket)?)
                .replace("$HOST_WORKSPACE_ROOT", path_text(&paths.workspace)?)
        } else {
            text.to_owned()
        };
        let text = if let Some(native) = self.native {
            text.replace("$NATIVE_STATE_ROOT", path_text(&native.state)?)
                .replace("$NATIVE_OBSERVATION_ROOT", path_text(&native.observations)?)
                .replace("$NATIVE_PORT", &native.port.to_string())
        } else {
            text
        };
        let expanded = text
            .replace("$STATE", self.state)
            .replace("$SCOPE", self.scope)
            .replace("$BASE", &self.base.to_string())
            .replace(
                "$CLICKSTACK_ENABLED",
                if self.clickstack { "1" } else { "0" },
            );
        expand_ports(&expanded, self.base)
    }
}

fn expand_ports(text: &str, base: u16) -> Result<String> {
    let mut remainder = text;
    let mut expanded = String::new();
    while let Some(start) = remainder.find("$PORT:") {
        expanded.push_str(&remainder[..start]);
        let after = &remainder[start + 6..];
        let end = after.bytes().take_while(u8::is_ascii_digit).count();
        if end == 0 {
            bail!("invalid port placeholder in Compose template");
        }
        let offset: u16 = after[..end]
            .parse()
            .map_err(|_| anyhow!("invalid port offset in Compose template"))?;
        let port = base
            .checked_add(offset)
            .ok_or_else(|| anyhow!("Compose port is out of range"))?;
        expanded.push_str(&port.to_string());
        remainder = &after[end..];
    }
    expanded.push_str(remainder);
    Ok(expanded)
}

fn fingerprint_services(mut stack: Value, host: bool) -> Result<Value> {
    let services = stack["services"]
        .as_object()
        .ok_or_else(|| anyhow!("Compose template has no services"))?;
    let fingerprinted = services
        .iter()
        .map(|(name, service)| Ok((name.clone(), fingerprint_service(service, host)?)))
        .collect::<Result<Map<_, _>>>()?;
    stack["services"] = Value::Object(fingerprinted);
    Ok(stack)
}

fn fingerprint_service(service: &Value, host: bool) -> Result<Value> {
    let mut files: Vec<&str> = service["volumes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|mount| mount["type"] == "bind")
        .filter(|mount| {
            let target = mount["target"].as_str().unwrap_or("");
            !host
                || (target != "/var/run/docker.sock"
                    && !mount["source"]
                        .as_str()
                        .is_some_and(|source| Path::new(source).is_dir()))
        })
        .filter_map(|mount| mount["source"].as_str())
        .collect();
    if files.is_empty() {
        return Ok(service.clone());
    }
    files.sort_unstable();
    let mut fingerprint = Sha256::new();
    for filename in files {
        let path = Path::new(filename);
        if !path.is_file() {
            bail!("missing bind-mounted private configuration");
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| anyhow!("invalid bind-mounted configuration name"))?;
        let bytes = fs::read(path)
            .map_err(|_| anyhow!("cannot read bind-mounted private configuration"))?;
        fingerprint.update(name.as_bytes());
        fingerprint.update([0]);
        fingerprint.update(bytes);
        fingerprint.update([0]);
    }
    let mut result = service.clone();
    if result.get("labels").is_none() {
        result["labels"] = json!({});
    }
    result["labels"]["sh.horde.config-sha256"] = json!(format!("{:x}", fingerprint.finalize()));
    Ok(result)
}

#[cfg(test)]
mod host_tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn host_workspace_must_be_the_canonical_private_installation_workspace() {
        let state = tempfile::tempdir().unwrap();
        fs::create_dir(state.path().join("workspaces")).unwrap();
        let socket = state.path().join("engine.sock");
        let _listener = UnixListener::bind(&socket).unwrap();
        let lock = json!({"composition_profile":"host-docker", "docker":{
            "socket":socket, "workspace_root":state.path().join("workspaces")}});
        assert!(host_paths(&lock, state.path()).is_ok());
        let other = tempfile::tempdir().unwrap();
        let mut invalid = lock.clone();
        invalid["docker"]["workspace_root"] = json!(other.path());
        assert!(host_paths(&invalid, state.path()).is_err());
        invalid["docker"]["workspace_root"] = json!("workspaces");
        assert!(host_paths(&invalid, state.path()).is_err());
    }

    #[test]
    fn host_profile_rejects_regular_file_as_daemon_socket() {
        let state = tempfile::tempdir().unwrap();
        fs::create_dir(state.path().join("workspaces")).unwrap();
        fs::write(state.path().join("socket"), "not a socket").unwrap();
        let lock = json!({"docker":{"socket":state.path().join("socket"),
            "workspace_root":state.path().join("workspaces")}});
        assert!(host_paths(&lock, state.path()).is_err());
    }

    #[test]
    fn unknown_profile_never_silently_uses_development_socket_access() {
        assert!(!host_profile(&json!({})).unwrap());
        assert!(host_profile(&json!({"composition_profile":"host-docker"})).unwrap());
        assert!(host_profile(&json!({"composition_profile":"production"})).is_err());
    }
    #[test]
    fn host_render_preserves_persistent_scope_and_has_only_aggregate_services() {
        let state = tempfile::tempdir().unwrap();
        fs::create_dir(state.path().join("config")).unwrap();
        fs::create_dir(state.path().join("apps")).unwrap();
        fs::create_dir(state.path().join("workspaces")).unwrap();
        for name in ["native", "observations", "postgres"] {
            fs::create_dir(state.path().join("apps").join(name)).unwrap();
        }
        fs::write(state.path().join("apps/chatgpt-access.json"), "{}").unwrap();
        fs::write(
            state.path().join("credentials.json"),
            r#"{"scope":"local"}"#,
        )
        .unwrap();
        for name in CONFIG_FILES.iter().copied().chain([
            "studio.env",
            "native-agent.env",
            "postgres.env",
            "delivery-admin-token",
        ]) {
            fs::write(state.path().join("config").join(name), "private").unwrap();
        }
        let socket = state.path().join("engine.sock");
        let _listener = UnixListener::bind(&socket).unwrap();
        let images: Map<String, Value> = HOST_IMAGES
            .iter()
            .map(|key| {
                (
                    key.to_string(),
                    json!(format!("image@sha256:{}", "a".repeat(64))),
                )
            })
            .collect();
        let lock = json!({"schema_version":1,"platform":"linux/arm64","composition_profile":"host-docker",
            "docker":{"socket":socket,"workspace_root":state.path().join("workspaces")},"images":images});
        let rendered = render("local", state.path(), &lock, false).unwrap();
        let services = rendered["services"].as_object().unwrap();
        assert_eq!(services.len(), 8);
        assert!(!services.contains_key("sandbox-docker"));
        assert!(!services.contains_key("deploy-docker"));
        assert_eq!(rendered["name"], "hamster-local");
        assert_eq!(
            services["deliver"]["environment"]["DOCKER_HOST"],
            "unix:///var/run/docker.sock"
        );
        assert_eq!(
            services["signals"]["environment"]["SYSTEM_CLICKSTACK_ENABLED"],
            "0"
        );
        assert_eq!(services["studio"]["ports"][0], "127.0.0.1:17410:8080");
        assert_eq!(
            services["discover"]["ports"]
                .as_array()
                .unwrap()
                .last()
                .unwrap(),
            "127.0.0.1:17416:17510"
        );
        let selected_state = state
            .path()
            .canonicalize()
            .unwrap()
            .join("apps/native-owner");
        let selected_observations = state
            .path()
            .canonicalize()
            .unwrap()
            .join("apps/observations-owner");
        fs::create_dir(&selected_state).unwrap();
        fs::create_dir(&selected_observations).unwrap();
        let mut retained = lock.clone();
        retained["application_runtime"] = json!({"native_port":17417,
            "native_state_root":selected_state,"native_observation_root":selected_observations});
        let migrated = render("local", state.path(), &retained, false).unwrap();
        assert_eq!(
            migrated["services"]["discover"]["ports"][2],
            "127.0.0.1:17417:17510"
        );
        assert_eq!(
            migrated["services"]["discover"]["volumes"][2]["source"],
            json!(selected_state)
        );
        assert_eq!(
            migrated["services"]["discover"]["environment"]["SYSTEM_NATIVE_STATE_ROOT"],
            json!(selected_state)
        );
        assert!(state.path().join("apps/native").is_dir());
        retained["application_runtime"]["native_state_root"] =
            json!(state.path().canonicalize().unwrap());
        assert!(render("local", state.path(), &retained, false).is_err());
        retained["application_runtime"]["native_state_root"] = json!(selected_state);
        retained["application_runtime"]["native_port"] = json!(0);
        assert!(render("local", state.path(), &retained, false).is_err());
        let mut enabled = lock;
        enabled["features"] = json!({"clickstack":true});
        enabled["images"]["mongo"] = json!(format!("mongo@sha256:{}", "b".repeat(64)));
        let optional = render("local", state.path(), &enabled, false).unwrap();
        assert!(optional["services"].get("mongo").is_some());
        assert!(optional["services"]["mongo"].get("profiles").is_none());
        assert_eq!(
            optional["services"]["signals"]["environment"]["SYSTEM_CLICKSTACK_ENABLED"],
            "1"
        );
    }
}
