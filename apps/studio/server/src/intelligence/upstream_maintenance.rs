//! Repository upkeep carries frozen authority into Delivery; model input cannot grant it.
use crate::error::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;
mod admission;
mod authority;
mod sources;
pub(crate) mod supervisor;
pub(crate) use admission::for_command;
pub(crate) use authority::router;

// Maintenance workers are metered separately from the bounded supervisor invocation.
const MAX_WORKER_MODEL_CALLS: u32 = 200;
const MAX_WORKER_INPUT_BYTES: u64 = 8 * 1024 * 1024;
const MAX_WORKER_OUTPUT_BYTES: u64 = 1024 * 1024;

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
            || !(1..=MAX_WORKER_MODEL_CALLS).contains(&self.budget.max_model_calls)
            || !(1024..=MAX_WORKER_INPUT_BYTES).contains(&self.budget.max_input_bytes)
            || !(1024..=MAX_WORKER_OUTPUT_BYTES).contains(&self.budget.max_output_bytes)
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
    fn accepts_scoped_aggregate_worker_budget_through_argument_validation() {
        for (max_model_calls, max_input_bytes, max_output_bytes) in
            [(1, 1024, 1024), (200, 8_388_608, 1_048_576)]
        {
            let original = approved();
            let policy = ApprovedMaintenance {
                budget: WorkerBudget {
                    max_model_calls,
                    max_input_bytes,
                    max_output_bytes,
                    ..original.budget.clone()
                },
                ..original
            };
            validate_arguments("agent.invoke", &json!({"upstreamMaintenance":policy})).unwrap();
        }
    }

    #[test]
    fn rejects_aggregate_worker_budget_overruns_and_missing_minimums() {
        for (max_model_calls, max_input_bytes, max_output_bytes) in [
            (0, 1024, 1024),
            (201, 1024, 1024),
            (1, 0, 1024),
            (1, 1023, 1024),
            (1, 8_388_609, 1024),
            (1, u64::MAX, 1024),
            (1, 1024, 0),
            (1, 1024, 1023),
            (1, 1024, 1_048_577),
            (1, 1024, u64::MAX),
        ] {
            let original = approved();
            let policy = ApprovedMaintenance {
                budget: WorkerBudget {
                    max_model_calls,
                    max_input_bytes,
                    max_output_bytes,
                    ..original.budget.clone()
                },
                ..original
            };
            assert!(
                validate_arguments("agent.invoke", &json!({"upstreamMaintenance":policy})).is_err()
            );
        }
    }

    #[test]
    fn rejects_malformed_or_overflowing_worker_budget_authority() {
        for reference in ["".to_string(), "../other-grant".into(), "a".repeat(129)] {
            let original = approved();
            let policy = ApprovedMaintenance {
                budget: WorkerBudget {
                    reference,
                    ..original.budget.clone()
                },
                ..original
            };
            assert!(policy.validate().is_err());
        }
        for max_model_calls in [json!(-1), json!(u64::MAX), json!(1.5)] {
            let original = approved();
            let marker = json!({
                "policyId":original.policy_id, "policyRevision":original.policy_revision,
                "upstreamRepositories":original.upstream_repositories,
                "budget":{"reference":original.budget.reference,
                    "max_model_calls":max_model_calls,
                    "max_input_bytes":1024, "max_output_bytes":1024}
            });
            assert!(
                validate_arguments("agent.invoke", &json!({"upstreamMaintenance":marker})).is_err()
            );
        }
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
