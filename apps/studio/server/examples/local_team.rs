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
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("studio=info")),
        )
        .try_init();
    studio::sandbox_access::require()?;
    let url = std::env::var("TEST_DATABASE_URL")?;
    let root = std::path::PathBuf::from(std::env::var("SYSTEM_TEAM_FIXTURE_DIR")?);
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
        None => format!("team_{}", Uuid::new_v4().simple()),
    };
    anyhow::ensure!(
        schema.starts_with("team_")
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
    // Defaults retain the original fixture ports; a new candidate selects its own.
    let bind = std::env::var("SYSTEM_TEAM_BIND").unwrap_or_else(|_| "127.0.0.1:18790".into());
    let public = std::env::var("SYSTEM_TEAM_PUBLIC_ORIGIN")
        .unwrap_or_else(|_| "http://localhost:18790".into());
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: bind.parse()?,
            database_url: url,
            public_origin: public,
            web_dir: studio_core::env::var("STUDIO_WEB_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|_| root.join("web")),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "team-alignment".into(),
            smoke_token: Some(studio_core::env::var("STUDIO_SMOKE_TOKEN")?),
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: Some(std::env::var("ADAM_STUDIO_SERVICE_SECRET")?),
        }),
        authz: Arc::new(Authorization::new(pool.clone()).await?),
    };
    if saved.is_none() {
        let mut tx = pool.begin().await?;
        let actor = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name,google_subject) VALUES($1,'Local founder','smoke:team-founder')")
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
        let teammate = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name,google_subject) VALUES($1,'Demo teammate','smoke:team-demo')").bind(teammate).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org)
            .bind(teammate)
            .execute(&mut *tx)
            .await?;
        let role = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Demo contributor',ARRAY['read','comment','edit','execute','create'])").bind(role).bind(org).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable) VALUES($1,$2,$3,'user',$4,$5,'allow',false)").bind(Uuid::new_v4()).bind(org).bind(project).bind(teammate).bind(role).execute(&mut *tx).await?;
        let mut clients = Vec::new();
        for (label, scope) in [
            ("client-a", project),
            ("client-b", project),
            ("other-project", other),
        ] {
            let member = if label == "client-b" { teammate } else { actor };
            let mut random = [0u8; 32];
            getrandom::fill(&mut random).map_err(|e| anyhow::anyhow!("random: {e}"))?;
            let token = URL_SAFE_NO_PAD.encode(random);
            let id = Uuid::new_v4();
            sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other',$5,$6,now()+interval '4 hours')")
            .bind(id).bind(member).bind(org).bind(scope).bind(label).bind(format!("{:x}",Sha256::digest(token.as_bytes()))).execute(&mut *tx).await?;
            clients.push(
                json!({"label":label,"actor":member,"project":scope,"grant":id,"token":token}),
            );
        }
        tx.commit().await?;
        let path = root.join("clients.json");
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(
                &json!({"schema":schema,"organization":org,"project":project,"clients":clients}),
            )?,
        )?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    refresh_local_git_address(&pool, &root).await?;
    seed_logins(&pool, &root).await?;
    seed_vertex_connection(&pool, &saved_path).await?;
    // `cargo dev` opts in so a developer's retained grants outlive a restart;
    // qualification candidates keep the original fixed expiry.
    if std::env::var("SYSTEM_TEAM_RENEW_GRANTS").as_deref() == Ok("1") {
        let clients: serde_json::Value = serde_json::from_slice(&std::fs::read(&saved_path)?)?;
        let grants: Vec<Uuid> = clients["clients"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|client| client["grant"].as_str()?.parse().ok())
            .collect();
        let renewed = sqlx::query("UPDATE agent_connections SET expires_at=now()+interval '24 hours' WHERE id=ANY($1) AND revoked_at IS NULL")
            .bind(&grants)
            .execute(&pool)
            .await?
            .rows_affected();
        println!("Renewed {renewed} local client grants for 24 hours.");
    }
    let worker_state = state.clone();
    let worker = tokio::spawn(async move {
        loop {
            if let Err(error) = studio::team_work::dispatch_one(&worker_state).await {
                eprintln!("Team delivery pending: {error}");
            }
            if let Err(error) = studio::team_work::reconcile_one(&worker_state).await {
                tracing::warn!(%error, "Team lifecycle reconciliation pending");
            }
            if let Err(error) =
                studio::integrations::sync_conversation_transcripts(&worker_state).await
            {
                tracing::warn!(%error, "Conversation transcript sync pending");
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    });
    // As `studio serve`: every project gets its Chief workspace, or Chief has
    // nowhere to reason and falls back to the credential-free host bridge.
    let workspace_state = state.clone();
    let workspace_sweep = tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(
            studio::team_work::workspace::ENSURE_INTERVAL_SECONDS,
        ));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            if let Err(error) = studio::team_work::workspace::ensure_all(&workspace_state).await {
                tracing::warn!(%error, "Team workspace sweep pending");
            }
        }
    });
    // As `studio serve`: private memory dreaming runs on its own loop.
    let dreaming = tokio::spawn(studio::intelligence::memory::dreaming::run(state.clone()));
    // As `studio serve`: MCP Events reach subscribers and Studio-configured webhooks.
    tokio::spawn(studio::system_mcp::events::run(state.clone()));
    studio::github::require(state.config.origin())?;
    studio::github::verify().await?;
    tokio::spawn(studio::github::tokens::run(state.clone()));
    // As `studio serve`: project snapshot rebuild triggers.
    tokio::spawn(studio::dependency_preparations::run(state.clone()));
    // Product vocabulary: scan project code when it moves, as the Studio server does.
    tokio::spawn(studio::vocabulary::watch(state.clone()));
    // As `studio serve`: Source merges approved Our Git changes and keeps settled thread
    // branches current with their base branch.
    tokio::spawn(studio::source::run(state.clone()));
    // As `studio serve`: verify invited members' addresses still left unverified.
    tokio::spawn(studio::auth::email_verification::heal_at_startup(
        state.clone(),
    ));
    let listener = tokio::net::TcpListener::bind(state.config.bind).await?;
    println!("Local team fixture ready on {bind}; client grants retained privately.");
    // Provider writes call back into Studio for authorization, so poll the import
    // alongside the HTTP server after binding its listener.
    let import = async {
        // Explicit operator opt-in only: never discover or copy a personal sign-in
        // merely because this local fixture is starting.
        if let Some(path) = std::env::var_os("SYSTEM_TEAM_IMPORT_CODEX") {
            let receipt = root.join("codex-import-operation.json");
            let operation: Uuid = if receipt.exists() {
                serde_json::from_slice(&std::fs::read(&receipt)?)?
            } else {
                let operation = Uuid::new_v4();
                std::fs::write(&receipt, serde_json::to_vec(&operation)?)?;
                std::fs::set_permissions(&receipt, std::fs::Permissions::from_mode(0o600))?;
                operation
            };
            let actor: Uuid = sqlx::query_scalar(
                "SELECT id FROM users WHERE google_subject='smoke:team-founder' AND active",
            )
            .fetch_one(&pool)
            .await?;
            studio::providers::import_local_codex(
                &state,
                actor,
                std::path::Path::new(&path),
                operation,
            )
            .await?;
            println!("Local coding connection imported for the fixture founder.");
        }
        Ok::<(), anyhow::Error>(())
    };
    let server = async {
        axum::serve(listener, studio::router(state.clone()))
            .with_graceful_shutdown(async {
                let _ = tokio::signal::ctrl_c().await;
            })
            .await?;
        Ok::<(), anyhow::Error>(())
    };
    tokio::try_join!(server, import)?;
    worker.abort();
    dreaming.abort();
    workspace_sweep.abort();
    pool.close().await;
    // Keep fixture grants and publication identity across controlled service restarts.
    // Explicit test cleanup owns deletion, never ordinary shutdown.
    Ok(())
}

