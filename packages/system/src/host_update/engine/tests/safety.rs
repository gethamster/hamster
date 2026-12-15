use super::*;
fn rewrite(
    fixture: &Fixture,
    edit: impl FnOnce(&mut Value, &mut Value, &mut BTreeMap<String, Vec<u8>>),
) {
    let key = SigningKey::from_bytes((&[11u8; 48]).into()).expect("key");
    let mut objects = fixture.source.objects.borrow_mut();
    let envelope: Value =
        serde_json::from_slice(&objects["channels/stable.json"]).expect("envelope");
    let mut manifest: Value = serde_json::from_slice(
        &STANDARD
            .decode(envelope["payload"].as_str().expect("payload"))
            .expect("base64"),
    )
    .expect("manifest");
    let mut catalog: Value =
        serde_json::from_slice(&objects["releases/r2/catalog.json"]).expect("catalog");
    edit(&mut manifest, &mut catalog, &mut objects);
    let bytes = serde_json::to_vec(&catalog).expect("catalog");
    manifest["catalog"]["sha256"] = format!("{:x}", Sha256::digest(&bytes)).into();
    manifest["catalog"]["bytes"] = (bytes.len() as u64).into();
    let envelope = sign(&key, &manifest);
    objects.insert("releases/r2/catalog.json".into(), bytes);
    objects.insert("releases/r2/manifest.json".into(), envelope.clone());
    objects.insert("channels/stable.json".into(), envelope);
}
#[test]
fn dependency_update_restarts_only_the_dependency_and_manual_rollback_is_healthy() {
    let fixture = Fixture::new();
    rewrite(&fixture, |manifest, catalog, objects| {
        let bytes = b"database-updated".to_vec();
        let sha = format!("{:x}", Sha256::digest(&bytes));
        for item in [
            &mut manifest["artifacts"]["postgresql"],
            &mut catalog["profile"]["artifacts"]["postgresql"],
        ] {
            item["sha256"] = sha.clone().into();
            item["bytes"] = (bytes.len() as u64).into();
        }
        manifest["artifacts"]["postgresql"]["version"] = "17.1".into();
        objects.insert("releases/r2/pg.tgz".into(), bytes);
    });
    let engine = fixture.engine();
    let request = Request {
        artifact: Some(("postgresql".into(), ArtifactKind::Dependency)),
    };
    engine
        .apply(
            &fixture.config.update_manifest_uri,
            &request,
            &BTreeMap::new(),
        )
        .expect("dependency update");
    assert_eq!(
        *fixture.host.calls.borrow(),
        vec![vec!["database".to_owned()]]
    );
    let current = engine
        .state
        .selection()
        .expect("selection")
        .current
        .expect("current");
    assert_eq!(current.artifacts["studio"].version, "r1");
    assert_eq!(current.artifacts["postgresql"].version, "17.1");
    engine.rollback().expect("manual rollback");
    assert_eq!(
        engine
            .state
            .selection()
            .expect("selection")
            .current
            .expect("current")
            .release_id,
        "r1"
    );
    assert_eq!(fixture.host.health().expect("health")["healthy"], true);
}
#[test]
fn corrupted_download_and_unsupported_schema_are_held_before_restart() {
    let fixture = Fixture::new();
    fixture
        .source
        .objects
        .borrow_mut()
        .insert("releases/r2/studio.tgz".into(), b"wrong-bits".to_vec());
    let engine = fixture.engine();
    assert!(
        engine
            .apply(
                &fixture.config.update_manifest_uri,
                &Request::default(),
                &BTreeMap::new()
            )
            .is_err()
    );
    assert!(fixture.host.calls.borrow().is_empty());
    assert!(!engine.state.path("journal.json").expect("path").exists());
    let fixture = Fixture::new();
    rewrite(&fixture, |manifest, _, _| {
        manifest["compatibility"]["store_schema_ranges"] = json!({"horde":{"min":2,"max":11}});
    });
    let engine = fixture.engine();
    assert!(
        engine
            .apply(
                &fixture.config.update_manifest_uri,
                &Request::default(),
                &BTreeMap::new()
            )
            .is_err()
    );
    assert!(fixture.host.calls.borrow().is_empty());
    let fixture = Fixture::new();
    rewrite(&fixture, |manifest, _, _| {
        manifest["compatibility"]["backward_compatible"] = false.into();
    });
    assert!(
        fixture
            .engine()
            .apply(
                &fixture.config.update_manifest_uri,
                &Request::default(),
                &BTreeMap::new()
            )
            .is_err()
    );
    assert!(fixture.host.calls.borrow().is_empty());
}
#[test]
fn receipt_catalog_tampering_cannot_reach_host_apply() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let mut selection = engine.initialise().expect("seed");
    selection.current.as_mut().expect("current").catalog["profile"]["services"]["studio"]["arguments"] =
        json!(["injected"]);
    engine
        .state
        .write("selection.json", &selection)
        .expect("tamper");
    assert!(
        engine
            .apply(
                &fixture.config.update_manifest_uri,
                &Request::default(),
                &BTreeMap::new()
            )
            .is_err()
    );
    assert!(fixture.host.calls.borrow().is_empty());
}
#[test]
fn polling_reports_version_identity_and_rejects_candidate_outside_canary() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let key = "control/runtime/tenant/desired.json";
    let desired =
        json!({"schema_version":1,"generation":5,"channel":"stable","paused":false,"pins":{}});
    fixture
        .source
        .objects
        .borrow_mut()
        .insert(key.into(), serde_json::to_vec(&desired).expect("desired"));
    assert_eq!(engine.poll().expect("poll")["status"], "ready");
    let report = engine
        .observed(
            "ready",
            "1234",
            "https://www.googleapis.com/compute/v1/projects/system-test/global/images/image",
        )
        .expect("observed");
    assert_eq!(report["applied_generation"], 5);
    assert_eq!(report["artifacts"]["studio"], "r2");
    assert_eq!(report["installation_id"], fixture.config.installation_id);
    assert!(
        report["health"]
            .as_object()
            .expect("health")
            .values()
            .all(|v| v == true)
    );
    let status = engine.status().expect("status");
    assert!(status.get("catalog").is_none());
    assert!(engine.observed("ready", "not-gce-id", "image").is_err());
    let mut stale = desired.clone();
    stale["generation"] = 4.into();
    fixture
        .source
        .objects
        .borrow_mut()
        .insert(key.into(), serde_json::to_vec(&stale).expect("stale"));
    assert!(engine.poll().is_err());
    let mut candidate = desired;
    candidate["channel"] = "candidate".into();
    fixture.source.objects.borrow_mut().insert(
        key.into(),
        serde_json::to_vec(&candidate).expect("candidate"),
    );
    assert!(engine.poll().is_err());
}
#[test]
fn resume_reconciles_the_desired_release_before_acknowledging() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let key = "control/runtime/tenant/desired.json";
    let mut desired = json!({"schema_version":1,"generation":1,"channel":"stable","paused":false,"pins":{},"maintenance":{"operation_id":"replacement","action":"quiesce"}});
    fixture
        .source
        .objects
        .borrow_mut()
        .insert(key.into(), serde_json::to_vec(&desired).expect("desired"));
    engine.poll().expect("quiesce");
    assert_eq!(
        engine
            .state
            .selection()
            .expect("state")
            .current
            .expect("current")
            .release_id,
        "r1"
    );
    desired["maintenance"]["action"] = "resume".into();
    desired["generation"] = 2.into();
    fixture
        .source
        .objects
        .borrow_mut()
        .insert(key.into(), serde_json::to_vec(&desired).expect("desired"));
    engine.poll().expect("resume");
    assert_eq!(
        engine
            .state
            .selection()
            .expect("state")
            .current
            .expect("current")
            .release_id,
        "r2"
    );
    assert_eq!(
        engine.observed("ready", "1234", "image").expect("observed")["applied_generation"],
        2
    );
}
#[test]
fn a_different_replacement_operation_cannot_resume_and_failed_health_stays_quiesced() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let key = "control/runtime/tenant/desired.json";
    let mut desired = json!({"schema_version":1,"generation":1,"channel":"stable","paused":false,"pins":{},"maintenance":{"operation_id":"replacement","action":"quiesce"}});
    fixture
        .source
        .objects
        .borrow_mut()
        .insert(key.into(), serde_json::to_vec(&desired).expect("desired"));
    engine.poll().expect("quiesce");
    desired["maintenance"] = json!({"operation_id":"other","action":"resume"});
    fixture
        .source
        .objects
        .borrow_mut()
        .insert(key.into(), serde_json::to_vec(&desired).expect("desired"));
    assert!(engine.poll().is_err());
    assert!(fixture.host.stopped.get());
    desired["maintenance"]["operation_id"] = "replacement".into();
    fixture.host.fail.set(true);
    fixture
        .source
        .objects
        .borrow_mut()
        .insert(key.into(), serde_json::to_vec(&desired).expect("desired"));
    assert!(engine.poll().is_err());
    assert!(engine.state.path("quiesced.json").expect("marker").exists());
    assert!(fixture.host.stopped.get());
}
#[test]
fn plan_and_pin_validation_do_not_restart_services() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let plan = engine
        .plan(
            &fixture.config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new(),
        )
        .expect("plan");
    assert_eq!(plan["services"], json!(["studio"]));
    assert!(plan.get("catalog").is_none());
    assert!(fixture.host.calls.borrow().is_empty());
    assert!(engine.pin("missing", Some("r1")).is_err());
    assert!(engine.pin("studio", Some("missing")).is_err());
    assert!(engine.rollback().is_err());
    let mut desired =
        json!({"schema_version":1,"generation":1,"channel":"stable","paused":false,"pins":{}});
    desired["channel"] = "unknown".into();
    assert!(
        serde_json::from_value::<Desired>(desired)
            .expect("desired")
            .validate()
            .is_err()
    );
}

