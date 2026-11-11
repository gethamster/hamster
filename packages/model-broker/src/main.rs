use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
};
use system_model_broker::{Broker, Config};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Warnings and errors go to standard error unless `RUST_LOG` says otherwise. Without
    // a subscriber the broker's warnings (a stream that ended early, accounting that
    // needs reconciliation) were dropped.
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_env_filter(filter)
        .try_init();
    let path = PathBuf::from(
        std::env::var_os("MODEL_BROKER_CONFIG_FILE")
            .ok_or_else(|| anyhow::anyhow!("MODEL_BROKER_CONFIG_FILE is required"))?,
    );
    let address: IpAddr = std::env::var("MODEL_BROKER_BIND_ADDRESS")
        .unwrap_or_else(|_| "127.0.0.1".to_owned())
        .parse()?;
    // Hosts that already serve 8080 (e.g. a standalone public proxy) pick another loopback port.
    let port: u16 = std::env::var("MODEL_BROKER_BIND_PORT")
        .unwrap_or_else(|_| "8080".to_owned())
        .parse()?;
    let app = Broker::new(Config::read(&path)?)?.router();
    let listener = tokio::net::TcpListener::bind(SocketAddr::new(address, port)).await?;
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
