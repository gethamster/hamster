use super::*;
use serde_json::json;
fn release() -> (ReleaseManifest, Value, Value) {
    let catalog = json!({"completeSystem":true,"profile":{"artifacts":{"studio":{"archive":"studio.tar.gz","sha256":"b".repeat(64),"bytes":3,"sourceCommit":"c".repeat(40),"platform":{"os":"linux","architecture":"x86_64"}},"postgresql":{"archive":"pg.tar.gz","sha256":"d".repeat(64),"bytes":4,"sourceCommit":"e".repeat(40),"platform":{"os":"linux","architecture":"x86_64"}}},"services":{"studio":{"artifact":"studio","arguments":[]},"postgres":{"artifact":"postgresql","arguments":[]}}},"files":[],"initialise":[]});
    let manifest=serde_json::from_value(json!({"schema_version":1,"generation":2,"release_id":"r2","system_version":"0.1.12","platform":"linux-x86_64","catalog":{"uri":"gs://system-test-system-artifacts/r2/catalog.json","sha256":"a".repeat(64),"bytes":12},"artifacts":{"studio":{"kind":"application","version":"2","uri":"gs://system-test-system-artifacts/r2/studio.tar.gz","sha256":"b".repeat(64),"bytes":3,"source_commit":"c".repeat(40)},"postgresql":{"kind":"dependency","version":"17.11","uri":"gs://system-test-system-artifacts/r2/pg.tar.gz","sha256":"d".repeat(64),"bytes":4,"source_commit":"e".repeat(40)}},"compatibility":{"host_protocol_min":1,"host_protocol_max":1,"backward_compatible":true,"store_schema_ranges":{}}})).expect("manifest");
    let mut old = catalog.clone();
    old["profile"]["artifacts"]["studio"]["sha256"] = "f".repeat(64).into();
    (manifest, catalog, old)
}
#[test]
fn targeted_update_preserves_dependencies_and_restarts_affected_service() {
    let (r, c, old) = release();
    let p = build(
        &r,
        &c,
        &Selection {
            schema_version: 1,
            ..Selection::default()
        },
        &old,
        &Request {
            artifact: Some(("studio".into(), ArtifactKind::Application)),
        },
    )
    .expect("plan");
    assert_eq!(p.services, vec!["studio"]);
    assert_eq!(p.artifacts, vec!["studio"]);
    assert_eq!(
        p.catalog["profile"]["artifacts"]["postgresql"],
        old["profile"]["artifacts"]["postgresql"]
    );
}
#[test]
fn rejects_unsigned_catalog_identity_and_incompatible_migration() {
    let (mut r, mut c, old) = release();
    c["profile"]["artifacts"]["studio"]["sha256"] = "0".repeat(64).into();
    assert!(
        build(
            &r,
            &c,
            &Selection {
                schema_version: 1,
                ..Selection::default()
            },
            &old,
            &Request::default()
        )
        .is_err()
    );
    let (_, c, old) = release();
    r.compatibility.backward_compatible = false;
    assert!(
        build(
            &r,
            &c,
            &Selection {
                schema_version: 1,
                ..Selection::default()
            },
            &old,
            &Request::default()
        )
        .is_err()
    );
}
#[test]
fn unknown_schema_and_owner_hold_before_services_are_touched() {
    let (mut r, c, old) = release();
    r.compatibility.store_schema_ranges.insert(
        "horde".into(),
        super::super::model::SchemaRange { min: 2, max: 11 },
    );
    assert!(
        build(
            &r,
            &c,
            &Selection {
                schema_version: 1,
                ..Selection::default()
            },
            &old,
            &Request::default()
        )
        .is_err()
    );
    r.compatibility.store_schema_ranges.clear();
    r.compatibility.authored_owner_revision = Some("new-owner".into());
    assert!(
        build(
            &r,
            &c,
            &Selection {
                schema_version: 1,
                ..Selection::default()
            },
            &old,
            &Request::default()
        )
        .is_err()
    );
}
#[test]
fn same_artifacts_are_noop_even_when_schema_is_not_yet_observed() {
    let (mut r, c, _) = release();
    r.compatibility.store_schema_ranges.insert(
        "horde".into(),
        super::super::model::SchemaRange { min: 2, max: 11 },
    );
    let p = build(
        &r,
        &c,
        &Selection {
            schema_version: 1,
            ..Selection::default()
        },
        &c,
        &Request::default(),
    )
    .expect("noop");
    assert!(p.no_change);
}
#[test]
fn targeted_application_paths_and_manifests_preserve_other_application() {
    let (mut release, mut next, mut old) = release();
    let mut agent = release.artifacts["studio"].clone();
    agent.uri = "gs://system-test-system-artifacts/r2/agent.tgz".into();
    release.artifacts.insert("agent".into(), agent);
    next["profile"]["artifacts"]["agent"] = next["profile"]["artifacts"]["studio"].clone();
    next["profile"]["artifacts"]["agent"]["archive"] = "agent.tgz".into();
    next["profile"]["services"]["agent"] = json!({"artifact":"agent","arguments":[]});
    old["profile"]["artifacts"]["agent"] = next["profile"]["artifacts"]["agent"].clone();
    old["profile"]["artifacts"]["agent"]["sha256"] = "e".repeat(64).into();
    old["profile"]["services"]["agent"] = next["profile"]["services"]["agent"].clone();
    next["applications"] = json!({"studioArtifact":"studio","studioPath":"studio/v2","agentArtifact":"agent","agentPath":"agent/v2","manifest":{"applications":{"studio":{"asset":"studio-v2"},"agent":{"local":{"sourceRevision":"owner-v2"}}}}});
    old["applications"] = json!({"studioArtifact":"studio","studioPath":"studio/v1","agentArtifact":"agent","agentPath":"agent/v1","manifest":{"applications":{"studio":{"asset":"studio-v1"},"agent":{"local":{"sourceRevision":"owner-v1"}}}}});
    let selection = Selection {
        schema_version: 1,
        ..Selection::default()
    };
    let studio = build(
        &release,
        &next,
        &selection,
        &old,
        &Request {
            artifact: Some(("studio".into(), ArtifactKind::Application)),
        },
    )
    .expect("studio");
    assert_eq!(studio.catalog["applications"]["studioPath"], "studio/v2");
    assert_eq!(studio.catalog["applications"]["agentPath"], "agent/v1");
    assert_eq!(
        studio.catalog["applications"]["manifest"]["applications"]["agent"],
        old["applications"]["manifest"]["applications"]["agent"]
    );
    next["applications"]["manifest"]["applications"]["agent"]["local"]["sourceRevision"] =
        "owner-v1".into();
    let agent = build(
        &release,
        &next,
        &selection,
        &old,
        &Request {
            artifact: Some(("agent".into(), ArtifactKind::Application)),
        },
    )
    .expect("agent");
    assert_eq!(agent.catalog["applications"]["studioPath"], "studio/v1");
    assert_eq!(agent.catalog["applications"]["agentPath"], "agent/v2");
    assert_eq!(
        agent.catalog["applications"]["manifest"]["applications"]["studio"],
        old["applications"]["manifest"]["applications"]["studio"]
    );
}
#[test]
fn dependency_runtime_and_application_payload_update_independently() {
    let (mut release, mut next, mut old) = release();
    let mut node = release.artifacts["postgresql"].clone();
    node.uri = "gs://system-test-system-artifacts/r2/node.tgz".into();
    node.sha256 = "c".repeat(64);
    release.artifacts.insert("node".into(), node);
    next["profile"]["artifacts"]["node"] = next["profile"]["artifacts"]["postgresql"].clone();
    next["profile"]["artifacts"]["node"]["archive"] = "node.tgz".into();
    next["profile"]["artifacts"]["node"]["sha256"] = "c".repeat(64).into();
    old["profile"]["artifacts"]["node"] = next["profile"]["artifacts"]["node"].clone();
    old["profile"]["artifacts"]["node"]["sha256"] = "e".repeat(64).into();
    for name in ["collect", "ingest"] {
        let service = json!({"artifact":"node","executable":"bin/node","arguments":[format!("{{artifact:studio}}/{name}.js")]});
        next["profile"]["services"][name] = service.clone();
        old["profile"]["services"][name] = service;
    }
    let selection = Selection {
        schema_version: 1,
        ..Selection::default()
    };
    let runtime = build(
        &release,
        &next,
        &selection,
        &old,
        &Request {
            artifact: Some(("node".into(), ArtifactKind::Dependency)),
        },
    )
    .expect("runtime");
    assert_eq!(runtime.services, vec!["collect", "ingest"]);
    let payload = build(
        &release,
        &next,
        &selection,
        &old,
        &Request {
            artifact: Some(("studio".into(), ArtifactKind::Application)),
        },
    )
    .expect("payload");
    assert_eq!(payload.services, vec!["collect", "ingest", "studio"]);
    assert_eq!(
        runtime.catalog["profile"]["artifacts"]["studio"],
        old["profile"]["artifacts"]["studio"]
    );
    assert_eq!(
        payload.catalog["profile"]["artifacts"]["node"],
        old["profile"]["artifacts"]["node"]
    );
}
#[test]
fn readiness_and_order_changes_are_applied_and_service_removal_is_held() {
    let (release, catalog, _) = release();
    let mut next = catalog.clone();
    next["readiness"] = json!({"studio":{"http":"http://127.0.0.1:8080/ready"}});
    let selected = Selection {
        schema_version: 1,
        current: Some(Applied::from_release(&release, catalog.clone())),
        ..Selection::default()
    };
    let plan = build(&release, &next, &selected, &catalog, &Request::default()).expect("readiness");
    assert_eq!(plan.services, vec!["studio"]);
    assert!(!plan.no_change);
    let mut order = catalog.clone();
    order["order"] = json!(["postgres", "studio"]);
    assert_eq!(
        build(&release, &order, &selected, &catalog, &Request::default())
            .expect("order")
            .services,
        vec!["postgres", "studio"]
    );
    let mut removed = catalog.clone();
    removed["profile"]["services"]
        .as_object_mut()
        .expect("services")
        .remove("postgres");
    assert!(build(&release, &removed, &selected, &catalog, &Request::default()).is_err());
}
#[test]
fn omitted_owner_metadata_cannot_authorize_agent_owner_migration() {
    let (mut release, mut next, mut installed) = release();
    let mut agent = release.artifacts["studio"].clone();
    agent.uri = "gs://system-test-system-artifacts/r2/agent.tgz".into();
    release.artifacts.insert("agent".into(), agent);
    next["profile"]["artifacts"]["agent"] = next["profile"]["artifacts"]["studio"].clone();
    next["profile"]["artifacts"]["agent"]["archive"] = "agent.tgz".into();
    next["profile"]["services"]["agent"] = json!({"artifact":"agent","arguments":[]});
    installed["profile"]["artifacts"]["agent"] = next["profile"]["artifacts"]["agent"].clone();
    installed["profile"]["artifacts"]["agent"]["sha256"] = "e".repeat(64).into();
    installed["profile"]["services"]["agent"] = next["profile"]["services"]["agent"].clone();
    installed["applications"] = json!({"manifest":{"applications":{"agent":{"local":{"sourceRevision":"retained-owner"}}}}});
    next["applications"] =
        json!({"manifest":{"applications":{"agent":{"local":{"sourceRevision":"new-owner"}}}}});
    assert!(release.compatibility.authored_owner_revision.is_none());
    let selection = Selection {
        schema_version: 1,
        ..Selection::default()
    };
    for request in [
        Request::default(),
        Request {
            artifact: Some(("agent".into(), ArtifactKind::Application)),
        },
    ] {
        assert!(build(&release, &next, &selection, &installed, &request).is_err());
    }
    next["authored_owner_revision"] = "retained-owner".into();
    assert!(
        build(
            &release,
            &next,
            &selection,
            &installed,
            &Request {
                artifact: Some(("agent".into(), ArtifactKind::Application))
            }
        )
        .is_err()
    );
    let studio = build(
        &release,
        &next,
        &selection,
        &installed,
        &Request {
            artifact: Some(("studio".into(), ArtifactKind::Application)),
        },
    )
    .expect("unrelated studio update");
    assert_eq!(
        studio.catalog["applications"]["manifest"]["applications"]["agent"],
        installed["applications"]["manifest"]["applications"]["agent"]
    );
}

