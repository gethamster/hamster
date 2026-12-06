use super::*;
use std::{
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
    process::{Command, Stdio},
};

struct Fixture {
    root: tempfile::TempDir,
    manifest: PathBuf,
    state: PathBuf,
    profile: Value,
}
#[test]
fn host_launch_and_unchanged_cache_do_not_decode_large_verified_archive() {
    let _host = crate::native_host::mock::Guard::new();
    let fixture = Fixture::new(&vec![b'x'; 32 * 1024 * 1024], None);
    prepare(&fixture.manifest, &fixture.state).unwrap();
    let tenant = fixture.root.path().canonicalize().unwrap().join("tenant");
    fs::create_dir(&tenant).unwrap();
    let profile = read_profile(&fixture.manifest).unwrap();
    archive::reset_decodes();
    launch::command_for_host(&profile, "agent", &tenant, &fixture.state.join("artifacts")).unwrap();
    assert_eq!(archive::decodes(), 0, "host startup must not spawn gzip");
    prepare_cached_host(
        &fixture.manifest,
        &tenant,
        std::slice::from_ref(&fixture.state),
    )
    .unwrap();
    assert_eq!(
        archive::decodes(),
        0,
        "unchanged host payloads must not be decoded again"
    );
    launch::command_with_artifacts(&profile, "agent", &tenant, &fixture.state.join("artifacts"))
        .unwrap();
    assert_eq!(
        archive::decodes(),
        2,
        "portable preparation stays fully verified"
    );
}
impl Fixture {
    fn new(contents: &[u8], special: Option<(&str, u8)>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().canonicalize().unwrap();
        let archive = directory.join("component.tar.gz");
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder
            .append_data(&mut header, "package/bin/server.py", contents)
            .unwrap();
        if let Some((name, kind)) = special {
            let mut header = tar::Header::new_gnu();
            if name.starts_with('/') || name.split('/').any(|part| part == ".." || part == ".") {
                header.as_mut_bytes()[..100].fill(0);
                header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
            } else {
                header.set_path(name).unwrap();
            }
            header.set_size(0);
            header.set_mode(0o600);
            header.set_entry_type(tar::EntryType::new(kind));
            if kind == b'2' {
                header.set_link_name("/tmp/escape").unwrap();
            }
            header.set_cksum();
            builder.append(&header, &[][..]).unwrap();
        }
        let bytes = builder.into_inner().unwrap();
        let output = fs::File::create(&archive).unwrap();
        let mut gzip = Command::new("gzip")
            .arg("-c")
            .stdin(Stdio::piped())
            .stdout(output)
            .spawn()
            .unwrap();
        gzip.stdin.take().unwrap().write_all(&bytes).unwrap();
        assert!(gzip.wait().unwrap().success());
        let profile = json!({"schemaVersion":1,"name":"native-test","artifacts":{"agent":{
            "archive":"component.tar.gz","sha256":archive::digest(&archive).unwrap(),"bytes":fs::metadata(&archive).unwrap().len(),
            "platform":{"os":host_os(),"architecture":std::env::consts::ARCH},"sourceCommit":"a".repeat(40)}},
            "services":{"agent":{"artifact":"agent","role":"agent","executable":"package/bin/server.py","interpreter":"python3",
                "arguments":["--port","{port:http}"],"ports":{"http":18001},"stateDirectories":["agent"],
                "environment":{"APP_STATE":"{state}/agent"},"inheritEnvironment":["OWNER_INPUT"]}}});
        let manifest = directory.join("profile.json");
        fs::write(&manifest, serde_json::to_vec(&profile).unwrap()).unwrap();
        Self {
            root,
            manifest,
            state: directory.join("private"),
            profile,
        }
    }
    fn write(&self) {
        fs::write(&self.manifest, serde_json::to_vec(&self.profile).unwrap()).unwrap();
    }
    fn prepared(&self) -> PathBuf {
        self.state.join("artifacts").join(
            self.profile["artifacts"]["agent"]["sha256"]
                .as_str()
                .unwrap(),
        )
    }
}
#[test]
fn a_catalog_archive_is_kept_once_and_an_outside_archive_is_copied() {
    use std::os::unix::fs::MetadataExt;
    let outside = Fixture::new(b"print('outside')", None);
    prepare(&outside.manifest, &outside.state).unwrap();
    let archive = outside.manifest.with_file_name("component.tar.gz");
    let kept = outside.prepared().join(".source.tar.gz");
    assert_ne!(
        fs::metadata(&archive).unwrap().ino(),
        fs::metadata(&kept).unwrap().ino()
    );

    let inside = Fixture::new(b"print('inside')", None);
    let catalog = inside.state.join("catalog");
    fs::create_dir_all(&catalog).unwrap();
    fs::set_permissions(&inside.state, fs::Permissions::from_mode(0o700)).unwrap();
    let archive = catalog.join("component.tar.gz");
    fs::rename(inside.manifest.with_file_name("component.tar.gz"), &archive).unwrap();
    let manifest = catalog.join("profile.json");
    fs::rename(&inside.manifest, &manifest).unwrap();
    prepare(&manifest, &inside.state).unwrap();
    let kept = inside.prepared().join(".source.tar.gz");
    assert_eq!(
        fs::metadata(&archive).unwrap().ino(),
        fs::metadata(&kept).unwrap().ino()
    );
    // The kept archive still verifies the artifact, so later starts reuse it.
    assert_eq!(
        prepare(&manifest, &inside.state).unwrap()["prepared"]["agent"],
        json!(inside.prepared())
    );
}
#[test]
fn verified_archive_preparation_is_idempotent_and_native_service_runs() {
    let fixture = Fixture::new(b"import os,json,sys;print(json.dumps({'sandbox':os.environ['ADAM_SANDBOX'],'docker':os.environ.get('DOCKER_HOST'),'args':sys.argv[1:],'home':os.environ['HOME']}))",None);
    let first = prepare(&fixture.manifest, &fixture.state).unwrap();
    assert_eq!(first, prepare(&fixture.manifest, &fixture.state).unwrap());
    assert_eq!(first["completeSystem"], false);
    let profile = read_profile(&fixture.manifest).unwrap();
    let mut command = launch::command(&profile, "agent", &fixture.state).unwrap();
    let output = command.output().unwrap();
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["sandbox"], "process");
    assert!(report["docker"].is_null());
    assert_eq!(report["args"], json!(["--port", "18001"]));
    assert_eq!(
        report["home"],
        fixture.state.join("home/agent").to_string_lossy().as_ref()
    );
    assert_eq!(
        fs::metadata(&fixture.state).unwrap().permissions().mode() & 0o777,
        0o700
    );
}
#[test]
fn openshell_agent_uses_the_declared_backend_without_process_substitution() {
    let mut fixture = Fixture::new(
        b"import os,json;print(json.dumps([os.environ['ADAM_SANDBOX'],os.environ['SYSTEM_AGENT_SANDBOX_BACKEND']]))",
        None,
    );
    fixture.profile["services"]["agent"]["environment"]["SYSTEM_AGENT_SANDBOX_BACKEND"] =
        json!("openshell");
    fixture.profile["services"]["agent"]["environment"]["ADAM_SANDBOX"] = json!("openshell");
    fixture.write();
    prepare(&fixture.manifest, &fixture.state).unwrap();
    let profile = read_profile(&fixture.manifest).unwrap();
    let output = launch::command(&profile, "agent", &fixture.state)
        .unwrap()
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!(["openshell", "openshell"])
    );
}

