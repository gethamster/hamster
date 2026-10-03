use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use system_setup::cluster::{edge, pair, secrets, snapshot, validate};
fn fixture() -> (Value, Value) {
    (
        serde_json::from_str(include_str!("fixtures/cluster/stack.json")).unwrap(),
        serde_json::from_str(include_str!("fixtures/cluster/images.json")).unwrap(),
    )
}
fn pair_fixture() -> (Value, Value, Value) {
    (
        serde_json::from_str(include_str!("fixtures/cluster/pair-stack.json")).unwrap(),
        serde_json::from_str(include_str!(
            "../../../distribution/images.lock.example.json"
        ))
        .unwrap(),
        serde_json::from_str(include_str!("fixtures/cluster/pair-environment.json")).unwrap(),
    )
}
#[test]
fn full_values_are_private_and_digest_pinned() {
    let (s, i) = fixture();
    let v = validate::validate(&s, &i).unwrap();
    assert_eq!(v["global"]["namespace"], "hamster-system");
    assert_eq!(v["components"]["horde"]["port"], 7443);
    for c in validate::COMPONENTS {
        assert!(
            v["components"][c]["image"]
                .as_str()
                .unwrap()
                .contains("@sha256:")
        );
    }
}
#[test]
fn examples_fail_closed() {
    let s = serde_json::from_str(include_str!("../../../distribution/stack.example.json")).unwrap();
    let i = serde_json::from_str(include_str!(
        "../../../distribution/images.lock.example.json"
    ))
    .unwrap();
    assert!(validate::validate(&s, &i).is_err());
}
#[test]
fn invalid_cluster_configuration_rejected() {
    let (s, i) = fixture();
    for (path, value) in [
        ("/cluster/kube_context", json!("default")),
        ("/public_adam/enabled", json!(false)),
        ("/public_adam/full_conversation_host_ready", json!(false)),
        ("/public_adam/oidc_issuer", json!("http://bad")),
        ("/public_adam/invited_subjects", json!(["*"])),
        ("/dependencies/clickhouse/mode", json!("bundled")),
        ("/dependencies/walgit/cache_gib", json!(1)),
        ("/components/horde/config_mount", json!("/wrong")),
        ("/components/horde/port", json!(8080)),
        ("/components/horde/repositories_storage_gib", json!(1)),
        ("/components/horde/registered_repositories", json!([])),
        ("/components/adam/health_path", json!("/")),
        ("/components/releases/gcp_service_account", json!("bad")),
    ] {
        let mut invalid = s.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        assert!(validate::validate(&invalid, &i).is_err(), "{path}");
    }
}
#[test]
fn mutable_or_inconsistent_pins_rejected() {
    let (s, i) = fixture();
    for (path, value) in [
        ("/components/adam/image", json!("image:latest")),
        ("/components/adam/source_revision", json!("main")),
        ("/bridge/horde_image", json!("different")),
        ("/ax/revision", json!("different")),
        ("/ax/runner_image", json!("image:latest")),
        ("/dependencies/walgit/image", json!("image:latest")),
    ] {
        let mut invalid = i.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        assert!(validate::validate(&s, &invalid).is_err(), "{path}");
    }
}
#[test]
fn tls_modes_and_browser_secret_boundaries() {
    let (mut s, i) = fixture();
    s["public_adam"]["tls_secret"] = json!("");
    s["public_adam"]["managed_certificate_name"] = json!("adam-cert");
    assert!(validate::validate(&s, &i).is_ok());
    s["public_adam"]["tls_secret"] = json!("tls");
    assert!(validate::validate(&s, &i).is_err());
    let (mut s, i) = fixture();
    s["components"]["adam"]["required_secret_keys"]
        .as_array_mut()
        .unwrap()
        .push(json!("ADAM_BROWSER_GOOGLE_CLIENT_SECRET"));
    assert!(validate::validate(&s, &i).is_err());
}
#[test]
fn closed_edge_resources_and_normalization() {
    let (s, _, _) = pair_fixture();
    let m = edge::render(&s).unwrap();
    assert_eq!(m["items"].as_array().unwrap().len(), 4);
    let d = &m["items"][3];
    assert_eq!(
        d["spec"]["selector"]["hamster.system/adam-edge-bootstrap"],
        "closed"
    );
    let mut current = d.clone();
    current["spec"]["clusterIP"] = json!("10.0.0.1");
    current["spec"]["clusterIPs"] = json!(["10.0.0.1"]);
    current["spec"]["sessionAffinity"] = json!("None");
    assert!(edge::identical(&current, d));
    for (path, v) in [
        ("/spec/selector", json!({"app":"live"})),
        ("/spec/clusterIPs", json!(["::1"])),
        ("/spec/sessionAffinity", json!("ClientIP")),
        ("/metadata/annotations", json!({})),
    ] {
        let mut bad = current.clone();
        *bad.pointer_mut(path).unwrap() = v;
        assert!(!edge::identical(&bad, d), "{path}");
    }
}
#[test]
fn edge_rejects_invalid_namespace_and_certificate_mode() {
    let (s, _, _) = pair_fixture();
    for (path, v) in [
        ("/cluster/namespace", json!("other")),
        ("/cluster/kube_context", json!("default")),
        ("/public_adam/host", json!("127.0.0.1")),
        ("/public_adam/managed_certificate_name", json!("")),
    ] {
        let mut bad = s.clone();
        *bad.pointer_mut(path).unwrap() = v;
        assert!(edge::render(&bad).is_err());
    }
    let mut bad = s;
    bad["public_adam"]["tls_secret"] = json!("tls");
    assert!(edge::render(&bad).is_err());
}
#[test]
fn retained_snapshots_cover_six_claims() {
    let m = snapshot::manifest("hamster-system", "20260929120000").unwrap();
    let items = m["items"].as_array().unwrap();
    assert_eq!(items.len(), 6);
    assert!(
        items
            .iter()
            .all(|i| i["spec"]["volumeSnapshotClassName"] == "hamster-retain-pd")
    );
}
#[test]
fn pair_preserves_private_boundary_and_has_no_plaintext_secrets() {
    let (s, i, e) = pair_fixture();
    pair::validate(&s, &i, &e).unwrap();
    let m = pair::render(&s, &i, &e).unwrap();
    let docs = m["items"].as_array().unwrap();
    assert_eq!(docs.len(), 3);
    assert!(!docs.iter().any(|d| d["kind"] == "Ingress"));
    let state = docs.iter().find(|d| d["kind"] == "StatefulSet").unwrap();
    let pod = &state["spec"]["template"]["spec"];
    assert_eq!(pod["automountServiceAccountToken"], false);
    assert_eq!(pod["securityContext"]["runAsUser"], 10001);
    assert_eq!(
        pod["nodeSelector"]["cloud.google.com/gke-nodepool"],
        "system-workloads"
    );
    let serialized = m.to_string();
    for c in ["adam", "adam-runs"] {
        for k in [
            "ANTHROPIC_API_KEY",
            "ADAM_BROWSER_GOOGLE_CLIENT_SECRET",
            "ADAM_RUNS_AGENT_TOKEN",
        ] {
            if let Some(secret) = e[c][k].as_str() {
                assert!(!serialized.contains(secret));
            }
        }
    }
}
#[test]
fn pair_rejects_identity_storage_or_extra_credentials() {
    let (s, i, e) = pair_fixture();
    for (c, k, v) in [
        ("adam", "ADAM_DB", "/tmp/a"),
        ("adam", "ADAM_RUNS_AGENT_TOKEN", "wrong"),
        ("adam", "ADAM_BROWSER_GOOGLE_CLIENT_SECRET", "extra"),
        ("adam-runs", "ADAM_RUNS_BIND", "127.0.0.1:8080"),
        ("adam-runs", "ADAM_RUNS_ACCEPTANCE_HMAC_KEY", "bad"),
        ("adam-runs", "ADAM_RUNS_RELEASES_API_TOKEN", "downstream"),
    ] {
        let mut bad = e.clone();
        bad[c][k] = json!(v);
        assert!(pair::validate(&s, &i, &bad).is_err(), "{k}");
    }
}
#[test]
fn pair_rejects_unreviewed_images_and_delivery_until_qualified() {
    let (s, mut i, mut e) = pair_fixture();
    i["components"]["adam"]["source_revision"] = json!("a".repeat(40));
    assert!(pair::validate(&s, &i, &e).is_err());
    let (_, i, _) = pair_fixture();
    e["adam-runs"]["ADAM_RUNS_HORDE_BRIDGE_URL"] = json!("https://bridge");
    assert!(pair::validate(&s, &i, &e).is_err());
}
#[test]
fn private_files_reject_permissions_symlinks_duplicates_and_shapes() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("env");
    std::fs::write(&p, r#"{"key":"value"}"#).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(pair::read_private(&p).is_ok());
    std::fs::write(&p, r#"{"key":"first","key":"second"}"#).unwrap();
    assert!(pair::read_private(&p).is_err());
    std::fs::write(&p, r#"{"key":2}"#).unwrap();
    assert!(pair::read_private(&p).is_err());
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(pair::read_private(&p).is_err());
    let link = d.path().join("link");
    std::os::unix::fs::symlink(&p, &link).unwrap();
    assert!(pair::read_private(&link).is_err());
}
#[test]
fn pod_overrides_rejected() {
    let (s, i, e) = pair_fixture();
    let m = pair::render(&s, &i, &e).unwrap();
    let expected = &m["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["kind"] == "StatefulSet")
        .unwrap()["spec"]["template"]["spec"];
    pair::check_pod(expected, expected).unwrap();
    for (k, v) in [
        ("hostNetwork", json!(true)),
        ("serviceAccountName", json!("elevated")),
        ("automountServiceAccountToken", json!(true)),
    ] {
        let mut bad = expected.clone();
        bad[k] = v;
        assert!(pair::check_pod(&bad, expected).is_err());
    }
    let mut bad = expected.clone();
    bad["containers"][0]["env"] = json!([{"name":"OVERRIDE","value":"yes"}]);
    assert!(pair::check_pod(&bad, expected).is_err());
}
#[test]
fn network_secret_requires_pod_and_service_ip() {
    let network = "provider='direct'\nbind='@POD_IP@'\nport=7443\nca_cert='/run/horde-network/tls/ca.pem'\nidentity_cert='/run/horde-network/tls/runtime.pem'\nidentity_key='/run/horde-network/tls/runtime.key'\n";
    let runtimes = "issuer_key='/run/horde-network/tls/issuer.key'\ncontroller_address='@SERVICE_IP@:7443'\ncontroller_tls_name='horde.hamster-system.svc.cluster.local'\n[profiles.ax-worker]\nprovider='ax'\n";
    let mut d = json!({});
    for (k, v) in [
        ("network.toml", network),
        ("runtimes.toml", runtimes),
        ("ca.pem", "ca"),
        ("runtime.pem", "cert"),
        ("runtime.key", "key"),
        ("issuer.key", "issuer"),
    ] {
        d[k] = json!(STANDARD.encode(v));
    }
    secrets::network(&d, "hamster-system").unwrap();
    d["network.toml"] = json!(STANDARD.encode(network.replace("@POD_IP@", "0.0.0.0")));
    assert!(secrets::network(&d, "hamster-system").is_err());
}
#[test]
fn release_targets_require_explicit_identity() {
    let cfg = json!({"projects":[{"tenant_id":"t","project_id":"p","git_remote":"https://git.test/p","allowed_image_prefix":"registry.test/p","required_checks":[["cargo","test"]],"cloud_run":{"project":"test-project","region":"us-central1","service":"app","preview_service_prefix":"preview","health_url":"https://app.test/healthz","builder_service_account":"builder@test-project.iam.gserviceaccount.com","deployer_service_account":"deployer@test-project.iam.gserviceaccount.com","runtime_service_account":"runtime@test-project.iam.gserviceaccount.com","preview_runtime_service_account":"preview@test-project.iam.gserviceaccount.com"}}]});
    assert_eq!(secrets::releases(&cfg).unwrap().len(), 4);
    let mut bad = cfg;
    bad["projects"][0]["cloud_run"]["runtime_service_account"] = json!("default");
    assert!(secrets::releases(&bad).is_err());
}
#[test]
fn walgit_cache_and_auth_fail_closed() {
    let dep = json!({"bucket":"bucket","cache_gib":50});
    let raw = "[server]\nlisten='0.0.0.0:8080'\n[server.auth]\nmode='oidc'\nanonymous_read=false\nissuer='https://issuer.test'\nallowed_emails=['person@example.test']\n[store]\nbackend='gcs'\nbucket='bucket'\n[cache]\ndir='/var/lib/walgit'\nmode='budget'\nmax_bytes='40GiB'\n";
    secrets::walgit(raw, &dep).unwrap();
    assert!(secrets::walgit(&raw.replace("40GiB", "41GiB"), &dep).is_err());
    assert!(
        secrets::walgit(
            &raw.replace("anonymous_read=false", "anonymous_read=true"),
            &dep
        )
        .is_err()
    );
}
#[test]
fn trust_contract_rejects_key_token_identity_and_path_drift() {
    let (s, _) = fixture();
    let e: Value = serde_json::from_str(include_str!("fixtures/cluster/environment.json")).unwrap();
    let b: Value = serde_json::from_str(include_str!("fixtures/cluster/bridge.json")).unwrap();
    secrets::contract(&s, &e, &b).unwrap();
    for (c, k, v) in [
        (
            "releases",
            "RELEASES_ADAM_ACCEPTANCE_KEY",
            STANDARD.encode([99u8; 32]),
        ),
        ("adam-runs", "ADAM_RUNS_RELEASES_API_TOKEN", "wrong".into()),
        (
            "adam-runs",
            "ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON",
            json!({"project":"wrong".repeat(8)}).to_string(),
        ),
        ("adam", "ADAM_RUNS_GRANTS_JSON", "[]".into()),
        ("adam", "ADAM_RUNS_API_URL", "http://external:8080".into()),
        ("releases", "RELEASES_DB", "/tmp/data".into()),
    ] {
        let mut bad = e.clone();
        bad[c][k] = json!(v);
        assert!(secrets::contract(&s, &bad, &b).is_err(), "{k}");
    }
}
#[test]
fn signals_intent_tokens_and_policies_must_agree() {
    let (s, _) = fixture();
    let mut e: Value =
        serde_json::from_str(include_str!("fixtures/cluster/environment.json")).unwrap();
    let b: Value = serde_json::from_str(include_str!("fixtures/cluster/bridge.json")).unwrap();
    let tokens =
        json!([{"tenant_id":"tenant","project_id":"project","token":"test-token-".repeat(5)}])
            .to_string();
    let policy = json!({"tenant_id":"tenant","project_id":"project","policy_id":"repair","kind":"run","repo":"/repos/project"});
    e["signals"]["ADAM_INTENTS_BASE_URL"] =
        json!("http://adam-runs.hamster-system.svc.cluster.local:8080");
    e["signals"]["ADAM_PROJECT_TOKENS_JSON"] = json!(tokens);
    e["signals"]["POLICY_JSON"] = json!(json!({"dispatch_rules":[policy.clone()]}).to_string());
    e["adam-runs"]["ADAM_RUNS_SIGNALS_PROJECT_TOKENS_JSON"] = json!(tokens);
    e["adam-runs"]["ADAM_RUNS_ACTION_POLICIES_JSON"] = json!(json!([policy]).to_string());
    secrets::contract(&s, &e, &b).unwrap();
    e["signals"]["ADAM_PROJECT_TOKENS_JSON"] = json!(
        json!([{"tenant_id":"tenant","project_id":"project","token":"different-".repeat(5)}])
            .to_string()
    );
    assert!(secrets::contract(&s, &e, &b).is_err());
}
#[test]
fn snapshot_apply_cannot_bypass_context_confirmation() {
    let (s, _) = fixture();
    let result = snapshot::run(&s, true, "other-context");
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("confirm-context"));
}
#[test]
fn snapshot_render_and_cluster_cli_fail_closed_without_cloud_access() {
    let (s, _) = fixture();
    let result = snapshot::run(&s, false, "").unwrap();
    assert_eq!(result["items"].as_array().unwrap().len(), 6);
    let bad = system_setup::cluster::run(&["install".into()]);
    assert!(bad.is_err());
}
#[test]
fn credentials_are_not_in_private_file_diagnostics() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("env");
    let secret = "never-print-this-invalid-json-secret";
    std::fs::write(&p, secret).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
    let err = pair::read_private(&p).unwrap_err().to_string();
    assert!(!err.contains(secret));
}
fn chart(chart: &str, values: Option<Value>) -> Vec<Value> {
    use serde::Deserialize;
    let assembled = system_setup::resources::chart().unwrap();
    let path = if chart == "charts/system" {
        assembled.path().to_path_buf()
    } else {
        std::path::Path::new(env!("SYSTEM_REPOSITORY_ROOT")).join(chart)
    };
    let payload = values.map(|v| v.to_string());
    let mut args = vec![
        "template",
        "test",
        path.to_str().unwrap(),
        "--namespace",
        "hamster-system",
    ];
    if payload.is_some() {
        args.extend(["--values", "-"]);
    }
    let raw = system_setup::cluster::command("helm", &args, payload.as_deref()).unwrap();
    serde_yaml::Deserializer::from_str(&raw)
        .map(|d| Value::deserialize(d).unwrap())
        .filter(|v| !v.is_null())
        .collect()
}
#[test]
fn chart_retains_private_services_volume_ownership_and_single_public_ingress() {
    let (s, i) = fixture();
    let resources = chart("charts/system", Some(validate::validate(&s, &i).unwrap()));
    let states: Vec<_> = resources
        .iter()
        .filter(|r| r["kind"] == "StatefulSet")
        .collect();
    assert_eq!(states.len(), 5);
    assert_eq!(
        states
            .iter()
            .map(|r| r["spec"]["volumeClaimTemplates"].as_array().unwrap().len())
            .sum::<usize>(),
        7
    );
    let ingress: Vec<_> = resources
        .iter()
        .filter(|r| r["kind"] == "Ingress")
        .collect();
    assert_eq!(ingress.len(), 1);
    assert_eq!(ingress[0]["metadata"]["name"], "adam");
    assert!(
        resources
            .iter()
            .filter(|r| r["kind"] == "Service")
            .all(|r| r["spec"]["type"] == "ClusterIP")
    );
    let adam = states
        .iter()
        .find(|r| r["metadata"]["name"] == "adam")
        .unwrap();
    let containers = adam["spec"]["template"]["spec"]["containers"]
        .as_array()
        .unwrap();
    assert_eq!(containers.len(), 2);
    for c in containers {
        assert_eq!(c["volumeMounts"].as_array().unwrap().len(), 1);
    }
    let horde = states
        .iter()
        .find(|r| r["metadata"]["name"] == "horde")
        .unwrap();
    let pod = &horde["spec"]["template"]["spec"];
    let containers = pod["containers"].as_array().unwrap();
    let h = containers.iter().find(|c| c["name"] == "horde").unwrap();
    let b = containers
        .iter()
        .find(|c| c["name"] == "horde-bridge")
        .unwrap();
    let script = h["args"][0].as_str().unwrap();
    for token in [
        "$POD_IP",
        "chmod 600",
        "/run/horde-network/tls/issuer.key",
        "getent ahostsv4 horde.hamster-system.svc.cluster.local",
        "s/@SERVICE_IP@/$SERVICE_IP/g",
        "exec /usr/local/bin/horde --data-dir /data/horde daemon",
    ] {
        assert!(script.contains(token), "{token}");
    }
    system_setup::cluster::command("sh", &["-n"], Some(script)).unwrap();
    assert!(
        !b["volumeMounts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == "horde-network-private")
    );
    let probe = h["readinessProbe"]["exec"]["command"][2].as_str().unwrap();
    for token in [
        "horde --data-dir /data/horde call project_list",
        "-verify_return_error",
        "timeout 3 openssl",
    ] {
        assert!(probe.contains(token));
    }
    system_setup::cluster::command("sh", &["-n"], Some(probe)).unwrap();
}
#[test]
fn tunnel_chart_limits_pod_grants_and_credentials() {
    let (mut s, i) = fixture();
    s["ax_management_tunnels"] =
        json!({"enabled":true,"api_pod":"ax-server-test","router_pod":"atenet-router-test"});
    let resources = chart("charts/system", Some(validate::validate(&s, &i).unwrap()));
    let state = resources
        .iter()
        .find(|r| r["kind"] == "StatefulSet" && r["metadata"]["name"] == "horde")
        .unwrap();
    let pod = &state["spec"]["template"]["spec"];
    assert_eq!(pod["automountServiceAccountToken"], false);
    assert_eq!(pod["serviceAccountName"], "horde-ax-tunnels");
    let containers = pod["containers"].as_array().unwrap();
    for name in ["horde", "horde-bridge"] {
        let c = containers.iter().find(|c| c["name"] == name).unwrap();
        assert!(
            !c["volumeMounts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["name"] == "ax-tunnel-identity")
        );
    }
    let roles: Vec<_> = resources.iter().filter(|r| r["kind"] == "Role").collect();
    assert_eq!(roles.len(), 2);
    for role in roles {
        for rule in role["rules"].as_array().unwrap() {
            assert_eq!(rule["resourceNames"].as_array().unwrap().len(), 1);
            assert!(!rule["verbs"].as_array().unwrap().contains(&json!("list")));
            assert!(!rule["resources"].as_array().unwrap().contains(&json!("*")));
        }
    }
    s["ax_management_tunnels"]["api_pod"] = json!("*");
    assert!(validate::validate(&s, &i).is_err());
}
#[test]
fn clickhouse_chart_is_private_single_replica() {
    let resources = chart("signals/charts/clickhouse", None);
    let state = resources
        .iter()
        .find(|r| r["kind"] == "StatefulSet")
        .unwrap();
    assert_eq!(state["spec"]["replicas"], 1);
    let images: Value = serde_json::from_str(include_str!(
        "../../../distribution/images.lock.example.json"
    ))
    .unwrap();
    assert_eq!(
        state["spec"]["template"]["spec"]["containers"][0]["image"],
        images["dependencies"]["clickhouse"]["image"]
    );
    assert_eq!(
        state["spec"]["volumeClaimTemplates"][0]["spec"]["resources"]["requests"]["storage"],
        "50Gi"
    );
    assert!(!resources.iter().any(|r| r["kind"] == "Ingress"));
    assert!(
        resources
            .iter()
            .filter(|r| r["kind"] == "Service")
            .all(|r| r["spec"]["type"] == "ClusterIP")
    );
}