/// With native Vertex configured, the organization gets the default Vertex connection an
/// administrator would otherwise add on the Models page, authorized by the founder. Without
/// it Studio cannot give a Chief conversation a bounded Vertex budget. A changed binding
/// (another Google Cloud project) revokes the old default and adds a new one.
async fn seed_vertex_connection(pool: &PgPool, clients: &std::path::Path) -> anyhow::Result<()> {
    let Some(config) = studio_core::model_access_vertex_config::from_env()? else {
        return Ok(());
    };
    let provider = studio_core::model_access_vertex_config::PROVIDER;
    let binding = config.binding.value()?;
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(clients)?)?;
    let org: Uuid = saved["organization"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing fixture organization"))?
        .parse()?;
    let mut tx = pool.begin().await?;
    let current: Option<serde_json::Value> = sqlx::query_scalar("SELECT provider_binding FROM model_connections WHERE org_id=$1 AND provider=$2 AND tenant_id=$3 AND is_default AND state='active' FOR UPDATE")
        .bind(org).bind(provider).bind(&config.admission.tenant).fetch_optional(&mut *tx).await?.flatten();
    if current.as_ref() == Some(&binding) {
        return Ok(());
    }
    let founder: Uuid =
        sqlx::query_scalar("SELECT id FROM users WHERE google_subject='smoke:team-founder'")
            .fetch_one(&mut *tx)
            .await?;
    sqlx::query("UPDATE model_connections SET state='revoked',is_default=false,updated_at=now() WHERE org_id=$1 AND provider=$2 AND is_default")
        .bind(org).bind(provider).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO model_connections(id,org_id,tenant_id,provider,ownership,label,state,provider_binding,authorized_by,is_default) VALUES($1,$2,$3,$4,'platform','Local Vertex','active',$5,$6,true)")
        .bind(Uuid::new_v4()).bind(org).bind(&config.admission.tenant).bind(provider).bind(&binding).bind(founder)
        .execute(&mut *tx).await?;
    tx.commit().await?;
    println!("Seeded the default Vertex model connection.");
    Ok(())
}

