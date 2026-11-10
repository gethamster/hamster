use super::*;
#[path = "fixture.rs"]
mod fixture;
use fixture::Fixture;
#[test]
fn reader_version_cannot_go_backwards_or_change_contents() {
    let pin = ArtifactPin {
        kind: crate::host_update::model::ArtifactKind::Application,
        version: "0.1.4".into(),
        uri: "gs://test-system-artifacts/releases/r/helper.tgz".into(),
        sha256: "a".repeat(64),
        bytes: 10,
        source_commit: "b".repeat(40),
    };
    assert!(compatible_upgrade(&pin, &pin).unwrap());
    let older = ArtifactPin {
        version: "0.1.3".into(),
        ..pin.clone()
    };
    assert!(!compatible_upgrade(&older, &pin).unwrap());
    let changed = ArtifactPin {
        sha256: "c".repeat(64),
        ..pin.clone()
    };
    assert!(compatible_upgrade(&changed, &pin).is_err());
}

#[test]
fn reader_upgrade_preserves_installed_catalog_pins_and_pause_settings() -> Result<()> {
    let f = Fixture::new();
    f.enable_track()?;
    let engine = f.engine();
    let before = fs::read(engine.state.path("selection.json")?)?;
    let settings = fs::read(engine.state.path("settings.json")?)?;
    let cache = engine.state.path("cache")?;
    fs::create_dir_all(&cache)?;
    let obsolete = cache.join("f".repeat(64));
    fs::write(&obsolete, b"reader does not own collection")?;
    let report = engine.install_reader("next", Some(&"a".repeat(40)))?;
    assert_eq!(report["reader_version"], "0.1.6");
    assert_eq!(fs::read(&obsolete)?, b"reader does not own collection");
    assert_eq!(fs::read(engine.state.path("selection.json")?)?, before);
    assert_eq!(fs::read(engine.state.path("settings.json")?)?, settings);
    assert_eq!(
        engine.host.installed()?,
        engine.state.selection()?.current.unwrap().catalog
    );
    assert_eq!(
        engine.state.selection()?.current.unwrap().artifacts,
        f.old.artifacts
    );
    assert_eq!(engine.controller_catalog()?, f.next_catalog);
    assert_eq!(f.host.calls.borrow().len(), 1);
    assert_eq!(
        fs::read_dir(f.config.state_dir.join("artifacts"))?.count(),
        1,
        "only the reader archive is prepared"
    );
    assert!(!engine.reader_may_change_to(f.old.artifacts.get("system-helper"))?);
    let references = engine.reader_references()?;
    assert_eq!(references.len(), 1);
    assert_eq!(references[0].1, f.next.artifacts["system-helper"]);
    engine.status()?;
    assert_eq!(fs::read(&obsolete)?, b"reader does not own collection");
    assert!(
        plan::build(
            &f.next,
            &f.next_catalog,
            &engine.state.selection()?,
            &engine.host.installed()?,
            &Request::default()
        )
        .is_err(),
        "reader installation must not authorize owner migration"
    );
    Ok(())
}

#[test]
fn interrupted_reader_activation_resumes_and_stays_new_after_restart() -> Result<()> {
    let f = Fixture::new();
    f.host.fail.set(true);
    let engine = f.engine();
    let before = fs::read(engine.state.path("selection.json")?)?;
    assert!(engine.install_reader("next", None).is_err());
    assert!(engine.state.path(JOURNAL)?.is_file());
    drop(engine);
    let restarted = f.engine();
    assert_eq!(restarted.controller_catalog()?, f.next_catalog);
    restarted.install_reader("next", None)?;
    assert!(!restarted.state.path(JOURNAL)?.exists());
    assert_eq!(fs::read(restarted.state.path("selection.json")?)?, before);
    assert_eq!(f.host.calls.borrow().len(), 2);
    let roots = [
        restarted.state.path(RECORD)?,
        restarted.state.path("release-next.json")?,
        restarted.state.path("cache")?.join(&f.next.catalog.sha256),
        restarted
            .state
            .path("cache")?
            .join(&f.next.artifacts["system-helper"].sha256),
    ]
    .into_iter()
    .map(|path| {
        let bytes = fs::read(&path)
            .unwrap_or_else(|error| panic!("required reader root {}: {error}", path.display()));
        (path, bytes)
    })
    .collect::<Vec<_>>();
    restarted.cleanup()?;
    assert!(restarted.state.path(RECORD)?.is_file());
    assert!(
        f.config
            .state_dir
            .join("artifacts")
            .join(&f.next.artifacts["system-helper"].sha256)
            .is_dir()
    );
    for (path, bytes) in &roots {
        assert_eq!(&fs::read(path)?, bytes, "{}", path.display());
    }
    assert_eq!(f.engine().controller_catalog()?, f.next_catalog);
    Ok(())
}

