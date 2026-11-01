use super::gates::*;
use anyhow::{Result, ensure};
use reqwest::{blocking::Client, redirect::Policy};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub fn read_json(path: &Path) -> Result<Value> {
    let file = fs::File::open(path).map_err(|_| anyhow::anyhow!("acceptance input unavailable"))?;
    let mut bytes = Vec::new();
    file.take(4 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 4 * 1024 * 1024,
        "acceptance input exceeds limit"
    );
    serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid acceptance input JSON"))
}
pub fn write_private(path: &Path, value: &Value) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("receipt parent missing"))?;
    fs::create_dir_all(parent)?;
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    serde_json::to_writer_pretty(&mut temporary, value)?;
    temporary.write_all(b"\n")?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(path)
        .map_err(|_| anyhow::anyhow!("cannot persist acceptance receipt"))?;
    Ok(())
}
pub struct Acceptance {
    pub scope: String,
    pub project: String,
    pub project_id: String,
    pub key: String,
    pub state: PathBuf,
    pub base: u16,
    pub receipt_path: PathBuf,
    pub receipt: Value,
    credentials: Value,
    http: Client,
    #[cfg(test)]
    pub(super) test_requests:
        Option<std::cell::RefCell<std::collections::VecDeque<(String, String, Value)>>>,
}
impl Acceptance {
    pub fn new(scope: &str, project: &str, state: &Path, key: &str) -> Result<Self> {
        Self::new_with_scenario(scope, project, state, key, "legacy-v1")
    }
    pub fn new_with_scenario(
        scope: &str,
        project: &str,
        state: &Path,
        key: &str,
        scenario: &str,
    ) -> Result<Self> {
        ensure!(
            matches!(scenario, "legacy-v1" | "browser-local-v2"),
            "unknown acceptance scenario"
        );
        ensure!(
            scenario != "browser-local-v2" || scope == "local",
            "browser-local-v2 belongs to Local"
        );
        ensure!(
            (scope == "local" && ["hello", "calculator", "notes"].contains(&project))
                || (scope == "standalone" && project == "system"),
            "invalid acceptance installation or project"
        );
        ensure!(
            valid_key(key),
            "acceptance key must be a stable simple identifier"
        );
        let state = state
            .canonicalize()
            .map_err(|_| anyhow::anyhow!("acceptance state directory unavailable"))?;
        ensure!(
            !state.starts_with(Path::new(env!("SYSTEM_REPOSITORY_ROOT"))),
            "acceptance state must be outside checkout"
        );
        let credentials = read_json(&state.join("credentials.json"))?;
        ensure!(
            credentials["scope"] == scope,
            "acceptance state belongs to another installation"
        );
        let receipt_path = state.join("acceptance").join(format!("{key}.json"));
        let id = project_id(scope, project);
        let mut receipt = if receipt_path.exists() {
            read_json(&receipt_path)?
        } else if scope == "local" {
            json!({"schema_version":1,"scope":scope,"key":key,"projects":{},"stages":[],"end_to_end_verified":false})
        } else {
            json!({"schema_version":1,"scope":scope,"key":key,"project_id":id,"component":"signals","identity":{},"stages":[],"end_to_end_verified":false})
        };
        if !receipt_path.exists() && scenario == "browser-local-v2" {
            receipt["scenario"] = json!(scenario);
        }
        ensure!(
            receipt["scenario"].as_str().unwrap_or("legacy-v1") == scenario,
            "receipt scenario changed; use a fresh acceptance key"
        );
        ensure!(
            receipt["schema_version"] == 1
                && receipt["key"] == key
                && receipt["scope"] == scope
                && receipt["stages"]
                    .as_array()
                    .is_some_and(|stages| stages.iter().all(Value::is_object)),
            "receipt identity or shape changed"
        );
        if scope == "standalone" {
            ensure!(
                receipt["project_id"] == id && receipt["component"] == "signals",
                "Studio receipt scope changed"
            );
        }
        ensure!(
            if scope == "local" {
                receipt["projects"].is_object()
            } else {
                receipt["identity"].is_object()
            },
            "receipt identity collection is invalid"
        );
        let http = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(45))
            .build()?;
        Ok(Self {
            scope: scope.into(),
            project: project.into(),
            project_id: id,
            key: key.into(),
            state,
            base: if scope == "local" { 17400 } else { 17300 },
            receipt_path,
            receipt,
            credentials,
            http,
            #[cfg(test)]
            test_requests: None,
        })
    }
    pub fn identity(&self) -> Value {
        if self.scope == "local" {
            self.receipt["projects"][&self.project].clone()
        } else {
            self.receipt["identity"].clone()
        }
    }
    pub fn save(&self) -> Result<()> {
        write_private(&self.receipt_path, &self.receipt)
    }
    pub fn token(&self, kind: &str) -> Result<String> {
        let source = if kind == "bridge" {
            &self.credentials["bridge"][&self.project]
        } else {
            &self.credentials[kind]
        };
        let token = source
            .as_str()
            .filter(|s| s.len() >= 16 && s.bytes().all(|b| b.is_ascii_graphic()))
            .ok_or_else(|| anyhow::anyhow!("scoped acceptance credential missing"))?;
        Ok(token.into())
    }
    pub fn bytes(
        &self,
        method: &str,
        url: &str,
        payload: Option<&Value>,
        token: Option<&str>,
        headers: &[(&str, &str)],
        timeout: u64,
    ) -> Result<Vec<u8>> {
        #[cfg(test)]
        if let Some(script) = &self.test_requests {
            let (expected_method, expected_path, mut response) = script
                .borrow_mut()
                .pop_front()
                .expect("unexpected acceptance request");
            assert_eq!(method, expected_method);
            assert!(
                url.contains(&expected_path),
                "unexpected acceptance URL: {url}"
            );
            if let Some(expected) = response["__expected_headers"].as_object() {
                for (name, value) in expected {
                    assert_eq!(
                        headers
                            .iter()
                            .find(|(header, _)| *header == name)
                            .map(|(_, value)| *value),
                        value.as_str(),
                        "missing scoped header {name}"
                    );
                }
                response = response["response"].clone();
            }
            return match response.as_str() {
                Some(raw) => Ok(raw.as_bytes().to_vec()),
                None => Ok(serde_json::to_vec(&response)?),
            };
        }
        let mut request = self
            .http
            .request(method.parse()?, url)
            .timeout(Duration::from_secs(timeout));
        if let Some(payload) = payload {
            request = request.json(payload);
        }
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.send().map_err(|_| {
            anyhow::anyhow!("acceptance transport failed; reconcile before retrying mutation")
        })?;
        ensure!(
            response.status().is_success(),
            "HTTP stage held: status {}",
            response.status().as_u16()
        );
        let mut bytes = Vec::new();
        response
            .take(2 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| anyhow::anyhow!("acceptance response read failed"))?;
        ensure!(
            bytes.len() <= 2 * 1024 * 1024,
            "acceptance response exceeds limit"
        );
        Ok(bytes)
    }
    pub fn request(
        &self,
        method: &str,
        offset: u16,
        path: &str,
        payload: Option<&Value>,
        kind: &str,
        headers: &[(&str, &str)],
    ) -> Result<Value> {
        #[cfg(test)]
        if let Some(script) = &self.test_requests {
            let (expected_method, expected_path, response) = script
                .borrow_mut()
                .pop_front()
                .expect("unexpected acceptance request");
            assert_eq!(method, expected_method);
            assert!(
                path.contains(&expected_path),
                "unexpected acceptance path: {path}"
            );
            if response["__transport_error"] == true {
                anyhow::bail!("test transport interrupted");
            }
            if let Some(expected) = response["__expected_headers"].as_object() {
                for (name, value) in expected {
                    assert_eq!(
                        headers
                            .iter()
                            .find(|(header, _)| *header == name)
                            .map(|(_, value)| *value),
                        value.as_str(),
                        "missing scoped header {name}"
                    );
                }
            }
            if let Some(status) = response["__http_status"].as_u64() {
                anyhow::bail!("HTTP stage held: status {status}");
            }
            if let Some(expected) = response["__expected_payload"].as_object() {
                for (key, value) in expected {
                    assert_eq!(
                        payload.unwrap()[key],
                        *value,
                        "unexpected request payload {key}"
                    );
                }
                return Ok(response["response"].clone());
            }
            return Ok(response);
        }
        ensure!(
            path.starts_with('/') && !path.starts_with("//"),
            "invalid acceptance API path"
        );
        let token = self.token(kind)?;
        let bytes = self.bytes(
            method,
            &format!("http://127.0.0.1:{}{path}", self.base + offset),
            payload,
            Some(&token),
            headers,
            if offset == 2 || path.ends_with("/promote") {
                600
            } else {
                45
            },
        )?;
        if bytes.is_empty() {
            Ok(json!({}))
        } else {
            serde_json::from_slice(&bytes)
                .map_err(|_| anyhow::anyhow!("invalid acceptance response JSON"))
        }
    }
    pub fn run_state(&self) -> Result<Value> {
        let identity = self.identity();
        let run = text(&identity, "run_id")?;
        ensure!(valid_id(run), "invalid Run ID");
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("tenant_id", &self.scope)
            .append_pair("project_id", &self.project_id)
            .finish();
        self.request(
            "GET",
            1,
            &format!("/adam/v1/runs/{run}?{query}"),
            None,
            "human",
            &[],
        )
    }
    pub fn bridge(&self, operation: &str, payload: Value) -> Result<Value> {
        ensure!(valid_id(operation), "invalid bridge operation");
        let identity = self.identity();
        let run = text(&identity, "run_id")?;
        ensure!(valid_id(run), "invalid Run ID");
        let mut request = json!({"task":run});
        request.as_object_mut().unwrap().extend(
            payload
                .as_object()
                .ok_or_else(|| anyhow::anyhow!("bridge payload must be object"))?
                .clone(),
        );
        self.request(
            "POST",
            2,
            &format!("/v1/projects/{}/operations/{operation}", self.project_id),
            Some(&request),
            "bridge",
            &[],
        )
    }
    pub fn record(&mut self, stage: &str, started: Instant, identity: Value) -> Result<Value> {
        let safe = safe_identity(&identity)?;
        let mut entry = json!({"stage":stage,"wall_seconds":(started.elapsed().as_secs_f64()*1000.0).round()/1000.0});
        if self.scope == "local" {
            entry["project_id"] = json!(self.project_id);
        }
        entry
            .as_object_mut()
            .unwrap()
            .extend(safe.as_object().unwrap().clone());
        let mut accumulated = self.identity();
        if !accumulated.is_object() {
            accumulated = json!({});
        }
        accumulated
            .as_object_mut()
            .unwrap()
            .extend(safe.as_object().unwrap().clone());
        if self.scope == "local" {
            self.receipt["projects"][&self.project] = accumulated;
        } else {
            self.receipt["identity"] = accumulated;
        }
        self.receipt["stages"]
            .as_array_mut()
            .unwrap()
            .push(entry.clone());
        self.save()?;
        let digest = format!("{:x}", Sha256::digest(serde_json::to_vec(&entry)?));
        let thread = identity["thread_id"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{}-{}-thread", self.key, self.project));
        let payload = json!({"project_id":self.project_id,"thread_id":thread,"brief_id":identity["brief_id"].as_str().unwrap_or(""),"run_id":identity["run_id"].as_str().unwrap_or(self.identity()["run_id"].as_str().unwrap_or("")),"kind":format!("{}.acceptance.{stage}",self.scope),"severity":if stage.ends_with("_failed"){"high"}else{"low"},"message":serde_json::to_string(&json!({"stage":stage,"wall_seconds":entry["wall_seconds"]}))?,"source_ref":format!("{}-acceptance:{}:{}",self.scope,self.key,self.project)});
        let observation = self.request(
            "POST",
            4,
            "/v1/observations",
            Some(&payload),
            "signals",
            &[("X-Tenant-ID", &self.scope), ("Idempotency-Key", &digest)],
        )?;
        let id = text(&observation, "id")?;
        self.receipt["stages"]
            .as_array_mut()
            .unwrap()
            .last_mut()
            .unwrap()["signals_observation_id"] = json!(id);
        self.save()?;
        Ok(identity)
    }
}

#[cfg(test)]
#[path = "core_tests.rs"]
mod tests;
