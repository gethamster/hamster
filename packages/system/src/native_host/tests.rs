use super::*;
fn config() -> Config {
    serde_json::from_value(json!({"schema_version":1,"installation_id":"","tenant_id":"tenant-a","public_origin":"https://tenant-a.tryhamster.dev","state_dir":"/var/lib/system","release_dir":"/opt/system/distribution","catalog_path":"/opt/system/distribution/native.json","enrollment":"deferred","artifact_bucket":"system-test-system-artifacts","status_bucket":"system-test-tenant-state","status_prefix":"runtime-status/tenant-a/","update_manifest_uri":"gs://system-test-system-artifacts/channels/stable.json","trusted_public_key":"/etc/system/releases-public-key.pem"})).unwrap()
}

#[test]
fn protected_host_policy_is_strict_and_requires_explicit_general() -> Result<()> {
    let mut value = serde_json::to_value(config())?;
    value["general_release_only"] = json!("true");
    assert!(serde_json::from_value::<Config>(value.clone()).is_err());
    value["general_release_only"] = json!(true);
    for track in [
        json!(null),
        json!("developer-preview"),
        json!("early-release"),
        json!("unknown"),
    ] {
        value["initial_track"] = track;
        if let Ok(config) = serde_json::from_value::<Config>(value.clone()) {
            assert!(config.validate().is_err());
        }
    }
    value["initial_track"] = json!("general-release");
    serde_json::from_value::<Config>(value)?.validate()?;
    Ok(())
}

#[test]
fn alternate_host_config_cannot_remove_enrolled_general_policy() -> Result<()> {
    let _backend = mock::Guard::new();
    let (_temporary, path, mut protected) = host_fixture()?;
    protected.general_release_only = true;
    protected.initial_track = Some(crate::release_tracks::Track::GeneralRelease);
    config::private_json(&protected.service_config(), &protected)?;
    let before = fs::read(protected.service_config())?;
    protected.general_release_only = false;
    config::private_json(&path, &protected)?;
    assert!(Config::read(&path).is_err());
    assert_eq!(fs::read(protected.service_config())?, before);
    protected.general_release_only = true;
    config::private_json(&path, &protected)?;
    assert!(Config::read(&path)?.general_release_only);
    Ok(())
}

#[test]
fn protected_rebootstrap_rejects_unqualified_state_before_host_writes() -> Result<()> {
    struct Unused;
    impl crate::host_update::Storage for Unused {
        fn fetch(&self, _: &str, _: &str, _: u64, _: &mut dyn std::io::Write) -> Result<bool> {
            anyhow::bail!("unqualified state must fail before fetching")
        }
        fn report(&self, _: &str, _: &str, _: &[u8]) -> Result<()> {
            anyhow::bail!("unqualified state must fail before reporting")
        }
    }
    let _backend = mock::Guard::new();
    let (_temporary, path, mut config) = host_fixture()?;
    config.general_release_only = true;
    config.initial_track = Some(crate::release_tracks::Track::GeneralRelease);
    config::private_json(&path, &config)?;
    fs::write(config.state_dir.join("host-catalog.json"), b"{}")?;
    fs::write(&config.trusted_public_key, b"unused")?;
    let before = mock::commands();
    let error = lifecycle::bootstrap_with_source(&path, &Unused).unwrap_err();
    assert!(error.to_string().contains("already qualified"), "{error:#}");
    assert_eq!(mock::commands(), before);
    assert!(!config.service_config().exists());
    assert!(!config.state_dir.join("updates/selection.json").exists());
    assert!(!config.state_dir.join(".maintenance.lock").exists());
    assert!(!config.state_dir.join("installation-id").exists());
    Ok(())
}

#[test]
fn managed_firstboot_missing_track_writes_no_identity_or_units() -> Result<()> {
    struct Missing;
    impl crate::host_update::Storage for Missing {
        fn fetch(&self, _: &str, _: &str, _: u64, _: &mut dyn std::io::Write) -> Result<bool> {
            Ok(false)
        }
        fn report(&self, _: &str, _: &str, _: &[u8]) -> Result<()> {
            anyhow::bail!("unexpected report")
        }
    }
    let _backend = mock::Guard::new();
    let (_temporary, path, mut config) = host_fixture()?;
    config.initial_track = Some(crate::release_tracks::Track::GeneralRelease);
    config::private_json(&path, &config)?;
    let before = mock::commands();
    assert!(lifecycle::bootstrap_with_source(&path, &Missing).is_err());
    assert_eq!(mock::commands(), before);
    for name in [
        "installation-id",
        "host-service.json",
        "host-catalog.json",
        ".maintenance.lock",
    ] {
        assert!(
            !config.state_dir.join(name).exists(),
            "unexpected firstboot write {name}"
        );
    }
    Ok(())
}
#[test]
fn rejects_injected_origins_and_paths() {
    let valid = config();
    assert!(valid.validate().is_ok());
    let mut bad = valid.clone();
    bad.public_origin = "http://other.test/path".into();
    assert!(bad.validate().is_err());
    let mut bad = valid.clone();
    bad.state_dir = "/var/lib/../etc".into();
    assert!(bad.validate().is_err());
    let mut bad = valid.clone();
    bad.tenant_id = "x\nExecStart=evil".into();
    assert!(bad.validate().is_err());
    let mut bad = valid;
    bad.status_prefix = "runtime-status/other/".into();
    assert!(bad.validate().is_err());
}
#[test]
fn generates_all_units_from_catalog_order_without_secrets() -> Result<()> {
    let catalog = json!({"order":["postgres","studio","agent"],"profile":{"services":{"postgres":{},"studio":{},"agent":{}}}});
    let units = units::render(&config(), &catalog)?;
    for name in ["postgres", "studio", "agent"] {
        let unit = &units[&format!("system-native-{name}.service")];
        assert!(unit.contains("User=system\n"));
        assert!(unit.contains("Restart=on-failure"));
        assert!(unit.contains(&format!("host exec {name}")));
        assert!(unit.contains("MemoryAccounting=true"));
        assert!(unit.contains("LogRateLimitBurst=200"));
        assert!(unit.contains("NoNewPrivileges=true"));
        assert!(unit.contains("ConditionPathExists=!/var/lib/system/updates/quiesced.json"));
        assert!(!unit.contains("docker"));
    }
    assert!(units["system-native-studio.service"].contains("After=system-native-postgres.service"));
    assert!(units["system-native-agent.service"].contains("After=system-native-studio.service"));
    assert!(units["system-native-update.timer"].contains("OnUnitActiveSec=60s"));
    assert!(units["system-native-os-maintenance.timer"].contains("03:00:00 UTC"));
    Ok(())
}
#[test]
fn minute_update_timer_bounds_coalescing_within_observation_freshness() -> Result<()> {
    let catalog = json!({"order":["agent"]});
    let units = units::render(&config(), &catalog)?;
    let timer = &units["system-native-update.timer"];
    let seconds = |key: &str| -> Result<Option<u64>> {
        timer
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{key}=")))
            .map(|value| {
                Ok(value
                    .strip_suffix('s')
                    .context("timer duration must use seconds")?
                    .parse()?)
            })
            .transpose()
    };
    let interval = seconds("OnUnitActiveSec")?.context("update interval missing")?;
    let jitter = seconds("RandomizedDelaySec")?.context("update jitter missing")?;
    // systemd defaults AccuracySec to one minute when the unit omits it.
    let accuracy = seconds("AccuracySec")?.unwrap_or(60);
    assert_eq!(interval, 60);
    assert_eq!(jitter, 15);
    assert!(
        interval + jitter + accuracy <= 90,
        "update scheduling allowance {}s exceeds the 90s observation window",
        interval + jitter + accuracy
    );
    assert_eq!(accuracy, 1);
    Ok(())
}

