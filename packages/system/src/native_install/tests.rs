use super::*;
use crate::install::ReleaseSource;
use sha2::{Digest, Sha256};
use std::process::Command;

#[test]
fn complete_catalog_retains_product_services_with_openshell_consumers() -> Result<()> {
    let names = [
        "admission",
        "agent",
        "bridge",
        "clickhouse",
        "clickstack",
        "clickstack-api",
        "discovery",
        "horde",
        "horde-setup",
        "mongodb",
        "postgres",
        "releases",
        "runs",
        "rustfs",
        "signals",
        "identity",
        "studio",
        "walgit",
        "openshell",
        "openshell-kata",
        "sandbox-access",
        "sandbox-preview",
    ];
    let artifact = json!({"archive":"component.tar.gz","sha256":"a".repeat(64),"bytes":1,
        "platform":{"os":if cfg!(target_os="macos") {"darwin"}else{"linux"},"architecture":std::env::consts::ARCH},"sourceCommit":"b".repeat(40)});
    let artifacts: BTreeMap<_, _> = names
        .iter()
        .map(|name| {
            let key = match *name {
                "identity" => "zitadel",
                "postgres" => "postgresql",
                other => other,
            };
            (key, artifact.clone())
        })
        .collect();
    let services: BTreeMap<_, _> = names.iter().map(|name| {
        let key = match *name { "identity" => "zitadel", "postgres" => "postgresql", other => other };
        (*name, json!({"artifact":key,"role":if *name=="agent" {"agent"}else{"service"},
            "executable":"bin/service","arguments":[],"ports":{},"stateDirectories":[],
            "environment":if *name=="agent" {json!({"SYSTEM_AGENT_SANDBOX_BACKEND":"openshell"})} else {json!({})},"inheritEnvironment":[]}))
    }).collect();
    let mut catalog: Catalog = serde_json::from_value(
        json!({"schemaVersion":1,"completeSystem":true,
        "profile":{"schemaVersion":1,"name":"system-native","artifacts":artifacts,"services":services},
        "order":names,"readiness":{"identity":{"http":"http://127.0.0.1:18081/debug/ready"}},
        "applications":{"studioArtifact":"studio","studioPath":"studio","agentArtifact":"agent","agentPath":"agent","manifest":{}},
        "previewPipeline":{"scope":"local","projects":[]}}),
    )?;
    validate(&catalog)?;
    catalog.profile.validate()?;
    assert!(catalog.applications.is_some());
    assert!(catalog.preview_pipeline.is_some());
    catalog.profile.services.remove("horde");
    catalog.order.retain(|name| name != "horde");
    assert!(
        validate(&catalog).is_err(),
        "OpenShell must not replace the existing complete product"
    );
    Ok(())
}

#[test]
fn preview_setup_reconciles_changed_delivery_without_replaying_old_receipts() -> Result<()> {
    let policy = json!({"scope":"local","projects":[]});
    let artifact = json!({"archive":"service.tar.gz","sha256":"1".repeat(64),"bytes":1,"platform":{"os":"darwin","architecture":"arm64"},"sourceCommit":"1".repeat(40)});
    let service = json!({"artifact":"horde","role":"service","executable":"service","arguments":[],"ports":{},"stateDirectories":[],"environment":{},"inheritEnvironment":[]});
    let mut catalog: Catalog = serde_json::from_value(
        json!({"schemaVersion":1,"profile":{"schemaVersion":1,"name":"setup-test","artifacts":{"horde":artifact,"system-helper":artifact},"services":{"horde":service}},"order":["horde"]}),
    )?;
    let original_context = provision::setup_context(&catalog, "horde")?;
    assert_eq!(
        original_context,
        provision::setup_context(&catalog, "horde")?
    );
    catalog
        .profile
        .artifacts
        .get_mut("system-helper")
        .unwrap()
        .sha256 = "2".repeat(64);
    assert_ne!(
        original_context,
        provision::setup_context(&catalog, "horde")?
    );

    let before = provision::preview_operation("previous-artifact", &policy);
    let after = provision::preview_operation("current-artifact", &policy);
    let repeated = provision::preview_operation("current-artifact", &policy);
    let id = |operation: &crate::Operation| crate::operation_id("native-local", operation);
    assert_ne!(id(&before)?, id(&after)?);
    assert_eq!(id(&after)?, id(&repeated)?);
    assert_eq!(after.payload, policy);
    assert_eq!(after.kind, "preview-pipeline");
    let revised = provision::preview_operation(
        "current-artifact",
        &json!({"scope":"local","projects":[{"enabled":false}]}),
    );
    assert_ne!(id(&after)?, id(&revised)?);
    Ok(())
}

