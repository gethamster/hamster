use super::super::*;
use super::{Lifecycle, Plan, check_owned, digest, lifecycle_on, plan};
use crate::install::{InstallOptions, ReleaseSource};

#[path = "apps_retained_docker_provenance_tests.rs"]
mod provenance;

#[path = "apps_retained_docker_update_tests.rs"]
mod update;

#[test]
fn legacy_retained_environment_keeps_its_protocol_and_owner_during_projection() {
    let mut f = Fixture::new();
    for (old, current) in [
        (
            "ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON",
            "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON",
        ),
        ("ADAM_FOUNDRY_TOOLS_URL", "ADAM_STUDIO_TOOLS_URL"),
    ] {
        let value = f.owner.environment.remove(current).unwrap();
        f.owner.environment.insert(old.into(), value);
    }
    let original = f.owner.environment.clone();
    let output = plan(&f.p, &f.owner).unwrap();
    assert_eq!(
        output.environment["ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON"],
        original["ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON"]
    );
    assert_eq!(
        output.environment["ADAM_FOUNDRY_TOOLS_URL"],
        "http://studio.system.svc.cluster.local:8080"
    );
    assert!(!output.environment.contains_key("ADAM_STUDIO_TOOLS_URL"));
    assert!(
        !output
            .environment
            .contains_key("ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON")
    );
    assert_eq!(f.owner.environment, original);
    f.owner.environment.insert(
        "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON".into(),
        "{}".into(),
    );
    assert!(
        plan(&f.p, &f.owner)
            .err()
            .unwrap()
            .to_string()
            .contains("conflicting")
    );
}

struct Fixture {
    _temp: tempfile::TempDir,
    _socket: std::os::unix::net::UnixListener,
    p: PreparedInstall,
    owner: RetainedNative,
    prior: Value,
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().canonicalize().unwrap();
        private_directory(&state.join("apps")).unwrap();
        private_directory(&state.join("apps/native")).unwrap();
        private_directory(&state.join("apps/spool")).unwrap();
        private_directory(&state.join("workspaces")).unwrap();
        let socket = state.join("docker.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        private_json(
            &state.join("images.json"),
            &json!({"docker":{"socket":socket,"workspace_root":state.join("workspaces")}}),
        )
        .unwrap();
        let release = state.join("releases/old");
        let package = release.join("native/retained-package");
        fs::create_dir_all(package.join("bin")).unwrap();
        fs::write(
            package.join("bin/native_package.py"),
            "import sys\nassert sys.argv[1] == 'verify'\n",
        )
        .unwrap();
        let deployment = format!("build:{}", "a".repeat(32));
        let native = json!({"platform":{"os":"Linux","architecture":"aarch64"},"artifacts":{"nativeDeploymentId":deployment,"binarySha256":"b".repeat(64),"compiledManifestSha256":"c".repeat(64),"sourceGraphSha256":"d".repeat(64)},"application":{"revision":"source:old"},"source":{"gitCommit":"e".repeat(40)},"adamSdk":{"version":"fixture"}});
        private_json(&package.join("manifest.json"), &native).unwrap();
        let tar_path = release.join("package.tar");
        let mut tar = tar::Builder::new(fs::File::create(&tar_path).unwrap());
        tar.append_dir_all("retained-package", &package).unwrap();
        tar.finish().unwrap();
        drop(tar);
        let archive = release.join("package.tar.gz");
        let output = std::process::Command::new("gzip")
            .args(["-c"])
            .arg(&tar_path)
            .output()
            .unwrap();
        assert!(output.status.success());
        fs::write(&archive, output.stdout).unwrap();
        fs::remove_file(tar_path).unwrap();
        let image_archive = release.join("image.tar.gz");
        fs::write(&image_archive, b"synthetic image archive; never loaded").unwrap();
        let asset = |path: &PathBuf| json!({"bytes":path.metadata().unwrap().len(),"sha256":digest(fs::File::open(path).unwrap()).unwrap()});
        let prior = json!({"schemaVersion":1,"repository":"gethamster/system","compositionProfile":"host-docker","applications":{"agent":{"standalone":{"asset":"package.tar.gz","nativeDeploymentId":deployment,"binarySha256":native["artifacts"]["binarySha256"],"compiledManifestSha256":native["artifacts"]["compiledManifestSha256"],"sourceGraphSha256":native["artifacts"]["sourceGraphSha256"],"sourceRevision":native["application"]["revision"],"sourceCommit":native["source"]["gitCommit"],"adamSdk":native["adamSdk"]}}},"images":{"standalone/core/discover":{"imageId":format!("sha256:{}", "f".repeat(64)),"nativePackageManifestSha256":digest(fs::File::open(package.join("manifest.json")).unwrap()).unwrap(),"nativeDeploymentId":deployment}},"imageArchives":[{"asset":"image.tar.gz","imageIds":[format!("sha256:{}", "f".repeat(64))]}],"assets":{"package.tar.gz":asset(&archive),"image.tar.gz":asset(&image_archive)}});
        private_json(&release.join("distribution-manifest.json"), &prior).unwrap();
        let owner = RetainedNative { package_root:package, deployment_id:deployment, url:"http://127.0.0.1:31999".into(), environment:Environment::from([
            ("SYSTEM_AGENT_STATE_DIR".into(),state.join("apps/native").to_str().unwrap().into()),
            ("SYSTEM_OBSERVATION_SPOOL".into(),state.join("apps/spool").to_str().unwrap().into()),
            ("ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON".into(),json!({"org":{"applicationId":"system-agent","revision":"source:old","url":"http://127.0.0.1:31999"}}).to_string()),
            ("ADAM_STUDIO_TOOLS_URL".into(),"http://127.0.0.1:old".into()),
            ("TUARA_API_KEY".into(),"synthetic-private-key".into()),
        ]) };
        let p = PreparedInstall {
            options: InstallOptions {
                track: None,
                scope: "standalone".into(),
                state: state.clone(),
                source: ReleaseSource::Directory(state.clone()),
                port_offset: 0,
                config: None,
            },
            manifest: json!({"compositionProfile":"host-docker"}),
            release_root: release,
            studio_root: state.clone(),
            agent_root: state.clone(),
            resources_root: state,
        };
        Self {
            _temp: temp,
            _socket: listener,
            p,
            owner,
            prior,
        }
    }
    fn save_prior(&self, value: &Value) {
        private_json(
            &self.p.release_root.join("distribution-manifest.json"),
            value,
        )
        .unwrap();
    }
}