/// With a configured identity service, the founder and teammate sign in through it: each gets
/// a verified password account linked to its fixture user. `cargo dev login` prints them from
/// the private logins file; a new identity service (another issuer) gets new accounts.
async fn seed_logins(pool: &PgPool, root: &std::path::Path) -> anyhow::Result<()> {
    use studio::auth::identity::{IdentityConfig, ZitadelClient};
    let Some(config) = IdentityConfig::from_env()? else {
        return Ok(());
    };
    let path = root.join("logins.json");
    let mut logins: serde_json::Value = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(error) => return Err(error.into()),
    };
    if logins["issuer"] != json!(config.issuer) {
        logins = json!({"issuer": config.issuer, "accounts": {}});
    }
    let client = ZitadelClient::new(config.clone())?;
    for (fixture, email, name) in [
        ("smoke:team-founder", "founder@example.com", "Local founder"),
        ("smoke:team-demo", "teammate@example.com", "Demo teammate"),
    ] {
        let user: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE google_subject=$1")
            .bind(fixture)
            .fetch_one(pool)
            .await?;
        // A real sign-in records the member's email; commits they start are authored with it.
        sqlx::query("UPDATE users SET email=$2 WHERE id=$1 AND email IS NULL")
            .bind(user)
            .bind(email)
            .execute(pool)
            .await?;
        if !logins["accounts"][fixture].is_object() {
            let mut random = [0u8; 18];
            getrandom::fill(&mut random).map_err(|e| anyhow::anyhow!("random: {e}"))?;
            // Meets any complexity policy: upper, lower, digit and symbol.
            let password = format!("Dev-{}-7a", URL_SAFE_NO_PAD.encode(random));
            let subject = client.create_local_account(email, name, &password).await?;
            logins["accounts"][fixture] =
                json!({"email": email, "password": password, "subject": subject});
            write_private(&path, &logins)?;
        }
        let subject = logins["accounts"][fixture]["subject"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("logins file is missing a subject"))?;
        let principal = system_identity::Principal::new(&config.issuer, subject)?;
        sqlx::query("INSERT INTO external_identities(id,user_id,issuer,subject) SELECT $1,$2,$3,$4 WHERE NOT EXISTS(SELECT 1 FROM external_identities WHERE issuer=$3 AND subject=$4)")
            .bind(Uuid::new_v4())
            .bind(user)
            .bind(principal.issuer())
            .bind(principal.subject())
            .execute(pool)
            .await?;
        // Only the owning local launcher opts its seeded founder into installation
        // administration. Organization founders in other profiles gain no authority.
        if fixture == "smoke:team-founder"
            && std::env::var("SYSTEM_TEAM_BOOTSTRAP_INSTANCE_OWNER").as_deref() == Ok("1")
        {
            anyhow::ensure!(
                !config.hosted,
                "Local owner bootstrap cannot run in hosted mode"
            );
            sqlx::query("INSERT INTO identity_administrators(identity_id) SELECT id FROM external_identities WHERE user_id=$1 AND issuer=$2 AND subject=$3 ON CONFLICT DO NOTHING")
                .bind(user).bind(principal.issuer()).bind(principal.subject()).execute(pool).await?;
        }
    }
    Ok(())
}

