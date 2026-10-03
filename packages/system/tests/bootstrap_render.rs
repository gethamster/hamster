use serde_json::{Value, json};
use std::{fs, path::PathBuf};
use system_setup::bootstrap::render::render;

struct Fixture {
    root: PathBuf,
    state: PathBuf,
}
impl Fixture {
    fn new(scope: &str) -> Self {
        let root = std::env::temp_dir().join(format!("system-render-{}", uuid::Uuid::new_v4()));
        let state = root.join("private state");
        fs::create_dir_all(state.join("config")).unwrap();
        fs::write(
            state.join("credentials.json"),
            json!({"scope":scope}).to_string(),
        )
        .unwrap();
        for name in [
            "discover.env",
            "discover-runs.env",
            "deliver.env",
            "release.env",
            "release.json",
            "signals.env",
            "bridge.json",
            "walgit.toml",
            "store.env",
            "discover-provider.env",
            "git-proxy.json",
            "builder-daemon.json",
            "storage-policy.json",
            "delivery-admin-token",
            "registry-admission-token",
            "registry-admission.json",
            "signals-deliver-token",
            "operational-exporter.json",
        ] {
            fs::write(state.join("config").join(name), format!("private-{name}")).unwrap();
        }
        Self { root, state }
    }
    fn render(&self, scope: &str, lock: &Value, foundations: bool) -> anyhow::Result<Value> {
        render(scope, &self.state, lock, foundations)
    }
}

#[test]
fn telemetry_credential_volume_is_separate_from_controller_and_workers() {
    let fixture = Fixture::new("foundry");
    let stack = fixture.render("foundry", &lock(), false).unwrap();
    let services = stack["services"].as_object().unwrap();
    let mounts = services["deliver-observations"]["volumes"]
        .as_array()
        .unwrap();
    assert!(
        mounts
            .iter()
            .any(|mount| mount["source"] == "deliver-telemetry"
                && mount["target"] == "/run/system/telemetry"
                && mount["read_only"] == true)
    );
    let init = &services["init-data"];
    assert_eq!(init["network_mode"], "none");
    assert!(
        init["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|mount| mount["target"] == "/private/signals-deliver-token"
                && mount["read_only"] == true)
    );
    let command = init["command"][0].as_str().unwrap();
    assert!(command.contains("chmod 600 /bootstrap/deliver-telemetry/token.next"));
    assert!(command.contains("chown 10001:10001 /bootstrap/deliver-telemetry/token.next"));
    for (name, service) in services {
        if !["init-data", "deliver-observations"].contains(&name.as_str()) {
            assert!(
                !service["volumes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|mount| mount["source"] == "deliver-telemetry"
                        || mount["target"] == "/private/signals-deliver-token"),
                "telemetry credentials must not reach {name}"
            );
        }
    }
    assert_eq!(
        services["deliver-observations"]["networks"],
        json!(["telemetry"])
    );
    assert_eq!(stack["networks"]["telemetry"]["internal"], true);
    assert!(services["deliver-observations"].get("ports").is_none());
    assert!(services["deliver-observations"].get("env_file").is_none());
    assert!(!stack.to_string().contains("private-signals-deliver-token"));
}

