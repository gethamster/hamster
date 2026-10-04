use serde::Deserialize;
use serde_json::{Value, json};
use system_setup::cluster::{cloud, validate};

fn fixture() -> (Value, Value) {
    let mut stack: Value =
        serde_json::from_str(include_str!("fixtures/cluster/stack.json")).unwrap();
    let mut images: Value =
        serde_json::from_str(include_str!("fixtures/cluster/images.json")).unwrap();
    stack["applications"] = json!({"studio": {
        "enabled":true, "existing_secret":"studio-env", "database_secret":"studio-db",
        "public_origin":"https://studio.private.example", "native_origin":"http://native-agent.hamster-system.svc.cluster.local:8080",
        "installation":"cloud"
    }});
    images["applications"] = json!({"studio": {"image":format!("registry.example/studio@sha256:{}", "a".repeat(64)), "source_revision":"b".repeat(40)}});
    (stack, images)
}
fn environment() -> Value {
    json!({"FOUNDRY_GOOGLE_CLIENT_ID":"test.apps.googleusercontent.com", "FOUNDRY_GOOGLE_CLIENT_SECRET":"fixture-only", "FOUNDRY_BOOTSTRAP_SUBJECT":"google-subject", "FOUNDRY_ADAM_SERVICE_SECRET":"c".repeat(32), "FOUNDRY_ADAM_URL":"http://adam.hamster-system.svc.cluster.local:3000", "FOUNDRY_BACKEND_CREDENTIALS_JSON":"{}", "FOUNDRY_ORGANIZATION_EXECUTION_JSON":json!({"b386b33a-0b26-4a75-adb0-62229541260f":{"tenantId":"tenant", "projectId":"project", "runtimeUrl":"http://native-agent.hamster-system.svc.cluster.local:8080", "applicationId":"system-agent", "revision":"qualified-native-revision"}}).to_string()})
}
#[test]
fn cloud_studio_requires_pin_private_native_and_separate_database_secret() {
    let (stack, images) = fixture();
    let values = validate::validate(&stack, &images).unwrap();
    assert_eq!(
        values["applications"]["studio"]["databaseSecret"],
        "studio-db"
    );
    for (path, value) in [
        (
            "/applications/studio/native_origin",
            json!("http://public.example:8080"),
        ),
        (
            "/applications/studio/public_origin",
            json!("http://studio.example"),
        ),
        ("/applications/studio/database_secret", json!("studio-env")),
    ] {
        let mut invalid = stack.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        assert!(validate::validate(&invalid, &images).is_err(), "{path}");
    }
    let mut invalid = images.clone();
    invalid["applications"]["studio"]["image"] = json!("studio:latest");
    assert!(validate::validate(&stack, &invalid).is_err());
}
#[test]
fn cloud_studio_retains_real_auth_and_exact_organization_routes() {
    let (stack, _) = fixture();
    let env = environment();
    let database = json!({"DATABASE_URL":"postgres://studio:fixture@postgres.private:5432/studio?sslmode=require"});
    cloud::secrets(&stack, &env, &database).unwrap();
    for invalid in [
        json!({"FOUNDRY_SMOKE_TOKEN":"fixture"}),
        json!({"FOUNDRY_ORGANIZATION_EXECUTION_JSON":"{}"}),
        json!({"FOUNDRY_ORGANIZATION_EXECUTION_JSON":json!({"*":{"runtimeUrl":"http://wrong.svc.cluster.local:8080"}}).to_string()}),
    ] {
        let mut candidate = env.clone();
        for (key, value) in invalid.as_object().unwrap() {
            candidate[key] = value.clone();
        }
        assert!(cloud::secrets(&stack, &candidate, &database).is_err());
    }
    for connection in [
        "postgres://studio:fixture@postgres.private/studio?sslmode=require&sslmode=disable",
        "postgres://studio:fixture@postgres.private/studio?sslmode=require&ssl-mode=disable",
    ] {
        assert!(cloud::secrets(&stack, &env, &json!({"DATABASE_URL":connection})).is_err());
    }
    for (key, value) in [
        ("applicationId", "other-agent"),
        ("revision", "\ninvalid"),
        ("unknown", "value"),
    ] {
        let mut candidate = env.clone();
        let mut routes: Value = serde_json::from_str(
            candidate["FOUNDRY_ORGANIZATION_EXECUTION_JSON"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        routes["b386b33a-0b26-4a75-adb0-62229541260f"][key] = json!(value);
        candidate["FOUNDRY_ORGANIZATION_EXECUTION_JSON"] = json!(routes.to_string());
        assert!(cloud::secrets(&stack, &candidate, &database).is_err());
    }
    assert!(cloud::secrets(&stack, &env, &json!({"DATABASE_URL":"sqlite:/tmp/studio"})).is_err());
}
#[test]
fn cloud_studio_helm_is_private_without_host_execution_or_database_pvc() {
    let (stack, images) = fixture();
    let values = validate::validate(&stack, &images).unwrap();
    let chart = system_setup::resources::chart().unwrap();
    let raw = system_setup::cluster::command(
        "helm",
        &[
            "template",
            "cloud-test",
            chart.path().to_str().unwrap(),
            "--values",
            "-",
        ],
        Some(&values.to_string()),
    )
    .unwrap();
    let resources: Vec<Value> = serde_yaml::Deserializer::from_str(&raw)
        .map(|d| Value::deserialize(d).unwrap())
        .filter(|v| !v.is_null())
        .collect();
    let studio: Vec<_> = resources
        .iter()
        .filter(|v| v["metadata"]["name"] == "studio")
        .collect();
    assert_eq!(studio.len(), 3);
    let service = studio.iter().find(|v| v["kind"] == "Service").unwrap();
    assert_eq!(service["spec"]["type"], "ClusterIP");
    assert_eq!(service["spec"]["ports"][0]["port"], 8080);
    let deployment = studio.iter().find(|v| v["kind"] == "Deployment").unwrap();
    let pod = &deployment["spec"]["template"]["spec"];
    assert_eq!(deployment["spec"]["replicas"], 1);
    assert_eq!(pod["automountServiceAccountToken"], false);
    assert_eq!(
        pod["containers"][0]["securityContext"]["readOnlyRootFilesystem"],
        true
    );
    assert!(
        pod["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v.get("hostPath").is_none() && v.get("persistentVolumeClaim").is_none())
    );
    let database = pod["containers"][0]["env"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "DATABASE_URL")
        .unwrap();
    assert_eq!(database["valueFrom"]["secretKeyRef"]["name"], "studio-db");
    assert!(
        !resources
            .iter()
            .any(|v| v["kind"] == "Ingress" && v["metadata"]["name"] == "studio")
    );
    let policy = studio
        .iter()
        .find(|v| v["kind"] == "NetworkPolicy")
        .unwrap();
    assert!(policy["spec"]["ingress"][0].get("from").is_some());
}

#[test]
fn cloud_studio_is_optional_and_diagnostics_do_not_expose_credentials() {
    let (stack, images) = fixture();
    for applications in [Value::Null, json!({"studio":{"enabled":false}})] {
        let mut candidate = stack.clone();
        candidate["applications"] = applications;
        let values = validate::validate(&candidate, &images).unwrap();
        assert_eq!(values["applications"]["studio"]["enabled"], false);
    }
    let mut candidate = stack.clone();
    candidate["applications"]["studio"]["enabled"] = json!("yes");
    assert!(validate::validate(&candidate, &images).is_err());
    let mut env = environment();
    let secret = "private-invalid-json-credential";
    env["FOUNDRY_BACKEND_CREDENTIALS_JSON"] = json!(secret);
    let err = cloud::secrets(&stack, &env, &json!({"DATABASE_URL":"postgres://studio:fixture@postgres.private/studio?sslmode=require"})).unwrap_err().to_string();
    assert!(!err.contains(secret));
}
