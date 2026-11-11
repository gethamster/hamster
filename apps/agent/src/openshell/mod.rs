//! OpenShell execution through the tenant-authorized private access proxy.
mod backend;
pub(crate) mod config;
mod network;
use system_sandbox_network_profile as network_profile;
mod preview;
mod promotion;
pub(crate) mod rpc;
pub(crate) mod runtime;
mod session;
mod stream_renewal;
pub(crate) mod wire;
pub use backend::OpenShellBackend;
pub use config::session_options;
pub use preview::{Preview, forward_preview};
#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) mod identity_fixture;
#[cfg(test)]
mod transport_tests;