fn inspected(plan: &Plan) -> Value {
    let mut labels = plan.service["labels"].clone();
    labels["com.docker.compose.project"] = json!(plan.project);
    json!({"Image":plan.image,"Name":format!("/{}",plan.service["container_name"].as_str().unwrap()),"Config":{"Labels":labels,"Entrypoint":plan.service["entrypoint"],"User":"0:0","Cmd":[]},"HostConfig":{"ReadonlyRootfs":true,"PortBindings":{"17510/tcp":[{"HostIp":"127.0.0.1","HostPort":"31999"}]}},"Mounts":plan.service["volumes"].as_array().unwrap().iter().map(|v|json!({"Type":"bind","Source":v["source"],"Destination":v["target"],"RW":v["read_only"]!=true})).collect::<Vec<_>>(),"NetworkSettings":{"Ports":{"17510/tcp":[{"HostIp":"127.0.0.1","HostPort":"31999"}]},"Networks":{format!("{}_control",plan.project):{}}},"State":{"Running":true}})
}

#[test]
fn retained_plan_preserves_logical_authority_and_uses_prior_payload() {
    let f = Fixture::new();
    let original = f.owner.environment.clone();
    fs::write(
        f.p.options.state.join("apps/native/history"),
        b"durable history",
    )
    .unwrap();
    let plan = plan(&f.p, &f.owner).unwrap();
    assert_eq!(f.owner.environment, original);
    assert_eq!(
        plan.environment["ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON"],
        original["ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON"]
    );
    assert_eq!(plan.environment["TUARA_API_KEY"], "synthetic-private-key");
    assert_eq!(
        plan.environment["ADAM_STUDIO_TOOLS_URL"],
        "http://studio.system.svc.cluster.local:8080"
    );
    assert_eq!(
        plan.service["image"],
        f.prior["images"]["standalone/core/discover"]["imageId"]
    );
    assert_eq!(
        plan.service["depends_on"]["discover"]["condition"],
        "service_started"
    );
    assert_eq!(plan.service["ports"][0]["host_ip"], "127.0.0.1");
    assert_eq!(plan.service["networks"], json!(["control"]));
    assert!(
        plan.service["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["source"] == json!(f.owner.package_root) && v["read_only"] == true)
    );
    let service = plan.service.to_string();
    assert!(!service.contains("synthetic-private-key"));
    assert!(!service.contains("source:old"));
    assert!(
        super::ENTRY.find("runtime exec raw:").unwrap() < super::ENTRY.find("setpriv").unwrap()
    );
    assert_eq!(
        fs::read(f.p.options.state.join("apps/native/history")).unwrap(),
        b"durable history"
    );
    assert!(check_owned(&plan, &inspected(&plan)).unwrap());
}

#[test]
fn retained_provenance_rejects_missing_and_changed_artifacts() {
    let f = Fixture::new();
    for pointer in [
        "/images/standalone~1core~1discover/nativePackageManifestSha256",
        "/applications/agent/standalone/nativeDeploymentId",
        "/applications/agent/standalone/sourceRevision",
        "/applications/agent/standalone/sourceGraphSha256",
        "/images/standalone~1core~1discover/imageId",
    ] {
        let mut changed = f.prior.clone();
        *changed.pointer_mut(pointer).unwrap() = json!("foreign");
        f.save_prior(&changed);
        assert!(plan(&f.p, &f.owner).is_err(), "accepted {pointer}");
    }
    let mut missing = f.prior.clone();
    missing["imageArchives"] = json!([]);
    f.save_prior(&missing);
    assert!(plan(&f.p, &f.owner).is_err());
    f.save_prior(&f.prior);
    fs::write(
        f.owner.package_root.join("bin/native_package.py"),
        "raise Exception('changed')",
    )
    .unwrap();
    assert!(plan(&f.p, &f.owner).is_err());
}

#[test]
fn retained_container_identity_holds_reuse_status_and_stop() {
    let f = Fixture::new();
    let plan = plan(&f.p, &f.owner).unwrap();
    for pointer in [
        "/Image",
        "/Name",
        "/Config/Labels/hamster.system.install-state",
        "/Config/Labels/com.docker.compose.project",
        "/Config/Entrypoint",
        "/Config/User",
        "/HostConfig/ReadonlyRootfs",
        "/Mounts/0/Source",
        "/Mounts/0/RW",
        "/NetworkSettings/Ports/17510~1tcp/0/HostIp",
    ] {
        let mut changed = inspected(&plan);
        *changed.pointer_mut(pointer).unwrap() = json!("foreign");
        assert!(check_owned(&plan, &changed).is_err(), "accepted {pointer}");
    }
    let mut changed = inspected(&plan);
    changed["NetworkSettings"]["Networks"] = json!({"foreign":{}});
    assert!(check_owned(&plan, &changed).is_err());
    let mut stopped = inspected(&plan);
    stopped["State"]["Running"] = json!(false);
    stopped["HostConfig"]["PortBindings"] = stopped["NetworkSettings"]["Ports"].clone();
    stopped["NetworkSettings"]["Ports"] = json!({});
    assert!(!check_owned(&plan, &stopped).unwrap());
}

#[test]
fn platform_selection_keeps_compatible_processes_and_rejects_unknowns() {
    let f = Fixture::new();
    assert!(matches!(
        lifecycle_on(&f.p, &f.owner, "macos", "aarch64").unwrap(),
        Lifecycle::Compose
    ));
    assert!(matches!(
        lifecycle_on(&f.p, &f.owner, "linux", "aarch64").unwrap(),
        Lifecycle::Process
    ));
    assert!(lifecycle_on(&f.p, &f.owner, "macos", "x86_64").is_err());
    let mut native: Value =
        serde_json::from_slice(&fs::read(f.owner.package_root.join("manifest.json")).unwrap())
            .unwrap();
    native["platform"] = json!({"os":"Darwin","architecture":"arm64"});
    private_json(&f.owner.package_root.join("manifest.json"), &native).unwrap();
    assert!(matches!(
        lifecycle_on(&f.p, &f.owner, "macos", "aarch64").unwrap(),
        Lifecycle::Process
    ));
    native["platform"]["os"] = json!("unknown");
    private_json(&f.owner.package_root.join("manifest.json"), &native).unwrap();
    assert!(lifecycle_on(&f.p, &f.owner, "macos", "aarch64").is_err());
}

#[test]
fn fresh_validated_socket_default_and_invalid_recorded_config_are_distinct() {
    let f = Fixture::new();
    let path = f.p.options.state.join("images.json");
    let socket = f.p.options.state.join("docker.sock");
    fs::remove_file(&path).unwrap();
    let config =
        crate::install::container::docker_configuration_with_default(&f.p, &socket).unwrap();
    assert_eq!(config["socket"], json!(socket));
    assert!(!path.exists());
    private_json(&path,&json!({"docker":{"socket":"/absent.sock","workspace_root":f.p.options.state.join("workspaces")}})).unwrap();
    assert!(crate::install::container::docker_configuration_with_default(&f.p, &socket).is_err());
    fs::write(&path, b"invalid json").unwrap();
    assert!(crate::install::container::docker_configuration_with_default(&f.p, &socket).is_err());
}

#[test]
fn retained_payload_rejects_unarchived_executable_imports() {
    let f = Fixture::new();
    fs::write(
        f.owner.package_root.join("bin/json.py"),
        b"raise Exception('untrusted import')",
    )
    .unwrap();
    assert!(
        plan(&f.p, &f.owner).is_err(),
        "unarchived imports must not execute beside the verified launcher"
    );
}

#[test]
fn retained_template_is_checked_before_container_effects() {
    let f = Fixture::new();
    let plan = plan(&f.p, &f.owner).unwrap();
    let plans = vec![plan];
    let valid =
        json!({"name":"hamster-standalone","services":{"discover":{}},"networks":{"control":{}}});
    super::validate_template(&f.p, &valid, &plans).unwrap();
    for pointer in ["/name", "/services", "/networks/control"] {
        let mut changed = valid.clone();
        *changed.pointer_mut(pointer).unwrap() = json!("foreign");
        assert!(super::validate_template(&f.p, &changed, &plans).is_err());
    }
    let mut collision = valid;
    collision["services"][&plans[0].name] = json!({});
    assert!(super::validate_template(&f.p, &collision, &plans).is_err());
}

#[test]
fn retained_readiness_retries_initializing_http_and_bounds_failure() {
    use std::io::{Read, Write};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for status in ["503 Service Unavailable", "200 OK"] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0; 4096];
            let _ = stream.read(&mut buffer).unwrap();
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length:0\r\nConnection:close\r\n\r\n"
            )
            .unwrap();
        }
    });
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(1))
        .build()
        .unwrap();
    let mut calls = 0;
    super::wait_until(Duration::from_secs(2), || {
        calls += 1;
        Ok(client.get(&url).send()?.status().is_success())
    })
    .unwrap();
    server.join().unwrap();
    assert_eq!(calls, 2);
    assert!(super::wait_until(Duration::ZERO, || Ok(false)).is_err());
    assert!(
        super::wait_until(Duration::from_secs(1), || Err(anyhow::anyhow!(
            "foreign owner"
        )))
        .is_err()
    );
}