#[test]
fn paused_replacement_preserves_application_selection() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let key = "control/runtime/tenant/desired.json";
    let mut desired = json!({"schema_version":1,"generation":1,"channel":"stable","paused":true,"pins":{},"maintenance":{"operation_id":"replacement","action":"quiesce"}});
    fixture
        .source
        .objects
        .borrow_mut()
        .insert(key.into(), serde_json::to_vec(&desired).expect("desired"));
    engine.poll().expect("quiesce");
    desired["maintenance"]["action"] = "resume".into();
    desired["generation"] = 2.into();
    fixture
        .source
        .objects
        .borrow_mut()
        .insert(key.into(), serde_json::to_vec(&desired).expect("desired"));
    engine.poll().expect("resume");
    assert_eq!(
        engine
            .state
            .selection()
            .expect("state")
            .current
            .expect("current")
            .release_id,
        "r1"
    );
    assert!(!fixture.host.stopped.get());
}

#[test]
fn cached_verified_rollback_works_when_release_storage_is_unavailable() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    engine
        .apply(
            &fixture.config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new(),
        )
        .expect("apply");
    fixture.source.objects.borrow_mut().clear();
    engine.rollback().expect("offline cached rollback");
    assert_eq!(
        engine
            .state
            .selection()
            .expect("state")
            .current
            .expect("current")
            .release_id,
        "r1"
    );
}

