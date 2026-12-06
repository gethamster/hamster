// Included in recovery_tests to reuse the scripted placement contract.
const ROTATE_SUBJECT: &str = "ac2fc6ad-0000-4000-8000-000000000001";
const ROTATE_OLD: &str = "ac2fc6ad-0000-4000-8000-000000000002";
const ROTATE_NEW: &str = "ac2fc6ad-0000-4000-8000-000000000003";

fn rotation_request() -> proof_rotation::Request {
    proof_rotation::Request {
        subject: format!("workspace:{ROTATE_SUBJECT}"),
        expected_binding: ROTATE_OLD.into(),
        expected_generation: 3,
        sandbox: SANDBOX.into(),
        request_id: ROTATE_NEW.into(),
    }
}

async fn rotation_harness() -> Harness {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("workspace_ready", 200)]).await;
    let mut record = h.owner.store.get(THREAD).unwrap().clone();
    h.owner.store.remove(THREAD).unwrap();
    record.kind = Some("workspace".into());
    record.binding_id = Some(ROTATE_OLD.into());
    record.verify_key = Some("legacy-public-key".into());
    record
        .retained
        .insert("diskSentinel".into(), json!("preserve-existing-files"));
    h.owner
        .store
        .put(&rotation_request().subject, record)
        .unwrap();
    std::fs::write(h.owner.config.root.join("execution.json"), b"{}").unwrap();
    h.placement = Arc::new(Scripted {
        forward_health: true,
        ..Default::default()
    });
    h.placement
        .sandboxes
        .lock()
        .unwrap()
        .insert(NAME.into(), (SANDBOX.into(), Phase::Ready));
    h.owner.placement = h.placement.clone();
    *h.placement.serving.lock().unwrap() = Some(json!({
        "bindingId":ROTATE_NEW,"workspaceId":ROTATE_SUBJECT,"kind":"workspace","provider":"openshell","sandboxId":SANDBOX,
        "sandboxName":NAME,"generation":4
    }));
    h
}

fn rotated_activation() -> Value {
    json!({"bindingId":ROTATE_NEW,"generation":4,
        "key":"test-proof-rotation-root-material-kept-out-of-journal",
        "systemPrincipal":{"issuer":"https://issuer.example","subject":"system"},
        "agentPrincipal":{"issuer":"https://issuer.example","subject":"agent"}})
}

async fn allow_rotation(h: &Harness) {
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(
            json!({"action":"workspace_rotate_proof"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(rotated_activation()))
        .mount(&h.system)
        .await;
}

#[tokio::test]
async fn proof_rotation_reboots_same_disk_and_replays_without_second_stop() {
    let mut h = rotation_harness().await;
    allow_rotation(&h).await;
    let before = h
        .owner
        .store
        .get(&rotation_request().subject)
        .unwrap()
        .clone();
    let receipt = h.owner.rotate_proof(rotation_request()).await.unwrap();
    assert_eq!(receipt["generation"], 4);
    let after = h.owner.store.get(&rotation_request().subject).unwrap();
    assert_eq!(after.sandbox_id, before.sandbox_id);
    assert_eq!(after.authority, before.authority);
    assert_eq!(after.retained, before.retained);
    assert!(after.verify_key.as_deref().unwrap().starts_with("p384:"));
    assert_eq!(after.binding_id.as_deref(), Some(ROTATE_NEW));
    assert_eq!(
        h.placement.calls(),
        vec![format!("stop {NAME}"), format!("start {NAME}")]
    );
    let calls = h.placement.calls();
    assert_eq!(
        h.owner.rotate_proof(rotation_request()).await.unwrap(),
        receipt
    );
    assert_eq!(h.placement.calls(), calls);
    let env = h
        .placement
        .uploads
        .lock()
        .unwrap()
        .iter()
        .find(|(path, _)| path.ends_with("minion.env"))
        .unwrap()
        .1
        .clone();
    let env = String::from_utf8(env).unwrap();
    assert!(env.contains("SYSTEM_SESSION_VERIFY_KEY='p384:"));
    assert!(env.contains("SYSTEM_CALLBACK_SIGNING_KEY='p384:"));
    let state = std::fs::read_to_string(h.owner.config.root.join("owner-state.json")).unwrap();
    assert!(!state.contains("test-proof-rotation-root"));
}

#[tokio::test]
async fn proof_rotation_lost_activation_reply_and_stop_reply_resume_same_request() {
    let mut h = rotation_harness().await;
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(
            json!({"action":"workspace_rotate_proof"}),
        ))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&h.system)
        .await;
    allow_rotation(&h).await;
    assert!(h.owner.rotate_proof(rotation_request()).await.is_err());
    assert!(h.placement.calls().is_empty());
    // The server committed its activation before the response was lost. On retry,
    // the exact request receives the same binding. The stop also commits then loses its reply.
    *h.placement.stop_transition.lock().unwrap() =
        Some((SANDBOX.into(), Phase::Stopped, tonic::Code::Unavailable));
    assert!(h.owner.rotate_proof(rotation_request()).await.is_err());
    assert_eq!(
        h.owner
            .store
            .get(&rotation_request().subject)
            .unwrap()
            .generation,
        Some(4)
    );
    h.owner.rotate_proof(rotation_request()).await.unwrap();
    assert_eq!(
        h.placement
            .calls()
            .iter()
            .filter(|c| c.starts_with("stop "))
            .count(),
        1
    );
    let bodies = h.sent("workspace_rotate_proof").await;
    assert_eq!(bodies.len(), 3);
    assert!(bodies.windows(2).all(|pair| pair[0] == pair[1]));
}

