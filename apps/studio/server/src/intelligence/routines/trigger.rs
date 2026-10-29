//! A human selects the event kind; owning services freeze its work and effect ceiling.
use super::*;
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "kind", deny_unknown_fields)]
#[expect(
    clippy::large_enum_variant,
    reason = "short-lived wire value; boxing adds churn, not savings"
)]
pub(crate) enum Trigger {
    #[serde(rename = "calendar")]
    Calendar,
    #[serde(rename = "signals.finding.created.v1")]
    Signals {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binding: Option<SignalBinding>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actions: Option<Vec<String>>,
    },
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SignalBinding {
    pub org_id: Uuid,
    pub target_id: Uuid,
    pub target_version: i64,
    pub project_id: Uuid,
    pub tenant_id: String,
    pub backend_project_id: String,
    pub run_id: String,
    pub branch_ref: String,
    pub accepted_validation_id: String,
    pub accepted_commit: String,
    pub validated_tree_sha: String,
    pub preview_id: String,
    pub artifact_digest: String,
    pub release_key: String,
    pub artifact_versions: Value,
    pub start_cursor: Option<Uuid>,
    pub policy_revision: i64,
    pub audience: Vec<Uuid>,
}
impl Trigger {
    pub(crate) fn requested(&self) -> AppResult<()> {
        match self {
            Self::Signals {
                binding: None,
                actions: None,
            } => Ok(()),
            _ => Err(AppError::Invalid(
                "Select only the Signals finding trigger; System determines its scope.".into(),
            )),
        }
    }
    pub(crate) fn binding(&self) -> AppResult<&SignalBinding> {
        match self {
            Self::Signals {
                binding: Some(binding),
                actions: Some(actions),
            } if actions.iter().all(|a| a == "feedback") && actions.len() <= 1 => Ok(binding),
            _ => Err(AppError::Forbidden),
        }
    }
    pub(crate) fn requested_value(&self) -> Value {
        json!({"kind":"signals.finding.created.v1"})
    }
    pub(crate) fn frozen(value: Value, read_only: bool) -> AppResult<Self> {
        let binding: SignalBinding = serde_json::from_value(value).map_err(|_| {
            AppError::Unavailable("Signals returned an invalid routine binding.".into())
        })?;
        if binding.target_version < 1
            || binding.policy_revision < 1
            || binding.audience.is_empty()
            || binding
                .artifact_versions
                .as_array()
                .is_none_or(Vec::is_empty)
            || [
                &binding.tenant_id,
                &binding.backend_project_id,
                &binding.run_id,
                &binding.branch_ref,
                &binding.accepted_validation_id,
                &binding.accepted_commit,
                &binding.validated_tree_sha,
                &binding.preview_id,
                &binding.artifact_digest,
                &binding.release_key,
            ]
            .iter()
            .any(|s| s.is_empty() || s.len() > 500)
        {
            return Err(AppError::Forbidden);
        }
        Ok(Self::Signals {
            binding: Some(binding),
            actions: Some(if read_only {
                vec![]
            } else {
                vec!["feedback".into()]
            }),
        })
    }
    pub(crate) fn validate(
        &self,
        ctx: &ExecutionContext,
        target: Uuid,
        arguments: &Value,
    ) -> AppResult<()> {
        let binding = self.binding()?;
        let expected = if crate::intelligence::read_only::validate("agent.invoke", arguments)? {
            vec![]
        } else {
            vec!["feedback".to_string()]
        };
        if binding.org_id != ctx.organization_id
            || binding.target_id != target
            || binding.project_id != ctx.project_id.ok_or(AppError::Forbidden)?
            || binding.policy_revision != ctx.policy_revision
            || binding.audience != ctx.audience
            || !matches!(self,Self::Signals {actions:Some(a),..} if *a==expected)
        {
            return Err(AppError::Forbidden);
        }
        Ok(())
    }
}
