//! Isolated PostgreSQL and mocked owning Release GET; no Run/native/provider effects.
use super::*;
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::get,
};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::{
    str::FromStr,
    sync::{Arc, Mutex},
};

async fn owner(State(record): State<Arc<Mutex<Value>>>, Path(key): Path<String>) -> Json<Value> {
    let record = record.lock().unwrap().clone();
    assert_eq!(record["idempotency_key"], key);
    Json(record)
}
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_postrelease_held_receipt_with_current_merge_checkpoint() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let admin = sqlx::PgPool::connect(&url).await?;
    let schema = format!("postrelease_{}", Uuid::new_v4().simple());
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
            installation: "postrelease".into(),
            smoke_token: None,
            local_container: false,
            agent_mcp_url: None,
            agent_oauth_clients: vec![],
            adam_service_secret: Some("f".repeat(32)),
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        documents: Arc::new(crate::documents::DocumentHub::new(pool.clone()).await?),
    };
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Post-release fixture')")
        .bind(actor)
        .execute(&pool)
        .await?;
    let org = state.authz.bootstrap_org(actor).await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Fixture','fixture','postrelease','project')").bind(project).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id,data) VALUES($1,$2,$2,$1,'project',$3,'{}'),($4,$2,$1,$1,'thread',$3,'{}')").bind(project).bind(org).bind(actor).bind(thread).execute(&pool).await?;
    let scope = Scope {
        org,
        id: thread,
        project,
        tenant: "postrelease".into(),
        backend_project: "project".into(),
    };
    let cp = json!({"tenant_id":"postrelease","project_id":"project","thread_id":thread,"brief_id":thread,"run_id":"original-run","branch_ref":"refs/heads/horde/original-run","commit_sha":"a".repeat(40),"tree_sha":"b".repeat(40),"validation_id":"original-validation","passed_checks":[["check"]],"expected_main_head":"c".repeat(40)});
    let accepted = json!({"payload":cp,"payload_b64":STANDARD.encode(serde_json::to_vec(&cp)?),"signature_hex":"fixture-original-signature"});
    let versions =
        json!([{ "documentId": Uuid::new_v4(), "version":2, "checkpointId":Uuid::new_v4()}]);
    let inputs =
        json!({"artifactVersions":versions,"inputCheckpointValidationId":"original-validation"});
    let preview = json!({"state":"ready","tenant_id":cp["tenant_id"],"project_id":cp["project_id"],"thread_id":cp["thread_id"],"brief_id":cp["brief_id"],"run_id":cp["run_id"],"branch_ref":cp["branch_ref"],"validation_id":cp["validation_id"],"preview_id":"original-preview","commit_sha":cp["commit_sha"],"artifact_digest":format!("fixture@sha256:{}","d".repeat(64))});
    let key = upstream_key(actor, "original-release").replace(':', "-");
    let release = json!({"idempotency_key":key,"state":"succeeded","actor_id":actor,"tenant_id":cp["tenant_id"],"project_id":cp["project_id"],"thread_id":thread,"brief_id":thread,"run_id":cp["run_id"],"branch_ref":cp["branch_ref"],"commit_sha":cp["commit_sha"],"validation_id":cp["validation_id"],"preview_id":preview["preview_id"],"artifact_digest":preview["artifact_digest"],"validated_tree_sha":cp["tree_sha"],"expected_main_head":cp["expected_main_head"],"merge_commit_sha":"e".repeat(40)});
    sqlx::query("INSERT INTO backend_runs(thread_id,org_id,project_id,run_id,submission_operation,evidence) VALUES($1,$2,$3,'original-run','build',$4)").bind(thread).bind(org).bind(project).bind(&inputs).execute(&pool).await?;
    sqlx::query("INSERT INTO backend_acceptances(thread_id,operation_id,actor_id,checkpoint,preview,artifact_versions,policy_revision,proof) VALUES($1,'original-acceptance',$2,$3,$4,$5,1,'{}')").bind(thread).bind(actor).bind(&accepted).bind(&preview).bind(&versions).execute(&pool).await?;
    let mut historical = release.clone();
    historical["state"] = json!("held");
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state,result) VALUES($1,$2,$3,'original-release','release','fixture','{}','complete',$4)").bind(org).bind(thread).bind(actor).bind(json!({"backend":{"release":historical}})).execute(&pool).await?;
    let record = Arc::new(Mutex::new(release.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .route("/v1/releases/{key}", get(owner))
                .with_state(record.clone()),
        )
        .into_future(),
    );
    let names = [
        "FOUNDRY_ADAM_SERVICE_SECRET",
        "FOUNDRY_ADAM_URL",
        "FOUNDRY_RELEASES_URL",
        "FOUNDRY_BACKEND_CREDENTIALS_JSON",
    ];
    let previous: Vec<_> = names
        .iter()
        .map(|name| (*name, std::env::var(name).ok()))
        .collect();
    unsafe {
        std::env::set_var(names[0], "f".repeat(32));
        std::env::set_var(names[1], &origin);
        std::env::set_var(names[2], &origin);
        std::env::set_var(names[3],json!({"project":{"organizationId":org,"tenantId":"postrelease","releasesToken":"fixture-only"}}).to_string());
    }
    let result = async {
        let clients = Clients::configured(org)?;
        let mut merged=cp.clone();merged["commit_sha"]=release["merge_commit_sha"].clone();merged["validation_id"]=json!("trusted-merge-validation");
        let merged_cp=json!({"payload":merged,"payload_b64":STANDARD.encode(serde_json::to_vec(&merged)?),"signature_hex":"fixture-merge-signature"});
        let mut summary=json!({"status":"succeeded","run":merged});
        summary["run"]["checkpoint"]=json!({"current":true,"commit_sha":merged["commit_sha"],"validation_id":merged["validation_id"],"attestation":{"algorithm":"hmac-sha256","payload_b64":merged_cp["payload_b64"],"signature_hex":merged_cp["signature_hex"]}});
        assert_eq!(checkpoint(&summary)?,merged_cp);
        for status in ["running", "queued", "waiting"] {
            let mut active=summary.clone();active["status"]=json!(status);
            assert!(released_merge_checkpoint(&state,&scope,&clients,&merged_cp,&inputs,&active).await?.is_none());
        }
        let mut pending=inputs.clone();pending["pendingInputs"]=json!({"operationId":"not-yet-verified"});
        assert!(released_merge_checkpoint(&state,&scope,&clients,&merged_cp,&pending,&summary).await?.is_none());
        let canonical = released_merge_checkpoint(&state,&scope,&clients,&merged_cp,&inputs,&summary).await?;
        assert_eq!(canonical.as_ref().map(|v|&v.0),Some(&accepted));
        assert_eq!(canonical.as_ref().unwrap().2,release);
        for selected in [&cp["commit_sha"],&merged["commit_sha"]] {
            assert_eq!(revisions::feedback_validation(&json!({"commit":selected}),merged["commit_sha"].as_str().unwrap(),&merged_cp,canonical.as_ref())?,"original-validation");
        }
        assert!(revisions::feedback_validation(&json!({"commit":"unrelated"}),merged["commit_sha"].as_str().unwrap(),&merged_cp,canonical.as_ref()).is_err());

        for (field,value) in [("state",json!("held")),("validated_tree_sha",json!("f".repeat(40))),("run_id",json!("other")),("preview_id",json!("other"))] {
            record.lock().unwrap()[field]=value;
            let result=released_merge_checkpoint(&state,&scope,&clients,&merged_cp,&inputs,&summary).await;
            assert!(result.is_err() || result.unwrap().is_none(),"unrelated {field}");
            *record.lock().unwrap()=release.clone();
        }
        for changed in [
            {let mut s=summary.clone();s["run"]["commit_sha"]=json!("f".repeat(40));s},
            {let mut s=summary.clone();s["run"]["checkpoint"]["attestation"]["signature_hex"]=json!("substitute");s},
        ] {
            assert!(released_merge_checkpoint(&state,&scope,&clients,&merged_cp,&inputs,&changed).await?.is_none());
        }
        for field in ["tenant_id","project_id","thread_id","brief_id","run_id","branch_ref","validation_id"] {
            let mut changed=preview.clone();changed[field]=json!("another-preview-owner");
            sqlx::query("UPDATE backend_acceptances SET preview=$2 WHERE thread_id=$1").bind(thread).bind(changed).execute(&pool).await?;
            assert!(released_merge_checkpoint(&state,&scope,&clients,&merged_cp,&inputs,&summary).await.is_err(),"foreign preview {field}");
        }
        sqlx::query("UPDATE backend_acceptances SET preview=$2 WHERE thread_id=$1").bind(thread).bind(&preview).execute(&pool).await?;
        let mut stale=summary.clone();stale["run"]["checkpoint"]["current"]=json!(false);
        assert!(checkpoint(&stale).is_err());
        assert!(released_merge_checkpoint(&state,&scope,&clients,&merged_cp,&inputs,&stale).await?.is_none());
        let mut changed=inputs.clone();changed["artifactVersions"][0]["version"]=json!(3);
        assert!(released_merge_checkpoint(&state,&scope,&clients,&merged_cp,&changed,&summary).await?.is_none());
        let mut advanced=inputs.clone();advanced["inputCheckpointValidationId"]=json!("another-revision");
        sqlx::query("UPDATE backend_runs SET evidence=$2 WHERE thread_id=$1").bind(thread).bind(&advanced).execute(&pool).await?;
        assert!(released_merge_checkpoint(&state,&scope,&clients,&merged_cp,&inputs,&summary).await?.is_none());
        sqlx::query("UPDATE backend_runs SET evidence=$2 WHERE thread_id=$1").bind(thread).bind(&inputs).execute(&pool).await?;
        let saved:Value=sqlx::query_scalar("SELECT result->'backend'->'release'->'state' FROM backend_operations WHERE resource_id=$1").bind(thread).fetch_one(&pool).await?;
        assert_eq!(saved,"held");
        Ok::<_,anyhow::Error>(())
    }.await;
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
