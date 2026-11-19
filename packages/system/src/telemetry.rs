//! Private producer configuration and metadata-only host lifecycle observations.
use anyhow::{Result, ensure};
use std::{
    collections::BTreeMap,
    io::Read,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    process::Command,
};

const ENDPOINT: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";
const TOKEN_FILE: &str = "SYSTEM_TELEMETRY_TOKEN_FILE";
const INFERENCE_TOKEN_FILE: &str = "SYSTEM_INFERENCE_TELEMETRY_TOKEN_FILE";
const ENVIRONMENT_MAX_BYTES: u64 = 16_384;

pub(crate) fn environment(state: &Path, service: &str) -> Result<BTreeMap<String, String>> {
    let producer = match service {
        "agent" | "chief" | "owner" => "system-agent",
        "gateway" => "openshell",
        "access" => "sandbox-access",
        "preview" => "sandbox-preview",
        other => other,
    };
    ensure!(
        !producer.is_empty()
            && producer
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "invalid telemetry producer"
    );
    let telemetry = state.join("telemetry");
    let mut values =
        read_environment(&telemetry.join(producer).join("environment"))?.unwrap_or_default();
    if matches!(producer, "studio" | "system-agent" | "model-broker")
        && let Some(inference) = read_environment(
            &telemetry
                .join(format!("{producer}-inference"))
                .join("environment"),
        )?
    {
        let endpoint = inference
            .get(ENDPOINT)
            .ok_or_else(|| anyhow::anyhow!("inference telemetry endpoint is missing"))?;
        let token = inference
            .get(TOKEN_FILE)
            .ok_or_else(|| anyhow::anyhow!("inference telemetry credential is missing"))?;
        ensure!(
            values.get(ENDPOINT).is_some_and(|ordinary| {
                ordinary.trim_end_matches('/') == endpoint.trim_end_matches('/')
            }),
            "local telemetry endpoints do not match"
        );
        values.insert(INFERENCE_TOKEN_FILE.into(), token.clone());
    }
    Ok(values)
}

fn read_environment(path: &Path) -> Result<Option<BTreeMap<String, String>>> {
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.permissions().mode() & 0o777 == 0o600
            && metadata.len() <= ENVIRONMENT_MAX_BYTES,
        "telemetry environment must be a private regular file"
    );
    let mut contents = String::new();
    file.take(ENVIRONMENT_MAX_BYTES + 1)
        .read_to_string(&mut contents)?;
    ensure!(
        contents.len() as u64 <= ENVIRONMENT_MAX_BYTES,
        "telemetry environment is too large"
    );
    let mut values = BTreeMap::new();
    for line in contents.lines() {
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("invalid telemetry environment"))?;
        ensure!(
            matches!(
                key,
                ENDPOINT
                    | "OTEL_EXPORTER_OTLP_PROTOCOL"
                    | "OTEL_EXPORTER_OTLP_HEADERS"
                    | "OTEL_SERVICE_NAME"
                    | TOKEN_FILE
            ),
            "unsupported telemetry environment variable"
        );
        ensure!(
            values.insert(key.into(), value.into()).is_none(),
            "duplicate telemetry environment variable"
        );
    }
    Ok(Some(values))
}

pub(crate) fn apply(command: &mut Command, state: &Path, service: &str) -> Result<()> {
    command.envs(environment(state, service)?);
    Ok(())
}
pub(crate) fn event(state: &Path, service: &str, kind: &str, healthy: bool) {
    let Ok(config) = environment(state, "system") else {
        return;
    };
    let (Some(endpoint), Some(header)) = (
        config.get("OTEL_EXPORTER_OTLP_ENDPOINT"),
        config.get("OTEL_EXPORTER_OTLP_HEADERS"),
    ) else {
        return;
    };
    let Ok(url) = url::Url::parse(endpoint) else {
        return;
    };
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return;
    }
    let endpoint = format!("{}/v1/logs", endpoint.trim_end_matches('/'));
    let Some((name, value)) = header.split_once('=') else {
        return;
    };
    if !name.eq_ignore_ascii_case("authorization") {
        return;
    }
    let token = percent_encoding::percent_decode_str(value)
        .decode_utf8_lossy()
        .into_owned();
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .to_string();
    let body = serde_json::json!({"resourceLogs":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":service}}]},"scopeLogs":[{"logRecords":[{"timeUnixNano":timestamp,"severityText":if healthy{"INFO"}else{"ERROR"},"attributes":[{"key":"event.name","value":{"stringValue":kind}},{"key":"health.status","value":{"stringValue":if healthy{"healthy"}else{"failed"}}}]}]}]}]});
    let _ = std::thread::Builder::new()
        .name("system-telemetry".into())
        .spawn(move || {
            if let Ok(client) = reqwest::blocking::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(3))
                .build()
            {
                let _ = client
                    .post(endpoint)
                    .header("authorization", token)
                    .json(&body)
                    .send();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Write};

    fn producer(state: &Path, name: &str, endpoint: &str, token: &str) {
        let dir = state.join("telemetry").join(name);
        fs::create_dir_all(&dir).unwrap();
        let mut environment = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(dir.join("environment"))
            .unwrap();
        writeln!(environment, "{ENDPOINT}={endpoint}\n{TOKEN_FILE}={token}").unwrap();
    }

    #[test]
    fn delivery_uses_the_agents_system_producer() {
        let state = tempfile::tempdir().unwrap();
        let endpoint = "http://127.0.0.1:8123/otlp";
        producer(state.path(), "system-agent", endpoint, "/private/agent");
        producer(
            state.path(),
            "system-agent-delivery",
            endpoint,
            "/private/former-delivery",
        );

        let configured = environment(state.path(), "agent").unwrap();
        assert_eq!(configured[TOKEN_FILE], "/private/agent");
        assert!(!configured.contains_key("SYSTEM_DELIVERY_TELEMETRY_TOKEN_FILE"));
    }

    #[test]
    fn local_inference_credential_is_separate_and_uses_the_same_endpoint() {
        let state = tempfile::tempdir().unwrap();
        let endpoint = "http://127.0.0.1:8123/otlp";
        producer(state.path(), "system-agent", endpoint, "/private/agent");
        let original = environment(state.path(), "chief").unwrap();
        assert_eq!(original[TOKEN_FILE], "/private/agent");
        assert!(!original.contains_key(INFERENCE_TOKEN_FILE));

        producer(
            state.path(),
            "system-agent-inference",
            endpoint,
            "/private/agent-inference",
        );
        let configured = environment(state.path(), "chief").unwrap();
        assert_eq!(configured[TOKEN_FILE], original[TOKEN_FILE]);
        assert_eq!(configured[ENDPOINT], original[ENDPOINT]);
        assert_eq!(configured[INFERENCE_TOKEN_FILE], "/private/agent-inference");

        producer(state.path(), "studio", endpoint, "/private/studio");
        producer(
            state.path(),
            "studio-inference",
            "https://another.example/otlp",
            "/private/studio-inference",
        );
        assert!(environment(state.path(), "studio").is_err());
    }
}
