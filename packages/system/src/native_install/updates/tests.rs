use super::*;
use crate::install::{InstallOptions, ReleaseSource};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, process::Command};

struct Installation {
    root: tempfile::TempDir,
    state: std::path::PathBuf,
    catalog: Value,
    baseline: std::path::PathBuf,
}
impl Drop for Installation {
    fn drop(&mut self) {
        let _ = quiesce(&self.state, "local");
    }
}
fn archive(root: &Path) -> Result<Vec<u8>> {
    fs::write(
        root.join("service.rs"),
        r#"fn main() {
            // A policy reader from before refusals: it does not start with the new policy.
            if let Ok(policy) = std::env::var("TEST_OLD_POLICY_READER") {
                if std::fs::read_to_string(policy).is_ok_and(|text| text.contains("deny_rules")) {
                    std::process::exit(1);
                }
            }
            if let Ok(port) = std::env::var("TEST_HTTP_PORT") {
                use std::io::{Read, Write};
                let listener = std::net::TcpListener::bind(format!("127.0.0.1:{port}")).unwrap();
                for stream in listener.incoming() {
                    if let Ok(mut stream) = stream {
                        let mut buffer = [0u8;1024]; let _ = stream.read(&mut buffer);
                        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                }
            } else { loop { std::thread::sleep(std::time::Duration::from_secs(1)); } }
        }"#,
    )?;
    ensure!(
        Command::new("rustc")
            .arg(root.join("service.rs"))
            .arg("-o")
            .arg(root.join("service"))
            .status()?
            .success(),
        "compile fixture"
    );
    let bytes = fs::read(root.join("service"))?;
    let file = fs::File::create(root.join("service.tar"))?;
    let mut tar = tar::Builder::new(file);
    let mut header = tar::Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o700);
    header.set_cksum();
    tar.append_data(&mut header, "service", &bytes[..])?;
    tar.finish()?;
    ensure!(
        Command::new("gzip")
            .arg(root.join("service.tar"))
            .status()?
            .success(),
        "compress fixture"
    );
    Ok(fs::read(root.join("service.tar.gz"))?)
}
fn installation() -> Result<Installation> {
    installation_with_services(2)
}
fn installation_with_services(count: usize) -> Result<Installation> {
    let root = tempfile::tempdir()?;
    let source = root.path().canonicalize()?.join("release");
    fs::create_dir(&source)?;
    let bytes = archive(&source)?;
    let artifact = json!({"archive":"service.tar.gz","sha256":format!("{:x}",Sha256::digest(&bytes)),"bytes":bytes.len(),"platform":{"os":if cfg!(target_os="macos") {"darwin"}else{"linux"},"architecture":std::env::consts::ARCH},"sourceCommit":"1".repeat(40)});
    let service = |id: &str| json!({"artifact":id,"role":"service","executable":"service","arguments":[],"ports":{},"stateDirectories":[],"environment":{},"inheritEnvironment":[]});
    let mut catalog = json!({"schemaVersion":1,"profile":{"schemaVersion":1,"name":"portable-test","artifacts":{"one":artifact,"two":artifact},"services":{"one":service("one"),"two":service("two")}},"order":["one","two"],"files":[{"path":"config/private","content":"{secret:password}:{config:custom.token}","overwrite":false}],"initialise":[],"readiness":{}});
    for index in 2..count {
        let name = format!("service-{index}");
        catalog["profile"]["services"][&name] = service("two");
        catalog["order"].as_array_mut().unwrap().push(json!(name));
    }
    let baseline = source.join("native.json");
    fs::write(&baseline, serde_json::to_vec(&catalog)?)?;
    let state = root.path().canonicalize()?.join("state with spaces");
    let input = root.path().canonicalize()?.join("private.json");
    fs::write(&input, br#"{"custom":{"token":"kept"}}"#)?;
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&input, fs::Permissions::from_mode(0o600))?;
    let options = InstallOptions {
        track: None,
        scope: "local".into(),
        state: state.clone(),
        source: ReleaseSource::Directory(source),
        port_offset: 1250,
        config: Some(input),
    };
    crate::native_install::run("install", &options)?;
    Ok(Installation {
        root,
        state,
        catalog,
        baseline,
    })
}

#[test]
fn portable_update_preserves_unaffected_process_credentials_and_offset() -> Result<()> {
    let installation = installation()?;
    validate_baseline(&installation.state, "local", &installation.baseline)?;
    let before: Value =
        serde_json::from_slice(&fs::read(installation.state.join("processes.json"))?)?;
    let credentials = fs::read(installation.state.join("native-generated.json"))?;
    let secret = fs::read(installation.state.join("config/private"))?;
    let mut revised = installation.catalog.clone();
    let source = installation.root.path().canonicalize()?.join("release");
    let mut bytes = fs::read(source.join("service.tar.gz"))?;
    bytes[4] ^= 1;
    fs::write(source.join("updated.tar.gz"), &bytes)?;
    revised["profile"]["artifacts"]["one"]["archive"] = json!("updated.tar.gz");
    revised["profile"]["artifacts"]["one"]["sha256"] =
        json!(format!("{:x}", Sha256::digest(&bytes)));
    let candidate = source.join("candidate.json");
    fs::write(&candidate, serde_json::to_vec(&revised)?)?;
    assert_eq!(
        apply(
            &installation.state,
            "local",
            &candidate,
            &["one".into()],
            None
        )?["healthy"],
        true
    );
    let after: Value =
        serde_json::from_slice(&fs::read(installation.state.join("processes.json"))?)?;
    assert_ne!(before["one"]["pid"], after["one"]["pid"]);
    assert_eq!(before["two"], after["two"]);
    assert_eq!(
        fs::read(installation.state.join("native-generated.json"))?,
        credentials
    );
    assert_eq!(fs::read(installation.state.join("config/private"))?, secret);
    let receipt: Value =
        serde_json::from_slice(&fs::read(installation.state.join("installation.json"))?)?;
    assert_eq!(receipt["portOffset"], 1250);
    assert_eq!(health(&installation.state, "local")?["healthy"], true);
    // A compatible rollback uses the same renderer and restores only the affected process.
    assert_eq!(
        apply(
            &installation.state,
            "local",
            &installation.baseline,
            &["one".into()],
            None
        )?["healthy"],
        true
    );
    assert_eq!(
        installed(&installation.state, "local")?["profile"]["artifacts"],
        installation.catalog["profile"]["artifacts"]
    );
    let restored: Value =
        serde_json::from_slice(&fs::read(installation.state.join("processes.json"))?)?;
    assert_eq!(after["two"], restored["two"]);
    Ok(())
}

