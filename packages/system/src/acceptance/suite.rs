use super::{
    core::{Acceptance, read_json, write_private},
    flow::PROJECTS,
    gates::*,
    probe_support::execute,
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{collections::HashSet, path::Path, process::Command, time::Duration};

fn aggregate(receipt: &Value, foundry: &Value, pins: &Value) -> Result<()> {
    ensure!(
        foundry["component_promotion_verified"] == true,
        "Foundry component promotion is not verified"
    );
    let promoted = foundry["stages"]
        .as_array()
        .and_then(|stages| {
            stages
                .iter()
                .rev()
                .find(|s| s["stage"] == "local_component_promoted")
        })
        .ok_or_else(|| anyhow::anyhow!("Foundry promotion stage missing"))?;
    ensure!(
        pins["images"]["signals"] == promoted["artifact_digest"],
        "Local Signals pin differs from Foundry promotion"
    );
    let stages = receipt["stages"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("missing acceptance stages"))?;
    let mut runs = HashSet::new();
    for project in PROJECTS {
        let identity = &receipt["projects"][project];
        let run = text(identity, "run_id")?;
        ensure!(runs.insert(run), "projects share Run identity");
        let names = stages
            .iter()
            .filter(|s| s["run_id"] == run)
            .filter_map(|s| s["stage"].as_str())
            .collect::<Vec<_>>();
        ensure!(
            names.contains(&"released")
                && names.iter().filter(|s| **s == "worker_completed").count() >= 2
                && names.iter().filter(|s| **s == "preview_verified").count() >= 2
                && names.contains(&"feedback")
                && names.contains(&"feedback_revision_scheduled"),
            "project lacks agent feedback, preview, or release evidence"
        );
        let builds = receipt["build_measurements"][project]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("missing incremental build evidence"))?;
        ensure!(
            builds.len() >= 2 && builds.last().unwrap()["built_commit"] == identity["commit_sha"],
            "project lacks reviewed incremental build"
        );
        ensure!(
            valid_sha(text(identity, "tree_sha")?)
                && valid_sha(text(identity, "merge_commit_sha")?)
                && identity["merge_commit_sha"] != identity["commit_sha"]
                && valid_digest(text(identity, "artifact_digest")?),
            "project lacks valid tree, distinct merge, or immutable artifact"
        );
    }
    Ok(())
}
fn timings(receipt: &Value, id: &Value, project_id: &str) -> Result<(f64, f64)> {
    let stages = receipt["stages"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("missing stages"))?;
    let duration = |name: &str, project_match: bool, commit_match: bool| -> Result<f64> {
        let item = stages
            .iter()
            .rev()
            .find(|s| {
                s["stage"] == name
                    && (if project_match {
                        s["project_id"] == project_id
                    } else {
                        s["run_id"] == id["run_id"]
                    })
                    && (!commit_match || s["commit_sha"] == id["commit_sha"])
            })
            .ok_or_else(|| anyhow::anyhow!("timing evidence is incomplete"))?;
        let seconds = item["wall_seconds"]
            .as_f64()
            .filter(|s| s.is_finite() && *s >= 0.0)
            .ok_or_else(|| anyhow::anyhow!("invalid timing evidence"))?;
        Ok(seconds)
    };
    let warm = duration("built", false, true)?
        + duration("checkpoint", true, true)?
        + duration("preview_verified", false, true)?;
    let deploy = duration("released", false, false)?;
    ensure!(
        warm < 60.0 && deploy < 15.0,
        "warm preview or digest deployment target missed"
    );
    Ok((warm, deploy))
}
fn git(repo: &Path, args: &[&str], token: Option<&str>) -> Result<String> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0");
    if let Some(token) = token {
        command
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "http.extraHeader")
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Bearer {token}"),
            );
    }
    let bytes = execute(command, Duration::from_secs(60))?;
    String::from_utf8(bytes)
        .map(|s| s.trim().into())
        .map_err(|_| anyhow::anyhow!("invalid Git output"))
}
impl Acceptance {
    pub(super) fn suite_git(&self, repo: &Path, args: &[&str], authorized: bool) -> Result<String> {
        #[cfg(test)]
        if self.test_requests.is_some() {
            return self
                .request("GIT", 0, &args.join(" "), None, "", &[])?
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| anyhow::anyhow!("invalid mocked Git response"));
        }
        let token = if authorized {
            Some(self.token("git_operator")?)
        } else {
            None
        };
        git(repo, args, token.as_deref())
    }
    #[cfg(test)]
    pub(super) fn verify_suite(&mut self, foundry_state: &Path) -> Result<Value> {
        self.verify_suite_with_key(foundry_state, "signals-accept-001")
    }
    pub(super) fn verify_suite_with_key(
        &mut self,
        foundry_state: &Path,
        foundry_key: &str,
    ) -> Result<Value> {
        ensure!(self.scope == "local", "suite verification belongs to Local");
        ensure!(valid_key(foundry_key), "invalid Foundry acceptance key");
        let foundry = read_json(
            &foundry_state
                .join("acceptance")
                .join(format!("{foundry_key}.json")),
        )?;
        let pins = read_json(&self.state.join("images.json"))?;
        aggregate(&self.receipt, &foundry, &pins)?;
        let mut report = json!({"schema_version":1,"scope":"local","foundry_signals_digest":pins["images"]["signals"],"projects":{}});
        for (index, project) in PROJECTS.iter().enumerate() {
            let driver = Acceptance::new("local", project, &self.state, &self.key)?;
            #[cfg(test)]
            let mut driver = driver;
            #[cfg(test)]
            {
                driver.test_requests = self.test_requests.take();
            }
            let id = driver.identity();
            let run = driver.run_state()?;
            let association = &run["release_association"];
            ensure!(
                run["state"] == "released"
                    && association["built_commit_sha"] == id["commit_sha"]
                    && association["validated_tree_sha"] == id["tree_sha"]
                    && association["merge_commit_sha"] == id["merge_commit_sha"]
                    && association["artifact_digest"] == id["artifact_digest"]
                    && run["released_digest"] == id["artifact_digest"],
                "live release association differs from reviewed checkpoint"
            );
            driver.verify_app(
                &format!("http://127.0.0.1:{}", driver.base + 20 + index as u16),
                &id,
                false,
            )?;
            let repo = self.state.join("repositories").join(project);
            let remote = format!("http://127.0.0.1:{}/local/{project}.git", driver.base + 5);
            ensure!(
                driver.suite_git(&repo, &["remote", "get-url", "origin"], false)? == remote,
                "WALGIT remote changed"
            );
            driver.suite_git(&repo, &["fetch", "origin", "main"], true)?;
            ensure!(
                driver.suite_git(&repo, &["rev-parse", "FETCH_HEAD"], false)?
                    == text(&id, "merge_commit_sha")?
                    && driver.suite_git(&repo, &["rev-parse", "FETCH_HEAD^{tree}"], false)?
                        == text(&id, "tree_sha")?,
                "WALGIT main differs from reviewed tree"
            );
            let observed = driver.request(
                "GET",
                4,
                &format!("/v1/observations?project_id={}", driver.project_id),
                None,
                "signals",
                &[("X-Tenant-ID", "local")],
            )?;
            let items = observed["items"]
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("Signals observations missing"))?;
            ensure!(
                items
                    .iter()
                    .all(|item| item["project_id"] == driver.project_id)
                    && items.iter().any(|item| item["run_id"] == run["run_id"]
                        && item["kind"] == "local.acceptance.released"),
                "Signals release observation missing or project isolation failed"
            );
            let (warm, deploy) = timings(&self.receipt, &id, &driver.project_id)?;
            report["projects"][*project] = json!({"run_id":run["run_id"],"built_commit":id["commit_sha"],"reviewed_tree":id["tree_sha"],"merge_commit":id["merge_commit_sha"],"deployed_digest":id["artifact_digest"],"health_verified":true,"signals_release_observed":true,"warm_build_and_preview_seconds":warm,"deployment_seconds":deploy});
            let caller =
                Acceptance::new("local", PROJECTS[(index + 1) % 3], &self.state, &self.key)?;
            #[cfg(test)]
            let mut caller = caller;
            #[cfg(test)]
            {
                caller.test_requests = driver.test_requests.take();
            }
            let result = caller.request(
                "POST",
                2,
                &format!("/v1/projects/{}/operations/summary", driver.project_id),
                Some(&json!({"task":run["run_id"]})),
                "bridge",
                &[],
            );
            ensure!(
                result.is_err_and(|error| matches!(
                    error.to_string().as_str(),
                    "HTTP stage held: status 401" | "HTTP stage held: status 403"
                )),
                "cross-project bridge denial failed"
            );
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
                .join(format!("{}-post-promotion.json", self.key)),
            &report,
        )?;
        Ok(report)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    pub(super) fn fixture() -> (Value, Value, Value) {
        let digest = format!("registry:5000/signals@sha256:{}", "f".repeat(64));
        let mut receipt = json!({"projects":{},"stages":[],"build_measurements":{}});
        for project in PROJECTS {
            let id = json!({"run_id":project,"commit_sha":"a".repeat(40),"tree_sha":"b".repeat(40),"merge_commit_sha":"c".repeat(40),"artifact_digest":digest});
            receipt["projects"][project] = id;
            for stage in [
                "worker_completed",
                "worker_completed",
                "preview_verified",
                "preview_verified",
                "feedback",
                "feedback_revision_scheduled",
                "released",
            ] {
                receipt["stages"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"run_id":project,"stage":stage}));
            }
            receipt["build_measurements"][project] =
                json!([{"built_commit":"old"},{"built_commit":"a".repeat(40)}]);
        }
        (
            receipt,
            json!({"component_promotion_verified":true,"stages":[{"stage":"local_component_promoted","artifact_digest":digest}]}),
            json!({"images":{"signals":digest}}),
        )
    }
    #[test]
    fn aggregate_requires_real_revision_and_foundry_pin() {
        let (good, foundry, pins) = fixture();
        assert!(aggregate(&good, &foundry, &pins).is_ok());
        let mut bad = good.clone();
        bad["stages"]
            .as_array_mut()
            .unwrap()
            .retain(|s| s["stage"] != "feedback_revision_scheduled");
        assert!(aggregate(&bad, &foundry, &pins).is_err());
        let mut bad = pins.clone();
        bad["images"]["signals"] = json!("wrong");
        assert!(aggregate(&good, &foundry, &bad).is_err());
        let mut bad = good;
        bad["projects"]["notes"]["run_id"] = json!("hello");
        assert!(aggregate(&bad, &foundry, &pins).is_err());
    }
    #[test]
    fn timing_gate_does_not_accept_missing_or_slow_evidence() {
        let id = json!({"run_id":"run","commit_sha":"sha"});
        let mut receipt = json!({"stages":[]});
        assert!(timings(&receipt, &id, "project").is_err());
        for stage in ["built", "checkpoint", "preview_verified", "released"] {
            receipt["stages"].as_array_mut().unwrap().push(json!({"stage":stage,"run_id":"run","project_id":"project","commit_sha":"sha","wall_seconds":1.0}));
        }
        assert_eq!(timings(&receipt, &id, "project").unwrap(), (3.0, 1.0));
        receipt["stages"][0]["wall_seconds"] = json!(60);
        assert!(timings(&receipt, &id, "project").is_err());
    }
}

