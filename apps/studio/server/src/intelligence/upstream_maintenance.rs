//! Repository upkeep carries frozen authority into Delivery; model input cannot grant it.
use crate::error::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;
mod admission;
mod authority;
mod sources;
pub(crate) use admission::for_command;
pub(crate) use authority::router;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkerBudget {
    pub reference: String,
    pub max_model_calls: u32,
    pub max_input_bytes: u64,
    pub max_output_bytes: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ApprovedMaintenance {
    pub policy_id: String,
    pub policy_revision: u64,
    pub upstream_repositories: Vec<String>,
    pub budget: WorkerBudget,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pub schema_version: u32,
    pub policy_id: String,
    pub policy_revision: u64,
    pub automation_grant_id: Uuid,
    pub routine_id: Uuid,
    pub occurrence_id: String,
    pub invocation_id: Uuid,
    pub expires_at: i64,
    pub collected_until: i64,
    pub upstreams: BTreeMap<String, String>,
    pub budget: WorkerBudget,
}

impl ApprovedMaintenance {
    fn validate(&self) -> AppResult<()> {
        let identifier = |s: &str| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        };
        let exact_sources = ["vercel/ai", "vercel/chat", "vercel/eve"];
        if !identifier(&self.policy_id)
            || self.policy_revision == 0
            || self.upstream_repositories.len() != exact_sources.len()
            || !exact_sources.iter().all(|repo| {
                self.upstream_repositories
                    .iter()
                    .filter(|source| source.as_str() == *repo)
                    .count()
                    == 1
            })
            || !identifier(&self.budget.reference)
            || !(1..=100).contains(&self.budget.max_model_calls)
            || !(1024..=1048576).contains(&self.budget.max_input_bytes)
            || !(1024..=1048576).contains(&self.budget.max_output_bytes)
        {
            return Err(AppError::Invalid(
                "Provide the three approved upstream repositories and a worker budget.".into(),
            ));
        }
        Ok(())
    }
}

pub(crate) fn validate_arguments(action: &str, arguments: &serde_json::Value) -> AppResult<()> {
    if let Some(value) = arguments.get("upstreamMaintenance") {
        let approved: ApprovedMaintenance =
            serde_json::from_value(value.clone()).map_err(|_| {
                AppError::Invalid(
                    "Provide a complete upstream maintenance policy reference.".into(),
                )
            })?;
        if action != "agent.invoke" || arguments["readOnly"] == true {
            return Err(AppError::Invalid(
                "Upstream maintenance requires an authorized agent invocation.".into(),
            ));
        }
        approved.validate()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn approved() -> ApprovedMaintenance {
        serde_json::from_value(json!({
            "policyId":"adam-upstream", "policyRevision":1,
            "upstreamRepositories":["vercel/ai","vercel/chat","vercel/eve"],
            "budget":{"reference":"approved-worker-budget-v1", "max_model_calls":20,
                "max_input_bytes":262144, "max_output_bytes":65536}
        }))
        .unwrap()
    }

    #[test]
    fn accepts_exact_frozen_sources_and_explicit_worker_budget() {
        approved().validate().unwrap();
    }

    #[test]
    fn rejects_scope_expansion_and_missing_sources() {
        let original = approved();
        for upstream_repositories in [
            original
                .upstream_repositories
                .iter()
                .filter(|repo| repo.as_str() != "vercel/eve")
                .cloned()
                .collect(),
            original
                .upstream_repositories
                .iter()
                .cloned()
                .chain(["attacker/ai".into()])
                .collect(),
        ] {
            assert!(
                ApprovedMaintenance {
                    upstream_repositories,
                    ..original.clone()
                }
                .validate()
                .is_err()
            );
        }
    }

    #[test]
    fn rejects_moving_refs_unbounded_worker_budgets_and_unknown_authority() {
        let original = approved();
        let moving = vec![
            "vercel/ai".into(),
            "vercel/chat".into(),
            "vercel/chat".into(),
        ];
        assert!(
            ApprovedMaintenance {
                upstream_repositories: moving,
                ..original.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            ApprovedMaintenance {
                budget: WorkerBudget {
                    max_model_calls: 0,
                    ..original.budget.clone()
                },
                ..original.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            serde_json::from_value::<ApprovedMaintenance>(json!({
            "policyId":"adam-upstream", "policyRevision":1, "upstreamRepositories":[],
                "budget":original.budget, "allowRelease":true
            }))
            .is_err()
        );
    }
}
