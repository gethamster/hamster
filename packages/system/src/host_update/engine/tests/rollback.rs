use super::*;

#[test]
fn explicit_studio_rollback_restarts_only_studio() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    engine
        .apply(
            &fixture.config.update_manifest_uri,
            &Request {
                artifact: Some(("studio".into(), ArtifactKind::Application)),
            },
            &BTreeMap::new(),
        )
        .expect("update");
    fixture.host.calls.borrow_mut().clear();
    engine.rollback().expect("rollback");
    assert_eq!(
        *fixture.host.calls.borrow(),
        vec![vec!["studio".to_owned()]]
    );
    let selected = engine.state.selection().expect("selection");
    assert_eq!(selected.current.expect("current").release_id, "r1");
    assert_eq!(selected.highest_generation, 2);
}
#[test]
fn pending_journal_recovery_keeps_the_original_forward_mutation_scope() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    fixture.host.interrupt.set(true);
    let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        engine.apply(
            &fixture.config.update_manifest_uri,
            &Request {
                artifact: Some(("studio".into(), ArtifactKind::Application)),
            },
            &BTreeMap::new(),
        )
    }));
    assert!(interrupted.is_err());
    fixture.host.calls.borrow_mut().clear();
    engine.rollback().expect("recover");
    assert_eq!(
        *fixture.host.calls.borrow(),
        vec![vec!["studio".to_owned()]]
    );
    assert!(!engine.state.path("journal.json").expect("journal").exists());
}
#[test]
fn identical_previous_catalog_does_not_expand_empty_selection_to_all_services() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let mut selection = engine.initialise().expect("seed");
    selection.previous = selection.current.clone();
    engine
        .state
        .write("selection.json", &selection)
        .expect("receipt");
    let report = engine.rollback().expect("no change");
    assert_eq!(report["changed"], false);
    assert!(fixture.host.calls.borrow().is_empty());
    assert!(!engine.state.path("journal.json").expect("journal").exists());
    assert!(
        !engine
            .state
            .path("held-release.json")
            .expect("held")
            .exists()
    );
}