#[test]
#[ignore = "requires the Docker Compose CLI parser; performs no engine access"]
fn compose_parser_preserves_container_identity_variables() {
    let f = Fixture::new();
    let plan = plan(&f.p, &f.owner).unwrap();
    let template = json!({"name":"retained-offline-parser","services":{"discover":{"image":plan.image},"retained":super::compose_service(&plan.service)},"networks":{"control":{}}});
    let path = f.p.options.state.join("parser.json");
    private_json(&path, &template).unwrap();
    let output = std::process::Command::new("docker")
        .args([
            "--host",
            "unix:///definitely-absent-no-engine.sock",
            "compose",
            "--file",
        ])
        .arg(&path)
        .args(["config", "--format", "json"])
        .env("native_uid", "31337")
        .env("native_gid", "31338")
        .env("socket_group", "31339")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let actual: Value = serde_json::from_slice(&output.stdout).unwrap();
    // `config` re-escapes literal dollars for round-trippable Compose output.
    let mut entrypoint = actual["services"]["retained"]["entrypoint"].clone();
    entrypoint[3] = json!(entrypoint[3].as_str().unwrap().replace("$$", "$"));
    assert_eq!(entrypoint, plan.service["entrypoint"]);
    assert!(
        !String::from_utf8(output.stdout)
            .unwrap()
            .contains("synthetic-private-key")
    );
}