#[test]
fn failed_release_is_held_for_timer_and_explicit_apply_can_retry() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    fixture.host.fail.set(true);
    assert!(
        engine
            .apply(
                &fixture.config.update_manifest_uri,
                &Request::default(),
                &BTreeMap::new()
            )
            .is_err()
    );
    let before = fixture.host.calls.borrow().len();
    let key = "control/runtime/tenant/desired.json";
    let desired =
        json!({"schema_version":1,"generation":1,"channel":"stable","paused":false,"pins":{}});
    fixture
        .source
        .objects
        .borrow_mut()
        .insert(key.into(), serde_json::to_vec(&desired).expect("desired"));
    assert_eq!(engine.poll().expect("held")["status"], "held");
    assert_eq!(fixture.host.calls.borrow().len(), before);
    engine
        .apply(
            &fixture.config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new(),
        )
        .expect("explicit retry");
}
#[test]
fn generation_high_water_survives_manual_rollback() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    engine
        .apply(
            &fixture.config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new(),
        )
        .expect("apply");
    engine.rollback().expect("rollback");
    assert_eq!(
        engine.state.selection().expect("state").highest_generation,
        2
    );
    assert!(
        engine
            .apply(
                "gs://system-test-system-artifacts/releases/r1/manifest.json",
                &Request::default(),
                &BTreeMap::new()
            )
            .is_err()
    );
}

pub(super) fn obsolete_cache(engine: &Engine<'_>, bytes: u64) -> Result<std::path::PathBuf> {
    let cache = engine.state.path("cache")?;
    fs::create_dir_all(&cache)?;
    let path = cache.join("f".repeat(64));
    // Sparse bytes exercise logical admission without requiring a large physical disk.
    fs::File::create(&path)?.set_len(bytes)?;
    Ok(path)
}