#[test]
fn unit_generation_rejects_service_injection_and_duplicate_order() {
    for order in [json!(["bad\nExecStart=evil"]), json!(["studio", "studio"])] {
        assert!(units::render(&config(), &json!({"order":order})).is_err());
    }
}
#[test]
fn maintenance_window_is_strictly_utc_and_quiescence_holds_lease() -> Result<()> {
    assert!(!maintenance::in_window(2));
    assert!(maintenance::in_window(3));
    assert!(!maintenance::in_window(4));
    let temp = tempfile::tempdir()?;
    let mut config = config();
    config.state_dir = temp.path().canonicalize()?;
    let first = maintenance::lease(&config)?;
    assert!(maintenance::lease(&config).is_err());
    drop(first);
    fs::create_dir_all(temp.path().join("updates"))?;
    fs::write(temp.path().join("updates/quiesced.json"), "{}")?;
    assert!(maintenance::available(&config).is_err());
    Ok(())
}

#[test]
fn host_identity_is_retained_and_private_configuration_is_required() -> Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let mut config = config();
    config.state_dir = root.join("data");
    config.release_dir = root.join("release");
    config.catalog_path = root.join("release/catalog.json");
    config.trusted_public_key = root.join("key.pem");
    fs::create_dir(&config.state_dir)?;
    let id = uuid::Uuid::new_v4().to_string();
    fs::write(config.state_dir.join("installation-id"), &id)?;
    let path = root.join("host.json");
    super::config::private_json(&path, &config)?;
    assert_eq!(Config::read(&path)?.installation_id, id);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
    assert!(Config::read(&path).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    let link = root.join("link.json");
    symlink(&path, &link)?;
    assert!(Config::read(&link).is_err());
    fs::write(config.state_dir.join("installation-id"), "malformed")?;
    assert!(Config::read(&path).is_err());
    Ok(())
}
#[test]
fn complete_catalog_helpers_are_retained_and_services_do_not_own_updater() -> Result<()> {
    let names = [
        "postgres",
        "clickhouse",
        "rustfs",
        "walgit",
        "mongodb",
        "clickstack-api",
        "clickstack",
        "signals",
        "admission",
        "releases",
        "horde",
        "horde-setup",
        "bridge",
        "runs",
        "discovery",
        "identity",
        "studio",
        "agent",
    ];
    let rendered = units::render(&config(), &json!({"order":names}))?;
    assert_eq!(
        rendered
            .keys()
            .filter(|n| n.starts_with("system-native-") && n.ends_with(".service"))
            .count(),
        20
    );
    assert!(rendered["system-native.target"].contains("system-native-horde-setup.service"));
    let updater = &rendered["system-native-update.service"];
    assert!(!updater.contains("PartOf=system-native.target"));
    assert!(!updater.contains("ConditionPathExists"));
    assert!(
        rendered["system-native-studio.service"]
            .contains("ReadOnlyPaths=/opt/system/prepared /var/lib/system/updates")
    );
    assert!(rendered["system-native.slice"].contains("MemorySwapMax=2G"));
    Ok(())
}
#[test]
fn portable_lifecycle_is_unchanged_without_baked_host_config() -> Result<()> {
    if !cfg!(target_os = "linux") || !Path::new("/etc/system/host.json").exists() {
        assert!(maybe_run(&["status".into()])?.is_none());
    }
    Ok(())
}