/// Opt-in operator qualification uses only explicitly selected immutable release inputs.
/// Prepare emits the exact plan before any Docker effects; exercise requires a second invocation.
fn fixture_selection(
    phase: Option<&std::ffi::OsStr>,
    state: Option<&std::ffi::OsStr>,
) -> anyhow::Result<Option<(String, PathBuf)>> {
    let (phase, state) = match (phase, state) {
        (None, None) => return Ok(None),
        (Some(phase), Some(state)) => (phase, state),
        _ => anyhow::bail!("explicit fixture selection requires both phase and state"),
    };
    let phase = phase
        .to_str()
        .filter(|v| matches!(*v, "prepare" | "exercise"))
        .ok_or_else(|| anyhow::anyhow!("fixture phase must be prepare or exercise"))?;
    let path = state
        .to_str()
        .filter(|v| !v.chars().any(char::is_control))
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("fixture state must be a valid absolute path"))?;
    anyhow::ensure!(
        path.is_absolute()
            && path.components().all(|part| matches!(
                part,
                std::path::Component::RootDir | std::path::Component::Normal(_)
            )),
        "fixture state must be an unambiguous absolute path"
    );
    Ok(Some((phase.into(), path)))
}

#[test]
fn fixture_selection_is_inactive_only_without_explicit_selection() {
    use std::ffi::OsStr;
    assert!(fixture_selection(None, None).unwrap().is_none());
    for phase in ["prepare", "exercise"] {
        let selected = fixture_selection(
            Some(OsStr::new(phase)),
            Some(OsStr::new("/private/fixture")),
        )
        .unwrap()
        .unwrap();
        assert_eq!(selected, (phase.into(), PathBuf::from("/private/fixture")));
        assert!(fixture_selection(Some(OsStr::new(phase)), None).is_err());
    }
    assert!(fixture_selection(None, Some(OsStr::new("/private/fixture"))).is_err());
    for phase in ["", "run", "EXERCISE"] {
        assert!(
            fixture_selection(
                Some(OsStr::new(phase)),
                Some(OsStr::new("/private/fixture"))
            )
            .is_err()
        );
    }
    for state in ["", "relative", "/private/../fixture", "/private/fixture\n"] {
        assert!(fixture_selection(Some(OsStr::new("exercise")), Some(OsStr::new(state))).is_err());
    }
    use std::os::unix::ffi::OsStrExt;
    let invalid = OsStr::from_bytes(b"\xff");
    assert!(fixture_selection(Some(invalid), Some(OsStr::new("/private/fixture"))).is_err());
    assert!(fixture_selection(Some(OsStr::new("exercise")), Some(invalid)).is_err());
}

