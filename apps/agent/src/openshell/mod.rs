//! OpenShell execution through the tenant-authorized private access proxy.
mod backend;
mod config;
mod network;
#[path = "../../../../packages/sandbox-access/src/network_profile.rs"]
mod network_profile;
mod preview;
mod rpc;
mod session;
mod wire;
pub use backend::OpenShellBackend;
pub use config::session_options;
pub use preview::{Preview, forward_preview};
#[cfg(test)]
mod tests;

#[cfg(test)]
mod transport_tests;
