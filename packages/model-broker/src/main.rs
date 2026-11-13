use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
};
use system_model_broker::Broker;
use system_service_lifecycle::{
    listener,
    shutdown::{self, Shutdown},
    version,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Warnings and errors go to standard error unless `RUST_LOG` says otherwise, and so
    // does the broker's own line for each configuration it loads. Without a subscriber the
    // broker's warnings (a stream that ended early, accounting that needs reconciliation)
    // were dropped.
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn,system_model_broker=info"));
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
    // A configuration refused as a whole refuses start; an invalid entry is left out.
    // Once running, the broker loads a changed configuration without a restart, and its
    // reload and delivery tasks run until the process exits, through any handover time.
    let broker = Broker::load(&path)?;
    broker.watch(path)?;
    let app = broker.router().merge(version::route(version::Version::of(
        "model-broker",
        option_env!("GIT_SHA"),
    )));
    // A release starts the next broker on this port before it stops this one, and stops
    // this one with SIGTERM: calls in progress finish, inside the grace period. Where
    // the platform still sends this broker connections after the SIGTERM (a Kubernetes
    // rolling update), `SYSTEM_SHUTDOWN_HANDOVER_SECONDS` keeps it serving for that long
    // first.
    let shutdown = Shutdown::on_signal()?;
    let listener = listener::bind_shared(SocketAddr::new(address, port))?;
    let served = shutdown
        .bound(
            shutdown::grace(),
            axum::serve(listener, app).with_graceful_shutdown(shutdown.requested()),
        )
        .await;
    match served {
        Some(result) => result?,
        None => tracing::warn!("Model calls were still open when the shutdown grace ended"),
    }
    Ok(())
}
