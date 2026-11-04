//! The operator-selected execution class of an OpenShell sandbox.
use serde::{Deserialize, Serialize};

/// Existing records without a runtime belong to the original Docker gateway.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    Standard,
    #[default]
    Docker,
}

impl Runtime {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Docker => "docker",
        }
    }
}
