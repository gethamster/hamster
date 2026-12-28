//! Whether the published broker serves a workspace whose model connection is OpenRouter:
//! on the install's own key it needs no billing authority, on the platform key it does, and
//! the own key never serves beside anything that says Hamster pays.
use serde_json::{Value, json};
use std::{
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

const OWN: (&str, &str) = (
    "MODEL_BROKER_INSTALL_OPENROUTER_API_KEY",
    "fixture-own-key-0000",
);
const PLATFORM: (&str, &str) = (
    "MODEL_BROKER_OPENROUTER_API_KEY",
    "fixture-platform-key-0000",
);
const BILLING: (&str, &str) = ("MODEL_SESSION_BILLING_URL", "https://billing.test/");

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn private(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// Starts a broker with `environment` and one workspace whose one connection is OpenRouter,
/// with billing of its own when `billed`. Returns how many entries the broker left out, and
/// its log.
async fn load(environment: &[(&str, &str)], billed: bool) -> (Value, String) {
    let directory = tempfile::tempdir().unwrap();
    let at = |name: &str| directory.path().join(name);
    let certificate = rcgen::generate_simple_self_signed(vec!["localhost".into()])
        .unwrap()
        .cert
        .pem();
    private(&at("studio.authority"), &"s".repeat(40));
    let mut tenant = json!({
        "tenant_id": "workspace",
        "ingress_token_sha256": "c".repeat(64),
        "studio_url": "https://localhost/",
        "studio_ca_pem": certificate,
        "studio_authority_file": at("studio.authority"),
        "connections": [{
            "id": "11111111-2222-3333-4444-555555555555", "revision": 1, "verified": true,
            "openrouter": true, "models": ["particle-ai/particle-1"],
        }],
    });
    if billed {
        private(&at("billing.authority"), &"b".repeat(40));
        tenant["billing"] = json!({
            "url": "https://billing.test/", "ca_pem": certificate,
            "authority_file": at("billing.authority"), "outbox_dir": at("billing"),
        });
    }
    private(
        &at("config.json"),
        &json!({"tenants": [tenant]}).to_string(),
    );
    let port = TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .unwrap()
        .port();
    let process = Command::new(env!("CARGO_BIN_EXE_system-model-broker"))
        .env_clear()
        .env("MODEL_BROKER_CONFIG_FILE", at("config.json"))
        .env("MODEL_BROKER_BIND_PORT", port.to_string())
        .env("MODEL_BROKER_OUTBOX_DIR", at("outbox"))
        .envs(environment.iter().copied())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(at("log")).unwrap())
        .spawn()
        .expect("the broker starts");
    let _process = Process(process);
    for _ in 0..600 {
        if let Ok(answer) = reqwest::get(format!("http://127.0.0.1:{port}/readyz")).await {
            let answer: Value = serde_json::from_slice(&answer.bytes().await.unwrap()).unwrap();
            let log = std::fs::read_to_string(at("log")).unwrap();
            return (answer["tenants_skipped"].clone(), log);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the broker never answered");
}

#[tokio::test]
async fn an_installs_own_openrouter_key_serves_models_without_a_billing_authority() {
    let (skipped, log) = load(&[OWN], false).await;
    assert_eq!(skipped, 0, "{log}");
}

#[tokio::test]
async fn every_other_openrouter_setup_without_billing_leaves_the_workspace_out() {
    let refused = "invalid OpenRouter key configuration";
    for (environment, billed, rule) in [
        // The platform key never gives free calls when its billing authority is missing.
        (vec![PLATFORM], false, "platform billing is required"),
        (vec![OWN, BILLING], false, refused),
        (vec![OWN, PLATFORM], false, refused),
        (vec![], false, refused),
        (
            vec![OWN],
            true,
            "a billed tenant cannot use the install's own OpenRouter key",
        ),
    ] {
        let (skipped, log) = load(&environment, billed).await;
        assert_eq!(skipped, 1, "{rule}: {log}");
        assert!(log.contains(rule), "{rule}: {log}");
    }
}