#[test]
fn portable_adapter_rejects_unselected_service_changes_and_mismatched_baselines() -> Result<()> {
    let installation = installation()?;
    let mut revised = installation.catalog.clone();
    revised["profile"]["services"]["two"]["arguments"] = json!(["changed"]);
    let candidate = installation
        .root
        .path()
        .canonicalize()?
        .join("release/candidate.json");
    fs::write(&candidate, serde_json::to_vec(&revised)?)?;
    let before = fs::read(installation.state.join("processes.json"))?;
    assert!(
        apply(
            &installation.state,
            "local",
            &candidate,
            &["one".into()],
            None
        )
        .is_err()
    );
    assert_eq!(fs::read(installation.state.join("processes.json"))?, before);
    revised["profile"]["artifacts"]["one"]["sha256"] = json!("a".repeat(64));
    fs::write(&candidate, serde_json::to_vec(&revised)?)?;
    assert!(validate_baseline(&installation.state, "local", &candidate).is_err());
    assert!(installed(&installation.state, "standalone").is_err());
    Ok(())
}

#[test]
fn native_lifecycle_holds_during_updates_and_serializes_maintenance() -> Result<()> {
    let installation = installation()?;
    let options = InstallOptions {
        track: None,
        scope: "local".into(),
        state: installation.state.clone(),
        source: ReleaseSource::Directory(installation.root.path().canonicalize()?.join("release")),
        port_offset: 1250,
        config: None,
    };
    let lease = crate::host_update::MaintenanceLease::acquire(&installation.state)?;
    assert!(crate::native_install::run("stop", &options).is_err());
    drop(lease);
    fs::create_dir_all(installation.state.join("updates"))?;
    fs::write(installation.state.join("updates/journal.json"), b"{}")?;
    for action in ["install", "start", "stop"] {
        assert!(
            crate::native_install::run(action, &options).is_err(),
            "must hold {action}"
        );
    }
    assert_eq!(
        crate::native_install::run("status", &options)?["ready"],
        true
    );
    fs::remove_file(installation.state.join("updates/journal.json"))?;
    fs::write(installation.state.join("updates/selection.json"), b"{}")?;
    assert!(crate::native_install::run("install", &options).is_err());
    assert_eq!(
        crate::native_install::run("start", &options)?["ready"],
        true
    );
    Ok(())
}

#[test]
fn complete_seventeen_service_fixture_keeps_unselected_processes() -> Result<()> {
    let installation = installation_with_services(17)?;
    let before: Value =
        serde_json::from_slice(&fs::read(installation.state.join("processes.json"))?)?;
    assert_eq!(before.as_object().unwrap().len(), 17);
    assert_eq!(health(&installation.state, "local")?["healthy"], true);
    apply(
        &installation.state,
        "local",
        &installation.baseline,
        &["one".into()],
        None,
    )?;
    let after: Value =
        serde_json::from_slice(&fs::read(installation.state.join("processes.json"))?)?;
    for (name, process) in before.as_object().unwrap() {
        if name != "one" {
            assert_eq!(&after[name], process, "unselected {name}");
        }
    }
    assert_ne!(before["one"]["pid"], after["one"]["pid"]);
    assert!(
        installation
            .state
            .join("native-install-input.json")
            .is_file()
    );
    Ok(())
}

/// An installation that also runs the two services that read the sandbox policies.
struct PolicyReaders {
    installation: Installation,
    candidate: std::path::PathBuf,
}
impl PolicyReaders {
    fn start(policy: &str) -> Result<Self> {
        let installation = installation()?;
        let mut catalog = installation.catalog.clone();
        for name in ["sandbox-access", "sandbox-owner"] {
            catalog["profile"]["services"][name] = catalog["profile"]["services"]["two"].clone();
            catalog["order"].as_array_mut().unwrap().push(json!(name));
        }
        catalog["profile"]["services"]["sandbox-access"]["environment"] =
            json!({"TEST_OLD_POLICY_READER": "{state}/config/sandbox/policies/thread-minion.yaml"});
        let candidate = installation
            .root
            .path()
            .canonicalize()?
            .join("release/candidate.json");
        fs::write(&candidate, serde_json::to_vec(&catalog)?)?;
        let readers = Self {
            installation,
            candidate,
        };
        readers.write_policy(policy)?;
        readers.update(&["sandbox-access", "sandbox-owner"])?;
        Ok(readers)
    }
    /// What `system sandbox prepare` does when the gateway starts.
    fn write_policy(&self, policy: &str) -> Result<()> {
        let policies = self.installation.state.join("config/sandbox/policies");
        fs::create_dir_all(&policies)?;
        Ok(fs::write(policies.join("thread-minion.yaml"), policy)?)
    }
    /// Updates only `services` and returns the recorded processes.
    fn update(&self, services: &[&str]) -> Result<Value> {
        let state = &self.installation.state;
        let services: Vec<String> = services.iter().map(|name| (*name).to_owned()).collect();
        let report = apply(state, "local", &self.candidate, &services, None)?;
        ensure!(report["healthy"] == true, "unhealthy: {report}");
        self.processes()
    }
    fn processes(&self) -> Result<Value> {
        Ok(serde_json::from_slice(&fs::read(
            self.installation.state.join("processes.json"),
        )?)?)
    }
}

