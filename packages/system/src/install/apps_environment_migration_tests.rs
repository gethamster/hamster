use super::*;

fn legacy(p: &PreparedInstall) -> Runtime {
    configure(p).unwrap();
    let mut runtime = read(p).unwrap();
    for (old, new) in [
        ("FOUNDRY_BIND", "STUDIO_BIND"),
        ("FOUNDRY_ADAM_URL", "STUDIO_HARNESS_URL"),
        (
            "FOUNDRY_ADAM_SERVICE_SECRET",
            "STUDIO_HARNESS_SERVICE_SECRET",
        ),
        (
            "FOUNDRY_ADAM_SERVICE_AUDIENCE",
            "STUDIO_HARNESS_SERVICE_AUDIENCE",
        ),
        (
            "FOUNDRY_BACKEND_CREDENTIALS_JSON",
            "STUDIO_BACKEND_CREDENTIALS_JSON",
        ),
        (
            "FOUNDRY_BOOTSTRAP_ORGANIZATION_ID",
            "STUDIO_BOOTSTRAP_ORGANIZATION_ID",
        ),
        ("FOUNDRY_ACCEPTANCE_KEY", "STUDIO_ACCEPTANCE_KEY"),
        ("FOUNDRY_RELEASES_URL", "STUDIO_RELEASES_URL"),
        ("FOUNDRY_WEB_DIR", "STUDIO_WEB_DIR"),
    ] {
        let value = runtime.studio_env.remove(new).unwrap();
        runtime.studio_env.insert(old.into(), value);
    }
    let value = runtime
        .native_env
        .remove("ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON")
        .unwrap();
    runtime
        .native_env
        .insert("ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON".into(), value);
    write(p, &runtime).unwrap();
    runtime
}

#[test]
fn legacy_runtime_migrates_on_configure_preserving_owner_credentials_and_retained_env() {
    let temp = tempfile::tempdir().unwrap();
    let p = candidate(temp.path());
    let mut old = legacy(&p);
    old.retained_native.push(RetainedNative {
        package_root: temp.path().join("old-owner"),
        deployment_id: "build:old".into(),
        url: "http://127.0.0.1:19417".into(),
        environment: old.native_env.clone(),
    });
    write(&p, &old).unwrap();
    let old_retained = serde_json::to_value(&old.retained_native).unwrap();
    let secret = old.studio_env["FOUNDRY_ADAM_SERVICE_SECRET"].clone();
    configure(&p).unwrap();
    let current = read(&p).unwrap();
    assert_eq!(current.organization_id, old.organization_id);
    assert_eq!(current.studio_url, old.studio_url);
    assert_eq!(current.native_url, old.native_url);
    assert_eq!(current.studio_env["STUDIO_HARNESS_SERVICE_SECRET"], secret);
    assert_eq!(
        serde_json::to_value(current.retained_native).unwrap(),
        old_retained
    );
    assert!(!current.studio_env.contains_key("FOUNDRY_BIND"));
    assert!(
        !current
            .native_env
            .contains_key("ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON")
    );
    let once = fs::read(runtime_path(&p)).unwrap();
    configure(&p).unwrap();
    assert_eq!(fs::read(runtime_path(&p)).unwrap(), once);
}

#[test]
fn conflicting_runtime_names_fail_before_changing_runtime_or_input() {
    let temp = tempfile::tempdir().unwrap();
    let p = candidate(temp.path());
    let mut old = legacy(&p);
    old.studio_env
        .insert("STUDIO_BIND".into(), "127.0.0.1:1".into());
    write(&p, &old).unwrap();
    let before = fs::read(runtime_path(&p)).unwrap();
    let input = fs::read(p.options.config.as_ref().unwrap()).unwrap();
    assert!(
        configure(&p)
            .unwrap_err()
            .to_string()
            .contains("conflicting")
    );
    assert_eq!(fs::read(runtime_path(&p)).unwrap(), before);
    assert_eq!(fs::read(p.options.config.as_ref().unwrap()).unwrap(), input);
}

#[test]
fn later_refresh_failure_does_not_persist_partial_environment_migration() {
    let temp = tempfile::tempdir().unwrap();
    let p = candidate(temp.path());
    let old = legacy(&p);
    let before = fs::read(runtime_path(&p)).unwrap();
    let mut input: Value =
        serde_json::from_slice(&fs::read(p.options.config.as_ref().unwrap()).unwrap()).unwrap();
    input["OPENAI_API_KEY"] = json!("");
    private_json(p.options.config.as_ref().unwrap(), &input).unwrap();
    assert!(configure(&p).is_err());
    assert_eq!(fs::read(runtime_path(&p)).unwrap(), before);
    assert_eq!(read(&p).unwrap().organization_id, old.organization_id);
}

#[test]
fn explicit_legacy_input_names_are_normalized_without_rewriting_the_input() {
    let temp = tempfile::tempdir().unwrap();
    let p = candidate(temp.path());
    let path = p.options.config.as_ref().unwrap();
    let mut input: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let object = input.as_object_mut().unwrap();
    let value = object.remove("STUDIO_GOOGLE_CLIENT_ID").unwrap();
    object.insert("FOUNDRY_GOOGLE_CLIENT_ID".into(), value);
    private_json(path, &input).unwrap();
    let before = fs::read(path).unwrap();
    assert_eq!(
        super::super::input(&p).unwrap()["STUDIO_GOOGLE_CLIENT_ID"],
        "fixture-client"
    );
    configure(&p).unwrap();
    assert_eq!(fs::read(path).unwrap(), before);
}
