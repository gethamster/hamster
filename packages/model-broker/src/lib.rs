//! Trusted inference transport. Foundry owns authorization and durable call admission.
mod authority;
mod config;
mod contract;
mod google;
mod identity;
mod policy;
mod proxy;
mod stream;

pub use config::Config;
pub use proxy::Broker;

#[cfg(test)]
mod tests;
