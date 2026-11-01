use super::*;
use crate::{
    host_update::{prepare_initial_catalog, record_initial_catalog, verify_initial_catalog},
    release_tracks::Track,
};

#[test]
fn firstboot_selects_signed_track_without_reading_baked_install_or_launching() -> Result<()> {
    let mut fixture = Fixture::new();
    fixture.config.initial_track = Some(Track::GeneralRelease);
    fixture.config.settings_updates_enabled = true;
    let manifest = super::tracks::publish(&fixture, "r2", 3, true);
    let digest = crate::release_tracks::Manifest::parse(&serde_json::to_vec(&manifest)?)?.tracks
        [&Track::GeneralRelease]
        .digest()?;
    assert!(!fixture.config.state_dir.exists());
    verify_initial_catalog(&fixture.config, &fixture.source, &fixture.host)?;
    assert!(
        !fixture.config.state_dir.exists(),
        "preflight must not create host state"
    );
    let path = prepare_initial_catalog(&fixture.config, &fixture.source, &fixture.host)?
        .context("catalog")?;
    assert!(fixture.host.calls.borrow().is_empty());
    assert!(fixture.engine().state.selection()?.current.is_none());
    let selected: Value = serde_json::from_slice(&fs::read(path)?)?;
    *fixture.host.catalog.borrow_mut() = selected;
    record_initial_catalog(&fixture.config, &fixture.source, &fixture.host)?;
    let selection = fixture.engine().state.selection()?;
    assert_eq!(
        selection.current.as_ref().context("current")?.release_id,
        "r2"
    );
    assert_eq!(
        selection
            .current
            .as_ref()
            .unwrap()
            .manifest_digest
            .as_deref(),
        Some(digest.as_str())
    );
    assert_eq!(selection.track, Some(Track::GeneralRelease));
    let status: Value = serde_json::from_slice(&fs::read(
        fixture
            .config
            .state_dir
            .join("data/system-update/status.json"),
    )?)?;
    assert_eq!(status["feature_flags"]["studio.release-details"], true);
    assert_eq!(status["automatic_updates"], true);
    assert!(
        fixture.host.calls.borrow().is_empty(),
        "staging cannot start services"
    );
    Ok(())
}

#[test]
fn interrupted_firstboot_retains_frozen_entry_after_live_track_changes() -> Result<()> {
    let mut fixture = Fixture::new();
    fixture.config.initial_track = Some(Track::EarlyRelease);
    super::tracks::publish(&fixture, "r2", 2, true);
    let first = prepare_initial_catalog(&fixture.config, &fixture.source, &fixture.host)?
        .context("catalog")?;
    super::tracks::publish(&fixture, "r1", 3, false);
    let resumed = prepare_initial_catalog(&fixture.config, &fixture.source, &fixture.host)?
        .context("catalog")?;
    assert_eq!(first, resumed);
    assert!(fixture.host.calls.borrow().is_empty());
    Ok(())
}

#[test]
fn firstboot_receipt_resumes_after_initial_only_config_fields_are_removed() -> Result<()> {
    let mut fixture = Fixture::new();
    fixture.config.initial_track = Some(Track::GeneralRelease);
    super::tracks::publish(&fixture, "r2", 2, false);
    let path = prepare_initial_catalog(&fixture.config, &fixture.source, &fixture.host)?
        .context("catalog")?;
    *fixture.host.catalog.borrow_mut() = serde_json::from_slice(&fs::read(path)?)?;
    fixture.config.initial_track = None;
    fixture.config.initial_track_digest = None;
    record_initial_catalog(&fixture.config, &fixture.source, &fixture.host)?;
    assert_eq!(
        fixture
            .engine()
            .state
            .selection()?
            .current
            .context("current")?
            .release_id,
        "r2"
    );
    Ok(())
}

#[test]
fn missing_root_or_artifact_never_adopts_baked_services() -> Result<()> {
    let mut fixture = Fixture::new();
    fixture.config.initial_track = Some(Track::GeneralRelease);
    assert!(verify_initial_catalog(&fixture.config, &fixture.source, &fixture.host).is_err());
    assert!(!fixture.config.state_dir.exists());
    super::tracks::publish(&fixture, "r2", 2, false);
    fixture
        .source
        .objects
        .borrow_mut()
        .remove("releases/r2/studio.tgz");
    assert!(prepare_initial_catalog(&fixture.config, &fixture.source, &fixture.host).is_err());
    assert!(fixture.engine().state.selection()?.current.is_none());
    assert!(fixture.host.calls.borrow().is_empty());
    Ok(())
}

#[test]
fn explicit_firstboot_snapshot_never_falls_back_to_live_track() -> Result<()> {
    let mut fixture = Fixture::new();
    fixture.config.initial_track = Some(Track::GeneralRelease);
    fixture.config.initial_track_digest = Some("f".repeat(64));
    super::tracks::publish(&fixture, "r2", 2, false);
    assert!(verify_initial_catalog(&fixture.config, &fixture.source, &fixture.host).is_err());
    assert!(!fixture.config.state_dir.exists());
    Ok(())
}

#[test]
fn build_environment_without_managed_track_keeps_existing_path() -> Result<()> {
    let fixture = Fixture::new();
    assert!(prepare_initial_catalog(&fixture.config, &fixture.source, &fixture.host)?.is_none());
    assert!(!fixture.config.state_dir.exists());
    Ok(())
}

#[test]
fn studio_only_root_never_substitutes_for_full_native_product() -> Result<()> {
    let mut fixture = Fixture::new();
    fixture.config.initial_track = Some(Track::GeneralRelease);
    let mut root = super::tracks::publish(&fixture, "r2", 2, false);
    for entry in root["tracks"].as_object_mut().unwrap().values_mut() {
        let target = entry["targets"]
            .as_object_mut()
            .unwrap()
            .remove("local-linux-x86_64")
            .unwrap();
        entry["targets"]["standalone-linux-x86_64"] = target;
        for component in entry["components"].as_object_mut().unwrap().values_mut() {
            let pin = component["artifacts"]
                .as_object_mut()
                .unwrap()
                .remove("local-linux-x86_64")
                .unwrap();
            component["artifacts"]["standalone-linux-x86_64"] = pin;
        }
    }
    let key = SigningKey::from_bytes((&[11u8; 32]).into())?;
    fixture
        .source
        .objects
        .borrow_mut()
        .insert("channels/tracks.json".into(), sign(&key, &root));
    assert!(verify_initial_catalog(&fixture.config, &fixture.source, &fixture.host).is_err());
    assert!(!fixture.config.state_dir.exists());
    assert!(fixture.host.calls.borrow().is_empty());
    Ok(())
}
