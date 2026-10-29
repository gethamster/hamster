//! Opt-in local credentials, restricted to an operator-owned loopback installation.
use crate::auth::federation::config::Mode;
use std::{env, fs, io::Read, net::SocketAddr, path::Path};

#[derive(Clone, Default)]
pub struct LocalAuthConfig {
    pub(crate) setup_token: Option<String>,
}
impl LocalAuthConfig {
    pub fn enabled(&self) -> bool {
        self.setup_token.is_some()
    }
    pub fn from_env() -> anyhow::Result<Self> {
        match studio_core::env::var("STUDIO_LOCAL_AUTH").as_deref() {
            Err(env::VarError::NotPresent) | Ok("") | Ok("false") | Ok("0") => Ok(Self::default()),
            Ok("true") | Ok("1") => {
                let path = studio_core::env::var("STUDIO_LOCAL_SETUP_TOKEN_FILE")
                    .map_err(|_| anyhow::anyhow!("Local setup token file is required"))?;
                Ok(Self {
                    setup_token: Some(read_token(Path::new(&path))?),
                })
            }
            _ => anyhow::bail!("Invalid local authentication mode"),
        }
    }
    pub fn validate(
        &self,
        origin: &str,
        bind: SocketAddr,
        container: bool,
        mode: &Mode,
    ) -> anyhow::Result<()> {
        if !self.enabled() {
            return Ok(());
        }
        let url = url::Url::parse(origin)?;
        let loopback = match url.host() {
            Some(url::Host::Domain(host)) => host == "localhost",
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        };
        anyhow::ensure!(
            loopback
                && (bind.ip().is_loopback() || (container && bind.ip().is_unspecified()))
                && *mode == Mode::Off,
            "Local authentication requires a standalone loopback installation"
        );
        Ok(())
    }
}
fn read_token(path: &Path) -> anyhow::Result<String> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    anyhow::ensure!(
        metadata.is_file() && metadata.len() <= 256,
        "Local setup token must be a private regular file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        anyhow::ensure!(
            metadata.permissions().mode() & 0o077 == 0 && metadata.nlink() == 1,
            "Local setup token file must be private and not hard-linked"
        );
    }
    let mut contents = String::new();
    file.take(257).read_to_string(&mut contents)?;
    let token = contents.trim().to_owned();
    anyhow::ensure!(
        (32..=128).contains(&token.len())
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
        "Invalid local setup token"
    );
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_auth_cannot_be_enabled_for_hosted_or_federated_listeners() {
        let config = LocalAuthConfig {
            setup_token: Some("x".repeat(43)),
        };
        assert!(
            config
                .validate(
                    "http://localhost:17410",
                    "127.0.0.1:17410".parse().unwrap(),
                    false,
                    &Mode::Off
                )
                .is_ok()
        );
        for (origin, bind, mode) in [
            ("https://studio.example", "127.0.0.1:17410", Mode::Off),
            ("http://localhost:17410", "0.0.0.0:17410", Mode::Off),
            ("http://localhost:17410", "127.0.0.1:17410", Mode::Tenant),
        ] {
            assert!(
                config
                    .validate(origin, bind.parse().unwrap(), false, &mode)
                    .is_err()
            );
        }
    }
    #[test]
    fn setup_token_requires_private_bounded_regular_file() {
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        writeln!(file, "{}", "x".repeat(43)).unwrap();
        assert_eq!(read_token(file.path()).unwrap(), "x".repeat(43));
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            let directory = tempfile::tempdir().unwrap();
            let link = directory.path().join("token-link");
            symlink(file.path(), &link).unwrap();
            assert!(read_token(&link).is_err());
            fs::remove_file(link).unwrap();
            let hard_link = directory.path().join("token-hard-link");
            fs::hard_link(file.path(), &hard_link).unwrap();
            assert!(read_token(file.path()).is_err());
            fs::remove_file(hard_link).unwrap();
            fs::set_permissions(file.path(), fs::Permissions::from_mode(0o644)).unwrap();
            assert!(read_token(file.path()).is_err());
        }
    }
    #[test]
    fn setup_token_rejects_oversize_or_invalid_content() {
        for value in ["short".to_owned(), "!".repeat(43), "x".repeat(257)] {
            let file = tempfile::NamedTempFile::new().unwrap();
            fs::write(file.path(), value).unwrap();
            assert!(read_token(file.path()).is_err());
        }
    }
}
