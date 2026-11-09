use anyhow::bail;
use std::{path::PathBuf, time::Duration};
use system_sandbox_preview::{App, config::Config, control_router, public_router};
use tracing_subscriber::prelude::*;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_filter(tracing_subscriber::EnvFilter::from_default_env()),
        )
        .with(platform_telemetry::ErrorLayer)
        .init();
    platform_telemetry::start("sandbox-preview");
    // The JSON file serves hosted cohorts and standalone installs; a tenant
    // namespace's own preview reads the runtime env it shares with the agent.
    let config = match std::env::var_os("SANDBOX_PREVIEW_CONFIG") {
        Some(path) => Config::load(&PathBuf::from(path))?,
        None if std::env::var("SANDBOX_PREVIEW_SOURCE").as_deref() == Ok("tenant-env") => {
            Config::from_env(|key| std::env::var(key).ok())?
        }
        None => bail!("SANDBOX_PREVIEW_CONFIG is required"),
    };
    let arguments = std::env::args().skip(1).collect::<Vec<_>>();
    if arguments.as_slice() == ["check-config"] {
        println!("Preview configuration is valid.");
        return Ok(());
    }
    anyhow::ensure!(
        arguments.is_empty() || arguments.as_slice() == ["serve"],
        "Usage: system-sandbox-preview [serve|check-config]"
    );
    let web = std::env::var_os("SANDBOX_PREVIEW_WEB_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/app/web"));
    anyhow::ensure!(web.is_absolute(), "preview web directory must be absolute");
    let control_bind =
        std::env::var("SANDBOX_PREVIEW_CONTROL_BIND").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let public_bind =
        std::env::var("SANDBOX_PREVIEW_PUBLIC_BIND").unwrap_or_else(|_| "127.0.0.1:8081".into());
    config.validate_listeners(&control_bind, &public_bind)?;
    let app = App::new(config, web);
    let control = tokio::net::TcpListener::bind(control_bind).await?;
    let public = tokio::net::TcpListener::bind(public_bind).await?;
    let maintenance = app.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        loop {
            tick.tick().await;
            maintenance.reap();
        }
    });
    let shutdown = tokio_util::sync::CancellationToken::new();
    let signal = shutdown.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        signal.cancel();
    });
    let control_shutdown = shutdown.clone();
    tokio::try_join!(
        axum::serve(control, control_router(app.clone()))
            .with_graceful_shutdown(async move { control_shutdown.cancelled().await }),
        axum::serve(public, public_router(app))
            .with_graceful_shutdown(async move { shutdown.cancelled().await })
    )?;
    Ok(())
}
