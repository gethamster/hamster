use super::{
    core::Acceptance,
    flow::{FEEDBACK, FOUNDRY_FEEDBACK, Pending, again},
    gates::*,
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Instant;

fn decode_spec(value: &Value) -> Result<Value> {
    match value.as_str() {
        Some(s) => serde_json::from_str(s)
            .map_err(|_| anyhow::anyhow!("invalid workflow step specification")),
        None => Ok(value.clone()),
    }
}
fn followup(name: &str) -> bool {
    name.rsplit_once(".followup-")
        .is_some_and(|(prefix, hash)| {
            !prefix.is_empty()
                && hash.len() == 8
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}
fn readback(
    inspection: &Value,
    id: &str,
    prior: &[Value],
    foundry: bool,
) -> Result<(Option<Value>, Option<Value>, bool)> {
    let steps = inspection["steps"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("missing workflow steps"))?;
    let existing = steps.iter().find(|s| s["name"] == id).cloned();
    let native = steps
        .iter()
        .filter(|s| s["name"].as_str().is_some_and(followup) && !prior.contains(&s["name"]))
        .cloned()
        .collect::<Vec<_>>();
    ensure!(
        native.len() <= 1 && !(existing.is_some() && !native.is_empty()),
        "multiple feedback workers require reconciliation"
    );
    if foundry {
        ensure!(
            native.first().is_none_or(|s| s["name"]
                .as_str()
                .is_some_and(|name| name.starts_with("implement.followup-")
                    || name.starts_with("review.followup-"))),
            "unrelated native followup requires reconciliation"
        );
    }
    let notified = inspection["workers"]
        .as_array()
        .is_some_and(|workers| workers.iter().any(|w| w["status"] == "notified"));
    Ok((existing, native.first().cloned(), notified))
}
fn matches_spec(step: &Value, spec: &Value, keys: &[&str]) -> Result<()> {
    let observed = decode_spec(&step["spec"])?;
    ensure!(
        observed.is_object() && keys.iter().all(|key| observed[*key] == spec[*key]),
        "feedback revision identity belongs to another specification"
    );
    Ok(())
}
impl Acceptance {
    pub(super) fn continue_feedback(&mut self, wait: u64) -> Result<Value> {
        let started = Instant::now();
        let identity = self.identity();
        let run_id = text(&identity, "run_id")?;
        let branch = text(&identity, "branch_ref")?;
        let target = if self.scope == "local" {
            self.receipt["feedback_baselines"][&self.project]["target_commit_sha"].clone()
        } else {
            self.receipt["stages"]
                .as_array()
                .unwrap()
                .iter()
                .rev()
                .find(|s| s["stage"] == "feedback")
                .map(|s| s["target_commit_sha"].clone())
                .unwrap_or(Value::Null)
        };
        ensure!(
            target.as_str().is_some_and(valid_sha),
            "verified feedback commit required"
        );
        let target = target.as_str().unwrap();
        let run = self.run_state()?;
        let feedback_id = format!("{}-{}-feedback", self.key, self.project);
        let item = run["feedback"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["feedback_id"] == feedback_id));
        ensure!(
            run["run_id"] == run_id
                && run["branch_ref"] == branch
                && item.is_some_and(|item| item["target_commit_sha"] == target
                    && item["delivery_state"] == "delivered"),
            "feedback is not delivered on this exact Run branch and commit"
        );
        let prior = if self.scope == "local" {
            &self.receipt["feedback_baselines"][&self.project]["agent_steps"]
        } else {
            &self.receipt["feedback_prior_steps"]
        }
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("workflow baseline missing"))?
        .clone();
        let id = if self.scope == "local" {
            format!("feedback_{}",uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL,format!("https://horde.sh/installations/local/runs/{run_id}/feedback/{feedback_id}/{target}").as_bytes()).simple())
        } else {
            format!(
                "feedback-{}",
                &format!(
                    "{:x}",
                    Sha256::digest(format!("{feedback_id}\0{target}").as_bytes())
                )[..20]
            )
        };
        let foundry = self.scope == "foundry";
        let (inspection, mut existing) = loop {
            let inspected = self.bridge("inspect", json!({}))?;
            let (existing, native, notified) = readback(&inspected, &id, &prior, foundry)?;
            if let Some(native) = native {
                return self.revision_record(
                    started,
                    run_id,
                    branch,
                    target,
                    text(&native, "name")?,
                    "horde_wake",
                );
            }
            if existing.is_some() || !notified {
                break (inspected, existing);
            }
            again(started, wait, 2)?;
        };
        let summary = if foundry && existing.is_some() {
            json!({})
        } else {
            self.bridge("summary", json!({}))?
        };
        let review = summary["steps"]
            .as_array()
            .and_then(|steps| steps.iter().find(|s| s["name"] == "review"));
        ensure!(
            (foundry && existing.is_some())
                || ((summary["status"] == "succeeded"
                    || (!foundry && summary["status"] == "running"))
                    && summary["run"]["branch_ref"] == branch
                    && summary["run"]["head_commit_sha"] == target
                    && run["head_commit_sha"] == target
                    && review.is_some_and(|s| s["state"] == "succeeded")),
            "Run must complete review at feedback commit before revision"
        );
        let instruction = if foundry {
            FOUNDRY_FEEDBACK
        } else {
            FEEDBACK[self.index()]
        };
        let mut spec = if foundry {
            json!({"id":id,"kind":"agent","role":"worker","needs":["review"],"scope":["internal/signals/server.go","internal/signals/server_test.go"],"tools":["read_file","search","write_file","apply_patch","command"],"acceptance":["Go regression test covers status, service, and contract","Docker checks target passes","revision committed on the same Run branch"],"attempts":1})
        } else {
            let source = inspection["steps"]
                .as_array()
                .and_then(|steps| steps.iter().find(|s| s["name"] == "implement"))
                .ok_or_else(|| anyhow::anyhow!("original agent specification unavailable"))?;
            let mut spec = decode_spec(&source["spec"])?;
            ensure!(
                spec["kind"] == "agent" && spec["role"].is_string() && spec["scope"].is_array(),
                "invalid original agent specification"
            );
            spec.as_object_mut().unwrap().extend(json!({"id":id,"kind":"agent","needs":["review"],"when":null,"attempts":1,"acceptance":["cargo test --locked passes","revision committed on this same Run branch"],"output_types":{},"artifacts":[]}).as_object().unwrap().clone());
            spec
        };
        spec["instructions"] = json!(format!(
            "{instruction} The feedback targets exact commit {target}. Continue this existing Run branch; do not submit another Run or create a PR."
        ));
        if !foundry {
            let (latest, native, notified) =
                readback(&self.bridge("inspect", json!({}))?, &id, &prior, false)?;
            if let Some(native) = native {
                return self.revision_record(
                    started,
                    run_id,
                    branch,
                    target,
                    text(&native, "name")?,
                    "horde_wake",
                );
            }
            if notified && latest.is_none() {
                return Err(Pending.into());
            }
            existing = latest;
            if existing.is_none() && summary["status"] != "succeeded" {
                return Err(Pending.into());
            }
        }
        let keys = if foundry {
            spec.as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>()
        } else {
            vec!["id", "kind", "needs", "instructions", "scope", "role"]
        };
        if let Some(existing) = existing {
            matches_spec(&existing, &spec, &keys)?;
        } else {
            let submitted = self.bridge("add_steps", json!({"steps":[spec]}));
            let (observed, native, _) =
                readback(&self.bridge("inspect", json!({}))?, &id, &prior, foundry)?;
            ensure!(
                native.is_none(),
                "unexpected native revision during explicit scheduling"
            );
            if observed.is_none() {
                submitted?;
                anyhow::bail!("feedback revision was not recorded");
            }
            matches_spec(&observed.unwrap(), &spec, &keys)?;
        }
        self.revision_record(started, run_id, branch, target, &id, "explicit_step")
    }
    fn revision_record(
        &mut self,
        started: Instant,
        run: &str,
        branch: &str,
        target: &str,
        step: &str,
        source: &str,
    ) -> Result<Value> {
        self.record("feedback_revision_scheduled",started,json!({"run_id":run,"branch_ref":branch,"target_commit_sha":target,"revision_step_id":step,"revision_source":source}))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn revision_readback_rejects_duplicates_and_foreign_foundry_steps() {
        let one = json!({"steps":[{"name":"implement.followup-aabbccdd"}],"workers":[]});
        assert!(readback(&one, "explicit", &[], true).unwrap().1.is_some());
        let two = json!({"steps":[{"name":"explicit"},{"name":"implement.followup-aabbccdd"}],"workers":[]});
        assert!(readback(&two, "explicit", &[], true).is_err());
        let foreign = json!({"steps":[{"name":"other.followup-aabbccdd"}],"workers":[]});
        assert!(readback(&foreign, "explicit", &[], true).is_err());
    }
    #[test]
    fn revision_key_cannot_rebind_to_different_instructions() {
        let spec = json!({"id":"x","instructions":"expected"});
        assert!(matches_spec(&json!({"spec":spec}), &spec, &["id", "instructions"]).is_ok());
        assert!(
            matches_spec(
                &json!({"spec":{"id":"x","instructions":"unexpected"}}),
                &spec,
                &["id", "instructions"]
            )
            .is_err()
        );
    }
}