fn host_fixture() -> Result<(tempfile::TempDir, PathBuf, Config)> {
    use sha2::{Digest, Sha256};
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let data = root.join("data");
    let release = root.join("release");
    fs::create_dir_all(&data)?;
    fs::create_dir_all(&release)?;
    let tar = root.join("artifact.tar");
    let file = fs::File::create(&tar)?;
    let mut builder = tar::Builder::new(file);
    let code = b"#!/bin/sh\nexit 0\n";
    let mut header = tar::Header::new_gnu();
    header.set_size(code.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    builder.append_data(&mut header, "bin/service", &code[..])?;
    builder.append_data(&mut header, "bin/system", &code[..])?;
    builder.finish()?;
    drop(builder);
    let output = std::process::Command::new("gzip")
        .arg("-c")
        .arg(tar)
        .output()?;
    ensure!(output.status.success(), "fixture gzip failed");
    fs::write(release.join("service.tar.gz"), &output.stdout)?;
    let artifact = json!({"archive":"service.tar.gz","sha256":format!("{:x}",Sha256::digest(&output.stdout)),"bytes":output.stdout.len(),"platform":{"os":if cfg!(target_os="macos"){"darwin"}else{std::env::consts::OS},"architecture":if cfg!(target_arch="aarch64"){"arm64"}else{std::env::consts::ARCH}},"sourceCommit":"a".repeat(40)});
    let names = [
        "postgres",
        "clickhouse",
        "rustfs",
        "walgit",
        "mongodb",
        "clickstack-api",
        "clickstack",
        "signals",
        "admission",
        "releases",
        "horde",
        "horde-setup",
        "bridge",
        "runs",
        "discovery",
        "identity",
        "studio",
        "agent",
    ];
    let mut services = serde_json::Map::new();
    for name in names {
        services.insert(name.into(),json!({"artifact":"service","role":if name=="agent"{"agent"}else{"service"},"executable":"bin/service","arguments":[],"ports":{},"stateDirectories":[format!("data/{name}")],"environment":{},"inheritEnvironment":[]}));
    }
    services["postgres"]["ports"] = json!({"http":17432});
    services["identity"]["artifact"] = json!("zitadel");
    services["identity"]["ports"] = json!({"http":18883});
    services["identity"]["arguments"] = json!([
        "--studio-origin",
        "https://tenant-a.tryhamster.dev",
        "--issuer",
        "https://tenant-a.tryhamster.dev"
    ]);
    let catalog = json!({"schemaVersion":1,"completeSystem":true,"profile":{"schemaVersion":1,"name":"host-test","artifacts":{"service":artifact,"zitadel":artifact},"services":services},"order":names,"readiness":{"identity":{"tcpPort":"http"}}});
    let mut config = config();
    config.state_dir = data;
    config.release_dir = release;
    config.catalog_path = config.release_dir.join("catalog.json");
    config.trusted_public_key = root.join("key.pem");
    config::private_json(&config.catalog_path, &catalog)?;
    let path = root.join("host.json");
    config::private_json(&path, &config)?;
    // Model a fully verified legacy image cache, rather than a missing payload.
    let profile = config.release_dir.join("fixture-profile.json");
    fs::write(&profile, serde_json::to_vec(&catalog["profile"])?)?;
    crate::native_profile::prepare(&profile, &config.state_dir.join("updates/prepared"))?;
    Ok((temp, path, config))
}
#[test]
fn bootstrap_and_reboot_preserve_identity_and_persistent_quiescence() -> Result<()> {
    let _backend = mock::Guard::new();
    let (_temp, path, config) = host_fixture()?;
    let report = lifecycle::bootstrap(&path)?;
    assert_eq!(report["healthy"], true);
    assert_eq!(report["services"].as_object().unwrap().len(), 18);
    let identity = Config::read(&path)?.installation_id;
    assert!(uuid::Uuid::parse_str(&identity).is_ok());
    assert_eq!(lifecycle::bootstrap(&path)?["installation_id"], identity);
    let credentials = fs::read(config.state_dir.join("credentials.json"))?;
    fs::write(
        config.state_dir.join("updates/quiesced.json"),
        "{\"operation_id\":\"replacement\"}",
    )?;
    let report = lifecycle::bootstrap(&path)?;
    assert_eq!(report["state"], "quiesced");
    assert!(lifecycle::start(&path).is_err());
    assert_eq!(
        credentials,
        fs::read(config.state_dir.join("credentials.json"))?
    );
    let calls = mock::commands();
    assert!(calls.iter().any(|a| a
        == &[
            "start",
            "system-native-update.timer",
            "system-native-os-maintenance.timer"
        ]));
    Ok(())
}
#[test]
fn lifecycle_status_and_targeted_update_obey_catalog_order_and_fail_closed() -> Result<()> {
    let _backend = mock::Guard::new();
    let (_temp, path, config) = host_fixture()?;
    lifecycle::bootstrap(&path)?;
    assert!(installed_catalog(&path)?["completeSystem"] == true);
    let report = apply_catalog(&path, &config.catalog_path, &["studio".into()])?;
    assert_eq!(report["healthy"], true);
    assert_eq!(report["services"].as_object().unwrap().len(), 1);
    mock::inactive("system-native-agent.service");
    assert_eq!(health(&path, &[])?["healthy"], false);
    assert_eq!(
        health(&path, &["agent".into()])?["services"]["agent"]["restart_count"],
        2
    );
    assert!(health(&path, &["unknown".into()]).is_err());
    let before = mock::commands().len();
    quiesce(&path)?;
    let calls = mock::commands();
    let stops = &calls[before..];
    assert_eq!(
        stops.first().unwrap(),
        &["stop", "system-native-agent.service"]
    );
    assert_eq!(
        stops.last().unwrap(),
        &["stop", "system-native-postgres.service"]
    );
    mock::fail("system-native-studio.service");
    assert!(resume(&path).is_err());
    Ok(())
}

#[test]
fn host_dispatch_validates_exact_arguments_and_serializes_lifecycle() -> Result<()> {
    let _backend = mock::Guard::new();
    let (_temp, path, config) = host_fixture()?;
    let path = path.display().to_string();
    assert!(run(&[]).is_err());
    assert!(run(&["status".into()]).is_err());
    assert!(
        run(&[
            "status".into(),
            "unexpected".into(),
            "--config".into(),
            path.clone()
        ])
        .is_err()
    );
    let command = |action: &str| vec![action.to_owned(), "--config".into(), path.clone()];
    assert_eq!(run(&command("bootstrap"))?["healthy"], true);
    assert_eq!(run(&command("status"))?["healthy"], true);
    let held = maintenance::lease(&config)?;
    assert!(run(&command("start")).is_err());
    drop(held);
    assert_eq!(run(&command("stop"))?["state"], "stopped");
    assert_eq!(run(&command("start"))?["healthy"], true);
    assert!(run(&command("nonsense")).is_err());
    assert!(
        run(&[
            "exec".into(),
            "unknown".into(),
            "--config".into(),
            path.clone()
        ])
        .is_err()
    );
    assert_eq!(
        run(&[
            "initialize".into(),
            "agent".into(),
            "--config".into(),
            path.clone()
        ])?["initialized"],
        "agent"
    );
    assert_eq!(
        run(&["wait-ready".into(), "agent".into(), "--config".into(), path])?["ready"],
        "agent"
    );
    Ok(())
}

#[test]
fn native_host_initializers_are_verified_once_and_reject_modified_software() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let _backend = mock::Guard::new();
    let (_temp, _path, config) = host_fixture()?;
    let mut catalog: Value = serde_json::from_slice(&fs::read(&config.catalog_path)?)?;
    catalog["initialise"] = json!([{"service":"postgres","executable":"bin/service","arguments":[],"unlessExists":"data/postgres/setup-marker"}]);
    config::private_json(&config.catalog_path, &catalog)?;
    crate::native_install::host::prepare_updates(&config, &config.catalog_path)?;
    let catalog = crate::native_install::host::render(&config, &config.catalog_path)?;
    crate::native_install::host::initialize(&config, &catalog, "postgres")?;
    let marker = config.state_dir.join("data/postgres/setup-marker");
    assert!(marker.is_file());
    let digest = catalog["profile"]["artifacts"]["service"]["sha256"]
        .as_str()
        .unwrap();
    let program = config
        .state_dir
        .join("updates/prepared/artifacts")
        .join(digest)
        .join("bin/service");
    // Model an unprivileged-writable code path, not a trusted root administrator.
    fs::set_permissions(&program, fs::Permissions::from_mode(0o777))?;
    fs::write(program, b"#!/bin/sh\nexit 42\n")?;
    crate::native_install::host::initialize(&config, &catalog, "postgres")?;
    fs::remove_file(marker)?;
    assert!(crate::native_install::host::initialize(&config, &catalog, "postgres").is_err());
    assert!(crate::native_install::host::initialize(&config, &catalog, "unknown").is_err());
    Ok(())
}
#[test]
fn native_host_readiness_keeps_tcp_and_http_checks_and_denies_redirects() -> Result<()> {
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };
    let (_temp, _path, config) = host_fixture()?;
    let mut catalog: Value = serde_json::from_slice(&fs::read(&config.catalog_path)?)?;
    let tcp = TcpListener::bind("127.0.0.1:0")?;
    let port = tcp.local_addr()?.port();
    catalog["profile"]["services"]["agent"]["ports"] = json!({"http":port});
    catalog["readiness"] = json!({"agent":{"tcpPort":"http"}});
    assert!(crate::native_install::host::ready(
        &config, &catalog, "agent"
    )?);
    drop(tcp);
    // Keep the negative probe's port reserved without accepting connections.
    // A dropped listener leaves its port available to concurrent tests.
    let closed = tokio::net::TcpSocket::new_v4()?;
    closed.bind(([127, 0, 0, 1], 0).into())?;
    catalog["profile"]["services"]["agent"]["ports"] = json!({"http":closed.local_addr()?.port()});
    assert!(!crate::native_install::host::ready(
        &config, &catalog, "agent"
    )?);
    drop(closed);
    for (status, expected) in [
        ("200 OK", true),
        ("302 Found", false),
        ("503 Unavailable", false),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        catalog["readiness"] = json!({"agent":{"http":format!("http://127.0.0.1:{port}/ready")}});
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0; 4096];
            let _ = stream.read(&mut buffer).unwrap();
            stream.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nLocation: http://127.0.0.1:1/\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
        });
        assert_eq!(
            crate::native_install::host::ready(&config, &catalog, "agent")?,
            expected
        );
        worker.join().unwrap();
    }
    assert!(crate::native_install::host::ready(
        &config, &catalog, "horde"
    )?);
    assert!(crate::native_install::host::ready(&config, &catalog, "unknown").is_err());
    Ok(())
}

