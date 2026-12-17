//! Verified native host updates with durable selection and recovery records.
mod cleanup;
mod cli;
mod compose;
mod engine;
mod initial;
pub(crate) mod model;
mod plan;
mod platform_telemetry;
mod portable;
mod portable_handoff;
mod portable_install;
mod portable_launcher;
mod portable_poller;
mod portable_source;
mod portable_trust;
mod settings;
mod source;
mod source_s3;
mod stage;
mod state;
mod verify;

#[cfg(test)]
pub(crate) use engine::Host;
pub(crate) use engine::NativeHost;
pub(crate) use initial::verify_protected_installation;
pub(crate) use initial::{prepare_initial_catalog, record_initial_catalog, verify_initial_catalog};
pub use model::{ArtifactKind, ArtifactPin, Compatibility, ReleaseManifest, SignedEnvelope};
pub(crate) use portable::{PUBLIC_KEY, acquire_track_install, refresh_install, register_install};
pub(crate) use source::{MetadataStorage, Storage};
pub(crate) use state::MaintenanceLease;
pub use verify::verify_envelope;
pub(crate) use verify::{verify_active_envelope, verify_active_payload};

/// Fingerprint the exact trust bundle used for portable catalog verification.
pub fn release_trust_sha384() -> String {
    use sha2::{Digest, Sha384};
    format!("{:x}", Sha384::digest(PUBLIC_KEY.as_bytes()))
}

pub(crate) fn fetch_track_manifest() -> anyhow::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    Ok(
        portable_source::authenticated_tracks(model::MAX_MANIFEST_BYTES as u64, &mut bytes)?
            .then_some(bytes),
    )
}

pub(crate) fn fetch_public_asset(uri: &str, limit: u64) -> anyhow::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fetch_release_asset(uri, limit, &mut bytes)?;
    Ok(bytes)
}

/// Stream an immutable artifact through the installation owner's GitHub access.
pub(crate) fn fetch_release_asset(
    uri: &str,
    limit: u64,
    output: &mut dyn std::io::Write,
) -> anyhow::Result<()> {
    model::github_asset(uri)?;
    anyhow::ensure!(
        portable_source::authenticated_asset(uri, limit, output)?,
        "authenticated release artifact is unavailable"
    );
    Ok(())
}

pub fn run(args: &[String]) -> anyhow::Result<serde_json::Value> {
    if cfg!(target_os = "linux")
        && (std::path::Path::new("/etc/system/host.json").is_file()
            || args.iter().any(|arg| arg == "--host-config"))
    {
        cli::run(args)
    } else {
        portable::run(args)
    }
}

/// Select the verified installation-scoped CLI before a lifecycle command.
pub fn dispatch_native(args: &[String]) -> anyhow::Result<()> {
    portable::dispatch(args)
}

pub(crate) fn latest_portable_release(scope: &str) -> anyhow::Result<Option<String>> {
    portable_source::GithubStorage::public(scope)?.latest_portable_release()
}

pub(crate) use portable_install::SignedInstall;
pub(crate) fn acquire_portable_release(
    version: &str,
    scope: &str,
    staging: &std::path::Path,
) -> anyhow::Result<Option<SignedInstall>> {
    portable_install::acquire(version, scope, staging)
}
pub(crate) fn acquire_portable_directory(
    root: &std::path::Path,
    scope: &str,
) -> anyhow::Result<Option<SignedInstall>> {
    portable_install::directory(root, scope)
}
pub(crate) fn latest_legacy_release(scope: &str) -> anyhow::Result<String> {
    portable_source::GithubStorage::new(scope, None)?.latest_legacy_release()
}
