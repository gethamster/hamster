use sqlx::postgres::PgPoolOptions;
use std::sync::Arc;
use studio::{AppState, authz::Authorization, config::Config};
use studio_db::MigrateMode;
use tracing_subscriber::{EnvFilter, prelude::*};

const USAGE: &str = "usage: studio [migrate | db reset --confirm <database> | transcripts backfill | memory reindex | foundry cutover <org> <actor> [--keep-extra <project>] [--apply <confirmation>]]";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    studio::platform_telemetry::resolve_source_revision();
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer().with_filter(
                EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                    EnvFilter::new("studio=info,studio_db=info,tower_http=info")
                }),
            ),
        )
        .with(
            studio::platform_telemetry::ErrorLayer
                .with_filter(tracing_subscriber::filter::LevelFilter::WARN),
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
        ["memory", "reindex"] => reindex_memory().await,
        ["foundry", "cutover", org, actor] => foundry_cutover(org, actor, None, None).await,
        ["foundry", "cutover", org, actor, "--keep-extra", project] => {
            foundry_cutover(org, actor, Some(project), None).await
        }
        ["foundry", "cutover", org, actor, "--apply", confirmation] => {
            foundry_cutover(org, actor, None, Some(confirmation)).await
        }
        [
            "foundry",
            "cutover",
            org,
            actor,
            "--keep-extra",
            project,
            "--apply",
            confirmation,
        ] => foundry_cutover(org, actor, Some(project), Some(confirmation)).await,
        _ => anyhow::bail!(USAGE),
    }
}

async fn foundry_cutover(
    org: &str,
    actor: &str,
    retained_project: Option<&str>,
    confirmation: Option<&str>,
) -> anyhow::Result<()> {
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&std::env::var("DATABASE_URL")?)
        .await?;
    studio_db::prepare(&pool, MigrateMode::Verify).await?;
    let result = studio::project_cutover::run(
        &pool,
        org.parse()?,
        actor.parse()?,
        retained_project.map(str::parse).transpose()?,
        confirmation,
    )
    .await?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

/// Rebuilds the derived private-memory recall projection from each owner's head manifest
/// (ADR 0011), as after a database restore.
async fn reindex_memory() -> anyhow::Result<()> {
    let config = Arc::new(Config::from_env()?);
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&config.database_url)
        .await?;
    studio_db::prepare(&pool, MigrateMode::Verify).await?;
    let state = AppState {
        pool: pool.clone(),
        config,
        authz: Arc::new(Authorization::new(pool).await?),
    };
    let storage = studio::knowledge_files::Storage::configured()?;
    let (owners, facts) =
        studio::intelligence::memory::store::reindex_all(&state, &storage).await?;
    tracing::info!(owners, facts, "Private memory recall projection rebuilt");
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

/// Keeps a pooled connection only when it is outside a server transaction.
///
/// sqlx 0.8 leaves `BEGIN` open on the server when a `begin()` future is
/// dropped before it completes, and its rollback guard does nothing at that
/// depth. Reusing the connection would run later queries inside that stray
/// transaction, and the next `SET TRANSACTION ISOLATION LEVEL` would fail.
/// A bare string runs over the simple protocol, where `now()` equals
/// `statement_timestamp()` unless an earlier statement opened the transaction.
async fn outside_transaction(conn: &mut sqlx::PgConnection) -> Result<bool, sqlx::Error> {
    use sqlx::{Executor, Row};
    let idle: bool = conn
        .fetch_one("SELECT now() = statement_timestamp()")
        .await?
        .try_get(0)?;
    if !idle {
        tracing::warn!("Discarded a pooled connection left inside a transaction");
    }
    Ok(idle)
}

