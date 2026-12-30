use super::{Profile, Service, archive, paths};
use anyhow::{Result, ensure};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
};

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
/// Proof that a package matched its checksum in the signed catalog during this start. Only
/// [`compare`] makes one, so a start that has it read nothing from the package before.
pub(crate) struct Compared(String);
/// Compares the package of the service `name` with its checksum and its unpacked files.
pub(crate) fn compare(profile: &Profile, name: &str, state: &Path) -> Result<Compared> {
    let service = profile
        .services
        .get(name)
        .ok_or_else(|| anyhow::anyhow!("native service is not declared"))?;
    let artifact = &profile.artifacts[&service.artifact];
    let root = paths::under(&state.join("artifacts"), &artifact.sha256)?;
    archive::verify(&root, artifact)?;
    Ok(Compared(artifact.sha256.clone()))
}
/// [`command`] in a start that has compared one package already: a program from that package
/// is not compared again, a program from any other package is.
pub(crate) fn command_after(
    profile: &Profile,
    name: &str,
    state: &Path,
    compared: &Compared,
) -> Result<Command> {
    command_checked(
        profile,
        name,
        state,
        &state.join("artifacts"),
        |root, artifact| {
            if artifact.sha256 == compared.0 {
                return Ok(());
            }
            archive::verify(root, artifact)
        },
    )
}
/// The command a service launches with, without verifying its artifact again: only to
/// recognise a process that runs as the service, never to start one.
pub(crate) fn command_unverified(profile: &Profile, name: &str, state: &Path) -> Result<Command> {
    command_checked(
        profile,
        name,
        state,
        &state.join("artifacts"),
        |_, _| Ok(()),
    )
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
    for (key, value) in crate::telemetry::environment(state, name)? {
        environment.insert(key, value.into());
    }
    // A managed Linux host has a host service record and its own systemd update
    // timer. Every other installation is user-owned: Studio polls through the CLI.
    let managed = std::fs::read(state.join("host-service.json")).ok();
    let user_owned = cfg!(target_os = "macos") || managed.is_none();
    let settings_enabled = user_owned
        || managed
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .is_some_and(|config| config["settings_updates_enabled"] == true);
    if name == "studio" && settings_enabled {
        environment.insert(
            "STUDIO_SYSTEM_UPDATE_STATE".to_owned(),
            state.as_os_str().to_owned(),
        );
        if user_owned {
            environment.insert(
                "STUDIO_SYSTEM_UPDATE_CLI".to_owned(),
                program_to_run_next(std::env::current_exe()?).into_os_string(),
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
    if cfg!(target_os = "linux") {
        preload_host_openssl(&mut environment, &host_library_directories());
    }
    // Verified artifacts must stay byte-identical: a Python launcher that wrote
    // `__pycache__` beside itself would make the next start refuse the artifact.
    environment
        .entry("PYTHONDONTWRITEBYTECODE".to_owned())
        .or_insert_with(|| "1".into());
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
/// The path to start this program by later. Installing again replaces the program while it
/// runs, and Linux then names the running file `<path> (deleted)`, which cannot be started.
/// The program now at `<path>` can.
fn program_to_run_next(running: PathBuf) -> PathBuf {
    match running
        .to_str()
        .and_then(|path| path.strip_suffix(" (deleted)"))
    {
        Some(path) if !running.exists() => path.into(),
        _ => running,
    }
}
/// The OpenSSL 3 libraries a Linux artifact can carry in its own library directory.
const OPENSSL: [&str; 2] = ["libcrypto.so.3", "libssl.so.3"];
/// Where Debian, Ubuntu and Fedora-style hosts keep their own shared libraries.
fn host_library_directories() -> Vec<PathBuf> {
    let multiarch = format!("{}-linux-gnu", std::env::consts::ARCH);
    vec![
        Path::new("/usr/lib").join(&multiarch),
        Path::new("/lib").join(multiarch),
        PathBuf::from("/usr/lib64"),
    ]
}
/// Run a service that carries its own OpenSSL 3 on the host's OpenSSL 3 instead.
///
/// glibc loads the host's NSS modules into any process that looks up a user, and initdb
/// cannot run without its user's name. Where users come from a directory (Google OS
/// Login, SSSD), that module links the host's libcurl, and so the host's OpenSSL. The
/// artifact's own copy is already loaded under the same name, `libssl.so.3`. When that
/// copy is older, the module does not load ("version `OPENSSL_3.2.0' not found"), and
/// the user "does not exist". This is what an Ubuntu 24.04 build (OpenSSL 3.0) does on
/// Debian 13 (OpenSSL 3.5). OpenSSL keeps one ABI across 3.x, so the artifact runs on
/// the host's copy. The host's copy also gets the host's security updates.
fn preload_host_openssl(environment: &mut BTreeMap<String, OsString>, host: &[PathBuf]) {
    let bundled = environment.get("LD_LIBRARY_PATH").is_some_and(|path| {
        std::env::split_paths(path)
            .any(|directory| OPENSSL.iter().any(|name| directory.join(name).is_file()))
    });
    if !bundled {
        return;
    }
    let Some(directory) = host
        .iter()
        .find(|directory| OPENSSL.iter().all(|name| directory.join(name).is_file()))
    else {
        return;
    };
    let preload = OPENSSL
        .iter()
        .map(|name| directory.join(name).into_os_string())
        .chain(environment.get("LD_PRELOAD").cloned());
    if let Ok(value) = std::env::join_paths(preload) {
        environment.insert("LD_PRELOAD".to_owned(), value);
    }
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
mod program_tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_program_replaced_while_it_runs_is_started_again_from_its_own_path() -> Result<()> {
        let bin = tempfile::tempdir()?;
        let installed = bin.path().join("system");
        fs::write(&installed, b"the newer program")?;
        let replaced = bin.path().join("system (deleted)");
        assert_eq!(program_to_run_next(replaced.clone()), installed);
        assert_eq!(program_to_run_next(installed.clone()), installed);
        // A program that is really called that keeps its name.
        fs::write(&replaced, b"another program")?;
        assert_eq!(program_to_run_next(replaced.clone()), replaced);
        Ok(())
    }
}

#[cfg(test)]
mod openssl_tests {
    use super::*;
    use std::fs;

    fn library_directory(names: &[&str]) -> Result<tempfile::TempDir> {
        let directory = tempfile::tempdir()?;
        for name in names {
            fs::write(directory.path().join(name), b"")?;
        }
        Ok(directory)
    }

    fn environment(bundled: &Path) -> BTreeMap<String, OsString> {
        BTreeMap::from([("LD_LIBRARY_PATH".to_owned(), bundled.as_os_str().to_owned())])
    }

    #[test]
    fn bundled_openssl_runs_on_the_host_copy() -> Result<()> {
        let bundled = library_directory(&OPENSSL)?;
        let missing = library_directory(&["libssl.so.3"])?;
        let host = library_directory(&OPENSSL)?;
        let mut env = environment(bundled.path());
        env.insert("LD_PRELOAD".to_owned(), "/existing.so".into());
        preload_host_openssl(&mut env, &[missing.path().into(), host.path().into()]);
        let expected = format!(
            "{}:{}:/existing.so",
            host.path().join("libcrypto.so.3").display(),
            host.path().join("libssl.so.3").display()
        );
        assert_eq!(env["LD_PRELOAD"], OsString::from(expected));
        assert_eq!(env["LD_LIBRARY_PATH"], bundled.path().as_os_str());
        Ok(())
    }

    #[test]
    fn a_host_without_openssl_3_keeps_the_bundled_copy() -> Result<()> {
        let bundled = library_directory(&OPENSSL)?;
        let only_ssl = library_directory(&["libssl.so.3"])?;
        let only_crypto = library_directory(&["libcrypto.so.3"])?;
        let absent = bundled.path().join("no-such-host-directory");
        for host in [
            vec![],
            vec![absent.clone()],
            vec![only_ssl.path().into()],
            vec![only_crypto.path().into(), absent],
        ] {
            let mut env = environment(bundled.path());
            env.insert("LD_PRELOAD".to_owned(), "/existing.so".into());
            let before = env.clone();
            preload_host_openssl(&mut env, &host);
            assert_eq!(env, before, "host directories {host:?}");
        }
        Ok(())
    }

    #[test]
    fn host_openssl_is_preloaded_only_for_a_bundled_copy() -> Result<()> {
        let other = library_directory(&["libicuuc.so.74"])?;
        let bundled = library_directory(&OPENSSL)?;
        let host = library_directory(&OPENSSL)?;
        let empty = library_directory(&[])?;
        let mut env = environment(other.path());
        preload_host_openssl(&mut env, &[host.path().into()]);
        assert!(!env.contains_key("LD_PRELOAD"));
        let mut env = environment(bundled.path());
        preload_host_openssl(&mut env, &[empty.path().into()]);
        assert!(!env.contains_key("LD_PRELOAD"));
        let mut env = BTreeMap::new();
        preload_host_openssl(&mut env, &[host.path().into()]);
        assert!(env.is_empty());
        Ok(())
    }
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
