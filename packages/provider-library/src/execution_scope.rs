use serde::{Deserialize, Serialize};
use std::str::FromStr;

/// The execution identity the installation's sandbox backend can enforce.
/// This is trusted installation configuration, never a connection form field.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ExecutionScope {
    #[default]
    Process,
    Sandbox,
}

impl ExecutionScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Process => "process",
            Self::Sandbox => "sandbox",
        }
    }
}

impl FromStr for ExecutionScope {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "process" => Ok(Self::Process),
            "sandbox" => Ok(Self::Sandbox),
            _ => Err("Provider execution scope must be process or sandbox.".into()),
        }
    }
}