pub(super) fn retained_roots(engine: &Engine<'_>) -> Result<BTreeMap<std::path::PathBuf, Vec<u8>>> {
    let selection = engine.state.selection()?;
    let mut paths = Vec::new();
    for applied in selection.current.iter().chain(selection.previous.iter()) {
        paths.extend(
            applied
                .artifacts
                .values()
                .map(|pin| engine.state.path("cache").unwrap().join(&pin.sha256)),
        );
        let digest = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&applied.catalog)?)
        );
        paths.push(
            engine
                .state
                .path("staged")?
                .join(digest)
                .join("catalog.json"),
        );
        let record = engine
            .state
            .path(&format!("release-{}.json", applied.release_id))?;
        let signed =
            super::super::super::verify::verify_envelope(&fs::read(&record)?, &engine.pem)?;
        paths.push(record);
        let baked = fs::read(&engine.config.catalog_path)?;
        if baked.len() as u64 == signed.catalog.bytes
            && format!("{:x}", Sha256::digest(&baked)) == signed.catalog.sha256
        {
            paths.push(engine.config.catalog_path.clone());
        } else {
            paths.push(engine.state.path("cache")?.join(&signed.catalog.sha256));
        }
    }
    assert!(!paths.is_empty(), "retained selection must have roots");
    Ok(paths
        .into_iter()
        .map(|path| {
            let bytes = fs::read(&path)
                .unwrap_or_else(|error| panic!("required root {}: {error}", path.display()));
            (path, bytes)
        })
        .collect())
}

pub(super) fn assert_preserved(roots: &BTreeMap<std::path::PathBuf, Vec<u8>>) {
    assert!(!roots.is_empty(), "preservation must not be vacuous");
    for (path, bytes) in roots {
        assert_eq!(
            &fs::read(path)
                .unwrap_or_else(|error| { panic!("retained root {}: {error}", path.display()) }),
            bytes,
            "{}",
            path.display()
        );
    }
}

#[test]
fn direct_apply_collects_before_acquisition_and_on_healthy_no_change() -> Result<()> {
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
    let initial_roots = retained_roots(&engine)?;
    let obsolete = obsolete_cache(&engine, stage::CACHE_BUDGET)?;
    assert!(
        !engine
            .state
            .path("cache")?
            .join(format!("{:x}", Sha256::digest(b"studio-two")))
            .exists()
    );
    assert_eq!(
        engine.apply(
            &fixture.config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new()
        )?["changed"],
        true
    );
    assert!(!obsolete.exists());
    assert_preserved(&initial_roots);
    let roots = retained_roots(&engine)?;
    let obsolete = obsolete_cache(&engine, stage::CACHE_BUDGET)?;
    fixture.host.calls.borrow_mut().clear();
    assert_eq!(
        engine.apply(
            &fixture.config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new()
        )?["changed"],
        false
    );
    assert!(!obsolete.exists());
    assert_preserved(&roots);
    assert!(fixture.host.calls.borrow().is_empty());
    assert!(!engine.state.path("journal.json")?.exists());
    Ok(())
}

#[test]
fn healthy_no_change_reports_cleanup_hold_without_deleting_unknown_entries() -> Result<()> {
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
    let roots = retained_roots(&engine)?;
    let unknown = engine.state.path("cache")?.join("unknown-owner");
    fs::write(&unknown, b"unowned")?;
    fixture.host.calls.borrow_mut().clear();
    let result = engine.apply(
        &fixture.config.update_manifest_uri,
        &Request::default(),
        &BTreeMap::new(),
    )?;
    assert_eq!(result["status"], "ready");
    assert_eq!(result["changed"], false);
    assert!(result["cleanup_held"].is_string());
    assert_eq!(fs::read(unknown)?, b"unowned");
    assert_preserved(&roots);
    assert!(fixture.host.calls.borrow().is_empty());
    assert_eq!(engine.host.health()?["healthy"], true);
    Ok(())
}

