use super::*;
fn rewrite(
    fixture: &Fixture,
    edit: impl FnOnce(&mut Value, &mut Value, &mut BTreeMap<String, Vec<u8>>),
) {
    let key = SigningKey::from_bytes((&[11u8; 32]).into()).expect("key");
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