#[test]
fn admission_is_private_and_cannot_modify_registry_or_reach_deployment_daemon() {
    let fixture = Fixture::new("local");
    let stack = fixture.render("local", &lock(), false).unwrap();
    let service = &stack["services"]["registry-admission"];
    assert!(service.is_object(), "admission service must be installed");
    assert_eq!(service["networks"], json!(["admission"]));
    assert!(service.get("ports").is_none());
    assert_eq!(stack["networks"]["admission"]["internal"], true);
    assert_eq!(service["read_only"], true);
    let mounts = service["volumes"].as_array().unwrap();
    assert!(mounts.iter().any(|m| m["source"] == "registry-data"
        && m["target"] == "/registry"
        && m["read_only"] == true));
    assert!(mounts.iter().all(|m| m["target"] != "/var/run/docker.sock"
        && m["source"] != "build-socket"
        && m["source"] != "deploy-docker-data"));
    for (name, other) in stack["services"].as_object().unwrap() {
        if !["registry-admission", "deliver"].contains(&name.as_str()) {
            assert!(
                !other["volumes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|m| m["target"] == "/run/system/admission-token"),
                "admission credentials must not reach {name}"
            );
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}
fn lock() -> Value {
    let images = [
        "discover",
        "discover-runs",
        "deliver",
        "deliver-bridge",
        "release",
        "signals",
        "walgit",
        "rustfs",
        "aws-cli",
        "registry",
        "sandbox-docker",
        "clickhouse",
    ];
    json!({"schema_version":1,"platform":"linux/arm64","images":images.into_iter().map(|name|(name.to_string(),json!(format!("example.com/{name}@sha256:{}","a".repeat(64))))).collect::<serde_json::Map<_,_>>()})
}

#[test]
fn nested_docker_uses_the_vendor_restart_cleanup_before_starting() {
    let fixture = Fixture::new("local");
    let stack = fixture.render("local", &lock(), false).unwrap();
    for name in ["sandbox-docker", "deploy-docker"] {
        let command = stack["services"][name]["command"][0].as_str().unwrap();
        assert!(
            command.contains("exec dockerd-entrypoint.sh dockerd "),
            "{name} must clean stale daemon PID files after a host restart"
        );
        assert!(command.contains("--host=unix:///var/run/docker.sock"));
        assert!(command.contains("--host=tcp://0.0.0.0:2375"));
    }
}

#[test]
fn setup_bridge_publishes_loopback_without_worker_network_membership() {
    for (scope, port) in [("foundry", 17307), ("local", 17407)] {
        let fixture = Fixture::new(scope);
        let stack = fixture.render(scope, &lock(), false).unwrap();
        let network = &stack["networks"]["setup"];
        assert_eq!(network["driver"], "bridge");
        assert_eq!(network["name"], format!("hamster-{scope}-setup-api"));
        assert_ne!(network["internal"], true);
        let services = stack["services"].as_object().unwrap();
        assert_eq!(services["deliver-setup"]["networks"], json!(["setup"]));
        assert_eq!(
            services["deliver-setup"]["ports"],
            json!([format!("127.0.0.1:{port}:8091")])
        );
        for (name, service) in services {
            if name != "deliver-setup" {
                assert_ne!(service["network_mode"], "service:deliver-setup");
                assert!(
                    !service["networks"]
                        .as_array()
                        .is_some_and(|networks| networks.contains(&json!("setup")))
                        && service["networks"].get("setup").is_none(),
                    "{name} must not join the administration network"
                );
            }
        }
    }
}

#[test]
fn full_stack_retains_digest_isolation_and_private_mounts() {
    let fixture = Fixture::new("local");
    let stack = fixture.render("local", &lock(), false).unwrap();
    assert_eq!(stack["name"], "hamster-local");
    assert_eq!(
        stack["services"]["discover"]["ports"][0],
        "127.0.0.1:17400:3000"
    );
    assert_eq!(
        stack["services"]["deliver-setup"]["ports"][0],
        "127.0.0.1:17407:8091"
    );
    assert_eq!(
        stack["services"]["deliver"]["entrypoint"],
        json!(["/usr/local/bin/horde-local"])
    );
    assert!(
        stack["services"]["deliver"]["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|mount| mount["type"] != "bind"
                || (mount["target"] == "/run/system/admission-token"
                    && mount["read_only"] == true))
    );
    for service in stack["services"].as_object().unwrap().values() {
        assert!(service["image"].as_str().unwrap().contains("@sha256:"));
        assert_eq!(service["pull_policy"], "never");
        for port in service["ports"].as_array().unwrap_or(&vec![]) {
            assert!(port.as_str().unwrap().starts_with("127.0.0.1:"));
        }
    }
    assert!(stack["services"].get("clickstack").is_none());
    assert!(stack["volumes"].get("mongo-data").is_none());
    assert!(!stack.to_string().contains("private-delivery-admin-token"));
    assert!(render("local", &fixture.state, &lock(), false).is_ok());
}
#[test]
fn foundations_need_only_build_images_and_used_volumes() {
    let fixture = Fixture::new("foundry");
    let mut images = lock();
    images["images"]
        .as_object_mut()
        .unwrap()
        .retain(|key, _| ["registry", "sandbox-docker"].contains(&key.as_str()));
    let stack = fixture.render("foundry", &images, true).unwrap();
    assert_eq!(stack["services"].as_object().unwrap().len(), 3);
    assert_eq!(
        stack["services"]["registry"]["ports"][0],
        "127.0.0.1:17350:5000"
    );
    assert!(stack["volumes"].get("discover-data").is_none());
    assert!(stack["volumes"].get("build-socket").is_some());
    assert!(fixture.render("foundry", &images, false).is_err());
}
#[test]
fn changed_private_content_changes_only_affected_service_fingerprint() {
    let fixture = Fixture::new("local");
    let first = fixture.render("local", &lock(), false).unwrap();
    fs::write(fixture.state.join("config/bridge.json"), "rotated-secret").unwrap();
    let next = fixture.render("local", &lock(), false).unwrap();
    assert_ne!(
        first["services"]["deliver-bridge"]["labels"],
        next["services"]["deliver-bridge"]["labels"]
    );
    assert_eq!(
        first["services"]["release"]["labels"],
        next["services"]["release"]["labels"]
    );
    assert!(!next.to_string().contains("rotated-secret"));
}
#[test]
fn scope_and_private_parse_errors_do_not_expose_inputs() {
    let fixture = Fixture::new("local");
    assert!(fixture.render("foundry", &lock(), false).is_err());
    assert!(fixture.render("typo", &lock(), false).is_err());
    fs::write(
        fixture.state.join("credentials.json"),
        "private-invalid-json",
    )
    .unwrap();
    let message = fixture
        .render("local", &lock(), false)
        .unwrap_err()
        .to_string();
    assert!(!message.contains("private-invalid-json"));
    assert!(!message.contains(fixture.state.to_str().unwrap()));
}
#[test]
fn lock_enforces_native_platform_complete_digest_pins_and_optional_pair() {
    let fixture = Fixture::new("local");
    for (field, value) in [
        ("schema_version", json!(2)),
        ("platform", json!("linux/amd64")),
    ] {
        let mut bad = lock();
        bad[field] = value;
        assert!(fixture.render("local", &bad, false).is_err());
    }
    for image in [
        "example.com/image:latest",
        "image@sha256:abc",
        "image@sha256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "secret\nvalue",
    ] {
        let mut bad = lock();
        bad["images"]["deliver"] = json!(image);
        let error = fixture
            .render("local", &bad, false)
            .unwrap_err()
            .to_string();
        assert!(!error.contains(image));
    }
    let mut optional = lock();
    optional["images"]["clickstack"] = json!(format!("clickstack@sha256:{}", "a".repeat(64)));
    assert!(fixture.render("local", &optional, false).is_err());
    optional["images"]["mongo"] = json!(format!("mongo@sha256:{}", "a".repeat(64)));
    let stack = fixture.render("local", &optional, false).unwrap();
    assert!(stack["services"].get("clickstack").is_some());
    assert!(stack["services"].get("mongo").is_some());
}

#[test]
fn fingerprint_matches_existing_filename_and_bytes_contract() {
    let fixture = Fixture::new("local");
    let stack = fixture.render("local", &lock(), false).unwrap();
    // SHA-256 of filename NUL contents NUL, in sorted source-path order.
    assert_eq!(
        stack["services"]["deliver-bridge"]["labels"]["sh.horde.config-sha256"],
        "3b2189100dc4df4e442952a27df779cc7d85e4460ae88f4f2e940eb2d777ae99"
    );
}

#[test]
fn missing_admin_secret_and_directory_mounts_fail_closed() {
    let fixture = Fixture::new("local");
    fs::remove_file(fixture.state.join("config/delivery-admin-token")).unwrap();
    let error = fixture
        .render("local", &lock(), false)
        .unwrap_err()
        .to_string();
    assert_eq!(error, "missing bind-mounted private configuration");
    assert!(fixture.render("local", &lock(), true).is_ok());
    fs::create_dir(fixture.state.join("config/delivery-admin-token")).unwrap();
    assert!(fixture.render("local", &lock(), false).is_err());
}

#[test]
fn missing_bootstrap_configuration_is_reported_without_private_paths() {
    let fixture = Fixture::new("local");
    fs::remove_file(fixture.state.join("config/storage-policy.json")).unwrap();
    let error = fixture
        .render("local", &lock(), true)
        .unwrap_err()
        .to_string();
    assert!(error.contains("storage-policy.json"));
    assert!(!error.contains(fixture.state.to_str().unwrap()));
}

#[test]
fn rendering_needs_no_source_checkout_files() {
    let fixture = Fixture::new("local");
    assert!(!fixture.root.join("compose").exists());
    assert!(fixture.render("local", &lock(), true).is_ok());
    assert!(fixture.render("local", &lock(), false).is_ok());
}
