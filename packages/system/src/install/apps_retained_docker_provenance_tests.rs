use super::*;

const MANIFEST: &str = "/opt/system-agent/manifest.json";

fn image(f: &Fixture, fields: &[(&str, Value)]) -> Value {
    Value::Object(
        [(
            "imageId".into(),
            f.prior["images"]["foundry/core/discover"]["imageId"].clone(),
        )]
        .into_iter()
        .chain(
            fields
                .iter()
                .map(|(key, value)| ((*key).into(), value.clone())),
        )
        .collect(),
    )
}

fn save_image(f: &Fixture, image: Value) {
    let prior = Value::Object(
        f.prior
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, value)| {
                (
                    key.clone(),
                    if key == "images" {
                        json!({"foundry/core/discover":image})
                    } else {
                        value.clone()
                    },
                )
            })
            .collect(),
    );
    f.save_prior(&prior);
}

fn modern_hashes(f: &Fixture) -> Value {
    json!({(MANIFEST):f.prior["images"]["foundry/core/discover"]["nativePackageManifestSha256"]})
}

#[test]
fn retained_modern_image_manifest_binding_preserves_exact_owner() {
    let f = Fixture::new();
    save_image(
        &f,
        image(&f, &[("keyByteHashesRechecked", modern_hashes(&f))]),
    );
    let planned = plan(&f.p, &f.owner).unwrap();
    assert_eq!(
        planned.service["labels"]["hamster.system.retained-deployment"],
        f.owner.deployment_id
    );
    assert_eq!(
        planned.environment["ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON"],
        f.owner.environment["ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON"]
    );
}

#[test]
fn retained_modern_binding_accepts_matching_explicit_legacy_evidence() {
    let f = Fixture::new();
    let legacy = &f.prior["images"]["foundry/core/discover"];
    save_image(
        &f,
        image(
            &f,
            &[
                ("keyByteHashesRechecked", modern_hashes(&f)),
                (
                    "nativePackageManifestSha256",
                    legacy["nativePackageManifestSha256"].clone(),
                ),
                ("nativeDeploymentId", json!(f.owner.deployment_id)),
            ],
        ),
    );
    assert!(plan(&f.p, &f.owner).is_ok());
}

#[test]
fn retained_image_provenance_rejects_missing_malformed_and_conflicting_bindings() {
    let f = Fixture::new();
    let legacy = &f.prior["images"]["foundry/core/discover"];
    for fields in [
        vec![],
        vec![("keyByteHashesRechecked", json!({}))],
        vec![("keyByteHashesRechecked", json!(null))],
        vec![("keyByteHashesRechecked", json!({(MANIFEST):"f".repeat(64)}))],
        vec![(
            "nativePackageManifestSha256",
            legacy["nativePackageManifestSha256"].clone(),
        )],
        vec![
            ("keyByteHashesRechecked", modern_hashes(&f)),
            ("nativePackageManifestSha256", json!(null)),
        ],
        vec![
            ("keyByteHashesRechecked", modern_hashes(&f)),
            ("nativePackageManifestSha256", json!("f".repeat(64))),
        ],
        vec![
            ("keyByteHashesRechecked", modern_hashes(&f)),
            ("nativeDeploymentId", json!(null)),
        ],
        vec![
            ("keyByteHashesRechecked", modern_hashes(&f)),
            ("nativeDeploymentId", json!("build:foreign")),
        ],
        vec![
            ("keyByteHashesRechecked", json!({(MANIFEST):"f".repeat(64)})),
            (
                "nativePackageManifestSha256",
                legacy["nativePackageManifestSha256"].clone(),
            ),
            ("nativeDeploymentId", json!(f.owner.deployment_id)),
        ],
    ] {
        save_image(&f, image(&f, &fields));
        assert!(plan(&f.p, &f.owner).is_err(), "accepted {fields:?}");
    }
}

#[test]
fn modern_image_binding_does_not_bypass_app_owner_or_payload_verification() {
    let f = Fixture::new();
    save_image(
        &f,
        image(&f, &[("keyByteHashesRechecked", modern_hashes(&f))]),
    );
    let foreign = RetainedNative {
        deployment_id: format!("build:{}", "f".repeat(32)),
        ..f.owner.clone()
    };
    assert!(plan(&f.p, &foreign).is_err());
    fs::write(
        f.owner.package_root.join("bin/native_package.py"),
        "raise Exception('changed')",
    )
    .unwrap();
    assert!(plan(&f.p, &f.owner).is_err());
}
