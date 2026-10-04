use serde_json::{Value, json};
use system_setup::bootstrap::{init, render};

fn inputs() -> (tempfile::TempDir, Value) {
    let state = tempfile::tempdir().unwrap();
    init::initialize("local", state.path()).unwrap();
    let names = [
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
    let images: serde_json::Map<String, Value> = names
        .into_iter()
        .map(|name| (name.into(), json!(format!("sha256:{}", "a".repeat(64)))))
        .collect();
    (
        state,
        json!({"schema_version":1,"platform":"linux/arm64","images":images}),
    )
}

#[test]
fn portable_image_ids_and_isolated_install_do_not_share_existing_resources() {
    let (state, lock) = inputs();
    let stack = render::render_for_install("local", state.path(), &lock, 1000).unwrap();
    assert_eq!(stack["name"], "hamster-local-install-1000");
    assert_eq!(
        stack["networks"]["setup"]["name"],
        "hamster-local-install-1000-setup-api"
    );
    let text = stack.to_string();
    assert!(text.contains("18400"));
    assert!(!text.contains("17400"));
    assert_eq!(
        stack["services"]["discover"]["image"],
        format!("sha256:{}", "a".repeat(64))
    );
}

#[test]
fn default_install_retains_original_compose_identity() {
    let (state, lock) = inputs();
    assert_eq!(
        render::render_for_install("local", state.path(), &lock, 0).unwrap(),
        render::render("local", state.path(), &lock, false).unwrap()
    );
}

#[test]
fn installer_rejects_overflow_and_unpinned_images() {
    let (state, mut lock) = inputs();
    assert!(render::render_for_install("local", state.path(), &lock, u16::MAX).is_err());
    lock["images"]["discover"] = json!("adam:latest");
    assert!(render::render_for_install("local", state.path(), &lock, 0).is_err());
}
