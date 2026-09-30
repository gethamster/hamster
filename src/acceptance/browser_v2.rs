//! Observational acceptance: the browser and Delivery own all work mutations.
use super::{
    core::{Acceptance, read_json},
    flow::again,
    gates::*,
};
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, time::Instant};

#[path = "browser_v2_features.rs"]
mod features;
#[path = "browser_v2_suite.rs"]
mod suite;
pub(super) const SCENARIO: &str = "browser-local-v2";

pub(super) fn allowed_stage(stage: &str) -> Result<()> {
    ensure!(
        matches!(
            stage,
            "attach" | "preview" | "feedback" | "release" | "status" | "verify-suite"
        ),
        "browser-local-v2 observes browser work; stage cannot drive work or release"
    );
    Ok(())
}

fn validate_attachment(
    view: &Value,
    submit: &Value,
    project: &str,
    session: &str,
    run: &str,
) -> Result<Value> {
    let association = &view["association"];
    ensure!(
        association["session_id"] == session
            && association["tenant_id"] == "local"
            && association["project_id"] == project
            && association["run_id"] == run,
        "browser conversation association differs from selected session or project"
    );
    ensure!(
        submit["run_id"] == run
            && view["run"]["run_id"] == run
            && view["run"]["project_id"] == project
            && submit["branch_ref"] == view["run"]["branch_ref"],
        "model submission differs from persisted Run"
    );
    for field in ["thread_id", "brief_id"] {
        ensure!(
            association[field].as_str().is_some_and(valid_id)
                && association[field] == submit[field],
            "model submission differs from conversation Thread or Brief"
        );
    }
    let mut identity = safe_identity(submit)?;
    identity["session_id"] = json!(session);
    Ok(identity)
}

fn browser_operation(view: &Value, kind: &str, checkpoint: &Value) -> Result<Value> {
    let operation = view["operations"]
        .as_array()
        .and_then(|ops| {
            ops.iter().rev().find(|op| {
                op["source"] == "browser"
                    && op["kind"] == kind
                    && op["state"] == "succeeded"
                    && op["idempotency_key"].as_str().is_some_and(valid_id)
                    && {
                        let request = &op["request"];
                        match kind {
                            "feedback" => request["target_commit_sha"] == checkpoint["commit_sha"],
                            "accept" => [
                                "commit_sha",
                                "validation_id",
                                "preview_id",
                                "artifact_digest",
                            ]
                            .iter()
                            .all(|field| {
                                !checkpoint[*field].is_null()
                                    && request[*field] == checkpoint[*field]
                            }),
                            "promote" => {
                                request["acceptance_idempotency_key"]
                                    == checkpoint["acceptance_idempotency_key"]
                                    && !checkpoint["acceptance_idempotency_key"].is_null()
                            }
                            _ => false,
                        }
                    }
            })
        })
        .ok_or_else(|| anyhow::anyhow!("matching completed browser operation missing"))?;
    Ok(operation.clone())
}
pub(super) fn browser_decisions(view: &Value, identity: &Value) -> Result<(Value, Value)> {
    let accepted = browser_operation(view, "accept", identity)?;
    let mut checkpoint = identity.clone();
    checkpoint["acceptance_idempotency_key"] = accepted["idempotency_key"].clone();
    let promotion = browser_operation(view, "promote", &checkpoint)?;
    verify_release(identity, identity, &promotion["result"])?;
    Ok((accepted, promotion))
}

impl Acceptance {
    pub(super) fn browser_v2(&self) -> bool {
        self.receipt["scenario"] == SCENARIO
    }

    pub(super) fn observe_browser(
        &mut self,
        stage: &str,
        opts: &BTreeMap<String, String>,
        wait: u64,
    ) -> Result<Value> {
        match stage {
            "attach" => self.attach_browser(
                opts.get("--session-id")
                    .ok_or_else(|| anyhow::anyhow!("attach requires --session-id"))?,
                opts.get("--run-id")
                    .ok_or_else(|| anyhow::anyhow!("attach requires --run-id"))?,
            ),
            "preview" => self.observe_preview(wait),
            "feedback" => self.observe_feedback(),
            "release" => self.observe_release(),
            "status" => {
                let started = Instant::now();
                let view = self.conversation()?;
                self.record("browser_observed", started, safe_identity(&view["run"])?)
            }
            "verify-suite" => self.verify_browser_suite(
                Path::new(
                    opts.get("--foundry-state-dir")
                        .ok_or_else(|| anyhow::anyhow!("suite requires --foundry-state-dir"))?,
                ),
                opts.get("--foundry-key")
                    .map(String::as_str)
                    .unwrap_or("signals-accept-001"),
            ),
            _ => bail!("unsupported observational browser stage"),
        }
    }

