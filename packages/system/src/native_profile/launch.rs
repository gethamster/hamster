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
    if service.role == "agent" {
        environment.insert("ADAM_SANDBOX".to_owned(), "process".into());
    }
    let mut command = if let Some(interpreter) = &service.interpreter {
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
