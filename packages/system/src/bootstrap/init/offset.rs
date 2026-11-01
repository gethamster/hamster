//! Bind installation offsets before publishing configuration, without rewriting operators' files.
use super::write_json;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

#[derive(Clone, Copy)]
pub(super) enum Profile {
    Docker,
    Native,
}
impl Profile {
    fn as_str(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Native => "native",
        }
    }
}

const MARKER: &str = "bootstrap-offset.json";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Marker {
    schema_version: u8,
    scope: String,
    port_offset: u16,
    state: Phase,
}
#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Pending,
    Ready,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    schema_version: Option<u8>,
    scope: Option<String>,
    port_offset: Option<u16>,
    profile: Option<String>,
}
pub(super) struct Selection {
    pub port: u16,
    pub pending: bool,
    pub recovering: bool,
}

fn private_json<T: serde::de::DeserializeOwned>(path: &Path, limit: u64) -> Result<Option<T>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("cannot read installation offset identity"),
    };
    let metadata = file.metadata()?;
    // The installation's existing lease fences cooperative configuration writers.
    ensure!(
        metadata.is_file()
            && metadata.permissions().mode() & 0o077 == 0
            && metadata.uid()
                == fs::metadata(path.parent().context("missing state directory")?)?.uid()
            && metadata.len() <= limit,
        "installation offset identity must be a bounded private regular file"
    );
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "installation offset identity is too large"
    );
    Ok(Some(
        serde_json::from_slice(&bytes).context("invalid installation offset identity")?,
    ))
}

fn legacy_offset(
    scope: &str,
    state: &Path,
    installing: bool,
    profile: Profile,
) -> Result<Option<u16>> {
    let Some(receipt) = private_json::<Receipt>(&state.join("installation.json"), 4 * 1024 * 1024)?
    else {
        return Ok(None);
    };
    match receipt.profile.as_deref() {
        Some(value) if value == profile.as_str() => {}
        Some("native" | "cloud") => {
            ensure!(
                !installing,
                "existing installation uses another runtime profile"
            );
            return Ok(None);
        }
        None if matches!(profile, Profile::Docker) => {}
        Some("docker") => anyhow::bail!("existing installation uses another runtime profile"),
        _ => anyhow::bail!("unsupported installation offset receipt profile"),
    }
    ensure!(
        receipt.schema_version == Some(1) && receipt.scope.as_deref() == Some(scope),
        "invalid installation offset receipt or scope"
    );
    // The native lifecycle owner validates older receipts and supplies their derived offset.
    if matches!(profile, Profile::Native) && receipt.port_offset.is_none() {
        return Ok(None);
    }
    let port = receipt
        .port_offset
        .context("invalid installation port offset")?;
    ensure!(port <= 47000, "installation port offset is out of range");
    Ok(Some(port))
}

pub(super) fn select(
    scope: &str,
    state: &Path,
    requested: Option<u16>,
    profile: Profile,
) -> Result<Selection> {
    ensure!(
        requested.is_none_or(|port| port <= 47000),
        "installation port offset is out of range"
    );
    let marker = private_json::<Marker>(&state.join(MARKER), 4096)?;
    if let Some(marker) = &marker {
        ensure!(
            marker.schema_version == 1 && marker.scope == scope && marker.port_offset <= 47000,
            "invalid bootstrap offset identity or scope"
        );
    }
    let legacy = legacy_offset(scope, state, requested.is_some(), profile)?;
    let stored = marker.as_ref().map(|value| value.port_offset);
    ensure!(
        stored.zip(legacy).is_none_or(|(left, right)| left == right),
        "installation and bootstrap offsets disagree"
    );
    let retained = stored.or(legacy);
    ensure!(
        requested
            .zip(retained)
            .is_none_or(|(left, right)| left == right),
        "existing installation scope and port offset must be preserved"
    );
    Ok(Selection {
        port: retained.or(requested).unwrap_or(0),
        recovering: marker
            .as_ref()
            .is_some_and(|value| value.state == Phase::Pending),
        pending: marker
            .as_ref()
            .map_or(requested.is_some() || legacy.is_some(), |value| {
                value.state == Phase::Pending
            }),
    })
}

impl Selection {
    fn publish(&self, scope: &str, state: &Path, phase: Phase) -> Result<()> {
        if self.pending {
            let marker = Marker {
                schema_version: 1,
                scope: scope.into(),
                port_offset: self.port,
                state: phase,
            };
            write_json(&state.join(MARKER), &serde_json::to_value(marker)?, 0o600)?;
        }
        Ok(())
    }
    pub fn begin(&self, scope: &str, state: &Path) -> Result<()> {
        self.publish(scope, state, Phase::Pending)
    }
    pub fn finish(&self, scope: &str, state: &Path) -> Result<()> {
        self.publish(scope, state, Phase::Ready)
    }
}

pub(super) fn reconcile_project(
    project: &mut Value,
    pristine: &Value,
    selected: &Value,
) -> Result<()> {
    let find = |source: &Value| {
        source["projects"]
            .as_array()
            .and_then(|projects| {
                projects
                    .iter()
                    .find(|candidate| candidate["project_id"] == project["project_id"])
            })
            .cloned()
    };
    let Some(default) = find(pristine) else {
        return Ok(());
    };
    let desired = find(selected).context("missing selected project offset template")?;
    for field in ["port", "preview_port", "preview_url"] {
        let current = project.pointer(&format!("/docker_compose/{field}"));
        if current.is_some_and(|value| value == &default["docker_compose"][field]) {
            project["docker_compose"][field] = desired["docker_compose"][field].clone();
        }
    }
    Ok(())
}

/// Apply only to pristine generated templates; never use on retained configuration.
pub(crate) fn text(original: &str, scope: &str, offset: u16) -> Result<String> {
    let base = if scope == "local" { 17400 } else { 17300 };
    let urls = regex::Regex::new(
        r"(?P<host>https?://(?:127\.0\.0\.1|(?:[a-zA-Z0-9-]+\.)?localhost)):(?P<port>[0-9]+)",
    )?;
    let updated = urls.replace_all(original, |captures: &regex::Captures<'_>| {
        let port = captures["port"].parse::<u32>().unwrap_or(0);
        if (base..base + 100).contains(&port) {
            format!("{}:{}", &captures["host"], port + u32::from(offset))
        } else {
            captures[0].to_owned()
        }
    });
    match serde_json::from_str::<Value>(&updated) {
        Ok(value) => Ok(serde_json::to_string_pretty(&json_ports(value, base, offset))? + "\n"),
        Err(_) => Ok(updated.into_owned()),
    }
}

fn json_ports(value: Value, base: u32, offset: u16) -> Value {
    match value {
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| json_ports(item, base, offset))
                .collect(),
        ),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, value)| {
                    let value = if ["port", "preview_port"].contains(&key.as_str()) {
                        value
                            .as_u64()
                            .filter(|port| (u64::from(base)..u64::from(base + 100)).contains(port))
                            .map(|port| json!(port + u64::from(offset)))
                            .unwrap_or(value)
                    } else {
                        json_ports(value, base, offset)
                    };
                    (key, value)
                })
                .collect(),
        ),
        other => other,
    }
}
