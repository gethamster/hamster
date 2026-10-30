use sqlx::postgres::PgPoolOptions;
use std::sync::Arc;
use studio::{AppState, authz::Authorization, config::Config};
use studio_db::MigrateMode;
use tracing_subscriber::EnvFilter;

const USAGE: &str = "usage: studio [migrate | db reset --confirm <database> | transcripts backfill | identity bind --user UUID --subject ID --plan FILE [--installation-admin] [--recovery] [--confirm UUID]]";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("studio=info,studio_db=info,tower_http=info")),
        )
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] => serve().await,
        ["migrate"] => {
            let pool = PgPoolOptions::new()
                .max_connections(1)
                .connect(&std::env::var("DATABASE_URL")?)
                .await?;
            studio_db::migrate(&pool).await?;
            tracing::info!("Studio schema is current");
            Ok(())
        }
        ["db", "reset", "--confirm", database] => {
            studio_db::reset_local(&std::env::var("DATABASE_URL")?, database).await?;
            tracing::info!(database, "Local Studio database reset");
            Ok(())
        }
        ["transcripts", "backfill"] => backfill().await,
        ["identity", "bind", rest @ ..] => identity_bind(rest).await,
        _ => anyhow::bail!(USAGE),
    }
}

/// Offline recovery never creates provider credentials; preview and execution use the same flags.
async fn identity_bind(args: &[&str]) -> anyhow::Result<()> {
    use studio::auth::identity_operator::{self, BindingPlan};
    let mut user = None;
    let mut subject = None;
    let mut path = None;
    let mut confirmation = None;
    let mut installation_admin = false;
    let mut recovery = false;
    let mut position = 0;
    while position < args.len() {
        match args[position] {
            "--installation-admin" => installation_admin = true,
            "--recovery" => recovery = true,
            flag @ ("--user" | "--subject" | "--plan" | "--confirm") => {
                position += 1;
                let value = args.get(position).ok_or_else(|| anyhow::anyhow!(USAGE))?;
                match flag {
                    "--user" => user = Some(value.parse::<uuid::Uuid>()?),
                    "--subject" => subject = Some(*value),
                    "--plan" => path = Some(std::path::PathBuf::from(value)),
                    "--confirm" => confirmation = Some(value.parse::<uuid::Uuid>()?),
                    _ => unreachable!(),
                }
            }
            _ => anyhow::bail!(USAGE),
        }
        position += 1;
    }
    let user = user.ok_or_else(|| anyhow::anyhow!(USAGE))?;
    let subject = subject.ok_or_else(|| anyhow::anyhow!(USAGE))?;
    let path = path.ok_or_else(|| anyhow::anyhow!(USAGE))?;
    let config = Arc::new(Config::from_env()?);
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&config.database_url)
        .await?;
    studio_db::prepare(&pool, MigrateMode::Verify).await?;
    let state = AppState {
        authz: Arc::new(Authorization::new(pool.clone()).await?),
        pool,
        config,
    };
    if let Some(confirmation) = confirmation {
        let metadata = std::fs::symlink_metadata(&path)?;
        anyhow::ensure!(
            metadata.is_file() && metadata.len() < 16384,
            "binding plan must be a bounded regular file"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            anyhow::ensure!(
                metadata.permissions().mode() & 0o077 == 0 && metadata.nlink() == 1,
                "binding plan must be private and not linked"
            );
        }
        let plan: BindingPlan = serde_json::from_slice(&std::fs::read(&path)?)?;
        anyhow::ensure!(
            plan.user_id == user
                && plan.subject == subject
                && plan.installation_admin == installation_admin
                && plan.recovery == recovery,
            "binding flags differ from reviewed plan"
        );
        identity_operator::execute(&state, &plan, confirmation).await?;
        println!(
            "{}",
            serde_json::json!({"userId":user,"subject":subject,"installationAdmin":installation_admin,"recovery":recovery,"outcome":"bound","legacyCredentialsPreserved":true})
        );
    } else {
        let plan =
            identity_operator::preview(&state, user, subject, installation_admin, recovery).await?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        use std::io::Write;
        let mut file = options.open(&path)?;
        file.write_all(serde_json::to_string_pretty(&plan)?.as_bytes())?;
        file.sync_all()?;
        println!("{}", serde_json::to_string_pretty(&plan)?);
        tracing::info!(
            "Binding preview saved; review the exact user, issuer, subject and installation-admin flag, then repeat with --confirm <user UUID>"
        );
    }
    Ok(())
}

/// Copies every live harness session into Studio once (ADR 0008), reporting the conversations
/// whose sandbox is already gone.
async fn backfill() -> anyhow::Result<()> {
    let config = Arc::new(Config::from_env()?);
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&config.database_url)
        .await?;
    studio_db::prepare(&pool, MigrateMode::Verify).await?;
    let state = AppState {
        pool: pool.clone(),
        config,
        authz: Arc::new(Authorization::new(pool).await?),
    };
    let report = studio::integrations::backfill_transcripts(&state).await?;
    tracing::info!(
        conversations = report.conversations,
        events = report.events,
        unrecoverable = report.lost.len(),
        "Transcript backfill complete"
    );
    for conversation in &report.lost {
        tracing::warn!(%conversation, "Harness session is gone; earlier history is unrecoverable");
    }
    Ok(())
}

async fn serve() -> anyhow::Result<()> {
    let config = Arc::new(Config::from_env()?);
    let mode = match std::env::var("STUDIO_MIGRATE") {
        Ok(value) => value.parse()?,
        Err(_) => MigrateMode::default(),
    };
    let pool = PgPoolOptions::new()
        .max_connections(12)
        .connect(&config.database_url)
        .await?;
    studio_db::prepare(&pool, mode).await?;
    let state = AppState {
        pool: pool.clone(),
        config: config.clone(),
        authz: Arc::new(Authorization::new(pool.clone()).await?),
    };
    let team_state = state.clone();
    let team_dispatch = tokio::spawn(async move {
        loop {
            if let Err(error) = studio::team_work::dispatch_one(&team_state).await {
                tracing::warn!(error = %error, "Team delivery awaits reconciliation");
            }
            if let Err(error) = studio::team_work::reconcile_one(&team_state).await {
                tracing::warn!(%error, "Team lifecycle reconciliation pending");
            }
            if let Err(error) =
                studio::integrations::sync_conversation_transcripts(&team_state).await
            {
                tracing::warn!(%error, "Conversation transcript sync pending");
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    });
    let shutdown = shutdown()?;
    let listener = tokio::net::TcpListener::bind(config.bind).await?;
    tracing::info!(address = %config.bind, installation = %config.installation, "Studio listening");
    axum::serve(
        listener,
        studio::router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await?;
    team_dispatch.abort();
    Ok(())
}

#[cfg(unix)]
fn shutdown() -> anyhow::Result<impl Future<Output = ()> + Send + 'static> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {},
            _ = terminate.recv() => {},
        }
    })
}

#[cfg(not(unix))]
fn shutdown() -> anyhow::Result<impl Future<Output = ()> + Send + 'static> {
    Ok(async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "interrupt signal unavailable");
        }
    })
}
