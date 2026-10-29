//! Local-only enrollment capability provisioning for standalone Studio.
use super::*;
use std::{io::Read, os::unix::fs::MetadataExt};

pub(super) fn enabled(scope: &str, values: &Environment, origin: &str, bind: &str) -> Result<bool> {
    let selected = match values.get("FOUNDRY_LOCAL_AUTH").map(String::as_str) {
        None | Some("") => None,
        Some("true" | "1") => Some(true),
        Some("false" | "0") => Some(false),
        Some(_) => anyhow::bail!("FOUNDRY_LOCAL_AUTH must be true or false"),
    };
    if selected == Some(false) {
        return Ok(false);
    }
    let eligible = scope == "local"
        && values
            .get("FOUNDRY_FEDERATION_MODE")
            .is_none_or(|mode| mode.is_empty() || mode == "off")
        && loopback(origin, bind);
    ensure!(
        selected != Some(true) || eligible,
        "local authentication requires an independent loopback installation"
    );
    Ok(eligible)
}

fn loopback(origin: &str, bind: &str) -> bool {
    let Ok(url) = url::Url::parse(origin) else {
        return false;
    };
    let local_host = match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.origin().ascii_serialization() == origin
        && local_host
        && bind
            .parse::<SocketAddr>()
            .is_ok_and(|address| address.ip().is_loopback())
}

