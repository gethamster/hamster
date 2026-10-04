use super::*;
use crate::install::ReleaseSource;
use sha2::{Digest, Sha256};
use std::process::Command;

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
    fs::write(
        source.path().join("native.json"),
        serde_json::to_vec(
            &json!({"schemaVersion":1,"profile":profile,"order":["service"],"files":[{"path":"config/test","content":"private:{state}:{secret:password}:{uuid:org}","overwrite":false}],"initialise":[],"readiness":{}}),
        )?,
    )?;
    let options = InstallOptions {
        scope: "local".into(),
        state: state.path().canonicalize()?.join("install"),
        source: ReleaseSource::Directory(source.path().into()),
        port_offset: 0,
        config: None,
    };
    let installed = run("install", &options)?;
    assert_eq!(installed["ready"], true);
    assert_eq!(run("status", &options)?["ready"], true);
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
    let path = source.path().join("native.json");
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
