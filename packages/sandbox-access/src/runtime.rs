//! Operator-owned compute destinations and durable sandbox routing identities.
use serde::{Deserialize, Serialize};

/// A capability class, never a caller-supplied compute driver or URL.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    Standard,
    #[default]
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
    pub owner_placements: Vec<crate::config::OwnerPlacement>,
    #[serde(default)]
    pub project_placements: Vec<crate::config::ProjectPlacement>,
    /// This runtime's own snapshot repository prefix; see `Config::snapshot_registry`.
    #[serde(default)]
    pub snapshot_registry: Option<String>,
    #[serde(skip)]
    pub owner_policies: Vec<(String, Vec<u8>)>,
}

/// A create intent pins retries to the same gateway before any remote mutation.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Route {
    pub runtime: Runtime,
    pub creation_operation: String,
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

    #[test]
    fn routing_survives_restart_and_rejects_changed_create_intents() {
        let directory = tempfile::tempdir().expect("valid runtime test fixture");
        let store =
            crate::store::Store::open(directory.path()).expect("valid runtime test fixture");
        let route = Route {
            runtime: Runtime::Standard,
            creation_operation: uuid::Uuid::new_v4().to_string(),
        };
        store
            .pin_route("tenant-a", "sandbox-a", &route)
            .expect("valid runtime test fixture");
        drop(store);
        let store =
            crate::store::Store::open(directory.path()).expect("valid runtime test fixture");
        assert_eq!(
            store
                .route("tenant-a", "sandbox-a")
                .expect("valid runtime test fixture"),
            Some(route.clone())
        );
        assert_eq!(
            store
                .route("tenant-b", "sandbox-a")
                .expect("valid runtime test fixture"),
            None
        );
        store
            .pin_route("tenant-a", "sandbox-a", &route)
            .expect("valid runtime test fixture");
        let changed = Route {
            runtime: Runtime::Docker,
            ..route.clone()
        };
        assert!(store.pin_route("tenant-a", "sandbox-a", &changed).is_err());
        let changed = Route {
            creation_operation: uuid::Uuid::new_v4().to_string(),
            ..route
        };
        assert!(store.pin_route("tenant-a", "sandbox-a", &changed).is_err());
    }
}
