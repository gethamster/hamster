use super::{
    core::{Acceptance, read_json},
    gates::*,
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{path::Path, time::Instant};

impl Acceptance {
    pub(super) fn promote(&mut self, local_state: &Path) -> Result<Value> {
        ensure!(
            self.scope == "standalone",
            "component promotion belongs to Studio"
        );
        let started = Instant::now();
        let release_key = text(&self.receipt, "release_key")?.to_owned();
        let build_path = text(&self.receipt, "build_receipt")?.to_owned();
        let mut build = read_json(Path::new(&build_path))?;
        let image = text(&build, "image")?;
        ensure!(
            image.starts_with("registry:5000/standalone/system@sha256:"),
            "Studio receipt names another source"
        );
        build["image"] = json!(image.replacen("registry:5000/", "127.0.0.1:17350/", 1));
        let release = self.request(
            "GET",
            3,
            &format!(
                "/v1/releases/{release_key}?tenant_id=studio&project_id={}",
                self.project_id
            ),
            None,
            "release",
            &[],
        )?;
        ensure!(
            release["idempotency_key"] == release_key,
            "Studio release identity changed"
        );
        crate::promotion::validate_association("signals", &release, &build)?;
        if self.receipt["local_manifest_hash"].is_null() {
            self.receipt["local_manifest_hash"] = json!(crate::promotion::manifest_hash(
                &read_json(&local_state.join("images.json"))?
            )?);
            self.save()?;
        }
        let result = self.promote_component(local_state, &release_key, &build)?;
        if result["state"] != "succeeded" {
            self.record("local_promotion_held", started, json!({}))?;
            anyhow::bail!("Studio component promotion remains retryable");
        }
        self.record("local_component_promoted",started,json!({"run_id":release["run_id"],"commit_sha":release["commit_sha"],"tree_sha":release["validated_tree_sha"],"merge_commit_sha":release["merge_commit_sha"],"artifact_digest":result["image"]}))?;
        self.receipt["component_promotion_verified"] = json!(true);
        self.save()?;
        Ok(result)
    }
    fn promote_component(
        &self,
        local_state: &Path,
        release_key: &str,
        build: &Value,
    ) -> Result<Value> {
        #[cfg(test)]
        if self.test_requests.is_some() {
            return self.request("PROMOTE", 0, "signals", Some(build), "", &[]);
        }
        crate::promotion::promote(
            &self.state,
            local_state,
            "signals",
            release_key,
            build,
            text(&self.receipt, "local_manifest_hash")?,
            &format!("{}-system-local-promotion", self.key),
        )
    }
}
