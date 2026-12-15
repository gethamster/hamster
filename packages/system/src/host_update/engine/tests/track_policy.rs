use super::*;
use crate::release_tracks::Track;

fn protect(fixture: &mut Fixture) -> Result<()> {
    super::tracks::publish(fixture, "r1", 1, false);
    fixture.engine().poll()?;
    fixture.config.general_release_only = true;
    fixture.config.initial_track = Some(Track::GeneralRelease);
    Ok(())
}

#[test]
fn protected_track_rejects_preview_and_unqualified_updates_without_state_changes() -> Result<()> {
    let mut fixture = Fixture::new();
    protect(&mut fixture)?;
    let engine = fixture.engine();
    let before = serde_json::to_value(engine.state.selection()?)?;
    for track in [Track::DeveloperPreview, Track::EarlyRelease] {
        assert!(engine.select_track(track).is_err());
    }
    assert!(
        engine
            .apply(
                &fixture.config.update_manifest_uri,
                &Request::default(),
                &BTreeMap::new()
            )
            .is_err()
    );
    assert!(engine.pin("studio", Some("r2")).is_err());
    assert!(engine.install_reader("r2", None).is_err());
    assert_eq!(serde_json::to_value(engine.state.selection()?)?, before);
    assert!(fixture.host.calls.borrow().is_empty());
    Ok(())
}

#[test]
fn protected_background_control_rejects_preview_even_when_general_is_saved() -> Result<()> {
    let mut fixture = Fixture::new();
    protect(&mut fixture)?;
    let engine = fixture.engine();
    let before = serde_json::to_value(engine.state.selection()?)?;
    for channel in ["developer-preview", "early-release", "candidate", "unknown"] {
        fixture.source.objects.borrow_mut().insert(
            "control/runtime/tenant/desired.json".into(),
            serde_json::to_vec(
                &json!({"schema_version":1,"generation":2,"channel":channel,"paused":false}),
            )?,
        );
        assert!(engine.poll().is_err(), "{channel}");
        assert_eq!(serde_json::to_value(engine.state.selection()?)?, before);
    }
    assert!(fixture.host.calls.borrow().is_empty());
    Ok(())
}

#[test]
fn protected_background_general_advances_without_reinterpreting_legacy_state() -> Result<()> {
    let mut fixture = Fixture::new();
    fixture.engine().initialise()?;
    fixture.config.general_release_only = true;
    let before = serde_json::to_value(fixture.engine().state.selection()?)?;
    super::tracks::publish(&fixture, "r2", 2, false);
    assert!(
        fixture
            .engine()
            .select_track(Track::GeneralRelease)
            .is_err()
    );
    assert_eq!(
        serde_json::to_value(fixture.engine().state.selection()?)?,
        before
    );
    fixture.config.general_release_only = false;
    protect(&mut fixture)?;
    super::tracks::publish(&fixture, "r2", 2, false);
    assert_eq!(fixture.engine().poll()?["status"], "ready");
    assert_eq!(fixture.engine().status()?["current"]["release_id"], "r2");
    Ok(())
}

#[test]
fn protected_snapshot_must_be_published_as_general_not_just_signed() -> Result<()> {
    let mut fixture = Fixture::new();
    protect(&mut fixture)?;
    let general = super::tracks::publish(&fixture, "r1", 1, false);
    let mut candidate = super::tracks::publish(&fixture, "r2", 2, true);
    candidate["tracks"]["general-release"] = general["tracks"]["general-release"].clone();
    let parsed = crate::release_tracks::Manifest::parse(&serde_json::to_vec(&candidate)?)?;
    let digest = parsed.tracks[&Track::DeveloperPreview].digest()?;
    let key = SigningKey::from_bytes((&[11u8; 48]).into())?;
    fixture.source.objects.borrow_mut().insert(
        format!("releases/tracks/{digest}.json"),
        sign(&key, &candidate),
    );
    fixture.source.objects.borrow_mut().insert("control/runtime/tenant/desired.json".into(),
        serde_json::to_vec(&json!({"schema_version":1,"generation":2,"channel":"general-release","candidate_digest":digest,"paused":false}))?);
    assert_eq!(fixture.engine().poll()?["status"], "held");
    assert_eq!(fixture.engine().status()?["current"]["release_id"], "r1");
    assert!(fixture.host.calls.borrow().is_empty());
    Ok(())
}

#[test]
fn protected_firstboot_records_qualified_general_and_rejects_preview_before_state() -> Result<()> {
    let mut fixture = Fixture::new();
    fixture.config.general_release_only = true;
    fixture.config.initial_track = Some(Track::DeveloperPreview);
    super::tracks::publish(&fixture, "r1", 1, false);
    assert!(
        crate::host_update::prepare_initial_catalog(
            &fixture.config,
            &fixture.source,
            &fixture.host
        )
        .is_err()
    );
    assert!(!fixture.config.state_dir.exists());
    fixture.config.initial_track = Some(Track::GeneralRelease);
    let catalog = crate::host_update::prepare_initial_catalog(
        &fixture.config,
        &fixture.source,
        &fixture.host,
    )?
    .context("catalog")?;
    *fixture.host.catalog.borrow_mut() = serde_json::from_slice(&fs::read(catalog)?)?;
    crate::host_update::record_initial_catalog(&fixture.config, &fixture.source, &fixture.host)?;
    fixture.engine().initialise()?;
    assert_eq!(
        fixture.engine().status()?["current"]["track"],
        "general-release"
    );
    Ok(())
}

#[test]
fn protected_adoption_rejects_independent_reader_outside_general() -> Result<()> {
    let mut fixture = Fixture::new();
    protect(&mut fixture)?;
    let engine = fixture.engine();
    let selection = engine.state.selection()?;
    engine.state.write(
        "reader.json",
        &json!({
            "schema_version":1,"release_id":"r1",
            "artifact":selection.current.as_ref().context("current")?.artifacts["studio"]
        }),
    )?;
    assert!(engine.initialise().is_err());
    assert_eq!(
        serde_json::to_value(engine.state.selection()?)?,
        serde_json::to_value(selection)?
    );
    assert!(fixture.host.calls.borrow().is_empty());
    Ok(())
}

#[test]
fn protected_settings_reports_denial_and_preserves_selection() -> Result<()> {
    use crate::update_settings::{self as wire, Action};
    let mut fixture = Fixture::new();
    protect(&mut fixture)?;
    fixture.config.settings_updates_enabled = true;
    fs::create_dir_all(fixture.config.state_dir.join("data"))?;
    let inbox = wire::inbox(&fixture.config.state_dir)?;
    let engine = fixture.engine();
    let before = serde_json::to_value(engine.state.selection()?)?;
    for track in [Track::DeveloperPreview, Track::EarlyRelease] {
        wire::write(
            &inbox,
            "request.json",
            &wire::Request {
                id: uuid::Uuid::new_v4(),
                action: Action::Track { track },
            },
            true,
        )?;
        assert_eq!(engine.poll()?["status"], "failed");
        let status = wire::read::<wire::Status>(&inbox, "status.json")?.context("status")?;
        assert!(
            status
                .error
                .context("denial")?
                .contains("only general-release")
        );
        assert_eq!(serde_json::to_value(engine.state.selection()?)?, before);
    }
    assert!(fixture.host.calls.borrow().is_empty());
    Ok(())
}
