use super::*;
use serde_json::json;

fn fixture() -> (TrackRelease, Value) {
    let archive = json!({"uri":"https://github.com/gethamster/oss-system/releases/download/v1/horde.tar.gz","sha256":"a".repeat(64),"bytes":100});
    let release = serde_json::from_value(json!({"generation":1,"release_id":"v1","feature_flags":{},
        "components":{"horde":{"version":"1.0.0","source_commit":"b".repeat(40),"artifacts":{"docker-linux-arm64":archive}}},
        "targets":{"docker-linux-arm64":{"manifest":{"uri":"https://github.com/gethamster/oss-system/releases/download/v1/docker.json","sha256":"c".repeat(64),"bytes":1000},"components":["horde"]}}})).unwrap();
    let raw = json!({"schemaVersion":2,"distribution":{"schemaVersion":1,"repository":"gethamster/system","compositionProfile":"host-docker",
        "applications":{"keep":"complete original application metadata"},"assets":{"resources.tar.gz":{"bytes":1,"sha256":"d".repeat(64)}},
        "images":{"local/core/deliver":{"image":format!("ghcr.io/gethamster/deliver@sha256:{}","e".repeat(64)),"imageId":format!("sha256:{}","f".repeat(64)),"sourceCommit":"1".repeat(40)}}},
        "components":{"horde":{"version":"1.0.0","source_commit":"b".repeat(40),"artifact":archive,"placements":[{"image":"local/core/deliver","files":[{"archivePath":"bin/horde","imagePath":"usr/local/bin/horde","sha256":"2".repeat(64),"bytes":10,"mode":493}]}]}}});
    (release, raw)
}

fn parse(release: &TrackRelease, raw: &Value) -> Result<Option<Value>> {
    distribution(&serde_json::to_vec(raw)?, release, "docker-linux-arm64")
}

#[test]
fn archive_bindings_preserve_installer_data_and_do_not_claim_one_image_source() -> Result<()> {
    let (release, raw) = fixture();
    let parsed = parse(&release, &raw)?.unwrap();
    let mut expected = raw["distribution"].clone();
    expected[RECEIPT_KEY] = json!("c".repeat(64));
    assert_eq!(parsed, expected);
    assert_ne!(
        parsed["images"]["local/core/deliver"]["sourceCommit"],
        raw["components"]["horde"]["source_commit"]
    );
    assert!(parse(&release, &json!({"schemaVersion":1,"images":{}}))?.is_none());
    assert!(parse(&release, &json!({"schemaVersion":1,RECEIPT_KEY:"injected"})).is_err());
    Ok(())
}

#[test]
fn changed_or_missing_root_tuple_is_rejected() {
    let (release, raw) = fixture();
    for (field, changed) in [
        ("version", json!("2.0.0")),
        ("source_commit", json!("3".repeat(40))),
        (
            "artifact",
            json!({"uri":"https://github.com/gethamster/oss-system/releases/download/v1/horde.tar.gz","sha256":"4".repeat(64),"bytes":100}),
        ),
        ("placements", json!([])),
    ] {
        let mut changed_raw = raw.clone();
        changed_raw["components"]["horde"][field] = changed;
        assert!(parse(&release, &changed_raw).is_err(), "{field}");
    }
    let mut missing = raw;
    missing["components"] = json!({});
    assert!(parse(&release, &missing).is_err());
}

#[test]
fn application_sources_match_root_and_execution_configuration_is_retained() -> Result<()> {
    let (mut release, mut raw) = fixture();
    for id in ["studio", "agent"] {
        release
            .components
            .insert(id.into(), release.components["horde"].clone());
        release
            .targets
            .get_mut("docker-linux-arm64")
            .unwrap()
            .components
            .push(id.into());
        let mut binding = raw["components"]["horde"].clone();
        binding["placements"][0]["files"][0]["imagePath"] = json!(format!("opt/{id}"));
        raw["components"][id] = binding;
    }
    raw["distribution"]["applications"] = json!({
        "studio":{"sourceCommit":"b".repeat(40)},
        "agent":{"local":{"sourceCommit":"b".repeat(40),"execution":{"profile":"local","modelProvider":"chatgpt"}},
                 "standalone":{"sourceCommit":"b".repeat(40),"execution":{"profile":"standalone","modelProvider":"chatgpt"}}}});
    let application = raw["distribution"]["applications"].clone();
    assert_eq!(parse(&release, &raw)?.unwrap()["applications"], application);
    raw["distribution"]["applications"]["studio"]["sourceCommit"] = json!("a".repeat(40));
    assert!(parse(&release, &raw).is_err());
    raw["distribution"]["applications"]["studio"]["sourceCommit"] = json!("b".repeat(40));
    raw["distribution"]["applications"]["agent"]["standalone"]["sourceCommit"] =
        json!("a".repeat(40));
    assert!(parse(&release, &raw).is_err());
    Ok(())
}

