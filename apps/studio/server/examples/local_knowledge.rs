//! Opt-in local fixture using real System grants, authorization and publication code.
//! Requires a private PostgreSQL database and a private output directory.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{os::unix::fs::PermissionsExt, str::FromStr, sync::Arc};
use studio::{AppState, authz::Authorization, config::Config};
use uuid::Uuid;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let root = std::path::PathBuf::from(std::env::var("SYSTEM_KNOWLEDGE_FIXTURE_DIR")?);
    anyhow::ensure!(root.is_absolute(), "fixture directory must be absolute");
    std::fs::create_dir_all(&root)?;
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
    let admin = PgPool::connect(&url).await?;
    let saved_path = root.join("clients.json");
    let saved: Option<serde_json::Value> = if saved_path.exists() {
        Some(serde_json::from_slice(&std::fs::read(&saved_path)?)?)
    } else {
        None
    };
    let schema = match &saved {
        Some(saved) => saved["schema"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing fixture schema"))?
            .to_owned(),
        None => format!("knowledge_{}", Uuid::new_v4().simple()),
    };
    anyhow::ensure!(
        schema.starts_with("knowledge_")
            && schema
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
        "invalid fixture schema"
    );
    if saved.is_none() {
        sqlx::query(&format!("CREATE SCHEMA {schema}"))
            .execute(&admin)
            .await?;
    } else {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_namespace WHERE nspname=$1)")
                .bind(&schema)
                .fetch_one(&admin)
                .await?;
        anyhow::ensure!(
            exists,
            "persisted fixture schema is missing; refusing to replace its identity"
        );
    }
    let pool = PgPoolOptions::new()
        .max_connections(16)
        .connect_with(PgConnectOptions::from_str(&url)?.options([("search_path", schema.as_str())]))
        .await?;
    studio_db::migrate(&pool).await?;
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:18780".parse()?,
            database_url: url,
            public_origin: "http://localhost:18780".into(),
            web_dir: root.join("web"),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "local-foundation".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: Some(std::env::var("ADAM_STUDIO_SERVICE_SECRET")?),
        }),
        authz: Arc::new(Authorization::new(pool.clone()).await?),
    };
    if saved.is_none() {
        let mut tx = pool.begin().await?;
        let actor = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Local foundation owner')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        let project = Uuid::new_v4();
        let other = Uuid::new_v4();
        for (id, slug) in [(project, "knowledge"), (other, "control")] {
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$3)")
                .bind(id)
                .bind(org)
                .bind(slug)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(id).bind(org).bind(actor).execute(&mut *tx).await?;
        }
        let mut clients = Vec::new();
        for (label, scope) in [
            ("client-a", project),
            ("client-b", project),
            ("other-project", other),
        ] {
            let mut random = [0u8; 32];
            getrandom::fill(&mut random).map_err(|e| anyhow::anyhow!("random: {e}"))?;
            let token = URL_SAFE_NO_PAD.encode(random);
            let id = Uuid::new_v4();
            sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other',$5,$6,now()+interval '4 hours')")
            .bind(id).bind(actor).bind(org).bind(scope).bind(label).bind(format!("{:x}",Sha256::digest(token.as_bytes()))).execute(&mut *tx).await?;
            clients.push(json!({"label":label,"project":scope,"grant":id,"token":token}));
        }
        tx.commit().await?;
        let path = root.join("clients.json");
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(
                &json!({"schema":schema,"project":project,"clients":clients}),
            )?,
        )?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    // As `studio serve`: GitHub is set up once from Studio's settings.
    studio::github::start(state.config.origin())?;
    // As `studio serve`: Studio's own OTLP export, when the OTEL_* variables configure it.
    studio::telemetry::start_own_export();
    let listener = tokio::net::TcpListener::bind(state.config.bind).await?;
    println!("Local knowledge fixture ready on 127.0.0.1:18780; client grants retained privately.");
    axum::serve(listener, studio::router(state))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    pool.close().await;
    // Keep fixture grants and publication identity across controlled service restarts.
    // Explicit test cleanup owns deletion, never ordinary shutdown.
    Ok(())
}
