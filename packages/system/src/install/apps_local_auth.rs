//! Dedicated identity contract shared by standalone, Foundry and hosted native installs.
//! Zitadel owns credentials; this module never creates a competing password store.
use super::*;
use std::os::unix::fs::MetadataExt;

pub(crate) const KEYS: &[&str] = &[
    "STUDIO_ZITADEL_API_URL",
    "STUDIO_OIDC_ISSUER",
    "STUDIO_ZITADEL_SERVICE_KEY_FILE",
    "STUDIO_ZITADEL_SERVICE_TOKEN_FILE",
    "STUDIO_OIDC_CLIENT_ID",
    "STUDIO_ZITADEL_ORG_ID",
    "STUDIO_ZITADEL_PROJECT_ID",
    "STUDIO_IDENTITY_MODE",
    "STUDIO_IDENTITY_SETUP_TOKEN_FILE",
    "STUDIO_IDENTITY_ROLE_SYNC",
    "SYSTEM_SERVICE_AUDIENCE",
    "SYSTEM_SERVICE_IDENTITY_FILE",
    "SYSTEM_STUDIO_IDENTITY_FILE",
    "SYSTEM_RUNTIME_IDENTITY_FILE",
    "SYSTEM_OWNER_IDENTITY_FILE",
    "SYSTEM_POLICY_IDENTITY_FILE",
    "SYSTEM_AGENT_SERVICE_SUBJECT",
    "SYSTEM_OWNER_SUBJECT",
    "SYSTEM_TOKEN_EXCHANGE_CLIENT_ID",
    "SYSTEM_TOKEN_EXCHANGE_CLIENT_SECRET_FILE",
];

pub(super) fn enabled(
    _scope: &str,
    _values: &Environment,
    _origin: &str,
    _bind: &str,
) -> Result<bool> {
    // Kept as an installation call-site compatibility helper. Identity is mandatory in every mode.
    Ok(true)
}

fn origin(text: &str) -> Result<()> {
    let url = url::Url::parse(text)?;
    let local = match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    ensure!(
        url.scheme() == "https" || (url.scheme() == "http" && local),
        "identity URLs require HTTPS outside loopback"
    );
    ensure!(
        url.origin().ascii_serialization() == text
            && url.username().is_empty()
            && url.password().is_none(),
        "identity URLs must be canonical origins without user information"
    );
    Ok(())
}

pub(crate) fn container_api_url(original: &str) -> Result<String> {
    origin(original)?;
    let url = url::Url::parse(original)?;
    if url.scheme() == "http" {
        // Only the already-validated host-loopback API is translated. The
        // provider's public issuer and browser endpoints keep their identity.
        Ok("http://identity.system.svc.cluster.local:8080".into())
    } else {
        Ok(original.into())
    }
}

