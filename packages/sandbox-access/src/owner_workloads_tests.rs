use crate::test_fixture::{Fixture, fixture, mint};
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::Value;
use tower::ServiceExt;

const OWNER: &str = "tenant:tenant-a:owner";

/// The fixture tenant, enrolled with a lifecycle owner as every tenant now is.
async fn with_owner() -> Fixture {
    let fixture = fixture().await;
    let store = &fixture.app.store;
    let mut registration = store
        .registration("tenant-a")
        .expect("registration")
        .expect("enrolled tenant");
    registration.owner_subject = Some(OWNER.into());
    store
        .register_identity("tenant-a", &registration)
        .expect("owner registration");
    let mut binding = store
        .binding("tenant-a")
        .expect("binding")
        .expect("published binding");
    binding.owner_principal = Some(
        system_identity::Principal::new(&fixture.app.config.issuer, OWNER)
            .expect("owner principal")
            .gateway_subject(),
    );
    store.publish(binding).expect("owner binding");
    fixture
}

async fn refresh(fixture: &Fixture, token: Option<&str>) -> (StatusCode, Value) {
    let mut request = Request::builder().method("POST").uri("/v1/owner/workloads");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let response = crate::router(fixture.app.clone())
        .oneshot(request.body(Body::empty()).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let body = to_bytes(response.into_body(), 65536).await.expect("body");
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

async fn template_version(fixture: &Fixture, template: &str) -> (String, String) {
    let templates = fixture.state.templates.lock().await;
    let template = &templates[&format!("tenant-a/{template}")];
    let image = template
        .spec
        .as_ref()
        .and_then(|spec| spec.workload.as_ref())
        .expect("workload")
        .image
        .clone();
    let version = template
        .metadata
        .as_ref()
        .expect("metadata")
        .resource_version
        .to_string();
    (image, version)
}

#[tokio::test]
async fn only_the_enrolled_owner_reads_its_workloads() {
    let fixture = with_owner().await;
    assert_eq!(refresh(&fixture, None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(
        refresh(
            &fixture,
            Some(&mint(&fixture.state, "tenant:tenant-b:owner"))
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    // The runtime principal (the preview's identity) never converges owner templates.
    assert_eq!(
        refresh(&fixture, Some(&fixture.token)).await.0,
        StatusCode::FORBIDDEN
    );
    assert!(fixture.state.templates.lock().await.is_empty());
}

#[tokio::test]
async fn a_changed_owner_image_is_converged_and_reported_with_its_version() {
    let mut fixture = with_owner().await;
    let token = mint(&fixture.state, OWNER);
    let (status, first) = refresh(&fixture, Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["tenant_id"], "tenant-a");
    let placements = fixture.app.config.owner_placements.clone();
    let owners = first["owner_workloads"]
        .as_array()
        .expect("owner workloads");
    assert_eq!(owners.len(), placements.len());
    for placement in &placements {
        let (image, version) = template_version(&fixture, &placement.template).await;
        assert_eq!(image, placement.image);
        assert!(owners.contains(&serde_json::json!({
            "sandbox_image": image,
            "workload_template": placement.template,
            "workload_template_version": version,
        })));
    }

    // A release replaces the thread image only; access restarts with it.
    let thread = &placements[0].template;
    let mut config = fixture.app.config.as_ref().clone();
    config.owner_placements[0].image = format!(
        "registry.example/team/dashboard/next@sha256:{}",
        "f".repeat(64)
    );
    let next = config.owner_placements[0].image.clone();
    fixture.app.config = std::sync::Arc::new(config);
    // A replaced template is a new object; give the fixture a distinct version.
    fixture
        .state
        .templates
        .lock()
        .await
        .get_mut(&format!("tenant-a/{}", placements[1].template))
        .and_then(|template| template.metadata.as_mut())
        .expect("workspace template")
        .resource_version = 9;
    let (status, second) = refresh(&fixture, Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let (image, version) = template_version(&fixture, thread).await;
    assert_eq!(image, next);
    assert_eq!(
        second["owner_workloads"],
        serde_json::json!([
            {"sandbox_image": next, "workload_template": thread, "workload_template_version": version},
            {"sandbox_image": placements[1].image, "workload_template": placements[1].template,
             "workload_template_version": "9"},
        ])
    );
}

const REPOSITORY: &str = "registry.example/team/dashboard";

fn track_images(digit: char) -> serde_json::Value {
    serde_json::json!({"docker": {
        "thread-minion": format!("{REPOSITORY}/thread-minion-kata@sha256:{}", digit.to_string().repeat(64)),
        "team-workspace": format!("{REPOSITORY}/team-workspace-kata@sha256:{}", digit.to_string().repeat(64)),
    }})
}

async fn assign(
    fixture: &Fixture,
    tenant: &str,
    token: &str,
    images: &Value,
) -> (StatusCode, Value) {
    put(fixture, "owner-images", tenant, token, images).await
}

async fn put(
    fixture: &Fixture,
    route: &str,
    tenant: &str,
    token: &str,
    body: &Value,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("PUT")
        .uri(format!("/v1/tenants/{tenant}/workspace/{route}"))
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(body).expect("body")))
        .expect("request");
    let response = crate::router(fixture.app.clone())
        .oneshot(request)
        .await
        .expect("response");
    let status = response.status();
    let body = to_bytes(response.into_body(), 65536).await.expect("body");
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

fn with_ceiling(fixture: &mut Fixture) {
    let mut config = fixture.app.config.as_ref().clone();
    config.owner_image_repository = Some(REPOSITORY.into());
    fixture.app.config = std::sync::Arc::new(config);
}

#[tokio::test]
async fn a_tenant_runs_the_owner_images_of_its_own_track() {
    let mut fixture = with_owner().await;
    with_ceiling(&mut fixture);
    let provisioner = crate::provision::local_provisioner_tests::google_token(&fixture).await;
    let images = track_images('d');
    let (status, assigned) = assign(&fixture, "tenant-a", &provisioner, &images).await;
    assert_eq!(status, StatusCode::OK, "{assigned}");
    assert_eq!(assigned["tenant_id"], "tenant-a");
    for template in ["thread-minion", "team-workspace"] {
        let (image, version) = template_version(&fixture, template).await;
        assert_eq!(image, images["docker"][template]);
        assert!(
            assigned["owner_workloads"]
                .as_array()
                .expect("owners")
                .contains(&serde_json::json!({
                    "sandbox_image": image, "workload_template": template,
                    "workload_template_version": version,
                }))
        );
    }
    // The owner's own refresh and every later placement keep the tenant's images,
    // not the operator images.
    let (status, refreshed) = refresh(&fixture, Some(&mint(&fixture.state, OWNER))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(refreshed["owner_workloads"], assigned["owner_workloads"]);
    assert_eq!(
        fixture.app.store.owner_images("tenant-a").expect("store"),
        Some(serde_json::from_value(images).expect("stored images"))
    );
    // The next release of the tenant's track replaces them in place.
    let next = track_images('e');
    assert_eq!(
        assign(&fixture, "tenant-a", &provisioner, &next).await.0,
        StatusCode::OK
    );
    assert_eq!(
        template_version(&fixture, "thread-minion").await.0,
        next["docker"]["thread-minion"]
    );
}

#[tokio::test]
async fn tenant_owner_images_stay_inside_the_operator_ceiling() {
    let mut fixture = with_owner().await;
    let provisioner = crate::provision::local_provisioner_tests::google_token(&fixture).await;
    // Without an operator repository ceiling no tenant may choose images.
    assert_eq!(
        assign(&fixture, "tenant-a", &provisioner, &track_images('d'))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    with_ceiling(&mut fixture);
    let mut outside = track_images('d');
    outside["docker"]["thread-minion"] = serde_json::json!(format!(
        "registry.example/other/repo/thread-minion@sha256:{}",
        "d".repeat(64)
    ));
    assert_eq!(
        assign(&fixture, "tenant-a", &provisioner, &outside).await.0,
        StatusCode::BAD_REQUEST
    );
    let mut tagged = track_images('d');
    tagged["docker"]["team-workspace"] =
        serde_json::json!(format!("{REPOSITORY}/team-workspace:latest"));
    assert_eq!(
        assign(&fixture, "tenant-a", &provisioner, &tagged).await.0,
        StatusCode::BAD_REQUEST
    );
    let mut missing = track_images('d');
    missing["docker"]
        .as_object_mut()
        .expect("docker")
        .remove("team-workspace");
    assert_eq!(
        assign(&fixture, "tenant-a", &provisioner, &missing).await.0,
        StatusCode::BAD_REQUEST
    );
    // Only the provisioner assigns them, and only to an enrolled tenant.
    assert_eq!(
        assign(
            &fixture,
            "tenant-a",
            &mint(&fixture.state, OWNER),
            &track_images('d')
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        assign(&fixture, "tenant-b", &provisioner, &track_images('d'))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert!(fixture.state.templates.lock().await.is_empty());
    assert_eq!(
        fixture.app.store.owner_images("tenant-a").expect("store"),
        None
    );
}

/// The operator's policy for both owner templates in the fixture.
const OPERATOR_POLICY: &str = "version: 1\n";

/// A release's thread policy: one registry rule the operator's policy lacks.
fn release_policy(host: &str) -> String {
    format!(
        "version: 1\nnetwork_policies:\n  npm_registry:\n    name: npm_registry\n    binaries:\n      - path: /usr/local/bin/node\n    endpoints:\n      - host: {host}\n        port: 443\n        protocol: rest\n        access: read-only\n        enforcement: enforce\n"
    )
}

fn release_policies(thread: &[&str], workspace: &[&str]) -> Value {
    serde_json::json!({"standard": {"thread-minion": thread, "team-workspace": workspace}})
}

/// The fixture with the normal runtime the owner policies apply to.
fn with_normal_runtime(fixture: &mut Fixture) {
    let mut config = fixture.app.config.as_ref().clone();
    config.standard_runtime = Some(crate::runtime::StandardRuntime {
        gateway_endpoint: fixture.standard_endpoint.clone(),
        sandbox_image: config.sandbox_image.clone(),
        sandbox_resource_profile: config.sandbox_resource_profile,
        owner_placements: config.owner_placements.clone(),
        owner_policies: config.owner_policies.clone(),
    });
    fixture.app.config = std::sync::Arc::new(config);
}

/// Whether Access admits the tenant's owner placing `template` on the normal
/// runtime with `policy`, exactly as the forwarding proxy decides.
fn admits(fixture: &Fixture, tenant: &str, template: &str, policy: &str) -> bool {
    use crate::proto::openshell::{
        datamodel::v1::{WorkspaceSelector, workspace_selector},
        v1::{CreateSandboxRequest, SandboxSpec},
    };
    use prost::Message;
    let app = fixture
        .app
        .for_tenant(tenant)
        .expect("tenant configuration");
    let config = app
        .config
        .for_runtime(crate::runtime::Runtime::Standard)
        .expect("normal runtime");
    let policy = system_sandbox_placement_policy::SandboxPolicy::parse(policy)
        .expect("policy")
        .canonical();
    let request = CreateSandboxRequest {
        workspace_scope: Some(WorkspaceSelector {
            selection: Some(workspace_selector::Selection::Workspace("mine".into())),
        }),
        name: "tm-0123456789ab".into(),
        workload_template: template.into(),
        spec: Some(SandboxSpec {
            policy: Some(Message::decode(policy.as_slice()).expect("policy message")),
            command: vec!["/usr/local/bin/system-minion-entry".into()],
            ..Default::default()
        }),
        ..Default::default()
    }
    .encode_to_vec();
    crate::policy::Policy::for_caller(
        "CreateSandbox",
        "mine",
        crate::store::Caller::Owner,
        None,
        crate::policy::OwnerRules::from_config(&config),
    )
    .expect("owner placement policy")
    .accept(&request)
    .is_ok()
}

#[tokio::test]
async fn a_tenants_release_policies_are_accepted_beside_the_operators_for_that_tenant_only() {
    let mut fixture = with_owner().await;
    with_normal_runtime(&mut fixture);
    crate::test_fixture::register(&fixture, "tenant-b");
    let provisioner = crate::provision::local_provisioner_tests::google_token(&fixture).await;
    let (release, applied) = (
        release_policy("registry.npmjs.org"),
        release_policy("registry.yarnpkg.com"),
    );
    let (release, applied) = (release.as_str(), applied.as_str());
    assert!(!admits(&fixture, "tenant-a", "thread-minion", release));

    // The release's set and the one the owner still runs, until it rolls.
    let policies = release_policies(&[release, applied], &[OPERATOR_POLICY]);
    let (status, body) = put(
        &fixture,
        "owner-policies",
        "tenant-a",
        &provisioner,
        &policies,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        serde_json::json!({"tenant_id": "tenant-a", "owner_policies": policies})
    );
    for policy in [release, applied] {
        assert!(admits(&fixture, "tenant-a", "thread-minion", policy));
        // A policy is accepted for its own template only.
        assert!(!admits(&fixture, "tenant-a", "team-workspace", policy));
        // Another tenant is still refused with it.
        assert!(!admits(&fixture, "tenant-b", "thread-minion", policy));
    }
    // The operator's policies still pass, for both tenants.
    for tenant in ["tenant-a", "tenant-b"] {
        for template in ["thread-minion", "team-workspace"] {
            assert!(admits(&fixture, tenant, template, OPERATOR_POLICY));
        }
    }
    // Each assignment replaces the tenant's previous set: after the owner rolls,
    // the policy it ran before is no longer accepted.
    let rolled = release_policies(&[release], &[OPERATOR_POLICY]);
    assert_eq!(
        put(
            &fixture,
            "owner-policies",
            "tenant-a",
            &provisioner,
            &rolled
        )
        .await
        .0,
        StatusCode::OK
    );
    assert!(admits(&fixture, "tenant-a", "thread-minion", release));
    assert!(!admits(&fixture, "tenant-a", "thread-minion", applied));
    assert_eq!(
        fixture.app.store.owner_policies("tenant-a").expect("store"),
        Some(serde_json::from_value(rolled).expect("stored policies"))
    );
    assert_eq!(
        fixture.app.store.owner_policies("tenant-b").expect("store"),
        None
    );
}

#[tokio::test]
async fn tenant_owner_policies_are_refused_unless_readable_and_shaped_as_the_owner_templates() {
    let mut fixture = with_owner().await;
    let provisioner = crate::provision::local_provisioner_tests::google_token(&fixture).await;
    let release = release_policy("registry.npmjs.org");
    let release = release.as_str();
    let valid = release_policies(&[release], &[release]);
    let refusal = |code: &str| serde_json::json!({"error": {"code": code, "message": code}});
    let outside = refusal("owner_policies_outside_operator_templates");
    // Without the normal runtime there is no standard policy to add to.
    assert_eq!(
        put(&fixture, "owner-policies", "tenant-a", &provisioner, &valid).await,
        (StatusCode::BAD_REQUEST, outside.clone())
    );
    with_normal_runtime(&mut fixture);
    let three = release_policies(&[release, release, release], &[release]);
    let none = release_policies(&[], &[release]);
    let mut missing = valid.clone();
    missing["standard"]
        .as_object_mut()
        .expect("standard")
        .remove("team-workspace");
    let mut foreign = valid.clone();
    foreign["standard"]["snapshot-builder"] = serde_json::json!([release]);
    for shape in [&three, &none, &missing, &foreign] {
        assert_eq!(
            put(&fixture, "owner-policies", "tenant-a", &provisioner, shape).await,
            (StatusCode::BAD_REQUEST, outside.clone()),
            "{shape}"
        );
    }
    // A policy that does not parse, such as one with a field the placement
    // policy does not know, has its own code so the provisioner keeps its last set.
    for unreadable in [
        "version: 1\nnetwork_middlewares: {}\n",
        "version: 2\n",
        "not: [yaml",
    ] {
        let policies = release_policies(&[release, unreadable], &[release]);
        assert_eq!(
            put(
                &fixture,
                "owner-policies",
                "tenant-a",
                &provisioner,
                &policies
            )
            .await,
            (StatusCode::BAD_REQUEST, refusal("owner_policy_unreadable")),
            "{unreadable}"
        );
    }
    let mut unknown = valid.clone();
    unknown["docker"] = serde_json::json!({});
    assert_eq!(
        put(
            &fixture,
            "owner-policies",
            "tenant-a",
            &provisioner,
            &unknown
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    // Only the provisioner assigns them, and only to an enrolled tenant.
    assert_eq!(
        put(
            &fixture,
            "owner-policies",
            "tenant-a",
            &mint(&fixture.state, OWNER),
            &valid
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        put(&fixture, "owner-policies", "tenant-b", &provisioner, &valid).await,
        (StatusCode::CONFLICT, refusal("workspace_not_enrolled"))
    );
    assert_eq!(
        fixture.app.store.owner_policies("tenant-a").expect("store"),
        None
    );
    assert!(!admits(&fixture, "tenant-a", "thread-minion", release));
}

#[tokio::test]
async fn removing_a_tenant_deletes_its_owner_policies() {
    let mut fixture = with_owner().await;
    with_normal_runtime(&mut fixture);
    let provisioner = crate::provision::local_provisioner_tests::google_token(&fixture).await;
    let release = release_policy("registry.npmjs.org");
    let policies = release_policies(&[release.as_str()], &[release.as_str()]);
    assert_eq!(
        put(
            &fixture,
            "owner-policies",
            "tenant-a",
            &provisioner,
            &policies
        )
        .await
        .0,
        StatusCode::OK
    );
    let file = policies_file(&fixture);
    assert!(file.exists(), "stored in its own file");
    // Never a field of the owner images record.
    assert_eq!(
        fixture.app.store.owner_images("tenant-a").expect("store"),
        None
    );
    fixture
        .app
        .store
        .remove("tenant-a")
        .expect("tenant removed");
    assert!(!file.exists());
    assert_eq!(
        fixture.app.store.owner_policies("tenant-a").expect("store"),
        None
    );
}

/// The tenant-a owner policies record in the fixture's state directory.
fn policies_file(fixture: &Fixture) -> std::path::PathBuf {
    use sha2::Digest;
    fixture.app.config.state_dir.join(format!(
        "owner-policies-{}.json",
        hex::encode(sha2::Sha256::digest(b"tenant-a"))
    ))
}

/// Everything logged on this thread while the returned guard lives.
#[derive(Clone, Default)]
struct Logs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("logs").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Logs {
    fn capture() -> (Self, tracing::subscriber::DefaultGuard) {
        let logs = Self::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        (logs, tracing::subscriber::set_default(subscriber))
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("logs")).into_owned()
    }
}

/// Text placed in bad records that must never reach the log.
const MARKER: &str = "MARKER_7f3c";

/// A stored record Access can no longer accept adds nothing and refuses nothing:
/// the tenant is served exactly as with no record, an error names the tenant
/// and the reason's `class` once until the record loads again, never the record's
/// text, and the provisioner's next good assignment applies again.
async fn a_bad_record_leaves_the_operators_policies(record: &[u8], class: &str) {
    let mut fixture = with_owner().await;
    with_normal_runtime(&mut fixture);
    let (logs, _guard) = Logs::capture();
    let owner = mint(&fixture.state, OWNER);
    let unassigned = refresh(&fixture, Some(&owner)).await;
    assert_eq!(unassigned.0, StatusCode::OK, "{}", unassigned.1);
    let release = release_policy("registry.npmjs.org");
    std::fs::write(policies_file(&fixture), record).expect("stored record");
    for _ in 0..2 {
        assert_eq!(refresh(&fixture, Some(&owner)).await, unassigned);
        for template in ["thread-minion", "team-workspace"] {
            assert!(admits(&fixture, "tenant-a", template, OPERATOR_POLICY));
        }
        assert!(!admits(&fixture, "tenant-a", "thread-minion", &release));
    }
    let warnings = |text: &str| -> Vec<String> {
        text.lines()
            .filter(|line| line.contains("stored owner policies refused"))
            .map(str::to_owned)
            .collect()
    };
    let text = logs.text();
    let warned = warnings(&text);
    assert_eq!(warned.len(), 1, "{text}");
    let warning = &warned[0];
    assert!(
        warning.contains("ERROR") && warning.contains("tenant=tenant-a"),
        "{warning}"
    );
    // The reason's class, never the record's text.
    assert!(
        !warning.contains(MARKER)
            && !warning.contains("registry.npmjs.org")
            && !warning.contains("version"),
        "{warning}"
    );
    assert!(warning.contains(&format!("reason={class}")), "{warning}");

    let provisioner = crate::provision::local_provisioner_tests::google_token(&fixture).await;
    let policies = release_policies(&[release.as_str()], &[OPERATOR_POLICY]);
    assert_eq!(
        put(
            &fixture,
            "owner-policies",
            "tenant-a",
            &provisioner,
            &policies
        )
        .await
        .0,
        StatusCode::OK
    );
    assert!(admits(&fixture, "tenant-a", "thread-minion", &release));
    // A record that loaded re-arms the report: the next refusal is reported again.
    std::fs::write(policies_file(&fixture), record).expect("stored record");
    assert!(!admits(&fixture, "tenant-a", "thread-minion", &release));
    assert!(!admits(&fixture, "tenant-a", "thread-minion", &release));
    assert_eq!(warnings(&logs.text()).len(), 2);
}

#[tokio::test]
async fn a_stored_record_that_no_longer_validates_leaves_the_operators_policies() {
    // Valid when stored except for one policy a later parser refuses.
    let record = serde_json::json!({"standard": {
        "thread-minion": [
            release_policy("registry.npmjs.org"),
            format!("version: 1\n{MARKER}: {{}}\n"),
        ],
        "team-workspace": [OPERATOR_POLICY],
    }});
    a_bad_record_leaves_the_operators_policies(
        &serde_json::to_vec(&record).expect("record"),
        "record_invalid",
    )
    .await;
}

#[tokio::test]
async fn an_unparsable_stored_record_leaves_the_operators_policies() {
    // Truncated, a policy of the wrong type, and an unknown key: a parser's
    // message would quote the last two.
    let wrong_type = serde_json::json!({"standard": {
        "thread-minion": format!("version: 1\n# {MARKER}\n"),
        "team-workspace": [OPERATOR_POLICY],
    }});
    let unknown_key = serde_json::json!({MARKER: [OPERATOR_POLICY]});
    for record in [
        b"{\"standard\": ".to_vec(),
        serde_json::to_vec(&wrong_type).expect("record"),
        serde_json::to_vec(&unknown_key).expect("record"),
    ] {
        a_bad_record_leaves_the_operators_policies(&record, "record_unparsable").await;
    }
}
