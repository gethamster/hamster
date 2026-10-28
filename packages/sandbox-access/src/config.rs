//! Validated operator configuration; callers cannot select upstream destinations.
use anyhow::{Context, ensure};
use serde::Deserialize;
use std::{collections::BTreeSet, path::PathBuf};
use url::Url;

/// Deployment configuration containing references to privately mounted key material.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub listen: std::net::SocketAddr,
    pub issuer: String,
    pub audience: String,
    pub gateway_endpoint: String,
    /// Qualified guest image selected by the operator, never by an enrollment caller.
    pub sandbox_image: String,
    pub foundry_endpoint_template: String,
    pub google_audience: String,
    pub provisioner_emails: BTreeSet<String>,
    pub state_dir: PathBuf,
    pub signing_key_file: PathBuf,
    pub jwks_file: PathBuf,
    pub signing_key_id: String,
    pub private_ca_file: PathBuf,
    pub admin_client_cert_file: PathBuf,
    pub admin_client_key_file: PathBuf,
    #[serde(default = "default_recheck")]
    pub authorization_recheck_seconds: u64,
}
fn default_recheck() -> u64 {
    30
}
impl Config {
    /// Load and validate operator configuration without logging its contents.
    pub fn load(path: &std::path::Path) -> anyhow::Result<Self> {
        let config: Self =
            serde_json::from_slice(&std::fs::read(path).context("read configuration")?)?;
        config.validate()?;
        Ok(config)
    }
    /// Reject insecure or ambiguous production endpoints.
    pub fn validate(&self) -> anyhow::Result<()> {
        validate_image(&self.sandbox_image)?;
        ensure!(
            (1..=30).contains(&self.authorization_recheck_seconds),
            "authorization recheck must be within 30 seconds"
        );
        for endpoint in [&self.issuer, &self.gateway_endpoint, &self.google_audience] {
            secure_url(endpoint)?;
        }
        ensure!(
            self.foundry_endpoint_template.matches("{tenant}").count()
                + self
                    .foundry_endpoint_template
                    .matches("{team_namespace}")
                    .count()
                == 1,
            "one tenant placeholder required"
        );
        let endpoint = self
            .foundry_endpoint_template
            .replace("{tenant}", "example")
            .replace("{team_namespace}", "team-example");
        secure_url(&endpoint)?;
        ensure!(
            endpoint.ends_with("/internal/sandbox/authorize"),
            "fixed Foundry authorization path required"
        );
        ensure!(
            !self.audience.is_empty() && self.audience.len() <= 256,
            "invalid gateway audience"
        );
        ensure!(
            !self.signing_key_id.is_empty() && self.signing_key_id.len() <= 128,
            "invalid signing key ID"
        );
        ensure!(
            !self.provisioner_emails.is_empty(),
            "explicit provisioner identity required"
        );
        ensure!(
            self.provisioner_emails
                .iter()
                .all(|e| e.ends_with(".iam.gserviceaccount.com")),
            "only service-account provisioners accepted"
        );
        Ok(())
    }
}
fn validate_image(value: &str) -> anyhow::Result<()> {
    let (image, digest) = value
        .rsplit_once("@sha256:")
        .context("sandbox image must be pinned by digest")?;
    ensure!(
        !image.is_empty()
            && image.len() <= 512
            && !image.contains("://")
            && image
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b))
            && digest.len() == 64
            && digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid sandbox image digest"
    );
    Ok(())
}
fn secure_url(value: &str) -> anyhow::Result<()> {
    let url = Url::parse(value)?;
    ensure!(
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "HTTPS endpoint without credentials required"
    );
    Ok(())
}

/// Stable tenant names accepted by the platform catalog.
pub fn tenant_name(tenant: &str) -> anyhow::Result<String> {
    ensure!(
        !tenant.is_empty() && tenant.len() <= 63,
        "invalid tenant ID"
    );
    ensure!(
        tenant
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !tenant.starts_with('-')
            && !tenant.ends_with('-'),
        "invalid tenant ID"
    );
    ensure!(
        ![
            "master",
            "network",
            "dashboard",
            "foundry",
            "platform",
            "default",
            "kube-system"
        ]
        .contains(&tenant),
        "reserved tenant ID"
    );
    if tenant.len() <= 55 {
        Ok(tenant.to_owned())
    } else {
        use sha2::{Digest, Sha256};
        Ok(hex::encode(Sha256::digest(tenant.as_bytes()))[..24].to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::validate_image;
    #[test]
    fn guest_images_require_an_immutable_oci_digest() {
        assert!(
            validate_image(&format!("registry.example/guest@sha256:{}", "a".repeat(64))).is_ok()
        );
        for image in [
            "registry.example/guest:latest",
            "@sha256:abc",
            "https://registry.example/guest@sha256:abc",
            "registry.example/guest@sha256:ABC",
        ] {
            assert!(validate_image(image).is_err(), "reject {image}");
        }
    }
}