#[test]
fn installs_reconciles_and_stops_verified_native_services() -> Result<()> {
    let source = tempfile::tempdir()?;
    let state = tempfile::tempdir()?;
    let tar = source.path().join("service.tar");
    let file = fs::File::create(&tar)?;
    let mut writer = tar::Builder::new(file);
    let code = source.path().join("service.rs");
    fs::write(
        &code,
        "fn main() { loop { std::thread::sleep(std::time::Duration::from_secs(1)); } }",
    )?;
    let binary = source.path().join("compiled-service");
    ensure!(
        Command::new("rustc")
            .arg(&code)
            .arg("-o")
            .arg(&binary)
            .status()?
            .success(),
        "compile native fixture"
    );
    let bytes = fs::read(binary)?;
    let mut header = tar::Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o700);
    header.set_cksum();
    writer.append_data(&mut header, "service", &bytes[..])?;
    writer.finish()?;
    ensure!(
        Command::new("gzip").arg(&tar).status()?.success(),
        "gzip failed"
    );
    let archive = fs::read(source.path().join("service.tar.gz"))?;
    let profile = json!({"schemaVersion":1,"name":"local","artifacts":{"service":{"archive":"service.tar.gz","sha256":format!("{:x}",Sha256::digest(&archive)),"bytes":archive.len(),"platform":{"os":if cfg!(target_os="macos") {"darwin"}else{"linux"},"architecture":std::env::consts::ARCH},"sourceCommit":"1111111111111111111111111111111111111111"}},"services":{"service":{"artifact":"service","role":"service","executable":"service","arguments":[],"ports":{},"stateDirectories":[],"environment":{},"inheritEnvironment":[]}}});
    let published = source
        .path()
        .join(format!("system-native-local-{}.json", platform()));
    fs::write(
        &published,
        serde_json::to_vec(
            &json!({"schemaVersion":1,"profile":profile,"order":["service"],"files":[{"path":"config/test","content":"private:{state}:{secret:password}:{uuid:org}","overwrite":false}],"initialise":[],"readiness":{}}),
        )?,
    )?;
    // A downloaded release uses flat catalog assets; a legacy fallback must not shadow it.
    fs::write(source.path().join("native.json"), b"{}").unwrap();
    let options = InstallOptions {
        track: None,
        scope: "local".into(),
        state: state.path().canonicalize()?.join("install"),
        source: ReleaseSource::Directory(source.path().into()),
        port_offset: 1000,
        config: None,
    };
    let installed = run("install", &options)?;
    assert_eq!(installed["ready"], true);
    assert_eq!(run("status", &options)?["ready"], true);
    let receipt_path = options.state.join("installation.json");
    let receipt: Receipt = serde_json::from_slice(&fs::read(&receipt_path)?)?;
    assert_eq!(receipt.port_offset, Some(1000));
    let lifecycle = InstallOptions {
        port_offset: 0,
        ..options.clone()
    };
    assert_eq!(run("start", &lifecycle)?["ready"], true);
    assert_eq!(recorded_offset(&receipt)?, 1000);
    let conflict = InstallOptions {
        port_offset: 1001,
        ..options.clone()
    };
    assert!(run("start", &conflict).is_err());
    let mut out_of_range: Receipt = serde_json::from_slice(&fs::read(&receipt_path)?)?;
    out_of_range.port_offset = Some(u16::MAX);
    assert!(recorded_offset(&out_of_range).is_err());

    let before_receipt = fs::read(&receipt_path)?;
    assert!(run("install", &lifecycle).is_err());
    assert_eq!(fs::read(&receipt_path)?, before_receipt);
    // Old receipts derive offset only from the owning setup service's scope port.
    let mut legacy: Value = serde_json::from_slice(&before_receipt)?;
    legacy.as_object_mut().unwrap().remove("portOffset");
    let mut setup = legacy["catalog"]["profile"]["services"]["service"].clone();
    setup["ports"] = json!({"http":18407});
    legacy["catalog"]["profile"]["services"]["horde-setup"] = setup;
    legacy["catalog"]["readiness"]["horde-setup"] = json!({"tcpPort":"http"});
    let old: Receipt = serde_json::from_value(legacy.clone())?;
    assert_eq!(recorded_offset(&old)?, 1000);
    let operation = provision::preview_operation("same-delivery", &json!({"scope":"local"}));
    assert_eq!(
        crate::operation_id(
            &format!("hamster-local-native-{}", recorded_offset(&old)?),
            &operation
        )?,
        crate::operation_id("hamster-local-native-1000", &operation)?
    );
    legacy["catalog"]["readiness"]["horde-setup"]["tcpPort"] = json!("missing");
    assert!(recorded_offset(&serde_json::from_value::<Receipt>(legacy.clone())?).is_err());
    legacy["catalog"]["readiness"]["horde-setup"]["tcpPort"] = json!("http");
    legacy["catalog"]["profile"]["services"]["horde-setup"]["ports"]["http"] = json!(7);
    assert!(recorded_offset(&serde_json::from_value::<Receipt>(legacy)?).is_err());

    let generated = fs::read(options.state.join("native-generated.json"))?;
    fs::write(options.state.join("config/test"), "retained")?;
    assert_eq!(run("install", &options)?["ready"], true);
    assert_eq!(
        fs::read(options.state.join("native-generated.json"))?,
        generated
    );
    assert_eq!(
        fs::read_to_string(options.state.join("config/test"))?,
        "retained"
    );
    let before: Value = serde_json::from_slice(&fs::read(options.state.join("processes.json"))?)?;
    // A later catalog may retain its asset filename while changing verified archive bytes.
    let mut revised = archive.clone();
    revised[4] ^= 1; // Valid gzip timestamp change; extracted service bytes stay identical.
    fs::write(source.path().join("service.tar.gz"), &revised)?;
    let path = published;
    let mut next: Value = serde_json::from_slice(&fs::read(&path)?)?;
    next["profile"]["artifacts"]["service"]["sha256"] =
        json!(format!("{:x}", Sha256::digest(&revised)));
    fs::write(path, serde_json::to_vec(&next)?)?;
    assert_eq!(run("install", &options)?["ready"], true);
    assert_eq!(
        fs::read_to_string(options.state.join("config/test"))?,
        "retained"
    );
    let after: Value = serde_json::from_slice(&fs::read(options.state.join("processes.json"))?)?;
    assert_eq!(run("stop", &options)?["stopped"], true);
    assert_ne!(before["service"]["pid"], after["service"]["pid"]);
    assert_eq!(run("status", &options)?["ready"], false);
    Ok(())
}