#[test]
fn required_live_artifacts_over_budget_refuse_before_journal_or_host_mutation() -> Result<()> {
    let fixture = Fixture::new();
    rewrite(&fixture, |manifest, catalog, _| {
        let largest = crate::host_update::model::MAX_ARTIFACT_BYTES;
        for (id, archive) in [("studio", "studio.tgz"), ("postgresql", "pg.tgz")] {
            manifest["artifacts"][id]["bytes"] = largest.into();
            catalog["profile"]["artifacts"][id]["bytes"] = largest.into();
            catalog["applications"]["manifest"]["assets"][archive]["bytes"] = largest.into();
        }
        // Each artifact is at most MAX_ARTIFACT_BYTES, so more of them exceed the budget.
        let extra = stage::CACHE_BUDGET / largest;
        for index in 0..extra {
            let id = format!("extra{index}");
            let archive = format!("{id}.tgz");
            let sha = format!("{:x}", Sha256::digest(id.as_bytes()));
            let mut pin = manifest["artifacts"]["studio"].clone();
            pin["sha256"] = sha.clone().into();
            pin["uri"] = format!("gs://system-test-system-artifacts/releases/r2/{archive}").into();
            manifest["artifacts"][&id] = pin;
            let mut row = catalog["profile"]["artifacts"]["studio"].clone();
            row["archive"] = archive.clone().into();
            row["sha256"] = sha.clone().into();
            catalog["profile"]["artifacts"][&id] = row;
            catalog["applications"]["manifest"]["assets"][&archive] =
                serde_json::json!({"sha256": sha, "bytes": largest});
        }
        assert!((extra + 2) * largest > stage::CACHE_BUDGET);
    });
    let engine = fixture.engine();
    let initial = engine.initialise()?.current.context("initial selection")?;
    stage::catalog(
        &fixture.source,
        &engine.state,
        &initial.catalog,
        &initial.artifacts,
        &fixture.config.release_dir,
    )?;
    let roots = retained_roots(&engine)?;
    let refusal = engine
        .apply(
            &fixture.config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new(),
        )
        .expect_err("over-budget release");
    let refusal = format!("{refusal:#}");
    assert!(
        refusal.contains("artifact cache budget reached")
            || refusal.contains("selected distribution exceeds bounded native cache"),
        "{refusal}"
    );
    assert_eq!(
        engine
            .state
            .selection()?
            .current
            .context("current")?
            .release_id,
        "r1"
    );
    assert!(!engine.state.path("journal.json")?.exists());
    assert!(fixture.host.calls.borrow().is_empty());
    assert_preserved(&roots);
    Ok(())
}

#[test]
fn verified_baked_catalog_reads_without_cache_copy_admission_or_collection() -> Result<()> {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let initial = engine.initialise()?.current.context("initial selection")?;
    let raw = engine.state.path("cache")?.join(&initial.catalog_sha256);
    assert!(!raw.exists());
    let obsolete = obsolete_cache(&engine, stage::CACHE_BUDGET)?;
    fixture.source.objects.borrow_mut().clear();
    let resolved = engine.resolve_release("r1")?;
    assert_eq!(resolved.catalog, initial.catalog);
    assert!(
        !raw.exists(),
        "valid baked catalog must not be copied into cache"
    );
    assert_eq!(fs::metadata(obsolete)?.len(), stage::CACHE_BUDGET);
    assert!(fixture.host.calls.borrow().is_empty());
    Ok(())
}

