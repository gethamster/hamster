use super::*;
use crate::release_tracks::Track;

pub(super) fn publish(fixture: &Fixture, native_id: &str, generation: u64, enabled: bool) -> Value {
    let envelope =
        fixture.source.objects.borrow()[&format!("releases/{native_id}/manifest.json")].clone();
    let native = super::super::super::verify::verify_envelope(
        &envelope,
        &fs::read_to_string(&fixture.config.trusted_public_key).unwrap(),
    )
    .unwrap();
    let components = native.artifacts.iter().map(|(name, pin)| (name.clone(), json!({
        "version":pin.version,"source_commit":pin.source_commit,
        "artifacts":{"local-linux-x86_64":{"uri":pin.uri,"sha256":pin.sha256,"bytes":pin.bytes}}
    }))).collect::<serde_json::Map<_,_>>();
    let entry = json!({"generation":generation,"release_id":format!("track-{generation}"),"components":components,
        "targets":{"local-linux-x86_64":{"manifest":{"uri":format!("gs://system-test-system-artifacts/releases/{native_id}/manifest.json"),"sha256":format!("{:x}",Sha256::digest(&envelope)),"bytes":envelope.len()},"components":native.artifacts.keys().collect::<Vec<_>>() }},
        "feature_flags":{"studio.release-details":enabled}});
    let manifest = json!({"schema_version":1,"tracks":{"general-release":entry,"early-release":entry,"developer-preview":entry}});
    let key = SigningKey::from_bytes((&[11u8; 48]).into()).unwrap();
    fixture
        .source
        .objects
        .borrow_mut()
        .insert("channels/tracks.json".into(), sign(&key, &manifest));
    fixture.source.objects.borrow_mut().insert(
        "control/runtime/tenant/desired.json".into(),
        serde_json::to_vec(
            &json!({"schema_version":1,"generation":1,"channel":"stable","paused":false}),
        )
        .unwrap(),
    );
    manifest
}

#[test]
fn signed_tracks_apply_components_then_flag_only_without_restarting() -> Result<()> {
    let fixture = Fixture::new();
    publish(&fixture, "r2", 1, false);
    let engine = fixture.engine();
    assert_eq!(engine.poll()?["status"], "ready");
    assert_eq!(engine.status()?["track"], "general-release");
    assert_eq!(engine.status()?["current"]["release_id"], "r2");
    assert_eq!(fixture.host.calls.borrow().len(), 1);
    let before = engine.status()?["manifest_digest"].clone();
    publish(&fixture, "r2", 2, true);
    assert_eq!(engine.poll()?["status"], "ready");
    assert_eq!(fixture.host.calls.borrow().len(), 1);
    assert_ne!(engine.status()?["manifest_digest"], before);
    assert_eq!(
        engine.status()?["feature_flags"]["studio.release-details"],
        true
    );
    engine.initialise()?; // Reopening verifies cached signed flag provenance.
    Ok(())
}

#[test]
fn manual_check_offers_flag_only_and_entry_updates_without_service_restarts() -> Result<()> {
    let fixture = Fixture::new();
    publish(&fixture, "r2", 1, false);
    let engine = fixture.engine();
    engine.poll()?;
    assert_eq!(
        engine.maybe_plan_track()?.context("plan")?["no_change"],
        true
    );
    publish(&fixture, "r2", 2, true);
    let flags = engine.maybe_plan_track()?.context("flag plan")?;
    assert_eq!(flags["no_change"], false);
    assert_eq!(flags["services"], json!([]));
    assert_eq!(flags["feature_flags"]["studio.release-details"], true);
    engine.maybe_apply_track()?;
    assert_eq!(
        engine.maybe_plan_track()?.context("applied plan")?["no_change"],
        true
    );
    publish(&fixture, "r2", 3, true);
    assert_eq!(
        engine.maybe_plan_track()?.context("entry plan")?["no_change"],
        false
    );
    assert_eq!(fixture.host.calls.borrow().len(), 1);
    Ok(())
}