    pub(super) fn conversation(&self) -> Result<Value> {
        let identity = self.identity();
        let session = text(&identity, "session_id")?;
        ensure!(valid_id(session), "invalid saved browser session");
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("tenant_id", "local")
            .append_pair("project_id", &self.project_id)
            .finish();
        let view = self.request(
            "GET",
            1,
            &format!("/adam/v1/conversations/{session}?{query}"),
            None,
            "human",
            &[],
        )?;
        validate_attachment(
            &view,
            &identity,
            &self.project_id,
            session,
            text(&identity, "run_id")?,
        )?;
        Ok(view)
    }

    fn attach_browser(&mut self, session: &str, run: &str) -> Result<Value> {
        let started = Instant::now();
        ensure!(
            valid_id(session) && valid_id(run),
            "invalid browser session or Run identity"
        );
        let current = self.identity();
        ensure!(
            current["run_id"].is_null()
                || (current["run_id"] == run && current["session_id"] == session),
            "acceptance key is already bound to another browser Run"
        );
        let bytes = self.bytes("GET", &format!("http://127.0.0.1:{}/eve/v1/session/{session}/stream?startIndex=0&includeTailIndex=1", self.base), None, Some(&self.token("human")?), &[], 15)?;
        let events = bytes
            .split(|b| *b == b'\n')
            .filter(|line| line.iter().any(|b| !b.is_ascii_whitespace()))
            .map(serde_json::from_slice)
            .collect::<std::result::Result<Vec<Value>, _>>()
            .map_err(|_| anyhow::anyhow!("invalid Discovery stream event"))?;
        let submit = submission_from_events(&events)?
            .ok_or_else(|| anyhow::anyhow!("model submit_run has not completed"))?;
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("tenant_id", "local")
            .append_pair("project_id", &self.project_id)
            .finish();
        let view = self.request(
            "GET",
            1,
            &format!("/adam/v1/conversations/{session}?{query}"),
            None,
            "human",
            &[],
        )?;
        let identity = validate_attachment(&view, &submit, &self.project_id, session, run)?;
        // Fetch only: the old seed mirror's HEAD is deliberately irrelevant.
        let repo = self.state.join("repositories").join(&self.project);
        let remote = format!(
            "http://127.0.0.1:{}/local/{}.git",
            self.base + 5,
            self.project
        );
        ensure!(
            self.suite_git(&repo, &["remote", "get-url", "origin"], false)? == remote,
            "browser project repository remote changed"
        );
        self.suite_git(&repo, &["fetch", "origin", "main"], true)?;
        let main = self.suite_git(&repo, &["rev-parse", "FETCH_HEAD"], false)?;
        let tree = self.suite_git(&repo, &["rev-parse", "FETCH_HEAD^{tree}"], false)?;
        ensure!(
            valid_sha(&main) && valid_sha(&tree),
            "current remote main baseline is invalid"
        );
        let pins = read_json(&self.state.join("images.json"))?;
        ensure!(
            pins["images"]
                .as_object()
                .is_some_and(|images| !images.is_empty()
                    && images
                        .values()
                        .all(|image| image.as_str().is_some_and(valid_digest))),
            "runtime inputs contain unpinned images"
        );
        let mut binding = json!({"session_id":session,"run_id":run,"baseline_main_sha":main,"baseline_tree_sha":tree});
        if self.project == "hello" {
            let endpoint = format!("http://127.0.0.1:{}/", self.base + 20);
            let body = self.bytes("GET", &endpoint, None, None, &[], 10)?;
            let body = std::str::from_utf8(&body)?;
            let greeting = regex::Regex::new(r"(?s)<p>([^<]+)</p>")?
                .captures(body)
                .ok_or_else(|| anyhow::anyhow!("cannot record existing default greeting"))?[1]
                .to_owned();
            binding["default_greeting"] = json!(greeting);
        }
        if self.project == "notes" {
            binding["notes_snapshot"] =
                self.notes_snapshot(&format!("http://127.0.0.1:{}", self.base + 22))?;
        }
        let saved = &self.receipt["browser_bindings"][&self.project];
        ensure!(
            saved.is_null() || (saved["session_id"] == session && saved["run_id"] == run),
            "browser binding changed"
        );
        if saved.is_null() {
            self.receipt["browser_bindings"][&self.project] = binding;
        }
        if self.receipt["runtime_pins"].is_null() {
            self.receipt["runtime_pins"] = pins;
        }
        self.record("browser_attached", started, identity)
    }

