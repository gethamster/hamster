//! Installation reconciliation exclusively through component-owned APIs.
pub mod acceptance;
pub mod bootstrap;
pub mod build;
pub mod cluster;
pub mod faults;
pub mod git_setup;
pub mod promotion;
pub mod registry_admission;

pub mod worker_publish;
use anyhow::{Context, Result, bail};
use reqwest::{StatusCode, blocking::Client as Http, redirect::Policy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, fs, net::IpAddr, path::PathBuf, time::Duration};
use url::Url;

const KINDS: &[&str] = &[
    "execution-profile",
    "workspace",
    "account-pool",
    "storage",
    "preview-pipeline",
    "operational-observations",
];

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Operation {
    pub key: String,
    pub kind: String,
    pub payload: Value,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub installation_id: String,
    pub endpoint: String,
    pub token_file: PathBuf,
    pub operations: Vec<Operation>,
}
impl Manifest {
    pub fn validate(&self) -> Result<()> {
        validate_endpoint(&self.endpoint)?;
        if self.installation_id.trim().is_empty() || self.token_file.as_os_str().is_empty() {
            bail!("installation_id and token_file are required");
        }
        let mut keys = HashSet::new();
        for op in &self.operations {
            if op.key.trim().is_empty() || !keys.insert(&op.key) {
                bail!("operation keys must be nonempty and unique");
            }
            if !KINDS.contains(&op.kind.as_str()) {
                bail!("unsupported operation kind");
            }
            if !op.payload.is_object() {
                bail!("operation payload must be an object");
            }
        }
        Ok(())
    }
}

pub fn validate_endpoint(value: &str) -> Result<Url> {
    let url = Url::parse(value).map_err(|_| anyhow::anyhow!("invalid setup endpoint"))?;
    let loopback = url
        .host_str()
        .and_then(|s| s.trim_matches(['[', ']']).parse::<IpAddr>().ok())
        .is_some_and(|ip| ip.is_loopback());
    let authority = value
        .split_once("://")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or(""))
        .unwrap_or("");
    if authority.contains('@')
        || url.host().is_none()
        || !(url.scheme() == "https" || url.scheme() == "http" && loopback)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        bail!(
            "endpoint must be an HTTPS origin or HTTP loopback origin without credentials, path, query, or fragment"
        );
    }
    Ok(url)
}