#[test]
fn track_replays_and_component_pins_hold_without_changes() -> Result<()> {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    engine.pin("studio", Some("r1"))?;
    publish(&fixture, "r2", 2, false);
    assert_eq!(engine.poll()?["status"], "held");
    assert!(fixture.host.calls.borrow().is_empty());
    engine.pin("studio", None)?;
    assert_eq!(engine.poll()?["status"], "ready");
    publish(&fixture, "r2", 1, false);
    assert_eq!(engine.poll()?["status"], "held");
    assert_eq!(fixture.host.calls.borrow().len(), 1);
    publish(&fixture, "r2", 2, true);
    assert_eq!(engine.poll()?["status"], "held"); // Same generation, changed flags.
    Ok(())
}

#[test]
fn switching_to_a_newer_generation_moves_commit_versioned_components_forward() -> Result<()> {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    publish(&fixture, "r1", 1, false);
    assert_eq!(engine.poll()?["status"], "ready");
    assert_eq!(engine.status()?["current"]["release_id"], "r1");
    // Studio's version is not numeric (r1 -> r2, like a commit), but r2's native
    // generation is newer, so the switch is provably forward.
    publish(&fixture, "r2", 2, false);
    engine.select_track(Track::DeveloperPreview)?;
    assert_eq!(engine.poll()?["status"], "ready");
    let status = engine.status()?;
    assert_eq!(status["current"]["release_id"], "r2");
    assert_eq!(status["current"]["track"], "developer-preview");
    Ok(())
}

#[test]
fn switching_to_older_track_preserves_installed_release_and_requested_track() -> Result<()> {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    publish(&fixture, "r2", 2, false);
    engine.select_track(Track::DeveloperPreview)?;
    assert_eq!(engine.poll()?["status"], "ready");
    publish(&fixture, "r1", 3, false);
    engine.select_track(Track::GeneralRelease)?;
    assert_eq!(engine.poll()?["status"], "held");
    let status = engine.status()?;
    assert_eq!(status["track"], "general-release");
    assert_eq!(status["current"]["release_id"], "r2");
    assert_eq!(status["current"]["track"], "developer-preview");
    Ok(())
}

#[test]
fn explicit_track_never_falls_back_to_legacy_channel() -> Result<()> {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    engine.select_track(Track::EarlyRelease)?;
    fixture.source.objects.borrow_mut().insert(
        "control/runtime/tenant/desired.json".into(),
        serde_json::to_vec(
            &json!({"schema_version":1,"generation":1,"channel":"stable","paused":false}),
        )?,
    );
    assert_eq!(engine.poll()?["status"], "held");
    assert!(fixture.host.calls.borrow().is_empty());
    Ok(())
}

#[test]
fn local_track_choice_survives_acknowledged_control_state() -> Result<()> {
    let fixture = Fixture::new();
    publish(&fixture, "r2", 1, false);
    let desired = |generation| {
        serde_json::to_vec(&json!({"schema_version":1,"generation":generation,"channel":"stable","track":"general-release","paused":false})).unwrap()
    };
    fixture
        .source
        .objects
        .borrow_mut()
        .insert("control/runtime/tenant/desired.json".into(), desired(1));
    let engine = fixture.engine();
    engine.poll()?;
    engine.select_track(Track::EarlyRelease)?;
    engine.poll()?;
    assert_eq!(engine.status()?["track"], "early-release");
    fixture
        .source
        .objects
        .borrow_mut()
        .insert("control/runtime/tenant/desired.json".into(), desired(2));
    engine.poll()?;
    assert_eq!(engine.status()?["track"], "general-release");
    Ok(())
}

#[test]
fn qualification_uses_frozen_signed_snapshot_after_preview_advances() -> Result<()> {
    let fixture = Fixture::new();
    let manifest = publish(&fixture, "r1", 1, false);
    let entry = crate::release_tracks::Manifest::parse(&serde_json::to_vec(&manifest)?)?.tracks
        [&Track::EarlyRelease]
        .clone();
    let digest = entry.digest()?;
    let signed = fixture.source.objects.borrow()["channels/tracks.json"].clone();
    fixture
        .source
        .objects
        .borrow_mut()
        .insert(format!("releases/tracks/{digest}.json"), signed);
    publish(&fixture, "r2", 2, true);
    fixture.source.objects.borrow_mut().insert("control/runtime/tenant/desired.json".into(),serde_json::to_vec(&json!({"schema_version":1,"generation":1,"channel":"early-release","candidate_digest":digest,"paused":false}))?);
    assert_eq!(fixture.engine().poll()?["status"], "ready");
    assert_eq!(fixture.engine().status()?["current"]["release_id"], "r1");
    assert_eq!(
        fixture.engine().status()?["feature_flags"]["studio.release-details"],
        false
    );
    Ok(())
}

