//! Actual workspace read against isolated PostgreSQL and mocked owning read APIs.
use super::*;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
struct Owner {
    summary: Value,
    release: Value,
    preview: Value,
    changes: Value,
    changes_unavailable: bool,
    unavailable: bool,
    revoke_on_summary: Option<(sqlx::PgPool, Uuid, Uuid, Uuid, &'static str)>,
}
async fn release(
    State(owner): State<Arc<Mutex<Owner>>>,
    Path(key): Path<String>,
) -> Result<Json<Value>, StatusCode> {
    let owner = owner.lock().unwrap();
    assert_eq!(owner.release["idempotency_key"], key);
    if owner.unavailable {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(Json(owner.release.clone()))
}
async fn owning_preview(
    State(owner): State<Arc<Mutex<Owner>>>,
    Path(id): Path<String>,
) -> Json<Value> {
    let owner = owner.lock().unwrap();
    assert_eq!(owner.preview["preview_id"], id);
    Json(owner.preview.clone())
}
async fn create_preview(
    State(owner): State<Arc<Mutex<Owner>>>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let owner = owner.lock().unwrap();
    let attestation = &owner.summary["run"]["checkpoint"]["attestation"];
    assert_eq!(body["checkpoint_payload_b64"], attestation["payload_b64"]);
    assert_eq!(
        body["checkpoint_signature_hex"],
        attestation["signature_hex"]
    );
    Json(owner.preview.clone())
}
async fn horde(
    State(owner): State<Arc<Mutex<Owner>>>,
    Path((project, operation)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    assert_eq!(project, "project");
    assert_eq!(body["task"], "original-run");
    let revoke = if operation == "summary" {
        owner.lock().unwrap().revoke_on_summary.take()
    } else {
        None
    };
    if let Some((pool, org, thread, actor, role)) = revoke {
        let inserted = sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'deny' FROM authz_roles WHERE org_id=$2 AND name=$5")
            .bind(Uuid::new_v4()).bind(org).bind(thread).bind(actor).bind(role)
            .execute(&pool).await.expect("revoke permission while the owning service refreshes");
        assert_eq!(inserted.rows_affected(), 1);
    }
    let owner = owner.lock().unwrap();
    Ok(Json(match operation.as_str() {
        "summary" => owner.summary.clone(),
        "inspect" => json!({"task":{"id":"original-run"},"questions":[]}),
        "pending_questions" => json!([]),
        "run_changes" => {
            assert_eq!(body["expected_base"], "c".repeat(40));
            assert_eq!(body["expected_head"], "a".repeat(40));
            if owner.changes_unavailable {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            owner.changes.clone()
        }
        _ => panic!("unexpected owning operation: {operation}"),
    }))
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_released_readback_replaces_stale_acceptance_without_current_checkpoint()
-> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("readback", |pool| exercise(pool, url)).await
}

async fn exercise(pool: sqlx::PgPool, url: String) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::migrate(&pool).await?;
    let actor = Uuid::new_v4();
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let source = Uuid::new_v4();
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: url,
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "readback".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: Some("f".repeat(32)),
            design_index_organizations: vec![],
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Readback fixture')")
        .bind(actor)
        .execute(&pool)
        .await?;
    let org = state.authz.bootstrap_org(actor).await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Fixture','fixture','readback','project')").bind(project).bind(org).execute(&pool).await?;
    let old = json!({"backend":{"acceptance":{"operationId":"old-acceptance","payload":{"commit_sha":"old-commit"}},"preview":{"preview_id":"old-preview","commit_sha":"old-commit"},"checkpoint":{"payload":{"commit_sha":"old-commit"}},"changes":{"head_sha":"old-commit"},"acceptanceEligible":true,"answer":{"id":"durable-human-answer"}}});
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id,data) VALUES($1,$2,$2,$1,'project',$3,'{}'),($4,$2,$1,$1,'thread',$3,$5),($6,$2,$4,$1,'document',$3,'{}')").bind(project).bind(org).bind(actor).bind(thread).bind(&old).bind(source).execute(&pool).await?;
    sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief,phase,revision,run_id) VALUES($1,'work','Readback','Fixture','released',3,'original-run')").bind(thread).execute(&pool).await?;
    let scope = Scope {
        org,
        id: thread,
        project,
        tenant: "readback".into(),
        backend_project: "project".into(),
    };
    let payload = json!({"tenant_id":"readback","project_id":"project","thread_id":thread,"brief_id":thread,"run_id":"original-run","branch_ref":"refs/heads/horde/original-run","commit_sha":"a".repeat(40),"tree_sha":"b".repeat(40),"validation_id":"revision-3-validation","passed_checks":[["cargo","test","--locked"]],"expected_main_head":"c".repeat(40)});
    let checkpoint = json!({"payload":payload,"payload_b64":STANDARD.encode(serde_json::to_vec(&payload)?),"signature_hex":"original-checkpoint-signature"});
    let versions = json!([{ "documentId":source,"version":3,"checkpointId":Uuid::new_v4()}]);
    let inputs =
        json!({"artifactVersions":versions,"inputCheckpointValidationId":"revision-3-validation"});
    let preview = json!({"state":"ready","tenant_id":payload["tenant_id"],"project_id":payload["project_id"],"thread_id":thread,"brief_id":thread,"run_id":payload["run_id"],"branch_ref":payload["branch_ref"],"validation_id":payload["validation_id"],"preview_id":"revision-3-preview","commit_sha":payload["commit_sha"],"artifact_digest":format!("fixture@sha256:{}","d".repeat(64)),"url":"http://preview.test"});
    let mut proof_payload = payload.clone();
    for (field, value) in [
        ("schema_version", json!(2)),
        ("issuer", json!("previous-studio")),
        ("organization_id", json!(org)),
        ("decision", json!("accept")),
        ("actor_id", json!(actor)),
        ("artifact_versions", versions.clone()),
        ("preview_id", preview["preview_id"].clone()),
        ("artifact_digest", preview["artifact_digest"].clone()),
    ] {
        proof_payload[field] = value;
    }
    let proof = json!({"payload":proof_payload,"payload_b64":STANDARD.encode(serde_json::to_vec(&proof_payload)?),"signature_hex":"original-human-acceptance-signature"});
    let key = upstream_key(actor, "release-revision-3").replace(':', "-");
    let release_record = json!({"idempotency_key":key,"state":"succeeded","actor_id":actor,"tenant_id":"readback","project_id":"project","thread_id":thread,"brief_id":thread,"run_id":"original-run","branch_ref":payload["branch_ref"],"commit_sha":payload["commit_sha"],"validation_id":payload["validation_id"],"preview_id":preview["preview_id"],"artifact_digest":preview["artifact_digest"],"validated_tree_sha":payload["tree_sha"],"expected_main_head":payload["expected_main_head"],"merge_commit_sha":"e".repeat(40)});
    sqlx::query("INSERT INTO backend_runs(thread_id,org_id,project_id,run_id,submission_operation,evidence) VALUES($1,$2,$3,'original-run','build',$4)").bind(thread).bind(org).bind(project).bind(&inputs).execute(&pool).await?;
    sqlx::query("INSERT INTO backend_acceptances(thread_id,operation_id,actor_id,checkpoint,preview,artifact_versions,policy_revision,proof) VALUES($1,'new-human-acceptance',$2,$3,$4,$5,1,$6)").bind(thread).bind(actor).bind(&checkpoint).bind(&preview).bind(&versions).bind(&proof).execute(&pool).await?;
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state,result) VALUES($1,$2,$3,'release-revision-3','release','fixture',$4,'complete',$5)").bind(org).bind(thread).bind(actor).bind(json!({"acceptanceOperationId":"new-human-acceptance"})).bind(json!({"backend":{"release":release_record}})).execute(&pool).await?;
    let mut run_payload = payload.clone();
    run_payload["commit_sha"] = release_record["merge_commit_sha"].clone();
    run_payload["checkpoint"] = json!({"current":false,"verified":true,"commit_sha":payload["commit_sha"],"validation_id":payload["validation_id"],"attestation":{"algorithm":"hmac-sha256","payload_b64":checkpoint["payload_b64"],"signature_hex":checkpoint["signature_hex"]}});
    let summary = json!({"status":"running","terminal":false,"run":run_payload});
    let record = Arc::new(Mutex::new(Owner {
        summary: summary.clone(),
        release: release_record.clone(),
        preview: preview.clone(),
        changes: json!({"run_id":"original-run","project_id":"project","tenant_id":"readback","base_sha":payload["expected_main_head"],"head_sha":payload["commit_sha"],"files":[{"path":"src/example.rs","status":"modified"}]}),
        changes_unavailable: false,
        unavailable: false,
        revoke_on_summary: None,
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .route("/v1/releases/{key}", get(release))
                .route("/v1/previews", post(create_preview))
                .route("/v1/previews/{id}", get(owning_preview))
                .route("/v1/projects/{project}/operations/{operation}", post(horde))
                .with_state(record.clone()),
        )
        .into_future(),
    );
    let settings=[("STUDIO_HARNESS_SERVICE_SECRET","f".repeat(32)),("STUDIO_HARNESS_URL",origin.clone()),("STUDIO_HORDE_URL",origin.clone()),("STUDIO_RELEASES_URL",origin), ("STUDIO_BACKEND_CREDENTIALS_JSON",json!({"project":{"organizationId":org,"tenantId":"readback","hordeToken":"fixture-only","releasesToken":"fixture-only"}}).to_string())];
    let previous = settings
        .iter()
        .map(|(name, _)| (*name, std::env::var(name).ok()))
        .collect::<Vec<_>>();
    unsafe {
        for (name, value) in &settings {
            std::env::set_var(name, value);
        }
    }
    let result = async {
        let view = crate::workspace::project_thread(&state, actor, thread).await?;
        assert_eq!(
            view["backend"]["acceptance"]["operationId"],
            "new-human-acceptance"
        );
        for field in ["payload", "payload_b64", "signature_hex"] {
            assert_eq!(view["backend"]["acceptance"][field], proof[field]);
        }
        let stored_proof: Value = sqlx::query_scalar(
            "SELECT proof FROM backend_acceptances WHERE thread_id=$1 AND operation_id='new-human-acceptance'",
        ).bind(thread).fetch_one(&pool).await?;
        assert_eq!(stored_proof, proof, "readback must not rewrite signed evidence");
        assert_eq!(view["backend"]["preview"], preview);
        assert_eq!(view["backend"]["checkpoint"], checkpoint);
        assert_eq!(view["backend"]["release"], release_record);
        assert_eq!(view["backend"]["summary"], summary);
        assert!(view["backend"]["mergeCheckpoint"].is_null());
        assert_eq!(view["backend"]["acceptanceEligible"], false);
        assert_eq!(view["backend"]["answer"], old["backend"]["answer"]);
        assert_eq!(view["phase"], "building");
        assert!(view["backend"]["changes"].is_null());
        assert!(super::checkpoint(&summary).is_err());
        let clients = Clients::configured(org)?;
        assert!(
            released_merge_checkpoint(&state, &scope, &clients, &checkpoint, &inputs, &summary)
                .await?
                .is_none()
        );
        let mut newer = summary.clone();
        newer["status"] = json!("succeeded");
        newer["run"]["commit_sha"] = json!("f".repeat(40));
        record.lock().unwrap().summary = newer;
        let advanced = crate::workspace::project_thread(&state, actor, thread).await?;
        assert_eq!(
            advanced["phase"], "building",
            "historical release cannot complete a new revision"
        );
        assert!(advanced["backend"]["acceptance"].is_null());
        assert!(advanced["backend"]["preview"].is_null());
        assert_ne!(advanced["lifecycle"]["release"]["status"], "verified");
        record.lock().unwrap().summary = summary.clone();
        let mut pending = inputs.clone();
        pending["pendingInputs"] =
            json!({"operationId":"next-feedback","artifactVersions":versions});
        sqlx::query("UPDATE backend_runs SET evidence=$2 WHERE thread_id=$1")
            .bind(thread)
            .bind(pending)
            .execute(&pool)
            .await?;
        let unresolved = crate::workspace::project_thread(&state, actor, thread).await?;
        assert_eq!(unresolved["phase"], "building");
        assert!(unresolved["backend"]["acceptance"].is_null());
        assert_ne!(unresolved["lifecycle"]["release"]["status"], "verified");
        sqlx::query("UPDATE backend_runs SET evidence=$2 WHERE thread_id=$1")
            .bind(thread)
            .bind(&inputs)
            .execute(&pool)
            .await?;
        for (field, value) in [
            ("validated_tree_sha", json!("f".repeat(40))),
            ("actor_id", json!(Uuid::new_v4())),
            ("expected_main_head", json!("f".repeat(40))),
        ] {
            record.lock().unwrap().release[field] = value;
            let rejected = crate::workspace::project_thread(&state, actor, thread).await?;
            assert_eq!(
                rejected["backend"]["status"], "unavailable",
                "unrelated {field}"
            );
            assert!(rejected["backend"]["acceptance"].is_null());
            record.lock().unwrap().release = release_record.clone();
        }
        for (field, value) in [
            ("issuer", Value::Null),
            ("issuer", json!("")),
            ("issuer", json!("   ")),
            ("issuer", json!("x".repeat(257))),
            ("issuer", json!("previous-studio\n")),
            ("issuer", json!(7)),
            ("tenant_id", json!("another-tenant")),
            ("actor_id", json!(Uuid::new_v4())),
            ("artifact_versions", json!([])),
        ] {
            let mut invalid = proof.clone();
            invalid["payload"][field] = value;
            invalid["payload_b64"] =
                json!(STANDARD.encode(serde_json::to_vec(&invalid["payload"])?));
            sqlx::query("UPDATE backend_acceptances SET proof=$2 WHERE thread_id=$1")
                .bind(thread).bind(invalid).execute(&pool).await?;
            let rejected = crate::workspace::project_thread(&state, actor, thread).await?;
            assert_eq!(rejected["backend"]["status"], "unavailable", "invalid proof {field}");
            assert!(rejected["backend"]["acceptance"].is_null());
        }
        let mut inconsistent = proof.clone();
        inconsistent["payload_b64"] = json!(STANDARD.encode(b"{}"));
        sqlx::query("UPDATE backend_acceptances SET proof=$2 WHERE thread_id=$1")
            .bind(thread).bind(inconsistent).execute(&pool).await?;
        let rejected = crate::workspace::project_thread(&state, actor, thread).await?;
        assert_eq!(rejected["backend"]["status"], "unavailable");
        assert!(rejected["backend"]["acceptance"].is_null());
        sqlx::query("UPDATE backend_acceptances SET proof=$2 WHERE thread_id=$1")
            .bind(thread).bind(&proof).execute(&pool).await?;

        record.lock().unwrap().preview["tenant_id"] = json!("another-tenant");
        let foreign = crate::workspace::project_thread(&state, actor, thread).await?;
        assert_eq!(foreign["backend"]["status"], "unavailable");
        assert!(foreign["backend"]["preview"].is_null());
        record.lock().unwrap().preview = preview.clone();
        record.lock().unwrap().unavailable = true;
        let unavailable = crate::workspace::project_thread(&state, actor, thread).await?;
        assert_eq!(unavailable["backend"]["status"], "unavailable");
        assert!(unavailable["backend"]["acceptance"].is_null());
        current_projection_branches(&state, actor, thread, &record).await?;
        // A remote refresh can outlive revocation after the initial read gate.
        // The returned permissions and content must require fresh authorization.
        state.authz.check(actor, org, thread, "edit").await?;
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Refresh edit denial',ARRAY['edit'])")
            .bind(Uuid::new_v4()).bind(org).execute(&pool).await?;
        record.lock().unwrap().revoke_on_summary =
            Some((pool.clone(), org, thread, actor, "Refresh edit denial"));
        let revoked = crate::workspace::project_thread(&state, actor, thread).await?;
        assert_eq!(revoked["permissions"]["read"], true);
        assert_eq!(revoked["permissions"]["edit"], false);
        assert!(record.lock().unwrap().revoke_on_summary.is_none());

        record.lock().unwrap().revoke_on_summary =
            Some((pool.clone(), org, thread, actor, "Viewer"));
        assert!(matches!(
            crate::workspace::project_thread(&state, actor, thread).await,
            Err(AppError::Forbidden)
        ));
        assert!(record.lock().unwrap().revoke_on_summary.is_none());
        Ok::<_, anyhow::Error>(())
    }
    .await;
    unsafe {
        for (name, value) in previous {
            if let Some(value) = value {
                std::env::set_var(name, value);
            } else {
                std::env::remove_var(name);
            }
        }
    }
    server.abort();
    result
}

/// The same isolated owner progresses from a current preview to accepted review
/// and a verified merge; failed reads never manufacture source or release proof.
async fn current_projection_branches(
    state: &AppState,
    actor: Uuid,
    thread: Uuid,
    owner: &Arc<Mutex<Owner>>,
) -> anyhow::Result<()> {
    let acceptance = sqlx::query(
        "SELECT checkpoint,preview FROM backend_acceptances WHERE thread_id=$1 AND operation_id='new-human-acceptance'",
    ).bind(thread).fetch_one(&state.pool).await?;
    let accepted: Value = acceptance.get("checkpoint");
    let accepted_preview: Value = acceptance.get("preview");
    let original_inputs: Value =
        sqlx::query_scalar("SELECT evidence FROM backend_runs WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(&state.pool)
            .await?;
    let scope = scope(state, actor, thread, "read").await?;
    let mut run = accepted["payload"].clone();
    run["checkpoint"] = json!({"current":true,"commit_sha":run["commit_sha"],"validation_id":run["validation_id"],"attestation":{"algorithm":"hmac-sha256","payload_b64":accepted["payload_b64"],"signature_hex":accepted["signature_hex"]}});
    let current = json!({"status":"running","terminal":false,"run":run});
    {
        let mut record = owner.lock().unwrap();
        record.summary = current.clone();
        record.preview = accepted_preview.clone();
        record.preview["preview_id"] = json!("current-unaccepted-preview");
        record.unavailable = false;
    }
    // Model a preview before release completion without changing the saved receipt.
    sqlx::query(
        "UPDATE backend_operations SET state='pending' WHERE resource_id=$1 AND action='release'",
    )
    .bind(thread)
    .execute(&state.pool)
    .await?;
    let (brief, brief_revision) = crate::knowledge_files::artifacts::fixture(
        state,
        actor,
        scope.org,
        thread,
        "document",
        "Execution brief",
        "Frozen execution brief",
    )
    .await?;
    let brief_versions = json!([{"documentId":brief,"version":1,"checkpointId":brief_revision,"revision":brief_revision}]);
    let mut brief_inputs = original_inputs.clone();
    brief_inputs["artifactVersions"] = brief_versions.clone();
    sqlx::query("UPDATE backend_runs SET evidence=$2 WHERE thread_id=$1")
        .bind(thread)
        .bind(&brief_inputs)
        .execute(&state.pool)
        .await?;
    sqlx::query("UPDATE resources SET data=jsonb_set(data,'{body}','\"Later draft\"') WHERE id=$1")
        .bind(brief)
        .execute(&state.pool)
        .await?;
    let prototype = project_thread(state, actor, thread).await?;
    assert_eq!(prototype["phase"], "prototype");
    assert_eq!(prototype["runId"], "original-run");
    assert_eq!(prototype["executionArtifactVersions"], brief_versions);
    assert!(prototype.get("executionBrief").is_none());
    assert_eq!(
        prototype["prototype"]["previewId"],
        "current-unaccepted-preview"
    );
    assert_eq!(
        prototype["prototype"]["commit"],
        accepted["payload"]["commit_sha"]
    );
    assert_eq!(prototype["backend"]["checkpoint"], accepted);
    assert_eq!(
        prototype["backend"]["changes"],
        owner.lock().unwrap().changes
    );
    assert!(prototype["acceptanceOperationId"].is_null());
    owner.lock().unwrap().preview = accepted_preview.clone();
    let reviewed = project_thread(state, actor, thread).await?;
    assert_eq!(reviewed["phase"], "review");
    assert_eq!(reviewed["acceptanceOperationId"], "new-human-acceptance");
    assert_eq!(
        reviewed["backend"]["acceptance"]["operationId"],
        "new-human-acceptance"
    );
    assert_eq!(reviewed["backend"]["acceptanceEligible"], false);
    owner.lock().unwrap().changes_unavailable = true;
    let unavailable = project_thread(state, actor, thread).await?;
    assert_eq!(unavailable["backend"]["sourceStatus"], "unavailable");
    assert!(unavailable["backend"]["changes"].is_null());
    assert_eq!(unavailable["phase"], "review");
    owner.lock().unwrap().changes_unavailable = false;
    let changes = owner.lock().unwrap().changes.clone();
    for field in ["run_id", "project_id", "tenant_id", "base_sha", "head_sha"] {
        owner.lock().unwrap().changes[field] = json!("foreign-scope");
        assert!(
            matches!(
                project_thread(state, actor, thread).await,
                Err(AppError::Unavailable(_))
            ),
            "foreign source evidence: {field}"
        );
        owner.lock().unwrap().changes = changes.clone();
    }
    for (status, stage) in [
        ("failed", "Execution failed"),
        ("paused", "Execution paused"),
        ("cancelled", "Execution cancelled"),
    ] {
        let mut stopped = current.clone();
        stopped["status"] = json!(status);
        stopped["run"]["checkpoint"]["current"] = json!(false);
        owner.lock().unwrap().summary = stopped;
        // The thread's projection derives stage and state from the refreshed status, and its
        // team work's attention says the same, not the stale stored status and phase.
        let view = crate::workspace::project_thread(state, actor, thread).await?;
        assert_eq!(view["state"], "Needs you");
        assert_eq!(view["stage"], stage);
        assert_eq!(
            view["teamWork"]["attention"]["stage"], stage,
            "{}",
            view["teamWork"]
        );
        assert_eq!(view["teamWork"]["attention"]["state"], "Needs you");
        assert_eq!(view["phase"], "building");
        assert!(view["prototype"].is_null());
    }
    // The merge checkpoint has a new validation; the release still binds the
    // original accepted checkpoint, preview and immutable human decision.
    sqlx::query("UPDATE backend_runs SET evidence=$2 WHERE thread_id=$1")
        .bind(thread)
        .bind(&original_inputs)
        .execute(&state.pool)
        .await?;
    sqlx::query(
        "UPDATE backend_operations SET state='complete' WHERE resource_id=$1 AND action='release'",
    )
    .bind(thread)
    .execute(&state.pool)
    .await?;
    let release = owner.lock().unwrap().release.clone();
    let mut merged_payload = accepted["payload"].clone();
    merged_payload["commit_sha"] = release["merge_commit_sha"].clone();
    merged_payload["validation_id"] = json!("current-merge-validation");
    let merge_raw = STANDARD.encode(serde_json::to_vec(&merged_payload)?);
    let mut merged_run = merged_payload.clone();
    merged_run["checkpoint"] = json!({"current":true,"commit_sha":merged_payload["commit_sha"],"validation_id":merged_payload["validation_id"],"attestation":{"algorithm":"hmac-sha256","payload_b64":merge_raw,"signature_hex":"fixture-current-merge-signature"}});
    owner.lock().unwrap().summary = json!({"status":"succeeded","terminal":true,"run":merged_run});
    let released = project_thread(state, actor, thread).await?;
    assert_eq!(released["phase"], "released");
    assert_eq!(released["backend"]["inputsPending"], false);
    assert_eq!(released["backend"]["checkpoint"], accepted);
    assert_eq!(released["backend"]["preview"], accepted_preview);
    assert_eq!(released["backend"]["release"], release);
    assert_eq!(
        released["backend"]["mergeCheckpoint"]["payload"],
        merged_payload
    );
    assert_eq!(released["acceptanceOperationId"], "new-human-acceptance");
    Ok(())
}