pub(crate) fn configure(
    scope: &str,
    state: &Path,
    values: &Environment,
    origin: &str,
    bind: &str,
) -> Result<Environment> {
    if !enabled(scope, values, origin, bind)? {
        return Ok(Environment::new());
    }
    let path = if let Some(path) = values.get("FOUNDRY_LOCAL_SETUP_TOKEN_FILE") {
        let path = PathBuf::from(path);
        ensure!(
            path.is_absolute(),
            "local setup capability path must be absolute"
        );
        path
    } else {
        let state = state.canonicalize()?;
        let directory = state.join("config");
        crate::native_profile::paths::private_directory(&directory)?;
        let path = crate::native_profile::paths::under(&state, "config/studio-local-setup-token")?;
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
        {
            Ok(mut file) => {
                writeln!(file, "{}", super::secret())?;
                file.sync_all()?;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        path
    };
    validate_capability(&path)?;
    Ok(Environment::from([
        ("FOUNDRY_LOCAL_AUTH".into(), "true".into()),
        (
            "FOUNDRY_LOCAL_SETUP_TOKEN_FILE".into(),
            path.display().to_string(),
        ),
    ]))
}

pub(super) fn google_environment(
    values: &mut Environment,
    local_enabled: bool,
) -> Result<Environment> {
    let fields = [
        ("FOUNDRY_GOOGLE_CLIENT_ID", "Google OAuth client ID", false),
        (
            "FOUNDRY_GOOGLE_CLIENT_SECRET",
            "Google OAuth client secret",
            true,
        ),
        (
            "FOUNDRY_BOOTSTRAP_SUBJECT",
            "Workspace administrator Google subject ID",
            false,
        ),
    ];
    if !local_enabled {
        return fields
            .into_iter()
            .map(|(key, label, secret)| {
                Ok((key.into(), super::required(values, key, label, secret)?))
            })
            .collect();
    }
    let id = values.get(fields[0].0);
    let secret = values.get(fields[1].0);
    ensure!(
        id.is_some() == secret.is_some(),
        "optional Google credentials must be configured together"
    );
    ensure!(
        id.is_some() || !values.contains_key(fields[2].0),
        "Google bootstrap subject requires its configured provider"
    );
    fields
        .into_iter()
        .filter_map(|(key, _, _)| values.get(key).map(|value| (key, value)))
        .map(|(key, value)| {
            ensure!(
                !value.trim().is_empty() && !value.chars().any(char::is_control),
                "{key} must be nonempty and contain no control characters"
            );
            Ok((key.into(), value.clone()))
        })
        .collect()
}

pub(crate) fn mount_metadata(
    scope: &str,
    environment: &Environment,
    origin: &str,
) -> Result<Option<Value>> {
    if !environment
        .get("FOUNDRY_LOCAL_AUTH")
        .is_some_and(|value| matches!(value.as_str(), "true" | "1"))
    {
        return Ok(None);
    }
    ensure!(
        enabled(
            scope,
            environment,
            origin,
            environment
                .get("FOUNDRY_BIND")
                .context("Studio listener missing")?
        )?,
        "invalid local Studio configuration"
    );
    let path = Path::new(
        environment
            .get("FOUNDRY_LOCAL_SETUP_TOKEN_FILE")
            .context("local setup capability path missing")?,
    );
    ensure!(
        !fs::symlink_metadata(path)?.file_type().is_symlink(),
        "local setup capability cannot be a symlink"
    );
    let path = path.canonicalize()?;
    validate_capability(&path)?;
    let metadata = fs::metadata(&path)?;
    ensure!(
        metadata.uid() != 0,
        "local Studio container requires a non-root setup capability owner"
    );
    Ok(Some(
        json!({"file":path,"uid":metadata.uid(),"gid":metadata.gid(),"origin":origin}),
    ))
}

pub(crate) fn validate_capability(path: &Path) -> Result<()> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && metadata.permissions().mode() & 0o077 == 0
            && metadata.len() <= 256,
        "local setup capability must be a bounded private regular file"
    );
    let mut content = String::new();
    file.take(257).read_to_string(&mut content)?;
    let token = content.trim();
    ensure!(
        (32..=128).contains(&token.len())
            && token
                .bytes()
                .all(|value| value.is_ascii_alphanumeric() || matches!(value, b'-' | b'_')),
        "local setup capability must contain a valid random token"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_only_explicit_local_loopback_installations_to_local_auth() -> Result<()> {
        let values = Environment::new();
        assert!(enabled(
            "local",
            &values,
            "http://localhost:18410",
            "127.0.0.1:18410"
        )?);
        assert!(enabled(
            "local",
            &values,
            "https://[::1]:18410",
            "[::1]:18410"
        )?);
        for (scope, origin, bind) in [
            ("foundry", "http://localhost:18410", "127.0.0.1:18410"),
            ("local", "https://studio.example", "127.0.0.1:18410"),
            ("local", "http://localhost:18410", "0.0.0.0:18410"),
        ] {
            assert!(!enabled(scope, &values, origin, bind)?);
        }
        Ok(())
    }

    #[test]
    fn honors_disabled_auth_and_rejects_explicit_remote_enablement() -> Result<()> {
        let disabled = Environment::from([("FOUNDRY_LOCAL_AUTH".into(), "false".into())]);
        assert!(!enabled(
            "local",
            &disabled,
            "http://localhost:18410",
            "127.0.0.1:18410"
        )?);
        let requested = Environment::from([("FOUNDRY_LOCAL_AUTH".into(), "true".into())]);
        assert!(
            enabled(
                "foundry",
                &requested,
                "http://localhost:18410",
                "127.0.0.1:18410"
            )
            .is_err()
        );
        assert!(
            enabled(
                "local",
                &requested,
                "https://studio.example",
                "127.0.0.1:18410"
            )
            .is_err()
        );
        let federation = Environment::from([("FOUNDRY_FEDERATION_MODE".into(), "tenant".into())]);
        assert!(!enabled(
            "local",
            &federation,
            "http://localhost:18410",
            "127.0.0.1:18410"
        )?);
        Ok(())
    }

    #[test]
    fn generates_and_retains_a_private_setup_capability_without_human_enrollment() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let env = configure(
            "local",
            &root,
            &Environment::new(),
            "http://localhost:18410",
            "127.0.0.1:18410",
        )?;
        assert_eq!(
            env.get("FOUNDRY_LOCAL_AUTH").map(String::as_str),
            Some("true")
        );
        let path = Path::new(
            env.get("FOUNDRY_LOCAL_SETUP_TOKEN_FILE")
                .expect("setup file path"),
        );
        let contents = fs::read(path)?;
        assert!(contents.len() >= 32);
        assert_eq!(fs::metadata(path)?.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            configure(
                "local",
                &root,
                &Environment::new(),
                "http://localhost:18410",
                "127.0.0.1:18410"
            )?,
            env
        );
        assert_eq!(fs::read(path)?, contents);
        assert_eq!(env.len(), 2);
        Ok(())
    }

    #[test]
    fn rejects_capabilities_outside_backend_bounds_and_alphabet() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("setup-token");
        for content in [
            "a".repeat(129),
            format!("{}:", "a".repeat(32)),
            format!("{} b", "a".repeat(32)),
            "a".repeat(257),
        ] {
            fs::write(&path, &content)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
            assert!(validate_capability(&path).is_err());
            assert_eq!(fs::read_to_string(&path)?, content);
        }
        for content in ["a".repeat(32), format!("{}-_", "a".repeat(126))] {
            fs::write(&path, content)?;
            assert!(validate_capability(&path).is_ok());
        }
        Ok(())
    }

    #[test]
    fn rejects_unsafe_retained_capabilities_without_replacing_them() -> Result<()> {
        for permission in [0o644, 0o660] {
            let temp = tempfile::tempdir()?;
            let root = temp.path().canonicalize()?;
            fs::create_dir(root.join("config"))?;
            let path = root.join("config/studio-local-setup-token");
            fs::write(&path, "a".repeat(64))?;
            fs::set_permissions(&path, fs::Permissions::from_mode(permission))?;
            assert!(
                configure(
                    "local",
                    &root,
                    &Environment::new(),
                    "http://localhost:18410",
                    "127.0.0.1:18410"
                )
                .is_err()
            );
            assert_eq!(fs::read_to_string(path)?, "a".repeat(64));
        }
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        fs::create_dir(root.join("config"))?;
        let target = root.join("target");
        fs::write(&target, "a".repeat(64))?;
        std::os::unix::fs::symlink(&target, root.join("config/studio-local-setup-token"))?;
        assert!(
            configure(
                "local",
                &root,
                &Environment::new(),
                "http://localhost:18410",
                "127.0.0.1:18410"
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(target)?, "a".repeat(64));
        Ok(())
    }
}