#[test]
fn immutable_image_preparation_verifies_signed_seed_without_tenant_state() -> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use p384::{
        ecdsa::{Signature, SigningKey, signature::Signer},
        pkcs8::{EncodePublicKey, LineEnding},
    };
    use sha2::{Digest, Sha256};
    let _backend = mock::Guard::new();
    let (_temp, _path, config) = host_fixture()?;
    let catalog_bytes = fs::read(&config.catalog_path)?;
    let catalog: Value = serde_json::from_slice(&catalog_bytes)?;
    let artifact = &catalog["profile"]["artifacts"]["service"];
    let key = SigningKey::from_bytes((&[11u8; 48]).into())?;
    let pem = key.verifying_key().to_public_key_pem(LineEnding::LF)?;
    fs::write(&config.trusted_public_key, pem)?;
    let payload = serde_json::to_vec(
        &json!({"schema_version":1,"generation":1,"release_id":"r1","system_version":"1","platform":"linux-x86_64","catalog":{"uri":"gs://system-test-system-artifacts/r1/catalog.json","sha256":format!("{:x}",Sha256::digest(&catalog_bytes)),"bytes":catalog_bytes.len()},"artifacts":{"service":{"kind":"dependency","version":"1","uri":"gs://system-test-system-artifacts/r1/service.tar.gz","sha256":artifact["sha256"],"bytes":artifact["bytes"],"source_commit":artifact["sourceCommit"]},"zitadel":{"kind":"dependency","version":"1","uri":"gs://system-test-system-artifacts/r1/service.tar.gz","sha256":artifact["sha256"],"bytes":artifact["bytes"],"source_commit":artifact["sourceCommit"]}},"compatibility":{"host_protocol_min":1,"host_protocol_max":1,"backward_compatible":true,"store_schema_ranges":{}}}),
    )?;
    let signature: Signature = key.sign(&payload);
    let envelope = json!({"schema_version":1,"key_id":"test","payload":STANDARD.encode(payload),"signature":STANDARD.encode(signature.to_der().as_bytes())});
    fs::write(
        config.release_dir.join("manifest.json"),
        serde_json::to_vec(&envelope)?,
    )?;
    assert_eq!(lifecycle::prepare(&config)?["mutable_state_created"], false);
    assert!(!config.state_dir.join("installation-id").exists());
    assert!(!config.state_dir.join("credentials.json").exists());
    let mut changed = catalog;
    changed["completeSystem"] = json!(false);
    config::private_json(&config.catalog_path, &changed)?;
    assert!(lifecycle::prepare(&config).is_err());
    Ok(())
}

