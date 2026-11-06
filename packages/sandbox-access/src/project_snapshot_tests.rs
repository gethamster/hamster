use super::*;
use crate::{
    config::{OwnerPlacement, ProjectPlacement, test_project_placement},
    runtime::{Runtime, StandardRuntime},
};
use serde_json::json;

/// Derived from the fixture's `registry.example/team/dashboard/thread-minion@sha256:…`.
const REGISTRY: &str = "registry.example/team/snapshots";

const TENANT: &str = "tenant-a";
const PROJECT: Uuid = Uuid::from_u128(0x0123_4567_89ab_4def_8123_4567_89ab_cdef);

/// The only repository `TENANT` may record for `PROJECT` under `REGISTRY`.
fn own_repository() -> String {
    format!("{REGISTRY}/{TENANT}/{PROJECT}")
}

fn own_template() -> String {
    ProjectPlacement::template_for(PROJECT)
}

fn hex(digit: char) -> String {
    digit.to_string().repeat(64)
}

/// The fixture configuration as is: no operator snapshot input.
async fn config() -> Config {
    let fixture = crate::test_fixture::fixture().await;
    let config = fixture.app.config.as_ref().clone();
    assert_eq!(config.snapshot_registry, None);
    config
}

fn thread_image(config: &Config) -> &str {
    &config.owner_placements[0].image
}

/// A snapshot built on `config`'s current thread-minion image.
fn ready(config: &Config) -> StudioSnapshot {
    StudioSnapshot {
        project: PROJECT,
        image: format!("{}@sha256:{}", own_repository(), hex('1')),
        base_image: thread_image(config).to_owned(),
    }
}

#[tokio::test]
async fn an_accepted_record_is_served_with_the_thread_resources() {
    let config = config().await;
    config.validate().expect("valid snapshot registry");
    let (template, snapshot) = (own_template(), ready(&config));
    let placement = config
        .placement_with(&template, TENANT, Some(&snapshot))
        .expect("project placement");
    let thread = config.placement(THREAD_TEMPLATE).expect("thread placement");
    assert_eq!(
        (placement.template, placement.image, placement.resources),
        (template.as_str(), snapshot.image.as_str(), thread.resources)
    );
    // The base matches by digest, whichever repository names it.
    let mirrored = StudioSnapshot {
        base_image: format!("mirror.example/thread@sha256:{}", hex('c')),
        ..snapshot.clone()
    };
    assert_eq!(
        config
            .placement_with(&template, TENANT, Some(&mirrored))
            .expect("placement")
            .image,
        snapshot.image
    );
}

/// Every refused record leaves the template the thread-minion placement.
fn assert_fallback(config: &Config, snapshot: &StudioSnapshot, reason: &str) {
    let template = own_template();
    let placement = config
        .placement_with(&template, TENANT, Some(snapshot))
        .expect("fallback placement");
    assert_eq!(
        (placement.template, placement.image),
        (template.as_str(), thread_image(config)),
        "{reason}"
    );
    assert!(!config.accepts_snapshot(TENANT, snapshot), "{reason}");
}

#[tokio::test]
async fn a_stale_base_falls_back_to_the_thread_image() {
    let config = config().await;
    let snapshot = ready(&config);
    for base in [
        format!("registry.example/thread-minion@sha256:{}", hex('9')),
        format!("sha256:{}", hex('9')),
        "registry.example/thread-minion:latest".to_owned(),
        hex('c'),
        String::new(),
    ] {
        assert_fallback(
            &config,
            &StudioSnapshot {
                base_image: base.clone(),
                ..snapshot.clone()
            },
            &base,
        );
    }
}