/// An update of one service alone must not leave sandbox access and the sandbox owner with
/// different policies: access would refuse every new sandbox.
#[test]
fn a_changed_sandbox_policy_restarts_both_services_that_read_it() -> Result<()> {
    let readers = PolicyReaders::start("version: 1\n")?;
    let before = readers.processes()?;
    readers.write_policy("version: 1\nnetwork_policies: {}\n")?;
    let after = readers.update(&["sandbox-owner"])?;
    for name in ["sandbox-owner", "sandbox-access"] {
        assert_ne!(before[name]["pid"], after[name]["pid"], "{name}");
    }
    assert_eq!(before["two"], after["two"]);
    // With unchanged policies, an update restarts only what it selects.
    let unchanged = readers.update(&["sandbox-owner"])?;
    assert_eq!(after["sandbox-access"], unchanged["sandbox-access"]);
    Ok(())
}

/// Sandbox access restarts for a policy it cannot read, and the update fails. The rollback
/// writes the old policy and does not select sandbox access, but must start it again.
#[test]
fn a_rollback_starts_a_policy_reader_that_did_not_come_up() -> Result<()> {
    let readers = PolicyReaders::start("version: 1\n")?;
    readers.write_policy("version: 1\n# deny_rules\n")?;
    assert!(readers.update(&["sandbox-owner"]).is_err());
    readers.write_policy("version: 1\n")?;
    readers.update(&["sandbox-owner"])?;
    Ok(())
}

#[test]
fn baseline_adoption_rejects_modified_launch_identity_and_literal_arguments() -> Result<()> {
    let installation = installation()?;
    let receipt_path = installation.state.join("installation.json");
    let original: Value = serde_json::from_slice(&fs::read(&receipt_path)?)?;
    for (field, value) in [
        ("executable", json!("other")),
        ("role", json!("agent")),
        ("arguments", json!(["--injected"])),
    ] {
        let mut changed = original.clone();
        changed["catalog"]["profile"]["services"]["one"][field] = value;
        fs::write(&receipt_path, serde_json::to_vec(&changed)?)?;
        assert!(
            validate_baseline(&installation.state, "local", &installation.baseline).is_err(),
            "must reject changed {field}"
        );
    }
    fs::write(receipt_path, serde_json::to_vec(&original)?)?;
    Ok(())
}

/// Adopt a baseline whose identity and Studio are installed with `origin`, `issuer` and
/// `flag` (the signed `--port` flag) in the receipt.
fn adopt_identity(
    installation: &Installation,
    origin: &str,
    issuer: &str,
    flag: &str,
) -> Result<()> {
    let service = |artifact: &str, arguments: Value, environment: Value| json!({"artifact":artifact,"role":"service","executable":"service","arguments":arguments,"ports":{},"stateDirectories":[],"environment":environment,"inheritEnvironment":[]});
    let mut baseline = installation.catalog.clone();
    baseline["profile"]["services"]["identity"] = service(
        "one",
        json!([
            "--studio-origin",
            "{config:studio.STUDIO_PUBLIC_ORIGIN}",
            "--issuer",
            "http://127.0.0.1:{port:identity/http}",
            "--port",
            "{port:identity/http}"
        ]),
        json!({}),
    );
    baseline["profile"]["services"]["studio"] = service(
        "two",
        json!([]),
        json!({"STUDIO_PUBLIC_ORIGIN": "{config:studio.STUDIO_PUBLIC_ORIGIN}"}),
    );
    baseline["order"] = json!(["one", "two", "identity", "studio"]);
    let path = installation
        .root
        .path()
        .canonicalize()?
        .join("release/identity.json");
    fs::write(&path, serde_json::to_vec(&baseline)?)?;
    let receipt_path = installation.state.join("installation.json");
    let original = fs::read(&receipt_path)?;
    let mut receipt: Value = serde_json::from_slice(&original)?;
    let services = &mut receipt["catalog"]["profile"]["services"];
    services["identity"] = service(
        "one",
        json!(["--studio-origin", origin, "--issuer", issuer, flag, "17481"]),
        json!({}),
    );
    services["studio"] = service("two", json!([]), json!({"STUDIO_PUBLIC_ORIGIN": origin}));
    receipt["catalog"]["order"] = baseline["order"].clone();
    fs::write(&receipt_path, serde_json::to_vec(&receipt)?)?;
    let adopted = validate_baseline(&installation.state, "local", &path);
    fs::write(&receipt_path, original)?;
    adopted
}