    fn observe_preview(&mut self, wait: u64) -> Result<Value> {
        let started = Instant::now();
        loop {
            let view = self.conversation()?;
            let run = &view["run"];
            let preview = &run["preview"];
            let saved = json!({"artifact_digest":preview["artifact_digest"]});
            if matching_preview(run, &saved) {
                let mut checkpoint = safe_identity(preview)?;
                checkpoint["run_id"] = run["run_id"].clone();
                checkpoint["branch_ref"] = run["branch_ref"].clone();
                checkpoint["validation_id"] = run["validation_id"].clone();
                checkpoint["tree_sha"] = run["validated_tree_sha"].clone();
                let summary = self.bridge("summary", json!({}))?;
                checkpoint["tree_sha"] = summary["run"]["preview_pipeline"]["tree_sha"]
                    .as_str()
                    .map(|tree| json!(tree))
                    .unwrap_or(checkpoint["tree_sha"].clone());
                checkpoint["expected_main_head"] =
                    summary["run"]["preview_pipeline"]["expected_main_head"].clone();
                ensure!(
                    valid_sha(text(&checkpoint, "tree_sha")?),
                    "automatic checkpoint lacks verified tree"
                );
                // Durable publisher provenance is checked separately from preview health.
                super::browser_v2::suite::pipeline_evidence(&summary, &checkpoint)?;
                let revised = self.has_stage("browser_feedback");
                if revised {
                    let first = self.receipt["browser_first_previews"][&self.project].clone();
                    if first["commit_sha"] == checkpoint["commit_sha"] {
                        again(started, wait, 2)?;
                        continue;
                    }
                    ensure!(
                        first["preview_id"] != checkpoint["preview_id"]
                            && first["artifact_digest"] != checkpoint["artifact_digest"]
                            && first["tree_sha"] != checkpoint["tree_sha"],
                        "feedback requires a distinct committed preview artifact"
                    );
                } else {
                    let baseline = &self.receipt["browser_bindings"][&self.project];
                    ensure!(
                        checkpoint["commit_sha"] != baseline["baseline_main_sha"]
                            && checkpoint["tree_sha"] != baseline["baseline_tree_sha"],
                        "initial preview must contain fresh committed work beyond current main"
                    );
                }
                self.verify_app(text(preview, "url")?, preview, revised)?;
                self.verify_browser_features(text(preview, "url")?, &checkpoint, revised)?;
                if !revised {
                    self.receipt["browser_first_previews"][&self.project] = checkpoint.clone();
                }
                return self.record(
                    if revised {
                        "browser_revised_preview"
                    } else {
                        "browser_initial_preview"
                    },
                    started,
                    checkpoint,
                );
            }
            again(started, wait, 2)?;
        }
    }

    fn observe_feedback(&mut self) -> Result<Value> {
        let started = Instant::now();
        ensure!(
            self.has_stage("browser_initial_preview"),
            "verify first preview before browser feedback"
        );
        let first = self.receipt["browser_first_previews"][&self.project].clone();
        let view = self.conversation()?;
        let operation = browser_operation(&view, "feedback", &first)?;
        let feedback_id = operation["request"]["feedback_id"]
            .as_str()
            .or(operation["result"]["feedback_id"].as_str())
            .ok_or_else(|| anyhow::anyhow!("browser feedback identity missing"))?;
        ensure!(
            view["run"]["feedback"]
                .as_array()
                .is_some_and(|items| items.iter().any(|f| f["feedback_id"] == feedback_id
                    && f["target_commit_sha"] == first["commit_sha"]
                    && f["delivery_state"] == "delivered")),
            "browser feedback is not delivered to the verified checkpoint"
        );
        self.receipt["browser_feedback"][&self.project] = json!({"feedback_id":feedback_id,"idempotency_key":operation["idempotency_key"],"target_commit_sha":first["commit_sha"]});
        self.record("browser_feedback", started, json!({"run_id":view["run"]["run_id"],"target_commit_sha":first["commit_sha"],"idempotency_key":operation["idempotency_key"]}))
    }

    fn observe_release(&mut self) -> Result<Value> {
        let started = Instant::now();
        ensure!(
            self.has_stage("browser_revised_preview"),
            "verify revised preview before browser release"
        );
        let identity = self.identity();
        let view = self.conversation()?;
        let (accepted, promotion) = browser_decisions(&view, &identity)?;
        let release = &promotion["result"];
        let run = &view["run"];
        ensure!(
            run["state"] == "released"
                && run["release_association"]["built_commit_sha"] == identity["commit_sha"]
                && run["released_digest"] == identity["artifact_digest"],
            "browser release has not completed authoritative Run association"
        );
        let endpoint = format!("http://127.0.0.1:{}", self.base + 20 + self.index() as u16);
        self.verify_app(&endpoint, &identity, true)?;
        self.verify_browser_features(&endpoint, &identity, true)?;
        self.verify_notes_preserved(&endpoint)?;
        self.receipt["browser_release"][&self.project] = json!({"accept_key":accepted["idempotency_key"],"promote_key":promotion["idempotency_key"]});
        let mut evidence = safe_identity(release)?;
        evidence["tree_sha"] = identity["tree_sha"].clone();
        evidence["run_id"] = identity["run_id"].clone();
        self.record("browser_released", started, evidence)
    }
}
#[cfg(test)]
#[path = "browser_v2_tests.rs"]
mod tests;
