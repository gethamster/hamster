//! The model broker for Studio's decision calls (Jev through OpenRouter). It runs only when
//! the developer's `.env` names an install key; without it `cargo dev` builds and starts
//! nothing more. Calls on the install key have no credit check and no receipt: the
//! developer pays OpenRouter. Only the broker process gets the key, because every child
//! starts from a cleared environment (`stack::command`).
use super::{
    layout::{Layout, ports},
    secrets::{private_dir, private_file, token},
};
use anyhow::Result;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{env, path::Path, process::Command};

pub const KEY: &str = "MODEL_BROKER_INSTALL_OPENROUTER_API_KEY";

/// Whether the developer asked for the broker by naming an install key.
pub fn wanted() -> bool {
    env::var_os(KEY).is_some_and(|key| !key.is_empty())
}

/// Writes the broker's private configuration (one tenant, no model connections) and returns
/// its process and Studio's new broker authority. A fresh authority each start: only this
/// Studio and this broker ever hold it.
pub fn prepare(layout: &Layout, binary: &Path) -> Result<(Command, String)> {
    super::gateway::ensure_pki(layout)?;
    let dir = layout.path("model-broker");
    private_dir(&dir)?;
    let authority = token()?;
    let authority_file = dir.join("studio-authority");
    private_file(&authority_file, authority.as_bytes())?;
    // Nothing in dev uses the ingress; the digest of a discarded token only fills the field.
    let ingress: String = Sha256::digest(token()?.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let config = json!({
        "google_subject": "100000000000000000000",
        "google_email": "supabuild-dev-models@local.iam.gserviceaccount.com",
        "tenants": [{
            "tenant_id": super::layout::slot().tenant(),
            "ingress_token_sha256": ingress,
            // Shape only: with no connections the broker never calls Studio.
            "studio_url": format!("https://127.0.0.1:{}/", ports().studio),
            "studio_ca_pem": std::fs::read_to_string(layout.path("tls/ca.crt"))?,
            "studio_authority_file": authority_file,
            "connections": [],
        }],
    });
    // Made once and kept: the install's anonymous OpenRouter app id stays the same.
    let salt_file = dir.join("attribution-salt");
    if !salt_file.is_file() {
        private_file(&salt_file, token()?.as_bytes())?;
    }
    let salt = std::fs::read_to_string(&salt_file)?;
    let file = dir.join("config.json");
    private_file(&file, &serde_json::to_vec_pretty(&config)?)?;
    let mut broker = super::stack::command(binary);
    broker
        .env("MODEL_BROKER_CONFIG_FILE", file)
        .env("MODEL_BROKER_BIND_PORT", ports().model_broker.to_string())
        .env(KEY, env::var_os(KEY).unwrap_or_default())
        .env("MODEL_BROKER_ATTRIBUTION_SALT", salt.trim());
    Ok((broker, authority))
}

/// What Studio needs to call the broker: plain HTTP is accepted for a loopback broker only.
pub fn studio_environment(authority: String) -> [(&'static str, String); 2] {
    [
        (
            "STUDIO_VERTEX_BROKER_URL",
            format!("http://127.0.0.1:{}", ports().model_broker),
        ),
        ("STUDIO_VERTEX_BROKER_AUTHORITY", authority),
    ]
}
