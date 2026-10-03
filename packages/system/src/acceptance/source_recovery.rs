use super::*;

impl Acceptance {
    pub(crate) fn recover(&mut self) -> Result<Value> {
        self.recover_with(&Native)
    }
    pub(super) fn recover_with(&mut self, io: &impl SourceIo) -> Result<Value> {
        if self.scope == "local" {
            self.recover_local(io)
        } else {
            self.recover_foundry(io)
        }
    }
    fn recover_local(&mut self, io: &impl SourceIo) -> Result<Value> {
        let started = Instant::now();
        let mut pending = self.receipt["recovery_requests"][&self.project].clone();
        if !pending.is_null() {
            let completed = items(&self.receipt, "stages")
                .iter()
                .rev()
                .find(|stage| {
                    stage["stage"] == "agent_work_recovered"
                        && stage["idempotency_key"] == pending["request"]["idempotency_key"]
                        && stage["signals_observation_id"]
                            .as_str()
                            .is_some_and(|value| !value.is_empty())
                })
                .cloned();
            if let Some(completed) = completed {
                self.clear_local_pending()?;
                pending = Value::Null;
                let summary = io.bridge(self, "summary", json!({}))?;
                if !stopped(&summary["status"]) {
                    return safe_identity(&completed);
                }
            }
        }
        if pending.is_null() {
            pending = self.local_recovery_request(io)?;
            self.receipt["recovery_requests"][&self.project] = pending.clone();
            self.save()?;
        }
        ensure!(
            pending["run_id"] == self.identity()["run_id"],
            "saved recovery belongs to another Run"
        );
        ensure!(
            pending["branch_ref"] == self.identity()["branch_ref"],
            "saved recovery belongs to another Run branch"
        );
        let request = pending["request"].clone();
        validate_request(&request)?;
        ensure!(
            request["validation"] == json!(["cargo", "test", "--locked"]),
            "saved Local recovery validation changed"
        );
        let response = io.bridge(self, "run_recover_step", request.clone())?;
        verify_response(&response, &request, text(&pending, "branch_ref")?)?;
        let tree = io.tree(
            self,
            text(&pending, "run_id")?,
            text(&response, "run_head_sha")?,
        )?;
        ensure!(
            response["tree_sha"] == tree,
            "recovered Run tree differs from the merged branch tree"
        );
        let recorded = io.record(self, "agent_work_recovered", started, response)?;
        self.clear_local_pending()?;
        Ok(recorded)
    }
    fn clear_local_pending(&mut self) -> Result<()> {
        if let Some(map) = self.receipt["recovery_requests"].as_object_mut() {
            map.remove(&self.project);
        }
        self.save()
    }
    fn local_recovery_request(&self, io: &impl SourceIo) -> Result<Value> {
        let summary = io.bridge(self, "summary", json!({}))?;
        let failed = items(&summary, "steps")
            .iter()
            .filter(|step| step["kind"] == "agent" && step["state"] == "failed")
            .collect::<Vec<_>>();
        ensure!(
            stopped(&summary["status"]) && failed.len() == 1,
            "recovery requires this Run to have one failed agent step"
        );
        let step = text(failed[0], "name")?;
        ensure!(valid_id(step), "failed agent step has an invalid name");
        let run = &summary["run"];
        let identity = self.identity();
        let head = run["head_sha"]
            .as_str()
            .or(run["head_commit_sha"].as_str())
            .ok_or_else(|| anyhow::anyhow!("failed Run lacks an exact branch head"))?;
        ensure!(valid_sha(head), "failed Run lacks an exact branch head");
        ensure!(
            run["run_id"] == identity["run_id"],
            "failed Run identity changed"
        );
        ensure!(
            run["branch_ref"] == identity["branch_ref"],
            "failed Run branch changed"
        );
        let run_id = text(run, "run_id")?;
        let inspected = io.bridge(self, "inspect", json!({}))?;
        let workspace = worker_directory(&self.scope, &self.project_id, run_id, step, &inspected)?;
        let worker_head = io.head(self, &workspace)?;
        ensure!(valid_sha(&worker_head), "failed worker head is invalid");
        let key=uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL,format!("https://horde.sh/installations/local/runs/{run_id}/recover/{step}/{worker_head}/{head}").as_bytes()).to_string();
        Ok(
            json!({"run_id":run_id,"branch_ref":run["branch_ref"],"request":{"step":step,"expected_worker_head":worker_head,
            "expected_run_head":head,"validation":["cargo","test","--locked"],"idempotency_key":key}}),
        )
    }
    fn recover_foundry(&mut self, io: &impl SourceIo) -> Result<Value> {
        let started = Instant::now();
        let mut request = self.receipt["recovery_request"].clone();
        if request.is_null() {
            request = self.foundry_recovery_request(io)?;
            self.receipt["recovery_request"] = request.clone();
            self.save()?;
        }
        validate_request(&request)?;
        ensure!(
            request["step"] == "implement" || request["step"].as_str().is_some_and(valid_revision),
            "saved Foundry recovery step is not allowed"
        );
        ensure!(
            request["validation"] == json!(["docker", "build", "--target", "checks", "."]),
            "saved Foundry recovery validation changed"
        );
        let response = io.bridge(self, "run_recover_step", request.clone())?;
        let identity = self.identity();
        verify_response(&response, &request, text(&identity, "branch_ref")?)?;
        ensure!(
            response["task"] == identity["run_id"]
                && response["step"] == request["step"]
                && response["validation"] == request["validation"],
            "recovery did not advance the same verified Run branch"
        );
        let tree = io.tree(
            self,
            text(&response, "task")?,
            text(&response, "run_head_sha")?,
        )?;
        ensure!(
            response["tree_sha"] == tree,
            "recovered Run tree differs from the merged Run tree"
        );
        let repeated = io.bridge(self, "run_recover_step", request)?;
        ensure!(
            repeated == response,
            "recovery replay changed its committed identity"
        );
        let mut recorded = json!({"head_sha":response["run_head_sha"],"tree_sha":response["tree_sha"],"branch_ref":response["branch_ref"],"run_id":response["task"]});
        if response["step"] != "implement" {
            recorded["revision_step_id"] = response["step"].clone();
        }
        io.record(self, "agent_change_recovered", started, recorded)?;
        self.receipt
            .as_object_mut()
            .unwrap()
            .remove("recovery_request");
        self.save()?;
        Ok(response)
    }
    fn foundry_recovery_request(&self, io: &impl SourceIo) -> Result<Value> {
        let inspected = io.bridge(self, "inspect", json!({}))?;
        let summary = io.bridge(self, "summary", json!({}))?;
        ensure!(
            stopped(&inspected["task"]["status"]) && stopped(&summary["status"]),
            "Foundry Run must be stopped before failed-step recovery"
        );
        ensure!(
            !items(&inspected, "attempts")
                .iter()
                .any(|attempt| attempt["state"] == "running" || attempt["state"] == "uncertain"),
            "active or uncertain attempt prevents failed-step recovery"
        );
        let needs_feedback = self.identity()["revision_step_id"].is_null()
            && items(&self.receipt, "stages")
                .iter()
                .any(|stage| stage["stage"] == "feedback");
        let run = if needs_feedback {
            Some(io.run_state(self)?)
        } else {
            None
        };
        let step = allowed_foundry_step(self, &inspected, run.as_ref())?;
        let identity = self.identity();
        let run_id = text(&identity, "run_id")?;
        let workspace = worker_directory(&self.scope, &self.project_id, run_id, &step, &inspected)?;
        let worker_head = io.head(self, &workspace)?;
        let branch = &summary["run"];
        let run_head = text(branch, "head_commit_sha")?;
        ensure!(
            branch["branch_ref"] == identity["branch_ref"]
                && valid_sha(&worker_head)
                && valid_sha(run_head),
            "failed worker and Run branch identities are incomplete"
        );
        if !branch["run_id"].is_null() {
            ensure!(
                branch["run_id"] == identity["run_id"],
                "failed Run identity changed"
            );
        }
        let step_id = &items(&inspected, "steps")
            .iter()
            .find(|item| item["name"] == step)
            .unwrap()["id"];
        let attempt = items(&inspected, "attempts")
            .iter()
            .rev()
            .find(|attempt| &attempt["step"] == step_id)
            .ok_or_else(|| anyhow::anyhow!("failed implementation has no worker attempt"))?;
        let attempt_id = text(attempt, "id")?;
        ensure!(valid_id(attempt_id), "invalid attempt identity");
        Ok(
            json!({"step":step,"expected_worker_head":worker_head,"expected_run_head":run_head,
            "validation":["docker","build","--target","checks","."],"idempotency_key":format!("{}-system-recover-{step}-{attempt_id}",self.key)}),
        )
    }
}
fn stopped(value: &Value) -> bool {
    value == "failed" || value == "blocked"
}
fn valid_revision(value: &str) -> bool {
    let exact_hex = |value: &str, count| {
        value.len() == count
            && value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    value
        .strip_prefix("feedback-")
        .is_some_and(|suffix| exact_hex(suffix, 20))
        || ["implement.followup-", "review.followup-"]
            .iter()
            .any(|prefix| {
                value
                    .strip_prefix(prefix)
                    .is_some_and(|suffix| exact_hex(suffix, 8))
            })
}
fn allowed_foundry_step(
    driver: &Acceptance,
    inspection: &Value,
    run: Option<&Value>,
) -> Result<String> {
    let identity = driver.identity();
    let mut allowed = vec!["implement".to_owned()];
    if !identity["revision_step_id"].is_null() {
        let revision = text(&identity, "revision_step_id")?;
        ensure!(
            valid_revision(revision),
            "saved feedback revision step identity is invalid"
        );
        allowed.push(revision.into());
    } else if let Some(feedback) = items(&driver.receipt, "stages")
        .iter()
        .rev()
        .find(|stage| stage["stage"] == "feedback")
    {
        let prior = driver.receipt["feedback_prior_steps"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("feedback prior steps are missing"))?;
        let run = run.ok_or_else(|| anyhow::anyhow!("feedback Run is missing"))?;
        let feedback_id = format!("{}-system-feedback", driver.key);
        let delivered = items(run, "feedback")
            .iter()
            .find(|item| item["feedback_id"] == feedback_id);
        ensure!(
            run["run_id"] == identity["run_id"]
                && run["branch_ref"] == identity["branch_ref"]
                && delivered.is_some_and(|item| item["target_commit_sha"]
                    == feedback["target_commit_sha"]
                    && item["delivery_state"] == "delivered"),
            "delivered feedback on this Run branch is required for revision recovery"
        );
        let native = items(inspection, "steps")
            .iter()
            .filter(|item| {
                item["name"].as_str().is_some_and(|name| {
                    name.starts_with("implement.followup-") && valid_revision(name)
                }) && !prior.contains(&item["name"])
            })
            .collect::<Vec<_>>();
        ensure!(
            native.len() == 1 && native[0]["state"] == "failed",
            "recovery requires exactly one newly failed implementation followup"
        );
        allowed.push(text(native[0], "name")?.into());
    } else {
        ensure!(
            identity["revision_step_id"].is_null(),
            "saved feedback revision step identity is invalid"
        );
    }
    let failed = items(inspection, "steps")
        .iter()
        .filter(|item| {
            item["name"]
                .as_str()
                .is_some_and(|name| allowed.iter().any(|allowed| allowed == name))
                && item["state"] == "failed"
                && item["id"].as_str().is_some_and(|id| !id.is_empty())
        })
        .collect::<Vec<_>>();
    ensure!(
        failed.len() == 1,
        "recovery requires one failed agent step in this Run"
    );
    Ok(text(failed[0], "name")?.into())
}
fn validate_request(request: &Value) -> Result<()> {
    ensure!(
        valid_id(text(request, "step")?)
            && valid_sha(text(request, "expected_run_head")?)
            && valid_sha(text(request, "expected_worker_head")?)
            && !text(request, "idempotency_key")?.is_empty(),
        "invalid persisted recovery request"
    );
    Ok(())
}
fn verify_response(response: &Value, request: &Value, branch: &str) -> Result<()> {
    ensure!(
        response["recovered"] == true
            && response["branch_ref"] == branch
            && response["idempotency_key"] == request["idempotency_key"]
            && valid_sha(text(response, "run_head_sha")?)
            && valid_sha(text(response, "worker_commit_sha")?)
            && valid_sha(text(response, "tree_sha")?)
            && response["run_head_sha"] != request["expected_run_head"]
            && response["worker_commit_sha"] != request["expected_worker_head"]
            && response["worker_commit_sha"] != response["run_head_sha"],
        "Horde did not recover a changed commit on this Run branch"
    );
    Ok(())
}

#[cfg(test)]
#[path = "source_recovery_tests.rs"]
mod tests;
