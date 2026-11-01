use super::*;

const MANIFEST: &str = "/opt/system-agent/manifest.json";

fn image(f: &Fixture, fields: &[(&str, Value)]) -> Value {
    Value::Object(
        [(
            "imageId".into(),
            f.prior["images"]["standalone/core/discover"]["imageId"].clone(),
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
                        json!({"standalone/core/discover":image})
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
    json!({(MANIFEST):f.prior["images"]["standalone/core/discover"]["nativePackageManifestSha256"]})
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
        planned.environment["ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON"],
        f.owner.environment["ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON"]
    );
}

#[test]
fn retained_modern_binding_accepts_matching_explicit_legacy_evidence() {
    let f = Fixture::new();
    let legacy = &f.prior["images"]["standalone/core/discover"];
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
    let legacy = &f.prior["images"]["standalone/core/discover"];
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

const PUBLISHED17_SOURCE: &str = "c0bed96e8d6a7652e61472fb2b26ce23667ff478";
const PUBLISHED17_TREE: &str = "37e02af687947b182f73c0487d1e947cd3ccd423";
const PUBLISHED25_OWNER: &str = "build:aeb65ae4dfcec95ece181945acd772bd";
const PUBLISHED25_REVISION: &str =
    "source:347cf4890f820eb16d2d7e2eb24216962c6f9580c2ba9dfc99a6c5f4f024d6a4";

fn fields(value: &Value, changes: &[(&str, Value)]) -> Value {
    Value::Object(
        value
            .as_object()
            .unwrap()
            .iter()
            .filter(|(key, _)| !changes.iter().any(|(changed, _)| key.as_str() == *changed))
            .map(|(key, value)| (key.clone(), value.clone()))
            .chain(
                changes
                    .iter()
                    .map(|(key, value)| ((*key).into(), value.clone())),
            )
            .collect(),
    )
}

fn published17_fixture() -> Fixture {
    let base = Fixture::new();
    let native_path = base.owner.package_root.join("manifest.json");
    let original: Value = serde_json::from_slice(&fs::read(&native_path).unwrap()).unwrap();
    let native = fields(
        &original,
        &[
            (
                "artifacts",
                fields(
                    &original["artifacts"],
                    &[("nativeDeploymentId", json!(PUBLISHED25_OWNER))],
                ),
            ),
            ("source", json!({"gitCommit":PUBLISHED17_SOURCE})),
            ("application", json!({"revision":PUBLISHED25_REVISION})),
            (
                "adamSdk",
                json!({"repository":"https://github.com/gethamster/adam.git","gitRevision":"9a6e760dcbdcb7046668a028c93f3cfbc14147a0","version":"0.1.25"}),
            ),
        ],
    );
    private_json(&native_path, &native).unwrap();
    let tar_path = base.p.release_root.join("rebound-package.tar");
    let mut archive = tar::Builder::new(fs::File::create(&tar_path).unwrap());
    archive
        .append_dir_all("retained-package", &base.owner.package_root)
        .unwrap();
    archive.finish().unwrap();
    drop(archive);
    let compressed = std::process::Command::new("gzip")
        .args(["-c"])
        .arg(&tar_path)
        .output()
        .unwrap();
    assert!(compressed.status.success());
    let package_archive = base.p.release_root.join("package.tar.gz");
    fs::write(&package_archive, compressed.stdout).unwrap();
    fs::remove_file(tar_path).unwrap();
    let app = fields(
        &base.prior["applications"]["agent"]["standalone"],
        &[
            ("nativeDeploymentId", json!(PUBLISHED25_OWNER)),
            ("sourceCommit", json!(PUBLISHED17_SOURCE)),
            ("sourceRevision", json!(PUBLISHED25_REVISION)),
            ("adamSdk", native["adamSdk"].clone()),
        ],
    );
    // Exact seven-field published17 image shape; fixture payloads remain synthetic and never load.
    let image = json!({"image":"localhost:17550/system/upstream-017-discovery-studio@sha256:7fbb9517525f87303d50c7b7e24bab43ae2304cb5f19a66b9626495e299457bd","imageId":"sha256:e0d483759a8d155854c19f78e7e7b7423e91971e15e67910a9f399118d4e9f7b","platform":"linux/arm64","registryManifestDigest":"sha256:7fbb9517525f87303d50c7b7e24bab43ae2304cb5f19a66b9626495e299457bd","sourceCommit":PUBLISHED17_SOURCE,"sourceRepository":"gethamster/system","sourceTree":PUBLISHED17_TREE});
    let assets = fields(
        &base.prior["assets"],
        &[(
            "package.tar.gz",
            json!({"bytes":package_archive.metadata().unwrap().len(),"sha256":digest(fs::File::open(package_archive).unwrap()).unwrap()}),
        )],
    );
    let prior = fields(
        &base.prior,
        &[
            ("version", json!("0.1.7")),
            ("sourceCommit", json!(PUBLISHED17_SOURCE)),
            ("sourceTree", json!(PUBLISHED17_TREE)),
            ("applications", json!({"agent":{"standalone":app}})),
            ("images", json!({"standalone/core/discover":image})),
            (
                "imageArchives",
                json!([{"asset":"image.tar.gz","imageIds":[image["imageId"]]}]),
            ),
            ("assets", assets),
        ],
    );
    let owner = RetainedNative {
        deployment_id: PUBLISHED25_OWNER.into(),
        environment: base.owner.environment.iter().map(|(key, value)|
            (key.clone(), if key == "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON" {
                json!({"org":{"applicationId":"system-agent","revision":PUBLISHED25_REVISION,"url":"http://127.0.0.1:31999"}}).to_string()
            } else { value.clone() })).collect(),
        ..base.owner.clone()
    };
    let fixture = Fixture {
        owner,
        prior,
        ..base
    };
    fixture.save_prior(&fixture.prior);
    fixture
}

#[test]
fn published17_lean_carrier_retains_verified_sdk25_owner_package() {
    let f = published17_fixture();
    let actual = plan(&f.p, &f.owner).unwrap();
    assert_eq!(
        actual.service["labels"]["hamster.system.retained-deployment"],
        PUBLISHED25_OWNER
    );
    assert_eq!(
        actual.image.as_str(),
        f.prior["images"]["standalone/core/discover"]["imageId"]
            .as_str()
            .unwrap()
    );
    assert!(
        actual.service["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|mount| mount["source"] == json!(f.owner.package_root)
                && mount["read_only"] == true)
    );
    assert!(
        actual.service["entrypoint"]
            .as_array()
            .unwrap()
            .iter()
            .any(|part| {
                part.as_str().is_some_and(|s| {
                    s.contains("native_package.py") && s.contains("launch --package")
                })
            })
    );
    assert_eq!(
        actual.environment["SYSTEM_AGENT_EXPECTED_DEPLOYMENT_ID"],
        PUBLISHED25_OWNER
    );
}

#[test]
fn published17_lean_carrier_reaches_archive_checksum_verification() {
    let f = published17_fixture();
    let archive = f.p.release_root.join("package.tar.gz");
    let bytes = fs::read(&archive).unwrap();
    fs::write(archive, vec![0; bytes.len()]).unwrap();
    assert!(
        plan(&f.p, &f.owner)
            .err()
            .unwrap()
            .to_string()
            .contains("archive checksum")
    );
}

#[test]
fn published17_lean_carrier_reaches_installed_payload_comparison() {
    let f = published17_fixture();
    fs::write(
        f.owner.package_root.join("bin/native_package.py"),
        "raise Exception('changed')",
    )
    .unwrap();
    assert!(
        plan(&f.p, &f.owner)
            .err()
            .unwrap()
            .to_string()
            .contains("installed payload differs")
    );
}

#[test]
fn published17_lean_carrier_still_requires_pinned_image_archive() {
    let f = published17_fixture();
    f.save_prior(&fields(&f.prior, &[("imageArchives", json!([]))]));
    assert!(
        plan(&f.p, &f.owner)
            .err()
            .unwrap()
            .to_string()
            .contains("no pinned archive")
    );
}

#[test]
fn published17_lean_carrier_rejects_foreign_owner_and_explicit_bindings() {
    let f = published17_fixture();
    let foreign = RetainedNative {
        deployment_id: format!("build:{}", "f".repeat(32)),
        ..f.owner.clone()
    };
    assert!(plan(&f.p, &foreign).is_err());
    let published = &f.prior["images"]["standalone/core/discover"];
    for explicit in [
        ("nativePackageManifestSha256", json!(null)),
        ("nativePackageManifestSha256", json!("f".repeat(64))),
        ("nativeDeploymentId", json!(null)),
        ("nativeDeploymentId", json!("build:foreign")),
        ("keyByteHashesRechecked", json!(null)),
        ("keyByteHashesRechecked", json!({})),
        ("keyByteHashesRechecked", json!({(MANIFEST):"f".repeat(64)})),
    ] {
        save_image(&f, fields(published, &[explicit]));
        assert!(plan(&f.p, &f.owner).is_err());
    }
}

#[test]
fn published17_lean_carrier_requires_canonical_published_image_source() {
    let f = published17_fixture();
    let published = &f.prior["images"]["standalone/core/discover"];
    for changed in [
        ("image", json!("mutable:latest")),
        ("registryManifestDigest", json!("sha256:foreign")),
        (
            "registryManifestDigest",
            json!(format!("sha256:{}", "f".repeat(64))),
        ),
        ("imageId", json!("sha256:foreign")),
        (
            "image",
            json!(
                "foreign@repository@sha256:7fbb9517525f87303d50c7b7e24bab43ae2304cb5f19a66b9626495e299457bd"
            ),
        ),
        (
            "image",
            json!(
                "bad\nrepository@sha256:7fbb9517525f87303d50c7b7e24bab43ae2304cb5f19a66b9626495e299457bd"
            ),
        ),
        ("platform", json!("linux/amd64")),
        ("sourceRepository", json!("foreign/system")),
        ("sourceCommit", json!("f".repeat(40))),
        ("sourceTree", json!("f".repeat(40))),
    ] {
        save_image(&f, fields(published, &[changed]));
        assert!(plan(&f.p, &f.owner).is_err());
    }
}
