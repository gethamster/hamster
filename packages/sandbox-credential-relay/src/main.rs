use anyhow::{Context, Result, ensure};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt},
    sync::Arc,
};
use system_sandbox_credential_relay::{
    Config, Primary, Relay,
    proto::openshell::credentials::v1::credential_driver_server::CredentialDriverServer,
};

#[tokio::main]
async fn main() -> Result<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    if arguments.len() == 2 && arguments[0] == "--socket-ready" {
        tokio::net::UnixStream::connect(&arguments[1]).await?;
        return Ok(());
    }
    ensure!(arguments.is_empty(), "unsupported arguments");
    let config_file = std::env::var_os("SANDBOX_CREDENTIAL_RELAY_CONFIG")
        .context("SANDBOX_CREDENTIAL_RELAY_CONFIG required")?;
    let config: Config = serde_json::from_slice(&fs::read(config_file)?)?;
    config.validate()?;
    let parent = config.socket.parent().context("socket parent required")?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    let metadata = fs::symlink_metadata(parent)?;
    ensure!(
        metadata.is_dir() && metadata.permissions().mode() & 0o077 == 0,
        "socket parent must be private"
    );
    // A stale socket is removable only after proving that no server accepts it.
    if let Ok(metadata) = fs::symlink_metadata(&config.socket) {
        ensure!(
            metadata.file_type().is_socket(),
            "refusing to replace a nonsocket"
        );
        match tokio::net::UnixStream::connect(&config.socket).await {
            Ok(_) => anyhow::bail!("credential relay already running"),
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => {
                fs::remove_file(&config.socket)?
            }
            Err(error) => return Err(error.into()),
        }
    }
    let source = Primary::connect(&config).await?;
    let relay = Relay::new(
        Arc::new(source),
        config.state_dir,
        config.minimum_remaining_lifetime_seconds,
    )?;
    let listener = tokio::net::UnixListener::bind(&config.socket)?;
    fs::set_permissions(&config.socket, fs::Permissions::from_mode(0o600))?;
    tonic::transport::Server::builder()
        .add_service(CredentialDriverServer::new(relay).max_decoding_message_size(1024 * 1024))
        .serve_with_incoming_shutdown(
            tokio_stream::wrappers::UnixListenerStream::new(listener),
            shutdown(),
        )
        .await?;
    fs::remove_file(config.socket)?;
    Ok(())
}
async fn shutdown() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("signal handler");
    tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
}