#[test]
fn native_git_proxy_uses_owning_credentials_and_declared_walgit_port() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let state = paths::state(&temporary.path().canonicalize()?, true)?;
    crate::bootstrap::init::initialize("local", &state)?;
    let admission = state.join("config/registry-admission-token");
    let admission_bytes = fs::read(&admission)?;
    configure::private_admission_token(&state)?;
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        fs::metadata(&admission)?.permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(fs::read(&admission)?, admission_bytes);
    configure::private_admission_token(&state)?;
    assert_eq!(fs::read(&admission)?, admission_bytes);
    let original: Value = serde_json::from_slice(&fs::read(state.join("config/git-proxy.json"))?)?;
    let service = json!({"artifact":"service","role":"service","executable":"service","arguments":[],"ports":{"http":19405},"stateDirectories":[],"environment":{},"inheritEnvironment":[]});
    let mut catalog: Catalog = serde_json::from_value(
        json!({"schemaVersion":1,"profile":{"schemaVersion":1,"name":"native-test","artifacts":{},"services":{"walgit":service,"bridge":service}},"order":["walgit","bridge"]}),
    )?;
    configure::git_proxy(&mut catalog, "local", &state)?;
    let target = state.join("config/native-git-proxy.json");
    assert_eq!(
        catalog.profile.services["bridge"].environment["HORDE_BRIDGE_GIT_CONFIG"],
        target.to_string_lossy()
    );
    let actual: Value = serde_json::from_slice(&fs::read(&target)?)?;
    for (before, after) in original["projects"]
        .as_array()
        .unwrap()
        .iter()
        .zip(actual["projects"].as_array().unwrap())
    {
        let mut expected = before.clone();
        expected["upstream_url"] = json!(format!(
            "http://127.0.0.1:19405/local/{}.git",
            before["project_id"].as_str().unwrap()
        ));
        assert_eq!(&expected, after);
    }
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(state.join("config/git-proxy.json"))?)?,
        original
    );
    let bytes = fs::read(&target)?;
    configure::git_proxy(&mut catalog, "local", &state)?;
    assert_eq!(bytes, fs::read(&target)?);
    let mut customized = original;
    customized["projects"][0]["upstream_url"] =
        json!("https://git.example.invalid/local/hello.git");
    write_json(&state.join("config/git-proxy.json"), &customized)?;
    catalog
        .profile
        .services
        .get_mut("bridge")
        .unwrap()
        .environment
        .remove("HORDE_BRIDGE_GIT_CONFIG");
    configure::git_proxy(&mut catalog, "local", &state)?;
    let actual: Value = serde_json::from_slice(&fs::read(&target)?)?;
    assert_eq!(actual["projects"][0], customized["projects"][0]);
    Ok(())
}
