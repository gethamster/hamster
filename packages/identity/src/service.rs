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

/// The environment variable that names where a process reaches its identity service
/// when that is not the public issuer address: the identity service's loopback listener
/// on a Standalone host, such as `http://127.0.0.1:17314`, or a tenant's in-cluster
/// HTTPS listener, such as `https://studio-internal.<namespace>.svc.cluster.local`.
/// Requests still name the public issuer host, and tokens are verified against the
/// public issuer.
pub const ISSUER_TRANSPORT_ORIGIN: &str = "SYSTEM_ISSUER_TRANSPORT_ORIGIN";
/// The environment variable that names the PEM CA certificate that signs the TLS
/// certificate of an HTTPS [`ISSUER_TRANSPORT_ORIGIN`].
pub const ISSUER_TRANSPORT_CA_FILE: &str = "SYSTEM_ISSUER_TRANSPORT_CA_FILE";

/// A service's renewable identity, using the same OAuth flow in every runtime.
#[derive(Clone)]
pub struct ServiceClient {
    authority: Authority,
    principal: Principal,
    config: Arc<Config>,
    /// The current token and when this process fetched it, in Unix seconds.
    cached: Arc<Mutex<Option<(Token, u64)>>>,
}

impl ServiceClient {
    /// Load a private operator-owned configuration and its issuer trust anchor.
    ///
    /// # Errors
    /// Rejects insecure files, invalid identities, missing scopes and excessive lifetimes.
    pub fn load(path: &Path) -> Result<Self, Error> {
        Self::load_with_transport_origin(path, None)
    }

    /// Load as [`Self::load`] does, and reach the issuer through `origin` when the
    /// configuration names no `issuer_transport_origin` of its own. The origin obeys the
    /// same rule as the configured one ([`Authority::with_transport_origin`]): plain HTTP
    /// on a literal loopback address, or HTTPS to a `.svc.cluster.local` Service name.
    ///
    /// A deployment whose configuration file an earlier release also reads uses this,
    /// because that release refuses a file with a key it does not know.
    ///
    /// # Errors
    /// As [`Self::load`], and rejects an origin that the rule above does not allow.
    pub fn load_with_transport_origin(path: &Path, origin: Option<&str>) -> Result<Self, Error> {
        Self::load_with_transport(path, origin, None)
    }

    /// Load as [`Self::load_with_transport_origin`] does. When the given `origin` is
    /// used, TLS to it trusts the PEM CA certificate at `origin_ca_file` (a public
    /// certificate, so it may be a shared, world-readable mount). The configuration's own
    /// `issuer_transport_origin` wins over both, with its `issuer_ca_file`.
    ///
    /// # Errors
    /// As [`Self::load_with_transport_origin`], and rejects an unreadable or malformed
    /// CA file and a CA file given with a loopback origin.
    pub fn load_with_transport(
        path: &Path,
        origin: Option<&str>,
        origin_ca_file: Option<&Path>,
    ) -> Result<Self, Error> {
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
        let authority = match (config.issuer_transport_origin.as_deref(), origin) {
            (Some(configured), _) => authority.with_transport_origin(configured, None)?,
            (None, Some(given)) => {
                let ca = origin_ca_file.map(public_file).transpose()?;
                authority.with_transport_origin(given, ca.as_deref())?
            }
            (None, None) => authority,
        };
        Ok(Self {
            authority,
            principal,
            config: Arc::new(config),
            cached: Arc::new(Mutex::new(None)),
        })
    }

    /// Load as [`Self::load_with_transport`] does, with the origin and the CA file that
    /// the deployment names in [`ISSUER_TRANSPORT_ORIGIN`] and
    /// [`ISSUER_TRANSPORT_CA_FILE`]. The settings are environment variables, not keys
    /// of the identity file, because an earlier release refuses a file with a key it
    /// does not know, and ignores an environment variable it does not know.
    ///
    /// # Errors
    /// As [`Self::load_with_transport`].
    pub fn load_for_deployment(path: &Path) -> Result<Self, Error> {
        Self::load_with_settings(path, |name| std::env::var_os(name))
    }