#[test]
fn targeted_restart_has_ordering_without_stop_propagation() -> Result<()> {
    let _backend = mock::Guard::new();
    let (_temp, path, config) = host_fixture()?;
    lifecycle::bootstrap(&path)?;
    let before = mock::commands().len();
    apply_catalog(&path, &config.catalog_path, &["signals".into()])?;
    let calls = mock::commands();
    let stopped: Vec<_> = calls[before..]
        .iter()
        .filter(|v| v.first().map(String::as_str) == Some("stop"))
        .collect();
    assert_eq!(
        stopped,
        vec![&vec![
            "stop".to_owned(),
            "system-native-signals.service".to_owned()
        ]]
    );
    for (name, unit) in units::render(&config, &installed_catalog(&path)?)? {
        if name.ends_with(".service") {
            assert!(!unit.lines().any(|line| line.starts_with("Requires=")));
        }
    }
    Ok(())
}
#[test]
fn os_maintenance_rejects_any_pending_update_journal_before_packages() -> Result<()> {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir()?;
    let mut config = config();
    config.state_dir = temp.path().canonicalize()?;
    let updates = config.state_dir.join("updates");
    fs::create_dir(&updates)?;
    let journal = updates.join("journal.json");
    for contents in [
        "{\"phase\":\"applying\"}",
        "{\"phase\":\"rolling_back\"}",
        "invalid",
    ] {
        fs::write(&journal, contents)?;
        let mut calls = Vec::new();
        let outcome = maintenance::maintain(
            &config,
            || 3,
            |args| {
                calls.push(args.join(" "));
                Ok(())
            },
            || true,
        );
        assert!(
            outcome.is_err(),
            "any durable journal must block maintenance"
        );
        assert!(
            calls.is_empty(),
            "no apt or reboot while recovery is pending"
        );
    }
    fs::remove_file(&journal)?;
    symlink(updates.join("missing"), &journal)?;
    assert!(maintenance::maintain(&config, || 3, |_| panic!("dangling journal"), || true).is_err());
    fs::remove_file(&journal)?;
    fs::remove_dir(&updates)?;
    fs::write(&updates, "not a directory")?;
    assert!(maintenance::maintain(&config, || 3, |_| panic!("metadata error"), || true).is_err());
    Ok(())
}
#[test]
fn os_maintenance_rechecks_pending_update_before_reboot_and_recovers_after_removal() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut config = config();
    config.state_dir = temp.path().canonicalize()?;
    fs::create_dir(config.state_dir.join("updates"))?;
    let journal = config.state_dir.join("updates/journal.json");
    let mut calls = Vec::new();
    let outcome = maintenance::maintain(
        &config,
        || 3,
        |args| {
            calls.push(args.join(" "));
            if args == ["/usr/bin/unattended-upgrade"] {
                fs::write(&journal, "{\"phase\":\"unknown\"}")?;
            }
            Ok(())
        },
        || true,
    );
    assert!(outcome.is_err());
    assert_eq!(
        calls,
        ["/usr/bin/apt-get update", "/usr/bin/unattended-upgrade"]
    );
    fs::remove_file(&journal)?;
    let report = maintenance::maintain(&config, || 3, |_| Ok(()), || false)?;
    assert_eq!(report["security_updates"], "applied");
    Ok(())
}

#[test]
fn os_maintenance_preserves_an_unfinished_reader_installation() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut config = config();
    config.state_dir = temp.path().canonicalize()?;
    fs::create_dir(config.state_dir.join("updates"))?;
    fs::write(
        config.state_dir.join("updates/reader-journal.json"),
        "pending",
    )?;
    assert!(
        maintenance::maintain(
            &config,
            || 3,
            |_| panic!("pending reader must prevent OS mutation"),
            || true
        )
        .is_err()
    );
    Ok(())
}
#[test]
fn security_maintenance_holds_lock_and_reboots_only_inside_window() -> Result<()> {
    let (_temp, _path, config) = host_fixture()?;
    let mut calls = Vec::new();
    let report = maintenance::maintain(
        &config,
        || 3,
        |args| {
            assert!(maintenance::lease(&config).is_err());
            calls.push(args.join(" "));
            Ok(())
        },
        || true,
    )?;
    assert_eq!(report["reboot"], "requested");
    assert_eq!(
        calls,
        vec![
            "/usr/bin/apt-get update",
            "/usr/bin/unattended-upgrade",
            "reboot"
        ]
    );
    let mut hours = [3, 4].into_iter();
    let mut calls = Vec::new();
    let report = maintenance::maintain(
        &config,
        || hours.next().unwrap(),
        |args| {
            calls.push(args.join(" "));
            Ok(())
        },
        || true,
    )?;
    assert_eq!(report["reboot"], "next_maintenance_window");
    assert!(!calls.contains(&"reboot".into()));
    assert!(maintenance::maintain(&config, || 4, |_| panic!("outside window"), || true).is_err());
    assert!(
        maintenance::maintain(&config, || 3, |_| anyhow::bail!("package failure"), || true)
            .is_err()
    );
    fs::create_dir_all(config.state_dir.join("updates"))?;
    fs::write(config.state_dir.join("updates/quiesced.json"), "{}")?;
    assert!(maintenance::maintain(&config, || 3, |_| panic!("quiesced"), || true).is_err());
    Ok(())
}
#[test]
fn os_configuration_disables_other_reboot_owners_and_bounds_journal() -> Result<()> {
    let _backend = mock::Guard::new();
    let temp = tempfile::tempdir()?;
    maintenance::configure_under(temp.path())?;
    let apt = fs::read_to_string(temp.path().join("apt/apt.conf.d/99system-maintenance"))?;
    assert!(apt.contains("Automatic-Reboot \"false\""));
    assert!(apt.contains("#clear Unattended-Upgrade::Allowed-Origins"));
    assert!(!apt.contains("${distro_codename}-updates"));
    let journal = fs::read_to_string(
        temp.path()
            .join("systemd/journald.conf.d/system-bounds.conf"),
    )?;
    assert!(journal.contains("SystemMaxUse=100M"));
    assert_eq!(mock::commands().len(), 3);
    Ok(())
}

