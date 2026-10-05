//! Actual workspace read against isolated PostgreSQL and mocked owning read APIs.
use super::*;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::{
    str::FromStr,
    sync::{Arc, Mutex},
};

#[derive(Clone)]
struct Owner {
    summary: Value,
    release: Value,
    preview: Value,
    unavailable: bool,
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
async fn horde(
    State(owner): State<Arc<Mutex<Owner>>>,
    Path((project, operation)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Json<Value> {
    assert_eq!(project, "project");
    assert_eq!(body["task"], "original-run");
    Json(match operation.as_str() {
        "summary" => owner.lock().unwrap().summary.clone(),
        "inspect" => json!({"task":{"id":"original-run"},"questions":[]}),
        "pending_questions" => json!([]),
        _ => panic!("unexpected owning operation: {operation}"),
    })
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_released_readback_replaces_stale_acceptance_without_current_checkpoint()
-> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let admin = sqlx::PgPool::connect(&url).await?;
    let schema = format!("readback_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect_with(PgConnectOptions::from_str(&url)?.options([("search_path", schema.as_str())]))
        .await?;
    let result = exercise(pool.clone(), url).await;
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
    result
}

async fn exercise(pool: sqlx::PgPool, url: String) -> anyhow::Result<()> {
    sqlx::migrate!().run(&pool).await?;
    let actor = Uuid::new_v4();
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let source = Uuid::new_v4();
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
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
            agent_mcp_url: None,
            agent_oauth_clients: vec![],
            adam_service_secret: Some("f".repeat(32)),
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        documents: Arc::new(crate::documents::DocumentHub::new(pool.clone()).await?),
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
        ("issuer", json!("foundry")),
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
        unavailable: false,
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .route("/v1/releases/{key}", get(release))
                .route("/v1/previews/{id}", get(owning_preview))
                .route("/v1/projects/{project}/operations/{operation}", post(horde))
                .with_state(record.clone()),
        )
        .into_future(),
    );
    let settings=[("FOUNDRY_ADAM_SERVICE_SECRET","f".repeat(32)),("FOUNDRY_ADAM_URL",origin.clone()),("FOUNDRY_HORDE_URL",origin.clone()),("FOUNDRY_RELEASES_URL",origin), ("FOUNDRY_BACKEND_CREDENTIALS_JSON",json!({"project":{"organizationId":org,"tenantId":"readback","hordeToken":"fixture-only","releasesToken":"fixture-only"}}).to_string())];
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
        assert_eq!(
            view["backend"]["acceptance"]["payload_b64"],
            proof["payload_b64"]
        );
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
        record.lock().unwrap().preview["tenant_id"] = json!("another-tenant");
        let foreign = crate::workspace::project_thread(&state, actor, thread).await?;
        assert_eq!(foreign["backend"]["status"], "unavailable");
        assert!(foreign["backend"]["preview"].is_null());
        record.lock().unwrap().preview = preview.clone();
        record.lock().unwrap().unavailable = true;
        let unavailable = crate::workspace::project_thread(&state, actor, thread).await?;
        assert_eq!(unavailable["backend"]["status"], "unavailable");
        assert!(unavailable["backend"]["acceptance"].is_null());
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
