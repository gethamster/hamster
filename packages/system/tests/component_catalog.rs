use serde_json::{Value, json};
use system_setup::{
    component_catalog::{Catalog, manifest_for, packaged, project_id},
    operation_id,
};
fn document() -> Value {
    serde_json::from_str(include_str!(
        "../../../distribution/catalogs/component-catalog.v1.json"
    ))
    .unwrap()
}
fn parse(v: &Value) -> anyhow::Result<Catalog> {
    Catalog::parse(&serde_json::to_vec(v).unwrap())
}
fn schema() -> jsonschema::Validator {
    jsonschema::validator_for(
        &serde_json::from_str(include_str!(
            "../../../contracts/v1/component-catalog.schema.json"
        ))
        .unwrap(),
    )
    .unwrap()
}
#[test]
fn packaged_identities_and_prior_bindings_are_independent() {
    let catalog = packaged().unwrap();
    assert_eq!(catalog.entries.len(), 8);
    for e in &catalog.entries {
        assert_eq!(e.id, project_id(&e.scope, &e.slug));
        assert!(!e.automatic_eligible);
    }
    let legacy = catalog
        .entries
        .iter()
        .find(|e| e.scope == "standalone" && e.slug == "system")
        .unwrap();
    assert_eq!(legacy.id, "cf138992-6bec-59f7-bbe8-8218a9ed3312");
    assert_eq!(legacy.component.as_deref(), Some("signals"));
    assert_eq!(legacy.owning_repository.name, "signals");
    assert_eq!(legacy.repository_slug, "system");
    assert_eq!(legacy.walgit.namespace, "standalone");
    assert_eq!(legacy.walgit.name, "system");
    for (slug, owner) in [
        ("discover", "adam"),
        ("deliver", "horde"),
        ("signals", "signals"),
        ("system-source", "system"),
    ] {
        let e = catalog.entries.iter().find(|e| e.slug == slug).unwrap();
        assert_eq!(e.owning_repository.owner, "gethamster");
        assert_eq!(e.owning_repository.name, owner);
        assert_eq!(e.repository_slug, slug);
        assert_eq!(e.task_mode, "bootstrap-planning");
    }
    for index in 0..4 {
        for field in [
            "component",
            "owning_repository",
            "source_subdirectory",
            "repository_slug",
            "walgit",
            "id",
            "slug",
        ] {
            let mut doc = document();
            doc["entries"][index][field] = match field {
                "owning_repository" => json!({"owner":"gethamster","name":"wrong"}),
                "walgit" => json!({"namespace":"standalone","name":"wrong"}),
                "component" => json!("deliver"),
                _ => json!("wrong"),
            };
            assert!(parse(&doc).is_err(), "rebound {index} {field}");
        }
    }
}
#[test]
fn local_component_can_be_null_or_absent_without_artifact_labels() {
    let mut doc = document();
    for e in doc["entries"].as_array_mut().unwrap().iter_mut().take(3) {
        assert_eq!(e["component"], Value::Null);
        e.as_object_mut().unwrap().remove("component");
    }
    assert!(schema().is_valid(&doc));
    assert!(parse(&doc).is_ok());
}
#[test]
fn catalog_strictness_rejects_duplicates_unknown_fields_collisions_and_rebinding() {
    let text = serde_json::to_string(&document()).unwrap();
    assert!(
        Catalog::parse(
            text.replace(
                "\"schema_version\":1",
                "\"schema_version\":1,\"schema_version\":1"
            )
            .as_bytes()
        )
        .is_err()
    );
    for field in ["slug", "id", "repository_slug", "walgit"] {
        let mut doc = document();
        doc["entries"][5][field] = doc["entries"][4][field].clone();
        assert!(parse(&doc).is_err());
    }
    for value in [
        "Deliver",
        " deliver",
        "deliver ",
        "../deliver",
        "https://user:token@host/repo",
        "",
        "a/b",
    ] {
        let mut doc = document();
        doc["entries"][5]["slug"] = json!(value);
        assert!(parse(&doc).is_err());
        assert!(!schema().is_valid(&doc));
    }
    let mut doc = document();
    doc["entries"][5]["secret"] = json!("bad");
    assert!(parse(&doc).is_err());
    assert!(!schema().is_valid(&doc));
    let mut doc = document();
    doc["entries"][3]["component"] = json!("system");
    assert!(parse(&doc).is_err());
    let mut doc = document();
    doc["entries"][5]["automatic_eligible"] = json!(true);
    assert!(parse(&doc).is_err());
    assert!(!schema().is_valid(&doc));
}
#[test]
fn schema_identity_bounds_match_native_validation() {
    let validator = schema();
    assert!(validator.is_valid(&document()));
    for slug in [
        "1deliver",
        "_deliver",
        "-deliver",
        "deliver_",
        "-",
        "11111111111141118111111111111111",
        "11111111-1111-4111-8111-111111111111",
    ] {
        let mut doc = document();
        doc["entries"][5]["slug"] = json!(slug);
        doc["entries"][5]["id"] = json!(project_id("standalone", slug));
        let valid = uuid::Uuid::parse_str(slug).is_err();
        assert_eq!(validator.is_valid(&doc), valid, "schema slug {slug}");
        assert_eq!(parse(&doc).is_ok(), valid, "native slug {slug}");
    }
    for len in [1, 64, 65] {
        let mut doc = document();
        let slug = "a".repeat(len);
        doc["entries"][5]["slug"] = json!(slug);
        doc["entries"][5]["id"] = json!(project_id("standalone", &slug));
        assert_eq!(validator.is_valid(&doc), len <= 64);
        assert_eq!(parse(&doc).is_ok(), len <= 64);
    }
    for path in [
        "",
        "src/valid_path",
        "../src",
        "src//bad",
        "/src",
        "src/.",
        "src/a@b",
    ] {
        let mut doc = document();
        doc["entries"][5]["source_subdirectory"] = json!(path);
        let valid = ["", "src/valid_path"].contains(&path);
        assert_eq!(validator.is_valid(&doc), valid, "{path}");
        assert_eq!(parse(&doc).is_ok(), valid, "{path}");
    }
    for name in [
        "a".repeat(256),
        "a".repeat(257),
        "  ".into(),
        "secret\n".into(),
        "é".into(),
    ] {
        let mut doc = document();
        doc["entries"][5]["name"] = json!(name);
        assert_eq!(
            validator.is_valid(&doc),
            parse(&doc).is_ok(),
            "name boundary"
        );
    }
}
#[test]
fn selection_is_explicit_stable_and_independent() {
    let state = tempfile::tempdir().unwrap();
    let manifest = |slugs: &[&str]| {
        manifest_for(
            "standalone",
            state.path(),
            &slugs.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        )
    };
    let a = manifest(&["deliver", "discover"]).unwrap();
    let b = manifest(&["discover", "deliver"]).unwrap();
    assert_eq!(
        serde_json::to_value(&a).unwrap(),
        serde_json::to_value(&b).unwrap()
    );
    assert_eq!(a.operations.len(), 1);
    assert_eq!(
        a.operations[0].payload["projects"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let only = manifest(&["deliver"]).unwrap();
    let other = manifest(&["signals"]).unwrap();
    assert_ne!(
        operation_id(&only.installation_id, &only.operations[0]).unwrap(),
        operation_id(&other.installation_id, &other.operations[0]).unwrap()
    );
    assert!(
        a.operations[0]
            .key
            .starts_with("project-registration:v1:standalone:")
    );
    for selected in [
        vec![],
        vec!["system"],
        vec!["all"],
        vec!["deliver", "deliver"],
        vec!["hello"],
        vec!["DELIVER"],
    ] {
        assert!(manifest(&selected).is_err());
    }
    assert_eq!(only.endpoint, "http://127.0.0.1:17307");
    let validator = jsonschema::validator_for(
        &serde_json::from_str(include_str!(
            "../../../contracts/v1/project-registration.schema.json"
        ))
        .unwrap(),
    )
    .unwrap();
    assert!(validator.is_valid(&a.operations[0].payload));
}
