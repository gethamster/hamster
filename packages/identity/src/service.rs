//! Trusted service credentials stay in private files outside agent workspaces.
use crate::{Authority, Error, Principal, Token};
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    issuer: String,
    subject: String,
    audience: String,
    client_id: String,
    client_secret_file: PathBuf,
    introspection_client_id: String,
    introspection_client_secret_file: PathBuf,
    #[serde(default)]
    issuer_ca_file: Option<PathBuf>,
    #[serde(default)]
    issuer_transport_origin: Option<String>,
    scopes: Vec<String>,
    #[serde(default = "default_lifetime")]
    max_lifetime_seconds: u64,
}

fn default_lifetime() -> u64 {
    300
}

/// A service's renewable identity, using the same OAuth flow in every runtime.
#[derive(Clone)]
pub struct ServiceClient {
    authority: Authority,
    principal: Principal,
    config: Arc<Config>,
    cached: Arc<Mutex<Option<Token>>>,
}

impl ServiceClient {
    /// Load a private operator-owned configuration and its issuer trust anchor.
    ///
    /// # Errors
    /// Rejects insecure files, invalid identities, missing scopes and excessive lifetimes.
    pub fn load(path: &Path) -> Result<Self, Error> {
        let config: Config = serde_json::from_slice(&private_file(path, 64 * 1024)?)
            .map_err(|_| Error::InvalidTrust)?;
        let principal = Principal::new(&config.issuer, &config.subject)?;
        if config.audience.is_empty()
            || config.client_id.is_empty()
            || config.introspection_client_id.is_empty()
            || config.scopes.is_empty()
            || config.scopes.len() > 32
            || config.scopes.iter().any(|v| !super::identifier(v))
            || !(1..=300).contains(&config.max_lifetime_seconds)
            || !config.client_secret_file.is_absolute()
            || !config.introspection_client_secret_file.is_absolute()
        {
            return Err(Error::InvalidTrust);
        }
        let ca = config
            .issuer_ca_file
            .as_deref()
            .map(|path| private_file(path, 1024 * 1024))
            .transpose()?;
        let authority = Authority::new(&config.issuer, ca.as_deref())?;
        let authority = match &config.issuer_transport_origin {
            Some(origin) => authority.with_transport_origin(origin)?,
            None => authority,
        };
        Ok(Self {
            authority,
            principal,
            config: Arc::new(config),
            cached: Arc::new(Mutex::new(None)),
        })
    }

    /// The expected principal; token acquisition independently verifies it.
    pub fn principal(&self) -> &Principal {
        &self.principal
    }

    /// The OAuth client used by this registered service.
    pub fn client_id(&self) -> &str {
        &self.config.client_id
    }

    /// The resource audience this client requests and verifies.
    pub fn audience(&self) -> &str {
        &self.config.audience
    }

    /// Verify a peer's token against the issuer's current authorization state.
    ///
    /// # Errors
    /// Rejects stale credentials, issuer outages and insecure client-credential files.
    pub async fn verify_peer(&self, token: &str) -> Result<crate::VerifiedToken, Error> {
        let secret = String::from_utf8(private_file(
            &self.config.introspection_client_secret_file,
            8192,
        )?)
        .map_err(|_| Error::InvalidTrust)?;
        self.authority
            .verify_active(
                token,
                &self.config.audience,
                self.config.max_lifetime_seconds,
                &self.config.introspection_client_id,
                secret.trim(),
            )
            .await
    }

    /// Obtain a current bearer token; renewal credentials never leave this process.
    ///
    /// # Errors
    /// Rejects unavailable identity services, changed subjects and insecure credential files.
    pub async fn bearer(&self) -> Result<String, Error> {
        Ok(self.access_token().await?.expose().to_owned())
    }

    /// Obtain the verified token and its issuer-authenticated expiry.
    ///
    /// # Errors
    /// Rejects unavailable identity services and invalid private credentials.
    pub async fn access_token(&self) -> Result<Token, Error> {
        let mut cached = self.cached.lock().await;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::Unavailable)?
            .as_secs();
        if let Some(token) = cached
            .as_ref()
            .filter(|token| token.expires_at() > now.saturating_add(15))
        {
            return Ok(token.clone());
        }
        let secret = String::from_utf8(private_file(&self.config.client_secret_file, 8192)?)
            .map_err(|_| Error::InvalidTrust)?;
        let scopes: Vec<_> = self.config.scopes.iter().map(String::as_str).collect();
        let token = self
            .authority
            .client_credentials(
                &self.principal,
                &self.config.audience,
                &scopes,
                &self.config.client_id,
                secret.trim(),
                self.config.max_lifetime_seconds,
            )
            .await?;
        let value = token.clone();
        *cached = Some(token);
        Ok(value)
    }
}

fn private_file(path: &Path, maximum: u64) -> Result<Vec<u8>, Error> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    if !path.is_absolute() {
        return Err(Error::InvalidTrust);
    }
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| Error::InvalidTrust)?;
    let metadata = file.metadata().map_err(|_| Error::InvalidTrust)?;
    // SAFETY: geteuid takes no arguments and reads only the effective process identity.
    let owner = unsafe { libc::geteuid() };
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != owner
        || metadata.mode() & 0o077 != 0
        || metadata.len() == 0
        || metadata.len() > maximum
    {
        return Err(Error::InvalidTrust);
    }
    let mut bytes = Vec::new();
    file.by_ref()
        .take(maximum + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::InvalidTrust)?;
    if bytes.len() as u64 > maximum {
        return Err(Error::InvalidTrust);
    }
    Ok(bytes)
}

/// Read a bounded, owner-only credential without following a symlink.
///
/// # Errors
/// Rejects shared, oversized, non-UTF-8, missing or non-regular credential files.
pub fn read_private_secret(path: &Path) -> Result<String, Error> {
    String::from_utf8(private_file(path, 8192)?).map_err(|_| Error::InvalidTrust)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[tokio::test]
    #[ignore = "requires SYSTEM_IDENTITY_TEST_CONFIG for an isolated live issuer"]
    async fn live_oidc_service_credentials_preserve_the_registered_principal() {
        let path =
            std::env::var_os("SYSTEM_IDENTITY_TEST_CONFIG").expect("live issuer configuration");
        let identity = ServiceClient::load(Path::new(&path)).expect("private live configuration");
        let token = identity.bearer().await.expect("issuer-issued access token");
        let verified = identity
            .verify_peer(&token)
            .await
            .expect("active token introspection");
        assert_eq!(&verified.principal, identity.principal());
        assert_eq!(
            identity.bearer().await.unwrap(),
            token,
            "unexpired credential is reused"
        );
    }

    #[test]
    fn credentials_must_be_private_regular_files() {
        let root = tempfile::tempdir().unwrap();
        let secret = root.path().join("secret");
        std::fs::write(&secret, "synthetic-secret").unwrap();
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(private_file(&secret, 64).unwrap(), b"synthetic-secret");
        let link = root.path().join("link");
        symlink(&secret, &link).unwrap();
        assert!(private_file(&link, 64).is_err());
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(private_file(&secret, 64).is_err());
    }
}