#[tokio::test]
async fn an_image_not_pinned_by_digest_falls_back() {
    let config = config().await;
    let snapshot = ready(&config);
    for image in [
        format!("{}:latest", own_repository()),
        own_repository(),
        format!("sha256:{}", hex('1')),
        format!("{}@sha256:{}", own_repository(), "1".repeat(63)),
        format!("{}@sha256:{}", own_repository(), "A".repeat(64)),
        format!("{}@sha512:{}", own_repository(), hex('1')),
        format!("https://{}@sha256:{}", own_repository(), hex('1')),
    ] {
        assert_fallback(
            &config,
            &StudioSnapshot {
                image: image.clone(),
                ..snapshot.clone()
            },
            &image,
        );
    }
}

#[test]
fn the_snapshot_repository_is_the_sibling_of_the_thread_images_parent() {
    let digest = hex('c');
    for (thread, prefix) in [
        (
            format!(
                "us-central1-docker.pkg.dev/oss-foundry/dashboard/thread-minion@sha256:{digest}"
            ),
            Some("us-central1-docker.pkg.dev/oss-foundry/snapshots"),
        ),
        (
            format!("host.example/a/b/dashboard/thread-minion:v1@sha256:{digest}"),
            Some("host.example/a/b/snapshots"),
        ),
        // The sibling would leave the operator's namespace (`host/snapshots` is
        // another owner's on GHCR or Docker Hub), or there is no parent: none.
        (
            format!("localhost:5000/thread-minion:v1@sha256:{digest}"),
            None,
        ),
        (
            format!("host.example/dashboard/thread-minion@sha256:{digest}"),
            None,
        ),
        (format!("ghcr.io/org/thread-minion@sha256:{digest}"), None),
        (format!("thread-minion@sha256:{digest}"), None),
        (format!("sha256:{digest}"), None),
        ("registry.example/thread-minion:latest".to_owned(), None),
    ] {
        assert_eq!(derived_registry(&thread).as_deref(), prefix, "{thread}");
    }
}

#[tokio::test]
async fn only_the_exact_tenant_and_project_repository_is_served() {
    let config = config().await;
    assert_eq!(config.snapshot_prefix().as_deref(), Some(REGISTRY));
    let base = thread_image(&config).to_owned();
    let record = |repository: &str, project: Uuid| StudioSnapshot {
        project,
        image: format!("{repository}@sha256:{}", hex('1')),
        base_image: base.clone(),
    };
    assert!(config.accepts_snapshot(TENANT, &record(&own_repository(), PROJECT)));
    let other_project = Uuid::from_u128(7);
    let upper = own_repository()
        .to_uppercase()
        .replace("REGISTRY.EXAMPLE/TEAM/SNAPSHOTS", REGISTRY);
    let refused = [
        (
            "another tenant",
            format!("{REGISTRY}/tenant-b/{PROJECT}"),
            PROJECT,
        ),
        (
            "another project",
            format!("{REGISTRY}/{TENANT}/{other_project}"),
            PROJECT,
        ),
        (
            "record for another project",
            own_repository(),
            other_project,
        ),
        ("nested", format!("{}/extra", own_repository()), PROJECT),
        ("prefix only", REGISTRY.to_owned(), PROJECT),
        ("tenant only", format!("{REGISTRY}/{TENANT}"), PROJECT),
        (
            "snapshots-evil",
            format!("registry.example/snapshots-evil/{TENANT}/{PROJECT}"),
            PROJECT,
        ),
        (
            "uppercase uuid",
            format!(
                "{REGISTRY}/{TENANT}/{}",
                PROJECT.hyphenated().to_string().to_uppercase()
            ),
            PROJECT,
        ),
        ("uppercase path", upper, PROJECT),
        (
            "simple uuid",
            format!("{REGISTRY}/{TENANT}/{}", PROJECT.simple()),
            PROJECT,
        ),
        (
            "dot dot",
            format!("{REGISTRY}/{TENANT}/../{TENANT}/{PROJECT}"),
            PROJECT,
        ),
        (
            "percent-encoded",
            format!("{REGISTRY}/{TENANT}/%2e%2e/{PROJECT}"),
            PROJECT,
        ),
        (
            "thread image repository",
            "registry.example/thread-minion".to_owned(),
            PROJECT,
        ),
        (
            "other host",
            format!("evil.example/snapshots/{TENANT}/{PROJECT}"),
            PROJECT,
        ),
    ];
    for (reason, repository, project) in refused {
        let record = record(&repository, project);
        assert_fallback(&config, &record, reason);
    }
    // The template must be the record's project's, whoever owns the repository.
    let foreign = ProjectPlacement::template_for(other_project);
    let own = record(&own_repository(), PROJECT);
    let placement = config
        .placement_with(&foreign, TENANT, Some(&own))
        .expect("fallback placement");
    assert_eq!(placement.image, thread_image(&config));
    // Another tenant is refused the same record.
    assert!(!config.accepts_snapshot("tenant-b", &own));
}