pub(crate) fn configure(
    _scope: &str,
    _state: &Path,
    values: &Environment,
    _origin: &str,
    _bind: &str,
) -> Result<Environment> {
    if let Some(path) = values.get("SYSTEM_IDENTITY_CONFIG_FILE") {
        ensure!(
            Path::new(path) == _state.join("config/studio-identity/backend.json"),
            "pending native identity configuration must belong to this installation"
        );
        return Ok(Environment::from([(
            "SYSTEM_IDENTITY_CONFIG_FILE".into(),
            path.clone(),
        )]));
    }
    let mut output = Environment::new();
    for key in KEYS {
        if let Some(value) = values.get(*key) {
            ensure!(
                !value.trim().is_empty() && !value.chars().any(char::is_control),
                "{key} must be nonempty and contain no control characters"
            );
            output.insert((*key).into(), value.clone());
        }
    }
    for key in [
        "STUDIO_ZITADEL_API_URL",
        "STUDIO_OIDC_ISSUER",
        "STUDIO_OIDC_CLIENT_ID",
        "STUDIO_ZITADEL_ORG_ID",
        "STUDIO_IDENTITY_MODE",
    ] {
        ensure!(
            output.contains_key(key),
            "dedicated Zitadel is required: provision the installation identity and configure {key}; see apps/studio/deploy/identity/README.md"
        );
    }
    origin(&output["STUDIO_ZITADEL_API_URL"])?;
    origin(&output["STUDIO_OIDC_ISSUER"])?;
    ensure!(
        matches!(output["STUDIO_IDENTITY_MODE"].as_str(), "local" | "hosted"),
        "invalid identity mode"
    );
    let key = output.contains_key("STUDIO_ZITADEL_SERVICE_KEY_FILE");
    let token = output.contains_key("STUDIO_ZITADEL_SERVICE_TOKEN_FILE");
    ensure!(
        key != token,
        "configure exactly one private Zitadel service key or token file"
    );
    if let Some(value) = output.get("STUDIO_IDENTITY_ROLE_SYNC") {
        ensure!(
            matches!(value.as_str(), "true" | "false" | "1" | "0"),
            "invalid identity role synchronization flag"
        );
        ensure!(
            !matches!(value.as_str(), "true" | "1")
                || output.contains_key("STUDIO_ZITADEL_PROJECT_ID"),
            "identity role synchronization requires the installation's exact Zitadel project"
        );
    }
    if let Some(value) = output.get_mut("STUDIO_IDENTITY_ROLE_SYNC") {
        *value = if matches!(value.as_str(), "true" | "1") {
            "true"
        } else {
            "false"
        }
        .into();
    }
    for key in [
        "STUDIO_ZITADEL_SERVICE_KEY_FILE",
        "STUDIO_ZITADEL_SERVICE_TOKEN_FILE",
        "STUDIO_IDENTITY_SETUP_TOKEN_FILE",
        "SYSTEM_SERVICE_IDENTITY_FILE",
        "SYSTEM_STUDIO_IDENTITY_FILE",
        "SYSTEM_RUNTIME_IDENTITY_FILE",
        "SYSTEM_OWNER_IDENTITY_FILE",
        "SYSTEM_POLICY_IDENTITY_FILE",
        "SYSTEM_TOKEN_EXCHANGE_CLIENT_SECRET_FILE",
    ] {
        if let Some(path) = output.get(key) {
            validate_private(Path::new(path))?;
        }
    }
    Ok(output)
}