async fn serve() -> anyhow::Result<()> {
    let config = Arc::new(Config::from_env()?);
    studio_identity::sandbox_access::require()?;
    studio::github::start(config.origin())?;
    studio::team_work::capacity::require()?;
    let mode = match std::env::var("STUDIO_MIGRATE") {
        Ok(value) => value.parse()?,
        Err(_) => MigrateMode::default(),
    };
    let pool = PgPoolOptions::new()
        .max_connections(12)
        // The check below replaces the idle ping, so an acquire stays one round trip.
        .test_before_acquire(false)
        .before_acquire(|conn, _| Box::pin(outside_transaction(conn)))
        .connect(&config.database_url)
        .await?;
    studio_db::prepare(&pool, mode).await?;
    if let Ok(Some(identity)) = studio_identity::auth::identity::IdentityConfig::from_env() {
        let retired =
            studio_identity::auth::identity::retire_former_owners(&pool, &identity).await?;
        if retired > 0 {
            tracing::info!(retired, "Removed installation authority from former owners");
        }
    }
    let state = AppState {
        pool: pool.clone(),
        config: config.clone(),
        authz: Arc::new(Authorization::new(pool.clone()).await?),
    };
    let platform_telemetry = studio::platform_telemetry::start(pool.clone());
    let telemetry_project = studio::telemetry::start_installation_project(state.clone());
    let team_state = state.clone();
    let team_dispatch = tokio::spawn(async move {
        loop {
            if let Err(error) = studio::team_work::dispatch_one(&team_state).await {
                tracing::warn!(error = %error, "Team delivery awaits reconciliation");
            }
            if let Err(error) = studio::team_work::reconcile_one(&team_state).await {
                tracing::warn!(%error, "Team lifecycle reconciliation pending");
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    });
    let chief_state = state.clone();
    let chief_dispatch = tokio::spawn(async move {
        loop {
            if let Err(error) = studio::integrations::dispatch_chief_message(&chief_state).await {
                tracing::warn!(%error, "Chief message delivery awaits reconciliation");
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    });
    // Catch-up copies of sessions nobody is reading live (a turn that runs on after its caller
    // left) run on their own, so a slow harness read never delays team dispatch.
    let transcript_state = state.clone();
    let transcript_sync = tokio::spawn(async move {
        loop {
            match studio::integrations::sync_conversation_transcripts(&transcript_state).await {
                Err(error) if studio::team_work::workspace::is_starting(&error) => {
                    tracing::debug!(%error, "Conversation transcript sync pending");
                }
                Err(error) => tracing::warn!(%error, "Conversation transcript sync pending"),
                Ok(_) => {}
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    });
    // Private memory dreaming claims one owner at a time on its own loop.
    let dreaming = tokio::spawn(studio::intelligence::memory::dreaming::run(state.clone()));
    let signals_discovery = studio::signal_discovery::start(state.clone())?;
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
    // Idle conversations move to the organization's current Agent so retained owners drain.
    let owner_state = state.clone();
    let owner_move = tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(
            studio::integrations::current_owner::INTERVAL_SECONDS,
        ));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            if let Err(error) = studio::integrations::current_owner::move_idle(&owner_state).await {
                tracing::warn!(%error, "Moving conversations to the current Agent pending");
            }
        }
    });
    // MCP Events: deliver stored Discovery and delivery-thread changes to subscribers.
    let event_sweep = tokio::spawn(studio::system_mcp::events::run(state.clone()));
    // Installation tokens for project repositories, renewed before they expire.
    let github_rotation = tokio::spawn(studio::github::tokens::run(state.clone()));
    let source_merges = tokio::spawn(studio::source::run(state.clone()));
    let dependency_preparations = tokio::spawn(studio::dependency_preparations::run(state.clone()));
    // Product vocabulary: scan project code when it moves, for term anchors.
    let vocabulary_watch = tokio::spawn(studio::vocabulary::watch(state.clone()));
    // Continuations from before migration 0117 are linked to their recovery; the task
    // stops once none is left.
    let continuation_links = tokio::spawn(studio::team_work::link_continuations(state.clone()));
    // Our Git repositories created before migration 0121 get the base-branch rules
    // creation now sets; the task stops once none is left to check.
    let our_git_policies = tokio::spawn(studio::source::converge_policies(state.clone()));
    // Members who accepted an email invitation before recovery verified addresses can
    // still hold an unverified one, which Our Git refuses; verify them once.
    let member_emails = tokio::spawn(studio::auth::email_verification::heal_at_startup(
        state.clone(),
    ));
    let update_poller = studio::system_updates::start_poller();
    let shutdown = shutdown()?;
    let listener = bind_listener(config.bind)?;
    tracing::info!(address = %config.bind, installation = %config.installation, "Studio listening");
    axum::serve(
        listener,
        studio::router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await?;
    if let Some(exporter) = platform_telemetry {
        if let Err(error) = studio::platform_telemetry::flush(&pool).await {
            tracing::warn!(%error, "Final telemetry flush unavailable");
        }
        exporter.abort();
    }
    team_dispatch.abort();
    if let Some(task) = telemetry_project {
        task.abort();
    }
    chief_dispatch.abort();
    transcript_sync.abort();
    dreaming.abort();
    if let Some(worker) = signals_discovery {
        worker.abort();
    }
    workspace_sweep.abort();
    owner_move.abort();
    event_sweep.abort();
    github_rotation.abort();
    source_merges.abort();
    dependency_preparations.abort();
    vocabulary_watch.abort();
    continuation_links.abort();
    our_git_policies.abort();
    member_emails.abort();
    if let Some(poller) = update_poller {
        poller.abort();
    }
    Ok(())
}

/// Binds Studio's listener so a replacement Studio can bind the same port
/// before this one stops, keeping requests answered during an update.
/// Linux only shares a SO_REUSEPORT port between sockets of the same user,
/// so another account cannot take over Studio's traffic.
fn bind_listener(address: std::net::SocketAddr) -> std::io::Result<tokio::net::TcpListener> {
    let socket = if address.is_ipv4() {
        tokio::net::TcpSocket::new_v4()?
    } else {
        tokio::net::TcpSocket::new_v6()?
    };
    socket.set_reuseaddr(true)?;
    #[cfg(unix)]
    socket.set_reuseport(true)?;
    socket.bind(address)?;
    socket.listen(1024)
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
