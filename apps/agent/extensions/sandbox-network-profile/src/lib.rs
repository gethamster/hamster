//! Portable, immutable ceiling for uncredentialed public TCP sandbox networking.

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, io::Read, path::Path};

/// Maximum operator profile size, checked before deserialization.
pub const MAX_PROFILE_BYTES: usize = 128 * 1024;
/// Maximum authored endpoints, including duplicates.
pub const MAX_ENDPOINTS: usize = 256;

/// One exact DNS destination and TCP port. DNS resolution is checked by the broker.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
}

/// Operator ceiling and canonical semantic identity shared by both consumers.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub version: u32,
    pub tcp_allow: Vec<Endpoint>,
}

impl Profile {
    pub fn empty() -> Self {
        Self {
            version: 1,
            tcp_allow: Vec::new(),
        }
    }

    /// Read one bounded operator-owned file. Never accepts caller-selected paths.
    pub fn load(path: &Path) -> Result<Self> {
        ensure!(path.is_absolute(), "network profile path must be absolute");
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take((MAX_PROFILE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        Self::parse(&bytes)
    }

    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() <= MAX_PROFILE_BYTES,
            "network profile too large"
        );
        serde_json::from_slice::<Self>(bytes)?.canonical()
    }

    pub fn canonical(&self) -> Result<Self> {
        ensure!(self.version == 1, "unsupported network profile version");
        ensure!(
            self.tcp_allow.len() <= MAX_ENDPOINTS,
            "too many network endpoints"
        );
        let endpoints = self
            .tcp_allow
            .iter()
            .map(|endpoint| {
                ensure!(endpoint.port != 0, "TCP port must be nonzero");
                Ok(Endpoint {
                    host: normalize_host(&endpoint.host)?,
                    port: endpoint.port,
                })
            })
            .collect::<Result<BTreeSet<_>>>()?;
        Ok(Self {
            version: 1,
            tcp_allow: endpoints.into_iter().collect(),
        })
    }

    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&self.canonical()?)?)
    }

    pub fn digest(&self) -> Result<String> {
        Ok(format!("{:x}", Sha256::digest(self.canonical_bytes()?)))
    }

    pub fn contains(&self, endpoint: &Endpoint) -> bool {
        self.tcp_allow.contains(endpoint)
    }
}

/// Restrict this capability to exact ASCII DNS names; no IP literals or globs.
pub fn normalize_host(value: &str) -> Result<String> {
    let host = value
        .strip_suffix('.')
        .unwrap_or(value)
        .to_ascii_lowercase();
    let labels: Vec<_> = host.split('.').collect();
    ensure!(
        !host.is_empty()
            && host.len() <= 253
            && host.is_ascii()
            && labels.len() >= 2
            && labels.iter().all(|label| !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|byte| byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || byte == b'-'))
            && labels
                .last()
                .is_some_and(|label| label.bytes().any(|byte| byte.is_ascii_lowercase()))
            && !labels
                .last()
                .is_some_and(|label| matches!(*label, "localhost" | "local" | "internal"))
            && host.parse::<std::net::IpAddr>().is_err(),
        "network profile requires exact public DNS names"
    );
    Ok(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_profile_deduplicates_and_normalizes_exact_dns() {
        let profile = Profile::parse(br#"{"version":1,"tcp_allow":[{"host":"REGISTRY.NPMJS.ORG.","port":443},{"host":"github.com","port":443},{"host":"registry.npmjs.org","port":443}]}"#).expect("profile");
        assert_eq!(profile.canonical_bytes().expect("canonical"), br#"{"version":1,"tcp_allow":[{"host":"github.com","port":443},{"host":"registry.npmjs.org","port":443}]}"#);
        let reordered = Profile::parse(br#"{"tcp_allow":[{"port":443,"host":"registry.npmjs.org"},{"host":"github.com","port":443}],"version":1}"#).expect("profile");
        assert_eq!(
            profile.digest().expect("digest"),
            reordered.digest().expect("digest")
        );
    }

    #[test]
    fn unsafe_or_ambiguous_profiles_fail_closed() {
        for host in [
            "*",
            "*.example.com",
            "127.0.0.1",
            "::1",
            "localhost",
            "metadata.google.internal",
            "bad_name.example",
            "a..example",
            "-bad.example",
            "a.example..",
            "example.123",
            "https://example.com",
            "a.local",
        ] {
            let bytes = serde_json::to_vec(
                &serde_json::json!({"version":1,"tcp_allow":[{"host":host,"port":443}]}),
            )
            .expect("json");
            assert!(Profile::parse(&bytes).is_err(), "{host}");
        }
        for bytes in [
            br#"{"version":2,"tcp_allow":[]}"#.as_slice(),
            br#"{"version":1,"tcp_allow":[{"host":"example.com","port":0}]}"#,
            br#"{"version":1,"tcp_allow":[],"allow_all":true}"#,
            br#"{"version":1,"tcp_allow":[{"host":"example.com","port":443,"headers":{}}]}"#,
        ] {
            assert!(Profile::parse(bytes).is_err());
        }
        assert!(Profile::parse(&vec![b' '; MAX_PROFILE_BYTES + 1]).is_err());
    }

    #[test]
    fn bounded_subsets_cannot_add_hosts_or_ports() {
        let profile = Profile::parse(br#"{"version":1,"tcp_allow":[{"host":"example.com","port":443},{"host":"example.com","port":80}]}"#).expect("profile");
        assert!(profile.contains(&Endpoint {
            host: "example.com".into(),
            port: 443
        }));
        assert!(!profile.contains(&Endpoint {
            host: "example.com".into(),
            port: 22
        }));
        assert!(Profile::empty().tcp_allow.is_empty());
        let excessive = serde_json::json!({"version":1,"tcp_allow":(1..=257).map(|port|serde_json::json!({"host":"example.com","port":port})).collect::<Vec<_>>()});
        assert!(Profile::parse(&serde_json::to_vec(&excessive).expect("json")).is_err());
    }
}