#[cfg(test)]
mod full_tests {
    use super::*;
    use std::{cell::RefCell, collections::VecDeque};
    #[test]
    fn full_suite_checks_all_projects_git_heads_signals_and_denial_before_certifying() {
        for denied in [true, false] {
            let local = tempfile::tempdir().unwrap();
            let foundry = tempfile::tempdir().unwrap();
            write_private(
                &local.path().join("credentials.json"),
                &json!({"scope":"local"}),
            )
            .unwrap();
            let (mut receipt, foundry_receipt, pins) = super::tests::fixture();
            receipt["schema_version"] = json!(1);
            receipt["scope"] = json!("local");
            receipt["key"] = json!("test");
            receipt["end_to_end_verified"] = json!(false);
            for project in PROJECTS {
                for stage in ["built", "checkpoint", "preview_verified", "released"] {
                    receipt["stages"].as_array_mut().unwrap().push(json!({"stage":stage,"run_id":project,"project_id":project_id("local",project),"commit_sha":"a".repeat(40),"wall_seconds":1.0}));
                }
            }
            write_private(&local.path().join("acceptance/test.json"), &receipt).unwrap();
            write_private(&local.path().join("images.json"), &pins).unwrap();
            write_private(
                &foundry.path().join("acceptance/signals-accept-001.json"),
                &foundry_receipt,
            )
            .unwrap();
            let mut driver = Acceptance::new("local", "hello", local.path(), "test").unwrap();
            let mut queue = VecDeque::new();
            for project in PROJECTS {
                let id = &receipt["projects"][project];
                for (method, path, response) in [
                    (
                        "GET",
                        "/adam/v1/runs/",
                        json!({"run_id":project,"state":"released","released_digest":id["artifact_digest"],"release_association":{"built_commit_sha":id["commit_sha"],"validated_tree_sha":id["tree_sha"],"merge_commit_sha":id["merge_commit_sha"],"artifact_digest":id["artifact_digest"]}}),
                    ),
                    ("GET", "/healthz", json!({"ok":true})),
                    (
                        "GET",
                        "/identity",
                        json!({"project":project,"built_commit":id["commit_sha"],"image_digest":id["artifact_digest"]}),
                    ),
                    (
                        "GIT",
                        "remote get-url",
                        json!(format!("http://127.0.0.1:17405/local/{project}.git")),
                    ),
                    ("GIT", "fetch origin main", json!("")),
                    (
                        "GIT",
                        "rev-parse FETCH_HEAD",
                        id["merge_commit_sha"].clone(),
                    ),
                    ("GIT", "rev-parse FETCH_HEAD^{tree}", id["tree_sha"].clone()),
                    (
                        "GET",
                        "/v1/observations?",
                        json!({"items":[{"project_id":project_id("local",project),"run_id":project,"kind":"local.acceptance.released"}]}),
                    ),
                    (
                        "POST",
                        "/operations/summary",
                        if denied {
                            json!({"__http_status":403})
                        } else {
                            json!({})
                        },
                    ),
                ] {
                    queue.push_back((method.into(), path.into(), response));
                }
                if !denied {
                    break;
                }
            }
            driver.test_requests = Some(RefCell::new(queue));
            let result = driver.verify_suite(foundry.path());
            assert_eq!(result.is_ok(), denied);
            let saved = read_json(&local.path().join("acceptance/test.json")).unwrap();
            assert_eq!(saved["end_to_end_verified"] == true, denied);
            if denied {
                assert_eq!(result.unwrap()["projects"].as_object().unwrap().len(), 3);
                assert!(driver.test_requests.as_ref().unwrap().borrow().is_empty());
            }
        }
    }
}
