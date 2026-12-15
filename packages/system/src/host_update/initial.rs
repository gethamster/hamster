//! Select the managed host's signed track before its first service is installed.
use super::{
    engine::{Engine, Host, UpdateConfig},
    plan,
    source::Storage,
    stage,
    state::TrackObservation,
};
use crate::{
    native_host::Config,
    release_tracks::{Manifest, Track},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct InitialTrack {
    track: Track,
    digest: String,
}

/// Check retained protected state before replacing host configuration or services.
pub(crate) fn verify_protected_installation(
    config: &Config,
    source: &dyn Storage,
    host: &dyn Host,
) -> Result<()> {
    let engine = Engine {
        config: config.into(),
        state: super::state::State {
            root: config.state_dir.join("updates"),
        },
        source,
        host,
        pem: fs::read_to_string(&config.trusted_public_key)?,
    };
    engine.initialise()?;
    Ok(())
}

fn initial_envelope(
    config: &UpdateConfig,
    requested_track: Option<Track>,
    expected_digest: Option<&str>,
    source: &dyn Storage,
    host: &dyn Host,
) -> Result<(Vec<u8>, InitialTrack)> {
    let pending_path =
        crate::native_profile::paths::under(&config.state_dir, "updates/initial-track.json")?;
    let pending: Option<InitialTrack> = match fs::symlink_metadata(&pending_path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_file() && metadata.len() <= 4096,
                "invalid initial track record"
            );
            Some(serde_json::from_slice(&fs::read(&pending_path)?)?)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let track = requested_track
        .or_else(|| pending.as_ref().map(|value| value.track))
        .unwrap_or_default();
    ensure!(
        !config.general_release_only || track == Track::GeneralRelease,
        "operator policy permits only general-release initial selection"
    );
    ensure!(
        pending.as_ref().is_none_or(|value| value.track == track),
        "initial track intent changed"
    );
    ensure!(
        pending
            .as_ref()
            .is_none_or(|value| expected_digest.is_none_or(|digest| digest == value.digest)),
        "initial track snapshot changed"
    );
    let expected = pending
        .as_ref()
        .map(|value| value.digest.as_str())
        .or(expected_digest);
    let mut envelope = Vec::new();
    let found = if let Some(digest) = expected {
        ensure!(
            super::model::hex(digest, 64),
            "invalid initial track digest"
        );
        let cached = crate::native_profile::paths::under(
            &config.state_dir,
            &format!("updates/track-{digest}.json"),
        )?;
        if cached.exists() {
            let metadata = fs::symlink_metadata(&cached)?;
            ensure!(
                metadata.is_file() && metadata.len() <= super::model::MAX_MANIFEST_BYTES as u64,
                "invalid cached initial track"
            );
            envelope = fs::read(cached)?;
            true
        } else {
            source.fetch_uri(
                &super::model::release_object(
                    &config.update_manifest_uri,
                    &format!("tracks/{digest}.json"),
                )?,
                super::model::MAX_MANIFEST_BYTES as u64,
                &mut envelope,
            )?
        }
    } else {
        source.fetch_tracks(
            &config.update_manifest_uri,
            super::model::MAX_MANIFEST_BYTES as u64,
            &mut envelope,
        )?
    };
    ensure!(found, "initial signed track is unavailable");
    let metadata = fs::symlink_metadata(&config.trusted_public_key)?;
    ensure!(
        metadata.is_file() && metadata.len() <= 16384,
        "invalid initial trust key"
    );
    let pem = fs::read_to_string(&config.trusted_public_key)?;
    let manifest = Manifest::parse(&super::verify::verify_active_payload(&envelope, &pem)?)?;
    let target = host.release_target();
    let entry = if let Some(digest) = expected {
        manifest.resolve_digest(digest, &target)?
    } else {
        manifest.resolve(track, &target)?
    };
    let digest = entry.digest()?;
    ensure!(
        !config.general_release_only
            || digest == manifest.resolve(Track::GeneralRelease, &target)?.digest()?,
        "initial digest is not the signed general-release entry"
    );
    Ok((envelope, InitialTrack { track, digest }))
}

pub(crate) fn verify_initial_catalog(
    config: &Config,
    source: &dyn Storage,
    host: &dyn Host,
) -> Result<()> {
    if config.initial_track.is_some() {
        initial_envelope(
            &config.into(),
            config.initial_track,
            config.initial_track_digest.as_deref(),
            source,
            host,
        )?;
    }
    Ok(())
}

pub(crate) fn prepare_initial_catalog(
    config: &Config,
    source: &dyn Storage,
    host: &dyn Host,
) -> Result<Option<PathBuf>> {
    if config.initial_track.is_none() {
        return Ok(None);
    }
    prepare_initial_selection(
        &config.into(),
        config.initial_track,
        config.initial_track_digest.as_deref(),
        source,
        host,
    )
    .map(|(catalog, _)| Some(catalog))
}

/// Shared initial selection for installer front ends; no services are launched.
pub(super) fn prepare_initial_selection(
    config: &UpdateConfig,
    requested_track: Option<Track>,
    expected_digest: Option<&str>,
    source: &dyn Storage,
    host: &dyn Host,
) -> Result<(PathBuf, Vec<u8>)> {
    let (envelope, InitialTrack { track, digest }) =
        initial_envelope(config, requested_track, expected_digest, source, host)?;
    // Missing/invalid target policy has failed above, before creating host state.
    let engine = Engine::new(config, source, host)?;
    ensure!(
        engine.state.selection()?.current.is_none(),
        "initial track cannot replace an installed selection"
    );
    engine.state.write(
        &format!("track-{digest}.json"),
        &serde_json::from_slice::<serde_json::Value>(&envelope)?,
    )?;
    engine.state.write(
        "initial-track.json",
        &InitialTrack {
            track,
            digest: digest.clone(),
        },
    )?;
    let (_, resolved) = engine
        .track_release(track, Some(&digest))?
        .context("initial track target is unavailable")?;
    let catalog = stage::catalog(
        source,
        &engine.state,
        &resolved.catalog,
        &resolved.release.artifacts,
        &config.release_dir,
    )?;
    // Artifact staging serializes its working catalog. Adoption authenticates the
    // original bytes, including whitespace, against the signed catalog digest.
    let authenticated = stage::acquire(
        source,
        &engine.state,
        &resolved.release.catalog.uri,
        &resolved.release.catalog.sha256,
        resolved.release.catalog.bytes,
        None,
    )?;
    let parent = catalog
        .parent()
        .context("staged catalog directory missing")?;
    let mut exact = tempfile::NamedTempFile::new_in(parent)?;
    std::io::copy(&mut fs::File::open(authenticated)?, &mut exact)?;
    exact.as_file().sync_all()?;
    exact.persist(&catalog).map_err(|error| error.error)?;
    fs::File::open(parent)?.sync_all()?;
    let signed = engine
        .state
        .read::<serde_json::Value>(&format!("release-{}.json", resolved.release.release_id))?
        .context("initial signed release receipt is unavailable")?;
    Ok((catalog, serde_json::to_vec(&signed)?))
}

pub(crate) fn record_initial_catalog(
    config: impl Into<UpdateConfig>,
    source: &dyn Storage,
    host: &dyn Host,
) -> Result<()> {
    let config = config.into();
    let engine = Engine::new(&config, source, host)?;
    let Some(initial) = engine.state.read::<InitialTrack>("initial-track.json")? else {
        return Ok(());
    };
    let mut selection = engine.state.selection()?;
    if selection.current.is_some() {
        return engine.state.remove("initial-track.json");
    }
    let (entry, resolved) = engine
        .track_release(initial.track, Some(&initial.digest))?
        .context("initial track receipt is unavailable")?;
    let installed = host.installed()?;
    ensure!(
        installed["profile"]["artifacts"] == resolved.catalog["profile"]["artifacts"],
        "first installed artifacts differ from the signed track"
    );
    let planned = plan::build(
        &resolved.release,
        &resolved.catalog,
        &selection,
        &installed,
        &plan::Request::default(),
    )?;
    let mut current = plan::applied(&resolved.release, &planned, &None, &installed);
    current.track = Some(initial.track);
    current.manifest_digest = Some(initial.digest.clone());
    current.feature_flags = entry.feature_flags;
    selection.track = Some(initial.track);
    selection.highest_generation = resolved.release.generation;
    selection.track_observations.insert(
        initial.track,
        TrackObservation {
            generation: entry.generation,
            digest: initial.digest,
        },
    );
    selection.current = Some(current);
    engine.state.write("selection.json", &selection)?;
    if config.settings_updates_enabled {
        let current = selection
            .current
            .as_ref()
            .context("initial receipt missing")?;
        crate::native_profile::paths::private_directory(&config.state_dir.join("data"))?;
        let inbox = crate::update_settings::inbox(&config.state_dir)?;
        let status = crate::update_settings::Status {
            track: initial.track,
            installed_track: Some(initial.track),
            manifest_digest: current.manifest_digest.clone(),
            feature_flags: current.feature_flags.clone(),
            artifact_digests: current
                .artifacts
                .iter()
                .map(|(name, pin)| (name.clone(), pin.sha256.clone()))
                .collect(),
            automatic_updates: true,
            installed: Some(serde_json::json!({
                "release_id":current.release_id,"system_version":current.system_version,
                "artifacts":current.artifacts.iter().map(|(name,pin)|(name.clone(),pin.version.clone())).collect::<std::collections::BTreeMap<_,_>>()
            })),
            phase: "installed".into(),
            updated_at: chrono::Utc::now().timestamp(),
            ..Default::default()
        };
        crate::update_settings::write(&inbox, "status.json", &status, false)?;
    }
    engine.state.remove("initial-track.json")
}
