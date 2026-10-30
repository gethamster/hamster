//! Project an explicitly configured human OIDC client only into its owning RustFS service.
use super::*;
use std::os::unix::fs::MetadataExt;

pub(crate) const INPUT: &str = "SYSTEM_RUSTFS_OIDC_CONFIG_FILE";
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    issuer: String,
    project_id: String,
    client_id: String,
    client_secret_file: PathBuf,
    public_origin: String,
}
fn private_contents(path: &Path, maximum: u64) -> Result<String> {
    use std::io::Read;
    ensure!(
        path.is_absolute(),
        "service identity paths must be absolute"
    );
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    // SAFETY: geteuid takes no pointers and only reads the process identity.
    let owner = unsafe { libc::geteuid() };
    ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && metadata.uid() == owner
            && metadata.permissions().mode() & 0o077 == 0
            && (1..=maximum).contains(&metadata.len()),
        "service identity configuration must be a bounded private regular file owned by this operator"
    );
    let mut text = String::new();
    file.take(maximum + 1).read_to_string(&mut text)?;
    Ok(text)
}
fn origin(text: &str) -> Result<()> {
    ensure!(text.len() <= 2048, "service identity origin exceeds bounds");
    let value = url::Url::parse(text)?;
    let loopback = match value.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    ensure!(
        (value.scheme() == "https" || (value.scheme() == "http" && loopback))
            && value.origin().ascii_serialization() == text
            && value.username().is_empty()
            && value.password().is_none(),
        "service identity requires canonical HTTPS origins or HTTP loopback"
    );
    Ok(())
}
pub(crate) fn selected(values: &Environment) -> Result<Option<PathBuf>> {
    values
        .get(INPUT)
        .map(|value| {
            let path = PathBuf::from(value);
            environment(&path)?;
            Ok(path)
        })
        .transpose()
}
pub(crate) fn environment(path: &Path) -> Result<Environment> {
    let binding: Binding = serde_json::from_str(&private_contents(path, 65536)?)?;
    origin(&binding.issuer)?;
    origin(&binding.public_origin)?;
    for value in [&binding.project_id, &binding.client_id] {
        ensure!(
            !value.is_empty()
                && value.len() <= 512
                && value.bytes().all(|byte| byte.is_ascii_graphic()),
            "invalid service identity project or client identifier"
        );
    }
    let secret = private_contents(&binding.client_secret_file, 4096)?
        .trim()
        .to_owned();
    ensure!(
        !secret.is_empty() && secret.bytes().all(|byte| byte.is_ascii_graphic()),
        "invalid private service identity client secret"
    );
    Ok(Environment::from([
        ("RUSTFS_IDENTITY_OPENID_ENABLE".into(), "on".into()),
        (
            "RUSTFS_IDENTITY_OPENID_CONFIG_URL".into(),
            binding.issuer.clone(),
        ),
        ("RUSTFS_IDENTITY_OPENID_CLIENT_ID".into(), binding.client_id),
        ("RUSTFS_IDENTITY_OPENID_CLIENT_SECRET".into(), secret),
        (
            "RUSTFS_IDENTITY_OPENID_OTHER_AUDIENCES".into(),
            binding.project_id,
        ),
        (
            "RUSTFS_IDENTITY_OPENID_SCOPES".into(),
            "openid,profile,email".into(),
        ),
        (
            "RUSTFS_IDENTITY_OPENID_REDIRECT_URI".into(),
            format!(
                "{}/rustfs/admin/v3/oidc/callback/default",
                binding.public_origin
            ),
        ),
        (
            "RUSTFS_IDENTITY_OPENID_REDIRECT_URI_DYNAMIC".into(),
            "off".into(),
        ),
        (
            "RUSTFS_IDENTITY_OPENID_ROLE_POLICY".into(),
            "readonly".into(),
        ),
        ("RUSTFS_BROWSER_REDIRECT_URL".into(), binding.public_origin),
        ("RUSTFS_OUTBOUND_ALLOW_ORIGINS".into(), binding.issuer),
    ]))
}
pub(crate) fn merge(target: &mut Environment, mut identity: Environment) {
    if let Some(existing) = target.get("RUSTFS_OUTBOUND_ALLOW_ORIGINS") {
        let issuer = &identity["RUSTFS_OUTBOUND_ALLOW_ORIGINS"];
        if existing.trim().is_empty() {
            // An empty preexisting allowlist adds no other origins.
        } else if !existing.split(',').any(|value| value.trim() == issuer) {
            identity.insert(
                "RUSTFS_OUTBOUND_ALLOW_ORIGINS".into(),
                format!("{existing},{issuer}"),
            );
        } else {
            identity.insert("RUSTFS_OUTBOUND_ALLOW_ORIGINS".into(), existing.clone());
        }
    }
    target.extend(identity);
}
pub(crate) fn composition(path: &Path, state: &Path) -> Result<Value> {
    let environment = environment(path)?;
    let directory = state.join("config");
    private_directory(&directory)?;
    let file_path = directory.join("rustfs-oidc.env");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&file_path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    for (key, value) in &environment {
        writeln!(file, "{key}={value}")?;
    }
    file.sync_all()?;
    Ok(json!({"env_file":file_path,"issuer":environment["RUSTFS_IDENTITY_OPENID_CONFIG_URL"]}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_service_binding_preserves_machine_keys_and_limits_human_access() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let secret = root.join("client-secret");
        fs::write(&secret, "synthetic-client-secret")?;
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o600))?;
        let path = root.join("binding.json");
        private_json(
            &path,
            &json!({"issuer":"http://localhost:18883","project_id":"only-rustfs-project","client_id":"only-rustfs-client","client_secret_file":secret,"public_origin":"http://localhost:18882"}),
        )?;
        assert!(selected(&Environment::new())?.is_none());
        let mut service = Environment::from([
            ("RUSTFS_ACCESS_KEY".into(), "existing-machine-access".into()),
            ("RUSTFS_SECRET_KEY".into(), "existing-machine-secret".into()),
            (
                "RUSTFS_OUTBOUND_ALLOW_ORIGINS".into(),
                "https://existing.example".into(),
            ),
        ]);
        merge(&mut service, environment(&path)?);
        assert_eq!(service["RUSTFS_ACCESS_KEY"], "existing-machine-access");
        assert_eq!(service["RUSTFS_SECRET_KEY"], "existing-machine-secret");
        assert_eq!(
            service["RUSTFS_IDENTITY_OPENID_OTHER_AUDIENCES"],
            "only-rustfs-project"
        );
        assert_eq!(service["RUSTFS_IDENTITY_OPENID_ROLE_POLICY"], "readonly");
        assert_eq!(
            service["RUSTFS_IDENTITY_OPENID_REDIRECT_URI"],
            "http://localhost:18882/rustfs/admin/v3/oidc/callback/default"
        );
        assert_eq!(
            service["RUSTFS_OUTBOUND_ALLOW_ORIGINS"],
            "https://existing.example,http://localhost:18883"
        );
        assert!(service.keys().all(|key| key.starts_with("RUSTFS_")));
        let metadata = composition(&path, &root)?;
        assert_eq!(
            fs::metadata(metadata["env_file"].as_str().unwrap())?
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o644))?;
        assert!(environment(&path).is_err());
        Ok(())
    }
}
