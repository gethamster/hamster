use super::super::{core::write_private, flow::PROJECTS, probe_support::execute};
use super::*;
use std::{collections::HashSet, process::Command, time::Duration};
#[cfg(test)]
#[path = "browser_v2_suite_tests.rs"]
mod full_tests;

pub(super) fn pipeline_evidence(summary: &Value, checkpoint: &Value) -> Result<()> {
    let pipeline = &summary["run"]["preview_pipeline"];
    let receipt = &pipeline["receipt"];
    ensure!(
        pipeline["enabled"] == true
            && pipeline["phase"] == "succeeded"
            && pipeline["id"].as_str().is_some_and(valid_id),
        "preview lacks successful durable automatic publication job"
    );
    ensure!(
        pipeline["commit_sha"] == checkpoint["commit_sha"]
            && pipeline["tree_sha"] == checkpoint["tree_sha"]
            && pipeline["generation"]
                .as_str()
                .is_some_and(|hash| hash.len() == 64 && valid_sha(hash))
            && pipeline["recipe_hash"]
                .as_str()
                .is_some_and(|hash| hash.len() == 64 && valid_sha(hash)),
        "automatic publication policy or reviewed source differs from checkpoint"
    );
    ensure!(
        pipeline["review_step_id"].as_str().is_some_and(valid_id)
            && pipeline["review_attempt_id"].as_str().is_some_and(valid_id),
        "automatic publication lacks completed agent review evidence"
    );
    ensure!(
        receipt["built_commit"] == checkpoint["commit_sha"]
            && receipt["tree_sha"] == checkpoint["tree_sha"]
            && receipt["recipe_hash"] == pipeline["recipe_hash"]
            && receipt["image"].as_str().is_some_and(valid_digest)
            && receipt["image"]
                .as_str()
                .and_then(|image| image.split_once('@').map(|(_, digest)| digest))
                == checkpoint["artifact_digest"]
                    .as_str()
                    .and_then(|image| image.split_once('@').map(|(_, digest)| digest)),
        "automatic publisher receipt differs from reviewed checkpoint artifact"
    );
    let signed = &pipeline["checkpoint"];
    ensure!(
        ["commit_sha", "tree_sha", "artifact_digest", "validation_id"]
            .iter()
            .all(|field| !checkpoint[*field].is_null() && signed[*field] == checkpoint[*field])
            && signed["build_id"] == pipeline["id"]
            && signed["attestation"]["algorithm"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
            && signed["attestation"]["payload_b64"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
            && signed["attestation"]["signature_hex"]
                .as_str()
                .is_some_and(|s| !s.is_empty()),
        "automatic job lacks signed checkpoint matching reviewed preview"
    );
    Ok(())
}

fn aggregate_browser(receipt: &Value) -> Result<()> {
    ensure!(
        receipt["scenario"] == SCENARIO,
        "browser acceptance requires versioned receipt"
    );
    let stages = receipt["stages"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("browser stages missing"))?;
    let mut runs = HashSet::new();
    let mut sessions = HashSet::new();
    for project in PROJECTS {
        let id = &receipt["projects"][project];
        let run = text(id, "run_id")?;
        let session = text(id, "session_id")?;
        ensure!(
            runs.insert(run) && sessions.insert(session),
            "browser suite reused a Run or conversation across projects"
        );
        let selected = stages
            .iter()
            .filter(|stage| {
                stage["project_id"] == project_id("local", project) && stage["run_id"] == run
            })
            .collect::<Vec<_>>();
        let position = |name: &str| {
            selected
                .iter()
                .position(|stage| stage["stage"] == name)
                .ok_or_else(|| anyhow::anyhow!("missing browser acceptance stage {name}"))
        };
        ensure!(
            position("browser_attached")? < position("browser_initial_preview")?
                && position("browser_initial_preview")? < position("browser_feedback")?
                && position("browser_feedback")? < position("browser_revised_preview")?
                && position("browser_revised_preview")? < position("browser_released")?,
            "browser stages were not observed in review order"
        );
        ensure!(
            !selected.iter().any(|stage| matches!(
                stage["stage"].as_str(),
                Some("submitted" | "built" | "checkpoint" | "integrated" | "released")
            )),
            "manual acceptance work cannot certify browser-local-v2"
        );
        let first = &receipt["browser_first_previews"][project];
        ensure!(
            valid_sha(text(first, "commit_sha")?)
                && valid_sha(text(id, "commit_sha")?)
                && first["commit_sha"] != id["commit_sha"]
                && first["preview_id"] != id["preview_id"]
                && first["artifact_digest"] != id["artifact_digest"],
            "browser feedback lacks two distinct commits and previews"
        );
        ensure!(
            valid_sha(text(id, "tree_sha")?)
                && valid_sha(text(id, "merge_commit_sha")?)
                && id["merge_commit_sha"] != id["commit_sha"]
                && valid_digest(text(id, "artifact_digest")?),
            "browser release lacks exact reviewed tree, digest or merge identity"
        );
        ensure!(
            receipt["browser_bindings"][project]["run_id"] == run
                && receipt["browser_bindings"][project]["session_id"] == session
                && valid_sha(text(
                    &receipt["browser_bindings"][project],
                    "baseline_main_sha"
                )?)
                && first["commit_sha"] != receipt["browser_bindings"][project]["baseline_main_sha"]
                && first["tree_sha"] != receipt["browser_bindings"][project]["baseline_tree_sha"]
                && first["tree_sha"] != id["tree_sha"],
            "browser baseline binding missing"
        );
        for field in ["accept_key", "promote_key"] {
            ensure!(
                receipt["browser_release"][project][field]
                    .as_str()
                    .is_some_and(valid_id),
                "browser acceptance or promotion evidence missing"
            );
        }
    }
    Ok(())
}

fn verify_foundry(foundry: &Value, pins: &Value) -> Result<()> {
    let stage = foundry["stages"]
        .as_array()
        .and_then(|stages| {
            stages
                .iter()
                .rev()
                .find(|stage| stage["stage"] == "local_component_promoted")
        })
        .ok_or_else(|| anyhow::anyhow!("Foundry component promotion receipt missing"))?;
    ensure!(
        foundry["component_promotion_verified"] == true
            && stage["artifact_digest"] == pins["images"]["signals"],
        "current Signals digest differs from verified Foundry promotion"
    );
    Ok(())
}

fn verify_release_observation(
    observations: &Value,
    project_id: &str,
    identity: &Value,
    release_id: &str,
) -> Result<()> {
    use sha2::{Digest, Sha256};
    ensure!(
        valid_id(release_id),
        "authoritative release identity missing"
    );
    let digest = format!(
        "{:x}",
        Sha256::digest(format!("local\0{project_id}\0{release_id}"))
    );
    let source = format!("discovery:run-release:{digest}");
    let matches = |item: &Value| {
        if item["kind"] != "discovery.run.released" || item["source_ref"] != source {
            return false;
        }
        let Some(message) = item["message"]
            .as_str()
            .filter(|message| message.len() <= 16_384)
        else {
            return false;
        };
        let Ok(body) = serde_json::from_str::<Value>(message) else {
            return false;
        };
        body["schema_version"] == 1
            && body["module"] == "Discovery"
            && body["tenant_id"] == "local"
            && body["project_id"] == project_id
            && body["release_id"] == release_id
            && body["idempotency_key"] == release_id
            && ["thread_id", "brief_id", "run_id"].iter().all(|field| {
                !identity[*field].is_null()
                    && item[*field] == identity[*field]
                    && body[*field] == identity[*field]
            })
            && ["commit_sha", "artifact_digest", "merge_commit_sha"]
                .iter()
                .all(|field| !identity[*field].is_null() && body[*field] == identity[*field])
            && !identity["tree_sha"].is_null()
            && body["validated_tree_sha"] == identity["tree_sha"]
    };
    ensure!(
        observations["items"].as_array().is_some_and(|items| items
            .iter()
            .all(|item| item["project_id"] == project_id)
            && items.iter().any(matches)),
        "Signals production release correlation missing or project isolation failed"
    );
    Ok(())
}

impl Acceptance {
    fn runtime_snapshot(&self, pins: &Value) -> Result<Value> {
        let mut snapshot = json!({});
        for component in [
            "discover",
            "discover-runs",
            "deliver",
            "deliver-bridge",
            "release",
            "signals",
            "walgit",
            "registry",
            "registry-admission",
        ] {
            let name = format!("hamster-local-{component}-1");
            #[cfg(test)]
            let image = if self.test_requests.is_some() {
                self.request("DOCKER", 0, &format!("/runtime/{component}"), None, "", &[])?
            } else {
                inspect_image(&name)?
            };
            #[cfg(not(test))]
            let image = inspect_image(&name)?;
            let image_key = if component == "registry-admission" {
                "deliver"
            } else {
                component
            };
            ensure!(
                image["image"] == pins["images"][image_key] && image["running"] == true,
                "live runtime differs from pinned tested product snapshot"
            );
            snapshot[component] = image;
        }
        Ok(snapshot)
    }
    pub(super) fn verify_browser_suite(
        &mut self,
        foundry_state: &Path,
        foundry_key: &str,
    ) -> Result<Value> {
        ensure!(valid_key(foundry_key), "invalid Foundry acceptance key");
        aggregate_browser(&self.receipt)?;
        let foundry = read_json(
            &foundry_state
                .join("acceptance")
                .join(format!("{foundry_key}.json")),
        )?;
        let pins = read_json(&self.state.join("images.json"))?;
        ensure!(
            pins == self.receipt["runtime_pins"],
            "runtime pins changed during browser acceptance"
        );
        verify_foundry(&foundry, &pins)?;
        let mut report = json!({"schema_version":1,"scenario":SCENARIO,"scope":"local","foundry_key":foundry_key,"runtime":self.runtime_snapshot(&pins)?,"projects":{}});
        for project in PROJECTS {
            let driver =
                Acceptance::new_with_scenario("local", project, &self.state, &self.key, SCENARIO)?;
            #[cfg(test)]
            let mut driver = driver;
            #[cfg(test)]
            {
                driver.test_requests = self.test_requests.take();
            }
            let identity = driver.identity();
            let view = driver.conversation()?;
            let (accept, promote) = browser_decisions(&view, &identity)?;
            ensure!(
                accept["idempotency_key"] == self.receipt["browser_release"][project]["accept_key"]
                    && promote["idempotency_key"]
                        == self.receipt["browser_release"][project]["promote_key"],
                "live browser decision identity differs from recorded evidence"
            );
            let run = &view["run"];
            let association = &run["release_association"];
            ensure!(
                run["state"] == "released"
                    && association["built_commit_sha"] == identity["commit_sha"]
                    && association["validated_tree_sha"] == identity["tree_sha"]
                    && association["merge_commit_sha"] == identity["merge_commit_sha"]
                    && association["artifact_digest"] == identity["artifact_digest"]
                    && run["released_digest"] == identity["artifact_digest"],
                "live released Run differs from reviewed browser checkpoint"
            );
            let endpoint = format!(
                "http://127.0.0.1:{}",
                self.base + 20 + driver.index() as u16
            );
            driver.verify_app(&endpoint, &identity, true)?;
            driver.verify_browser_features(&endpoint, &identity, true)?;
            driver.verify_notes_preserved(&endpoint)?;
            let repo = self.state.join("repositories").join(project);
            let remote = format!("http://127.0.0.1:{}/local/{project}.git", self.base + 5);
            ensure!(
                driver.suite_git(&repo, &["remote", "get-url", "origin"], false)? == remote,
                "browser suite project remote changed"
            );
            driver.suite_git(&repo, &["fetch", "origin", "main"], true)?;
            ensure!(
                driver.suite_git(&repo, &["rev-parse", "FETCH_HEAD"], false)?
                    == text(&identity, "merge_commit_sha")?
                    && driver.suite_git(&repo, &["rev-parse", "FETCH_HEAD^{tree}"], false)?
                        == text(&identity, "tree_sha")?,
                "current main differs from released reviewed tree"
            );
            let observations = driver.request(
                "GET",
                4,
                &format!("/v1/observations?project_id={}", driver.project_id),
                None,
                "signals",
                &[("X-Tenant-ID", "local")],
            )?;
            verify_release_observation(
                &observations,
                &driver.project_id,
                &identity,
                text(association, "release_id")?,
            )?;
            let caller_project = PROJECTS[(driver.index() + 1) % 3];
            let caller = Acceptance::new_with_scenario(
                "local",
                caller_project,
                &self.state,
                &self.key,
                SCENARIO,
            )?;
            #[cfg(test)]
            let mut caller = caller;
            #[cfg(test)]
            {
                caller.test_requests = driver.test_requests.take();
            }
            let denial = caller.request(
                "POST",
                2,
                &format!("/v1/projects/{}/operations/summary", driver.project_id),
                Some(&json!({"task":run["run_id"]})),
                "bridge",
                &[],
            );
            ensure!(
                denial.is_err_and(|error| matches!(
                    error.to_string().as_str(),
                    "HTTP stage held: status 401" | "HTTP stage held: status 403"
                )),
                "cross-project bridge denial failed"
            );
            report["projects"][project] = json!({"run_id":run["run_id"],"session_id":identity["session_id"],"release_id":association["release_id"],"built_commit":identity["commit_sha"],"reviewed_tree":identity["tree_sha"],"merge_commit":identity["merge_commit_sha"],"deployed_digest":identity["artifact_digest"],"features_verified":true,"signals_verified":true});
            #[cfg(test)]
            {
                self.test_requests = caller.test_requests.take();
            }
        }
        report["cross_project_bridge_denial_verified"] = json!(true);
        self.receipt["end_to_end_verified"] = json!(true);
        self.save()?;
        write_private(
            &self
                .state
                .join("acceptance")
                .join(format!("{}-browser-suite.json", self.key)),
            &report,
        )?;
        Ok(report)
    }
}

fn inspect_image(name: &str) -> Result<Value> {
    let mut command = Command::new("docker");
    command.args(["inspect", "--format", "{\"image\":{{json .Config.Image}},\"running\":{{json .State.Running}},\"image_id\":{{json .Image}}}", name]);
    Ok(serde_json::from_slice(&execute(
        command,
        Duration::from_secs(15),
    )?)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pipeline_does_not_accept_manual_or_foreign_publication() {
        let checkpoint = json!({"commit_sha":"a".repeat(40),"tree_sha":"b".repeat(40),"validation_id":"validation-1","artifact_digest":format!("registry:5000/local/hello@sha256:{}","c".repeat(64))});
        let good = json!({"run":{"preview_pipeline":{"enabled":true,"phase":"succeeded","id":"job-1","commit_sha":checkpoint["commit_sha"],"tree_sha":checkpoint["tree_sha"],"generation":"f".repeat(64),"recipe_hash":"d".repeat(64),"review_step_id":"review","review_attempt_id":"attempt-1","receipt":{"built_commit":checkpoint["commit_sha"],"tree_sha":checkpoint["tree_sha"],"recipe_hash":"d".repeat(64),"image":checkpoint["artifact_digest"]},"checkpoint":{"commit_sha":checkpoint["commit_sha"],"tree_sha":checkpoint["tree_sha"],"validation_id":checkpoint["validation_id"],"artifact_digest":checkpoint["artifact_digest"],"build_id":"job-1","attestation":{"algorithm":"hmac-sha256","payload_b64":"AA==","signature_hex":"signature"}}}}});
        assert!(pipeline_evidence(&good, &checkpoint).is_ok());
        for field in [
            "phase",
            "commit_sha",
            "tree_sha",
            "generation",
            "recipe_hash",
            "review_step_id",
            "review_attempt_id",
        ] {
            let mut bad = good.clone();
            bad["run"]["preview_pipeline"][field] = Value::Null;
            assert!(pipeline_evidence(&bad, &checkpoint).is_err(), "{field}");
        }
        let mut bad = good;
        bad["run"]["preview_pipeline"]["receipt"]["image"] = json!(format!(
            "registry:5000/local/hello@sha256:{}",
            "e".repeat(64)
        ));
        assert!(pipeline_evidence(&bad, &checkpoint).is_err());
    }
    #[test]
    fn browser_aggregate_refuses_legacy_or_incomplete_work() {
        assert!(aggregate_browser(&json!({"scenario":"legacy-v1"})).is_err());
        assert!(
            aggregate_browser(&json!({"scenario":SCENARIO,"stages":[],"projects":{}})).is_err()
        );
    }
}
