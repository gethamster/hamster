use anyhow::Context;
use std::{path::PathBuf, sync::Arc};
use system_sandbox_access::{
    App, config::Config, identity::Identity, proxy::Upstream, store::Store,
};
use tracing_subscriber::prelude::*;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_filter(tracing_subscriber::EnvFilter::from_default_env()),
        )
        .with(platform_telemetry::ErrorLayer)
        .init();
    platform_telemetry::start("sandbox-access");
    let path = std::env::var_os("SANDBOX_ACCESS_CONFIG")
        .map(PathBuf::from)
        .context("SANDBOX_ACCESS_CONFIG must name the private configuration file")?;
    let config = Config::load(&path)?;
    let ca = std::fs::read(&config.private_ca_file).context("read private CA")?;
    let http = reqwest::Client::builder()
        .add_root_certificate(reqwest::Certificate::from_pem(&ca)?)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(10))
        .build()?;
    let app = App {
        store: Store::open_for_profile(
            &config.state_dir,
            config.deployment_profile,
            config.instance_id.as_deref(),
        )?,
        identity: Identity::load(&config)?,
        http,
        upstream: Upstream::new(&ca)?,
        config: Arc::new(config),
        limits: Default::default(),
        fences: Default::default(),
        github_apps: Default::default(),
    };
    let listener = tokio::net::TcpListener::bind(app.config.listen).await?;
    axum::serve(listener, system_sandbox_access::router(app))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
