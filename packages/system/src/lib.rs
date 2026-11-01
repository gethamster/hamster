//! Installation reconciliation exclusively through component-owned APIs.
pub mod acceptance;
pub mod bootstrap;
pub mod build;
pub mod cloud_install;
pub mod cluster;
pub mod component_catalog;
pub mod dev;
pub mod faults;
pub mod git_setup;
pub mod host_update;
pub mod install;
pub mod native_build;
pub mod native_host;
pub mod native_install;
pub mod native_profile;
pub mod native_publish;
pub mod promotion;
pub mod registry_admission;
pub mod release_tracks;

pub mod resources;
pub mod runtime;
pub mod worker_publish;
use anyhow::{Context, Result, bail};
use reqwest::{StatusCode, blocking::Client as Http, redirect::Policy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Read,
    net::IpAddr,
    path::PathBuf,
    sync::Mutex,
    time::Duration,
};
use url::Url;

const KINDS: &[&str] = &[
    "project-registration",
    "execution-profile",
    "workspace",
    "account-pool",
    "storage",
    "preview-pipeline",
    "operational-observations",
];

#[derive(Clone, Serialize)]
pub struct Operation {
    pub key: String,
    pub kind: String,
    pub payload: Value,
}

impl<'de> Deserialize<'de> for Operation {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct WireOperation {
            key: String,
            kind: String,
            payload: component_catalog::wire::CapturedValue,
        }
        let wire = WireOperation::deserialize(deserializer)?;
        if wire.kind == "project-registration" {
            if wire.payload.duplicate {
                return Err(serde::de::Error::custom("duplicate registration field"));
            }
            component_catalog::wire::Registration::from_value(wire.payload.value.clone())
                .map_err(|_| serde::de::Error::custom("invalid registration payload"))?;
        }
        Ok(Self {
            key: wire.key,
            kind: wire.kind,
            payload: wire.payload.value,
        })
    }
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
            if op.kind == "project-registration" {
                component_catalog::wire::Registration::from_value(op.payload.clone())?;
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

#[derive(Debug)]
struct ReceiptReadError;

impl std::fmt::Display for ReceiptReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("setup receipt body read failed; operation outcome unknown")
    }
}

impl std::error::Error for ReceiptReadError {}

pub struct Client {
    http: Http,
    endpoint: Url,
    token: String,
    known_repositories: Mutex<HashMap<String, String>>,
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
            known_repositories: Mutex::new(HashMap::new()),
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
    fn lookup(&self, id: &str, op: &Operation) -> Result<Option<Report>> {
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
        self.receipt(response, id, op).map(Some)
    }
    fn receipt(
        &self,
        response: reqwest::blocking::Response,
        id: &str,
        op: &Operation,
    ) -> Result<Report> {
        let kind = op.kind.as_str();
        let (receipt, result): (Receipt, Value) = if kind == "project-registration" {
            let mut bytes = Vec::new();
            response
                .take(1_048_577)
                .read_to_end(&mut bytes)
                .map_err(|_| ReceiptReadError)?;
            if bytes.len() > 1_048_576 {
                bail!("setup receipt exceeds size limit");
            }
            let value = component_catalog::wire::strict_json(&bytes)
                .map_err(|_| anyhow::anyhow!("invalid setup receipt; operation outcome unknown"))?;
            let result = value.get("result").cloned().unwrap_or(Value::Null);
            let receipt = serde_json::from_value(value)
                .map_err(|_| anyhow::anyhow!("invalid setup receipt; operation outcome unknown"))?;
            (receipt, result)
        } else {
            let receipt = response
                .json()
                .map_err(|_| anyhow::anyhow!("invalid setup receipt; operation outcome unknown"))?;
            (receipt, Value::Null)
        };
        if receipt.id != id
            || receipt.kind != kind
            || !["running", "failed", "succeeded", "superseded"].contains(&receipt.state.as_str())
        {
            bail!("setup receipt identity or state mismatch");
        }
        if kind == "project-registration" && receipt.state == "succeeded" {
            let bindings = component_catalog::wire::verify_result(&op.payload, result)?;
            let mut known = self
                .known_repositories
                .lock()
                .map_err(|_| anyhow::anyhow!("registration verification unavailable"))?;
            if bindings.iter().any(|(project, repository)| {
                known
                    .get(project)
                    .is_some_and(|previous| previous != repository)
            }) {
                bail!("registration repository identity changed");
            }
            known.extend(bindings);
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
                Ok(self.lookup(&id, op)?.unwrap_or(Report {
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
            let report = match self.lookup(&id, op)? {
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
            Ok(response) if response.status().is_success() => {
                match self.receipt(response, id, op) {
                    // Registration body transport failures are uncertain writes too.
                    // Fully read but invalid receipts must still fail closed.
                    Err(error) if error.is::<ReceiptReadError>() => {}
                    result => return result,
                }
            }
            Ok(response)
                if response.status().is_client_error() || response.status().is_redirection() =>
            {
                bail!("setup write rejected (HTTP {})", response.status().as_u16())
            }
            _ => {}
        }
        self.lookup(id, op)?.ok_or_else(|| {
            anyhow::anyhow!(
                "setup write outcome unknown; no receipt found; investigate before retrying"
            )
        })
    }
}

pub mod clickstack;

pub mod storage_canary;

#[path = "../../../apps/studio/server/src/system_updates/wire.rs"]
pub mod update_settings;