#[test]
fn selected_system_helper_replaces_root_cli_atomically_and_rollback_restores_it() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let _backend = mock::Guard::new();
    let (_temp, path, config) = host_fixture()?;
    lifecycle::bootstrap(&path)?;
    let bin = config.state_dir.parent().unwrap().join("bin");
    fs::create_dir_all(&bin)?;
    let target = bin.join("system");
    fs::write(&target, b"previous root CLI")?;
    let mut raw: Value = serde_json::from_slice(&fs::read(&config.catalog_path)?)?;
    raw["profile"]["artifacts"]["system-helper"] = raw["profile"]["artifacts"]["service"].clone();
    apply_catalog(&path, &config.catalog_path, &["signals".into()])?;
    assert_eq!(fs::read(&target)?, b"previous root CLI");
    config::private_json(&config.catalog_path, &raw)?;
    // Updating only this helper's service must also update the root launcher/updater.
    raw["profile"]["services"]["admission"]["artifact"] = "system-helper".into();
    config::private_json(&config.catalog_path, &raw)?;
    apply_catalog(&path, &config.catalog_path, &["admission".into()])?;
    assert_eq!(fs::read(&target)?, b"#!/bin/sh\nexit 0\n");
    assert_eq!(fs::metadata(&target)?.permissions().mode() & 0o777, 0o755);
    fs::write(&target, b"newer CLI from replacement image")?;
    apply_catalog(&path, &config.catalog_path, &[])?;
    assert_eq!(fs::read(&target)?, b"#!/bin/sh\nexit 0\n");
    let digest = raw["profile"]["artifacts"]["system-helper"]["sha256"]
        .as_str()
        .unwrap();
    fs::write(
        config
            .state_dir
            .join("updates/prepared/artifacts")
            .join(digest)
            .join("bin/system"),
        b"tampered",
    )?;
    fs::write(&target, b"prior CLI must survive failed staging")?;
    assert!(apply_catalog(&path, &config.catalog_path, &["admission".into()]).is_err());
    assert_eq!(fs::read(target)?, b"prior CLI must survive failed staging");
    Ok(())
}

#[test]
fn untrusted_empty_prepared_parents_are_not_repaired_or_staged() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let _backend = mock::Guard::new();
    for relative in ["updates", "updates/prepared", "updates/prepared/artifacts"] {
        let (_temp, path, config) = host_fixture()?;
        let artifacts = config.state_dir.join("updates/prepared/artifacts");
        fs::remove_dir_all(&artifacts)?;
        fs::create_dir(&artifacts)?;
        let untrusted = config.state_dir.join(relative);
        fs::set_permissions(&untrusted, fs::Permissions::from_mode(0o777))?;
        let before = fs::read_dir(config.state_dir.join("updates"))?.count();
        assert!(
            crate::native_install::host::prepare_updates(&config, &config.catalog_path).is_err()
        );
        assert_eq!(
            fs::read_dir(config.state_dir.join("updates"))?.count(),
            before
        );
        assert!(lifecycle::bootstrap(&path).is_err());
        assert_eq!(
            fs::metadata(&untrusted)?.permissions().mode() & 0o777,
            0o777
        );
        fs::set_permissions(&untrusted, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}
#[test]
fn untrusted_receipt_is_not_promoted_by_bootstrap_permission_repair() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let _backend = mock::Guard::new();
    let (_temp, path, config) = host_fixture()?;
    let catalog = crate::native_install::host::load(&config.catalog_path)?;
    let digest = catalog["profile"]["artifacts"]["service"]["sha256"]
        .as_str()
        .unwrap();
    let receipt = config
        .state_dir
        .join("updates/prepared/artifacts")
        .join(digest)
        .join("receipt.json");
    fs::set_permissions(&receipt, fs::Permissions::from_mode(0o666))?;
    assert!(lifecycle::bootstrap(&path).is_err());
    assert_eq!(fs::metadata(receipt)?.permissions().mode() & 0o777, 0o666);
    Ok(())
}
#[test]
fn image_prepare_does_not_fix_an_untrusted_empty_artifacts_parent() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let _backend = mock::Guard::new();
    let (temp, _path, config) = host_fixture()?;
    let destination = temp.path().canonicalize()?.join("image-prepared");
    let artifacts = destination.join("artifacts");
    fs::create_dir_all(&artifacts)?;
    fs::set_permissions(&artifacts, fs::Permissions::from_mode(0o777))?;
    assert!(crate::native_install::host::prepare(&config.catalog_path, &destination).is_err());
    assert_eq!(fs::metadata(artifacts)?.permissions().mode() & 0o777, 0o777);
    Ok(())
}