#[test]
fn baseline_adoption_accepts_only_the_issuer_set_from_the_installs_own_public_origin() -> Result<()>
{
    let installation = installation()?;
    let public = "https://hamster.example.com";
    // A custom-domain install: configure::render sets the issuer to the Studio origin.
    adopt_identity(&installation, public, public, "--port")?;
    // Any other issuer, or the origin anywhere but the issuer, is still refused.
    assert!(adopt_identity(&installation, public, "https://other.example.com", "--port").is_err());
    assert!(adopt_identity(&installation, public, public, "--injected").is_err());
    // A loopback install is unchanged: its loopback issuer matches the signed template,
    // and a public issuer is not accepted for it.
    let local = "http://127.0.0.1:17410";
    adopt_identity(&installation, local, "http://127.0.0.1:17481", "--port")?;
    assert!(adopt_identity(&installation, local, public, "--port").is_err());
    Ok(())
}

#[test]
fn failed_render_restores_generated_credentials_before_any_process_change() -> Result<()> {
    let installation = installation()?;
    let before = fs::read(installation.state.join("native-generated.json"))?;
    let processes = fs::read(installation.state.join("processes.json"))?;
    let mut next = installation.catalog.clone();
    next["profile"]["services"]["two"]["environment"]["CHANGED"] = json!("{secret:new-key}");
    let path = installation
        .root
        .path()
        .canonicalize()?
        .join("release/rejected.json");
    fs::write(&path, serde_json::to_vec(&next)?)?;
    assert!(apply(&installation.state, "local", &path, &["one".into()], None).is_err());
    assert_eq!(
        fs::read(installation.state.join("native-generated.json"))?,
        before
    );
    assert_eq!(
        fs::read(installation.state.join("processes.json"))?,
        processes
    );
    Ok(())
}