#[test]
fn promoted_snapshot_can_reuse_an_entry_recorded_only_under_preview() -> Result<()> {
    let fixture = Fixture::new();
    let old = publish(&fixture, "r1", 1, false);
    let mut snapshot = publish(&fixture, "r2", 2, true);
    snapshot["tracks"]["general-release"] = old["tracks"]["general-release"].clone();
    snapshot["tracks"]["early-release"] = old["tracks"]["early-release"].clone();
    let manifest = crate::release_tracks::Manifest::parse(&serde_json::to_vec(&snapshot)?)?;
    let digest = manifest.tracks[&Track::DeveloperPreview].digest()?;
    assert_ne!(manifest.tracks[&Track::EarlyRelease].digest()?, digest);
    let key = SigningKey::from_bytes((&[11u8; 48]).into()).unwrap();
    fixture.source.objects.borrow_mut().insert(
        format!("releases/tracks/{digest}.json"),
        sign(&key, &snapshot),
    );
    fixture.source.objects.borrow_mut().insert("control/runtime/tenant/desired.json".into(), serde_json::to_vec(&json!({"schema_version":1,"generation":1,"channel":"early-release","candidate_digest":digest,"paused":false}))?);
    assert_eq!(fixture.engine().poll()?["status"], "ready");
    assert_eq!(fixture.engine().status()?["current"]["release_id"], "r2");
    assert_eq!(
        fixture.engine().status()?["current"]["track"],
        "early-release"
    );
    assert_eq!(fixture.engine().status()?["manifest_digest"], digest);
    fixture.engine().initialise()?; // Reopen must verify the reused signed snapshot.
    Ok(())
}

#[test]
fn first_browserless_poll_publishes_installed_track_and_flags() -> Result<()> {
    let mut fixture = Fixture::new();
    fixture.config.settings_updates_enabled = true;
    fs::create_dir_all(fixture.config.state_dir.join("data"))?;
    let manifest = publish(&fixture, "r2", 1, true);
    assert!(!fixture.config.state_dir.join("data/system-update").exists());
    let engine = fixture.engine();
    assert_eq!(engine.poll()?["status"], "ready");
    let path = fixture
        .config
        .state_dir
        .join("data/system-update/status.json");
    let status: crate::update_settings::Status = serde_json::from_slice(&fs::read(&path)?)?;
    assert_eq!(status.phase, "ready");
    assert_eq!(status.installed_track, Some(Track::GeneralRelease));
    assert!(status.feature_flags["studio.release-details"]);
    let expected = crate::release_tracks::Manifest::parse(&serde_json::to_vec(&manifest)?)?;
    assert_eq!(
        status.manifest_digest,
        Some(expected.tracks[&Track::GeneralRelease].digest()?)
    );
    let reopened = fixture.engine();
    assert_eq!(reopened.poll()?["status"], "ready");
    assert_eq!(fixture.host.calls.borrow().len(), 1);
    Ok(())
}

#[test]
fn track_apply_collects_before_missing_catalog_and_archive_acquisition() -> Result<()> {
    let fixture = Fixture::new();
    publish(&fixture, "r2", 1, false);
    let engine = fixture.engine();
    let initial = engine.initialise()?.current.context("initial selection")?;
    stage::catalog(
        &fixture.source,
        &engine.state,
        &initial.catalog,
        &initial.artifacts,
        &fixture.config.release_dir,
    )?;
    let roots = safety::retained_roots(&engine)?;
    let obsolete = safety::obsolete_cache(&engine, stage::CACHE_BUDGET)?;
    let result = engine.maybe_apply_track()?.context("track apply")?;
    assert_eq!(result["status"], "ready");
    assert!(!obsolete.exists());
    assert_eq!(
        engine
            .state
            .selection()?
            .current
            .context("current")?
            .release_id,
        "r2"
    );
    assert!(!engine.state.path("journal.json")?.exists());
    safety::assert_preserved(&roots);
    engine.initialise()?;
    Ok(())
}

