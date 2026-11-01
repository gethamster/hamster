use super::*;
use std::os::unix::fs::PermissionsExt;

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
        use sha2::{Digest, Sha256};
        let source = name.as_bytes();
        let digest = format!("{:x}", Sha256::digest(source));
        let artifact = json!({"archive":format!("{name}.tar.gz"),"sha256":digest,"bytes":source.len(),"platform":{"os":if cfg!(target_os="macos") { "darwin" } else { std::env::consts::OS },"architecture":std::env::consts::ARCH},"sourceCommit":"a".repeat(40)});
        let root = roots.join(&digest);
        fs::create_dir(&root)?;
        fs::write(root.join(".source.tar.gz"), source)?;
        fs::write(root.join("app.js"), source)?;
        fs::write(
            root.join("receipt.json"),
            serde_json::to_vec(&json!({"artifact":artifact,"files":{"app.js":digest}}))?,
        )?;
        artifacts.insert(name.into(), artifact);
    }
    let config: Config = serde_json::from_value(
        json!({"schema_version":1,"installation_id":"","tenant_id":"qualification","public_origin":"https://qualification.tryhamster.dev","state_dir":data,"release_dir":parent.join("release"),"catalog_path":parent.join("release/catalog.json"),"enrollment":"deferred","artifact_bucket":"system-test-system-artifacts","status_bucket":"system-test-tenant-state","status_prefix":"runtime-status/qualification/","update_manifest_uri":"gs://system-test-system-artifacts/channels/stable.json","trusted_public_key":parent.join("key.pem")}),
    )?;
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
