use anyhow::{Context, ensure};
use std::path::PathBuf;
use system_sandbox_access::{
    App,
    config::{Config, DeploymentProfile},
    local_operator,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let Some(action) = args.first() {
        if action == "--help" {
            println!(
                "system-sandbox-access [enroll-local --config ABS --foundry-ca ABS | remove-local --config ABS]"
            );
            return Ok(());
        }
        ensure!(
            action == "enroll-local" || action == "remove-local",
            "unknown Access command"
        );
        let mut config = None;
        let mut ca = None;
        let (values, remainder) = args[1..].as_chunks::<2>();
        for pair in values {
            if pair[0] == "--config" {
                ensure!(config.is_none(), "duplicate --config");
                config = Some(PathBuf::from(&pair[1]));
            } else if pair[0] == "--foundry-ca" && action == "enroll-local" {
                ensure!(ca.is_none(), "duplicate --foundry-ca");
                ca = Some(PathBuf::from(&pair[1]));
            } else {
                anyhow::bail!("unknown local operator option");
            }
        }
        ensure!(remainder.is_empty(), "operator options require values");
        let config = config.context("--config ABS required")?;
        if action == "enroll-local" {
            let receipt =
                local_operator::enroll_local(&config, &ca.context("--foundry-ca ABS required")?)
                    .await?;
            println!("{}", serde_json::to_string(&receipt)?);
        } else {
            println!(
                "{}",
                serde_json::to_string(&local_operator::remove_local(&config).await?)?
            );
        }
        return Ok(());
    }
    let path = std::env::var_os("SANDBOX_ACCESS_CONFIG")
        .map(PathBuf::from)
        .context("SANDBOX_ACCESS_CONFIG must name the private configuration file")?;
    let config = Config::load(&path)?;
    let config = if config.deployment_profile == DeploymentProfile::StandaloneLocal {
        local_operator::load_owned_config(&path)?
    } else {
        config
    };
    let app = App::from_config(config)?;
    let listener = tokio::net::TcpListener::bind(app.config.listen).await?;
    axum::serve(listener, system_sandbox_access::router(app))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
