use super::{
    core::{Acceptance, read_json},
    gates::*,
};
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};

pub(super) const PROJECTS: [&str; 3] = ["hello", "calculator", "notes"];
const OBJECTIVES: [&str; 3] = [
    "Change the homepage greeting to Hello from our branch. Update meaningful tests, run cargo test --locked, and commit the change on this Run branch. Keep /healthz and /identity working.",
    "Add subtraction to /calculate using operation=subtract while preserving default addition. Update the form and add meaningful tests. Run cargo test --locked and commit on this Run branch. Keep health and identity working.",
    "Show the number of stored notes on the Notes page. Add a meaningful persistence/count test, preserve escaped content, run cargo test --locked, and commit on this Run branch.",
];
pub(super) const FEEDBACK: [&str; 3] = [
    "Revise the greeting to Hello from our reviewed branch. Update its test, verify cargo test --locked, and commit the revision on the same Run branch.",
    "Please make an unknown operation return HTTP 400 rather than silently using addition. Add a regression test, run cargo test --locked, and commit on the same branch.",
    "Please display singular 1 note and plural 2 notes correctly. Cover zero, one, and multiple notes, run cargo test --locked, and commit on this same branch.",
];
pub(super) const FOUNDRY_FEEDBACK: &str = "On this same Run branch, revise the Signals /healthz JSON response to also include contract:\"foundry-v1\". Extend the regression test to require the new field and preserve status and service. Commit the revision on this branch. Validate with docker build --target checks .; the host sandbox does not include Go.";
const FOUNDRY_OBJECTIVE: &str = "In the Foundry system project, update the Signals Go service health endpoint in internal/signals/server.go to include JSON service:\"signals\" alongside status:\"ok\". Add a meaningful Go regression test for the response. Commit your change on this Run branch and preserve all other Signals behavior. Validate with docker build --target checks . because Go runs in the pinned Docker builder rather than the host sandbox. This is a bounded system-component change, not a new project.";

fn options(args: &[String]) -> Result<BTreeMap<String, String>> {
    let mut options = BTreeMap::new();
    let mut i = 0;
    while i < args.len() {
        let key = &args[i];
        ensure!(
            [
                "--state-dir",
                "--key",
                "--project",
                "--allow-model",
                "--wait-seconds",
                "--build-receipt",
                "--foundry-state-dir",
                "--builder-image",
                "--runtime-image",
                "--local-state",
                "--scenario",
                "--foundry-key",
                "--session-id",
                "--run-id"
            ]
            .contains(&key.as_str()),
            "unknown acceptance option"
        );
        let value = if key == "--allow-model" {
            "true".into()
        } else {
            i += 1;
            args.get(i)
                .filter(|value| !value.starts_with("--"))
                .ok_or_else(|| anyhow::anyhow!("acceptance option requires value"))?
                .clone()
        };
        ensure!(
            options.insert(key.clone(), value).is_none(),
            "duplicate acceptance option"
        );
        i += 1;
    }
    Ok(options)
}
pub fn run(args: &[String]) -> Result<Value> {
    run_with(args, Acceptance::new_with_scenario)
}
fn run_with(
    args: &[String],
    factory: impl FnOnce(&str, &str, &Path, &str, &str) -> Result<Acceptance>,
) -> Result<Value> {
    ensure!(
        args.len() >= 2,
        "usage: system acceptance <local|foundry> <stage> --state-dir PATH --key ID"
    );
    let opts = options(&args[2..])?;
    let get = |name: &str| {
        opts.get(name)
            .ok_or_else(|| anyhow::anyhow!("missing acceptance option {name}"))
    };
    let project = opts
        .get("--project")
        .map(String::as_str)
        .unwrap_or("system");
    let scenario = opts
        .get("--scenario")
        .map(String::as_str)
        .unwrap_or("legacy-v1");
    if scenario == super::browser_v2::SCENARIO {
        super::browser_v2::allowed_stage(&args[1])?;
    }
    let mut acceptance = factory(
        &args[0],
        project,
        Path::new(get("--state-dir")?),
        get("--key")?,
        scenario,
    )?;
    let wait = opts
        .get("--wait-seconds")
        .map(|v| v.parse::<u64>())
        .transpose()?
        .unwrap_or(60);
    ensure!(
        wait <= 3600,
        "acceptance observation is bounded to one hour"
    );
    let started = Instant::now();
    let result = if acceptance.browser_v2() {
        acceptance.observe_browser(&args[1], &opts, wait)
    } else {
        match args[1].as_str() {
            "status" => {
                let state = acceptance.run_state()?;
                acceptance.record("observed", started, state)
            }
            "submit" => acceptance.submit(),
            "seed" => acceptance.seed(),
            "workspace" => acceptance.workspace(),
            "recover" => acceptance.recover(),
            "agent" => acceptance.agent(wait, opts.contains_key("--allow-model")),
            "wait" => acceptance.wait_worker(wait),
            "integrate" => acceptance.integrate(),
            "checkpoint" => acceptance.checkpoint(&read_json(Path::new(get("--build-receipt")?))?),
            "preview" => acceptance.preview(wait),
            "feedback" => acceptance.feedback(wait),
            "continue-feedback" => acceptance.continue_feedback(wait),
            "release" => acceptance.release(wait),
            "verify-suite" => acceptance.verify_suite_with_key(
                Path::new(get("--foundry-state-dir")?),
                opts.get("--foundry-key")
                    .map(String::as_str)
                    .unwrap_or("signals-accept-001"),
            ),
            "publish" => acceptance.publish(
                opts.get("--builder-image").map(String::as_str),
                opts.get("--runtime-image").map(String::as_str),
            ),
            "promote" => acceptance.promote(Path::new(get("--local-state")?)),
            stage => bail!("unknown acceptance stage {stage}; no stage ran"),
        }
    };
    match result {
        Ok(_) => Ok(
            json!({"receipt":acceptance.receipt_path,"end_to_end_verified":acceptance.receipt["end_to_end_verified"]}),
        ),
        Err(error) if error.downcast_ref::<Pending>().is_some() => {
            acceptance.record(
                &format!("{}_pending", args[1]),
                started,
                json!({"run_id":acceptance.identity()["run_id"]}),
            )?;
            Ok(
                json!({"receipt":acceptance.receipt_path,"pending":true,"end_to_end_verified":false}),
            )
        }
        Err(error) => {
            let _ = acceptance.record(
                &format!("{}_failed", args[1]),
                started,
                json!({"run_id":acceptance.identity()["run_id"]}),
            );
            Err(error)
        }
    }
}

