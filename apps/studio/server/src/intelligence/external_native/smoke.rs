//! Exact native-owner regression against PostgreSQL, with process-local configuration.
use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde::{Deserialize, Serialize};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{str::FromStr, sync::Arc};
use tower::ServiceExt;

const TEST: &str = "intelligence::external_native::smoke::postgres_external_native_affinity";
const ROOT: &str = "external-native-regression-root";
const REVISION: &str = "qualified-original-revision";
const RUNTIME: &str = "https://original-runtime.example/";

#[derive(Serialize, Deserialize)]
struct Fixture {
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    grant: Uuid,
    other_grant: Uuid,
    secret: String,
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_external_native_affinity() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    if let Ok(schema) = std::env::var("NATIVE_AFFINITY_SCHEMA") {
        let pool = scoped_pool(&url, &schema).await?;
        let fixture: Fixture = serde_json::from_str(&std::env::var("NATIVE_AFFINITY_FIXTURE")?)?;
        let state = state(pool.clone(), &url, &fixture.secret).await?;
        let result = exercise(&state, &fixture, &std::env::var("NATIVE_AFFINITY_PHASE")?).await;
        pool.close().await;
        return result;
    }
    let admin = PgPool::connect(&url).await?;
    let schema = format!("native_affinity_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let pool = scoped_pool(&url, &schema).await?;
    let result = run_phases(&pool, &url, &schema).await;
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
    result
}

async fn scoped_pool(url: &str, schema: &str) -> anyhow::Result<PgPool> {
    Ok(PgPoolOptions::new()
        .max_connections(8)
        .connect_with(PgConnectOptions::from_str(url)?.options([("search_path", schema)]))
        .await?)
}

async fn state(pool: PgPool, url: &str, secret: &str) -> anyhow::Result<AppState> {
    Ok(AppState {
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: url.into(),
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "native-affinity-regression".into(),
            smoke_token: None,
            local_container: false,
            agent_mcp_url: None,
            agent_oauth_clients: vec![],
            adam_service_secret: Some(secret.into()),
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        documents: Arc::new(crate::documents::DocumentHub::new(pool.clone()).await?),
        pool,
    })
}

async fn run_phases(pool: &PgPool, url: &str, schema: &str) -> anyhow::Result<()> {
    sqlx::migrate!().run(pool).await?;
    let secret = Uuid::new_v4().to_string();
    let state = state(pool.clone(), url, &secret).await?;
    let actor = Uuid::new_v4();
    let project = Uuid::new_v4();
    let grant = Uuid::new_v4();
    let other_grant = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Native affinity regression')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Native affinity','native-affinity')").bind(project).bind(org).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
    for id in [grant, other_grant] {
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Native affinity',$5,now()+interval '1 hour')").bind(id).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    let fixture = Fixture {
        actor,
        org,
        project,
        grant,
        other_grant,
        secret,
    };
    for phase in ["initial", "changed", "revoked"] {
        if phase == "revoked" {
            sqlx::query("UPDATE agent_connections SET revoked_at=now() WHERE id=$1")
                .bind(grant)
                .execute(pool)
                .await?;
        }
        let current_revision = if phase == "initial" {
            REVISION
        } else {
            "qualified-new-revision"
        };
        let current_runtime = if phase == "initial" {
            RUNTIME
        } else {
            "https://new-runtime.example/"
        };
        let mapping = json!({org.to_string():{"tenantId":"organization-execution","projectId":"chief","applicationId":"system-agent","revision":current_revision,"runtimeUrl":current_runtime}});
        // A child test process gets all configuration before its runtime starts.
        // No unsafe set_var or shared test-process environment changes are needed.
        let output = std::process::Command::new(std::env::current_exe()?)
            .args([
                TEST,
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("NATIVE_AFFINITY_SCHEMA", schema)
            .env("NATIVE_AFFINITY_FIXTURE", serde_json::to_string(&fixture)?)
            .env("NATIVE_AFFINITY_PHASE", phase)
            .env("FOUNDRY_ORGANIZATION_EXECUTION_JSON", mapping.to_string())
            .env("FOUNDRY_ADAM_SERVICE_SECRET", &fixture.secret)
            .output()?;
        anyhow::ensure!(
            output.status.success(),
            "{phase} native affinity regression failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

async fn call(
    state: &AppState,
    path: &str,
    body: Value,
    authorized: bool,
) -> anyhow::Result<(StatusCode, Value)> {
    let mut request = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json");
    if authorized {
        request = request.header(
            "authorization",
            format!(
                "Bearer {}",
                state.config.adam_service_secret.as_deref().unwrap()
            ),
        );
    }
    let response = router()
        .with_state(state.clone())
        .oneshot(request.body(Body::from(body.to_string()))?)
        .await?;
    let status = response.status();
    Ok((
        status,
        serde_json::from_slice(&to_bytes(response.into_body(), 2 * 1024 * 1024).await?)?,
    ))
}

fn admission(grant: Uuid, revision: &str) -> Value {
    json!({"grantId":grant,"sessionId":ROOT,"applicationId":"system-agent","applicationRevision":revision})
}

async fn exercise(state: &AppState, f: &Fixture, phase: &str) -> anyhow::Result<()> {
    let admit_path = "/internal/agent/external-native/admit";
    let lifecycle_path = "/internal/agent/external-native/lifecycle";
    let lifecycle = json!({"grantId":f.grant,"rootSessionId":ROOT});
    if phase == "revoked" {
        assert_eq!(
            call(state, lifecycle_path, lifecycle, true).await?.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            call(state, admit_path, admission(f.grant, REVISION), true)
                .await?
                .0,
            StatusCode::UNAUTHORIZED
        );
        let conversation: Uuid = sqlx::query_scalar("SELECT conversation_id FROM intelligence_external_native_sessions WHERE external_grant_id=$1").bind(f.grant).fetch_one(&state.pool).await?;
        let owner = json!({"conversationId":conversation,"rootSessionId":ROOT,"grantId":f.grant});
        assert_eq!(
            call(state, "/internal/agent/external-native/owner", owner, true)
                .await?
                .0,
            StatusCode::UNAUTHORIZED
        );
        assert!(
            conversations::load(state, f.actor, conversation, "read")
                .await
                .is_err()
        );
        return Ok(());
    }
    assert_eq!(
        call(state, admit_path, admission(f.grant, REVISION), false)
            .await?
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(
            state,
            admit_path,
            admission(f.grant, "wrong-revision"),
            true
        )
        .await?
        .0,
        StatusCode::FORBIDDEN
    );
    let (status, admitted) = call(state, admit_path, admission(f.grant, REVISION), true).await?;
    anyhow::ensure!(status == StatusCode::OK, "admission: {status} {admitted}");
    let conversation: Uuid = serde_json::from_value(admitted["conversationId"].clone())?;
    let replay = call(state, admit_path, admission(f.grant, REVISION), true).await?;
    assert_eq!(replay.0, StatusCode::OK);
    assert_eq!(replay.1["conversationId"], admitted["conversationId"]);
    let owner_check = call(state, lifecycle_path, lifecycle.clone(), true).await?;
    assert_eq!(owner_check.0, StatusCode::OK);
    assert_eq!(owner_check.1["conversationId"], admitted["conversationId"]);
    assert_eq!(owner_check.1["rootSessionId"], ROOT);
    // A deleted/unavailable previously observed source must block replay even
    // though the actor can still read the conversation and project.
    let unavailable_source = Uuid::new_v4();
    sqlx::query("INSERT INTO intelligence_context_sources(org_id,conversation_id,source_id,source_version,actor_id,policy_revision) VALUES($1,$2,$3,1,$4,1)")
        .bind(f.org).bind(conversation).bind(unavailable_source).bind(f.actor).execute(&state.pool).await?;
    assert_eq!(
        call(state, lifecycle_path, lifecycle.clone(), true)
            .await?
            .0,
        StatusCode::FORBIDDEN
    );
    sqlx::query(
        "DELETE FROM intelligence_context_sources WHERE conversation_id=$1 AND source_id=$2",
    )
    .bind(conversation)
    .bind(unavailable_source)
    .execute(&state.pool)
    .await?;
    assert_eq!(
        call(state, lifecycle_path, lifecycle.clone(), true)
            .await?
            .0,
        StatusCode::OK
    );
    // Generic SDK owner keys deliberately do not include the connection grant.
    // Another live grant for the same actor cannot retrieve the original root.
    assert_eq!(
        call(
            state,
            lifecycle_path,
            json!({"grantId":f.other_grant,"rootSessionId":ROOT}),
            true
        )
        .await?
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(state, lifecycle_path, lifecycle.clone(), false)
            .await?
            .0,
        StatusCode::UNAUTHORIZED
    );
    let bound = conversations::load(state, f.actor, conversation, "read").await?;
    assert_eq!(bound.session.as_deref(), Some(ROOT));
    assert_eq!(bound.native_external_grant, Some(f.grant));
    assert_eq!(bound.runtime_url, RUNTIME);
    assert_eq!(bound.application_revision.as_deref(), Some(REVISION));
    let scoped = AppState {
        authz: Arc::new(state.authz.within_project(f.org, f.project, f.other_grant)),
        ..state.clone()
    };
    assert!(matches!(
        conversations::load(&scoped, f.actor, conversation, "read").await,
        Err(AppError::Forbidden)
    ));
    validate_binding(state, conversation, ROOT, Some(f.grant), f.actor, f.org).await?;
    assert!(matches!(
        validate_binding(
            state,
            conversation,
            ROOT,
            Some(f.other_grant),
            f.actor,
            f.org
        )
        .await,
        Err(AppError::Forbidden)
    ));
    assert!(matches!(
        validate_binding(state, conversation, ROOT, None, f.actor, f.org).await,
        Err(AppError::Forbidden)
    ));
    let owner = json!({"conversationId":conversation,"rootSessionId":ROOT,"grantId":f.grant});
    assert_eq!(
        call(state, "/internal/agent/external-native/owner", owner, true)
            .await?
            .0,
        StatusCode::OK
    );
    if phase == "initial" {
        assert_eq!(
            call(state, admit_path, admission(f.other_grant, REVISION), true)
                .await?
                .0,
            StatusCode::CONFLICT
        );
    } else {
        // Current default cannot re-home or rewrite an already admitted root.
        assert_eq!(
            call(
                state,
                admit_path,
                admission(f.grant, "qualified-new-revision"),
                true
            )
            .await?
            .0,
            StatusCode::FORBIDDEN
        );
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM intelligence_external_native_sessions WHERE external_grant_id=$1",
        )
        .bind(f.grant)
        .fetch_one(&state.pool)
        .await?;
        assert_eq!(count, 1);
    }
    Ok(())
}