#[test]
fn explicit_retirement_removes_owned_unit_and_activates_controller_without_service_binding()
-> Result<()> {
    let _backend = mock::Guard::new();
    let (_temp, path, config) = host_fixture()?;
    lifecycle::bootstrap(&path)?;
    let previous: Value = serde_json::from_slice(&fs::read(&config.catalog_path)?)?;
    let mut next = previous.clone();
    next["profile"]["services"]
        .as_object_mut()
        .unwrap()
        .remove("admission");
    next["order"]
        .as_array_mut()
        .unwrap()
        .retain(|name| name != "admission");
    next["profile"]["artifacts"]["system-helper"] = next["profile"]["artifacts"]["service"].clone();
    let candidate = config.release_dir.join("next.json");
    config::private_json(&candidate, &next)?;
    let root = config.state_dir.parent().unwrap();
    fs::create_dir_all(root.join("bin"))?;
    let retired = std::collections::BTreeSet::from(["admission".to_owned()]);
    let old_unit = root.join("units/system-native-admission.service");
    fs::write(&old_unit, "foreign unit")?;
    let before = mock::commands().len();
    assert!(
        lifecycle::transition_catalog(&path, &candidate, &[], &previous, &retired, true).is_err()
    );
    assert_eq!(mock::commands().len(), before);
    fs::write(
        &old_unit,
        &units::render(&config, &previous)?["system-native-admission.service"],
    )?;
    lifecycle::transition_catalog(&path, &candidate, &[], &previous, &retired, true)?;
    assert!(!old_unit.exists());
    assert!(root.join("bin/system").is_file());
    mock::inactive("system-native-admission.service");
    lifecycle::transition_catalog(&path, &candidate, &[], &previous, &retired, true)?;
    let calls = mock::commands();
    assert!(calls[before..].contains(&vec![
        "disable".into(),
        "system-native-admission.service".into()
    ]));
    assert!(calls[before..].iter().all(|call| {
        call.first().is_none_or(|verb| verb != "stop")
            || call
                .get(1)
                .is_some_and(|unit| unit == "system-native-admission.service")
    }));
    Ok(())
}

#[test]
fn reliable_native_transition_uses_each_catalog_order_with_interleaved_retirement() -> Result<()> {
    for next_selected_order in [["walgit", "agent"], ["agent", "walgit"]] {
        let _backend = mock::Guard::new();
        let (_temp, path, config) = host_fixture()?;
        lifecycle::bootstrap(&path)?;
        let previous: Value = serde_json::from_slice(&fs::read(&config.catalog_path)?)?;
        let mut next = previous.clone();
        next["profile"]["services"]
            .as_object_mut()
            .unwrap()
            .remove("admission");
        let mut order = next["order"].as_array().unwrap().clone();
        order.retain(|name| name != "admission" && name != "walgit" && name != "agent");
        order.extend(next_selected_order.iter().map(|name| json!(name)));
        next["order"] = json!(order);
        let candidate = config.release_dir.join("next.json");
        config::private_json(&candidate, &next)?;
        let retired = std::collections::BTreeSet::from(["admission".to_owned()]);
        let selected = ["agent".to_owned(), "walgit".to_owned()];
        let before = mock::commands().len();
        lifecycle::transition_catalog(&path, &candidate, &selected, &previous, &retired, false)?;
        let calls = mock::commands();
        let events = calls[before..]
            .iter()
            .filter(|call| matches!(call[0].as_str(), "stop" | "start" | "disable"))
            .cloned()
            .collect::<Vec<_>>();
        let mut expected = vec![
            vec!["stop".to_owned(), "system-native-agent.service".to_owned()],
            vec![
                "stop".to_owned(),
                "system-native-admission.service".to_owned(),
            ],
            vec![
                "disable".to_owned(),
                "system-native-admission.service".to_owned(),
            ],
            vec!["stop".to_owned(), "system-native-walgit.service".to_owned()],
        ];
        expected.extend(
            next_selected_order
                .iter()
                .map(|name| vec!["start".to_owned(), format!("system-native-{name}.service")]),
        );
        assert_eq!(events, expected);
        assert!(
            !config
                .state_dir
                .parent()
                .unwrap()
                .join("units/system-native-admission.service")
                .exists()
        );

        mock::inactive("system-native-admission.service");
        let before = mock::commands().len();
        lifecycle::transition_catalog(
            &path,
            &config.catalog_path,
            &["admission".into(), "agent".into(), "walgit".into()],
            &next,
            &Default::default(),
            false,
        )?;
        let calls = mock::commands();
        let events = calls[before..]
            .iter()
            .filter(|call| matches!(call[0].as_str(), "stop" | "start"))
            .cloned()
            .collect::<Vec<_>>();
        let mut expected = next_selected_order
            .iter()
            .rev()
            .map(|name| vec!["stop".to_owned(), format!("system-native-{name}.service")])
            .collect::<Vec<_>>();
        expected.extend(
            ["walgit", "admission", "agent"]
                .iter()
                .map(|name| vec!["start".to_owned(), format!("system-native-{name}.service")]),
        );
        assert_eq!(events, expected);
    }
    Ok(())
}

#[test]
fn reliable_native_transition_empty_selection_only_retires_removed_services() -> Result<()> {
    let _backend = mock::Guard::new();
    let (_temp, path, config) = host_fixture()?;
    lifecycle::bootstrap(&path)?;
    let previous: Value = serde_json::from_slice(&fs::read(&config.catalog_path)?)?;
    let mut next = previous.clone();
    next["profile"]["services"]
        .as_object_mut()
        .unwrap()
        .remove("admission");
    next["order"]
        .as_array_mut()
        .unwrap()
        .retain(|name| name != "admission");
    let candidate = config.release_dir.join("next.json");
    config::private_json(&candidate, &next)?;
    let before = mock::commands().len();
    lifecycle::transition_catalog(
        &path,
        &candidate,
        &[],
        &previous,
        &std::collections::BTreeSet::from(["admission".to_owned()]),
        false,
    )?;
    let calls = mock::commands();
    let events = calls[before..]
        .iter()
        .filter(|call| matches!(call[0].as_str(), "stop" | "start" | "disable"))
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(
        events,
        vec![
            vec![
                "stop".to_owned(),
                "system-native-admission.service".to_owned()
            ],
            vec![
                "disable".to_owned(),
                "system-native-admission.service".to_owned()
            ],
        ]
    );
    let before = mock::commands().len();
    lifecycle::transition_catalog(&path, &candidate, &[], &next, &Default::default(), false)?;
    let calls = mock::commands();
    assert!(
        calls[before..]
            .iter()
            .all(|call| { !matches!(call[0].as_str(), "stop" | "start" | "disable") })
    );
    Ok(())
}

