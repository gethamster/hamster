use super::*;
use std::os::unix::fs::PermissionsExt;

/// Places a prepared package that holds one file, and returns its catalog entry.
fn prepared(roots: &Path, name: &str, file: &str, content: &[u8]) -> Result<Value> {
    use sha2::{Digest, Sha256};
    let digest = format!("{:x}", Sha256::digest(content));
    let artifact = json!({"archive":format!("{name}.tar.gz"),"sha256":digest,"bytes":content.len(),"platform":{"os":if cfg!(target_os="macos") { "darwin" } else { std::env::consts::OS },"architecture":std::env::consts::ARCH},"sourceCommit":"a".repeat(40)});
    let root = roots.join(&digest);
    fs::create_dir(&root)?;
    fs::write(root.join(".source.tar.gz"), content)?;
    fs::write(root.join(file), content)?;
    fs::write(
        root.join("receipt.json"),
        serde_json::to_vec(&json!({"artifact":artifact,"files":{file:digest}}))?,
    )?;
    Ok(artifact)
}
fn host(parent: &Path, data: &Path) -> Result<Config> {
    Ok(serde_json::from_value(
        json!({"schema_version":1,"installation_id":"","tenant_id":"qualification","public_origin":"https://qualification.tryhamster.dev","state_dir":data,"release_dir":parent.join("release"),"catalog_path":parent.join("release/catalog.json"),"enrollment":"deferred","artifact_bucket":"system-test-system-artifacts","status_bucket":"system-test-tenant-state","status_prefix":"runtime-status/qualification/","update_manifest_uri":"gs://system-test-system-artifacts/channels/stable.json","trusted_public_key":parent.join("key.pem")}),
    )?)
}

#[test]
fn node_launch_checks_actual_and_token_references_to_the_clickstack_payload() -> Result<()> {
    let _backend = crate::native_host::mock::Guard::new();
    let temp = tempfile::tempdir()?;
    let parent = temp.path().canonicalize()?;
    let data = parent.join("data");
    let roots = data.join("updates/prepared/artifacts");
    fs::create_dir_all(&roots)?;
    let mut artifacts = serde_json::Map::new();
    for name in ["node", "clickstack"] {
        let artifact = prepared(&roots, name, "app.js", name.as_bytes())?;
        artifacts.insert(name.into(), artifact);
    }
    let config = host(&parent, &data)?;
    let payload = roots.join(artifacts["clickstack"]["sha256"].as_str().unwrap());
    for argument in [
        format!("{}/app.js", payload.display()),
        "{artifact:clickstack}/app.js".into(),
        format!("{}:/usr/lib", payload.display()),
    ] {
        let profile: native_profile::Profile = serde_json::from_value(
            json!({"schemaVersion":1,"name":"host","artifacts":artifacts,"services":{"web":{"artifact":"node","role":"service","executable":"app.js","arguments":[argument],"ports":{},"stateDirectories":[],"environment":{},"inheritEnvironment":[]}}}),
        )?;
        verify_service_references(&config, &profile, "web")?;
        fs::set_permissions(payload.join("app.js"), fs::Permissions::from_mode(0o666))?;
        assert!(verify_service_references(&config, &profile, "web").is_err());
        fs::set_permissions(payload.join("app.js"), fs::Permissions::from_mode(0o644))?;
    }
    Ok(())
}

/// The order of trust on a managed host: a program from another package reads the image list of
/// the service's package only after the launcher found that package protected and unchanged.
#[test]
fn an_initializer_reads_the_services_package_only_after_its_check() -> Result<()> {
    let _backend = crate::native_host::mock::Guard::new();
    let temp = tempfile::tempdir()?;
    let parent = temp.path().canonicalize()?;
    let data = parent.join("data");
    let roots = data.join("updates/prepared/artifacts");
    fs::create_dir_all(&roots)?;
    let gateway = prepared(&roots, "gateway", "images.json", b"signed")?;
    let helper = prepared(
        &roots,
        "helper",
        "read",
        b"#!/bin/sh\ncat \"$1\" > \"$2\"\n",
    )?;
    let root = |artifact: &Value| roots.join(artifact["sha256"].as_str().unwrap());
    fs::set_permissions(
        root(&helper).join("read"),
        fs::Permissions::from_mode(0o755),
    )?;
    let list = root(&gateway).join("images.json");
    let seen = data.join("seen");
    let catalog = json!({"schemaVersion":1,"profile":{"schemaVersion":1,"name":"host",
        "artifacts":{"gateway":gateway,"helper":helper},
        "services":{"gateway":{"artifact":"gateway","role":"service","executable":"images.json","arguments":[],"ports":{},"stateDirectories":[],"environment":{},"inheritEnvironment":[]}}},
        "order":["gateway"],
        "initialise":[{"service":"gateway","artifact":"helper","executable":"read","arguments":[list, seen],"unlessExists":"config/done"}]});
    let config = host(&parent, &data)?;

    initialize(&config, &catalog, "gateway")?;
    assert_eq!(fs::read_to_string(&seen)?, "signed");

    fs::remove_file(&seen)?;
    fs::remove_file(data.join("config/done"))?;
    fs::write(root(&gateway).join("added"), "changed")?;
    assert!(initialize(&config, &catalog, "gateway").is_err());
    assert!(!seen.exists(), "the list of a changed package was read");
    fs::remove_file(root(&gateway).join("added"))?;

    fs::set_permissions(&list, fs::Permissions::from_mode(0o666))?;
    assert!(initialize(&config, &catalog, "gateway").is_err());
    assert!(
        !seen.exists(),
        "the list of an unprotected package was read"
    );
    Ok(())
}