#[cfg(test)]
#[path = "flow_tests.rs"]
mod tests;
#[derive(Debug)]
pub(super) struct Pending;
impl std::fmt::Display for Pending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("durable stage is pending; repeat observation without submitting another Run")
    }
}
impl std::error::Error for Pending {}
pub(super) fn again(started: Instant, wait: u64, interval: u64) -> Result<()> {
    if started.elapsed() >= Duration::from_secs(wait) {
        return Err(Pending.into());
    }
    std::thread::sleep(
        Duration::from_secs(interval)
            .min(Duration::from_secs(wait).saturating_sub(started.elapsed())),
    );
    Ok(())
}
impl Acceptance {
    pub(super) fn index(&self) -> usize {
        PROJECTS
            .iter()
            .position(|p| *p == self.project)
            .unwrap_or(0)
    }
    fn submission(&self) -> Value {
        json!({"tenant_id":self.scope,"project_id":self.project_id,"thread_id":format!("{}-{}-thread",self.key,self.project),"brief_id":format!("{}-{}-brief",self.key,self.project),"objective":if self.scope=="local"{OBJECTIVES[self.index()]}else{FOUNDRY_OBJECTIVE}})
    }
    fn submit(&mut self) -> Result<Value> {
        ensure!(
            self.scope == "local",
            "Foundry requires real Discovery agent submission"
        );
        let started = Instant::now();
        let payload = self.submission();
        let key = self.receipt["submission_keys"][&self.project]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{}-{}-direct-v1", self.key, self.project));
        ensure!(valid_id(&key), "saved submission key is invalid");
        self.receipt["submission_keys"][&self.project] = json!(key);
        self.save()?;
        let path = format!("/adam/v1/run-submissions/{key}");
        let response = self.request("POST", 1, &path, Some(&payload), "human", &[])?;
        let replay = self.request("POST", 1, &path, Some(&payload), "human", &[])?;
        let response = if response["run"].is_object() {
            response["run"].clone()
        } else {
            response
        };
        let replay = if replay["run"].is_object() {
            replay["run"].clone()
        } else {
            replay
        };
        ensure!(
            response["run_id"] == replay["run_id"]
                && response["branch_ref"] == replay["branch_ref"]
                && response["run_id"].as_str().is_some_and(valid_id),
            "submission replay changed Run identity"
        );
        self.record("submitted", started, response)
    }
    fn agent(&mut self, wait: u64, allow_model: bool) -> Result<Value> {
        let started = Instant::now();
        let mut identity = self.identity();
        if identity["session_id"].as_str().is_none() {
            if self.scope == "foundry" {
                ensure!(
                    allow_model,
                    "Foundry requires explicit --allow-model after Local agent quiescence"
                );
                ensure!(
                    self.has_stage("workspace_ready"),
                    "verify Foundry seed and workspace before model work"
                );
            }
            let message = format!(
                "Invoke submit_run exactly once with {}. Use this selected project and its existing source repository. Reuse this same idempotency_key to reconcile an uncertain response; keep the durable Run branch.",
                json!({"objective":self.submission()["objective"],"idempotency_key":format!("{}-{}",self.key,self.project)})
            );
            let created = self.request(
                "POST",
                0,
                "/eve/v1/session",
                Some(&json!({"message":message})),
                "human",
                &[
                    ("X-Adam-Tenant", &self.scope),
                    ("X-Adam-Project", &self.project_id),
                ],
            )?;
            let session = text(&created, "sessionId")?;
            ensure!(
                valid_id(session),
                "Discovery did not return safe session identity"
            );
            self.record(
                "discover_agent_requested",
                started,
                json!({"session_id":session}),
            )?;
            identity = self.identity();
        }
        let session = text(&identity, "session_id")?;
        ensure!(valid_id(session), "invalid saved session ID");
        loop {
            let url = format!(
                "http://127.0.0.1:{}/eve/v1/session/{session}/stream?startIndex=0&includeTailIndex=1",
                self.base
            );
            let bytes = self.bytes(
                "GET",
                &url,
                None,
                Some(&self.token("human")?),
                &[
                    ("X-Adam-Tenant", &self.scope),
                    ("X-Adam-Project", &self.project_id),
                ],
                15,
            )?;
            let events = bytes
                .split(|b| *b == b'\n')
                .filter(|line| line.iter().any(|b| !b.is_ascii_whitespace()))
                .map(serde_json::from_slice)
                .collect::<std::result::Result<Vec<Value>, _>>()
                .map_err(|_| anyhow::anyhow!("invalid Discovery stream event"))?;
            if let Some(mut output) = submission_from_events(&events)? {
                output["session_id"] = json!(session);
                return self.record("discover_agent_submitted", started, output);
            }
            again(started, wait, 2)?;
        }
    }
    pub(super) fn has_stage(&self, stage: &str) -> bool {
        self.receipt["stages"].as_array().is_some_and(|stages| {
            stages.iter().any(|s| {
                s["stage"] == stage
                    && (self.scope == "foundry" || s["project_id"] == self.project_id)
            })
        })
    }
    fn wait_worker(&mut self, wait: u64) -> Result<Value> {
        if self.scope == "foundry" {
            return self.wait_foundry(wait);
        }
        let started = Instant::now();
        loop {
            let summary = self.bridge("summary", json!({}))?;
            ensure!(
                summary["status"] != "failed" && summary["status"] != "cancelled",
                "worker held; repair and resume this same Run"
            );
            if summary["status"] == "succeeded" {
                let branch = &summary["run"];
                let head = text(branch, "head_commit_sha")?;
                ensure!(valid_sha(head), "worker lacks valid committed branch");
                let stages = self.receipt["stages"].as_array().unwrap();
                let scoped = |entry: &&Value| {
                    self.scope == "foundry" || entry["project_id"] == self.project_id
                };
                let previous = stages
                    .iter()
                    .filter(scoped)
                    .rev()
                    .find(|s| s["stage"] == "feedback")
                    .and_then(|s| s["target_commit_sha"].as_str());
                let seed = stages
                    .iter()
                    .filter(scoped)
                    .find(|s| s["stage"] == "seed" || s["stage"] == "seed_verified")
                    .and_then(|s| s["commit_sha"].as_str());
                ensure!(
                    Some(head) != seed,
                    "worker finished without changed committed branch"
                );
                if let Some(previous) = previous {
                    if head == previous {
                        again(started, wait, 5)?;
                        continue;
                    }
                    let baseline = if self.scope == "local" {
                        &self.receipt["feedback_baselines"][&self.project]["agent_steps"]
                    } else {
                        &self.receipt["feedback_prior_steps"]
                    };
                    let new_agent = summary["steps"].as_array().is_some_and(|steps| {
                        steps.iter().any(|s| {
                            s["kind"] == "agent"
                                && s["state"] == "succeeded"
                                && s["attempts"].as_u64().unwrap_or(0) > 0
                                && baseline
                                    .as_array()
                                    .is_some_and(|old| !old.contains(&s["name"]))
                        })
                    });
                    if !new_agent {
                        again(started, wait, 5)?;
                        continue;
                    }
                    if self.scope == "foundry" {
                        self.record("feedback_revision_committed", started, branch.clone())?;
                    }
                }
                return self.record("worker_completed", started, branch.clone());
            }
            again(started, wait, 5)?;
        }
    }
    fn wait_foundry(&mut self, wait: u64) -> Result<Value> {
        let started = Instant::now();
        let identity = self.identity();
        let first = identity["commit_sha"].as_str();
        let feedback = self.receipt["stages"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|s| s["stage"] == "feedback")
            .and_then(|s| s["target_commit_sha"].as_str())
            .map(str::to_owned);
        loop {
            let summary = self.bridge("summary", json!({}))?;
            let branch = &summary["run"];
            ensure!(
                branch["branch_ref"].is_null() || branch["branch_ref"] == identity["branch_ref"],
                "worker switched away from durable Run branch"
            );
            if summary["status"] == "succeeded"
                && let Some(head) = branch["head_commit_sha"].as_str()
            {
                ensure!(valid_sha(head), "worker lacks valid commit");
                if Some(head) != first && Some(head) != feedback.as_deref() {
                    return self.record(
                        if feedback.is_some() {
                            "feedback_revision_committed"
                        } else {
                            "agent_change_committed"
                        },
                        started,
                        branch.clone(),
                    );
                }
                ensure!(
                    Some(head) != first || feedback.is_some(),
                    "worker finished without changed committed branch"
                );
            }
            ensure!(
                summary["status"] != "failed" && summary["status"] != "cancelled",
                "Foundry worker held; repair same Run"
            );
            again(started, wait, 5)?;
        }
    }
    fn integrate(&mut self) -> Result<Value> {
        let started = Instant::now();
        let main = self.bridge("run_main_head", json!({}))?;
        let summary = self.bridge("summary", json!({}))?;
        let branch = &summary["run"];
        let head = branch["head_commit_sha"]
            .as_str()
            .or(branch["head_sha"].as_str())
            .or(branch["commit_sha"].as_str())
            .ok_or_else(|| anyhow::anyhow!("Delivery summary lacks branch head"))?;
        ensure!(
            valid_sha(head) && valid_sha(text(&main, "expected_main_head")?),
            "invalid branch or main head"
        );
        let response = self.bridge(
            "run_integrate_main",
            json!({"expected_head":head,"expected_main_head":main["expected_main_head"]}),
        )?;
        self.record("integrated", started, response)
    }
    fn checkpoint(&mut self, build: &Value) -> Result<Value> {
        let started = Instant::now();
        let identity = self.identity();
        let artifact = checkpoint_artifact(&self.scope, &self.project, &identity, build)?;
        let head = text(build, "built_commit")?;
        ensure!(
            valid_sha(text(&identity, "expected_main_head")?),
            "invalid expected main head"
        );
        let validation = if self.scope == "local" {
            json!(["cargo", "test", "--locked"])
        } else {
            json!(["docker", "build", "--target", "checks", "."])
        };
        let key = if self.scope == "local" {
            format!("{}-{}-checkpoint-{head}", self.key, self.project)
        } else {
            format!("{}-checkpoint-{head}", self.key)
        };
        let response=self.bridge("run_checkpoint",json!({"expected_head":head,"expected_main_head":identity["expected_main_head"],"artifact_digest":artifact,"build_id":format!("{}-{}-{head}",self.key,self.project),"validation":validation,"idempotency_key":key}))?;
        self.bridge("run_publish", json!({"expected_head":head}))?;
        self.record("checkpoint",started,json!({"commit_sha":head,"artifact_digest":artifact,"validation_id":response["validation_id"]}))
    }
}
