//! Exercise orchestration against strict fake external boundaries, never cloud resources.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::json;
use std::{
    cell::RefCell,
    io::{Read, Write},
    net::TcpListener,
    rc::Rc,
};
struct Hooks;
impl Drop for Hooks {
    fn drop(&mut self) {
        COMMAND_HOOK.with(|h| *h.borrow_mut() = None);
        FORWARD_ORIGIN.with(|h| *h.borrow_mut() = None);
        RESOLVED_ADDRESSES.with(|h| *h.borrow_mut() = None);
    }
}
fn fixtures() -> (Value, Value) {
    (
        serde_json::from_str(include_str!("../../tests/fixtures/cluster/stack.json")).unwrap(),
        serde_json::from_str(include_str!("../../tests/fixtures/cluster/images.json")).unwrap(),
    )
}
fn envs() -> Value {
    serde_json::from_str(include_str!(
        "../../tests/fixtures/cluster/environment.json"
    ))
    .unwrap()
}
fn encoded(value: &Value) -> Value {
    json!({"data":value.as_object().unwrap().iter().map(|(k,v)|(k.clone(),json!(STANDARD.encode(v.as_str().unwrap())))).collect::<serde_json::Map<_,_>>()})
}
fn releases() -> Value {
    json!({"projects":[{"tenant_id":"tenant","project_id":"project","git_remote":"https://git.example.test/repo","allowed_image_prefix":"registry.example.test/repo","required_checks":[["cargo","test"]],"cloud_run":{"project":"target-project","region":"us-central1","service":"app","preview_service_prefix":"preview","health_url":"https://app.example.test/healthz","builder_service_account":"builder@target-project.iam.gserviceaccount.com","deployer_service_account":"deployer@target-project.iam.gserviceaccount.com","runtime_service_account":"runtime@target-project.iam.gserviceaccount.com","preview_runtime_service_account":"preview@target-project.iam.gserviceaccount.com"}}]})
}
fn network() -> Value {
    encoded(
        &json!({"network.toml":"provider='direct'\nbind='@POD_IP@'\nport=7443\nca_cert='/run/horde-network/tls/ca.pem'\nidentity_cert='/run/horde-network/tls/runtime.pem'\nidentity_key='/run/horde-network/tls/runtime.key'\n","runtimes.toml":"issuer_key='/run/horde-network/tls/issuer.key'\ncontroller_address='@SERVICE_IP@:7443'\ncontroller_tls_name='horde.hamster-system.svc.cluster.local'\n[profiles.worker]\nprovider='ax'\n","ca.pem":"test-ca","runtime.pem":"test-cert","runtime.key":"test-runtime-key","issuer.key":"test-issuer-key"}),
    )
}
fn server(statuses: Vec<(u16, Option<String>)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for (status, location) in statuses {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0; 8192];
            let _ = stream.read(&mut buf);
            let location = location
                .map(|l| format!("Location: {l}\r\n"))
                .unwrap_or_default();
            write!(
                stream,
                "HTTP/1.1 {status} Test\r\n{location}Content-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
        }
    });
    origin
}
#[derive(Clone)]
struct Fake {
    stack: Value,
    images: Value,
    calls: Rc<RefCell<Vec<String>>>,
    failure: Option<&'static str>,
}
impl Fake {
    fn install(&self) -> Hooks {
        let own = self.clone();
        COMMAND_HOOK
            .with(|h| *h.borrow_mut() = Some(Box::new(move |p, a, i| own.command(p, a, i))));
        Hooks
    }
    fn command(&self, program: &str, a: &[&str], input: Option<&str>) -> Result<String> {
        let call = format!("{program} {}", a.join(" "));
        self.calls.borrow_mut().push(call.clone());
        if let Some(pattern) = self.failure
            && call.contains(pattern)
        {
            bail!("injected command failure");
        }
        if program == "date" {
            return Ok("20260929120000".into());
        }
        if program == "helm" {
            assert!(a.contains(&"--kube-context"));
            let values: Value = serde_json::from_str(input.unwrap()).unwrap();
            assert_eq!(values["global"]["namespace"], "hamster-system");
            return Ok("installed".into());
        }
        if program == "gcloud" {
            assert!(a.iter().any(|v| v.starts_with("--project=")), "{call}");
            if a.contains(&"addresses") {
                return Ok(json!({"name":"adam-public","address":"127.0.0.1","addressType":"EXTERNAL","ipVersion":"IPV4","networkTier":"PREMIUM","status":"RESERVED"}).to_string());
            }
            if a.contains(&"clusters") {
                return Ok(json!({"privateClusterConfig":{"enablePrivateNodes":true},"networkConfig":{"datapathProvider":"ADVANCED_DATAPATH"}}).to_string());
            }
            if a.contains(&"get-iam-policy") {
                let project = text(&self.stack["cluster"], "gcp_project")?;
                let ns = text(&self.stack["cluster"], "namespace")?;
                let account = text(&self.stack["dependencies"]["walgit"], "gcp_service_account")?;
                return Ok(json!({"bindings":[{"role":"roles/iam.workloadIdentityUser","members":[format!("serviceAccount:{project}.svc.id.goog[{ns}/releases]"),format!("serviceAccount:{project}.svc.id.goog[{ns}/walgit]")]},{"role":"roles/storage.objectAdmin","members":[format!("serviceAccount:{account}")]},{"role":"roles/storage.bucketViewer","members":[format!("serviceAccount:{account}")]}]}).to_string());
            }
            return Ok("present".into());
        }
        assert_eq!(program, "kubectl");
        if a == ["config", "current-context"] {
            return Ok(text(&self.stack["cluster"], "kube_context")?.into());
        }
        assert!(a.contains(&"--context"), "{call}");
        if a.contains(&"exec") {
            return Ok("https://git.example.test/project.git".into());
        }
        if a.contains(&"apply") {
            let v: Value = serde_json::from_str(input.unwrap()).unwrap();
            assert_eq!(v["items"].as_array().unwrap().len(), 6);
            return Ok("created".into());
        }
        if a.contains(&"rollout") || a.contains(&"wait") {
            return Ok("ready".into());
        }
        let at = a.iter().position(|v| *v == "get").expect("read command");
        let kind = a[at + 1];
        let id = a.get(at + 2).copied().unwrap_or("");
        let value = match kind {
            "secret" => match id {
                "horde-network" => network(),
                "releases-config" => encoded(&json!({"config.json":releases().to_string()})),
                "bridge-config" => {
                    serde_json::from_str(include_str!("../../tests/fixtures/cluster/bridge.json"))
                        .unwrap()
                }
                "walgit-config" => encoded(
                    &json!({"walgit.toml":"[server]\nlisten='0.0.0.0:8080'\n[server.auth]\nmode='oidc'\nanonymous_read=false\nissuer='https://identity.example.test'\nallowed_emails=['test@example.test']\n[store]\nbackend='gcs'\nbucket='hamster-test-walgit'\n[cache]\ndir='/var/lib/walgit'\nmode='budget'\nmax_bytes='40GiB'\n"}),
                ),
                "walgit-env" => {
                    encoded(&json!({"WALGIT__SERVER__AUTH__SESSION_SECRET":"x".repeat(32)}))
                }
                "adam-tls" => json!({}),
                "pull-secret" => json!({"type":"kubernetes.io/dockerconfigjson"}),
                _ => encoded(&envs()[id.strip_suffix("-env").expect("env secret")]),
            },
            "deployment" => {
                let pin = match id {
                    "ax-controller" => "controller_image",
                    "ax-server" => "server_image",
                    _ => "worker_image",
                };
                json!({"status":{"availableReplicas":1},"spec":{"template":{"spec":{"containers":[{"image":self.images["ax"][pin]}]}}}})
            }
            "service" => {
                let port = if id == "clickhouse" { 8123 } else { 8080 };
                json!({"spec":{"type":"ClusterIP","ports":[{"port":port}]}})
            }
            "endpointslices" => {
                let label = a
                    .iter()
                    .find(|s| s.starts_with("kubernetes.io/service-name="))
                    .unwrap();
                let svc = label.split('=').next_back().unwrap();
                let pod = match svc {
                    "ax-server" => "ax-server-test",
                    "atenet-router" => "atenet-router-test",
                    _ => svc,
                };
                json!({"items":[{"ports":[{"port":8080}],"endpoints":[{"conditions":{"ready":true},"targetRef":{"kind":"Pod","name":pod}}]}]})
            }
            "pod" => {
                json!({"spec":{"containers":[{"image":self.images["dependencies"][id]["image"]}]}})
            }
            "volumesnapshotclass" => {
                json!({"driver":"pd.csi.storage.gke.io","deletionPolicy":"Retain"})
            }
            "pvc" | "crd" => json!({}),
            _ => bail!("unexpected mock resource: {kind}"),
        };
        Ok(value.to_string())
    }
}
#[test]
fn installation_runs_all_preflights_before_mutating_and_checks_auth() {
    let (mut stack, images) = fixtures();
    stack["ax_management_tunnels"] =
        json!({"enabled":true,"api_pod":"ax-server-test","router_pod":"atenet-router-test"});
    stack["cluster"]["image_pull_secret"] = json!("pull-secret");
    let fake = Fake {
        stack: stack.clone(),
        images: images.clone(),
        calls: Default::default(),
        failure: None,
    };
    let _guard = fake.install();
    FORWARD_ORIGIN.with(|h| *h.borrow_mut() = Some(server(vec![(401, None), (401, None)])));
    let result = runtime::run("install", &stack, &images).unwrap();
    assert_eq!(result["installed"], true);
    assert_eq!(result["end_to_end_verified"], false);
    let calls = fake.calls.borrow();
    let install = calls
        .iter()
        .position(|c| c.starts_with("helm upgrade"))
        .unwrap();
    assert!(
        calls[..install]
            .iter()
            .any(|c| c.contains("get secret bridge-config"))
    );
    assert!(
        calls[..install]
            .iter()
            .any(|c| c.contains("get deployment ax-controller"))
    );
    assert!(
        calls[install + 1..]
            .iter()
            .any(|c| c.contains("rollout status"))
    );
}
#[test]
fn failed_preflight_never_installs() {
    let (stack, images) = fixtures();
    for failure in [
        "clusters describe",
        "get-iam-policy",
        "get secret bridge-config",
        "get deployment ax-controller",
        "get service clickhouse",
    ] {
        let fake = Fake {
            stack: stack.clone(),
            images: images.clone(),
            calls: Default::default(),
            failure: Some(failure),
        };
        let _guard = fake.install();
        assert!(runtime::run("install", &stack, &images).is_err());
        assert!(!fake.calls.borrow().iter().any(|c| c.starts_with("helm")));
    }
}
#[test]
fn preflight_is_read_only_status_requires_anonymous_denial() {
    let (stack, images) = fixtures();
    let fake = Fake {
        stack: stack.clone(),
        images: images.clone(),
        calls: Default::default(),
        failure: None,
    };
    let _guard = fake.install();
    assert_eq!(
        runtime::run("preflight", &stack, &images).unwrap()["changes_made"],
        false
    );
    assert!(!fake.calls.borrow().iter().any(|c| c.starts_with("helm")));
    FORWARD_ORIGIN.with(|h| *h.borrow_mut() = Some(server(vec![(200, None)])));
    assert!(runtime::run("status", &stack, &images).is_err());
}
#[test]
fn snapshots_validate_class_and_claims_before_apply() {
    let (stack, images) = fixtures();
    let fake = Fake {
        stack: stack.clone(),
        images,
        calls: Default::default(),
        failure: None,
    };
    let _guard = fake.install();
    let report = snapshot::run(
        &stack,
        true,
        text(&stack["cluster"], "kube_context").unwrap(),
    )
    .unwrap();
    assert_eq!(report["snapshots_ready"], 6);
    let calls = fake.calls.borrow();
    let apply = calls.iter().position(|c| c.contains("apply -f")).unwrap();
    assert_eq!(
        calls[..apply]
            .iter()
            .filter(|c| c.contains("get pvc"))
            .count(),
        6
    );
    assert_eq!(
        calls[apply + 1..]
            .iter()
            .filter(|c| c.contains(" wait "))
            .count(),
        6
    );
}
#[test]
fn snapshot_failed_pvc_does_not_apply() {
    let (stack, images) = fixtures();
    let fake = Fake {
        stack: stack.clone(),
        images,
        calls: Default::default(),
        failure: Some("get pvc data-signals"),
    };
    let _guard = fake.install();
    assert!(
        snapshot::run(
            &stack,
            true,
            text(&stack["cluster"], "kube_context").unwrap()
        )
        .is_err()
    );
    assert!(!fake.calls.borrow().iter().any(|c| c.contains("apply -f")));
}
#[test]
fn public_address_checks_global_identity_and_exact_dns() {
    let (mut stack, images) = fixtures();
    stack["public_adam"]["static_ip_name"] = json!("adam-public");
    stack["public_adam"]["host"] = json!("127.0.0.1");
    let fake = Fake {
        stack: stack.clone(),
        images,
        calls: Default::default(),
        failure: None,
    };
    let _guard = fake.install();
    public_address(&stack).unwrap();
    stack["public_adam"]["host"] = json!("127.0.0.2");
    assert!(public_address(&stack).is_err());
}
fn pair_inputs() -> (Value, Value, Value) {
    (
        serde_json::from_str(include_str!("../../tests/fixtures/cluster/pair-stack.json")).unwrap(),
        serde_json::from_str(include_str!(
            "../../../../distribution/images.lock.example.json"
        ))
        .unwrap(),
        serde_json::from_str(include_str!(
            "../../tests/fixtures/cluster/pair-environment.json"
        ))
        .unwrap(),
    )
}
fn pair_responses(
    stack: &Value,
    images: &Value,
    envs: &Value,
    manifest: &Value,
) -> std::collections::BTreeMap<String, Value> {
    let mut map = std::collections::BTreeMap::new();
    for desired in edge::render(stack).unwrap()["items"].as_array().unwrap() {
        let mut current = desired.clone();
        current["metadata"]["resourceVersion"] = json!("version-1");
        if current["kind"] == "ManagedCertificate" {
            current["status"] = json!({"certificateStatus":"Active"});
        }
        if current["kind"] == "Ingress" {
            current["status"] = json!({"loadBalancer":{"ingress":[{"ip":"127.0.0.1"}]}});
        }
        map.insert(
            format!(
                "{} {}",
                text(desired, "kind").unwrap(),
                text(&desired["metadata"], "name").unwrap()
            ),
            current,
        );
    }
    for name in ["adam", "adam-runs"] {
        map.insert(format!("secret {name}-env"), encoded(&envs[name]));
    }
    let mut state = manifest["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["kind"] == "StatefulSet")
        .unwrap()
        .clone();
    state["metadata"]["uid"] = json!("owned-uid");
    state["metadata"]["generation"] = json!(5);
    state["status"] = json!({"readyReplicas":1,"observedGeneration":5,"currentRevision":"revision","updateRevision":"revision"});
    let mut pod = json!({"metadata":{"ownerReferences":[{"apiVersion":"apps/v1","kind":"StatefulSet","name":"adam","uid":"owned-uid","controller":true,"blockOwnerDeletion":true}],"labels":{"controller-revision-hash":"revision"}},"spec":state["spec"]["template"]["spec"],"status":{"phase":"Running","containerStatuses":[{"name":"adam","ready":true,"imageID":images["components"]["adam"]["image"]},{"name":"adam-runs","ready":true,"imageID":images["components"]["adam-runs"]["image"]}]}});
    pod["spec"]["volumes"] = json!([{"name":"data","persistentVolumeClaim":{"claimName":"data-adam-0"}},{"name":"runs-data","persistentVolumeClaim":{"claimName":"runs-data-adam-0"}}]);
    map.insert("statefulset adam".into(), state.clone());
    map.insert("StatefulSet adam".into(), state);
    map.insert("pod adam-0".into(), pod);
    for doc in manifest["items"].as_array().unwrap() {
        if doc["kind"] == "Service" {
            map.insert("service adam-private".into(), doc.clone());
        }
        map.entry(format!(
            "{} {}",
            text(doc, "kind").unwrap(),
            text(&doc["metadata"], "name").unwrap()
        ))
        .or_insert(doc.clone());
    }
    map
}
fn pair_hook(
    manifest: &Value,
    resources: std::collections::BTreeMap<String, Value>,
    calls: Rc<RefCell<Vec<String>>>,
) -> Hooks {
    let mut raw = Vec::new();
    for doc in manifest["items"].as_array().unwrap() {
        if doc["kind"] == "Service" {
            continue;
        }
        let mut d = doc.clone();
        if d["kind"] == "NetworkPolicy" {
            d["metadata"]["name"] = json!("adam-ingress");
        }
        raw.push(d.to_string());
    }
    let raw = raw.join("\n---\n");
    COMMAND_HOOK.with(|h|*h.borrow_mut()=Some(Box::new(move|program,args,input|{let call=format!("{program} {}",args.join(" "));calls.borrow_mut().push(call);if program=="helm"{return Ok(raw.clone());}
if program=="gcloud"{assert!(args.iter().any(|s|s.starts_with("--project=")));return Ok(json!({"name":"adam-public","address":"127.0.0.1","addressType":"EXTERNAL","ipVersion":"IPV4","networkTier":"PREMIUM","status":"IN_USE"}).to_string());}assert_eq!(program,"kubectl");assert!(args.contains(&"--context"));if args.contains(&"patch"){let patch:Value=serde_json::from_str(input.unwrap()).unwrap();assert_eq!(patch[0]["op"],"test");assert_eq!(patch[0]["value"],"version-1");assert_eq!(patch[1]["value"]["hamster.system/adam-edge-bootstrap"],"closed");assert_eq!(patch[2]["path"],"/spec/selector");return Ok("patched".into());}
if args.contains(&"apply"){let value:Value=serde_json::from_str(input.unwrap()).unwrap();assert!(!value["items"].as_array().unwrap().iter().any(|d|d["kind"]=="Ingress"||(d["kind"]=="Service"&&d["metadata"]["name"]=="adam")));return Ok("applied".into());}
if args.contains(&"rollout"){return Ok("ready".into());}let at=args.iter().position(|v|*v=="get").unwrap();let key=format!("{} {}",args[at+1],args[at+2]);resources.get(&key).map(Value::to_string).ok_or_else(||anyhow::anyhow!("unexpected pair resource {key}"))})));
    RESOLVED_ADDRESSES
        .with(|h| *h.borrow_mut() = Some(BTreeSet::from(["127.0.0.1".parse().unwrap()])));
    Hooks
}
fn valid_login(stack: &Value) -> String {
    let mut url = url::Url::parse("https://accounts.google.com/o/oauth2/v2/auth").unwrap();
    url.query_pairs_mut().extend_pairs([
        (
            "client_id",
            text(&stack["public_adam"], "oidc_audience").unwrap(),
        ),
        (
            "redirect_uri",
            &format!(
                "https://{}/auth/callback",
                text(&stack["public_adam"], "host").unwrap()
            ),
        ),
        ("response_type", "code"),
        ("scope", "openid"),
        ("code_challenge_method", "S256"),
        ("state", &"s".repeat(32)),
        ("nonce", &"n".repeat(32)),
        ("code_challenge", &"c".repeat(32)),
    ]);
    url.into()
}
#[test]
fn pair_deploy_and_attach_require_reviewed_runtime_and_private_canary() {
    let (s, i, e) = pair_inputs();
    let manifest = pair::render(&s, &i, &e).unwrap();
    let resources = pair_responses(&s, &i, &e, &manifest);
    let calls = Rc::new(RefCell::new(Vec::new()));
    let _hook = pair_hook(&manifest, resources, calls.clone());
    assert_eq!(
        pair::deploy(&s, &i, &e).unwrap()["public_edge_opened"],
        false
    );
    let mut replies = vec![(401, None); 4];
    replies.push((303, Some(valid_login(&s))));
    FORWARD_ORIGIN.with(|h| *h.borrow_mut() = Some(server(replies)));
    assert_eq!(pair::attach(&s, &i, &e).unwrap()["edge_attached"], true);
    assert!(
        calls
            .borrow()
            .last()
            .unwrap()
            .contains("patch service adam --type=json")
    );
}
#[test]
fn failed_pair_canary_or_runtime_never_opens_edge() {
    let (s, i, e) = pair_inputs();
    let manifest = pair::render(&s, &i, &e).unwrap();
    let resources = pair_responses(&s, &i, &e, &manifest);
    for drift in [false, true] {
        let mut current = resources.clone();
        if drift {
            current.get_mut("pod adam-0").unwrap()["status"]["containerStatuses"][0]["ready"] =
                json!(false);
        }
        let calls = Rc::new(RefCell::new(Vec::new()));
        let _hook = pair_hook(&manifest, current, calls.clone());
        if !drift {
            FORWARD_ORIGIN.with(|h| *h.borrow_mut() = Some(server(vec![(200, None)])));
        }
        assert!(pair::attach(&s, &i, &e).is_err());
        assert!(!calls.borrow().iter().any(|c| c.contains("patch service")));
    }
}
#[test]
fn edge_prepare_creates_only_missing_and_rejects_live_service() {
    let (s, _, _) = pair_inputs();
    let manifest = edge::render(&s).unwrap();
    for live in [false, true] {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let capture = calls.clone();
        let desired = manifest.clone();
        COMMAND_HOOK.with(|h|*h.borrow_mut()=Some(Box::new(move|p,a,input|{capture.borrow_mut().push(format!("{p} {}",a.join(" ")));if p=="gcloud"{return Ok(json!({"name":"adam-public","address":"127.0.0.1","addressType":"EXTERNAL","ipVersion":"IPV4","networkTier":"PREMIUM","status":"RESERVED"}).to_string());}
if a.contains(&"create"){let m:Value=serde_json::from_str(input.unwrap()).unwrap();assert_eq!(m["items"].as_array().unwrap().len(),3);return Ok("created".into());}let id=a[a.iter().position(|v|*v=="get").unwrap()+1];if id=="service/adam"{let mut service=desired["items"][3].clone();if live{service["spec"]["selector"]=json!({"app":"live"});}return Ok(service.to_string());}Ok(String::new())})));
        RESOLVED_ADDRESSES
            .with(|h| *h.borrow_mut() = Some(BTreeSet::from(["127.0.0.1".parse().unwrap()])));
        let _guard = Hooks;
        let result = edge::prepare(&s);
        if live {
            assert!(result.is_err());
            assert!(!calls.borrow().iter().any(|c| c.contains(" create ")));
        } else {
            assert_eq!(result.unwrap()["created"], 3);
        }
    }
}

#[test]
fn command_dispatch_preserves_render_and_private_input_validation() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (stack, images, environments) = pair_inputs();
    for (name, value) in [
        ("stack", &stack),
        ("images", &images),
        ("conversation", &environments["adam"]),
        ("runs", &environments["adam-runs"]),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, value.to_string()).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let invoke = |prefix: &[&str]| {
        let mut args = prefix.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for (flag, file) in [
            ("--stack", "stack"),
            ("--images", "images"),
            ("--conversation-env", "conversation"),
            ("--runs-env", "runs"),
        ] {
            args.extend([flag.into(), dir.path().join(file).display().to_string()]);
        }
        run(&args)
    };
    assert!(invoke(&["discovery", "render"]).is_ok());
    assert!(invoke(&["edge", "render"]).is_ok());
    assert!(invoke(&["snapshot"]).is_ok());
    for prefix in [
        vec!["discovery", "unknown"],
        vec!["edge", "unknown"],
        vec!["unknown"],
    ] {
        assert!(invoke(&prefix).is_err());
    }
    assert!(run(&[]).is_err());
    assert!(run(&["render".into(), "--stack".into()]).is_err());
    std::fs::set_permissions(
        dir.path().join("conversation"),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    assert!(invoke(&["discovery", "render"]).is_err());
    let (stack, images) = fixtures();
    std::fs::write(dir.path().join("stack"), stack.to_string()).unwrap();
    std::fs::write(dir.path().join("images"), images.to_string()).unwrap();
    assert!(invoke(&["render"]).is_ok());
    std::fs::write(dir.path().join("images"), "not JSON").unwrap();
    assert!(invoke(&["render"]).is_err());
    std::fs::write(dir.path().join("stack"), "not JSON").unwrap();
    assert!(invoke(&["render"]).is_err());
}

#[test]
fn github_sync_config_is_optional_and_validates_repository_refs_and_credentials() {
    assert!(secrets::releases(&releases()).is_ok());
    let github = json!({"repository":"owner/repo", "base_branch":"main", "credential_env":"RELEASES_GITHUB_TOKEN", "enabled":false});
    let mut configured = releases();
    configured["projects"][0]["github"] = github.clone();
    assert!(secrets::releases(&configured).is_ok());
    for invalid in [
        json!({"repository":"https://token@github.com/owner/repo"}),
        json!({"repository":"owner/../repo"}),
        json!({"base_branch":"main..other"}),
        json!({"base_branch":"refs/heads/main"}),
        json!({"credential_env":"token-value-with-dashes"}),
        json!({"enabled":"false"}),
        json!({"token":"private-secret"}),
    ] {
        let mut bad = configured.clone();
        bad["projects"][0]["github"]
            .as_object_mut()
            .unwrap()
            .extend(invalid.as_object().unwrap().clone());
        assert!(secrets::releases(&bad).is_err(), "{invalid}");
    }
}

#[test]
fn enabled_github_sync_requires_its_declared_secret_without_exposing_values() {
    let mut configured = releases();
    configured["projects"][0]["github"] = json!({"repository":"owner/repo", "base_branch":"main", "credential_env":"RELEASES_GITHUB_TOKEN", "enabled":true});
    assert!(secrets::github_credentials(&configured, &json!({})).is_err());
    assert!(
        secrets::github_credentials(&configured, &json!({"RELEASES_GITHUB_TOKEN":""})).is_err()
    );
    assert!(
        secrets::github_credentials(
            &configured,
            &json!({"RELEASES_GITHUB_TOKEN":"private-token"})
        )
        .is_ok()
    );
    assert!(
        secrets::github_credentials(
            &configured,
            &json!({"RELEASES_GITHUB_TOKEN":"token\nheader"})
        )
        .is_err()
    );
    configured["projects"][0]["github"]["enabled"] = json!(false);
    assert!(secrets::github_credentials(&configured, &json!({})).is_ok());
}