pub fn operation_id(installation: &str, op: &Operation) -> Result<String> {
    let bytes = serde_json::to_vec(&json!([installation, op.key, op.kind, op.payload]))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

#[derive(Deserialize)]
struct Capabilities {
    version: u32,
    operations: Vec<String>,
    idempotency: bool,
}
#[derive(Deserialize)]
struct Receipt {
    id: String,
    kind: String,
    state: String,
}
#[derive(Serialize)]
pub struct Report {
    pub id: String,
    pub kind: String,
    pub state: String,
}

pub fn plan(manifest: &Manifest) -> Result<Vec<Report>> {
    manifest.validate()?;
    manifest
        .operations
        .iter()
        .map(|op| {
            Ok(Report {
                id: operation_id(&manifest.installation_id, op)?,
                kind: op.kind.clone(),
                state: "planned".into(),
            })
        })
        .collect()
}

pub struct Client {
    http: Http,
    endpoint: Url,
    token: String,
}
impl Client {
    pub fn new(manifest: &Manifest) -> Result<Self> {
        Self::with_timeout(manifest, Duration::from_secs(30))
    }
    pub fn with_timeout(manifest: &Manifest, timeout: Duration) -> Result<Self> {
        manifest.validate()?;
        let token = fs::read_to_string(&manifest.token_file)
            .map_err(|_| anyhow::anyhow!("cannot read setup admin token file"))?;
        let token = token.trim().to_owned();
        if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
            bail!("invalid setup admin token file");
        }
        let http = Http::builder()
            .timeout(timeout)
            .redirect(Policy::none())
            .no_proxy()
            .build()
            .context("cannot initialize HTTP client")?;
        Ok(Self {
            http,
            endpoint: validate_endpoint(&manifest.endpoint)?,
            token,
        })
    }
    fn url(&self, path: &str) -> Result<Url> {
        self.endpoint.join(path).context("invalid API path")
    }
    fn preflight(&self, manifest: &Manifest) -> Result<()> {
        manifest.validate()?;
        let response = self
            .http
            .get(self.url("/v1/setup/capabilities")?)
            .bearer_auth(&self.token)
            .send()
            .map_err(|_| anyhow::anyhow!("setup capabilities request failed"))?;
        if response.status() != StatusCode::OK {
            bail!(
                "setup capabilities rejected (HTTP {})",
                response.status().as_u16()
            );
        }
        let caps: Capabilities = response
            .json()
            .map_err(|_| anyhow::anyhow!("invalid setup capabilities response"))?;
        if caps.version != 1
            || !caps.idempotency
            || manifest
                .operations
                .iter()
                .any(|op| !caps.operations.contains(&op.kind))
        {
            bail!("setup API lacks required version, idempotency, or operation capabilities");
        }
        Ok(())
    }
    fn lookup(&self, id: &str, kind: &str) -> Result<Option<Report>> {
        let response = self
            .http
            .get(self.url(&format!("/v1/setup/operations/{id}"))?)
            .bearer_auth(&self.token)
            .send()
            .map_err(|_| {
                anyhow::anyhow!("setup status request failed; operation outcome unknown")
            })?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if response.status() != StatusCode::OK {
            bail!(
                "setup status rejected (HTTP {})",
                response.status().as_u16()
            );
        }
        Self::receipt(response, id, kind).map(Some)
    }
    fn receipt(response: reqwest::blocking::Response, id: &str, kind: &str) -> Result<Report> {
        let receipt: Receipt = response
            .json()
            .map_err(|_| anyhow::anyhow!("invalid setup receipt; operation outcome unknown"))?;
        if receipt.id != id
            || receipt.kind != kind
            || !["running", "failed", "succeeded", "superseded"].contains(&receipt.state.as_str())
        {
            bail!("setup receipt identity or state mismatch");
        }
        Ok(Report {
            id: receipt.id,
            kind: receipt.kind,
            state: receipt.state,
        })
    }
    pub fn status(&self, manifest: &Manifest) -> Result<Vec<Report>> {
        self.preflight(manifest)?;
        manifest
            .operations
            .iter()
            .map(|op| {
                let id = operation_id(&manifest.installation_id, op)?;
                Ok(self.lookup(&id, &op.kind)?.unwrap_or(Report {
                    id,
                    kind: op.kind.clone(),
                    state: "absent".into(),
                }))
            })
            .collect()
    }
    pub fn apply(&self, manifest: &Manifest) -> Result<Vec<Report>> {
        self.preflight(manifest)?;
        let mut reports = Vec::new();
        for op in &manifest.operations {
            let id = operation_id(&manifest.installation_id, op)?;
            let report = match self.lookup(&id, &op.kind)? {
                Some(report) => report,
                None => self.submit(&id, op)?,
            };
            if report.state == "superseded" {
                bail!(
                    "setup operation {} is superseded; inspect current component configuration, then use a new manifest operation key to apply this desired state",
                    id
                );
            }
            if report.state != "succeeded" {
                bail!(
                    "setup operation {} is {}; reconcile with status before continuing",
                    id,
                    report.state
                );
            }
            reports.push(report);
        }
        Ok(reports)
    }
    fn submit(&self, id: &str, op: &Operation) -> Result<Report> {
        let response = self
            .http
            .put(self.url(&format!("/v1/setup/operations/{id}"))?)
            .bearer_auth(&self.token)
            .json(&json!({"kind":op.kind,"config":op.payload}))
            .send();
        // Never repeat an uncertain write. Only query the durable receipt.
        match response {
            Ok(response) if response.status().is_success() => Self::receipt(response, id, &op.kind),
            Ok(response)
                if response.status().is_client_error() || response.status().is_redirection() =>
            {
                bail!("setup write rejected (HTTP {})", response.status().as_u16())
            }
            _ => self.lookup(id, &op.kind)?.ok_or_else(|| {
                anyhow::anyhow!(
                    "setup write outcome unknown; no receipt found; investigate before retrying"
                )
            }),
        }
    }
}

pub mod clickstack;

pub mod storage_canary;