#[tokio::test]
async fn proof_rotation_interrupted_start_reopens_durable_intent_without_restop() {
    let mut h = rotation_harness().await;
    allow_rotation(&h).await;
    *h.placement.start_commit_lost.lock().unwrap() = true;
    assert!(h.owner.rotate_proof(rotation_request()).await.is_err());
    let root = h.owner.config.root.clone();
    drop(h.owner);
    h.owner = Owner::with_placement(
        config(&root, &h.system.uri(), &h._identity.path),
        h.placement.clone(),
        route::Routes::default(),
    )
    .unwrap();
    h.owner.rotate_proof(rotation_request()).await.unwrap();
    assert_eq!(
        h.placement
            .calls()
            .iter()
            .filter(|c| c.starts_with("stop "))
            .count(),
        1
    );
    assert_eq!(
        h.owner
            .store
            .get(&rotation_request().subject)
            .unwrap()
            .sandbox_id
            .as_deref(),
        Some(SANDBOX)
    );
}

#[tokio::test]
async fn proof_rotation_fences_wrong_binding_disk_and_normal_owner_convergence() {
    let mut h = rotation_harness().await;
    let mut wrong = rotation_request();
    wrong.expected_binding = uuid::Uuid::new_v4().to_string();
    assert!(h.owner.rotate_proof(wrong).await.is_err());
    let mut wrong = rotation_request();
    wrong.sandbox = "other-disk".into();
    assert!(h.owner.rotate_proof(wrong).await.is_err());
    h.owner.rotation_intent(&rotation_request()).unwrap();
    assert!(h.owner.converge(&json!({"kind":"workspace","projectId":ROTATE_SUBJECT,"phase":"active","generation":3,"want":"run"})).await.unwrap_err().to_string().contains("proof rotation is pending"));
    assert!(h.placement.calls().is_empty());
    assert!(
        Store::open(h._root.path()).is_err(),
        "the maintenance command requires exclusive ownership"
    );
}