#[test]
#[ignore = "isolated Docker lifecycle qualification requires explicit fixture paths and approval"]
fn isolated_retained_docker_lifecycle() {
    let phase = std::env::var_os("SYSTEM_RETAINED_FIXTURE_PHASE");
    let state = std::env::var_os("SYSTEM_RETAINED_FIXTURE_STATE");
    let Some((phase, state)) = fixture_selection(phase.as_deref(), state.as_deref())
        .expect("invalid explicit Docker fixture selection")
    else {
        eprintln!("Isolated retained Docker fixture not selected; actual lifecycle was not run.");
        return;
    };
    if phase == "prepare" {
        prepare_real_fixture(&state);
        return;
    }
    assert_eq!(phase, "exercise");
    assert_eq!(
        fs::read(state.join("fixture-owner")).unwrap(),
        b"isolated-retained-native-v1"
    );
    let p = real_fixture_prepared(&state);
    let r = read(&p).unwrap();
    let owner = &r.retained_native[0];
    let plan = plan(&p, owner).unwrap();
    let port = url::Url::parse(&owner.url).unwrap().port().unwrap();
    drop(TcpListener::bind(("127.0.0.1", port)).expect("fixture loopback port must be free"));
    assert!(
        super::docker(
            &p,
            vec![
                "container".into(),
                "ls".into(),
                "--all".into(),
                "--filter".into(),
                format!("label=com.docker.compose.project={}", plan.project),
                "--format".into(),
                "{{.ID}}".into()
            ]
        )
        .unwrap()
        .is_empty(),
        "fixture project must have no existing containers"
    );
    let mut template: Value =
        serde_json::from_slice(&fs::read(state.join("prepared-compose.json")).unwrap()).unwrap();
    super::augment(&p, &mut template).unwrap();
    let approved: Value =
        serde_json::from_slice(&fs::read(state.join("planned-compose.json")).unwrap()).unwrap();
    assert_eq!(
        template, approved,
        "fixture service must match its reviewed plan"
    );
    private_json(&state.join("compose.install.json"), &template).unwrap();
    let evidence = state.join(format!("attempt-{}", std::process::id()));
    private_directory(&evidence).unwrap();
    let compose = |action: &[&str]| {
        let mut args = vec![
            "compose".into(),
            "--file".into(),
            state.join("compose.install.json").to_str().unwrap().into(),
        ];
        args.extend(action.iter().map(|s| s.to_string()));
        println!("fixture Docker Compose: {}", action.join(" "));
        super::docker(&p, args)
    };
    // Cleanup touches only this fresh composition, never an installation's project.
    let result = (|| -> anyhow::Result<()> {
        compose(&["up", "--detach", "--no-build", "--pull", "never"])?;
        if let Some(view) = super::existing(&p, &plan)? {
            private_json(
                &evidence.join("started-container-transport.json"),
                &json!({"NetworkSettings":view["NetworkSettings"],"HostConfig":view["HostConfig"],"State":view["State"]}),
            )?;
        }
        let readiness = super::ready(&p, owner);
        if readiness.is_err()
            && let Some(view) = super::existing(&p, &plan)?
        {
            private_json(
                &evidence.join("failed-container-transport.json"),
                &json!({"NetworkSettings":view["NetworkSettings"],"HostConfig":view["HostConfig"],"State":view["State"]}),
            )?;
        }
        readiness?;
        let before = super::existing(&p, &plan)?
            .ok_or_else(|| anyhow::anyhow!("fixture container missing"))?;
        anyhow::ensure!(check_owned(&plan, &before)?, "fixture container stopped");
        let native = PathBuf::from(&owner.environment["SYSTEM_AGENT_STATE_DIR"]);
        fs::write(native.join("durable-marker"), b"same-retained-owner")?;
        compose(&["restart"])?;
        super::ready(&p, owner)?;
        anyhow::ensure!(
            fs::read(native.join("durable-marker"))? == b"same-retained-owner",
            "mount marker changed"
        );
        anyhow::ensure!(
            super::existing(&p, &plan)?
                .ok_or_else(|| anyhow::anyhow!("fixture container missing"))?["Id"]
                == before["Id"],
            "restart changed container identity"
        );
        compose(&["stop"])?;
        anyhow::ensure!(!super::running(&p, owner)?, "fixture remains running");
        super::validate_stop(&p)?;
        compose(&["down"])?;
        let mut foreign = template.clone();
        foreign["services"][&plan.name]["labels"]["hamster.system.retained-deployment"] =
            json!("foreign-fixture-owner");
        private_json(&state.join("compose.install.json"), &foreign)?;
        compose(&["up", "--detach", "--no-build", "--pull", "never"])?;
        anyhow::ensure!(
            super::validate_stop(&p).is_err(),
            "foreign owner accepted for stop"
        );
        let mut retry: Value =
            serde_json::from_slice(&fs::read(state.join("prepared-compose.json"))?)?;
        anyhow::ensure!(
            super::augment(&p, &mut retry).is_err(),
            "foreign owner accepted for reuse"
        );
        private_json(
            &state.join("fixture-result.json"),
            &json!({"image":plan.image,"deployment":owner.deployment_id,"identity":true,"healthy":true,"mountMarkerPersistsAcrossRestart":true,"stopped":true,"foreignOwnerRejected":true,"modelCalls":0}),
        )?;
        Ok(())
    })();
    let cleanup = compose(&["down"]);
    result.unwrap();
    cleanup.unwrap();
}