#[test]
fn candidate_collection_preserves_composed_catalogs_and_pinned_signed_roots() -> Result<()> {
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
    let key = SigningKey::from_bytes((&[11u8; 48]).into())?;
    let (_, _, objects) = release(&key, "r3", 3, b"requested-pin-candidate");
    fixture.source.objects.borrow_mut().extend(objects);
    let pins = BTreeMap::from([("studio".into(), "r3".into())]);
    let candidate = engine.resolve_release("r3")?;
    let native = engine.resolve_release("r2")?;
    let native_pin = &native.release.artifacts["studio"];
    let native_path = stage::acquire(
        &fixture.source,
        &engine.state,
        &native_pin.uri,
        &native_pin.sha256,
        native_pin.bytes,
        None,
    )?;
    let composed = engine.selected_release(
        &fixture.config.update_manifest_uri,
        &pins,
        &engine.state.selection()?,
    )?;
    let composed_path = stage::catalog(
        &fixture.source,
        &engine.state,
        &composed.catalog,
        &composed.release.artifacts,
        &fixture.config.release_dir,
    )?;
    let mut shared = composed.catalog.clone();
    shared["stagedVariant"] = true.into();
    let shared_path = stage::catalog(
        &fixture.source,
        &engine.state,
        &shared,
        &composed.release.artifacts,
        &fixture.config.release_dir,
    )?;
    let mut roots = retained_roots(&engine)?;
    for path in [
        composed_path,
        shared_path,
        native_path,
        engine
            .state
            .path("cache")?
            .join(&native.release.catalog.sha256),
        engine.state.path("release-r2.json")?,
        engine
            .state
            .path("cache")?
            .join(&candidate.release.artifacts["studio"].sha256),
        engine
            .state
            .path("cache")?
            .join(&candidate.release.catalog.sha256),
        engine.state.path("release-r3.json")?,
    ] {
        roots.insert(path.clone(), fs::read(&path)?);
    }
    let obsolete = obsolete_cache(&engine, stage::CACHE_BUDGET)?;
    engine.cleanup_candidates(&[&native.release, &candidate.release])?;
    assert!(!obsolete.exists());
    assert_preserved(&roots);
    let mut selection = engine.state.selection()?;
    selection.pins = pins;
    engine.state.write("selection.json", &selection)?;
    let pinned_paths = [
        engine
            .state
            .path("cache")?
            .join(&candidate.release.artifacts["studio"].sha256),
        engine
            .state
            .path("cache")?
            .join(&candidate.release.catalog.sha256),
        engine.state.path("release-r3.json")?,
    ];
    let pinned = pinned_paths
        .into_iter()
        .map(|path| {
            let bytes = fs::read(&path).expect("required pinned root");
            (path, bytes)
        })
        .collect();
    engine.cleanup()?;
    assert_preserved(&pinned);
    selection.pins.clear();
    engine.state.write("selection.json", &selection)?;
    engine.apply(
        &fixture.config.update_manifest_uri,
        &Request::default(),
        &BTreeMap::new(),
    )?;
    assert!(
        !engine
            .state
            .path("cache")?
            .join(&candidate.release.artifacts["studio"].sha256)
            .exists()
    );
    Ok(())
}

#[test]
fn direct_apply_preserves_requested_pin_before_its_selection_is_committed() -> Result<()> {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    engine.initialise()?;
    let key = SigningKey::from_bytes((&[11u8; 48]).into())?;
    let (_, _, objects) = release(&key, "r3", 3, b"requested-pin-candidate");
    fixture.source.objects.borrow_mut().extend(objects);
    let pins = BTreeMap::from([("studio".into(), "r3".into())]);
    let candidate = engine.resolve_release("r3")?;
    stage::catalog(
        &fixture.source,
        &engine.state,
        &candidate.catalog,
        &candidate.release.artifacts,
        &fixture.config.release_dir,
    )?;
    fixture
        .source
        .objects
        .borrow_mut()
        .retain(|key, _| !key.starts_with("releases/r3/"));
    assert!(engine.state.selection()?.pins.is_empty());
    let obsolete = obsolete_cache(&engine, stage::CACHE_BUDGET)?;
    let outcome = engine.apply(
        &fixture.config.update_manifest_uri,
        &Request::default(),
        &pins,
    )?;
    assert_eq!(outcome["status"], "ready");
    assert!(!obsolete.exists());
    let current = engine.state.selection()?.current.context("current")?;
    assert_eq!(
        current.artifacts["studio"],
        candidate.release.artifacts["studio"]
    );
    assert_eq!(
        fs::read(
            engine
                .state
                .path("cache")?
                .join(&candidate.release.artifacts["studio"].sha256)
        )?,
        b"requested-pin-candidate"
    );
    assert!(engine.state.path("release-r3.json")?.is_file());
    engine.initialise()?;
    Ok(())
}

#[test]
fn interrupted_download_collection_preserves_retained_and_candidate_bytes() -> Result<()> {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let _lease = MaintenanceLease::acquire(&fixture.config.state_dir)?;
    let initial = engine.initialise()?.current.context("initial selection")?;
    stage::catalog(
        &fixture.source,
        &engine.state,
        &initial.catalog,
        &initial.artifacts,
        &fixture.config.release_dir,
    )?;
    let roots = retained_roots(&engine)?;
    let candidate = stage::load(
        &fixture.source,
        &fixture.config.update_manifest_uri,
        &engine.pem,
    )?;
    let cache = engine.state.path("cache")?;
    let candidate_path = cache.join(&candidate.release.artifacts["studio"].sha256);
    fs::write(&candidate_path, b"studio-two")?;
    let interrupted = cache.join(".download-interrupted");
    fs::write(&interrupted, b"partial")?;
    let obsolete = obsolete_cache(&engine, 1)?;

    engine.cleanup_candidates(&[&candidate.release])?;

    assert!(!interrupted.exists());
    assert!(!obsolete.exists());
    assert_eq!(fs::read(candidate_path)?, b"studio-two");
    assert_preserved(&roots);
    Ok(())
}