#[test]
fn reverse_admission_retains_schema_and_authored_owner_guards() {
    let (mut target, mut previous_catalog, _) = release();
    target
        .artifacts
        .insert("agent".into(), target.artifacts["studio"].clone());
    previous_catalog["profile"]["artifacts"]["agent"] =
        previous_catalog["profile"]["artifacts"]["studio"].clone();
    previous_catalog["profile"]["artifacts"]["agent"]["archive"] = "agent.tar.gz".into();
    previous_catalog["applications"]["manifest"]["applications"]["agent"]["local"]["sourceRevision"] =
        "retained-owner".into();
    let mut current_catalog = previous_catalog.clone();
    current_catalog["profile"]["artifacts"]["studio"]["sha256"] = "f".repeat(64).into();
    let mut current = Applied::from_release(&target, current_catalog.clone());
    current.generation = 10;
    current.authored_owner_revision = Some("retained-owner".into());
    let mut previous = Applied::from_release(&target, previous_catalog.clone());
    // The reverse target predates the current floor; this pure scope computation never rewrites it.
    assert_eq!(
        rollback_services(&current, &previous, &target, &current_catalog).expect("scope"),
        vec!["studio"]
    );
    assert_eq!(current.generation, 10);
    previous.catalog["applications"]["manifest"]["applications"]["agent"]["local"]["sourceRevision"] =
        "other-owner".into();
    assert!(rollback_services(&current, &previous, &target, &current_catalog).is_err());
    previous.catalog = previous_catalog;
    target.compatibility.authored_owner_revision = Some("different-owner".into());
    assert!(rollback_services(&current, &previous, &target, &current_catalog).is_err());
    target.compatibility.authored_owner_revision = None;
    target.compatibility.store_schema_ranges.insert(
        "store".into(),
        super::super::model::SchemaRange { min: 2, max: 3 },
    );
    assert!(rollback_services(&current, &previous, &target, &current_catalog).is_err());
    current.store_schemas.insert("store".into(), 1);
    assert!(rollback_services(&current, &previous, &target, &current_catalog).is_err());
    current.store_schemas.insert("store".into(), 2);
    assert_eq!(
        rollback_services(&current, &previous, &target, &current_catalog)
            .expect("compatible schema"),
        vec!["studio"]
    );
}