fn write_private(path: &std::path::Path, value: &serde_json::Value) -> anyhow::Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).or_else(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            Ok(())
        } else {
            Err(error)
        }
    })?;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?
        .write_all(&serde_json::to_vec_pretty(value)?)?;
    Ok(())
}

/// The bundled Git service retains its repositories when the developer changes networks.
/// Rebind only connections to its previously recorded address, never external providers.
async fn refresh_local_git_address(pool: &PgPool, root: &std::path::Path) -> anyhow::Result<()> {
    if std::env::var("SYSTEM_TEAM_MANAGED_OUR_GIT").as_deref() != Ok("1") {
        return Ok(());
    }
    let current = std::env::var("STUDIO_OUR_GIT_URL")?;
    let addresses = std::env::var("STUDIO_OUR_GIT_ALLOWED_IPS")?;
    let path = root.join("our-git-origin.json");
    if path.exists() {
        let previous: String = serde_json::from_slice(&std::fs::read(&path)?)?;
        if previous != current {
            let mut tx = pool.begin().await?;
            let changed = sqlx::query(
                "UPDATE provider_connections c SET
                   public_config=jsonb_set(jsonb_set(c.public_config,'{remote}',
                     to_jsonb($2::text || r.full_name || '.git')),'{allowedIps}',to_jsonb($3::text)),
                   revision=c.revision+1,updated_at=now()
                 FROM our_git_repositories r
                 WHERE r.id=c.id AND c.library_id='our-git' AND c.method='token'
                   AND c.state='active' AND c.public_config->>'remote'=$1::text || r.full_name || '.git'",
            )
            .bind(&previous)
            .bind(&current)
            .bind(&addresses)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            // Recorded checkouts pin both identity and endpoint. Move their address only
            // when the same project still owns the same active bundled repository.
            sqlx::query(
                "UPDATE thread_source_bindings b SET repositories=(
                   SELECT jsonb_agg(CASE WHEN EXISTS(
                     SELECT 1 FROM our_git_repositories r JOIN provider_connections c ON c.id=r.id
                     WHERE r.project_id=b.project_id AND r.id::text=item->>'repositoryId'
                       AND c.library_id='our-git' AND c.state='active'
                       AND item->>'provider'='our_git'
                       AND item->>'fullName'=r.full_name
                       AND item->>'remote'=$1::text || r.full_name || '.git'
                       AND c.public_config->>'remote'=$2::text || r.full_name || '.git'
                   ) THEN jsonb_set(item,'{remote}',to_jsonb($2::text || (item->>'fullName') || '.git'))
                     ELSE item END ORDER BY ordinal)
                   FROM jsonb_array_elements(b.repositories) WITH ORDINALITY AS entries(item,ordinal))
                 WHERE jsonb_array_length(b.repositories)>0",
            )
            .bind(&previous)
            .bind(&current)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            println!("Refreshed {changed} retained local Git connections after an address change.");
        }
    }
    std::fs::write(&path, serde_json::to_vec(&current)?)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}