fn real_fixture_prepared(state: &Path) -> PreparedInstall {
    PreparedInstall {
        options: InstallOptions {
            track: None,
            scope: "standalone".into(),
            state: state.into(),
            source: ReleaseSource::Directory(state.into()),
            port_offset: 48731,
            config: None,
        },
        manifest: json!({"compositionProfile":"host-docker"}),
        release_root: state.join("releases/prior"),
        studio_root: state.into(),
        agent_root: state.into(),
        resources_root: state.into(),
    }
}
fn prepare_real_fixture(state: &Path) {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    assert!(!state.exists(), "fixture state must be fresh");
    private_directory(state).unwrap();
    assert_eq!(state.canonicalize().unwrap(), state);
    for path in [
        "apps",
        "apps/native",
        "apps/spool",
        "workspaces",
        "releases",
        "releases/prior",
    ] {
        private_directory(&state.join(path)).unwrap();
    }
    fs::write(state.join("fixture-owner"), b"isolated-retained-native-v1").unwrap();
    let source = PathBuf::from(
        std::env::var("SYSTEM_RETAINED_FIXTURE_RELEASE").expect("explicit immutable prior release"),
    );
    let socket = PathBuf::from(
        std::env::var("SYSTEM_RETAINED_FIXTURE_SOCKET").expect("explicit configured Docker socket"),
    );
    let prior: Value =
        serde_json::from_slice(&fs::read(source.join("distribution-manifest.json")).unwrap())
            .unwrap();
    let p = real_fixture_prepared(state);
    private_json(&p.release_root.join("distribution-manifest.json"), &prior).unwrap();
    let app = &prior["applications"]["agent"]["standalone"];
    let image = &prior["images"]["standalone/core/discover"]["imageId"];
    let binding = prior["imageArchives"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["imageIds"].as_array().unwrap().contains(image))
        .unwrap();
    for asset in [&app["asset"], &binding["asset"]] {
        let name = asset.as_str().unwrap();
        assert_eq!(Path::new(name).components().count(), 1);
        crate::install::archive::verify(&source.join(name), &prior["assets"][name]).unwrap();
        fs::copy(source.join(name), p.release_root.join(name)).unwrap();
    }
    crate::install::archive::extract(
        &p.release_root.join(app["asset"].as_str().unwrap()),
        &p.release_root.join("native"),
    )
    .unwrap();
    let package = fs::read_dir(p.release_root.join("native"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let native: Value =
        serde_json::from_slice(&fs::read(package.join("manifest.json")).unwrap()).unwrap();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = format!("http://127.0.0.1:{port}");
    let claims = json!({"exp":4102444800u64,"https://api.openai.com/auth":{"chatgpt_account_id":"synthetic-fixture"}});
    let token = format!(
        "e30.{}.synthetic",
        URL_SAFE_NO_PAD.encode(claims.to_string())
    );
    let access = state.join("apps/synthetic-access.json");
    private_json(&access,&json!({"auth_mode":"chatgpt","tokens":{"access_token":token,"account_id":"synthetic-fixture"}})).unwrap();
    let mut environment=Environment::from([
        ("SYSTEM_AGENT_STATE_DIR".into(),state.join("apps/native").to_str().unwrap().into()),("SYSTEM_OBSERVATION_SPOOL".into(),state.join("apps/spool").to_str().unwrap().into()),
        ("SYSTEM_AGENT_CHATGPT_ACCESS_FILE".into(),access.to_str().unwrap().into()),("ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON".into(),json!({"synthetic-fixture":{"applicationId":"system-agent","revision":app["sourceRevision"],"url":url}}).to_string()),
        ("ADAM_STUDIO_TOOLS_URL".into(),"http://127.0.0.1:1".into()),("SYSTEM_AGENT_INTERNAL_SECRET".into(),"synthetic-fixture-internal-secret".into()),("ADAM_OAUTH_SECRET".into(),"synthetic-fixture-oauth-secret".into()),("ADAM_LOCAL_MODE".into(),"loopback-compose".into()),("ADAM_PUBLIC_URL".into(),url.clone()),("ADAM_STUDIO_SERVICE_SECRET".into(),"synthetic-fixture-service-secret".into()),("ADAM_STUDIO_SERVICE_AUDIENCE".into(),"adam-studio".into()),
    ]);
    for (env, key) in [
        ("SYSTEM_AGENT_SANDBOX_BACKEND", "sandboxBackend"),
        ("SYSTEM_AGENT_PROFILE", "profile"),
        ("SYSTEM_AGENT_MODEL_PROVIDER", "modelProvider"),
        ("SYSTEM_AGENT_MODEL_ID", "modelId"),
    ] {
        environment.insert(
            env.into(),
            native["build"]["execution"][key].as_str().unwrap().into(),
        );
    }
    environment.insert(
        "SYSTEM_AGENT_CONTEXT_WINDOW_TOKENS".into(),
        native["build"]["execution"]["contextWindowTokens"].to_string(),
    );
    let owner = RetainedNative {
        package_root: package,
        deployment_id: app["nativeDeploymentId"].as_str().unwrap().into(),
        url,
        environment,
    };
    let runtime = Runtime {
        rustfs_oidc_config: None,
        organization_id: "synthetic-fixture".into(),
        studio_url: String::new(),
        native_url: String::new(),
        postgres_name: String::new(),
        postgres_image: String::new(),
        native_deployment_id: String::new(),
        studio_env: Environment::new(),
        native_env: Environment::new(),
        native_package_root: PathBuf::new(),
        processes: BTreeMap::new(),
        retained_native: vec![owner],
    };
    private_json(
        &state.join("images.json"),
        &json!({"docker":{"socket":socket,"workspace_root":state.join("workspaces")}}),
    )
    .unwrap();
    write(&p, &runtime).unwrap();
    let plan = plan(&p, &runtime.retained_native[0]).unwrap();
    let template = json!({"name":plan.project,"services":{"discover":{"image":plan.image,"pull_policy":"never","entrypoint":["sleep","3600"],"networks":["control"],"read_only":true}},"networks":{"control":{}}});
    private_json(&state.join("prepared-compose.json"), &template).unwrap();
    let mut full = template;
    full["services"][&plan.name] = super::compose_service(&plan.service);
    private_json(&state.join("planned-compose.json"), &full).unwrap();
    println!(
        "prepared fixture service: {}",
        state.join("planned-compose.json").display()
    );
}

#[test]
fn recorded_nondefault_socket_is_used_for_host_docker_commands() {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().canonicalize().unwrap();
    fs::create_dir(state.join("workspaces")).unwrap();
    let socket = state.join("configured.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    private_json(
        &state.join("images.json"),
        &json!({"docker":{"socket":socket,"workspace_root":state.join("workspaces")}}),
    )
    .unwrap();
    let p = PreparedInstall {
        options: InstallOptions {
            track: None,
            scope: "standalone".into(),
            state: state.clone(),
            source: ReleaseSource::Directory(state.clone()),
            port_offset: 0,
            config: None,
        },
        manifest: json!({"compositionProfile":"host-docker"}),
        release_root: state.clone(),
        studio_root: state.clone(),
        agent_root: state.clone(),
        resources_root: state,
    };
    let arguments = crate::install::container::docker_arguments(&p, vec!["info".into()]);
    assert!(
        format!("{arguments:?}").contains(&format!("unix://{}", socket.display())),
        "host commands must use the owning recorded socket"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn linux_retained_owner_never_executes_its_launcher_on_darwin() {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().canonicalize().unwrap();
    fs::create_dir(state.join("apps")).unwrap();
    let package = state.join("package");
    fs::create_dir_all(package.join("bin")).unwrap();
    let marker = state.join("wrong-host-launch");
    fs::write(package.join("bin/native_package.py"), format!("import pathlib,sys\nif 'launch' in sys.argv: pathlib.Path({:?}).write_text('wrong host')\n", marker.to_str().unwrap())).unwrap();
    private_json(&package.join("manifest.json"), &json!({"platform":{"os":"Linux","architecture":"aarch64"},"artifacts":{"nativeDeploymentId":"build:fixture"}})).unwrap();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let p = PreparedInstall {
        options: InstallOptions {
            track: None,
            scope: "standalone".into(),
            state: state.clone(),
            source: ReleaseSource::Directory(state.clone()),
            port_offset: 0,
            config: None,
        },
        manifest: json!({"compositionProfile":"host-docker"}),
        release_root: state.clone(),
        studio_root: state.clone(),
        agent_root: state.clone(),
        resources_root: state,
    };
    let mut runtime = Runtime {
        rustfs_oidc_config: None,
        organization_id: "fixture".into(),
        studio_url: String::new(),
        native_url: String::new(),
        postgres_name: String::new(),
        postgres_image: String::new(),
        native_deployment_id: String::new(),
        studio_env: Environment::new(),
        native_env: Environment::new(),
        native_package_root: PathBuf::new(),
        processes: BTreeMap::new(),
        retained_native: vec![RetainedNative {
            package_root: package,
            deployment_id: "build:fixture".into(),
            url: format!("http://127.0.0.1:{port}"),
            environment: Environment::new(),
        }],
    };
    let _ = start_retained(&p, &mut runtime);
    assert!(
        !marker.exists(),
        "Linux owner launcher executed on the Darwin host"
    );
}