#[test]
fn cleanup_only_reclaims_owned_unselected_expanded_artifacts() -> Result<()> {
    use std::collections::BTreeSet;
    let installation = installation()?;
    let source = installation.root.path().canonicalize()?.join("release");
    let original = fs::read(source.join("service.tar.gz"))?;
    let baseline = installation.catalog["profile"]["artifacts"]["one"]["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut owned = Vec::new();
    for revision in [2u8, 3] {
        let mut bytes = original.clone();
        bytes[4] ^= revision;
        let digest = format!("{:x}", Sha256::digest(&bytes));
        owned.push(digest.clone());
        fs::write(source.join("updated.tar.gz"), &bytes)?;
        let mut candidate = installation.catalog.clone();
        candidate["profile"]["artifacts"]["one"]["archive"] = json!("updated.tar.gz");
        candidate["profile"]["artifacts"]["one"]["sha256"] = json!(digest);
        let path = source.join("candidate.json");
        fs::write(&path, serde_json::to_vec(&candidate)?)?;
        apply(&installation.state, "local", &path, &["one".into()], None)?;
    }
    apply(
        &installation.state,
        "local",
        &installation.baseline,
        &["one".into()],
        None,
    )?;
    let unrelated = installation.state.join("artifacts").join("f".repeat(64));
    fs::create_dir(&unrelated)?;
    cleanup(
        &installation.state,
        &BTreeSet::from([baseline.clone(), owned[1].clone()]),
    )?;
    assert!(
        installation
            .state
            .join("artifacts")
            .join(&baseline)
            .is_dir()
    );
    assert!(
        !installation
            .state
            .join("artifacts")
            .join(&owned[0])
            .exists()
    );
    assert!(
        installation
            .state
            .join("artifacts")
            .join(&owned[1])
            .is_dir()
    );
    assert!(unrelated.is_dir());
    cleanup(&installation.state, &BTreeSet::from([baseline]))?;
    assert!(
        !installation
            .state
            .join("artifacts")
            .join(&owned[1])
            .exists()
    );
    assert!(unrelated.is_dir());
    Ok(())
}

#[test]
fn cleanup_rejects_linked_owned_directory_without_touching_its_target() -> Result<()> {
    use std::collections::BTreeSet;
    let root = tempfile::tempdir()?;
    let state = root.path().canonicalize()?.join("state");
    fs::create_dir_all(state.join("updates"))?;
    fs::create_dir_all(state.join("artifacts"))?;
    let digest = "a".repeat(64);
    let outside = root.path().canonicalize()?.join("outside");
    fs::create_dir(&outside)?;
    fs::write(outside.join("keep"), b"retained")?;
    std::os::unix::fs::symlink(&outside, state.join("artifacts").join(&digest))?;
    super::write_json(
        &state.join("updates/portable-artifacts.json"),
        &BTreeSet::from([digest]),
    )?;
    assert!(cleanup(&state, &BTreeSet::new()).is_err());
    assert_eq!(fs::read(outside.join("keep"))?, b"retained");
    Ok(())
}

#[test]
fn baseline_template_preserves_literal_arguments_and_only_declared_substitutions() {
    assert!(matches_template(
        "--state={state}/data",
        "--state=/private/a/data"
    ));
    assert!(!matches_template(
        "--state={state}/data",
        "--state=/private/a/other"
    ));
    assert!(!matches_template("--listen=127.0.0.1", "--listen=0.0.0.0"));
    assert!(!matches_template("{unknown}", "anything"));
    assert!(matches_template(
        "--secret={secret:token}",
        "--secret=unique"
    ));
}

#[test]
fn update_inputs_are_private_and_never_use_ambient_provider_credentials() -> Result<()> {
    let root = tempfile::tempdir()?;
    let state = root.path().canonicalize()?;
    let input = super::input(&state, None)?;
    let value: Value = serde_json::from_slice(&fs::read(input.path())?)?;
    assert_eq!(value, json!({"SYSTEM_CONFIG_INPUT_ONLY":"1"}));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(fs::metadata(input.path())?.permissions().mode() & 0o077, 0);
    let input_path = input.path().to_owned();
    drop(input);
    assert!(!input_path.exists());
    super::write_json(
        &state.join("native-install-input.json"),
        &json!({"custom":{"token":"kept"}}),
    )?;
    let input = super::input(&state, None)?;
    let value: Value = serde_json::from_slice(&fs::read(input.path())?)?;
    assert_eq!(value["custom"]["token"], "kept");
    assert_eq!(value["SYSTEM_CONFIG_INPUT_ONLY"], "1");
    Ok(())
}

#[test]
fn historical_complete_receipt_can_stop_adopt_and_add_identity_without_replacing_state()
-> Result<()> {
    let installation = installation()?;
    let receipt_path = installation.state.join("installation.json");
    let mut receipt: Value = serde_json::from_slice(&fs::read(&receipt_path)?)?;
    let mut old = installation.catalog.clone();
    old["completeSystem"] = json!(true);
    for name in [
        "postgres",
        "studio",
        "agent",
        "discovery",
        "horde",
        "bridge",
        "releases",
        "signals",
        "clickstack",
        "walgit",
        "rustfs",
        "clickhouse",
    ] {
        old["profile"]["services"][name] = old["profile"]["services"]["two"].clone();
        old["order"].as_array_mut().unwrap().push(json!(name));
    }
    old["profile"]["services"]["studio"]["environment"] =
        json!({"STUDIO_PUBLIC_ORIGIN":"http://localhost:18410"});
    receipt["catalog"] = old.clone();
    super::write_json(&receipt_path, &receipt)?;
    fs::write(&installation.baseline, serde_json::to_vec(&old)?)?;
    let parsed = super::read_receipt(&installation.state, "local")?;
    assert!(
        super::validate(&parsed.catalog).is_err(),
        "new candidate admission must reject identityless catalogs"
    );
    validate_baseline(&installation.state, "local", &installation.baseline)?;
    assert!(
        installed(&installation.state, "local")?["profile"]["services"]
            .get("identity")
            .is_none()
    );
    let names: Vec<String> = parsed.catalog.order.clone();
    runtime::start_selected(&parsed.catalog, &installation.state, &names)?;
    assert_eq!(health(&installation.state, "local")?["healthy"], true);
    let options = InstallOptions {
        track: None,
        scope: "local".into(),
        state: installation.state.clone(),
        source: ReleaseSource::Directory(installation.root.path().canonicalize()?.join("release")),
        port_offset: 1250,
        config: None,
    };
    crate::native_install::run("stop", &options)?;
    assert_eq!(health(&installation.state, "local")?["healthy"], false);
    crate::native_install::run("start", &options)?;
    let before: Value =
        serde_json::from_slice(&fs::read(installation.state.join("processes.json"))?)?;
    let credentials = fs::read(installation.state.join("native-generated.json"))?;
    let private = fs::read(installation.state.join("config/private"))?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let actual_port = listener.local_addr()?.port();
    ensure!(actual_port > 2274, "fixture ephemeral port is too low");
    drop(listener);
    let mut next = old;
    next["profile"]["artifacts"]["zitadel"] = next["profile"]["artifacts"]["two"].clone();
    next["profile"]["services"]["identity"] = json!({"artifact":"zitadel","role":"service","executable":"service","arguments":["--studio-origin","http://localhost:18410","--issuer","http://localhost:18883"],"ports":{"http":actual_port-1250},"stateDirectories":[],"environment":{"TEST_HTTP_PORT":"{port:http}"},"inheritEnvironment":[]});
    let position = next["order"]
        .as_array()
        .unwrap()
        .iter()
        .position(|name| name == "studio")
        .unwrap();
    next["order"]
        .as_array_mut()
        .unwrap()
        .insert(position, json!("identity"));
    next["readiness"]["identity"] = json!({"tcpPort":"http"});
    let candidate = installation
        .root
        .path()
        .canonicalize()?
        .join("release/identity-candidate.json");
    fs::write(&candidate, serde_json::to_vec(&next)?)?;
    assert_eq!(
        apply(
            &installation.state,
            "local",
            &candidate,
            &["identity".into()],
            None
        )?["healthy"],
        true
    );
    let after: Value =
        serde_json::from_slice(&fs::read(installation.state.join("processes.json"))?)?;
    for (name, process) in before.as_object().unwrap() {
        assert_eq!(&after[name], process, "existing process changed: {name}");
    }
    assert!(after.get("identity").is_some());
    assert_eq!(
        fs::read(installation.state.join("native-generated.json"))?,
        credentials
    );
    assert_eq!(
        fs::read(installation.state.join("config/private"))?,
        private
    );
    let adopted = super::read_receipt(&installation.state, "local")?;
    assert_eq!(adopted.port_offset, Some(1250));
    assert!(adopted.catalog.profile.services.contains_key("identity"));
    assert!(
        !adopted.catalog.profile.services["studio"]
            .environment
            .contains_key("SYSTEM_PLATFORM_TELEMETRY_STATE_DIR")
    );
    Ok(())
}

#[test]
fn unselected_studio_keeps_recorded_telemetry_settings_and_nothing_else() -> Result<()> {
    let installation = installation()?;
    let root = installation.root.path().canonicalize()?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let identity_port = listener.local_addr()?.port();
    ensure!(identity_port > 2274, "fixture ephemeral port is too low");
    drop(listener);
    let mut catalog = installation.catalog.clone();
    catalog["completeSystem"] = json!(true);
    catalog["profile"]["artifacts"]["zitadel"] = catalog["profile"]["artifacts"]["two"].clone();
    for name in [
        "postgres",
        "identity",
        "studio",
        "agent",
        "releases",
        "signals",
        "clickstack",
        "walgit",
        "rustfs",
        "clickhouse",
    ] {
        catalog["profile"]["services"][name] = catalog["profile"]["services"]["two"].clone();
        catalog["order"].as_array_mut().unwrap().push(json!(name));
    }
    catalog["profile"]["services"]["identity"] = json!({"artifact":"zitadel","role":"service","executable":"service","arguments":["--studio-origin","unset","--issuer","unset"],"ports":{"http":identity_port-1250},"stateDirectories":[],"environment":{"TEST_HTTP_PORT":"{port:http}"},"inheritEnvironment":[]});
    catalog["readiness"]["identity"] = json!({"tcpPort":"http"});
    catalog["profile"]["services"]["studio"]["environment"] =
        json!({"STUDIO_PUBLIC_ORIGIN":"http://localhost:18410"});
    let mut rendered: Catalog = serde_json::from_value(catalog.clone())?;
    let options = InstallOptions {
        track: None,
        scope: "local".into(),
        state: installation.state.clone(),
        source: ReleaseSource::Directory(root.join("release")),
        port_offset: 1250,
        config: Some(root.join("private.json")),
    };
    configure::render(&mut rendered, &options, &installation.state)?;
    let recorded = "/recorded/platform-telemetry";
    rendered
        .profile
        .services
        .get_mut("studio")
        .unwrap()
        .environment
        .insert(
            "SYSTEM_PLATFORM_TELEMETRY_STATE_DIR".into(),
            recorded.into(),
        );
    let receipt_path = installation.state.join("installation.json");
    let mut receipt: Value = serde_json::from_slice(&fs::read(&receipt_path)?)?;
    receipt["catalog"] = serde_json::to_value(&rendered)?;
    super::write_json(&receipt_path, &receipt)?;
    runtime::start_selected(&rendered, &installation.state, &["studio".into()])?;
    let candidate = root.join("release/complete-candidate.json");
    fs::write(&candidate, serde_json::to_vec(&catalog)?)?;
    let studio_state_dir = |installation: &Installation| -> Result<String> {
        Ok(super::read_receipt(&installation.state, "local")?
            .catalog
            .profile
            .services["studio"]
            .environment["SYSTEM_PLATFORM_TELEMETRY_STATE_DIR"]
            .clone())
    };
    let processes = |installation: &Installation| -> Result<Value> {
        Ok(serde_json::from_slice(&fs::read(
            installation.state.join("processes.json"),
        )?)?)
    };

    // Only some fixture services run, so these assert admission, not overall health.
    let before = processes(&installation)?;
    apply(
        &installation.state,
        "local",
        &candidate,
        &["one".into()],
        None,
    )?;
    assert_eq!(processes(&installation)?["studio"], before["studio"]);
    assert_eq!(studio_state_dir(&installation)?, recorded);

    apply(
        &installation.state,
        "local",
        &candidate,
        &["studio".into()],
        None,
    )?;
    assert_ne!(processes(&installation)?["studio"], before["studio"]);
    assert_eq!(
        studio_state_dir(&installation)?,
        installation
            .state
            .join("data/platform-telemetry")
            .display()
            .to_string()
    );

    catalog["profile"]["services"]["studio"]["environment"]["STUDIO_SIGNED_CHANGE"] = json!("1");
    fs::write(&candidate, serde_json::to_vec(&catalog)?)?;
    let error = apply(
        &installation.state,
        "local",
        &candidate,
        &["one".into()],
        None,
    )
    .expect_err("a signed Studio change needs Studio selected");
    assert!(
        error
            .to_string()
            .contains("update changes an unselected native service: studio"),
        "{error:#}"
    );
    Ok(())
}

/// A complete catalog whose applications manifest names `version`, so rendering it
/// writes the platform telemetry release label into Studio.
fn released_catalog(installation: &Installation, version: &str) -> Value {
    let mut catalog = installation.catalog.clone();
    catalog["completeSystem"] = json!(true);
    catalog["profile"]["artifacts"]["zitadel"] = catalog["profile"]["artifacts"]["two"].clone();
    for name in [
        "postgres",
        "identity",
        "studio",
        "agent",
        "releases",
        "signals",
        "clickstack",
        "walgit",
        "rustfs",
        "clickhouse",
    ] {
        catalog["profile"]["services"][name] = catalog["profile"]["services"]["two"].clone();
        catalog["order"].as_array_mut().unwrap().push(json!(name));
    }
    catalog["profile"]["services"]["postgres"]["ports"] = json!({"http":17432});
    catalog["profile"]["services"]["identity"]["artifact"] = json!("zitadel");
    catalog["profile"]["services"]["identity"]["arguments"] =
        json!(["--studio-origin", "unset", "--issuer", "unset"]);
    catalog["profile"]["services"]["identity"]["ports"] = json!({"http":2000});
    catalog["readiness"]["identity"] = json!({"tcpPort":"http"});
    catalog["applications"] = json!({"studioArtifact":"two","studioPath":"studio","agentArtifact":"two","agentPath":"agent","manifest":{"version":version}});
    catalog
}

/// Render `version` through the host path, which skips application bootstrap, and
/// record it as the installed receipt. Returns the private input.
fn install_released(installation: &Installation, version: &str) -> Result<std::path::PathBuf> {
    let root = installation.root.path().canonicalize()?;
    let input = root.join("host-input.json");
    super::write_json(
        &input,
        &json!({"custom":{"token":"kept"},"host":{"enrollment":"deferred","installation_id":"9cd0eda3-c8d7-4bb4-815b-2d6657b0c8bc","public_origin":"https://tenant.tryhamster.dev"},"_host_artifacts":{"two":root.join("host-artifacts")}}),
    )?;
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&input, fs::Permissions::from_mode(0o600))?;
    let mut catalog: Catalog = serde_json::from_value(released_catalog(installation, version))?;
    let options = InstallOptions {
        track: None,
        scope: "local".into(),
        state: installation.state.clone(),
        source: ReleaseSource::Directory(root.join("release")),
        port_offset: 1250,
        config: Some(input.clone()),
    };
    configure::render(&mut catalog, &options, &installation.state)?;
    let receipt_path = installation.state.join("installation.json");
    let mut receipt: Value = serde_json::from_slice(&fs::read(&receipt_path)?)?;
    receipt["catalog"] = serde_json::to_value(&catalog)?;
    super::write_json(&receipt_path, &receipt)?;
    Ok(input)
}

