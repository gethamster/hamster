use super::config::*;
use serde_json::{Value, json};
use std::{
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
};

fn write(path: &std::path::Path, bytes: &[u8]) {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .expect("fixture file");
    file.write_all(bytes).expect("fixture write");
}
fn input(directory: &std::path::Path) -> Value {
    let certificate = rcgen::generate_simple_self_signed(vec!["fixture".into()])
        .expect("fixture certificate")
        .cert
        .pem();
    let token = directory.join("tenant.token");
    write(&token, "t".repeat(64).as_bytes());
    json!({"schema_version":1,"domain":"tryhamster.dev","access_origin":"https://sandbox-access.internal.tryhamster.dev","access_ca_pem":certificate,
        "tenants":[{"tenant_id":"tenant-a","origin":"https://tenant-a.tryhamster.dev","foundry_origin":"https://studio-internal.team-tenant-a.svc.cluster.local",
            "foundry_ca_pem":certificate,"service_token_file":token,"workspace_id":"tenant-a","sandbox_image":format!("registry.test/guest@sha256:{}","a".repeat(64)),
            "workload_template":"system-agent","workload_template_version":"1"}]})
}
fn load(directory: &std::path::Path, value: &Value) -> anyhow::Result<Config> {
    let path = directory.join("config.json");
    write(&path, value.to_string().as_bytes());
    Config::load(&path)
}

#[test]
fn valid_enrollment_pins_origins_and_private_credentials_without_inference() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let input = input(directory.path());
    let config = load(directory.path(), &input).expect("valid configuration");
    let tenant = config
        .tenant("tenant-a.tryhamster.dev")
        .expect("own tenant");
    assert_eq!(tenant.workspace, "tenant-a");
    assert_eq!(tenant.version, 1);
    assert_eq!(tenant.token, "t".repeat(64));
    assert!(config.tenant("tenant-a.tryhamster.dev.attacker").is_none());
    let mut empty = input;
    empty["tenants"] = json!([]);
    assert!(
        load(directory.path(), &empty)
            .expect("pending configuration")
            .tenants
            .is_empty()
    );
}

#[test]
fn invalid_origin_identity_template_and_broad_destinations_never_load() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let original = input(directory.path());
    for (field, value) in [
        ("schema_version", json!(2)),
        ("domain", json!("attacker.test")),
        ("access_origin", json!("https://attacker.test")),
        ("access_ca_pem", json!("PRIVATE KEY")),
        ("unrecognized", json!(true)),
    ] {
        let mut changed = original.clone();
        changed[field] = value;
        assert!(load(directory.path(), &changed).is_err(), "{field}");
    }
    for (field, value) in [
        ("tenant_id", json!("../other")),
        ("workspace_id", json!("tenant-b")),
        ("origin", json!("http://tenant-a.tryhamster.dev")),
        ("foundry_origin", json!("https://attacker.test")),
        (
            "foundry_origin",
            json!("https://studio-internal.team-tenant-a.svc.cluster.local:9000"),
        ),
        (
            "foundry_origin",
            json!("https://user:password@studio-internal.team-tenant-a.svc.cluster.local"),
        ),
        (
            "foundry_origin",
            json!("https://studio-internal.team-tenant-a.svc.cluster.local/other"),
        ),
        (
            "foundry_origin",
            json!("https://studio-internal.team-tenant-a.svc.cluster.local?q=1"),
        ),
        ("sandbox_image", json!("registry.test/guest:latest")),
        (
            "sandbox_image",
            json!(format!("registry.test/guest@sha256:{}", "A".repeat(64))),
        ),
        ("workload_template", json!("foreign-template")),
        ("workload_template_version", json!("0")),
        ("workload_template_version", json!("01")),
        ("foundry_ca_pem", json!("bad certificate")),
        ("unrecognized", json!(true)),
    ] {
        let mut changed = original.clone();
        changed["tenants"][0][field] = value;
        assert!(load(directory.path(), &changed).is_err(), "{field}");
    }
    let mut duplicate = original.clone();
    duplicate["tenants"] = json!([original["tenants"][0], original["tenants"][0]]);
    assert!(load(directory.path(), &duplicate).is_err());
    let mut too_many = original.clone();
    too_many["tenants"] = json!(vec![original["tenants"][0].clone(); 129]);
    assert!(load(directory.path(), &too_many).is_err());
    let mut second = original["tenants"][0].clone();
    second["tenant_id"] = json!("tenant-b");
    second["workspace_id"] = json!("tenant-b");
    second["origin"] = json!("https://tenant-b.tryhamster.dev");
    second["foundry_origin"] = json!("https://studio-internal.team-tenant-b.svc.cluster.local");
    duplicate["tenants"] = json!([original["tenants"][0], second]);
    assert!(
        load(directory.path(), &duplicate).is_err(),
        "same credential cannot bind another tenant"
    );
}

#[test]
fn runtime_secret_files_reject_public_modes_symlinks_special_files_and_oversize() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let original = input(directory.path());
    let path = directory.path().join("config.json");
    write(&path, original.to_string().as_bytes());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).expect("fixture mode");
    assert!(Config::load(&path).is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("fixture mode");
    let link = directory.path().join("link");
    std::os::unix::fs::symlink(&path, &link).expect("fixture symlink");
    assert!(Config::load(&link).is_err());
    assert!(private_file(directory.path(), 1024).is_err());
    assert!(private_file(std::path::Path::new("relative"), 1024).is_err());
    write(&path, &vec![b'a'; 1_048_577]);
    assert!(Config::load(&path).is_err());
    let token = directory.path().join("tenant.token");
    for bytes in [
        b"short".as_slice(),
        b"invalid credential".as_slice(),
        &[0xff; 64],
        &vec![b'a'; 8193],
    ] {
        write(&token, bytes);
        assert!(load(directory.path(), &original).is_err());
    }
    write(&token, "t".repeat(64).as_bytes());
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o644)).expect("fixture mode");
    assert!(load(directory.path(), &original).is_err());
}
