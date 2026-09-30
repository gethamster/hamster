use super::{
    core::{Acceptance, read_json, write_private},
    gates::*,
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Seek, SeekFrom},
    path::Path,
    process::Stdio,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn pinned_images(recipe: &str) -> Result<(String, String)> {
    let images = recipe
        .lines()
        .filter_map(|line| {
            let words = line.split_whitespace().collect::<Vec<_>>();
            if words.len() >= 2 && words[0].eq_ignore_ascii_case("FROM") {
                Some(words[1].to_string())
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    ensure!(
        images.len() >= 2,
        "Signals recipe requires pinned Go and distroless images"
    );
    let first = &images[0];
    let last = images.last().unwrap();
    ensure!(
        first.starts_with("golang@sha256:")
            && last.starts_with("gcr.io/distroless/static-debian12@sha256:")
            && valid_digest(first)
            && valid_digest(last),
        "Signals recipe requires pinned Go and distroless images"
    );
    Ok((first.clone(), last.clone()))
}
fn worker(scope: &str, state: &Path, request: &Value) -> Result<Value> {
    let mut input = tempfile::tempfile()?;
    serde_json::to_writer(&mut input, request)?;
    input.seek(SeekFrom::Start(0))?;
    let args = vec![
        "compose".into(),
        "--project-name".into(),
        format!("hamster-{scope}"),
        "--file".into(),
        state
            .join("compose.json")
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("invalid state path"))?
            .into(),
        "exec".into(),
        "-T".into(),
        "deliver".into(),
        "/usr/local/bin/system-worker".into(),
        "publish".into(),
    ];
    let output = crate::bootstrap::runtime::process_stdin(
        "docker",
        &args,
        Duration::from_secs(1800),
        Stdio::from(input),
        2 * 1024 * 1024,
    )?;
    serde_json::from_str(&output).map_err(|_| anyhow::anyhow!("invalid sandbox publisher receipt"))
}
impl Acceptance {
    fn publish_worker(&self, request: &Value) -> Result<Value> {
        #[cfg(test)]
        if self.test_requests.is_some() {
            return self.request(
                "WORKER",
                0,
                request["mode"].as_str().unwrap_or("publish"),
                Some(request),
                "",
                &[],
            );
        }
        worker(&self.scope, &self.state, request)
    }
    fn publish_admission(&self) -> Result<Value> {
        #[cfg(test)]
        if self.test_requests.is_some() {
            return self.request("ADMISSION", 0, &self.scope, None, "", &[]);
        }
        crate::promotion::artifact_admission(&self.scope, &self.state)
    }
    pub(super) fn publish(
        &mut self,
        builder: Option<&str>,
        runtime: Option<&str>,
    ) -> Result<Value> {
        let started = Instant::now();
        let identity = self.identity();
        let (builder, runtime) = if self.scope == "foundry" {
            pinned_images(&fs::read_to_string(
                self.state.join("repositories/system/Dockerfile"),
            )?)?
        } else {
            (
                builder
                    .ok_or_else(|| anyhow::anyhow!("publish requires --builder-image"))?
                    .into(),
                runtime
                    .ok_or_else(|| anyhow::anyhow!("publish requires --runtime-image"))?
                    .into(),
            )
        };
        ensure!(
            valid_digest(&builder) && valid_digest(&runtime),
            "publisher images must be pinned"
        );
        let head = text(&identity, "head_sha")?;
        ensure!(
            valid_sha(head)
                && valid_sha(text(&identity, "tree_sha")?)
                && valid_id(text(&identity, "run_id")?),
            "publication requires integrated Run identities"
        );
        let mut request = json!({"scope":self.scope,"project_id":self.project_id,"project_slug":self.project,"run_id":identity["run_id"],"built_commit":head,"tree_sha":identity["tree_sha"],"builder_image":builder,"runtime_image":runtime});
        if self.scope == "foundry" {
            request["component"] = json!("signals");
        }
        let mut probe = request.clone();
        probe["mode"] = json!("probe");
        let reuse = self.publish_worker(&probe)?;
        let reused = reuse["reused"]
            .as_bool()
            .ok_or_else(|| anyhow::anyhow!("publisher probe returned invalid state"))?;
        if !reused {
            let admission = self.publish_admission()?;
            ensure!(
                admission["admitted"] == true,
                "registry publication paused at admission threshold"
            );
            request["registry_admission"] = json!({"scope":self.scope,"admitted":true,"checked_at":SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64()});
        }
        let receipt = self.publish_worker(&request)?;
        checkpoint_artifact(&self.scope, &self.project, &identity, &receipt)?;
        let seconds = receipt["wall_seconds"]
            .as_f64()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .ok_or_else(|| anyhow::anyhow!("invalid build timing"))?;
        ensure!(
            receipt["reused"].is_boolean(),
            "invalid build reuse evidence"
        );
        let output = self
            .state
            .join("acceptance")
            .join(format!("{}-{}-build-{head}.json", self.key, self.project));
        write_private(&output, &receipt)?;
        if self.scope == "local" {
            if !self.receipt["build_measurements"][&self.project].is_array() {
                self.receipt["build_measurements"][&self.project] = json!([]);
            }
            let builds = self.receipt["build_measurements"][&self.project]
                .as_array_mut()
                .unwrap();
            builds.push(json!({"built_commit":receipt["built_commit"],"artifact_digest":receipt["image"],"wall_seconds":seconds,"reused":receipt["reused"],"measurement":if builds.is_empty(){"first_checkpoint"}else{"subsequent_checkpoint"}}));
        } else {
            self.receipt["build_receipt"] = json!(output);
        }
        let timing = if self.scope == "local" {
            Instant::now()
                .checked_sub(Duration::from_secs_f64(seconds))
                .unwrap_or(started)
        } else {
            started
        };
        self.record("built",timing,json!({"run_id":identity["run_id"],"commit_sha":receipt["built_commit"],"tree_sha":receipt["tree_sha"],"artifact_digest":receipt["image"]}))?;
        Ok(json!({"build_receipt":output}))
    }
    pub(super) fn promote(&mut self, local_state: &Path) -> Result<Value> {
        ensure!(
            self.scope == "foundry",
            "component promotion belongs to Foundry"
        );
        let started = Instant::now();
        let release_key = text(&self.receipt, "release_key")?.to_owned();
        let build_path = text(&self.receipt, "build_receipt")?.to_owned();
        let mut build = read_json(Path::new(&build_path))?;
        let image = text(&build, "image")?;
        ensure!(
            image.starts_with("registry:5000/foundry/system@sha256:"),
            "Foundry receipt names another source"
        );
        build["image"] = json!(image.replacen("registry:5000/", "127.0.0.1:17350/", 1));
        let release = self.request(
            "GET",
            3,
            &format!(
                "/v1/releases/{release_key}?tenant_id=foundry&project_id={}",
                self.project_id
            ),
            None,
            "release",
            &[],
        )?;
        ensure!(
            release["idempotency_key"] == release_key,
            "Foundry release identity changed"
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
            anyhow::bail!("Foundry component promotion remains retryable");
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
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recipe_requires_both_exact_base_image_pins() {
        let good = format!(
            "FROM golang@sha256:{} AS build\nFROM gcr.io/distroless/static-debian12@sha256:{}\n",
            "a".repeat(64),
            "b".repeat(64)
        );
        assert!(pinned_images(&good).is_ok());
        assert!(pinned_images(&good.replace(&"a".repeat(64), "latest")).is_err());
        assert!(pinned_images("FROM golang:latest\nFROM scratch").is_err());
    }
}

#[cfg(test)]
#[path = "publication_tests.rs"]
mod integration_tests;