pub(super) fn rewrite_release(
    fixture: &Fixture,
    id: &str,
    edit: impl FnOnce(&mut Value, &mut Value, &mut BTreeMap<String, Vec<u8>>),
) {
    let key = SigningKey::from_bytes((&[11u8; 48]).into()).expect("fixture key");
    let mut objects = fixture.source.objects.borrow_mut();
    let envelope: Value = serde_json::from_slice(&objects[&format!("releases/{id}/manifest.json")])
        .expect("envelope");
    let mut manifest: Value = serde_json::from_slice(
        &STANDARD
            .decode(envelope["payload"].as_str().expect("payload"))
            .expect("base64"),
    )
    .expect("manifest");
    let mut catalog: Value =
        serde_json::from_slice(&objects[&format!("releases/{id}/catalog.json")]).expect("catalog");
    edit(&mut manifest, &mut catalog, &mut objects);
    let raw = serde_json::to_vec(&catalog).expect("catalog");
    manifest["catalog"]["sha256"] = format!("{:x}", Sha256::digest(&raw)).into();
    manifest["catalog"]["bytes"] = (raw.len() as u64).into();
    let signed = sign(&key, &manifest);
    objects.insert(format!("releases/{id}/catalog.json"), raw.clone());
    objects.insert(format!("releases/{id}/manifest.json"), signed.clone());
    if id == "r2" {
        objects.insert("channels/stable.json".into(), signed);
    } else {
        fs::write(fixture.config.catalog_path.clone(), raw).expect("baked catalog");
        fs::write(fixture.config.release_dir.join("manifest.json"), signed)
            .expect("baked envelope");
        for (name, pin) in manifest["artifacts"].as_object().expect("artifacts") {
            let filename = catalog["profile"]["artifacts"][name]["archive"]
                .as_str()
                .expect("filename");
            let object = pin["uri"]
                .as_str()
                .expect("uri")
                .strip_prefix("gs://system-test-system-artifacts/")
                .expect("bucket");
            fs::write(fixture.config.release_dir.join(filename), &objects[object])
                .expect("baked archive");
        }
        *fixture.host.catalog.borrow_mut() = catalog;
    }
}
fn node_fixture() -> Fixture {
    let fixture = Fixture::new();
    for id in ["r1", "r2"] {
        rewrite_release(&fixture, id, |manifest, catalog, objects| {
            for (name, kind, bytes) in [
                (
                    "node",
                    "dependency",
                    if id == "r1" {
                        b"node-one".as_slice()
                    } else {
                        b"node-two".as_slice()
                    },
                ),
                (
                    "clickstack",
                    "application",
                    if id == "r1" {
                        b"app-one".as_slice()
                    } else {
                        b"app-two".as_slice()
                    },
                ),
            ] {
                let sha = format!("{:x}", Sha256::digest(bytes));
                let source = if id == "r1" {
                    "c".repeat(40)
                } else {
                    "d".repeat(40)
                };
                catalog["profile"]["artifacts"][name] = json!({"archive":format!("{name}.tgz"),"sha256":sha,"bytes":bytes.len(),"sourceCommit":source,"platform":{"os":"linux","architecture":"x86_64"}});
                manifest["artifacts"][name] = json!({"kind":kind,"version":id,"uri":format!("gs://system-test-system-artifacts/releases/{id}/{name}.tgz"),"sha256":sha,"bytes":bytes.len(),"source_commit":source});
                objects.insert(format!("releases/{id}/{name}.tgz"), bytes.to_vec());
            }
            for name in ["clickstack-api", "clickstack-web"] {
                catalog["profile"]["services"][name] = json!({"artifact":"node","executable":"bin/node","arguments":[format!("{{artifact:clickstack}}/{name}.js")]});
            }
            catalog["order"] = json!(["database", "studio", "clickstack-api", "clickstack-web"]);
            let assets = catalog["profile"]["artifacts"]
                .as_object()
                .expect("artifacts")
                .values()
                .map(|item| {
                    (
                        item["archive"].as_str().expect("archive").to_owned(),
                        json!({"sha256":item["sha256"],"bytes":item["bytes"]}),
                    )
                })
                .collect::<serde_json::Map<_, _>>();
            catalog["applications"]["manifest"]["assets"] = assets.into();
        });
    }
    fixture
}
#[test]
fn changed_node_dependency_rollback_restarts_only_its_runtime_consumers() {
    let fixture = node_fixture();
    let engine = fixture.engine();
    engine
        .apply(
            &fixture.config.update_manifest_uri,
            &Request {
                artifact: Some(("node".into(), ArtifactKind::Dependency)),
            },
            &BTreeMap::new(),
        )
        .expect("dependency change");
    fixture.host.calls.borrow_mut().clear();
    engine.rollback().expect("reverse");
    assert_eq!(
        *fixture.host.calls.borrow(),
        vec![vec![
            "clickstack-api".to_owned(),
            "clickstack-web".to_owned()
        ]]
    );
}
#[test]
fn application_payload_rollback_includes_cross_artifact_node_consumers() {
    let fixture = node_fixture();
    let engine = fixture.engine();
    engine
        .apply(
            &fixture.config.update_manifest_uri,
            &Request {
                artifact: Some(("clickstack".into(), ArtifactKind::Application)),
            },
            &BTreeMap::new(),
        )
        .expect("application payload");
    fixture.host.calls.borrow_mut().clear();
    engine.rollback().expect("reverse");
    assert_eq!(
        *fixture.host.calls.borrow(),
        vec![vec![
            "clickstack-api".to_owned(),
            "clickstack-web".to_owned()
        ]]
    );
}
#[test]
fn global_configuration_rollback_restarts_the_complete_declared_catalog() {
    let fixture = Fixture::new();
    rewrite_release(
        &fixture,
        "r2",
        |_, catalog, _| {
            catalog["files"] =
                json!([{"path":"config/updated.json","content":"safe-config","overwrite":true}])
        },
    );
    let engine = fixture.engine();
    engine
        .apply(
            &fixture.config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new(),
        )
        .expect("global update");
    fixture.host.calls.borrow_mut().clear();
    engine.rollback().expect("reverse");
    assert_eq!(
        *fixture.host.calls.borrow(),
        vec![vec!["database".to_owned(), "studio".to_owned()]]
    );
}
#[test]
fn unsupported_topology_removal_is_held_before_journal_or_service_mutation() {
    let fixture = Fixture::new();
    rewrite_release(&fixture, "r2", |_, catalog, _| {
        catalog["profile"]["services"]["new-service"] = json!({"artifact":"studio","arguments":[]});
        catalog["order"] = json!(["database", "studio", "new-service"]);
    });
    let engine = fixture.engine();
    engine
        .apply(
            &fixture.config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new(),
        )
        .expect("added service");
    fixture.host.calls.borrow_mut().clear();
    assert!(engine.rollback().is_err());
    assert!(fixture.host.calls.borrow().is_empty());
    assert!(!engine.state.path("journal.json").expect("journal").exists());
    assert!(
        !engine
            .state
            .path("held-release.json")
            .expect("held")
            .exists()
    );
}
#[test]
fn tampered_previous_receipt_and_changed_actual_catalog_are_held_before_mutation() {
    for changed_actual in [false, true] {
        let fixture = Fixture::new();
        let engine = fixture.engine();
        engine
            .apply(
                &fixture.config.update_manifest_uri,
                &Request::default(),
                &BTreeMap::new(),
            )
            .expect("update");
        fixture.host.calls.borrow_mut().clear();
        if changed_actual {
            fixture.host.catalog.borrow_mut()["profile"]["artifacts"]["studio"]["sha256"] =
                "0".repeat(64).into();
        } else {
            let mut selected = engine.state.selection().expect("selection");
            selected.previous.as_mut().expect("previous").catalog["profile"]["services"]["studio"]
                ["arguments"] = json!(["untrusted"]);
            engine
                .state
                .write("selection.json", &selected)
                .expect("tamper");
        }
        assert!(engine.rollback().is_err());
        assert!(fixture.host.calls.borrow().is_empty());
        assert!(!engine.state.path("journal.json").expect("journal").exists());
        assert!(
            !engine
                .state
                .path("held-release.json")
                .expect("held")
                .exists()
        );
    }
}
#[test]
fn signed_schema_requirements_and_incompatible_current_release_hold_reverse() {
    let fixture = Fixture::new();
    rewrite_release(&fixture, "r1", |manifest, _, _| {
        manifest["compatibility"]["store_schema_ranges"] = json!({"unobserved":{"min":1,"max":1}})
    });
    let engine = fixture.engine();
    engine
        .apply(
            &fixture.config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new(),
        )
        .expect("forward compatible");
    fixture.host.calls.borrow_mut().clear();
    assert!(engine.rollback().is_err());
    assert!(fixture.host.calls.borrow().is_empty());
    assert!(!engine.state.path("journal.json").expect("journal").exists());
    let fixture = Fixture::new();
    let engine = fixture.engine();
    engine
        .apply(
            &fixture.config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new(),
        )
        .expect("update");
    fixture.host.calls.borrow_mut().clear();
    let mut selected = engine.state.selection().expect("selection");
    selected
        .current
        .as_mut()
        .expect("current")
        .backward_compatible = false;
    engine
        .state
        .write("selection.json", &selected)
        .expect("receipt");
    assert!(engine.rollback().is_err());
    assert!(fixture.host.calls.borrow().is_empty());
}