pub(super) fn google_environment(
    values: &mut Environment,
    _local_enabled: bool,
) -> Result<Environment> {
    // Preserve explicit federation configuration during upgrade; native Google credentials are never required.
    Ok(values
        .iter()
        .filter(|(key, _)| {
            matches!(
                key.as_str(),
                "FOUNDRY_GOOGLE_CLIENT_ID"
                    | "FOUNDRY_GOOGLE_CLIENT_SECRET"
                    | "FOUNDRY_BOOTSTRAP_SUBJECT"
            )
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect())
}

fn validate_private(path: &Path) -> Result<fs::Metadata> {
    ensure!(
        path.is_absolute(),
        "identity credential path must be absolute"
    );
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && metadata.permissions().mode() & 0o077 == 0
            && (1..=65536).contains(&metadata.len()),
        "identity credential must be a bounded private regular file"
    );
    Ok(metadata)
}

pub(crate) fn mount_metadata(
    scope: &str,
    environment: &Environment,
    origin: &str,
) -> Result<Option<Value>> {
    let mut checked = configure(scope, Path::new("/"), environment, origin, "")?;
    if let Some(api) = checked.get("STUDIO_ZITADEL_API_URL") {
        checked.insert("STUDIO_ZITADEL_API_URL".into(), container_api_url(api)?);
    }
    let mut files = Vec::new();
    let mut owner = None;
    for (key, target) in [
        (
            "STUDIO_ZITADEL_SERVICE_KEY_FILE",
            "/run/studio-identity/service-key.json",
        ),
        (
            "STUDIO_ZITADEL_SERVICE_TOKEN_FILE",
            "/run/studio-identity/service-token",
        ),
        (
            "STUDIO_IDENTITY_SETUP_TOKEN_FILE",
            "/run/studio-identity/setup-token",
        ),
    ] {
        if let Some(path) = checked.get(key) {
            let metadata = validate_private(Path::new(path))?;
            ensure!(
                metadata.uid() != 0,
                "Studio identity container requires a non-root credential owner"
            );
            let selected = (metadata.uid(), metadata.gid());
            ensure!(
                owner.is_none_or(|owner| owner == selected),
                "identity files must share one container owner"
            );
            owner = Some(selected);
            files.push(json!({"key":key,"file":Path::new(path).canonicalize()?,"target":target}));
        }
    }
    let (uid, gid) = owner.context("identity service credential missing")?;
    Ok(Some(
        json!({"files":files,"uid":uid,"gid":gid,"environment":checked}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_mode_requires_dedicated_identity_and_preserves_missing_state() {
        let temp = tempfile::tempdir().unwrap();
        for scope in ["local", "foundry", "tenant", "production"] {
            assert!(
                configure(
                    scope,
                    temp.path(),
                    &Environment::new(),
                    "http://localhost:17410",
                    "127.0.0.1:17410"
                )
                .is_err()
            );
        }
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    }
    #[test]
    fn rejects_public_http_and_noncanonical_identity_origins() {
        for value in [
            "http://identity.example",
            "https://identity.example/",
            "https://user:pass@identity.example",
            "https://identity.example?x=1",
        ] {
            assert!(origin(value).is_err());
        }
        for value in [
            "http://localhost:17881",
            "http://[::1]:17881",
            "https://identity.example",
        ] {
            assert!(origin(value).is_ok());
        }
    }

    #[test]
    fn container_api_translation_keeps_public_https_and_rejects_untrusted_http() {
        for original in [
            "http://localhost:17881",
            "http://127.0.0.1:17881",
            "http://[::1]:17881",
        ] {
            assert_eq!(
                container_api_url(original).unwrap(),
                "http://identity.system.svc.cluster.local:8080"
            );
        }
        assert_eq!(
            container_api_url("https://identity.example").unwrap(),
            "https://identity.example"
        );
        for invalid in [
            "http://identity.example",
            "http://identity.system.svc.cluster.local:8080",
            "http://localhost:17881/path",
            "https://user:secret@identity.example",
        ] {
            assert!(container_api_url(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn final_identity_mount_metadata_uses_private_api_but_keeps_public_issuer() {
        use std::os::unix::fs::PermissionsExt;
        let state = tempfile::tempdir().unwrap();
        let token = state.path().join("service-token");
        fs::write(&token, b"test-only-service-token").unwrap();
        fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
        let values = Environment::from([
            (
                "STUDIO_ZITADEL_API_URL".into(),
                "http://127.0.0.1:17881".into(),
            ),
            ("STUDIO_OIDC_ISSUER".into(), "http://localhost:17881".into()),
            (
                "STUDIO_ZITADEL_SERVICE_TOKEN_FILE".into(),
                token.to_string_lossy().into_owned(),
            ),
            ("STUDIO_OIDC_CLIENT_ID".into(), "test-client".into()),
            ("STUDIO_ZITADEL_ORG_ID".into(), "test-org".into()),
            ("STUDIO_IDENTITY_MODE".into(), "local".into()),
        ]);
        let metadata = mount_metadata("local", &values, "http://localhost:17410")
            .unwrap()
            .unwrap();
        assert_eq!(
            metadata["environment"]["STUDIO_ZITADEL_API_URL"],
            "http://identity.system.svc.cluster.local:8080"
        );
        assert_eq!(
            metadata["environment"]["STUDIO_OIDC_ISSUER"],
            values["STUDIO_OIDC_ISSUER"]
        );
        assert_eq!(values["STUDIO_ZITADEL_API_URL"], "http://127.0.0.1:17881");
    }
}