#[test]
fn unsafe_paths_invalid_images_and_overlapping_ownership_are_rejected() {
    let (release, raw) = fixture();
    for path in [
        "/absolute",
        "../escape",
        "a/../b",
        "a//b",
        "./bin/tool",
        "a/",
        "a\n",
    ] {
        for field in ["archivePath", "imagePath"] {
            let mut candidate = raw.clone();
            candidate["components"]["horde"]["placements"][0]["files"][0][field] = json!(path);
            assert!(parse(&release, &candidate).is_err(), "{field}: {path}");
        }
    }
    for image in [
        "ghcr.io/gethamster/deliver:latest",
        "evil.test/deliver@sha256:aaa",
    ] {
        let mut candidate = raw.clone();
        candidate["distribution"]["images"]["local/core/deliver"]["image"] = json!(image);
        assert!(parse(&release, &candidate).is_err());
    }
    let mut overlapping = raw;
    let mut second = overlapping["components"]["horde"]["placements"][0]["files"][0].clone();
    second["imagePath"] = json!("usr/local/bin/horde/nested");
    overlapping["components"]["horde"]["placements"][0]["files"]
        .as_array_mut()
        .unwrap()
        .push(second);
    assert!(parse(&release, &overlapping).is_err());
}

#[test]
fn packaging_changes_cannot_take_flag_only_path() -> Result<()> {
    let state = tempfile::tempdir()?;
    let (release, raw) = fixture();
    let manifest = parse(&release, &raw)?.unwrap();
    super::super::archive::private_write(
        &state.path().join("installation.json"),
        &serde_json::to_vec(&json!({"manifest":manifest}))?,
    )?;
    assert!(unchanged(state.path(), &manifest)?);
    let mut changed = manifest;
    changed[RECEIPT_KEY] = json!("d".repeat(64));
    assert!(!unchanged(state.path(), &changed)?);
    assert!(!unchanged(state.path(), &json!({"schemaVersion":1}))?);
    super::super::archive::private_write(
        &state.path().join("installation.json"),
        br#"{"manifest":{"schemaVersion":1}}"#,
    )?;
    assert!(unchanged(state.path(), &json!({"schemaVersion":1}))?);
    Ok(())
}

#[test]
fn compact_tree_bindings_validate_bounds_and_reject_overlapping_or_mixed_claims() -> Result<()> {
    let (release, mut raw) = fixture();
    raw["components"]["horde"]["placements"] = json!([{"image":"local/core/deliver",
        "tree":{"archiveRoot":".","imageRoot":"opt/horde","sha256":"2".repeat(64),"fileCount":120204,"bytes":611717412}}]);
    assert!(parse(&release, &raw)?.is_some());
    let mut mixed = raw.clone();
    let (_, original) = fixture();
    mixed["components"]["horde"]["placements"]
        .as_array_mut()
        .unwrap()
        .push(original["components"]["horde"]["placements"][0].clone());
    assert!(parse(&release, &mixed)?.is_some());
    mixed["components"]["horde"]["placements"][1]["files"][0]["imagePath"] =
        json!("opt/horde/file");
    assert!(parse(&release, &mixed).is_err());
    for (field, value) in [
        ("archiveRoot", json!("../escape")),
        ("imageRoot", json!("/absolute")),
        ("sha256", json!("bad")),
        ("fileCount", json!(0)),
        ("fileCount", json!(300001)),
        ("bytes", json!(8u64 * 1024 * 1024 * 1024 + 1)),
    ] {
        let mut invalid = raw.clone();
        invalid["components"]["horde"]["placements"][0]["tree"][field] = value;
        assert!(parse(&release, &invalid).is_err(), "{field}");
    }
    let mut overlap = raw.clone();
    let mut second = overlap["components"]["horde"]["placements"][0].clone();
    second["tree"]["imageRoot"] = json!("opt/horde/subdir");
    overlap["components"]["horde"]["placements"]
        .as_array_mut()
        .unwrap()
        .push(second);
    assert!(parse(&release, &overlap).is_err());
    raw["components"]["horde"]["placements"][0]["files"] = json!([]);
    assert!(parse(&release, &raw).is_err());
    raw["components"]["horde"]["placements"][0]["files"] = Value::Null;
    assert!(parse(&release, &raw).is_err());
    Ok(())
}

#[test]
fn packaging_only_images_still_require_immutable_identity_without_fake_components() -> Result<()> {
    let (release, mut raw) = fixture();
    raw["distribution"]["images"]["shared/sandbox/native-base"] = json!({
        "image":format!("ghcr.io/gethamster/sandbox@sha256:{}", "4".repeat(64)),
        "imageId":format!("sha256:{}", "5".repeat(64))});
    assert!(parse(&release, &raw)?.is_some());
    let mut invalid = raw.clone();
    invalid["distribution"]["images"]["shared/sandbox/native-base"]["imageId"] = json!("bad");
    assert!(parse(&release, &invalid).is_err());
    raw["components"] = json!({});
    assert!(parse(&release, &raw).is_err());
    Ok(())
}