#[test]
fn native_agent_rejects_unsupported_or_conflicting_declared_backends() {
    for backend in ["docker", "ax", "unknown"] {
        let mut fixture = Fixture::new(b"print('not-run')", None);
        fixture.profile["services"]["agent"]["environment"]["SYSTEM_AGENT_SANDBOX_BACKEND"] =
            json!(backend);
        fixture.write();
        assert!(read_profile(&fixture.manifest).is_err());
    }
    let mut fixture = Fixture::new(b"print('not-run')", None);
    fixture.profile["services"]["agent"]["environment"]["SYSTEM_AGENT_SANDBOX_BACKEND"] =
        json!("openshell");
    fixture.profile["services"]["agent"]["environment"]["ADAM_SANDBOX"] = json!("process");
    fixture.write();
    assert!(read_profile(&fixture.manifest).is_err());
}
#[test]
fn mismatched_platform_and_archive_integrity_fail_before_extraction() {
    for field in ["sha256", "bytes", "platform"] {
        let mut fixture = Fixture::new(b"print('not-run')", None);
        fixture.profile["artifacts"]["agent"][field] = match field {
            "sha256" => json!("b".repeat(64)),
            "bytes" => json!(1),
            _ => json!({"os":"wrong-os","architecture":"arm64"}),
        };
        fixture.write();
        assert!(prepare(&fixture.manifest, &fixture.state).is_err());
        assert!(!fixture.state.join("artifacts").exists());
    }
}
#[test]
fn archive_links_and_duplicate_entries_are_rejected() {
    for special in [("package/link", b'2'), ("package/bin/server.py", b'0')] {
        let fixture = Fixture::new(b"print('not-run')", Some(special));
        assert!(prepare(&fixture.manifest, &fixture.state).is_err());
        assert!(!fixture.state.join("artifacts").exists());
    }
}
#[test]
fn modified_program_and_modified_receipt_cannot_authorize_execution() {
    let fixture = Fixture::new(b"print('original')", None);
    prepare(&fixture.manifest, &fixture.state).unwrap();
    let executable = fixture.prepared().join("package/bin/server.py");
    fs::write(&executable, b"print('modified')").unwrap();
    let path = fixture.prepared().join("receipt.json");
    let mut receipt: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    receipt["files"]["package/bin/server.py"] = json!(archive::digest(&executable).unwrap());
    fs::write(path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    let profile = read_profile(&fixture.manifest).unwrap();
    assert!(launch::command(&profile, "agent", &fixture.state).is_err());
}
#[test]
fn a_written_file_in_a_prepared_artifact_is_named_when_its_start_is_refused() {
    let fixture = Fixture::new(b"print('original')", None);
    prepare(&fixture.manifest, &fixture.state).unwrap();
    let cache = fixture.prepared().join("package/bin/__pycache__");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("server.cpython-312.pyc"), b"bytecode").unwrap();
    let profile = read_profile(&fixture.manifest).unwrap();
    let refusal = launch::command(&profile, "agent", &fixture.state)
        .expect_err("a changed artifact cannot start");
    let refusal = format!("{refusal:#}");
    assert!(
        refusal.contains("added package/bin/__pycache__/server.cpython-312.pyc"),
        "{refusal}"
    );
}
#[test]
fn state_and_artifact_symlink_and_checkout_guards_hold() {
    let fixture = Fixture::new(b"print('original')", None);
    let linked = fixture.root.path().canonicalize().unwrap().join("linked");
    symlink(fixture.root.path(), &linked).unwrap();
    assert!(prepare(&fixture.manifest, &linked).is_err());
    assert!(
        prepare(
            &fixture.manifest,
            &Path::new(env!("SYSTEM_REPOSITORY_ROOT")).join("apps/agent/native-state")
        )
        .is_err()
    );
    prepare(&fixture.manifest, &fixture.state).unwrap();
    let artifacts = fixture.state.join("artifacts");
    let parked = fixture.state.join("parked");
    fs::rename(&artifacts, &parked).unwrap();
    symlink(&parked, &artifacts).unwrap();
    let profile = read_profile(&fixture.manifest).unwrap();
    assert!(launch::command(&profile, "agent", &fixture.state).is_err());
}
#[test]
fn archive_binary_header_checks_actual_platform() {
    let mut header = vec![0; 64];
    header[..6].copy_from_slice(b"\x7fELF\x02\x01");
    let other: u16 = if architecture(std::env::consts::ARCH) == "arm64" {
        62
    } else {
        183
    };
    header[18..20].copy_from_slice(&other.to_le_bytes());
    let fixture = Fixture::new(&header, None);
    assert!(prepare(&fixture.manifest, &fixture.state).is_err());
    assert!(!fixture.state.join("artifacts").exists());
}
#[test]
fn explicit_environment_and_private_home_remove_ambient_credentials() {
    let fixture = Fixture::new(b"print('original')", None);
    prepare(&fixture.manifest, &fixture.state).unwrap();
    let profile = read_profile(&fixture.manifest).unwrap();
    let command = launch::command(&profile, "agent", &fixture.state).unwrap();
    let values: BTreeMap<_, _> = command
        .get_envs()
        .filter_map(|(k, v)| {
            v.map(|value| {
                (
                    k.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
        })
        .collect();
    assert_eq!(
        values["HOME"],
        fixture.state.join("home/agent").to_string_lossy()
    );
    assert!(!values.contains_key("DOCKER_HOST"));
    assert!(!values.contains_key("AWS_ACCESS_KEY_ID"));
    assert!(
        !fs::read_to_string(fixture.prepared().join("receipt.json"))
            .unwrap()
            .contains("OWNER_INPUT")
    );
}
#[test]
fn manifest_rejects_duplicate_ports_and_docker_inputs() {
    let mut fixture = Fixture::new(b"print('original')", None);
    fixture.profile["services"]["agent"]["inheritEnvironment"] = json!(["DOCKER_HOST"]);
    fixture.write();
    assert!(prepare(&fixture.manifest, &fixture.state).is_err());
    fixture.profile["services"]["agent"]["inheritEnvironment"] = json!([]);
    fixture.profile["services"]["other"] = fixture.profile["services"]["agent"].clone();
    fixture.write();
    assert!(prepare(&fixture.manifest, &fixture.state).is_err());
}

/// The gateway service as the Mac sandbox script composes it (HOME and DOCKER_HOST).
fn with_gateway(fixture: &mut Fixture, inherit: Value, environment: Value) {
    let mut gateway = fixture.profile["services"]["agent"].clone();
    gateway["role"] = json!("service");
    gateway["ports"] = json!({"http":18002});
    gateway["stateDirectories"] = json!(["config/sandbox/gateway-state"]);
    gateway["inheritEnvironment"] = inherit;
    gateway["environment"] = environment;
    fixture.profile["services"]["openshell-gateway"] = gateway;
    fixture.write();
}
#[test]
fn gateway_initializer_may_inherit_only_the_docker_endpoint() {
    let mut fixture = Fixture::new(b"print('not-run')", None);
    with_gateway(
        &mut fixture,
        json!(["HOME", "DOCKER_HOST"]),
        json!({"XDG_STATE_HOME":"{state}/sbx"}),
    );
    read_profile(&fixture.manifest).unwrap();
    for (inherit, environment) in [
        (json!(["HOME", "DOCKER_CONFIG"]), json!({})),
        (json!(["DOCKER_HOST", "DOCKER_CERT_PATH"]), json!({})),
        (
            json!(["HOME"]),
            json!({"DOCKER_HOST":"unix:///tmp/docker.sock"}),
        ),
        (json!(["ADAM_SANDBOX_NETWORK_BEST_EFFORT"]), json!({})),
    ] {
        with_gateway(&mut fixture, inherit, environment);
        let error = read_profile(&fixture.manifest).unwrap_err().to_string();
        assert!(error.contains("not native inputs"), "{error}");
    }
}

#[test]
fn universal_binary_and_noncanonical_archive_paths_are_rejected() {
    for header in [
        b"\xca\xfe\xba\xbe",
        b"\xca\xfe\xba\xbf",
        b"\xbe\xba\xfe\xca",
        b"\xbf\xba\xfe\xca",
    ] {
        let fixture = Fixture::new(header, None);
        assert!(prepare(&fixture.manifest, &fixture.state).is_err());
    }
    for name in ["../escape", "/absolute", "package/./escape"] {
        let fixture = Fixture::new(b"not-a-program", Some((name, b'0')));
        assert!(prepare(&fixture.manifest, &fixture.state).is_err());
    }
}
#[test]
fn runtime_checkout_and_worktree_state_are_rejected_outside_build_root() {
    for marker in ["directory", "file"] {
        let fixture = Fixture::new(b"print('not-run')", None);
        let checkout = fixture
            .root
            .path()
            .canonicalize()
            .unwrap()
            .join("other-checkout");
        fs::create_dir(&checkout).unwrap();
        if marker == "directory" {
            fs::create_dir(checkout.join(".git")).unwrap();
        } else {
            fs::write(checkout.join(".git"), "gitdir: /private/a-worktree").unwrap();
        }
        let state = checkout.join("apps/agent/private");
        assert!(prepare(&fixture.manifest, &state).is_err());
        assert!(!state.exists());
    }
}

#[test]
fn native_archive_drains_large_valid_tar_padding() {
    let mut fixture = Fixture::new(b"print('native')\n", None);
    let path = fixture.root.path().join("component.tar.gz");
    let output = Command::new("gzip")
        .args(["-dc"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(output.status.success());
    let mut bytes = output.stdout;
    bytes.resize(bytes.len() + 2 * 1024 * 1024, 0);
    let file = fs::File::create(&path).unwrap();
    let mut gzip = Command::new("gzip")
        .arg("-c")
        .stdin(Stdio::piped())
        .stdout(file)
        .spawn()
        .unwrap();
    gzip.stdin.take().unwrap().write_all(&bytes).unwrap();
    assert!(gzip.wait().unwrap().success());
    fixture.profile["artifacts"]["agent"]["sha256"] = json!(archive::digest(&path).unwrap());
    fixture.profile["artifacts"]["agent"]["bytes"] = json!(fs::metadata(&path).unwrap().len());
    fixture.write();
    prepare(&fixture.manifest, &fixture.state).unwrap();
    bytes.push(1);
    let file = fs::File::create(&path).unwrap();
    let mut gzip = Command::new("gzip")
        .arg("-c")
        .stdin(Stdio::piped())
        .stdout(file)
        .spawn()
        .unwrap();
    gzip.stdin.take().unwrap().write_all(&bytes).unwrap();
    assert!(gzip.wait().unwrap().success());
    fixture.profile["artifacts"]["agent"]["sha256"] = json!(archive::digest(&path).unwrap());
    fixture.profile["artifacts"]["agent"]["bytes"] = json!(fs::metadata(&path).unwrap().len());
    fixture.write();
    assert!(
        prepare(&fixture.manifest, &fixture.state)
            .unwrap_err()
            .to_string()
            .contains("data after its tar end")
    );
}

#[test]
fn immutable_host_cache_is_verified_and_kept_separate_from_tenant_state() {
    let fixture = Fixture::new(b"import os;print(os.environ['APP_STATE'])", None);
    prepare(&fixture.manifest, &fixture.state).unwrap();
    // Cached verification uses its retained verified source, not a re-download.
    fs::remove_file(fixture.root.path().join("component.tar.gz")).unwrap();
    let tenant = fixture.root.path().canonicalize().unwrap().join("tenant");
    let report = prepare_cached(
        &fixture.manifest,
        &tenant,
        std::slice::from_ref(&fixture.state),
    )
    .unwrap();
    assert_eq!(
        report["prepared"]["agent"],
        fixture.prepared().display().to_string()
    );
    assert!(!tenant.join("artifacts").exists());
    let profile = read_profile(&fixture.manifest).unwrap();
    let output = launch::command_with_artifacts(
        &profile,
        "agent",
        &tenant,
        &fixture.state.join("artifacts"),
    )
    .unwrap()
    .output()
    .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        tenant.join("agent").display().to_string()
    );
    fs::write(
        fixture.prepared().join("package/bin/server.py"),
        b"print('tampered')",
    )
    .unwrap();
    assert!(
        prepare_cached(
            &fixture.manifest,
            &tenant,
            std::slice::from_ref(&fixture.state)
        )
        .is_err()
    );
}

#[test]
fn an_update_reuses_an_archive_rebuilt_byte_identical_at_a_new_commit() {
    let _host = crate::native_host::mock::Guard::new();
    let mut fixture = Fixture::new(b"print('helper')", None);
    // The release being updated from prepares the archive under its digest.
    prepare(&fixture.manifest, &fixture.state).unwrap();
    // The next release pins the same bytes, rebuilt reproducibly from a later commit.
    fixture.profile["artifacts"]["agent"]["sourceCommit"] = json!("b".repeat(40));
    fixture.write();
    assert_eq!(
        prepare(&fixture.manifest, &fixture.state).unwrap()["prepared"]["agent"],
        json!(fixture.prepared())
    );
    let profile = read_profile(&fixture.manifest).unwrap();
    launch::command(&profile, "agent", &fixture.state).unwrap();
    let tenant = fixture.root.path().canonicalize().unwrap().join("tenant");
    fs::create_dir(&tenant).unwrap();
    prepare_cached_host(
        &fixture.manifest,
        &tenant,
        std::slice::from_ref(&fixture.state),
    )
    .unwrap();
    // A receipt for other bytes under the same digest is still refused.
    let path = fixture.prepared().join("receipt.json");
    let mut receipt: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    receipt["artifact"]["bytes"] = json!(1);
    fs::write(path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    let refusal = format!(
        "{:#}",
        prepare(&fixture.manifest, &fixture.state).expect_err("another artifact is refused")
    );
    assert!(
        refusal.contains("its receipt names another artifact"),
        "{refusal}"
    );
}
