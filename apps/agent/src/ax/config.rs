use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{env, path::PathBuf};
use url::Url;

pub const REVISION: &str = "d8ed0fe38bceb7842d3c47817d53d16ccdfcb601";
#[derive(Clone)]
pub struct Config {
    pub api: String,
    pub router: String,
    pub atespace: String,
    pub image: String,
    pub secret: String,
    pub api_token: Option<String>,
    pub state: PathBuf,
}
impl Config {
    pub fn from_env() -> Result<Self> {
        ensure!(
            env::var("SYSTEM_AGENT_AX_REVISION")? == REVISION,
            "unsupported AX revision"
        );
        let value = Self {
            api: env::var("SYSTEM_AGENT_AX_API_URL")?,
            router: env::var("SYSTEM_AGENT_AX_ROUTER_URL")?,
            atespace: env::var("SYSTEM_AGENT_AX_ATESPACE")?,
            image: env::var("SYSTEM_AGENT_AX_IMAGE")?,
            secret: env::var("SYSTEM_AGENT_AX_TOKEN_SECRET")?,
            api_token: env::var("SYSTEM_AGENT_AX_API_TOKEN").ok(),
            state: PathBuf::from(env::var("SYSTEM_AGENT_STATE_DIR")?).join("ax"),
        };
        value.validate()?;
        Ok(value)
    }
    pub fn validate(&self) -> Result<()> {
        for raw in [&self.api, &self.router] {
            let url = Url::parse(raw).map_err(|_| anyhow::anyhow!("invalid AX endpoint"))?;
            ensure!(
                url.scheme() == "https"
                    || (url.scheme() == "http"
                        && url.host_str().is_some_and(
                            |host| ["127.0.0.1", "localhost", "[::1]"].contains(&host)
                        )),
                "AX endpoints require HTTPS or authenticated loopback tunnels"
            );
            ensure!(
                url.username().is_empty()
                    && url.password().is_none()
                    && url.path() == "/"
                    && url.query().is_none()
                    && url.fragment().is_none(),
                "AX endpoint must be an origin"
            );
        }
        ensure!(
            !self.atespace.is_empty()
                && self.atespace.len() <= 63
                && self
                    .atespace
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "invalid AX namespace"
        );
        let (name, digest) = self
            .image
            .rsplit_once("@sha256:")
            .ok_or_else(|| anyhow::anyhow!("AX actor image must be immutable"))?;
        ensure!(
            !name.is_empty()
                && digest.len() == 64
                && digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "invalid AX actor image digest"
        );
        ensure!(
            self.secret.len() >= 32,
            "AX actor token secret must contain at least32bytes"
        );
        ensure!(
            self.state.is_absolute(),
            "AX template state must be absolute"
        );
        Ok(())
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Command {
    pub cmd: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: std::collections::BTreeMap<String, String>,
    pub stdin: Option<Vec<u8>>,
    pub timeout_ms: Option<u64>,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Output {
    pub data: Vec<u8>,
    pub done: bool,
}
