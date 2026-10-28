use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
};
use system_model_broker::{Broker, Config};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let path = PathBuf::from(
        std::env::var_os("MODEL_BROKER_CONFIG_FILE")
            .ok_or_else(|| anyhow::anyhow!("MODEL_BROKER_CONFIG_FILE is required"))?,
    );
    let address: IpAddr = std::env::var("MODEL_BROKER_BIND_ADDRESS")
        .unwrap_or_else(|_| "127.0.0.1".to_owned())
        .parse()?;
    let app = Broker::new(Config::read(&path)?)?.router();
    let listener = tokio::net::TcpListener::bind(SocketAddr::new(address, 8080)).await?;
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
