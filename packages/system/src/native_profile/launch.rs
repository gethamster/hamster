use super::{Profile, Service, archive, paths};
use anyhow::{Result, ensure};
use std::{collections::BTreeMap, path::Path, process::Command};

fn expand(value: &str, artifact: &Path, state: &Path, service: &Service) -> Result<String> {
    let mut result = String::new();
    let mut remaining = value;
    let tokens = regex::Regex::new(r"\{(?:artifact|state|port:[a-z0-9_-]+)\}")?;
    while let Some(token) = tokens.find(remaining) {
        let start = token.start();
        let end = token.end() - 1;
        result.push_str(&remaining[..start]);
        let key = &remaining[start + 1..end];
        let replacement = match key {
            "artifact" => artifact.to_string_lossy().into_owned(),
            "state" => state.to_string_lossy().into_owned(),
            _ => key
                .strip_prefix("port:")
                .and_then(|name| service.ports.get(name))
                .map(u16::to_string)
                .ok_or_else(|| anyhow::anyhow!("unknown native launch substitution"))?,
        };
        result.push_str(&replacement);
        remaining = &remaining[end + 1..];
    }
    result.push_str(remaining);
    Ok(result)
}
pub(crate) fn command(profile: &Profile, name: &str, state: &Path) -> Result<Command> {
    command_with_artifacts(profile, name, state, &state.join("artifacts"))
}
pub(crate) fn command_with_artifacts(
    profile: &Profile,
    name: &str,
    state: &Path,
    artifacts: &Path,
) -> Result<Command> {
    command_checked(profile, name, state, artifacts, archive::verify)
}
fn command_checked(
    profile: &Profile,
    name: &str,
    state: &Path,
    artifacts: &Path,
    verify: impl FnOnce(&Path, &super::Artifact) -> Result<()>,
) -> Result<Command> {
    let service = profile
        .services
        .get(name)
        .ok_or_else(|| anyhow::anyhow!("native service is not declared"))?;
    let artifact = &profile.artifacts[&service.artifact];
    let root = paths::under(artifacts, &artifact.sha256)?;
    verify(&root, artifact)?;
    let executable = paths::under(&root, &service.executable)?;
    ensure!(executable.is_file(), "native service executable is missing");
    for directory in &service.state_directories {
        paths::private_directory(&paths::under(state, directory)?)?;
    }
    let home = paths::under(state, &format!("home/{name}"))?;
    paths::private_directory(&home)?;
    let mut environment = BTreeMap::from([("HOME".to_owned(), home.into_os_string())]);
    for name in ["PATH", "TMPDIR"]
        .into_iter()
        .chain(service.inherit_environment.iter().map(String::as_str))
    {
        if let Some(value) = std::env::var_os(name) {
            environment.insert(name.to_owned(), value);
        }
    }
    for (name, value) in &service.environment {
        environment.insert(name.clone(), expand(value, &root, state, service)?.into());
    }
    // Producer files are provisioned by the pinned Signals bundle. Only the
    // telemetry variables are admitted; the file is data, never a shell script.
    let producer = if name == "agent" {
        "system-agent"
    } else {
        name
    };
    let telemetry = state.join("telemetry").join(producer).join("environment");
    if telemetry.exists() {
        use std::os::unix::fs::PermissionsExt;
        let metadata = std::fs::symlink_metadata(&telemetry)?;
        ensure!(
            metadata.is_file()
                && metadata.permissions().mode() & 0o777 == 0o600
                && metadata.len() <= 16384,
            "telemetry environment must be a private regular file"
        );
        for line in std::fs::read_to_string(&telemetry)?.lines() {
            let (key, value) = line
                .split_once('=')
                .ok_or_else(|| anyhow::anyhow!("invalid telemetry environment"))?;
            ensure!(
                matches!(
                    key,
                    "OTEL_EXPORTER_OTLP_ENDPOINT"
                        | "OTEL_EXPORTER_OTLP_PROTOCOL"
                        | "OTEL_EXPORTER_OTLP_HEADERS"
                        | "OTEL_SERVICE_NAME"
                        | "SYSTEM_TELEMETRY_TOKEN_FILE"
                ),
                "unsupported telemetry environment variable"
            );
            environment.insert(key.to_owned(), value.into());
        }
    }
    let settings_enabled = cfg!(target_os = "macos")
        || std::fs::read(state.join("host-service.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .is_some_and(|config| config["settings_updates_enabled"] == true);
    if name == "studio" && settings_enabled {
        environment.insert(
            "STUDIO_SYSTEM_UPDATE_STATE".to_owned(),
            state.as_os_str().to_owned(),
        );
        if cfg!(target_os = "macos") {
            environment.insert(
                "STUDIO_SYSTEM_UPDATE_CLI".to_owned(),
                std::env::current_exe()?.into_os_string(),
            );
            let baseline = state.join("installation.json");
            if let Ok(bytes) = std::fs::read(baseline) {
                let config: serde_json::Value = serde_json::from_slice(&bytes)?;
                if let Some(scope) = config["scope"].as_str() {
                    environment.insert("STUDIO_SYSTEM_UPDATE_SCOPE".to_owned(), scope.into());
                }
            }
        }
    }
    if service.role == "agent" {
        let backend = service.agent_backend()?;
        environment.insert("ADAM_SANDBOX".to_owned(), backend.into());
        environment.insert("SYSTEM_AGENT_SANDBOX_BACKEND".to_owned(), backend.into());
    }
    let mut command = if service
        .environment
        .contains_key("SYSTEM_IDENTITY_CONFIG_FILE")
    {
        ensure!(
            service.role == "studio" || name == "studio",
            "late identity configuration is restricted to Studio"
        );
        let mut command = Command::new("python3");
        command.args([
            "-I",
            "-c",
            include_str!("../../../../apps/studio/deploy/identity/launch-studio.py"),
        ]);
        command.arg(&executable);
        command
    } else if let Some(interpreter) = &service.interpreter {
        let mut command = Command::new(interpreter);
        command.arg(&executable);
        command
    } else {
        Command::new(&executable)
    };
    for argument in &service.arguments {
        command.arg(expand(argument, &root, state, service)?);
    }
    command.env_clear().envs(environment).current_dir(state);
    Ok(command)
}
pub(crate) fn command_for_host(
    profile: &Profile,
    name: &str,
    state: &Path,
    artifacts: &Path,
) -> Result<Command> {
    let service = profile
        .services
        .get(name)
        .ok_or_else(|| anyhow::anyhow!("native service is not declared"))?;
    command_checked(profile, name, state, artifacts, |root, artifact| {
        archive::verify_host(root, artifact)?;
        archive::verify_host_executable(root, artifact, &service.executable)
    })
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn native_studio_launch_loads_private_identity_and_preserves_original_arguments() -> Result<()>
    {
        let temp = tempfile::tempdir()?;
        let state = temp.path().canonicalize()?;
        let root = state.join("artifacts").join("a".repeat(64));
        fs::create_dir_all(root.join("bin"))?;
        let binary = root.join("bin/studio");
        fs::write(
            &binary,
            "#!/bin/sh\nprintf '%s' \"$STUDIO_OIDC_CLIENT_ID:$1:$EXISTING_SETTING\"\n",
        )?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
        let config = state.join("identity.json");
        fs::write(
            &config,
            serde_json::to_vec(
                &serde_json::json!({"STUDIO_ZITADEL_API_URL":"http://127.0.0.1:18883","STUDIO_OIDC_ISSUER":"http://localhost:18883","STUDIO_OIDC_CLIENT_ID":"fixture-client","STUDIO_ZITADEL_ORG_ID":"fixture-org","STUDIO_IDENTITY_MODE":"local","STUDIO_ZITADEL_SERVICE_KEY_FILE":"/synthetic/fixture/key"}),
            )?,
        )?;
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600))?;
        let profile: Profile = serde_json::from_value(
            serde_json::json!({"schemaVersion":1,"name":"identity-fixture","artifacts":{"studio":{"archive":"studio.tar.gz","sha256":"a".repeat(64),"bytes":1,"sourceCommit":"b".repeat(40),"platform":{"os":"darwin","architecture":"arm64"}}},"services":{"studio":{"artifact":"studio","role":"service","executable":"bin/studio","arguments":["--original"],"environment":{"SYSTEM_IDENTITY_CONFIG_FILE":config,"EXISTING_SETTING":"retained"},"ports":{},"stateDirectories":[],"inheritEnvironment":[]}}}),
        )?;
        let output = command_checked(
            &profile,
            "studio",
            &state,
            &state.join("artifacts"),
            |_, _| Ok(()),
        )?
        .output()?;
        ensure!(
            output.status.success(),
            "identity launch failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"fixture-client:--original:retained");
        fs::set_permissions(&config, fs::Permissions::from_mode(0o644))?;
        let rejected = command_checked(
            &profile,
            "studio",
            &state,
            &state.join("artifacts"),
            |_, _| Ok(()),
        )?
        .output()?;
        assert!(!rejected.status.success());
        Ok(())
    }
}