    /// As [`Self::load_for_deployment`], reading the settings through `setting`. An
    /// empty setting is an absent one, and the CA file counts only with an origin.
    pub(crate) fn load_with_settings(
        path: &Path,
        setting: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Result<Self, Error> {
        let set = |name| setting(name).filter(|value| !value.is_empty());
        let origin = set(ISSUER_TRANSPORT_ORIGIN).map(|value| value.to_string_lossy().into_owned());
        let ca = set(ISSUER_TRANSPORT_CA_FILE).map(PathBuf::from);
        Self::load_with_transport(path, origin.as_deref(), origin.as_ref().and(ca.as_deref()))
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

    /// The private listener through which this service reaches its issuer, when its
    /// configuration or its loader names one ([`Authority::with_transport_origin`]).
    pub fn issuer_transport_origin(&self) -> Option<&str> {
        self.authority.transport_origin()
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

    /// Obtain a token for a stream that stays open after its request.
    ///
    /// A service that rechecks an open stream with the stream's token (sandbox access
    /// does) ends the stream when that token expires. A token from [`Self::bearer`] can
    /// have 15 seconds left. This one has at least four fifths of the configured lifetime
    /// left, so with the default 300 seconds a stream lasts 240 seconds or more before
    /// its caller must present a newer token ([`Self::next_stream_token`]).
    ///
    /// # Errors
    /// Rejects unavailable identity services, changed subjects and insecure credential files.
    pub async fn stream_token(&self) -> Result<Token, Error> {
        let needed = self.config.max_lifetime_seconds.saturating_mul(4) / 5;
        self.token_valid_for(needed).await
    }

    /// Wait until a stream that presents `current` is due a newer token, then obtain one.
    ///
    /// The wait is one third of the lifetime `current` has left (80 to 100 seconds with
    /// the default 300-second token). The stream's service can therefore lose one renewal
    /// and still get the next before `current` expires. While the identity service gives
    /// no newer token, this asks again every 5 seconds and does not return; the caller
    /// drops the future when its stream ends.
    pub async fn next_stream_token(&self, current: &Token) -> Token {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        tokio::time::sleep(renew_after(current.expires_at().saturating_sub(now))).await;
        loop {
            match self.stream_token().await {
                Ok(token) if token.expires_at() > current.expires_at() => return token,
                _ => tokio::time::sleep(RENEWAL_RETRY).await,
            }
        }
    }

    /// Obtain the verified token and its issuer-authenticated expiry.
    ///
    /// # Errors
    /// Rejects unavailable identity services and invalid private credentials.
    pub async fn access_token(&self) -> Result<Token, Error> {
        self.token_valid_for(0).await
    }

    /// The cached token while it is valid for `needed` more seconds, else a new one.
    async fn token_valid_for(&self, needed: u64) -> Result<Token, Error> {
        let mut cached = self.cached.lock().await;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::Unavailable)?
            .as_secs();
        if let Some((token, _)) = cached.as_ref().filter(|(token, fetched_at)| {
            reusable(
                token.expires_at(),
                *fetched_at,
                now,
                needed,
                self.config.max_lifetime_seconds,
            )
        }) {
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
        *cached = Some((token, now));
        Ok(value)
    }
}

/// The shortest wait before a stream presents a newer token.
const RENEWAL_FLOOR: std::time::Duration = std::time::Duration::from_secs(2);
/// How long a caller waits before it asks again for a newer stream token.
const RENEWAL_RETRY: std::time::Duration = std::time::Duration::from_secs(5);

/// How long a stream keeps a token that has `remaining` seconds left before its caller
/// presents a newer one: a third of that time, so two renewals fit before it expires.
fn renew_after(remaining: u64) -> std::time::Duration {
    std::time::Duration::from_secs(remaining / 3).max(RENEWAL_FLOOR)
}

/// A cached token stops serving single requests this long before it expires.
const REQUEST_MARGIN_SECONDS: u64 = 15;

/// Whether a cached token still serves a caller that needs `needed` more seconds of it.
///
/// It must outlive the request margin and have `needed` seconds left. An issuer may
/// issue less than the configured lifetime, so that no token ever has `needed` seconds:
/// a token fetched within the last fifth of the configured lifetime is then reused, and
/// a caller that asks for a long-lived token fetches at most one per that interval.
fn reusable(expires_at: u64, fetched_at: u64, now: u64, needed: u64, lifetime: u64) -> bool {
    let remaining = expires_at.saturating_sub(now);
    remaining > REQUEST_MARGIN_SECONDS
        && (remaining >= needed || now.saturating_sub(fetched_at) < lifetime / 5)
}

/// A public certificate file of at most 1 MiB. It may be a symbolic link, as a
/// Kubernetes ConfigMap or Secret mount is, and any user may own it.
fn public_file(path: &Path) -> Result<Vec<u8>, Error> {
    use std::io::Read;
    const MAXIMUM: u64 = 1024 * 1024;
    if !path.is_absolute() {
        return Err(Error::InvalidTrust);
    }
    let file = std::fs::File::open(path).map_err(|_| Error::InvalidTrust)?;
    let metadata = file.metadata().map_err(|_| Error::InvalidTrust)?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAXIMUM {
        return Err(Error::InvalidTrust);
    }
    let mut bytes = Vec::new();
    file.take(MAXIMUM + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::InvalidTrust)?;
    if bytes.len() as u64 > MAXIMUM {
        return Err(Error::InvalidTrust);
    }
    Ok(bytes)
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

    /// With the default 300-second lifetime: a request reuses a token until 15 seconds
    /// before it expires, and a stream only while 240 seconds are left. An issuer that
    /// issues 60-second tokens still gets one fetch a minute, not one for each stream.
    #[test]
    fn a_stream_token_has_most_of_its_lifetime_left() {
        let (fetched, lifetime) = (1_000, 300);
        let expires = fetched + lifetime;
        for (age, needed, reused) in [
            (0, 0, true),
            (284, 0, true),
            (285, 0, false),
            (0, 240, true),
            (60, 240, true),
            (61, 240, false),
            (299, 240, false),
        ] {
            assert_eq!(
                reusable(expires, fetched, fetched + age, needed, lifetime),
                reused,
                "age {age}, needed {needed}"
            );
        }
        let short = fetched + 60;
        for (age, reused) in [(0, true), (44, true), (45, false), (59, false)] {
            assert_eq!(
                reusable(short, fetched, fetched + age, 240, lifetime),
                reused,
                "60-second token at age {age}"
            );
        }
    }

    /// A stream renews after a third of what its token has left: with the default
    /// lifetime the first renewal comes 80 to 100 seconds in, and a second one fits
    /// before the opening token expires. A token about to expire is not renewed in a
    /// tight loop.
    #[test]
    fn a_stream_token_is_renewed_after_a_third_of_what_it_has_left() {
        for (remaining, wait) in [(300, 100), (240, 80), (60, 20), (6, 2), (3, 2), (0, 2)] {
            assert_eq!(renew_after(remaining).as_secs(), wait, "{remaining} left");
        }
        for remaining in [240, 300] {
            let first = renew_after(remaining).as_secs();
            let second = first + renew_after(240).as_secs();
            assert!(second < remaining, "two renewals fit in {remaining}");
        }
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