fn release_candidate(installation: &Installation, version: &str) -> Result<std::path::PathBuf> {
    let candidate = installation
        .root
        .path()
        .canonicalize()?
        .join(format!("release/candidate-{version}.json"));
    fs::write(
        &candidate,
        serde_json::to_vec(&released_catalog(installation, version))?,
    )?;
    Ok(candidate)
}

fn studio_telemetry_release(installation: &Installation) -> Result<Option<String>> {
    Ok(super::read_receipt(&installation.state, "local")?
        .catalog
        .profile
        .services["studio"]
        .environment
        .get("SYSTEM_PLATFORM_TELEMETRY_RELEASE")
        .cloned())
}

#[test]
fn newer_release_without_studio_keeps_studio_release_label() -> Result<()> {
    let installation = installation()?;
    let input = install_released(&installation, "r1")?;
    assert_eq!(
        studio_telemetry_release(&installation)?.as_deref(),
        Some("r1")
    );
    let newer = release_candidate(&installation, "r2")?;
    apply(
        &installation.state,
        "local",
        &newer,
        &["one".into()],
        Some(&input),
    )?;
    assert_eq!(
        studio_telemetry_release(&installation)?.as_deref(),
        Some("r1")
    );
    Ok(())
}

#[test]
fn update_and_rollback_of_a_receipt_from_before_telemetry_leave_studio_running() -> Result<()> {
    let installation = installation()?;
    let input = install_released(&installation, "r1")?;
    // A receipt rendered before the telemetry settings existed records none of them.
    let receipt_path = installation.state.join("installation.json");
    let mut receipt: Value = serde_json::from_slice(&fs::read(&receipt_path)?)?;
    receipt["catalog"]["profile"]["services"]["studio"]["environment"]
        .as_object_mut()
        .unwrap()
        .retain(|key, _| !key.starts_with("SYSTEM_PLATFORM_TELEMETRY_"));
    super::write_json(&receipt_path, &receipt)?;
    let newer = release_candidate(&installation, "r2")?;
    let update = apply(
        &installation.state,
        "local",
        &newer,
        &["one".into()],
        Some(&input),
    );
    // The engine's restore applies the prior catalog with the same service selection.
    let prior = release_candidate(&installation, "r1")?;
    let rollback = apply(
        &installation.state,
        "local",
        &prior,
        &["one".into()],
        Some(&input),
    );
    assert!(
        update.is_ok() && rollback.is_ok(),
        "update: {update:?}\nrollback: {rollback:?}"
    );
    assert_eq!(studio_telemetry_release(&installation)?, None);
    Ok(())
}

