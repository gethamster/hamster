use super::{
    admission::{DecisionOwner, DispatchResult},
    contracts::ChallengeState,
    handlers,
    store::{self, StoredChallenge},
};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use serde_json::Value;

/// Admission is durable before any owning action. Reconciliation always uses the
/// stored operation; uncertainty cannot manufacture a new attempt or receipt.
pub(super) async fn reconcile(
    state: &AppState,
    human: CurrentUser,
    row: StoredChallenge,
    owner: &dyn DecisionOwner,
) -> AppResult<Value> {
    if !matches!(
        row.state,
        ChallengeState::Approved | ChallengeState::Admitted
    ) {
        return Ok(handlers::project(state, &row));
    }
    let mut tx = state.pool.begin().await?;
    store::run_lock(&mut tx, row.org_id, row.request.thread_id).await?;
    let row = store::load(&mut tx, row.id).await?;
    if row.state == ChallengeState::Approved {
        store::expire(&mut tx, row.id).await?;
        let current = store::load(&mut tx, row.id).await?;
        if current.state != ChallengeState::Approved {
            tx.commit().await?;
            return Ok(handlers::project(state, &current));
        }
        if let Err(error) = owner.validate(state, &mut tx, &current, human).await {
            if !super::admission::authoritative_denial(&error) {
                return Err(error);
            }
            sqlx::query("UPDATE external_decision_challenges SET state='rejected' WHERE id=$1 AND state='approved'").bind(row.id).execute(&mut *tx).await?;
            tx.commit().await?;
            return Err(error);
        }
        let operation = format!("external-decision:{}", row.id);
        sqlx::query("UPDATE external_decision_challenges SET state='admitted',owning_operation_id=$2 WHERE id=$1 AND state='approved'").bind(row.id).bind(operation).execute(&mut *tx).await?;
    }
    let admitted = store::load(&mut tx, row.id).await?;
    tx.commit().await?;
    if admitted.state != ChallengeState::Admitted {
        return Ok(handlers::project(state, &admitted));
    }
    let receipt = match owner.dispatch(state, &admitted, human).await {
        DispatchResult::Completed(receipt) => receipt,
        DispatchResult::Reconciling(error) => return Err(error),
        DispatchResult::Rejected(error) => {
            let mut tx = state.pool.begin().await?;
            store::run_lock(&mut tx, admitted.org_id, admitted.request.thread_id).await?;
            let current = store::load(&mut tx, admitted.id).await?;
            if current.state == ChallengeState::Completed {
                tx.commit().await?;
                return Ok(handlers::project(state, &current));
            }
            if let Some(receipt) = owner
                .recover_receipt(state, &mut tx, &current, human)
                .await?
            {
                if !receipt.is_object() {
                    return Err(AppError::Unavailable(
                        "The owning receipt is still being reconciled.".into(),
                    ));
                }
                sqlx::query("UPDATE external_decision_challenges SET state='completed',owning_receipt=$2 WHERE id=$1 AND state='admitted'").bind(admitted.id).bind(receipt).execute(&mut *tx).await?;
                let final_row = store::load(&mut tx, admitted.id).await?;
                tx.commit().await?;
                return Ok(handlers::project(state, &final_row));
            }
            let rejected=sqlx::query("UPDATE external_decision_challenges SET state='rejected' WHERE id=$1 AND state='admitted' RETURNING id").bind(admitted.id).fetch_optional(&mut *tx).await?;
            if rejected.is_none() {
                let current = store::load(&mut tx, admitted.id).await?;
                tx.commit().await?;
                return Ok(handlers::project(state, &current));
            }
            tx.commit().await?;
            return Err(error);
        }
    };
    if !receipt.is_object() {
        return Err(AppError::Unavailable(
            "The owning operation receipt is still being reconciled.".into(),
        ));
    }
    let mut tx = state.pool.begin().await?;
    let current = store::load(&mut tx, row.id).await?;
    if current.state == ChallengeState::Admitted {
        sqlx::query("UPDATE external_decision_challenges SET state='completed',owning_receipt=$2 WHERE id=$1 AND state='admitted'").bind(row.id).bind(&receipt).execute(&mut *tx).await?;
    }
    let final_row = store::load(&mut tx, row.id).await?;
    tx.commit().await?;
    Ok(handlers::project(state, &final_row))
}