#[test]
fn direct_and_track_plans_and_status_do_not_collect_obsolete_content() -> Result<()> {
    let fixture = Fixture::new();
    publish(&fixture, "r2", 1, false);
    let engine = fixture.engine();
    engine.initialise()?;
    engine.resolve_release("r2")?;
    let obsolete = safety::obsolete_cache(&engine, 0)?;
    fs::write(&obsolete, b"read-only control")?;
    assert_eq!(
        engine.plan(
            &fixture.config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new()
        )?["no_change"],
        false
    );
    assert_eq!(fs::read(&obsolete)?, b"read-only control");
    assert_eq!(
        engine.maybe_plan_track()?.context("track plan")?["no_change"],
        false
    );
    assert_eq!(fs::read(&obsolete)?, b"read-only control");
    engine.status()?;
    assert_eq!(fs::read(&obsolete)?, b"read-only control");
    assert!(fixture.host.calls.borrow().is_empty());
    assert!(!engine.state.path("journal.json")?.exists());
    Ok(())
}

#[test]
fn pending_reader_journal_blocks_direct_and_track_apply_before_collection() -> Result<()> {
    let fixture = Fixture::new();
    publish(&fixture, "r2", 1, false);
    let engine = fixture.engine();
    engine.initialise()?;
    let obsolete = safety::obsolete_cache(&engine, 0)?;
    fs::write(&obsolete, b"pending reader control")?;
    engine.state.write("reader-journal.json", &json!({}))?;
    assert!(
        engine
            .apply(
                &fixture.config.update_manifest_uri,
                &Request::default(),
                &BTreeMap::new()
            )
            .is_err()
    );
    assert_eq!(fs::read(&obsolete)?, b"pending reader control");
    assert!(engine.maybe_apply_track().is_err());
    assert_eq!(fs::read(&obsolete)?, b"pending reader control");
    assert!(fixture.host.calls.borrow().is_empty());
    assert!(!engine.state.path("journal.json")?.exists());
    Ok(())
}

#[test]
fn a_release_that_failed_health_is_not_handed_to_its_own_updater() -> Result<()> {
    use crate::host_update::{portable_handoff::release_updater, state::HeldRelease};
    let fixture = Fixture::new();
    super::rollback::rewrite_release(&fixture, "r2", |manifest, catalog, objects| {
        let mut pin = manifest["artifacts"]["studio"].clone();
        let uri = pin["uri"].as_str().unwrap();
        let object = uri
            .strip_prefix("gs://system-test-system-artifacts/")
            .unwrap();
        let copy = format!("{}/system-helper.tgz", object.rsplit_once('/').unwrap().0);
        objects.insert(copy.clone(), objects[object].clone());
        pin["uri"] = format!("gs://system-test-system-artifacts/{copy}").into();
        manifest["artifacts"]["system-helper"] = pin;
        let mut artifact = catalog["profile"]["artifacts"]["studio"].clone();
        artifact["archive"] = "system-helper.tgz".into();
        let foreign = if cfg!(target_arch = "aarch64") {
            "x86_64"
        } else {
            "arm64"
        };
        artifact["platform"]["architecture"] = foreign.into();
        catalog["profile"]["artifacts"]["system-helper"] = artifact;
    });
    publish(&fixture, "r2", 1, false);
    let engine = fixture.engine();
    let held = |catalog_sha256| {
        engine
            .state
            .write("held-release.json", &HeldRelease { catalog_sha256 })
    };
    held("0".repeat(64))?;
    let staged = release_updater(&engine).expect_err("another release's marker still stages");
    assert!(format!("{staged:#}").contains("native archive platform does not match this host"));
    let (_, resolved) = engine
        .track_release(Track::GeneralRelease, None)?
        .context("track")?;
    held(resolved.release.catalog.sha256)?;
    assert_eq!(release_updater(&engine)?, None);
    Ok(())
}