#[tokio::test]
async fn an_override_prefix_binds_tenant_and_project_too() {
    let mut config = config().await;
    config.snapshot_registry = Some("reg.example/foo".into());
    let base = thread_image(&config).to_owned();
    let record = |repository: String| StudioSnapshot {
        project: PROJECT,
        image: format!("{repository}@sha256:{}", hex('1')),
        base_image: base.clone(),
    };
    assert!(config.accepts_snapshot(
        TENANT,
        &record(format!("reg.example/foo/{TENANT}/{PROJECT}"))
    ));
    for repository in [
        format!("reg.example/foo/{TENANT}"),
        "reg.example/foo".to_owned(),
        format!("reg.example/foo-evil/{TENANT}/{PROJECT}"),
        format!("reg.example/foo/{TENANT}/{PROJECT}/x"),
        format!("registry.example/snapshots/{TENANT}/{PROJECT}"),
        format!("evil.example/reg.example/foo/{TENANT}/{PROJECT}"),
    ] {
        assert!(
            !config.accepts_snapshot(TENANT, &record(repository.clone())),
            "{repository}"
        );
    }
}

#[tokio::test]
async fn a_thread_image_without_a_repository_path_serves_no_records() {
    let mut config = config().await;
    let snapshot = ready(&config);
    let local = format!("sha256:{}", hex('c'));
    config.owner_placements[0].image = local.clone();
    let snapshot = StudioSnapshot {
        base_image: local,
        ..snapshot
    };
    assert_eq!(config.snapshot_prefix(), None);
    assert_fallback(&config, &snapshot, "local thread image ID, no override");
    config.snapshot_registry = Some(REGISTRY.into());
    assert!(
        config.accepts_snapshot(TENANT, &snapshot),
        "an override serves it"
    );
}

#[tokio::test]
async fn operator_project_placements_win_over_records() {
    let config = config().await;
    let project = uuid::Uuid::new_v4();
    let operator = test_project_placement(project);
    let config = config.with_project_placements(vec![operator.clone()]);
    let snapshot = ready(&config);
    assert!(config.accepts_snapshot(TENANT, &snapshot));
    assert_eq!(
        config
            .placement_with(&operator.template, TENANT, Some(&snapshot))
            .expect("operator placement")
            .image,
        operator.image
    );
}

#[tokio::test]
async fn records_never_change_owner_templates_or_unknown_templates() {
    let config = config().await;
    let snapshot = ready(&config);
    for (template, image) in [
        (THREAD_TEMPLATE, thread_image(&config).to_owned()),
        ("team-workspace", config.owner_placements[1].image.clone()),
    ] {
        assert_eq!(
            config
                .placement_with(template, TENANT, Some(&snapshot))
                .expect("owner placement")
                .image,
            image
        );
    }
    for template in ["system-agent", "snap-XYZ", "snap-0123456789abcd0"] {
        assert!(
            config
                .placement_with(template, TENANT, Some(&snapshot))
                .is_none()
        );
    }
}

