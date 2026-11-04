//! Operator-owned compute destinations and durable sandbox routing identities.
use serde::{Deserialize, Serialize};

/// A capability class, never a caller-supplied compute driver or URL.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    Standard,
    Docker,
}

impl Runtime {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "standard" => Some(Self::Standard),
            "docker" => Some(Self::Docker),
            _ => None,
        }
    }
}

/// The normal runtime is enrolled separately from the retained Docker gateway.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StandardRuntime {
    pub gateway_endpoint: String,
    pub sandbox_image: String,
    pub sandbox_resource_profile: crate::config::SandboxResourceProfile,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_requests_are_capabilities_not_destinations() {
        assert_eq!(Runtime::parse("standard"), Some(Runtime::Standard));
        assert_eq!(Runtime::parse("docker"), Some(Runtime::Docker));
        for invalid in ["", "kata", "https://attacker.invalid", "standard,docker"] {
            assert_eq!(Runtime::parse(invalid), None);
        }
    }
}