#[test]
fn identical_selection_requires_health_and_preserves_the_generation_floor() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let mut selected = engine.initialise().expect("seed");
    selected.previous = selected.current.clone();
    selected.highest_generation = 9;
    engine
        .state
        .write("selection.json", &selected)
        .expect("receipt");
    fixture.host.stopped.set(true);
    assert!(engine.rollback().is_err());
    assert!(fixture.host.calls.borrow().is_empty());
    assert_eq!(
        engine
            .state
            .selection()
            .expect("selection")
            .highest_generation,
        9
    );
    assert!(!engine.state.path("journal.json").expect("journal").exists());
}

#[test]
fn a_receipt_cannot_override_signed_current_backward_compatibility() {
    let fixture = Fixture::new();
    rewrite_release(&fixture, "r2", |manifest, _, _| {
        manifest["compatibility"]["backward_compatible"] = false.into();
    });
    let engine = fixture.engine();
    let mut selected = engine.initialise().expect("seed");
    let resolved = engine.resolve_release("r2").expect("signed release");
    let mut current = Applied::from_release(&resolved.release, resolved.catalog.clone());
    current.backward_compatible = true;
    selected.previous = selected.current;
    selected.current = Some(current);
    selected.highest_generation = 2;
    engine
        .state
        .write("selection.json", &selected)
        .expect("receipt");
    *fixture.host.catalog.borrow_mut() = resolved.catalog;
    assert!(engine.rollback().is_err());
    assert!(fixture.host.calls.borrow().is_empty());
    assert!(!engine.state.path("journal.json").expect("journal").exists());
}