#[test]
fn explicit_retirement_stops_only_old_owned_process_and_preserves_state() -> Result<()> {
    let installation = installation()?;
    let before: Value =
        serde_json::from_slice(&fs::read(installation.state.join("processes.json"))?)?;
    let data = fs::read(installation.state.join("config/private"))?;
    let mut next = installation.catalog.clone();
    next["profile"]["services"]
        .as_object_mut()
        .unwrap()
        .remove("two");
    next["order"] = json!(["one"]);
    let candidate = installation
        .root
        .path()
        .canonicalize()?
        .join("release/retired.json");
    fs::write(&candidate, serde_json::to_vec(&next)?)?;
    assert!(apply(&installation.state, "local", &candidate, &[], None).is_err());
    let retired = BTreeSet::from(["two".to_owned()]);
    assert_eq!(
        transition(
            &installation.state,
            "local",
            &candidate,
            &[],
            None,
            &installation.catalog,
            &retired
        )?["healthy"],
        true
    );
    let after: Value =
        serde_json::from_slice(&fs::read(installation.state.join("processes.json"))?)?;
    assert_eq!(before["one"], after["one"]);
    assert!(after.get("two").is_none());
    assert_eq!(data, fs::read(installation.state.join("config/private"))?);
    assert_eq!(
        super::read_receipt(&installation.state, "local")?.port_offset,
        Some(1250)
    );
    // Interrupted post-receipt retry is idempotent against the same original catalog.
    transition(
        &installation.state,
        "local",
        &candidate,
        &[],
        None,
        &installation.catalog,
        &retired,
    )?;
    Ok(())
}

