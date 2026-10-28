use foundry::{AppState, authz::Authorization, config::Config, documents::DocumentHub};
use sqlx::postgres::PgPoolOptions;
use std::sync::Arc;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("foundry=info,tower_http=info")),
        )
        .init();
    let config = Arc::new(Config::from_env()?);
    let pool = PgPoolOptions::new()
        .max_connections(12)
        .connect(&config.database_url)
        .await?;
    sqlx::migrate!().run(&pool).await?;
    let state = AppState {
        pool: pool.clone(),
        config: config.clone(),
        authz: Arc::new(Authorization::new(pool.clone()).await?),
        documents: Arc::new(DocumentHub::new(pool).await?),
    };
    let team_state = state.clone();
    let team_dispatch = tokio::spawn(async move {
        loop {
            if let Err(error) = foundry::team_work::dispatch_one(&team_state).await {
                tracing::warn!(error = %error, "Team delivery awaits reconciliation");
            }
            if let Err(error) = foundry::team_work::reconcile_one(&team_state).await {
                tracing::warn!(%error, "Team lifecycle reconciliation pending");
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    });
    let shutdown = shutdown()?;
    let listener = tokio::net::TcpListener::bind(config.bind).await?;
    tracing::info!(address = %config.bind, installation = %config.installation, "Studio listening");
    axum::serve(
        listener,
        foundry::router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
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