/// Each runtime checks a record against its own registry and thread image, so a
/// snapshot built for one runtime's thread image is not served on the other.
#[tokio::test]
async fn each_runtime_verifies_records_against_its_own_profile() {
    let mut config = config().await;
    let normal_thread = OwnerPlacement {
        image: format!(
            "normal.example/team/system/thread-minion@sha256:{}",
            hex('7')
        ),
        ..config.owner_placements[0].clone()
    };
    config.standard_runtime = Some(StandardRuntime {
        gateway_endpoint: "https://normal.example".into(),
        sandbox_image: config.sandbox_image.clone(),
        sandbox_resource_profile: config.sandbox_resource_profile,
        owner_placements: vec![normal_thread.clone()],
        owner_policies: vec![(THREAD_TEMPLATE.into(), config.owner_policies[0].1.clone())],
        project_placements: Vec::new(),
        snapshot_registry: None,
    });
    let docker = config.for_runtime(Runtime::Docker).expect("docker profile");
    let normal = config
        .for_runtime(Runtime::Standard)
        .expect("normal profile");
    let docker_record = ready(&docker);
    let normal_record = StudioSnapshot {
        project: PROJECT,
        image: format!(
            "normal.example/team/snapshots/{TENANT}/{PROJECT}@sha256:{}",
            hex('2')
        ),
        base_image: normal_thread.image.clone(),
    };
    assert_eq!(
        normal.snapshot_prefix().as_deref(),
        Some("normal.example/team/snapshots")
    );
    assert!(docker.accepts_snapshot(TENANT, &docker_record));
    assert!(normal.accepts_snapshot(TENANT, &normal_record));
    assert!(!normal.accepts_snapshot(TENANT, &docker_record));
    assert!(!docker.accepts_snapshot(TENANT, &normal_record));
    // Another runtime's repository is refused even on this runtime's base.
    let crossed = StudioSnapshot {
        base_image: normal_thread.image.clone(),
        ..docker_record
    };
    assert!(!normal.accepts_snapshot(TENANT, &crossed));
}

#[test]
fn malformed_records_fail_the_authorization_and_absent_ones_do_not() {
    let base = format!("sha256:{}", hex('c'));
    for absent in [
        json!({"authorized":true}),
        json!({"authorized":true,"snapshot":null}),
    ] {
        assert_eq!(from_authorization(&absent).expect("no snapshot"), None);
    }
    let record = json!({"project":PROJECT,"image":"registry.example/a@sha256:x","base_image":base});
    assert!(
        from_authorization(&json!({"authorized":true,"snapshot":record}))
            .expect("well formed")
            .is_some()
    );
    for snapshot in [
        json!("registry.example/a@sha256:x"),
        json!({"project":PROJECT,"image":"registry.example/a@sha256:x"}),
        json!({"image":"registry.example/a@sha256:x","base_image":base}),
        json!({"project":"nope","image":"registry.example/a@sha256:x","base_image":base}),
        json!({"project":PROJECT,"image":1,"base_image":base}),
        json!({"project":PROJECT,"image":"registry.example/a@sha256:x","base_image":base,"extra":true}),
        json!({"project":PROJECT,"image":"","base_image":base}),
        json!({"project":PROJECT,"image":"r".repeat(513),"base_image":base}),
        json!([]),
    ] {
        assert!(
            from_authorization(&json!({"authorized":true,"snapshot":snapshot})).is_err(),
            "{snapshot}"
        );
    }
}

#[tokio::test]
async fn only_repository_prefixes_are_valid_snapshot_registries() {
    let config = config().await;
    for registry in [
        "registry.example",
        "localhost:5000/snapshots",
        "us-docker.pkg.dev/project/system_snapshots",
    ] {
        let mut valid = config.clone();
        valid.snapshot_registry = Some(registry.into());
        valid.validate().expect(registry);
    }
    for registry in [
        "",
        "https://registry.example/snapshots",
        "registry.example/snapshots/",
        "/snapshots",
        "registry.example//snapshots",
        "registry.example/snapshots@sha256",
        "Registry.example/snapshots",
        "registry.example/snap shots",
    ] {
        let mut invalid = config.clone();
        invalid.snapshot_registry = Some(registry.into());
        assert!(invalid.validate().is_err(), "{registry:?}");
    }
}

