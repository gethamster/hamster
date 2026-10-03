//! Owner adapter boundary. No grant flags are cleared and no native invocations are synthesized.
use super::{
    contracts::{AdmissionWitness, ExternalDecisionRequest},
    store::StoredChallenge,
};
use crate::{
    AppState,
    agent_access::Grant,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use serde_json::Value;
use sqlx::{Postgres, Transaction};

pub(crate) enum DispatchResult {
    Completed(Value),
    Rejected(AppError),
    Reconciling(AppError),
}

/// Implemented by the owning workspace/delivery adapter, never by caller input.
/// Capture must resolve every required resource, exact thread/project scope and
/// canonical artifact/preview/commit evidence. Missing sources are errors.
#[async_trait::async_trait]
pub(crate) trait DecisionOwner: Send + Sync {
    async fn capture(
        &self,
        state: &AppState,
        tx: &mut Transaction<'_, Postgres>,
        grant: &Grant,
        request: &ExternalDecisionRequest,
    ) -> AppResult<AdmissionWitness>;

    /// Checks current read access to every frozen source without refreshing the witness.
    async fn validate_visibility(
        &self,
        state: &AppState,
        tx: &mut Transaction<'_, Postgres>,
        challenge: &StoredChallenge,
        actor: uuid::Uuid,
    ) -> AppResult<()>;

    /// Rechecks assigned review/action permission, policy revision, original grant
    /// and frozen sources/evidence, taking run advisory locks before resource locks.
    async fn validate(
        &self,
        state: &AppState,
        tx: &mut Transaction<'_, Postgres>,
        challenge: &StoredChallenge,
        human: CurrentUser,
    ) -> AppResult<()>;

    /// Reads only a final canonical owning ledger receipt under the existing transaction.
    /// Used before rejection to resolve concurrent committed effects; performs no effect.
    async fn recover_receipt(
        &self,
        state: &AppState,
        tx: &mut Transaction<'_, Postgres>,
        challenge: &StoredChallenge,
        human: CurrentUser,
    ) -> AppResult<Option<Value>>;

    /// Uses the owning operation ledger with challenge.owning_operation_id.
    /// Replay must recover its original receipt; uncertainty must stay admitted.
    /// This receives only an authenticated browser principal, never agent proof.
    async fn dispatch(
        &self,
        state: &AppState,
        challenge: &StoredChallenge,
        human: CurrentUser,
    ) -> DispatchResult;
}

pub(super) fn authoritative_denial(error: &AppError) -> bool {
    matches!(
        error,
        AppError::Forbidden
            | AppError::Unauthorized
            | AppError::Invalid(_)
            | AppError::Conflict(_)
            | AppError::NotFound
    )
}
