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
    json!({"STUDIO_GOOGLE_CLIENT_ID":"test.apps.googleusercontent.com", "STUDIO_GOOGLE_CLIENT_SECRET":"fixture-only", "STUDIO_BOOTSTRAP_SUBJECT":"google-subject", "STUDIO_HARNESS_SERVICE_SECRET":"c".repeat(32), "STUDIO_HARNESS_URL":"http://adam.hamster-system.svc.cluster.local:3000", "STUDIO_BACKEND_CREDENTIALS_JSON":"{}", "STUDIO_ORGANIZATION_EXECUTION_JSON":json!({"b386b33a-0b26-4a75-adb0-62229541260f":{"tenantId":"tenant", "projectId":"project", "runtimeUrl":"http://native-agent.hamster-system.svc.cluster.local:8080", "applicationId":"system-agent", "revision":"qualified-native-revision"}}).to_string()})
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
        json!({"STUDIO_SMOKE_TOKEN":"fixture"}),
        json!({"STUDIO_ORGANIZATION_EXECUTION_JSON":"{}"}),
        json!({"STUDIO_ORGANIZATION_EXECUTION_JSON":json!({"*":{"runtimeUrl":"http://wrong.svc.cluster.local:8080"}}).to_string()}),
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
            candidate["STUDIO_ORGANIZATION_EXECUTION_JSON"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        routes["b386b33a-0b26-4a75-adb0-62229541260f"][key] = json!(value);
        candidate["STUDIO_ORGANIZATION_EXECUTION_JSON"] = json!(routes.to_string());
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
fn cloud_native_helm_uses_private_single_writer_state_and_exact_ax_tunnels() {
    let (mut stack, mut images) = fixture();
    stack["applications"]["agent"] = json!({"enabled":true,"existing_secret":"native-env","owner_secret":"native-owner","atespace":"system-native-test","storage_gib":10});
    stack["ax_management_tunnels"] =
        json!({"enabled":true,"api_pod":"ax-server-test","router_pod":"atenet-router-test"});
    images["applications"]["agent"] = json!({"image":format!("registry.example/native@sha256:{}","c".repeat(64)),"source_revision":"d".repeat(40),"application_revision":format!("source:{}","e".repeat(64)),"native_deployment_id":format!("build:{}","f".repeat(32)),"sandbox_backend":"ax"});
    images["dependencies"]["native_actor"] = json!({"image":format!("registry.example/actor@sha256:{}","a".repeat(64)),"source_revision":"d".repeat(40),"ax_revision":"d8ed0fe38bceb7842d3c47817d53d16ccdfcb601"});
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
    let native = resources
        .iter()
        .find(|v| v["kind"] == "StatefulSet" && v["metadata"]["name"] == "native-agent")
        .unwrap();
    assert_eq!(native["spec"]["replicas"], 1);
    assert_eq!(
        native["spec"]["volumeClaimTemplates"][0]["spec"]["accessModes"],
        json!(["ReadWriteOnce"])
    );
    let pod = &native["spec"]["template"]["spec"];
    assert_eq!(pod["automountServiceAccountToken"], false);
    assert_eq!(pod["containers"].as_array().unwrap().len(), 3);
    assert!(
        pod["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v.get("hostPath").is_none())
    );
    assert!(
        pod["containers"][0]["volumeMounts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["name"] != "ax-tunnel-identity" && v["name"] != "model-owner")
    );
    let database = pod["containers"][0]["env"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "ADAM_DB")
        .unwrap();
    assert_eq!(database["value"], "/data/native/native-adam.db");
    assert!(!raw.contains("docker.sock"));
    let service = resources
        .iter()
        .find(|v| v["kind"] == "Service" && v["metadata"]["name"] == "native-agent")
        .unwrap();
    assert_eq!(service["spec"]["type"], "ClusterIP");
    let roles: Vec<_> = resources
        .iter()
        .filter(|v| {
            v["kind"] == "Role"
                && v["metadata"]["name"]
                    .as_str()
                    .unwrap_or("")
                    .starts_with("native-ax-tunnel-")
        })
        .collect();
    assert_eq!(roles.len(), 2);
    assert!(roles.iter().all(|v| {
        v["rules"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["resourceNames"].as_array().unwrap().len() == 1)
    }));
    let mut studio = environment();
    let mut routes: Value = serde_json::from_str(
        studio["STUDIO_ORGANIZATION_EXECUTION_JSON"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    routes["b386b33a-0b26-4a75-adb0-62229541260f"]["revision"] =
        images["applications"]["agent"]["application_revision"].clone();
    studio["STUDIO_ORGANIZATION_EXECUTION_JSON"] = json!(routes.to_string());
    let native = json!({"SYSTEM_AGENT_INTERNAL_SECRET":concat!("private-fixture-", "internal-32-characters"),"ADAM_OAUTH_SECRET":"private-fixture-oauth-32-characters","SYSTEM_AGENT_AX_TOKEN_SECRET":"private-fixture-token-32-characters","ADAM_STUDIO_SERVICE_SECRET":studio["STUDIO_HARNESS_SERVICE_SECRET"],"ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON":routes.to_string()});
    let owner = json!({"access.json":json!({"auth_mode":"chatgpt","tokens":{"access_token":"fixture-only","account_id":"owner"}}).to_string()});
    system_setup::cluster::cloud_agent::secrets(&stack, &images, &native, &studio, &owner).unwrap();
    let mut mismatched = native.clone();
    mismatched["ADAM_STUDIO_SERVICE_SECRET"] = json!("wrong");
    assert!(
        system_setup::cluster::cloud_agent::secrets(&stack, &images, &mismatched, &studio, &owner)
            .is_err()
    );
    let owner_with_refresh = json!({"access.json":json!({"auth_mode":"chatgpt","tokens":{"access_token":"fixture-only","account_id":"owner","refresh_token":"must-stay-with-owner"}}).to_string()});
    assert!(
        system_setup::cluster::cloud_agent::secrets(
            &stack,
            &images,
            &native,
            &studio,
            &owner_with_refresh
        )
        .is_err()
    );
    images["applications"]["agent"]["sandbox_backend"] = json!("docker");
    assert!(validate::validate(&stack, &images).is_err());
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
    env["STUDIO_BACKEND_CREDENTIALS_JSON"] = json!(secret);
    let err = cloud::secrets(&stack, &env, &json!({"DATABASE_URL":"postgres://studio:fixture@postgres.private/studio?sslmode=require"})).unwrap_err().to_string();
    assert!(!err.contains(secret));
}
