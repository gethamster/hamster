use super::*;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
struct Allow;
#[async_trait::async_trait]
impl AcceptanceCompletionGuard for Allow {
    async fn validate(&self, _: &AppState, _: &mut Transaction<'_, Postgres>) -> AppResult<()> {
        Ok(())
    }
}
struct Deny;
#[async_trait::async_trait]
impl AcceptanceCompletionGuard for Deny {
    async fn validate(&self, _: &AppState, _: &mut Transaction<'_, Postgres>) -> AppResult<()> {
        Err(AppError::Forbidden)
    }
}
#[derive(Clone)]
struct Mock {
    reply: Arc<Mutex<Option<Value>>>,
    checkpoint: Arc<Mutex<Value>>,
    preview: Arc<Mutex<Value>>,
    gets: Arc<AtomicUsize>,
    posts: Arc<AtomicUsize>,
    expected_keys: Arc<Mutex<std::collections::VecDeque<String>>>,
    actor: Uuid,
}
async fn status(
    State(mock): State<Mock>,
    Path(key): Path<String>,
) -> Result<Json<Value>, StatusCode> {
    mock.gets.fetch_add(1, Ordering::SeqCst);
    let value = mock
        .reply
        .lock()
        .unwrap()
        .clone()
        .ok_or(StatusCode::NOT_FOUND)?;
    if value["idempotency_key"].as_str() != Some(key.as_str()) {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(value))
}
async fn promote(State(mock): State<Mock>, Json(body): Json<Value>) -> Json<Value> {
    use hmac::{Hmac, Mac};
    let mut verifier = Hmac::<Sha256>::new_from_slice(
        &STANDARD
            .decode(studio_core::env::var("STUDIO_ACCEPTANCE_KEY").unwrap())
            .unwrap(),
    )
    .unwrap();
    verifier.update(b"studio-run-acceptance-v2\0");
    let accepted_bytes = STANDARD
        .decode(body["acceptance_payload_b64"].as_str().unwrap())
        .unwrap();
    verifier.update(&accepted_bytes);
    verifier
        .verify_slice(&hex::decode(body["acceptance_signature_hex"].as_str().unwrap()).unwrap())
        .unwrap();
    let accepted: Value = serde_json::from_slice(&accepted_bytes).unwrap();
    let checkpoint = mock.checkpoint.lock().unwrap().clone();
    for key in [
        "tenant_id",
        "project_id",
        "thread_id",
        "brief_id",
        "run_id",
        "branch_ref",
        "commit_sha",
        "validation_id",
        "expected_main_head",
        "validated_tree_sha",
    ] {
        assert_eq!(
            accepted[key], checkpoint[key],
            "signed checkpoint scope {key}"
        );
    }
    assert_eq!(accepted["actor_id"], json!(mock.actor));
    assert_eq!(
        accepted["organization_id"],
        json!(std::env::var("DECISION_FIXTURE_ORG").unwrap())
    );
    let submitted: Value = serde_json::from_slice(
        &STANDARD
            .decode(body["checkpoint_payload_b64"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(submitted, checkpoint);
    assert_eq!(body["expected_main_head"], checkpoint["expected_main_head"]);
    let expected_key = mock
        .expected_keys
        .lock()
        .unwrap()
        .pop_front()
        .expect("only explicitly authorized fixture operations may promote");
    assert_eq!(body["idempotency_key"], json!(expected_key));
    assert_eq!(accepted["preview_id"], body["preview_id"]);
    assert_eq!(accepted["artifact_digest"], body["artifact_digest"]);
    mock.posts.fetch_add(1, Ordering::SeqCst);
    let mut receipt = mock.checkpoint.lock().unwrap().clone();
    receipt["state"] = json!("succeeded");
    for key in ["preview_id", "artifact_digest", "idempotency_key"] {
        receipt[key] = body[key].clone();
    }
    *mock.reply.lock().unwrap() = Some(receipt.clone());
    Json(receipt)
}
async fn preview_mock(State(mock): State<Mock>) -> Json<Value> {
    Json(mock.preview.lock().unwrap().clone())
}
async fn horde_mock(
    State(mock): State<Mock>,
    Path((_project, operation)): Path<(String, String)>,
) -> Json<Value> {
    let cp = mock.checkpoint.lock().unwrap().clone();
    if operation == "run_main_head" {
        return Json(
            json!({"run_id":cp["run_id"],"project_id":cp["project_id"],"commit_sha":cp["expected_main_head"]}),
        );
    }
    assert_eq!(operation, "summary");
    let mut run = cp.clone();
    run["checkpoint"] = json!({"current":true,"commit_sha":cp["commit_sha"],"validation_id":cp["validation_id"],"attestation":{"algorithm":"hmac-sha256","payload_b64":STANDARD.encode(serde_json::to_vec(&cp).unwrap()),"signature_hex":"fixture-checkpoint-signature"}});
    Json(json!({"run":run}))
}
#[tokio::test]
#[ignore = "requires explicitly supplied scratch TEST_DATABASE_URL; no live delivery"]
async fn postgres_guarded_acceptance_recovery() -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let scratch = studio_db::test_util::TestSchema::create("decision_auto", 8).await?;
    let schema = scratch.name().to_owned();
    let pool = scratch.pool();
    studio_db::migrate(&pool).await?;
    let actor = Uuid::new_v4();
    let org: Uuid = std::env::var("DECISION_FIXTURE_ORG")?.parse()?;
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let role = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Recovery reviewer')")
        .bind(actor)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Recovery fixture',$2)")
        .bind(org)
        .bind(schema.clone())
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(actor)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Recovery','recovery','fixture','fixture')").bind(project).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)")
        .bind(org)
        .bind(actor)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3),($4,$2,$1,$1,'thread',$3)").bind(project).bind(org).bind(actor).bind(thread).execute(&pool).await?;
    sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief,release_policy) VALUES($1,'work','Recovery','Recover exact committed proof','auto')").bind(thread).execute(&pool).await?;
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Recovery owner',ARRAY['read','approve','release'])").bind(role).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable) VALUES($1,$2,$3,'user',$4,$5,'allow',true)").bind(Uuid::new_v4()).bind(org).bind(project).bind(actor).bind(role).execute(&pool).await?;
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:18762".parse()?,
            database_url: "fixture-only".into(),
            public_origin: "http://localhost:18762".into(),
            web_dir: "/nonexistent".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "recovery-test".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
            design_index_organizations: vec![],
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let mock = Mock {
        reply: Arc::new(Mutex::new(None)),
        checkpoint: Arc::new(Mutex::new(Value::Null)),
        preview: Arc::new(Mutex::new(Value::Null)),
        gets: Arc::new(AtomicUsize::new(0)),
        posts: Arc::new(AtomicUsize::new(0)),
        expected_keys: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        actor,
    };
    let listener = tokio::net::TcpListener::bind(std::env::var("DECISION_FIXTURE_ADDR")?).await?;
    let url = format!("http://{}", listener.local_addr()?);
    let app = Router::new()
        .route("/v1/releases/{key}", get(status))
        .route("/v1/releases", post(promote))
        .route("/v1/previews", post(preview_mock))
        .route("/v1/previews/{id}", get(preview_mock))
        .route(
            "/v1/projects/{project}/operations/{operation}",
            post(horde_mock),
        )
        .with_state(mock.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    // The private launch harness supplies isolated child environment before Tokio starts.
    assert_eq!(studio_core::env::var("STUDIO_RELEASES_URL")?, url);
    let payload = json!({"commit":"a".repeat(40),"validationId":"validation","previewId":"preview","artifactDigest":"sha256:fixture"});
    let cp = json!({"tenant_id":"fixture","project_id":"fixture","thread_id":thread.to_string(),"brief_id":thread.to_string(),"run_id":"run","branch_ref":"branch","commit_sha":payload["commit"],"validation_id":"validation"});
    let preview = json!({"preview_id":"preview","artifact_digest":"sha256:fixture"});
    // Fresh canonical owners: no inserted acceptance or completed ledger proxy.
    let mut fresh_cp = cp.clone();
    fresh_cp["expected_main_head"] = json!("b".repeat(40));
    fresh_cp["validated_tree_sha"] = json!("c".repeat(40));
    fresh_cp["passed_checks"] = json!(["tests"]);
    let mut fresh_preview = fresh_cp.clone();
    fresh_preview["preview_id"] = json!("preview");
    fresh_preview["artifact_digest"] = json!("sha256:fixture");
    fresh_preview["state"] = json!("ready");
    *mock.checkpoint.lock().unwrap() = fresh_cp;
    *mock.preview.lock().unwrap() = fresh_preview;
    sqlx::query("INSERT INTO backend_runs(thread_id,org_id,project_id,run_id,submission_operation,evidence) VALUES($1,$2,$3,'run','fixture','{\"artifactVersions\":[]}')").bind(thread).bind(org).bind(project).execute(&pool).await?;
    let document = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'document',$4)").bind(document).bind(org).bind(project).bind(actor).execute(&pool).await?;
    sqlx::query("UPDATE backend_runs SET evidence=$2 WHERE thread_id=$1")
        .bind(thread)
        .bind(json!({"artifactVersions":[{"documentId":document,"version":1}]}))
        .execute(&pool)
        .await?;
    let fresh_origin = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,expires_at,token_hash) VALUES($1,$2,$3,$4,'fixture','Fresh grant',clock_timestamp()+interval '1 hour','fixture-fresh')").bind(fresh_origin).bind(actor).bind(org).bind(project).execute(&pool).await?;
    let grant = crate::agent_access::Grant {
        id: fresh_origin,
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "fixture".into(),
    };
    use crate::integrations::external_decisions::WorkspaceDecisionOwner as FreshOwner;
    let fresh_request = serde_json::from_value(
        json!({"operationId":"create-fresh","threadId":thread,"expectedVersion":1,"respondentId":actor,"action":"accept","payload":payload}),
    )?;
    let mut tx = pool.begin().await?;
    let witness = FreshOwner
        .capture(&state, &mut tx, &grant, &fresh_request)
        .await?;
    tx.commit().await?;
    let fresh_challenge = crate::integrations::external_decisions::StoredChallenge {
        id: Uuid::new_v4(),
        org_id: org,
        project_id: project,
        requester_id: actor,
        request: fresh_request,
        witness,
        state: crate::integrations::external_decisions::contracts::ChallengeState::Admitted,
        response_operation_id: Some("approve-fresh".into()),
        human_decision: Some(
            crate::integrations::external_decisions::contracts::HumanDecision::Approve,
        ),
        owning_operation_id: Some("owner-fresh".into()),
        receipt: None,
    };
    let human = crate::auth::CurrentUser {
        user_id: actor,
        session_id: Uuid::new_v4(),
    };
    let mut tx = pool.begin().await?;
    FreshOwner
        .validate(&state, &mut tx, &fresh_challenge, human)
        .await?;
    tx.commit().await?;
    // A stale frozen Run source must deny before any owner effect.
    sqlx::query("UPDATE resources SET version=version+1 WHERE id=$1")
        .bind(document)
        .execute(&pool)
        .await?;
    let mut tx = pool.begin().await?;
    assert!(
        FreshOwner
            .validate(&state, &mut tx, &fresh_challenge, human)
            .await
            .is_err()
    );
    tx.rollback().await?;
    assert_eq!(mock.posts.load(Ordering::SeqCst), 0);
    sqlx::query("UPDATE resources SET version=1 WHERE id=$1")
        .bind(document)
        .execute(&pool)
        .await?;
    let signing_key = STANDARD.decode(studio_core::env::var("STUDIO_ACCEPTANCE_KEY")?)?;
    assert_eq!(signing_key.len(), 32);
    let mut tx = pool.begin().await?;
    let frozen =
        capture_decision_evidence(&state, &mut tx, actor, thread, "accept", &payload).await?;
    assert_eq!(frozen["revision"]["commit"], payload["commit"]);
    assert_eq!(mock.posts.load(Ordering::SeqCst), 0);
    let mut stale = payload.clone();
    stale["commit"] = json!("d".repeat(40));
    assert!(matches!(
        capture_decision_evidence(&state, &mut tx, actor, thread, "accept", &stale).await,
        Err(AppError::Conflict(_))
    ));
    tx.rollback().await?;
    let saved_preview = mock.preview.lock().unwrap().clone();
    mock.preview.lock().unwrap()["state"] = json!("building");
    let mut tx = pool.begin().await?;
    assert!(matches!(
        capture_decision_evidence(&state, &mut tx, actor, thread, "accept", &payload).await,
        Err(AppError::Conflict(_))
    ));
    tx.rollback().await?;
    *mock.preview.lock().unwrap() = saved_preview;
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE backend_runs SET evidence=evidence || '{\"pendingInputs\":{}}'::jsonb WHERE thread_id=$1").bind(thread).execute(&mut *tx).await?;
    assert!(matches!(
        capture_decision_evidence(&state, &mut tx, actor, thread, "accept", &payload).await,
        Err(AppError::Conflict(_))
    ));
    tx.rollback().await?;
    let fresh_op = "fresh-accepted";
    assert!(matches!(
        operations::begin(&state, org, thread, actor, fresh_op, "accept", &payload).await?,
        operations::Reservation::Held(_)
    ));
    let mut tx = pool.begin().await?;
    assert!(
        super::super::dispatch_reserved_protected_in_connection(
            &state, actor, thread, "accept", &stale, fresh_op, &mut tx
        )
        .await
        .is_err()
    );
    let fresh = super::super::dispatch_reserved_protected_in_connection(
        &state, actor, thread, "accept", &payload, fresh_op, &mut tx,
    )
    .await?;
    tx.commit().await?;
    let signed = fresh["backend"]["acceptance"].clone();
    use hmac::{Hmac, Mac};
    let mut signer = Hmac::<Sha256>::new_from_slice(&signing_key).unwrap();
    signer.update(b"studio-run-acceptance-v2\0");
    signer.update(&STANDARD.decode(signed["payload_b64"].as_str().unwrap())?);
    signer
        .verify_slice(&hex::decode(signed["signature_hex"].as_str().unwrap())?)
        .unwrap();
    assert_eq!(signed["payload"]["actor_id"], json!(actor));
    let mut tx = pool.begin().await?;
    let release_payload = json!({"acceptanceOperationId":fresh_op});
    let release_evidence =
        capture_decision_evidence(&state, &mut tx, actor, thread, "release", &release_payload)
            .await?;
    assert_eq!(release_evidence["revision"], frozen["revision"]);
    tx.commit().await?;
    let fresh_child = format!(
        "auto-release-{}",
        hex::encode(Sha256::digest(format!("{actor}:{fresh_op}")))
    );
    mock.expected_keys
        .lock()
        .unwrap()
        .push_back(upstream_key(actor, &fresh_child).replace(':', "-"));
    let fresh_release =
        complete_decision_acceptance(&state, actor, thread, fresh_op, fresh.clone(), &Allow)
            .await?;
    assert_eq!(fresh_release["phase"], "released");
    assert_eq!(mock.posts.load(Ordering::SeqCst), 1);
    let repeat =
        complete_decision_acceptance(&state, actor, thread, fresh_op, fresh, &Deny).await?;
    assert_eq!(repeat, fresh_release);
    assert_eq!(mock.posts.load(Ordering::SeqCst), 1);
    // Fresh full adapter dispatch, with its own immutable witness and canonical ledger.
    *mock.reply.lock().unwrap() = None;
    let owner_child = format!(
        "auto-release-{}",
        hex::encode(Sha256::digest(format!("{actor}:owner-fresh")))
    );
    mock.expected_keys
        .lock()
        .unwrap()
        .push_back(upstream_key(actor, &owner_child).replace(':', "-"));
    let outcome = FreshOwner.dispatch(&state, &fresh_challenge, human).await;
    let crate::integrations::external_decisions::DispatchResult::Completed(owner_receipt) = outcome
    else {
        panic!("fresh owner acceptance must complete");
    };
    assert_eq!(owner_receipt["phase"], "released");
    let posts_after_owner = mock.posts.load(Ordering::SeqCst);
    let crate::integrations::external_decisions::DispatchResult::Completed(owner_retry) =
        FreshOwner.dispatch(&state, &fresh_challenge, human).await
    else {
        panic!("owner retry must recover canonical receipt");
    };
    assert_eq!(owner_retry, owner_receipt);
    assert_eq!(mock.posts.load(Ordering::SeqCst), posts_after_owner);
    // Existing unguarded manual/hold policy still returns the canonical base receipt.
    let policy_scope = scope(&state, actor, thread, "read").await?;
    let policy_clients = Clients::configured(org)?;
    for policy in ["manual", "hold"] {
        sqlx::query("UPDATE workspace_threads SET release_policy=$2 WHERE id=$1")
            .bind(thread)
            .bind(policy)
            .execute(&pool)
            .await?;
        let base = acceptance::accepted_result(
            &state,
            actor,
            &policy_scope,
            &policy_clients,
            fresh_op,
            signed.clone(),
            frozen["preview"].clone(),
        )
        .await?;
        assert_eq!(base["phase"], "review");
        assert!(base["backend"]["release"].is_null());
        assert_eq!(mock.posts.load(Ordering::SeqCst), posts_after_owner);
    }
    sqlx::query("UPDATE workspace_threads SET release_policy='auto' WHERE id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    // Independently exercise reserved direct release and exact operation replay.
    *mock.reply.lock().unwrap() = None;
    let operations::Reservation::Held(release_lease) = operations::begin(
        &state,
        org,
        thread,
        actor,
        "fresh-release",
        "release",
        &release_payload,
    )
    .await?
    else {
        panic!("fresh release must reserve its operation");
    };
    let mut tx = pool.begin().await?;
    mock.expected_keys
        .lock()
        .unwrap()
        .push_back(upstream_key(actor, "fresh-release").replace(':', "-"));
    let released = super::super::dispatch_reserved_protected_in_connection(
        &state,
        actor,
        thread,
        "release",
        &release_payload,
        "fresh-release",
        &mut tx,
    )
    .await?;
    tx.commit().await?;
    operations::finish(
        &state,
        org,
        actor,
        "fresh-release",
        &release_lease,
        &Ok(released.clone()),
    )
    .await?;
    assert_eq!(
        operations::begin(
            &state,
            org,
            thread,
            actor,
            "fresh-release",
            "release",
            &release_payload
        )
        .await?,
        operations::Reservation::Complete(released)
    );
    assert_eq!(mock.posts.load(Ordering::SeqCst), posts_after_owner + 1);
    // An expired reservation's late outcome must not overwrite its successor's.
    let stale_payload = json!({"stale":true});
    let operations::Reservation::Held(old) = operations::begin(
        &state,
        org,
        thread,
        actor,
        "stale-lease",
        "release",
        &stale_payload,
    )
    .await?
    else {
        panic!("stale lease must reserve its operation");
    };
    sqlx::query(
        "UPDATE backend_operations SET lease_until=now()-interval '1 second' WHERE operation_id=$1",
    )
    .bind("stale-lease")
    .execute(&pool)
    .await?;
    let operations::Reservation::Held(new) = operations::begin(
        &state,
        org,
        thread,
        actor,
        "stale-lease",
        "release",
        &stale_payload,
    )
    .await?
    else {
        panic!("expired lease must be reclaimable");
    };
    let late = Err(AppError::Conflict("late".into()));
    operations::finish(&state, org, actor, "stale-lease", &old, &late).await?;
    let (row_state, held): (String, bool) = sqlx::query_as(
        "SELECT state,lease_until>now() FROM backend_operations WHERE operation_id=$1",
    )
    .bind("stale-lease")
    .fetch_one(&pool)
    .await?;
    assert_eq!((row_state.as_str(), held), ("dispatching", true));
    let winner = json!({"released":"successor"});
    operations::finish(&state, org, actor, "stale-lease", &new, &Ok(winner.clone())).await?;
    assert_eq!(
        operations::begin(
            &state,
            org,
            thread,
            actor,
            "stale-lease",
            "release",
            &stale_payload
        )
        .await?,
        operations::Reservation::Complete(winner)
    );
    let owner_release_request = serde_json::from_value(
        json!({"operationId":"create-owner-release","threadId":thread,"expectedVersion":1,"respondentId":actor,"action":"release","payload":release_payload}),
    )?;
    let mut tx = pool.begin().await?;
    let release_witness = FreshOwner
        .capture(&state, &mut tx, &grant, &owner_release_request)
        .await?;
    tx.commit().await?;
    let owner_release_challenge = crate::integrations::external_decisions::StoredChallenge {
        request: owner_release_request,
        witness: release_witness,
        owning_operation_id: Some("owner-release".into()),
        ..fresh_challenge.clone()
    };
    *mock.reply.lock().unwrap() = None;
    mock.expected_keys
        .lock()
        .unwrap()
        .push_back(upstream_key(actor, "owner-release").replace(':', "-"));
    let crate::integrations::external_decisions::DispatchResult::Completed(owner_release_receipt) =
        FreshOwner
            .dispatch(&state, &owner_release_challenge, human)
            .await
    else {
        panic!("fresh release adapter must complete");
    };
    assert_eq!(owner_release_receipt["phase"], "released");
    let posts_after_release = mock.posts.load(Ordering::SeqCst);
    let crate::integrations::external_decisions::DispatchResult::Completed(owner_release_retry) =
        FreshOwner
            .dispatch(&state, &owner_release_challenge, human)
            .await
    else {
        panic!("release adapter retry must replay");
    };
    assert_eq!(owner_release_retry, owner_release_receipt);
    assert_eq!(mock.posts.load(Ordering::SeqCst), posts_after_release);
    // Restore recovery-only fixture counters and remote observation state.
    mock.posts.store(0, Ordering::SeqCst);
    *mock.reply.lock().unwrap() = None;
    let operation = "accepted-proof";
    let proof = json!({"payload":cp,"payload_b64":"fixture","signature_hex":"fixture"});
    sqlx::query("INSERT INTO backend_acceptances(thread_id,operation_id,actor_id,checkpoint,preview,artifact_versions,policy_revision,proof) VALUES($1,$2,$3,$4,$5,'[]',1,$6)").bind(thread).bind(operation).bind(actor).bind(json!({"payload":cp})).bind(&preview).bind(&proof).execute(&pool).await?;
    let mut tx = pool.begin().await?;
    let recovered = committed_decision_acceptance(&mut tx, thread, actor, operation, &payload)
        .await?
        .unwrap();
    tx.commit().await?;
    let child = format!(
        "auto-release-{}",
        hex::encode(Sha256::digest(format!("{actor}:{operation}")))
    );
    // Simulate response loss after the owning proof committed, then revoke
    // its real originating grant. Recovery must preserve acceptance while
    // denying any new automatic promotion under that witness.
    let origin = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,expires_at,token_hash) VALUES($1,$2,$3,$4,'fixture','Recovery grant',clock_timestamp()+interval '1 hour','fixture-recovery')").bind(origin).bind(actor).bind(org).bind(project).execute(&pool).await?;
    sqlx::query("UPDATE agent_connections SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(origin)
        .execute(&pool)
        .await?;
    operations::begin(&state, org, thread, actor, operation, "accept", &payload).await?;
    let request: crate::integrations::external_decisions::contracts::ExternalDecisionRequest =
        serde_json::from_value(
            json!({"operationId":"create-proof","threadId":thread,"expectedVersion":1,"respondentId":actor,"action":"accept","payload":payload,"expiresInSeconds":900}),
        )?;
    let challenge = crate::integrations::external_decisions::StoredChallenge {
        id: Uuid::new_v4(),
        org_id: org,
        project_id: project,
        requester_id: actor,
        request,
        witness: crate::integrations::external_decisions::contracts::AdmissionWitness {
            origin_grant: origin,
            auth_revision: sqlx::query_scalar(
                "SELECT auth_revision FROM organizations WHERE id=$1",
            )
            .bind(org)
            .fetch_one(&pool)
            .await?,
            source_versions: vec![
                crate::integrations::external_decisions::contracts::SourceVersion {
                    resource_id: thread,
                    version: 1,
                },
            ],
            canonical_evidence: json!({"checkpoint":{"payload":cp},"preview":preview,"releasePolicy":"auto"}),
            expires_at: chrono::Utc::now() + chrono::Duration::minutes(15),
        },
        state: crate::integrations::external_decisions::contracts::ChallengeState::Admitted,
        response_operation_id: Some("human-approved".into()),
        human_decision: Some(
            crate::integrations::external_decisions::contracts::HumanDecision::Approve,
        ),
        owning_operation_id: Some(operation.into()),
        receipt: None,
    };
    use crate::integrations::external_decisions::{
        DecisionOwner, DispatchResult, WorkspaceDecisionOwner,
    };
    let outcome = WorkspaceDecisionOwner
        .dispatch(
            &state,
            &challenge,
            crate::auth::CurrentUser {
                user_id: actor,
                session_id: Uuid::new_v4(),
            },
        )
        .await;
    let DispatchResult::Completed(receipt) = outcome else {
        panic!("committed proof must survive originating grant revocation")
    };
    assert_eq!(receipt["backend"]["autoRelease"]["state"], "blocked");
    let completed: String = sqlx::query_scalar(
        "SELECT state FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3",
    )
    .bind(org)
    .bind(actor)
    .bind(operation)
    .fetch_one(&pool)
    .await?;
    assert_eq!(completed, "complete");
    let blocked =
        complete_decision_acceptance(&state, actor, thread, operation, recovered.clone(), &Deny)
            .await?;
    assert_eq!(blocked["phase"], "review");
    assert_eq!(blocked["backend"]["autoRelease"]["state"], "blocked");
    assert_eq!(mock.posts.load(Ordering::SeqCst), 0);
    let release =
        json!({"phase":"released","backend":{"release":{"state":"succeeded","exact":"ledger"}}});
    operations::finish_observed(&state, org, actor, &child, &release).await?;
    let gets_before_replay = mock.gets.load(Ordering::SeqCst);
    let replay =
        complete_decision_acceptance(&state, actor, thread, operation, recovered.clone(), &Deny)
            .await?;
    assert_eq!(replay["backend"]["release"], release["backend"]["release"]);
    assert_eq!(mock.gets.load(Ordering::SeqCst), gets_before_replay);
    sqlx::query("UPDATE backend_operations SET state='unknown',result=NULL,lease_until=NULL WHERE org_id=$1 AND operation_id=$2").bind(org).bind(&child).execute(&pool).await?;
    let mut published = cp.clone();
    published["idempotency_key"] = json!(upstream_key(actor, &child).replace(':', "-"));
    published["state"] = json!("succeeded");
    published["preview_id"] = json!("preview");
    published["artifact_digest"] = json!("sha256:fixture");
    *mock.reply.lock().unwrap() = Some(published.clone());
    let released =
        complete_decision_acceptance(&state, actor, thread, operation, recovered.clone(), &Deny)
            .await?;
    assert_eq!(released["phase"], "released");
    assert_eq!(released["backend"]["autoReleaseOperationId"], child);
    sqlx::query("UPDATE backend_operations SET state='unknown',result=NULL,lease_until=NULL WHERE org_id=$1 AND operation_id=$2").bind(org).bind(&child).execute(&pool).await?;
    let mut parent_published = published.clone();
    parent_published["idempotency_key"] =
        json!(upstream_key(actor, "release-parent").replace(':', "-"));
    *mock.reply.lock().unwrap() = Some(parent_published);
    let parent_recovery = recover_decision_release(
        &state,
        actor,
        thread,
        "release-parent",
        &json!({"checkpoint":{"payload":cp},"preview":preview}),
    )
    .await?
    .unwrap();
    assert_eq!(
        parent_recovery["backend"]["release"]["idempotency_key"],
        upstream_key(actor, "release-parent").replace(':', "-")
    );
    published["state"] = json!("promoting");
    *mock.reply.lock().unwrap() = Some(published.clone());
    assert!(matches!(
        complete_decision_acceptance(&state, actor, thread, operation, recovered.clone(), &Deny)
            .await,
        Err(AppError::Unavailable(_))
    ));
    published["state"] = json!("succeeded");
    published["artifact_digest"] = json!("sha256:forged");
    *mock.reply.lock().unwrap() = Some(published);
    assert!(matches!(
        complete_decision_acceptance(&state, actor, thread, operation, recovered, &Deny).await,
        Err(AppError::Unavailable(_))
    ));
    assert_eq!(mock.posts.load(Ordering::SeqCst), 0);
    server.abort();
    scratch.drop().await?;
    Ok(())
}
#[test]
fn canonical_preview_rejects_missing_scope() {
    assert!(
        canonical_decision_preview(
            &json!({"preview_id":"p","artifact_digest":"d","state":"ready"})
        )
        .is_err()
    );
    assert!(
        decision_revision(
            &json!({"payload":{"commit_sha":"a".repeat(40)}}),
            &json!({})
        )
        .is_err()
    );
}