#[test]
fn interrupted_download_collection_refuses_unsafe_entries() -> Result<()> {
    for kind in ["directory", "symlink", "unknown"] {
        let fixture = Fixture::new();
        let engine = fixture.engine();
        let _lease = MaintenanceLease::acquire(&fixture.config.state_dir)?;
        let initial = engine.initialise()?.current.context("initial selection")?;
        stage::catalog(
            &fixture.source,
            &engine.state,
            &initial.catalog,
            &initial.artifacts,
            &fixture.config.release_dir,
        )?;
        let roots = retained_roots(&engine)?;
        let cache = engine.state.path("cache")?;
        let entry = cache.join(if kind == "unknown" {
            "unknown-owner"
        } else {
            ".download-interrupted"
        });
        let outside = fixture._dir.path().join("outside");
        fs::write(&outside, b"outside-owner")?;
        match kind {
            "directory" => fs::create_dir(&entry)?,
            "symlink" => std::os::unix::fs::symlink(&outside, &entry)?,
            _ => fs::write(&entry, b"unknown-owner")?,
        }

        engine
            .cleanup_candidates(&[])
            .expect_err("unsafe cache entry");

        assert!(fs::symlink_metadata(&entry).is_ok(), "{kind}");
        assert_eq!(fs::read(outside)?, b"outside-owner");
        if kind == "unknown" {
            assert_eq!(fs::read(entry)?, b"unknown-owner");
        }
        assert_preserved(&roots);
    }
    Ok(())
}

#[test]
fn interrupted_download_collection_refuses_symlink_cache_root() -> Result<()> {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let _lease = MaintenanceLease::acquire(&fixture.config.state_dir)?;
    engine.initialise()?;
    let outside = fixture._dir.path().join("outside-cache");
    fs::create_dir(&outside)?;
    let interrupted = outside.join(".download-interrupted");
    fs::write(&interrupted, b"outside-owner")?;
    std::os::unix::fs::symlink(&outside, engine.state.root.join("cache"))?;

    engine
        .cleanup_candidates(&[])
        .expect_err("symlink cache root");

    assert_eq!(fs::read(interrupted)?, b"outside-owner");
    Ok(())
}

#[test]
fn aws_host_observation_requires_an_ec2_identity() {
    let mut fixture = Fixture::new();
    fixture.config.update_manifest_uri = fixture
        .config
        .update_manifest_uri
        .replacen("gs://", "s3://", 1);
    let engine = fixture.engine();
    let report = engine
        .observed("ready", "i-0123456789abcdef0", "ami-0123456789abcdef0")
        .expect("AWS observation");
    assert_eq!(report["instance_id"], "i-0123456789abcdef0");
    assert!(engine.observed("ready", "1234", "image").is_err());
    assert!(engine.observed("ready", "i-arbitrary", "image").is_err());
}

fn resign_with_legacy_key(bytes: &[u8], key: &p256::ecdsa::SigningKey) -> Vec<u8> {
    use p256::ecdsa::signature::Signer as _;
    let mut envelope: Value = serde_json::from_slice(bytes).expect("fixture envelope");
    let payload = STANDARD
        .decode(envelope["payload"].as_str().expect("payload"))
        .expect("fixture payload");
    let signature: p256::ecdsa::Signature = key.sign(&payload);
    envelope["signature"] = STANDARD.encode(signature.to_der().as_bytes()).into();
    serde_json::to_vec(&envelope).expect("signed fixture")
}

fn legacy_retained_install() -> Result<Fixture> {
    let fixture = Fixture::new();
    let key = p256::ecdsa::SigningKey::from_bytes((&[29u8; 32]).into())?;
    use p256::pkcs8::EncodePublicKey as _;
    let old_pem = key
        .verifying_key()
        .to_public_key_pem(p256::pkcs8::LineEnding::LF)?;
    let current_pem = fs::read_to_string(&fixture.config.trusted_public_key)?;
    fs::write(
        &fixture.config.trusted_public_key,
        format!("{old_pem}{current_pem}"),
    )?;
    let baked = fixture.config.release_dir.join("manifest.json");
    fs::write(&baked, resign_with_legacy_key(&fs::read(&baked)?, &key))?;
    Ok(fixture)
}