/// The template a placement converges carries the accepted record; a newer record
/// replaces it, and a stale one converges it back to the thread-minion image.
#[tokio::test]
async fn templates_follow_the_current_accepted_record() {
    // The unmodified fixture configuration: the derived prefix, no operator input.
    let fixture = crate::test_fixture::fixture().await;
    let thread = fixture.app.config.owner_placements[0].clone();
    let binding = fixture
        .app
        .store
        .prepare("tenant-a")
        .expect("private fixture binding");
    let template = own_template();
    let key = format!("tenant-a/{template}");
    let image = |fixture: &crate::test_fixture::Fixture| {
        let templates = fixture.state.templates.try_lock().expect("templates");
        templates[&key]
            .spec
            .as_ref()
            .and_then(|spec| spec.workload.clone())
            .map(|workload| (workload.image, workload.resources))
            .expect("workload")
    };
    let first = StudioSnapshot {
        project: PROJECT,
        image: format!("{}@sha256:{}", own_repository(), hex('1')),
        base_image: thread.image.clone(),
    };
    let converge = |snapshot: Option<StudioSnapshot>| {
        let app = fixture.app.clone();
        let binding = binding.clone();
        let template = template.clone();
        async move {
            crate::templates::converge_owner_placement(&app, &binding, &template, snapshot.as_ref())
                .await
                .expect("converged")
        }
    };
    converge(Some(first.clone())).await;
    assert_eq!(
        image(&fixture),
        (first.image.clone(), Some(thread.resources.resources()))
    );
    let second = StudioSnapshot {
        image: format!("{}@sha256:{}", own_repository(), hex('2')),
        ..first.clone()
    };
    converge(Some(second.clone())).await;
    assert_eq!(image(&fixture).0, second.image);
    let stale = StudioSnapshot {
        base_image: format!("sha256:{}", hex('9')),
        ..second
    };
    converge(Some(stale)).await;
    assert_eq!(image(&fixture).0, thread.image);
    converge(None).await;
    assert_eq!(image(&fixture).0, thread.image);
}

