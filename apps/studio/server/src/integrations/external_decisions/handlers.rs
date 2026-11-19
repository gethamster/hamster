//! Service functions are unmounted; browser transport must use CurrentUser's extractor.
use super::{admission::DecisionOwner, contracts::*, dispatch, store, view};
use crate::{
    AppState,
    agent_access::{self, Grant},
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

async fn member(conn: &mut PgConnection, org: Uuid, user: Uuid) -> AppResult<()> {
    let active: Option<bool> = sqlx::query_scalar(
        "SELECT active FROM memberships WHERE org_id=$1 AND user_id=$2 FOR SHARE",
    )
    .bind(org)
    .bind(user)
    .fetch_optional(conn)
    .await?;
    if active != Some(true) {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
fn projection(state: &AppState, row: &store::StoredChallenge, eligible: bool) -> Value {
    view::public_view(
        row.id,
        row.org_id,
        row.project_id,
        row.requester_id,
        &row.request,
        &row.witness,
        row.state,
        row.receipt.as_ref(),
        &state.config.public_origin,
        eligible,
    )
}
/// Called only by the authenticated private external adapter while it holds the
/// current grant's operation guard and uses a within_project scoped AppState.
pub(crate) async fn request(
    state: &AppState,
    grant: &Grant,
    request: ExternalDecisionRequest,
    owner: &dyn DecisionOwner,
) -> AppResult<Value> {
    request
        .validate()
        .map_err(|e| AppError::Invalid(e.into()))?;
    super::super::operations::validate_operation(&request.operation_id)?;
    let current = agent_access::active_grant(state, grant.id, grant.project_id).await?;
    if (current.org_id, current.project_id, current.actor_id)
        != (grant.org_id, grant.project_id, grant.actor_id)
    {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.pool.begin().await?;
    store::run_lock(&mut tx, grant.org_id, request.thread_id).await?;
    state
        .authz
        .check_in_tx(
            &mut tx,
            grant.actor_id,
            grant.org_id,
            request.thread_id,
            "read",
        )
        .await?;
    let identity =
        SubmissionIdentity::new(grant.org_id, grant.project_id, grant.actor_id, &request);
    // Serialize stable submission identities across replacement grants before any recapture.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!(
            "external-decision:{}:{}:{}:{}",
            identity.org_id,
            identity.project_id,
            identity.requester_actor_id,
            identity.creation_operation_id
        ))
        .execute(&mut *tx)
        .await?;
    if let Some(row) = store::find_submission(&mut tx, &identity).await? {
        store::same_request(&row, &request)?;
        owner
            .validate_visibility(state, &mut tx, &row, grant.actor_id)
            .await?;
        store::expire(&mut tx, row.id).await?;
        let row = store::load(&mut tx, row.id).await?;
        tx.commit().await?;
        return Ok(projection(state, &row, false));
    }
    member(&mut tx, grant.org_id, request.respondent_id).await?;
    let binding: bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resources WHERE id=$1 AND org_id=$2 AND project_id=$3 AND kind='thread')").bind(request.thread_id).bind(grant.org_id).bind(grant.project_id).fetch_one(&mut *tx).await?;
    if !binding {
        return Err(AppError::Forbidden);
    }
    let witness = owner.capture(state, &mut tx, grant, &request).await?;
    if witness.origin_grant != grant.id {
        return Err(AppError::Forbidden);
    }
    let row = store::insert(&mut tx, &identity, &request, &witness).await?;
    tx.commit().await?;
    Ok(projection(state, &row, false))
}
/// Browser read is member scoped; external reads should call get_external.
pub(crate) async fn get(
    state: &AppState,
    human: CurrentUser,
    id: Uuid,
    owner: &dyn DecisionOwner,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    let preview = store::peek(&mut tx, id).await?;
    store::run_lock(&mut tx, preview.org_id, preview.request.thread_id).await?;
    let row = store::load(&mut tx, id).await?;
    owner
        .validate_visibility(state, &mut tx, &row, human.user_id)
        .await?;
    member(&mut tx, row.org_id, human.user_id).await?;
    state
        .authz
        .check_in_tx(
            &mut tx,
            human.user_id,
            row.org_id,
            row.request.thread_id,
            "read",
        )
        .await?;
    store::expire(&mut tx, id).await?;
    let row = store::load(&mut tx, id).await?;
    let eligible =
        if row.request.respondent_id == human.user_id && row.state == ChallengeState::Pending {
            match owner.validate(state, &mut tx, &row, human).await {
                Ok(()) => true,
                Err(
                    AppError::Forbidden
                    | AppError::Unauthorized
                    | AppError::Conflict(_)
                    | AppError::NotFound,
                ) => false,
                Err(error) => return Err(error),
            }
        } else {
            false
        };
    tx.commit().await?;
    let mut value = projection(state, &row, eligible);
    if row.request.respondent_id == human.user_id {
        value["canResume"] = serde_json::json!(
            matches!(
                row.state,
                ChallengeState::Approved | ChallengeState::Admitted
            ) && row.response_operation_id.is_some()
        );
        value["responseOperationId"] = serde_json::json!(row.response_operation_id);
        value["humanDecision"] = serde_json::json!(row.human_decision);
    }
    Ok(value)
}
pub(crate) async fn get_external(
    state: &AppState,
    grant: &Grant,
    id: Uuid,
    owner: &dyn DecisionOwner,
) -> AppResult<Value> {
    let current = agent_access::active_grant(state, grant.id, grant.project_id).await?;
    let mut tx = state.pool.begin().await?;
    let row = store::peek(&mut tx, id).await?;
    if (current.org_id, current.project_id, current.actor_id)
        != (row.org_id, row.project_id, row.requester_id)
    {
        return Err(AppError::Forbidden);
    }
    store::run_lock(&mut tx, row.org_id, row.request.thread_id).await?;
    let row = store::load(&mut tx, id).await?;
    owner
        .validate_visibility(state, &mut tx, &row, current.actor_id)
        .await?;
    state
        .authz
        .check_in_tx(
            &mut tx,
            current.actor_id,
            current.org_id,
            row.request.thread_id,
            "read",
        )
        .await?;
    store::expire(&mut tx, id).await?;
    let row = store::load(&mut tx, id).await?;
    tx.commit().await?;
    Ok(projection(state, &row, false))
}
pub(crate) async fn respond(
    state: &AppState,
    human: CurrentUser,
    id: Uuid,
    response: HumanResponse,
    owner: &dyn DecisionOwner,
) -> AppResult<Value> {
    response
        .validate()
        .map_err(|e| AppError::Invalid(e.into()))?;
    super::super::operations::validate_operation(&response.operation_id)?;
    // Read the immutable origin before acquiring its revocation serialization guard.
    let mut read = state.pool.begin().await?;
    let preliminary = store::peek(&mut read, id).await?;
    member(&mut read, preliminary.org_id, human.user_id).await?;
    if preliminary.request.respondent_id != human.user_id {
        return Err(AppError::Forbidden);
    }
    read.commit().await?;
    let guard = agent_access::operation_guard(state, preliminary.witness.origin_grant).await?;
    let mut tx = state.pool.begin().await?;
    let preview = store::peek(&mut tx, id).await?;
    store::run_lock(&mut tx, preview.org_id, preview.request.thread_id).await?;
    let row = store::load(&mut tx, id).await?;
    owner
        .validate_visibility(state, &mut tx, &row, human.user_id)
        .await?;
    member(&mut tx, row.org_id, human.user_id).await?;
    if row.request.respondent_id != human.user_id {
        return Err(AppError::Forbidden);
    }
    if let Some(operation) = &row.response_operation_id {
        if operation != &response.operation_id
            || row.human_decision.as_ref() != Some(&response.decision)
        {
            return Err(AppError::Conflict(
                "This decision already has a different human response.".into(),
            ));
        }
        tx.commit().await?;
        let result = dispatch::reconcile(state, human, row, owner).await;
        guard.commit().await?;
        return result;
    }
    store::expire(&mut tx, id).await?;
    let row = store::load(&mut tx, id).await?;
    if row.state != ChallengeState::Pending {
        tx.commit().await?;
        guard.commit().await?;
        return Ok(projection(state, &row, false));
    }
    if let Err(error) = owner.validate(state, &mut tx, &row, human).await {
        if !super::admission::authoritative_denial(&error) {
            return Err(error);
        }
        sqlx::query("UPDATE external_decision_challenges SET state='rejected' WHERE id=$1 AND state='pending'").bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        guard.commit().await?;
        return Err(error);
    }
    let next = if response.decision == HumanDecision::Approve {
        "approved"
    } else {
        "declined"
    };
    let decision = if response.decision == HumanDecision::Approve {
        "approve"
    } else {
        "decline"
    };
    sqlx::query("UPDATE external_decision_challenges SET state=$2,response_operation_id=$3,human_decision=$4,responded_by=$5,responded_at=statement_timestamp() WHERE id=$1 AND state='pending'").bind(id).bind(next).bind(&response.operation_id).bind(decision).bind(human.user_id).execute(&mut *tx).await?;
    let row = store::load(&mut tx, id).await?;
    tx.commit().await?;
    let result = dispatch::reconcile(state, human, row, owner).await;
    guard.commit().await?;
    result
}
pub(super) fn project(state: &AppState, row: &store::StoredChallenge) -> Value {
    projection(state, row, false)
}