#[test]
fn legacy_retained_install_upgrades_but_old_signer_cannot_be_selected_again() -> Result<()> {
    let fixture = legacy_retained_install()?;
    let engine = fixture.engine();
    assert_eq!(engine.initialise()?.current.unwrap().release_id, "r1");
    assert!(
        engine.resolve_release("r1").is_err(),
        "archived key authorized a new selection"
    );
    engine.apply(
        &fixture.config.update_manifest_uri,
        &Request::default(),
        &BTreeMap::new(),
    )?;
    assert_eq!(engine.initialise()?.current.unwrap().release_id, "r2");
    let running = fixture.host.installed()?;
    assert!(
        engine.rollback().is_err(),
        "archived key authorized rollback"
    );
    assert_eq!(fixture.host.installed()?, running);
    assert_eq!(engine.initialise()?.current.unwrap().release_id, "r2");
    Ok(())
}

#[test]
fn legacy_retained_install_restores_itself_after_a_failed_first_p384_update() -> Result<()> {
    let fixture = legacy_retained_install()?;
    let engine = fixture.engine();
    assert_eq!(engine.initialise()?.current.unwrap().release_id, "r1");
    fixture.host.fail.set(true);
    let error = engine
        .apply(
            &fixture.config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new(),
        )
        .expect_err("unhealthy first P-384 release");
    assert!(
        error
            .to_string()
            .contains("prior compatible release restored"),
        "{error:#}"
    );
    assert!(!engine.state.path("journal.json")?.exists());
    assert_eq!(engine.initialise()?.current.unwrap().release_id, "r1");
    Ok(())
}

#[test]
fn resumed_rollback_still_refuses_a_legacy_signed_release() -> Result<()> {
    let fixture = legacy_retained_install()?;
    let engine = fixture.engine();
    engine.apply(
        &fixture.config.update_manifest_uri,
        &Request::default(),
        &BTreeMap::new(),
    )?;
    let selected = engine.state.selection()?;
    let current = selected.current.clone().context("current")?;
    let journal = Journal {
        schema_version: 1,
        operation_id: "resumed-rollback".into(),
        phase: "rolling_back".into(),
        services: vec!["studio".into()],
        before: Selection {
            current: selected.previous.clone(),
            previous: Some(current.clone()),
            ..selected
        },
        proposed: current,
        migration: None,
        track_observation: None,
    };
    engine.state.write("journal.json", &journal)?;
    let running = fixture.host.installed()?;
    assert!(
        engine.rollback().is_err(),
        "archived key authorized rollback"
    );
    assert_eq!(fixture.host.installed()?, running);
    assert!(engine.state.path("journal.json")?.exists());
    Ok(())
}

#[test]
fn legacy_signer_cannot_authenticate_a_new_network_candidate() -> Result<()> {
    let fixture = Fixture::new();
    let key = p256::ecdsa::SigningKey::from_bytes((&[30u8; 32]).into())?;
    use p256::pkcs8::EncodePublicKey as _;
    let old_pem = key
        .verifying_key()
        .to_public_key_pem(p256::pkcs8::LineEnding::LF)?;
    let current_pem = fs::read_to_string(&fixture.config.trusted_public_key)?;
    fs::write(
        &fixture.config.trusted_public_key,
        format!("{old_pem}{current_pem}"),
    )?;
    {
        let mut objects = fixture.source.objects.borrow_mut();
        let signed = resign_with_legacy_key(&objects["channels/stable.json"], &key);
        objects.insert("channels/stable.json".into(), signed.clone());
        objects.insert("releases/r2/manifest.json".into(), signed);
    }
    let engine = fixture.engine();
    let before = fixture.host.installed()?;
    assert!(
        engine
            .apply(
                &fixture.config.update_manifest_uri,
                &Request::default(),
                &BTreeMap::new()
            )
            .is_err()
    );
    assert_eq!(fixture.host.installed()?, before);
    assert_eq!(engine.initialise()?.current.unwrap().release_id, "r1");
    Ok(())
}