/// Access names the template and runtime only for a project placement, and
/// returns Studio's record for it; any other operation ignores a stray record.
#[tokio::test]
async fn authorization_carries_the_project_template_and_returns_its_record() {
    let fixture = crate::test_fixture::fixture().await;
    let binding = fixture
        .app
        .store
        .binding("tenant-a")
        .expect("store")
        .expect("enrolled fixture tenant");
    let context = crate::identity::ContextClaims {
        actor_id: uuid::Uuid::new_v4(),
        organization_id: uuid::Uuid::new_v4(),
        conversation_id: uuid::Uuid::new_v4(),
        operation_id: uuid::Uuid::new_v4(),
        project_id: None,
        external_grant_id: None,
    };
    let template = own_template();
    let operation = crate::policy::Operation {
        action: "create",
        sandbox_ref: "tm-0123456789ab".into(),
        method: "CreateSandbox".into(),
        request_id: None,
        update_profile: None,
        providers: Vec::new(),
        workload_template: Some(template.clone()),
        forward_port: None,
    };
    let record = json!({"project":PROJECT,"image":format!("{}@sha256:{}", own_repository(), hex('1')),"base_image":format!("sha256:{}", hex('c'))});
    *fixture.state.studio_reply.lock().expect("studio") =
        Some(json!({"authorized":true,"thread_id":uuid::Uuid::new_v4(),"snapshot":record}));
    let authorize = |runtime| {
        crate::proxy::authorize(
            &fixture.app,
            &binding,
            &context,
            &operation,
            &fixture.token,
            runtime,
        )
    };
    let snapshot = authorize(Some(Runtime::Docker))
        .await
        .expect("authorized")
        .expect("record");
    assert_eq!(
        serde_json::to_value(&snapshot.image).expect("json"),
        record["image"]
    );
    let body = fixture
        .state
        .studio_bodies
        .lock()
        .expect("studio")
        .pop()
        .expect("request");
    assert_eq!(body["workload_template"], template);
    assert_eq!(body["runtime"], "docker");
    // The periodic recheck of other operations sends neither and ignores the record.
    assert_eq!(authorize(None).await.expect("authorized"), None);
    let body = fixture
        .state
        .studio_bodies
        .lock()
        .expect("studio")
        .pop()
        .expect("request");
    assert!(body.get("workload_template").is_none() && body.get("runtime").is_none());
    // A broken record fails closed; a denial stays a denial.
    *fixture.state.studio_reply.lock().expect("studio") =
        Some(json!({"authorized":true,"snapshot":{"image":"x"}}));
    assert!(authorize(Some(Runtime::Docker)).await.is_err());
    *fixture.state.studio_reply.lock().expect("studio") =
        Some(json!({"authorized":false,"snapshot":record}));
    assert!(authorize(Some(Runtime::Docker)).await.is_err());

    // A Studio release before thread previews and project snapshots refuses the new
    // fields (422), first the method, then the snapshot fields. Access asks again
    // without each; Studio still decides, and the thread gets no record.
    fixture
        .state
        .studio_legacy
        .store(true, std::sync::atomic::Ordering::SeqCst);
    fixture.state.studio_bodies.lock().expect("studio").clear();
    *fixture.state.studio_reply.lock().expect("studio") =
        Some(json!({"authorized":true,"snapshot":record}));
    assert_eq!(
        authorize(Some(Runtime::Docker)).await.expect("authorized"),
        None
    );
    let bodies = fixture.state.studio_bodies.lock().expect("studio").clone();
    assert_eq!(bodies.len(), 3);
    assert_eq!(bodies[0]["workload_template"], template);
    assert_eq!(bodies[0]["method"], "CreateSandbox");
    assert!(bodies[1].get("method").is_none());
    assert_eq!(bodies[1]["workload_template"], template);
    assert!(
        bodies[2].get("method").is_none()
            && bodies[2].get("workload_template").is_none()
            && bodies[2].get("runtime").is_none()
    );
    // The retry is still Studio's decision: a denial stays a denial.
    *fixture.state.studio_reply.lock().expect("studio") = Some(json!({"authorized":false}));
    assert!(authorize(Some(Runtime::Docker)).await.is_err());
}

#[tokio::test]
async fn a_candidate_is_placed_only_for_verification_and_never_served() {
    let config = config().await;
    let candidate = StudioSnapshot {
        image: format!("{}/candidate@sha256:{}", own_repository(), hex('2')),
        ..ready(&config)
    };
    // Served templates refuse the candidate and fall back to the thread image.
    assert!(!config.accepts_snapshot(TENANT, &candidate));
    let template = own_template();
    let served = config
        .placement_with(&template, TENANT, Some(&candidate))
        .expect("project placement");
    assert_eq!(served.image, thread_image(&config));
    // The verification template places exactly the candidate...
    let verify = ProjectPlacement::verify_template_for(PROJECT);
    assert!(crate::config::is_verify_template(&verify));
    let placed = config
        .placement_with(&verify, TENANT, Some(&candidate))
        .expect("verification placement");
    assert_eq!(placed.image, candidate.image);
    // ...and nothing else: no record, a served snapshot, another tenant, or
    // another project's template is no placement at all.
    assert!(config.placement_with(&verify, TENANT, None).is_none());
    assert!(
        config
            .placement_with(&verify, TENANT, Some(&ready(&config)))
            .is_none()
    );
    assert!(
        config
            .placement_with(&verify, "tenant-b", Some(&candidate))
            .is_none()
    );
    let other = ProjectPlacement::verify_template_for(Uuid::new_v4());
    assert!(
        config
            .placement_with(&other, TENANT, Some(&candidate))
            .is_none()
    );
}