#[tokio::test]
async fn proof_rotation_thread_boot_preserves_disk_instead_of_restoring_checkpoint() {
    let mut h = rotation_harness().await;
    let mut request = rotation_request();
    request.subject = ROTATE_SUBJECT.into();
    let record = h
        .owner
        .store
        .get(&rotation_request().subject)
        .unwrap()
        .clone();
    h.owner.store.remove(&rotation_request().subject).unwrap();
    h.owner
        .store
        .put(
            &request.subject,
            Record {
                kind: None,
                ..record
            },
        )
        .unwrap();
    h.owner.rotation_intent(&request).unwrap();
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(json!({"action":"thread_knowledge"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files":[]})))
        .mount(&h.system)
        .await;
    let mut activation = rotated_activation();
    activation["threadId"] = json!(ROTATE_SUBJECT);
    activation["workspaceId"] = json!(ROTATE_SUBJECT);
    // This stale checkpoint would fail validation if the boot tried to restore it.
    activation["codeCheckpoint"] = json!({"id":"stale","parts":0});
    activation["restoreRepositories"] = json!([{"directory":"retained-work"}]);
    let binding = boot::Binding::thread(&activation, SANDBOX, NAME, 4).unwrap();
    h.owner
        .boot(&request.subject, &binding, &activation)
        .await
        .unwrap();
    assert!(h.sent("thread_code_checkpoint").await.is_empty());
    assert!(
        h.placement
            .uploads
            .lock()
            .unwrap()
            .iter()
            .all(|(path, _)| !path.contains("/code/") && !path.ends_with("/repositories.json"))
    );
    assert_eq!(
        h.owner.store.get(&request.subject).unwrap().retained["diskSentinel"],
        "preserve-existing-files"
    );
}

#[tokio::test]
async fn proof_rotation_checks_the_exact_grant_bytes_used_by_boot() {
    let mut h = rotation_harness().await;
    let grant = h.owner.config.root.join("execution.json");
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(
            json!({"action":"workspace_rotate_proof"}),
        ))
        .respond_with(move |_: &wiremock::Request| {
            std::fs::write(&grant, br#"{"changed":{}}"#).unwrap();
            ResponseTemplate::new(200).set_body_json(rotated_activation())
        })
        .mount(&h.system)
        .await;
    let error = h.owner.rotate_proof(rotation_request()).await.unwrap_err();
    assert!(error.to_string().contains("execution grant changed"));
    assert!(h.placement.uploads.lock().unwrap().is_empty());
    assert_eq!(
        h.owner
            .store
            .get(&rotation_request().subject)
            .unwrap()
            .generation,
        Some(4)
    );
}

#[tokio::test]
async fn proof_rotation_nil_ids_never_persist_an_intent() {
    let mut h = rotation_harness().await;
    for field in ["subject", "binding", "request"] {
        let mut request = rotation_request();
        let nil = uuid::Uuid::nil().to_string();
        match field {
            "subject" => request.subject = format!("workspace:{nil}"),
            "binding" => request.expected_binding = nil,
            _ => request.request_id = nil,
        }
        assert!(
            h.owner
                .rotate_proof(request)
                .await
                .unwrap_err()
                .to_string()
                .contains("nil UUID")
        );
        assert!(
            h.owner
                .store
                .get(&rotation_request().subject)
                .unwrap()
                .proof_rotation
                .is_none()
        );
    }
    assert!(h.placement.calls().is_empty());
}

#[tokio::test]
async fn proof_rotation_abandon_requires_proven_later_generation() {
    for (state, generation, status, allowed) in [
        ("current", 4, 200, false),
        ("unapplied", 3, 200, false),
        ("superseded", 4, 503, false),
        ("superseded", 4, 200, true),
    ] {
        let mut h = rotation_harness().await;
        h.owner.rotation_intent(&rotation_request()).unwrap();
        let before = h
            .owner
            .store
            .get(&rotation_request().subject)
            .unwrap()
            .clone();
        Mock::given(method("POST"))
            .and(path(LIFECYCLE))
            .and(body_partial_json(
                json!({"action":"workspace_proof_rotation_status"}),
            ))
            .respond_with(ResponseTemplate::new(status).set_body_json(json!({
                "requestId":ROTATE_NEW,"state":state,"currentGeneration":generation
            })))
            .mount(&h.system)
            .await;
        assert_eq!(
            h.owner.abandon_proof(rotation_request()).await.is_ok(),
            allowed
        );
        let after = h.owner.store.get(&rotation_request().subject).unwrap();
        if allowed {
            assert!(after.proof_rotation.is_none());
            assert_eq!(after.generation, before.generation);
            assert_eq!(after.binding_id, before.binding_id);
            assert_eq!(after.sandbox_id, before.sandbox_id);
        } else {
            assert_eq!(after, &before);
        }
        assert!(h.placement.calls().is_empty());
    }
}