#[test]
fn catalog_platform_is_bound_to_its_signed_release() {
    let (mut release, mut catalog, _) = release();
    for platform in ["darwin-arm64", "linux-arm64", "linux-x86_64"] {
        release.platform = platform.into();
        let (os, architecture) = platform.split_once('-').expect("platform pair");
        for artifact in catalog["profile"]["artifacts"]
            .as_object_mut()
            .expect("artifacts")
            .values_mut()
        {
            artifact["platform"] = json!({"os":os,"architecture":architecture});
        }
        release.validate().expect("supported release platform");
        validate_catalog(&catalog, &release).expect("matching catalog platform");
        catalog["profile"]["artifacts"]["studio"]["platform"]["architecture"] = "wrong".into();
        assert!(
            validate_catalog(&catalog, &release).is_err(),
            "cross-platform artifact must be rejected for {platform}"
        );
    }
}

#[test]
fn studio_agent_owner_is_preserved_and_changes_are_held() {
    let (release, _, _) = release();
    let installed = json!({"applications":{"manifest":{"applications":{"agent":{"standalone":{"sourceRevision":"owner-a"}}}}}});
    let mut current = Applied::from_release(&release, installed.clone());
    current.authored_owner_revision = Some("owner-a".into());
    let selected = BTreeSet::from(["agent".into()]);
    assert!(admit_owner(&installed, Some(&current), &installed, &selected).is_ok());
    let changed = json!({"applications":{"manifest":{"applications":{"agent":{"standalone":{"sourceRevision":"owner-b"}}}}}});
    assert!(admit_owner(&changed, Some(&current), &installed, &selected).is_err());
    assert!(admit_owner(&changed, None, &installed, &selected).is_err());
    let ambiguous = json!({"applications":{"manifest":{"applications":{"agent":{"local":{"sourceRevision":"owner-a"},"standalone":{"sourceRevision":"owner-b"}}}}}});
    assert!(admit_owner(&ambiguous, None, &ambiguous, &selected).is_err());
}

#[test]
fn authored_owner_preserves_the_recorded_installation_namespace() {
    let mut catalog = json!({"applications":{"manifest":{"applications":{"agent":{
        "operator-install":{"sourceRevision":"owner-a"},
        "local":{"sourceRevision":"owner-a"}
    }}}}});
    assert_eq!(owner(&catalog), Some("owner-a"));
    catalog["applications"]["manifest"]["applications"]["agent"]["local"]["sourceRevision"] =
        json!("owner-b");
    assert_eq!(
        owner(&catalog),
        None,
        "conflicting recorded owners are ambiguous"
    );
}
