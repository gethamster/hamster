use super::{
    core::Acceptance,
    flow::{FEEDBACK, STUDIO_FEEDBACK, again},
    gates::*,
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Instant;

impl Acceptance {
    pub(super) fn verify_app(&self, endpoint: &str, preview: &Value, revised: bool) -> Result<()> {
        let url = url::Url::parse(endpoint)?;
        ensure!(
            url.scheme() == "http"
                && matches!(url.host_str(), Some("localhost" | "127.0.0.1"))
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "application endpoint must be scoped loopback HTTP"
        );
        if self.scope == "standalone" {
            ensure!(
                matches!(url.port(), Some(17320 | 17330)),
                "Signals endpoint must use scoped Studio port"
            );
        }
        let health = self.bytes(
            "GET",
            &format!("{}/healthz", endpoint.trim_end_matches('/')),
            None,
            None,
            &[],
            10,
        )?;
        ensure!(health.len() <= 65536, "health response exceeds limit");
        if self.scope == "standalone" {
            let value: Value = serde_json::from_slice(&health)?;
            ensure!(
                value["status"] == "ok" && value["service"] == "signals",
                "Signals lacks first agent change"
            );
            ensure!(
                !revised || value["contract"] == "studio-v1",
                "Signals lacks feedback revision"
            );
        } else {
            let bytes = self.bytes(
                "GET",
                &format!("{}/identity", endpoint.trim_end_matches('/')),
                None,
                None,
                &[],
                10,
            )?;
            ensure!(bytes.len() <= 65536, "identity response exceeds limit");
            let identity: Value = serde_json::from_slice(&bytes)?;
            ensure!(
                identity["project"] == self.project
                    && identity["built_commit"] == preview["commit_sha"]
                    && identity["image_digest"] == preview["artifact_digest"],
                "application runtime differs from reviewed artifact"
            );
        }
        Ok(())
    }
    pub(super) fn ready_preview(&self, wait: u64) -> Result<(Value, Value)> {
        let started = Instant::now();
        loop {
            let run = self.run_state()?;
            if matching_preview(&run, &self.identity()) {
                let preview = run["preview"].clone();
                self.verify_app(text(&preview, "url")?, &preview, self.has_stage("feedback"))?;
                return Ok((run, preview));
            }
            again(started, wait, 2)?;
        }
    }
    pub(super) fn preview(&mut self, wait: u64) -> Result<Value> {
        let started = Instant::now();
        let (run, mut preview) = self.ready_preview(wait)?;
        preview["run_id"] = run["run_id"].clone();
        self.record("preview_verified", started, preview)
    }
    pub(super) fn feedback(&mut self, wait: u64) -> Result<Value> {
        let started = Instant::now();
        let (run, preview) = self.ready_preview(wait)?;
        if self.scope == "standalone" {
            ensure!(
                !self.has_stage("feedback"),
                "Studio feedback already delivered"
            );
        }
        let inspection = self.bridge(
            if self.scope == "local" {
                "summary"
            } else {
                "inspect"
            },
            json!({}),
        )?;
        let steps = inspection["steps"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("workflow steps missing"))?;
        let prior = steps
            .iter()
            .filter(|s| self.scope == "standalone" || s["kind"] == "agent")
            .map(|s| s["name"].clone())
            .collect::<Vec<_>>();
        ensure!(
            prior.len() <= 200 && prior.iter().all(|s| s.as_str().is_some_and(valid_id)),
            "invalid workflow baseline"
        );
        if self.scope == "local" {
            let baseline = &self.receipt["feedback_baselines"][&self.project];
            ensure!(
                baseline.is_null() || baseline["target_commit_sha"] == preview["commit_sha"],
                "feedback baseline differs from reviewed preview"
            );
            if baseline.is_null() {
                self.receipt["feedback_baselines"][&self.project] =
                    json!({"target_commit_sha":preview["commit_sha"],"agent_steps":prior});
            }
        } else if self.receipt["feedback_prior_steps"].is_null() {
            self.receipt["feedback_prior_steps"] = json!(prior);
        }
        self.save()?;
        let id = format!("{}-{}-feedback", self.key, self.project);
        let run_id = text(&run, "run_id")?;
        ensure!(valid_id(run_id), "invalid Run ID");
        let response=self.request("POST",1,&format!("/adam/v1/runs/{run_id}/feedback"),Some(&json!({"tenant_id":self.scope,"project_id":self.project_id,"feedback_id":id,"idempotency_key":id,"target_commit_sha":preview["commit_sha"],"body":if self.scope=="local"{FEEDBACK[self.index()]}else{STUDIO_FEEDBACK},"path":if self.scope=="standalone"{json!("internal/signals/server.go")}else{Value::Null},"line":null})),"human",&[])?;
        let mut identity = safe_identity(&response)?;
        identity["target_commit_sha"] = preview["commit_sha"].clone();
        self.record("feedback", started, identity)
    }
    pub(super) fn release(&mut self, wait: u64) -> Result<Value> {
        let started = Instant::now();
        if self.scope == "standalone" {
            ensure!(
                self.has_stage("feedback_revision_committed"),
                "feedback revision must commit before Studio release"
            );
        }
        let (run, preview) = self.ready_preview(wait)?;
        let run_id = text(&run, "run_id")?;
        ensure!(valid_id(run_id), "invalid Run ID");
        let path = format!("/adam/v1/runs/{run_id}");
        let commit = text(&run, "validated_sha")?;
        let validation = text(&run, "validation_id")?;
        let preview_id = text(&preview, "preview_id")?;
        let digest = format!("{:x}", Sha256::digest(preview_id.as_bytes()));
        let accept = format!("{}-{}-accept-{}", self.key, self.project, &digest[..16]);
        self.request("POST",1,&format!("{path}/accept"),Some(&json!({"tenant_id":self.scope,"project_id":self.project_id,"idempotency_key":accept,"commit_sha":commit,"validation_id":validation,"preview_id":preview_id,"artifact_digest":preview["artifact_digest"]})),"human",&[])?;
        let key = format!("{}-{}-release-{commit}", self.key, self.project);
        let identity = self.identity();
        ensure!(
            valid_sha(text(&identity, "expected_main_head")?),
            "invalid expected main head"
        );
        let payload = json!({"tenant_id":self.scope,"project_id":self.project_id,"acceptance_idempotency_key":accept,"idempotency_key":key,"expected_main_head":identity["expected_main_head"]});
        let response = self.request(
            "POST",
            1,
            &format!("{path}/promote"),
            Some(&payload),
            "human",
            &[],
        )?;
        if response["state"] != "succeeded" {
            self.record("promotion_held", started, response.clone())?;
        }
        verify_release(&identity, &preview, &response)?;
        self.verify_app(
            &format!("http://127.0.0.1:{}", self.base + 20 + self.index() as u16),
            &preview,
            self.scope == "standalone",
        )?;
        let replay = self.request(
            "POST",
            1,
            &format!("{path}/promote"),
            Some(&payload),
            "human",
            &[],
        )?;
        ensure!(
            safe_identity(&response)? == safe_identity(&replay)?,
            "promotion replay changed verified identity"
        );
        self.record("released", started, response.clone())?;
        if self.scope == "standalone" {
            self.receipt["release_key"] = json!(key);
            self.save()?;
        }
        Ok(response)
    }
}
