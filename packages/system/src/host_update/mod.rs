//! Verified native host updates with durable selection and recovery records.
mod cleanup;
mod cli;
mod compose;
mod engine;
mod model;
mod plan;
mod source;
mod stage;
mod state;
mod verify;

pub use model::{ArtifactKind, ArtifactPin, Compatibility, ReleaseManifest, SignedEnvelope};
pub use verify::verify_envelope;

pub fn run(args: &[String]) -> anyhow::Result<serde_json::Value> {
    cli::run(args)
}