#[test]
fn issuer_hold_keeps_localhost_identities_off_numeric_issuer_catalogs() {
    let state = Path::new("/state");
    let numeric = Some("http://127.0.0.1:{port:identity/http}");
    let reason = configure::issuer_hold(state, Some("http://localhost:18883"), numeric)
        .expect("a localhost identity cannot take a numeric issuer catalog");
    assert!(reason.contains("http://localhost:18883"));
    assert!(reason.contains("http://127.0.0.1:18883"));
    assert!(reason.contains("system stop --state-dir /state"));
    assert!(reason.contains("system install --state-dir <new directory>"));
    // A new identity is provisioned at 127.0.0.1, and one already there keeps it.
    assert_eq!(configure::issuer_hold(state, None, numeric), None);
    assert_eq!(
        configure::issuer_hold(state, Some("http://127.0.0.1:18883"), numeric),
        None
    );
    // Catalogs without local sandbox access keep a recorded localhost issuer.
    for template in [Some("http://localhost:{port:identity/http}"), None] {
        assert_eq!(
            configure::issuer_hold(state, Some("http://localhost:18883"), template),
            None
        );
    }
    // Hosted issuers are not loopback identities.
    assert_eq!(
        configure::issuer_hold(state, Some("https://id.example.com"), numeric),
        None
    );
}

#[test]
fn localhost_identity_holds_sandbox_catalog_before_any_process_change() -> Result<()> {
    let installation = installation()?;
    let identity = installation.state.join("config/studio-identity");
    fs::create_dir_all(&identity)?;
    fs::write(
        identity.join("installation.json"),
        br#"{"issuer":"http://localhost:18883"}"#,
    )?;
    let processes = fs::read(installation.state.join("processes.json"))?;
    let generated = fs::read(installation.state.join("native-generated.json"))?;
    let mut next = installation.catalog.clone();
    next["profile"]["artifacts"]["zitadel"] = next["profile"]["artifacts"]["two"].clone();
    next["profile"]["services"]["studio"] = json!({"artifact":"two","role":"service","executable":"service","arguments":[],"ports":{},"stateDirectories":[],"environment":{"STUDIO_PUBLIC_ORIGIN":"http://localhost:18410"},"inheritEnvironment":[]});
    next["profile"]["services"]["identity"] = json!({"artifact":"zitadel","role":"service","executable":"service","arguments":["--studio-origin","http://localhost:18410","--issuer","http://127.0.0.1:{port:identity/http}"],"ports":{"http":17633},"stateDirectories":[],"environment":{},"inheritEnvironment":[]});
    for name in ["identity", "studio"] {
        next["order"].as_array_mut().unwrap().push(json!(name));
    }
    let reason = hold(&installation.state, &next)?.context("localhost identity must hold")?;
    assert!(reason.contains("http://127.0.0.1:18883"));
    let path = installation
        .root
        .path()
        .canonicalize()?
        .join("release/local-sandbox.json");
    fs::write(&path, serde_json::to_vec(&next)?)?;
    let error = apply(
        &installation.state,
        "local",
        &path,
        &["identity".into(), "studio".into()],
        None,
    )
    .unwrap_err();
    assert_eq!(format!("{error:#}"), reason);
    assert_eq!(
        fs::read(installation.state.join("processes.json"))?,
        processes
    );
    assert_eq!(
        fs::read(installation.state.join("native-generated.json"))?,
        generated
    );
    // Without a recorded identity, the same catalog provisions a 127.0.0.1 issuer.
    fs::remove_file(identity.join("installation.json"))?;
    assert_eq!(hold(&installation.state, &next)?, None);
    assert_eq!(hold(&installation.state, &installation.catalog)?, None);
    Ok(())
}

#[test]
fn pre_sandbox_localhost_identity_is_held_without_a_target_release() -> Result<()> {
    let installation = installation()?;
    let state = &installation.state;
    let mut catalog = installation.catalog.clone();
    catalog["profile"]["artifacts"]["zitadel"] = catalog["profile"]["artifacts"]["two"].clone();
    catalog["profile"]["services"]["identity"] = json!({"artifact":"zitadel","role":"service","executable":"service","arguments":["--issuer","http://localhost:{port:identity/http}"],"ports":{"http":17481},"stateDirectories":[],"environment":{},"inheritEnvironment":[]});
    let legacy: Catalog = serde_json::from_value(catalog.clone())?;
    let reason = configure::legacy_issuer_hold(state, Some("http://localhost:21481"), &legacy)
        .context("a pre-sandbox localhost identity must hold")?;
    assert!(reason.contains("predates"));
    assert!(reason.contains("cannot be applied over it"));
    assert!(reason.contains("http://127.0.0.1:21481"));
    // An identity at 127.0.0.1, a catalog that already has sandbox access, and an
    // installation without a dedicated identity are not held.
    assert_eq!(
        configure::legacy_issuer_hold(state, Some("http://127.0.0.1:21481"), &legacy),
        None
    );
    assert_eq!(configure::legacy_issuer_hold(state, None, &legacy), None);
    catalog["profile"]["services"]["sandbox-access"] =
        catalog["profile"]["services"]["two"].clone();
    let current: Catalog = serde_json::from_value(catalog)?;
    assert_eq!(
        configure::legacy_issuer_hold(state, Some("http://localhost:21481"), &current),
        None
    );
    let plain: Catalog = serde_json::from_value(installation.catalog.clone())?;
    assert_eq!(
        configure::legacy_issuer_hold(state, Some("http://localhost:21481"), &plain),
        None
    );
    Ok(())
}
