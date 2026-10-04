//! Render the declarative local installation without reading component state.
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
    let template: Value =
        serde_json::from_str(TEMPLATE).map_err(|_| anyhow!("invalid embedded Compose template"))?;
    let selected = select_services(&template, images, foundations_only)?;
    let context = Expansion {
        images,
        scope,
        base,
        state: path_text(&state)?,
    };
    let mut expanded = context.expand(&selected)?;
    if port_offset != 0 {
        let name = format!("hamster-{scope}-install-{port_offset}");
        expanded["name"] = json!(name);
        expanded["networks"]["setup"]["name"] = json!(format!("{name}-setup-api"));
    }
    fingerprint_services(expanded)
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
    let required = if foundations_only {
        FOUNDATION_IMAGES
    } else {
        REQUIRED_IMAGES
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
    if images.contains_key("clickstack") != images.contains_key("mongo") {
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
) -> Result<Value> {
    let services = template["services"]
        .as_object()
        .ok_or_else(|| anyhow!("Compose template has no services"))?;
    let selected: Map<String, Value> = services
        .iter()
        .filter(|(name, _)| {
            if foundations_only {
                FOUNDATION_SERVICES.contains(&name.as_str())
            } else {
                images.contains_key("clickstack")
                    || !["clickstack", "mongo"].contains(&name.as_str())
            }
        })
        .map(|(name, service)| (name.clone(), service.clone()))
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
            .filter(|(name, _)| images.contains_key("clickstack") || name.as_str() != "mongo-data")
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
        let expanded = text
            .replace("$STATE", self.state)
            .replace("$SCOPE", self.scope)
            .replace("$BASE", &self.base.to_string());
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

fn fingerprint_services(mut stack: Value) -> Result<Value> {
    let services = stack["services"]
        .as_object()
        .ok_or_else(|| anyhow!("Compose template has no services"))?;
    let fingerprinted = services
        .iter()
        .map(|(name, service)| Ok((name.clone(), fingerprint_service(service)?)))
        .collect::<Result<Map<_, _>>>()?;
    stack["services"] = Value::Object(fingerprinted);
    Ok(stack)
}

fn fingerprint_service(service: &Value) -> Result<Value> {
    let mut files: Vec<&str> = service["volumes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|mount| mount["type"] == "bind")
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