#[test]
fn pending_reader_operation_cannot_be_replaced_by_another_release() -> Result<()> {
    let f = Fixture::new();
    f.publish_future();
    f.host.fail.set(true);
    let engine = f.engine();
    assert!(engine.install_reader("next", None).is_err());
    assert!(
        engine
            .install_reader("future", None)
            .unwrap_err()
            .to_string()
            .contains("resume the pending reader installation")
    );
    assert!(engine.state.path(JOURNAL)?.exists());
    engine.install_reader("next", None)?;
    assert!(!engine.state.path(JOURNAL)?.exists());
    Ok(())
}

#[test]
fn signature_source_and_explicit_source_fail_before_reader_intent() -> Result<()> {
    let wrong_source = "b".repeat(40);
    for mode in ["signature", "source", "expected"] {
        let f = Fixture::new();
        if mode == "signature" {
            f.source
                .objects
                .borrow_mut()
                .get_mut("releases/next/manifest.json")
                .unwrap()[0] = b'!';
        }
        if mode == "source" {
            f.signed_source_mismatch();
        }
        let engine = f.engine();
        let before = fs::read(engine.state.path("selection.json")?)?;
        assert!(
            engine
                .install_reader(
                    "next",
                    if mode == "expected" {
                        Some(wrong_source.as_str())
                    } else {
                        None
                    }
                )
                .is_err(),
            "accepted {mode}"
        );
        assert!(!engine.state.path(RECORD)?.exists());
        assert!(!engine.state.path(JOURNAL)?.exists());
        assert_eq!(fs::read(engine.state.path("selection.json")?)?, before);
        assert!(f.host.calls.borrow().is_empty());
    }
    Ok(())
}

#[test]
fn installed_reader_cannot_be_replaced_by_older_selected_helper() -> Result<()> {
    let f = Fixture::new();
    let engine = f.engine();
    engine.install_reader("next", None)?;
    assert!(engine.install_reader("old", None).is_err());
    assert_eq!(engine.controller_catalog()?, f.next_catalog);
    assert_eq!(f.host.calls.borrow().len(), 1);
    Ok(())
}

#[test]
fn signed_legacy_linux_reader_upgrades_without_accepting_unknown_versions() -> Result<()> {
    let f = Fixture::legacy();
    let engine = f.engine();
    let prior = &f.old.artifacts["system-helper"];
    assert_eq!(installed_version(prior)?, Version::new(0, 1, 2));
    for changed in [
        ArtifactPin {
            version: "git-unknown".into(),
            ..prior.clone()
        },
        ArtifactPin {
            source_commit: "b".repeat(40),
            ..prior.clone()
        },
        ArtifactPin {
            sha256: "c".repeat(64),
            ..prior.clone()
        },
        ArtifactPin {
            bytes: 42,
            ..prior.clone()
        },
    ] {
        assert!(compatible_upgrade(&f.next.artifacts["system-helper"], &changed).is_err());
    }
    let before = fs::read(engine.state.path("selection.json")?)?;
    engine.install_reader("next", None)?;
    assert_eq!(fs::read(engine.state.path("selection.json")?)?, before);
    assert_eq!(engine.controller_catalog()?, f.next_catalog);
    Ok(())
}

#[test]
fn interrupted_reader_download_holds_controller_until_same_operation_resumes() -> Result<()> {
    let f = Fixture::new();
    let archive = f
        .source
        .objects
        .borrow_mut()
        .remove("releases/next/helper.tgz")
        .unwrap();
    let engine = f.engine();
    let before = fs::read(engine.state.path("selection.json")?)?;
    assert!(engine.install_reader("next", None).is_err());
    assert!(engine.state.path(JOURNAL)?.is_file());
    assert!(!engine.state.path(RECORD)?.exists());
    drop(engine);
    let restarted = f.engine();
    assert!(
        restarted
            .controller_catalog()
            .unwrap_err()
            .to_string()
            .contains("resume the pending reader")
    );
    assert_eq!(restarted.status()?["recovery_required"], true);
    assert_eq!(fs::read(restarted.state.path("selection.json")?)?, before);
    assert!(f.host.calls.borrow().is_empty());
    f.source
        .objects
        .borrow_mut()
        .insert("releases/next/helper.tgz".into(), archive);
    restarted.install_reader("next", None)?;
    assert!(!restarted.state.path(JOURNAL)?.exists());
    assert_eq!(restarted.controller_catalog()?, f.next_catalog);
    Ok(())
}
