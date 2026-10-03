//! Authenticated human owner adapter. No synthetic invocation or grant bypass.
use super::{
    admission::{DecisionOwner, DispatchResult, authoritative_denial},
    contracts::*,
    store::StoredChallenge,
};
use crate::{
    AppState,
    agent_access::Grant,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use chrono::{Duration, Utc};
use serde_json::{Value, json};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

pub(crate) struct WorkspaceDecisionOwner;
fn action(request: &ExternalDecisionRequest) -> (&'static str, &'static str, Value) {
    let serialized = serde_json::to_value(&request.proposal).expect("typed action serialization");
    match request.proposal {
        ProposedAction::Review(_) => ("review", "read", serialized["payload"].clone()),
        ProposedAction::Accept(_) => ("accept", "approve", serialized["payload"].clone()),
        ProposedAction::Release(_) => ("release", "release", serialized["payload"].clone()),
    }
}
async fn lock_scope(tx: &mut Transaction<'_, Postgres>, org: Uuid, thread: Uuid) -> AppResult<i64> {
    let revision =
        sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1 FOR UPDATE")
            .bind(org)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(AppError::Forbidden)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("foundry-run-command:{thread}"))
        .execute(&mut **tx)
        .await?;
    // Retain explicit admission revision evidence under the same transaction.
    sqlx::query("SELECT id FROM organizations WHERE id=$1 AND auth_revision=$2 FOR SHARE")
        .bind(org)
        .bind(revision)
        .fetch_one(&mut **tx)
        .await?;
    Ok(revision)
}
async fn check_grant(
    tx: &mut Transaction<'_, Postgres>,
    grant: Uuid,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
) -> AppResult<()> {
    let live:Option<Uuid>=sqlx::query_scalar("SELECT id FROM agent_connections WHERE id=$1 AND org_id=$2 AND project_id=$3 AND actor_id=$4 AND revoked_at IS NULL AND expires_at>clock_timestamp() FOR SHARE").bind(grant).bind(org).bind(project).bind(actor).fetch_optional(&mut **tx).await?;
    if live.is_none() {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
async fn source_ids(
    tx: &mut Transaction<'_, Postgres>,
    request: &ExternalDecisionRequest,
) -> AppResult<Vec<Uuid>> {
    let mut ids = vec![request.thread_id];
    if let ProposedAction::Review(payload) = &request.proposal {
        ids.push(payload.artifact_id);
    } else {
        let evidence: Value =
            sqlx::query_scalar("SELECT evidence FROM backend_runs WHERE thread_id=$1 FOR SHARE")
                .bind(request.thread_id)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(AppError::NotFound)?;
        ids.extend(crate::integrations::source_resource_ids(&evidence)?);
        if evidence["artifactVersions"]
            .as_array()
            .is_none_or(|versions| versions.is_empty())
        {
            return Err(AppError::Conflict(
                "Run input versions are unavailable.".into(),
            ));
        }
    }
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}
async fn check_sources(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    project: Uuid,
    request: &ExternalDecisionRequest,
    requester: Uuid,
    ids: &[Uuid],
) -> AppResult<Vec<SourceVersion>> {
    let mut result = Vec::new();
    for id in ids {
        let version: i64 = sqlx::query_scalar(
            "SELECT version FROM resources WHERE id=$1 AND org_id=$2 AND project_id=$3 FOR UPDATE",
        )
        .bind(id)
        .bind(org)
        .bind(project)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(AppError::Forbidden)?;
        for actor in [requester, request.respondent_id] {
            state
                .authz
                .check_in_tx(&mut **tx, actor, org, *id, "read")
                .await?;
        }
        state
            .authz
            .ensure_audience_subset_in_tx(&mut **tx, org, *id, request.thread_id)
            .await?;
        result.push(SourceVersion {
            resource_id: *id,
            version,
        });
    }
    let thread = result
        .iter()
        .find(|source| source.resource_id == request.thread_id)
        .ok_or(AppError::Forbidden)?;
    if thread.version != request.expected_version {
        return Err(AppError::Conflict(
            "The proposed thread version changed.".into(),
        ));
    }
    Ok(result)
}
async fn review_evidence(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    requester: Uuid,
    request: &ExternalDecisionRequest,
    payload: &ReviewPayload,
) -> AppResult<Value> {
    for actor in [requester, request.respondent_id] {
        state
            .authz
            .check_in_tx(&mut **tx, actor, org, payload.artifact_id, "approve")
            .await?;
    }
    let row=sqlx::query("SELECT v.id,v.status,r.version,cp.body,cp.sequence,d.sequence AS current_sequence,r.data->>'title' AS title FROM workspace_artifacts a JOIN resources r ON r.id=a.document_id AND r.org_id=$4 JOIN workspace_reviews v ON v.thread_id=a.thread_id AND v.document_id=a.document_id AND v.document_version=r.version AND v.reviewer_id=$3 AND v.status<>'cancelled' JOIN document_checkpoints cp ON cp.id=v.checkpoint_id AND cp.document_id=a.document_id JOIN documents d ON d.document_id=a.document_id WHERE a.thread_id=$1 AND a.document_id=$2 ORDER BY v.created_at DESC LIMIT 1 FOR UPDATE OF v").bind(request.thread_id).bind(payload.artifact_id).bind(request.respondent_id).bind(org).fetch_optional(&mut **tx).await?.ok_or_else(||AppError::Conflict("No current review is assigned to this respondent.".into()))?;
    if row.get::<i64, _>("version") != payload.version {
        return Err(AppError::Conflict(
            "The review artifact version changed.".into(),
        ));
    }
    if row.get::<i64, _>("sequence") != row.get::<i64, _>("current_sequence") {
        return Err(AppError::Conflict(
            "The assigned review checkpoint changed.".into(),
        ));
    }
    let body: String = row.try_get("body")?;
    let title: String = row.try_get("title")?;
    Ok(
        json!({"reviewId":row.get::<Uuid,_>("id"),"artifactId":payload.artifact_id,"version":payload.version,"reviewStatus":row.get::<String,_>("status"),"document":{"id":payload.artifact_id,"title":title,"version":payload.version,"body":body}}),
    )
}
fn validate_run_versions(evidence: &Value, sources: &[SourceVersion]) -> AppResult<()> {
    for key in ["artifactVersions"] {
        if let Some(versions) = evidence["runInputs"][key].as_array() {
            for version in versions {
                let id = version["documentId"]
                    .as_str()
                    .and_then(|s| s.parse::<Uuid>().ok())
                    .ok_or(AppError::Forbidden)?;
                if !sources.iter().any(|source| {
                    source.resource_id == id && Some(source.version) == version["version"].as_i64()
                }) {
                    return Err(AppError::Conflict("Run artifact versions changed.".into()));
                }
            }
        }
    }
    Ok(())
}
async fn capture_current(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    project: Uuid,
    requester: Uuid,
    request: &ExternalDecisionRequest,
) -> AppResult<(Vec<SourceVersion>, Value)> {
    let scoped:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resources WHERE id=$1 AND org_id=$2 AND project_id=$3 AND kind='thread')").bind(request.thread_id).bind(org).bind(project).fetch_one(&mut **tx).await?;
    if !scoped {
        return Err(AppError::Forbidden);
    }
    let (action, permission, payload) = action(request);
    for actor in [requester, request.respondent_id] {
        state
            .authz
            .check_in_tx(&mut **tx, actor, org, request.thread_id, permission)
            .await?;
    }
    let ids = source_ids(tx, request).await?;
    let versions = check_sources(state, tx, org, project, request, requester, &ids).await?;
    let evidence = if let ProposedAction::Review(payload) = &request.proposal {
        review_evidence(state, tx, org, requester, request, payload).await?
    } else {
        crate::integrations::delivery::capture_decision_evidence(
            state,
            &mut **tx,
            request.respondent_id,
            request.thread_id,
            action,
            &payload,
        )
        .await?
    };
    validate_run_versions(&evidence, &versions)?;
    Ok((versions, evidence))
}
#[async_trait::async_trait]
impl DecisionOwner for WorkspaceDecisionOwner {
    async fn capture(
        &self,
        state: &AppState,
        tx: &mut Transaction<'_, Postgres>,
        grant: &Grant,
        request: &ExternalDecisionRequest,
    ) -> AppResult<AdmissionWitness> {
        request
            .validate()
            .map_err(|message| AppError::Invalid(message.into()))?;
        let revision = lock_scope(tx, grant.org_id, request.thread_id).await?;
        check_grant(tx, grant.id, grant.org_id, grant.project_id, grant.actor_id).await?;
        let (source_versions, canonical_evidence) = capture_current(
            state,
            tx,
            grant.org_id,
            grant.project_id,
            grant.actor_id,
            request,
        )
        .await?;
        Ok(AdmissionWitness {
            origin_grant: grant.id,
            auth_revision: revision,
            source_versions,
            canonical_evidence,
            expires_at: Utc::now() + Duration::seconds(request.expires_in_seconds.into()),
        })
    }
    async fn recover_receipt(
        &self,
        state: &AppState,
        tx: &mut Transaction<'_, Postgres>,
        challenge: &StoredChallenge,
        human: CurrentUser,
    ) -> AppResult<Option<Value>> {
        if human.user_id != challenge.request.respondent_id {
            return Err(AppError::Forbidden);
        }
        self.validate_visibility(state, tx, challenge, human.user_id)
            .await?;
        let Some(operation) = challenge.owning_operation_id.as_deref() else {
            return Ok(None);
        };
        let (action, _, payload) = action(&challenge.request);
        if let Some(receipt) =
            owner_receipt(tx, challenge, human.user_id, operation, action, &payload).await?
        {
            return Ok(Some(receipt));
        }
        if action == "accept"
            && crate::integrations::delivery::committed_decision_acceptance(
                &mut **tx,
                challenge.request.thread_id,
                human.user_id,
                operation,
                &payload,
            )
            .await?
            .is_some()
        {
            return Err(AppError::Unavailable(
                "Committed acceptance completion is still being reconciled.".into(),
            ));
        }
        if action == "release" {
            return crate::integrations::delivery::recover_decision_release(
                state,
                human.user_id,
                challenge.request.thread_id,
                operation,
                &challenge.witness.canonical_evidence,
            )
            .await;
        }
        Ok(None)
    }
    async fn validate_visibility(
        &self,
        state: &AppState,
        tx: &mut Transaction<'_, Postgres>,
        challenge: &StoredChallenge,
        actor: Uuid,
    ) -> AppResult<()> {
        for source in &challenge.witness.source_versions {
            let scoped:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resources WHERE id=$1 AND org_id=$2 AND project_id=$3)").bind(source.resource_id).bind(challenge.org_id).bind(challenge.project_id).fetch_one(&mut **tx).await?;
            if !scoped {
                return Err(AppError::Forbidden);
            }
            state
                .authz
                .check_in_tx(
                    &mut **tx,
                    actor,
                    challenge.org_id,
                    source.resource_id,
                    "read",
                )
                .await?;
        }
        Ok(())
    }
    async fn validate(
        &self,
        state: &AppState,
        tx: &mut Transaction<'_, Postgres>,
        challenge: &StoredChallenge,
        human: CurrentUser,
    ) -> AppResult<()> {
        if human.user_id != challenge.request.respondent_id {
            return Err(AppError::Forbidden);
        }
        let revision = lock_scope(tx, challenge.org_id, challenge.request.thread_id).await?;
        if revision != challenge.witness.auth_revision || challenge.witness.expires_at <= Utc::now()
        {
            return Err(AppError::Conflict(
                "Decision authority changed or expired.".into(),
            ));
        }
        check_grant(
            tx,
            challenge.witness.origin_grant,
            challenge.org_id,
            challenge.project_id,
            challenge.requester_id,
        )
        .await?;
        let (sources, evidence) = capture_current(
            state,
            tx,
            challenge.org_id,
            challenge.project_id,
            challenge.requester_id,
            &challenge.request,
        )
        .await?;
        if sources != challenge.witness.source_versions
            || evidence != challenge.witness.canonical_evidence
        {
            return Err(AppError::Conflict(
                "Decision source evidence changed.".into(),
            ));
        }
        Ok(())
    }
    async fn dispatch(
        &self,
        state: &AppState,
        challenge: &StoredChallenge,
        human: CurrentUser,
    ) -> DispatchResult {
        match self.dispatch_inner(state, challenge, human).await {
            Ok(value) => DispatchResult::Completed(value),
            Err((error, uncertain)) => {
                if uncertain {
                    DispatchResult::Reconciling(error)
                } else {
                    DispatchResult::Rejected(error)
                }
            }
        }
    }
}
impl WorkspaceDecisionOwner {
    async fn complete_acceptance(
        &self,
        state: &AppState,
        challenge: &StoredChallenge,
        human: CurrentUser,
        operation: &str,
        receipt: Value,
    ) -> Result<Value, (AppError, bool)> {
        let guard = DecisionCompletionGuard {
            owner: self,
            challenge,
            human,
        };
        let receipt = crate::integrations::delivery::complete_decision_acceptance(
            state,
            human.user_id,
            challenge.request.thread_id,
            operation,
            receipt,
            &guard,
        )
        .await
        .map_err(|e| (e, true))?;
        crate::integrations::operations::finish(
            state,
            challenge.org_id,
            human.user_id,
            operation,
            &Ok(receipt.clone()),
        )
        .await
        .map_err(|e| (e, true))?;
        Ok(receipt)
    }
    async fn dispatch_inner(
        &self,
        state: &AppState,
        challenge: &StoredChallenge,
        human: CurrentUser,
    ) -> Result<Value, (AppError, bool)> {
        if human.user_id != challenge.request.respondent_id {
            return Err((AppError::Forbidden, false));
        }
        let operation = challenge
            .owning_operation_id
            .as_deref()
            .ok_or((AppError::Forbidden, false))?;
        let mut tx = state
            .pool
            .begin()
            .await
            .map_err(|e| (AppError::from(e), true))?;
        lock_scope(&mut tx, challenge.org_id, challenge.request.thread_id)
            .await
            .map_err(disposition)?;
        let (action, _, payload) = action(&challenge.request);
        let cached = owner_receipt(
            &mut tx,
            challenge,
            human.user_id,
            operation,
            action,
            &payload,
        )
        .await
        .map_err(|error| (error, true))?;
        let committed = if action == "accept" {
            crate::integrations::delivery::committed_decision_acceptance(
                &mut tx,
                challenge.request.thread_id,
                human.user_id,
                operation,
                &payload,
            )
            .await
            .map_err(|error| (error, true))?
        } else {
            None
        };
        let known_effect = cached.is_some() || committed.is_some();
        self.validate_visibility(state, &mut tx, challenge, human.user_id)
            .await
            .map_err(|error| {
                if known_effect {
                    (error, true)
                } else {
                    disposition(error)
                }
            })?;
        if let Some(receipt) = cached {
            tx.commit()
                .await
                .map_err(|error| (AppError::from(error), true))?;
            return Ok(receipt);
        }
        if let Some(receipt) = committed {
            tx.commit()
                .await
                .map_err(|error| (AppError::from(error), true))?;
            return self
                .complete_acceptance(state, challenge, human, operation, receipt)
                .await;
        }
        if action == "release" {
            if let Some(receipt) = crate::integrations::delivery::recover_decision_release(
                state,
                human.user_id,
                challenge.request.thread_id,
                operation,
                &challenge.witness.canonical_evidence,
            )
            .await
            .map_err(|error| (error, true))?
            {
                tx.commit()
                    .await
                    .map_err(|error| (AppError::from(error), true))?;
                crate::integrations::operations::finish(
                    state,
                    challenge.org_id,
                    human.user_id,
                    operation,
                    &Ok(receipt.clone()),
                )
                .await
                .map_err(|error| (error, true))?;
                return Ok(receipt);
            }
        }
        if action != "review" {
            tx.commit().await.map_err(|e| (AppError::from(e), true))?;
            if let Some(receipt) = crate::integrations::operations::begin(
                state,
                challenge.org_id,
                challenge.request.thread_id,
                human.user_id,
                operation,
                action,
                &payload,
            )
            .await
            .map_err(|e| (e, true))?
            {
                return Ok(receipt);
            }
            tx = state
                .pool
                .begin()
                .await
                .map_err(|e| (AppError::from(e), true))?;
            lock_scope(&mut tx, challenge.org_id, challenge.request.thread_id)
                .await
                .map_err(disposition)?;
        }
        self.validate(state, &mut tx, challenge, human)
            .await
            .map_err(disposition)?;
        if action == "review" {
            let receipt = crate::workspace::commands::review_in_transaction(
                state,
                &mut tx,
                human,
                challenge.org_id,
                challenge.request.thread_id,
                challenge.request.expected_version,
                operation,
                &payload,
            )
            .await
            .map_err(disposition)?;
            tx.commit().await.map_err(|e| (AppError::from(e), true))?;
            return Ok(receipt);
        }
        let result = crate::integrations::delivery::dispatch_reserved_protected_in_connection(
            state,
            human.user_id,
            challenge.request.thread_id,
            action,
            &payload,
            operation,
            &mut tx,
        )
        .await;
        let receipt = match result {
            Ok(value) => value,
            Err(error) => return Err((error, true)),
        };
        tx.commit().await.map_err(|e| (AppError::from(e), true))?;
        if action == "accept" {
            return self
                .complete_acceptance(state, challenge, human, operation, receipt)
                .await;
        }
        crate::integrations::operations::finish(
            state,
            challenge.org_id,
            human.user_id,
            operation,
            &Ok(receipt.clone()),
        )
        .await
        .map_err(|e| (e, true))?;
        Ok(receipt)
    }
}
async fn owner_receipt(
    tx: &mut Transaction<'_, Postgres>,
    challenge: &StoredChallenge,
    actor: Uuid,
    operation: &str,
    action: &str,
    payload: &Value,
) -> AppResult<Option<Value>> {
    if action == "review" {
        let row=sqlx::query("SELECT kind,request,result FROM commands WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3").bind(challenge.org_id).bind(actor).bind(operation).fetch_optional(&mut **tx).await?;
        if let Some(row) = row {
            let expected = json!({"threadId":challenge.request.thread_id,"action":"review","payload":payload,"expectedVersion":challenge.request.expected_version});
            if row.get::<String, _>("kind") != "review"
                || row.get::<Value, _>("request") != expected
            {
                return Err(AppError::Conflict(
                    "The owning operation identity changed.".into(),
                ));
            }
            return Ok(row.get("result"));
        }
        return Ok(None);
    }
    let row=sqlx::query("SELECT resource_id,action,request,state,result FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3").bind(challenge.org_id).bind(actor).bind(operation).fetch_optional(&mut **tx).await?;
    if let Some(row) = row {
        if row.get::<Uuid, _>("resource_id") != challenge.request.thread_id
            || row.get::<String, _>("action") != action
            || row.get::<Value, _>("request") != *payload
        {
            return Err(AppError::Conflict(
                "The owning operation identity changed.".into(),
            ));
        }
        if row.get::<String, _>("state") == "complete" {
            return Ok(row.get("result"));
        }
    }
    Ok(None)
}

struct DecisionCompletionGuard<'a> {
    owner: &'a WorkspaceDecisionOwner,
    challenge: &'a StoredChallenge,
    human: CurrentUser,
}
#[async_trait::async_trait]
impl crate::integrations::delivery::AcceptanceCompletionGuard for DecisionCompletionGuard<'_> {
    async fn validate(
        &self,
        state: &AppState,
        tx: &mut Transaction<'_, Postgres>,
    ) -> AppResult<()> {
        self.owner
            .validate(state, tx, self.challenge, self.human)
            .await
    }
}

fn disposition(error: AppError) -> (AppError, bool) {
    let uncertain = !authoritative_denial(&error);
    (error, uncertain)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transient_errors_never_reject_admitted_work() {
        for error in [
            AppError::Database(sqlx::Error::PoolClosed),
            AppError::Unavailable("lost receipt".into()),
            AppError::Internal(anyhow::anyhow!("read failed")),
        ] {
            assert!(disposition(error).1);
        }
        for error in [
            AppError::Forbidden,
            AppError::Conflict("changed source".into()),
        ] {
            assert!(!disposition(error).1);
        }
    }
}
