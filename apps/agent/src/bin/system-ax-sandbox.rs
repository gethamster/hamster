#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let hash = std::env::var("SYSTEM_AX_TOKEN_SHA256")?;
    let actor = system_agent::ax::actor::Actor::new(hash, "/workspace".into())?;
    let listener = tokio::net::TcpListener::bind("0.0.0.0:80").await?;
    axum::serve(listener, actor.router()).await?;
    Ok(())
}