#[test]
fn ordinary_restore_collects_obsolete_content_and_reports_cleanup_holds() -> Result<()> {
    for held in [false, true] {
        let fixture = Fixture::new();
        let engine = fixture.engine();
        let initial = engine.initialise()?.current.context("initial selection")?;
        stage::catalog(
            &fixture.source,
            &engine.state,
            &initial.catalog,
            &initial.artifacts,
            &fixture.config.release_dir,
        )?;
        engine.apply(
            &fixture.config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new(),
        )?;
        let roots = safety::retained_roots(&engine)?;
        let obsolete = if held {
            let path = engine.state.path("cache")?.join("unknown-owner");
            fs::write(&path, b"unowned")?;
            path
        } else {
            safety::obsolete_cache(&engine, 4096)?
        };
        let result = engine.rollback()?;
        assert_eq!(result["status"], "ready");
        assert_eq!(result["rolled_back_to"], "r1");
        assert_eq!(engine.host.health()?["healthy"], true);
        if held {
            assert!(result["cleanup_held"].is_string());
            assert_eq!(fs::read(obsolete)?, b"unowned");
        } else {
            assert!(result["cleanup_held"].is_null());
            assert!(!obsolete.exists());
        }
        safety::assert_preserved(&roots);
        assert!(!engine.state.path("journal.json")?.exists());
        engine.initialise()?;
    }
    Ok(())
}

#[test]
fn migrated_sandbox_rollback_is_refused_before_stopping_services() {
    let fixture = Fixture::new();
    rewrite_release(&fixture, "r2", |_, catalog, _| {
        catalog["initialise"] = json!([{
            "service": "sandbox-owner", "artifact": "system-helper", "executable": "bin/system",
            "arguments": ["sandbox", "migrate-keys"],
            "unlessExists": "config/sandbox/p384-key-migration-complete"
        }]);
    });
    let engine = fixture.engine();
    engine
        .apply(
            &fixture.config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new(),
        )
        .expect("forward key migration");
    let before = serde_json::to_value(engine.state.selection().unwrap()).unwrap();
    fixture.host.calls.borrow_mut().clear();
    let error = engine
        .rollback()
        .expect_err("legacy rollback must be refused");
    assert!(error.to_string().contains("sandbox key migration forbids"));
    assert!(fixture.host.calls.borrow().is_empty(), "no service stopped");
    assert_eq!(
        serde_json::to_value(engine.state.selection().unwrap()).unwrap(),
        before
    );
    assert!(!engine.state.path("journal.json").unwrap().exists());
    assert!(!engine.state.path("held-release.json").unwrap().exists());
}

#[test]
fn failed_migration_keeps_new_key_format_and_recovery_journal() {
    let fixture = Fixture::new();
    rewrite_release(&fixture, "r2", |_, catalog, _| {
        catalog["initialise"] = json!([{
            "service": "sandbox-owner", "artifact": "system-helper", "executable": "bin/system",
            "arguments": ["sandbox", "migrate-keys"],
            "unlessExists": "config/sandbox/p384-key-migration-complete"
        }]);
    });
    let engine = fixture.engine();
    fixture.host.fail.set(true);
    let error = engine
        .apply(
            &fixture.config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new(),
        )
        .expect_err("failed readiness requires forward recovery");
    assert!(error.to_string().contains("journal retained"));
    assert_eq!(
        fixture.host.calls.borrow().len(),
        1,
        "no legacy recovery launch"
    );
    let installed = fixture.host.catalog.borrow().clone();
    assert!(engine.state.path("journal.json").unwrap().exists());
    fixture.host.fail.set(true);
    let error = engine
        .rollback()
        .expect_err("pending recovery cannot undo migrated keys");
    assert!(error.to_string().contains("journal retained"), "{error:#}");
    assert_eq!(fixture.host.calls.borrow().len(), 2, "one forward retry");
    assert_eq!(*fixture.host.catalog.borrow(), installed);
    assert!(engine.state.path("journal.json").unwrap().exists());
    let recovered = engine.rollback().expect("forward recovery");
    assert_eq!(recovered["status"], "ready");
    assert_eq!(fixture.host.calls.borrow().len(), 3);
    assert_eq!(*fixture.host.catalog.borrow(), installed);
    let selection = engine.state.selection().unwrap();
    assert_eq!(selection.current.unwrap().release_id, "r2");
    assert!(!engine.state.path("journal.json").unwrap().exists());
}
