use super::*;
use serde_json::json;
use sha2::Digest;
use std::{fs, os::unix::fs::PermissionsExt};

const PROJECT: &str = "79d83c80-4c88-56b3-a722-4d8246d18b8c";
const ORGANIZATION: &str = "11111111-1111-4111-8111-111111111111";

fn private(path: &Path, value: &Value) {
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}
fn fixture() -> (tempfile::TempDir, std::path::PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    for dir in ["config", "apps", "workspaces/discover/.git"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    fs::set_permissions(root.join("config"), fs::Permissions::from_mode(0o700)).unwrap();
    private(
        &root.join("installation-profile.json"),
        &json!({"schemaVersion":1,"profile":"docker"}),
    );
    private(
        &root.join("installation.json"),
        &json!({"schemaVersion":1,"scope":"standalone","portOffset":0,"manifest":{"compositionProfile":"host-docker"}}),
    );
    private(
        &root.join("config/bridge.json"),
        &json!({"projects":[{"project_id":"legacy","token_sha256":"b".repeat(64)}]}),
    );
    let studio = json!({"DATABASE_URL":"postgres://system:synthetic@127.0.0.1:17313/studio",
        "STUDIO_BOOTSTRAP_ORGANIZATION_ID":ORGANIZATION,
        "STUDIO_ORGANIZATION_EXECUTION_JSON":json!({ORGANIZATION:{"runtimeUrl":"http://127.0.0.1:17316/","revision":"old-owner"}}).to_string(),
        "STUDIO_BACKEND_CREDENTIALS_JSON":json!({"legacy":{"organizationId":ORGANIZATION,"tenantId":"standalone","repo":"/workspace/system","hordeToken":"legacy-horde","releasesToken":"legacy-release"}}).to_string()});
    private(
        &root.join("apps/runtime.json"),
        &json!({"organization_id":ORGANIZATION,"studio_url":"http://127.0.0.1:17310","native_url":"http://127.0.0.1:17316","postgres_name":"existing","postgres_image":"existing-image","studio_env":studio,"native_env":{"STUDIO_TUARA_API_KEY":"retained-private-model"},"retained_native":[{"package_root":"/existing/package","deployment_id":"old","url":"http://old/","environment":{"owner":"original"}}]}),
    );
    fs::write(root.join("config/studio.env"), b"EXISTING=fixture\n").unwrap();
    fs::set_permissions(
        root.join("config/studio.env"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    (temp, root)
}
fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}
fn invoke(root: &Path, action: &str) -> Value {
    run_with(action, "standalone", root, "discover", |manifest| {
        assert_eq!(manifest.operations.len(), 1);
        assert_eq!(manifest.operations[0].payload["projects"][0]["id"], PROJECT);
        Ok(())
    })
    .unwrap()
}

#[test]
fn enrollment_is_private_stable_and_preserves_existing_owners() {
    let (_temp, root) = fixture();
    let before = read(&root.join("apps/runtime.json"));
    let result = invoke(&root, "enroll");
    assert_eq!(result["configured"], true);
    assert_eq!(result["activationVerified"], false);
    let runtime = read(&root.join("apps/runtime.json"));
    assert_eq!(runtime["native_env"], before["native_env"]);
    assert_eq!(runtime["retained_native"], before["retained_native"]);
    let bindings: Value = serde_json::from_str(
        runtime["studio_env"]["STUDIO_BACKEND_CREDENTIALS_JSON"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let prior: Value = serde_json::from_str(
        before["studio_env"]["STUDIO_BACKEND_CREDENTIALS_JSON"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(bindings["legacy"], prior["legacy"]);
    let grant = &bindings[PROJECT];
    assert_eq!(grant["organizationId"], ORGANIZATION);
    assert_eq!(grant["tenantId"], "standalone");
    assert_eq!(
        grant["repo"],
        root.join("workspaces/discover").to_str().unwrap()
    );
    assert!(grant.get("releasesToken").is_none());
    assert!(grant.get("signalsToken").is_none());
    let token = grant["hordeToken"].as_str().unwrap();
    assert!(token.len() >= 32);
    assert!(!result.to_string().contains(token));
    assert!(!result.to_string().contains("retained-private-model"));
    let bridge = read(&root.join("config/bridge.json"));
    assert_eq!(bridge["projects"][0]["token_sha256"], "b".repeat(64));
    assert_eq!(
        bridge["projects"][1]["token_sha256"],
        format!("{:x}", sha2::Sha256::digest(token.as_bytes()))
    );
    assert_eq!(invoke(&root, "enroll"), result);
    assert_eq!(invoke(&root, "status"), result);
    assert_eq!(read(&root.join("apps/runtime.json")), runtime);
    for path in [
        "config/bridge.json",
        "config/studio.env",
        "apps/runtime.json",
        "config/component-connections/discover.json",
    ] {
        assert_eq!(
            fs::metadata(root.join(path)).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn status_of_an_unenrolled_component_is_read_only() {
    let (_temp, root) = fixture();
    let before = read(&root.join("apps/runtime.json"));
    assert_eq!(invoke(&root, "status")["configured"], false);
    assert!(!root.join("config/component-connections").exists());
    assert_eq!(read(&root.join("apps/runtime.json")), before);
}

#[test]
fn missing_registration_and_legacy_selection_fail_before_private_writes() {
    let (_temp, root) = fixture();
    assert!(
        run_with(
            "enroll",
            "standalone",
            &root,
            "discover",
            |_| anyhow::bail!("registration absent")
        )
        .is_err()
    );
    for slug in ["system", "unknown", "../discover"] {
        assert!(
            run_with("enroll", "standalone", &root, slug, |_| panic!(
                "must reject selection before RPC"
            ))
            .is_err()
        );
    }
    assert!(!root.join("config/component-connections").exists());
    assert_eq!(
        read(&root.join("config/bridge.json"))["projects"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn interrupted_phases_resume_with_the_original_credential() {
    for phase in ["receipt", "bridge", "runtime", "render"] {
        let (_temp, root) = fixture();
        FAIL_AFTER.with(|fail| *fail.borrow_mut() = Some(phase));
        let interrupted = run_with("enroll", "standalone", &root, "discover", |_| Ok(()));
        FAIL_AFTER.with(|fail| *fail.borrow_mut() = None);
        assert!(interrupted.is_err());
        let retained = read(&root.join("config/component-connections/discover.json"));
        let token = retained["token"].as_str().unwrap();
        assert_eq!(invoke(&root, "status")["configured"], phase == "render");
        let completed = invoke(&root, "enroll");
        assert_eq!(completed["configured"], true);
        assert_eq!(
            read(&root.join("config/component-connections/discover.json")),
            retained
        );
        assert_eq!(
            read(&root.join("config/bridge.json"))["projects"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert!(!completed.to_string().contains(token));
    }
}

#[test]
fn derived_environment_keeps_owner_updates_between_validation_and_enrollment() {
    let (_temp, root) = fixture();
    let changed_root = root.clone();
    AFTER_BRIDGE.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            let path = changed_root.join("apps/runtime.json");
            let mut runtime = read(&path);
            runtime["studio_env"]["EXISTING_OWNER_SETTING"] = json!("newly-rotated-owner-value");
            runtime["native_env"]["STUDIO_TUARA_API_KEY"] = json!("rotated-model-owner");
            private(&path, &runtime);
        }))
    });
    invoke(&root, "enroll");
    let runtime = read(&root.join("apps/runtime.json"));
    assert_eq!(
        runtime["native_env"]["STUDIO_TUARA_API_KEY"],
        "rotated-model-owner"
    );
    let environment = fs::read_to_string(root.join("config/studio.env")).unwrap();
    assert!(environment.contains("EXISTING_OWNER_SETTING=newly-rotated-owner-value\n"));
    assert_eq!(invoke(&root, "status")["configured"], true);
}

#[test]
fn changed_connections_and_checkout_identity_hold_without_overwriting() {
    for target in ["studio", "bridge", "checkout", "organization"] {
        let (_temp, root) = fixture();
        invoke(&root, "enroll");
        match target {
            "studio" => {
                let mut runtime = read(&root.join("apps/runtime.json"));
                let mut bindings: Value = serde_json::from_str(
                    runtime["studio_env"]["STUDIO_BACKEND_CREDENTIALS_JSON"]
                        .as_str()
                        .unwrap(),
                )
                .unwrap();
                bindings[PROJECT]["repo"] = json!("/other/repository");
                runtime["studio_env"]["STUDIO_BACKEND_CREDENTIALS_JSON"] =
                    json!(bindings.to_string());
                private(&root.join("apps/runtime.json"), &runtime);
            }
            "bridge" => {
                let mut bridge = read(&root.join("config/bridge.json"));
                bridge["projects"][1]["token_sha256"] = json!("f".repeat(64));
                private(&root.join("config/bridge.json"), &bridge);
            }
            "checkout" => {
                fs::rename(
                    root.join("workspaces/discover/.git"),
                    root.join("workspaces/discover/.git-retained"),
                )
                .unwrap();
                fs::create_dir(root.join("workspaces/discover/.git")).unwrap();
            }
            _ => {
                let mut runtime = read(&root.join("apps/runtime.json"));
                runtime["organization_id"] = json!("22222222-2222-4222-8222-222222222222");
                private(&root.join("apps/runtime.json"), &runtime);
            }
        }
        let before = fs::read(root.join("apps/runtime.json")).unwrap();
        for action in ["enroll", "status"] {
            assert!(
                run_with(action, "standalone", &root, "discover", |_| Ok(())).is_err(),
                "{target}"
            );
        }
        assert_eq!(fs::read(root.join("apps/runtime.json")).unwrap(), before);
    }
}

#[test]
fn private_file_and_git_indirection_are_rejected_before_enrollment() {
    for target in [
        "permissions",
        "raw-permissions",
        "service-parent-permissions",
        "symlink",
        "hardlink",
        "git-indirection",
        "git-dangling-indirection",
    ] {
        let (_temp, root) = fixture();
        let file = root.join("config/bridge.json");
        match target {
            "permissions" => fs::set_permissions(&file, fs::Permissions::from_mode(0o666)).unwrap(),
            "raw-permissions" => fs::set_permissions(
                root.join("apps/runtime.json"),
                fs::Permissions::from_mode(0o644),
            )
            .unwrap(),
            "service-parent-permissions" => {
                fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
                fs::set_permissions(root.join("config"), fs::Permissions::from_mode(0o755))
                    .unwrap();
            }
            "symlink" => {
                fs::rename(&file, root.join("config/bridge-original.json")).unwrap();
                std::os::unix::fs::symlink("bridge-original.json", &file).unwrap();
            }
            "hardlink" => fs::hard_link(&file, root.join("config/bridge-copy.json")).unwrap(),
            "git-dangling-indirection" => std::os::unix::fs::symlink(
                "missing",
                root.join("workspaces/discover/.git/commondir"),
            )
            .unwrap(),
            _ => fs::write(
                root.join("workspaces/discover/.git/commondir"),
                "/other/.git",
            )
            .unwrap(),
        }
        assert!(
            run_with("enroll", "standalone", &root, "discover", |_| Ok(())).is_err(),
            "{target}"
        );
        assert!(!root.join("config/component-connections").exists());
    }
}

#[test]
fn changed_identity_after_registration_readback_cannot_create_a_connection() {
    let (_temp, root) = fixture();
    let result = run_with("enroll", "standalone", &root, "discover", |_| {
        fs::rename(
            root.join("workspaces/discover/.git"),
            root.join("workspaces/discover/.git-old"),
        )?;
        fs::create_dir(root.join("workspaces/discover/.git"))?;
        Ok(())
    });
    assert!(result.is_err());
    assert!(!root.join("config/component-connections").exists());
}

#[test]
fn registration_readback_is_authenticated_exact_and_never_submits() {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };
    let (_temp, root) = fixture();
    crate::bootstrap::init::initialize("standalone", &root).unwrap();
    fs::write(
        root.join("config/delivery-admin-token"),
        "synthetic-private-setup-token-1234567890",
    )
    .unwrap();
    assert_eq!(
        fs::metadata(root.join("config/delivery-admin-token"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o644
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut installation = read(&root.join("installation.json"));
    installation["portOffset"] = json!(port.checked_sub(17307).unwrap());
    private(&root.join("installation.json"), &installation);
    let ctx = Context::load("standalone", &root, "discover").unwrap();
    let receipt = json!({"id":ctx.identity.registration,"kind":"project-registration","state":"succeeded","result":{"schema_version":1,"scope":"standalone","projects":[{
        "id":PROJECT,"slug":"discover","name":"Discover","tenant_id":"standalone","concurrency":1,"isolation":"native","runtime":"local",
        "repository":{"id":"33333333-3333-4333-8333-333333333333","slug":"discover"},"disposition":"created"}]}});
    let server = std::thread::spawn(move || {
        for turn in 0..4 {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                request.push_str(&line);
            }
            assert!(request.starts_with("GET /v1/setup/"));
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("authorization: bearer synthetic-private-setup-token-1234567890")
            );
            let body = if turn % 2 == 0 {
                json!({"version":1,"operations":["project-registration"],"idempotency":true})
            } else {
                receipt.clone()
            }
            .to_string();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
        }
    });
    assert_eq!(
        run("enroll", "standalone", &root, "discover").unwrap()["configured"],
        true
    );
    assert_eq!(
        run("status", "standalone", &root, "discover").unwrap()["configured"],
        true
    );
    server.join().unwrap();
}

#[test]
fn actual_bootstrap_modes_and_reinitialization_preserve_enrolled_component_authority() {
    let (_temp, root) = fixture();
    crate::bootstrap::init::initialize("standalone", &root).unwrap();
    let bridge_path = root.join("config/bridge.json");
    assert_eq!(
        fs::metadata(&bridge_path).unwrap().permissions().mode() & 0o777,
        0o644
    );
    let legacy = read(&bridge_path);
    invoke(&root, "enroll");
    let receipt = read(&root.join("config/component-connections/discover.json"));
    let enrolled = read(&bridge_path);
    crate::bootstrap::init::initialize("standalone", &root).unwrap();
    assert_eq!(read(&bridge_path), enrolled);
    assert_eq!(
        read(&root.join("config/component-connections/discover.json")),
        receipt
    );
    assert_eq!(invoke(&root, "status")["configured"], true);
    assert!(
        enrolled["projects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|grant| grant["project_id"] == PROJECT
                && grant["token_sha256"] == hash(receipt["token"].as_str().unwrap()))
    );
    for grant in legacy["projects"].as_array().unwrap() {
        assert!(enrolled["projects"].as_array().unwrap().contains(grant));
    }
    assert_eq!(
        fs::metadata(&bridge_path).unwrap().permissions().mode() & 0o777,
        0o644
    );
    for file in [
        "apps/runtime.json",
        "config/studio.env",
        "config/component-connections/discover.json",
    ] {
        assert_eq!(
            fs::metadata(root.join(file)).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
