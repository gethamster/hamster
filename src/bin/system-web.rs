//! Private Rust runtime for the compiled React dashboard.
use anyhow::{Context, Result};
use system_setup::web::{Config, router};

const USAGE: &str = "Usage: system-web [--bind IP:PORT] [--assets DIRECTORY]\nDefaults: --bind 127.0.0.1:8765 --assets dashboard/dist";

#[tokio::main]
async fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["--help"] {
        println!("{USAGE}");
        return;
    }
    if args == ["--version"] {
        println!("system-web {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let config = Config::parse(&args).unwrap_or_else(|error| {
        eprintln!("{error}\n{USAGE}");
        std::process::exit(2);
    });
    if let Err(error) = run(config).await {
        eprintln!("system-web: {error:#}");
        std::process::exit(1);
    }
}

async fn run(config: Config) -> Result<()> {
    let app = router(&config.assets)?;
    let listener = tokio::net::TcpListener::bind(config.bind)
        .await
        .context("cannot bind web listener")?;
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("cannot register termination signal")?;
    println!("Listening on http://{}", listener.local_addr()?);
    axum::serve(listener, app).with_graceful_shutdown(async move {
        #[cfg(unix)]
        tokio::select! {
            result = tokio::signal::ctrl_c() => {
                if let Err(error) = result { eprintln!("cannot receive interrupt signal: {error}"); }
            }
            _ = terminate.recv() => {}
        }
        #[cfg(not(unix))]
        if let Err(error) = tokio::signal::ctrl_c().await {
            eprintln!("cannot receive interrupt signal: {error}");
        }
    }).await.context("web listener failed")
}
