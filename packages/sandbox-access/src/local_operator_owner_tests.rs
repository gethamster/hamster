use super::*;
use std::os::unix::fs::{PermissionsExt, symlink};
#[test]
fn owner_checks_reject_other_users_exposed_files_symlinks_and_shared_state() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let file = root.join("config");
    fs::write(&file, b"private")?;
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
    let uid = rustix::process::geteuid().as_raw();
    owned_file(&file, true, uid)?;
    assert!(owned_file(&file, true, uid.wrapping_add(1)).is_err());
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644))?;
    assert!(owned_file(&file, true, uid).is_err());
    owned_file(&file, false, uid)?;
    let link = root.join("linked");
    symlink(&file, &link)?;
    assert!(owned_file(&link, false, uid).is_err());
    assert!(owned_file(Path::new("relative"), false, uid).is_err());
    let state = root.join("state");
    ensure_state(&state, uid)?;
    fs::set_permissions(&state, fs::Permissions::from_mode(0o755))?;
    assert!(ensure_state(&state, uid).is_err());
    Ok(())
}
#[test]
fn operator_lock_serializes_independent_open_handles() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?.join("state");
    let uid = rustix::process::geteuid().as_raw();
    ensure_state(&root, uid)?;
    let first = operator_lock(&root, uid)?;
    assert!(operator_lock(&root, uid).is_err());
    drop(first);
    operator_lock(&root, uid)?;
    Ok(())
}

#[test]
fn owned_local_config_checks_real_keys_state_and_parent_paths_before_mutation() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let mut value = crate::local_operator_tests::local_value();
    for (field, name) in [
        ("signing_key_file", "signer"),
        ("jwks_file", "jwks"),
        ("private_ca_file", "ca"),
        ("admin_client_cert_file", "operator-cert"),
        ("admin_client_key_file", "operator-key"),
    ] {
        let path = root.join(name);
        fs::write(&path, b"temporary metadata fixture")?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        value[field] = serde_json::json!(path);
    }
    value["state_dir"] = serde_json::json!(root.join("state"));
    let config = root.join("config.json");
    fs::write(&config, serde_json::to_vec(&value)?)?;
    fs::set_permissions(&config, fs::Permissions::from_mode(0o600))?;
    let loaded = load_owned_config(&config)?;
    assert_eq!(
        loaded.deployment_profile,
        DeploymentProfile::StandaloneLocal
    );
    assert!(!loaded.state_dir.join("bindings.json").exists());
    fs::set_permissions(
        &loaded.admin_client_key_file,
        fs::Permissions::from_mode(0o640),
    )?;
    assert!(load_owned_config(&config).is_err());
    fs::set_permissions(
        &loaded.admin_client_key_file,
        fs::Permissions::from_mode(0o600),
    )?;
    let key_link = root.join("key-link");
    symlink(&loaded.admin_client_key_file, &key_link)?;
    value["admin_client_key_file"] = serde_json::json!(key_link);
    fs::write(&config, serde_json::to_vec(&value)?)?;
    assert!(load_owned_config(&config).is_err());
    Ok(())
}
#[test]
fn operator_lock_is_enforced_across_processes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let lock = operator_lock(&root, rustix::process::geteuid().as_raw())?;
    let output = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "local_operator::owner_tests::operator_lock_child_probe",
            "--nocapture",
        ])
        .env("ACCESS_OWNER_LOCK_TEST_ROOT", &root)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    drop(lock);
    Ok(())
}
#[test]
fn operator_lock_child_probe() -> Result<()> {
    if let Some(root) = std::env::var_os("ACCESS_OWNER_LOCK_TEST_ROOT") {
        assert!(operator_lock(Path::new(&root), rustix::process::geteuid().as_raw()).is_err());
    }
    Ok(())
}