#[test]
fn reliable_native_resume_intent_excludes_os_maintenance() -> Result<()> {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir()?;
    let mut config = config();
    config.state_dir = temp.path().canonicalize()?;
    let updates = config.state_dir.join("updates");
    fs::create_dir(&updates)?;
    let intent = updates.join("resume-pending.json");
    for contents in [
        "{\"schema_version\":1,\"operation_id\":\"replacement\",\"generation\":2}",
        "invalid",
    ] {
        fs::write(&intent, contents)?;
        assert!(
            maintenance::maintain(
                &config,
                || 3,
                |_| panic!("OS mutation during pending resume"),
                || true
            )
            .is_err()
        );
    }
    fs::remove_file(&intent)?;
    symlink(updates.join("missing"), &intent)?;
    assert!(
        maintenance::maintain(
            &config,
            || 3,
            |_| panic!("OS mutation with dangling intent"),
            || true
        )
        .is_err()
    );
    Ok(())
}

fn added_replay_catalogs(
    config: &Config,
    selected_order: [&str; 2],
) -> Result<(Value, Value, PathBuf, PathBuf)> {
    let mut prior: Value = serde_json::from_slice(&fs::read(&config.catalog_path)?)?;
    let order = prior["order"].as_array_mut().unwrap();
    order.retain(|name| name != "walgit");
    order.push(json!("walgit"));
    let mut next = prior.clone();
    let mut added = next["profile"]["services"]["walgit"].clone();
    added["stateDirectories"] = json!(["data/replay-added"]);
    next["profile"]["services"]["replay-added"] = added;
    let order = next["order"].as_array_mut().unwrap();
    order.retain(|name| name != "walgit");
    order.extend(selected_order.iter().map(|name| json!(name)));
    let prior_path = config.release_dir.join("replay-prior.json");
    let next_path = config.release_dir.join("replay-next.json");
    config::private_json(&prior_path, &prior)?;
    config::private_json(&next_path, &next)?;
    Ok((prior, next, prior_path, next_path))
}

fn replay_added_service(selected_order: [&str; 2], reverse_restore: bool) -> Result<()> {
    use crate::host_update::{Host, NativeHost};

    let _backend = mock::Guard::new();
    let (_temp, path, config) = host_fixture()?;
    let (prior, next, prior_path, next_path) = added_replay_catalogs(&config, selected_order)?;
    config::private_json(
        &config.catalog_path,
        if reverse_restore { &next } else { &prior },
    )?;
    lifecycle::bootstrap(&path)?;
    let host = NativeHost { config_path: path };
    if reverse_restore {
        host.transition(
            &prior_path,
            &["walgit".into()],
            &next,
            &std::collections::BTreeSet::from(["replay-added".into()]),
            false,
        )?;
    }
    let added_unit = config
        .state_dir
        .parent()
        .unwrap()
        .join("units/system-native-replay-added.service");
    assert!(!added_unit.exists());
    assert_eq!(host.installed()?["order"], prior["order"]);
    let selected = ["replay-added".to_owned(), "walgit".to_owned()];
    let before = mock::commands().len();
    mock::inactive("system-native-replay-added.service");
    mock::interrupt_after_start("system-native-replay-added.service");
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            host.transition(&next_path, &selected, &prior, &Default::default(), false)
        }))
        .is_err()
    );
    assert!(added_unit.is_file());
    assert_eq!(host.installed()?["order"], next["order"]);
    let calls = mock::commands();
    let interrupted = calls[before..]
        .iter()
        .filter(|call| matches!(call[0].as_str(), "stop" | "start"))
        .cloned()
        .collect::<Vec<_>>();
    let mut expected = vec![vec![
        "stop".to_owned(),
        "system-native-walgit.service".to_owned(),
    ]];
    for name in selected_order {
        expected.push(vec![
            "start".to_owned(),
            format!("system-native-{name}.service"),
        ]);
        if name == "replay-added" {
            break;
        }
    }
    assert_eq!(interrupted, expected);

    let before = mock::commands().len();
    host.transition(&next_path, &selected, &prior, &Default::default(), false)?;
    let calls = mock::commands();
    let replayed = calls[before..]
        .iter()
        .filter(|call| matches!(call[0].as_str(), "stop" | "start"))
        .cloned()
        .collect::<Vec<_>>();
    let mut expected = selected_order
        .iter()
        .rev()
        .map(|name| vec!["stop".to_owned(), format!("system-native-{name}.service")])
        .collect::<Vec<_>>();
    expected.extend(
        selected_order
            .iter()
            .map(|name| vec!["start".to_owned(), format!("system-native-{name}.service")]),
    );
    assert_eq!(replayed, expected, "reverse restore: {reverse_restore}");
    Ok(())
}

#[test]
fn reliable_native_transition_replay_added_after_dependency() -> Result<()> {
    replay_added_service(["walgit", "replay-added"], false)
}

#[test]
fn reliable_native_transition_replay_added_before_dependency() -> Result<()> {
    replay_added_service(["replay-added", "walgit"], false)
}

#[test]
fn reliable_native_transition_replay_reverse_restore_added_after_dependency() -> Result<()> {
    replay_added_service(["walgit", "replay-added"], true)
}

#[test]
fn reliable_native_transition_replay_reverse_restore_added_before_dependency() -> Result<()> {
    replay_added_service(["replay-added", "walgit"], true)
}

mod replay_ownership;
mod replay_retirement;
