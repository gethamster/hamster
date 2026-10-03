//! Promote immutable, accepted Foundry artifacts without rebuilding.
mod registry;
mod request;
mod runtime;
mod validation;
pub use request::run;
pub use runtime::{artifact_admission, promote};
pub use validation::{candidate_lock, manifest_hash, validate_association};
#[cfg(test)]
mod tests;
