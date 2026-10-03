use super::contracts::*;
use crate::error::{AppError, AppResult};
use serde_json::Value;
use sqlx::{PgConnection, Row, postgres::PgRow};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub(crate) struct StoredChallenge {
    pub id: Uuid,
    pub org_id: Uuid,
    pub project_id: Uuid,
    pub requester_id: Uuid,
    pub request: ExternalDecisionRequest,
    pub witness: AdmissionWitness,
    pub state: ChallengeState,
    pub response_operation_id: Option<String>,
    pub human_decision: Option<HumanDecision>,
    pub owning_operation_id: Option<String>,
    pub receipt: Option<Value>,
}
fn decode(row: PgRow) -> AppResult<StoredChallenge> {
    let parse =
        |value: Value| serde_json::from_value(value).map_err(|e| AppError::Internal(e.into()));
    Ok(StoredChallenge {
        id: row.try_get("id")?,
        org_id: row.try_get("org_id")?,
        project_id: row.try_get("project_id")?,
        requester_id: row.try_get("requester_actor_id")?,
        request: serde_json::from_value(row.try_get("normalized_request")?)
            .map_err(|e| AppError::Internal(e.into()))?,
        witness: AdmissionWitness {
            origin_grant: row.try_get("origin_grant_id")?,
            auth_revision: row.try_get("auth_revision")?,
            source_versions: serde_json::from_value(row.try_get("source_versions")?)
                .map_err(|e| AppError::Internal(e.into()))?,
            canonical_evidence: row.try_get("canonical_evidence")?,
            expires_at: row.try_get("expires_at")?,
        },
        state: parse(Value::String(row.try_get("state")?))?,
        response_operation_id: row.try_get("response_operation_id")?,
        human_decision: row
            .try_get::<Option<String>, _>("human_decision")?
            .map(|s| serde_json::from_value(Value::String(s)))
            .transpose()
            .map_err(|e| AppError::Internal(e.into()))?,
        owning_operation_id: row.try_get("owning_operation_id")?,
        receipt: row.try_get("owning_receipt")?,
    })
}
pub(crate) async fn find_submission(
    conn: &mut PgConnection,
    identity: &SubmissionIdentity,
) -> AppResult<Option<StoredChallenge>> {
    sqlx::query("SELECT * FROM external_decision_challenges WHERE org_id=$1 AND project_id=$2 AND requester_actor_id=$3 AND creation_operation_id=$4 FOR UPDATE")
        .bind(identity.org_id).bind(identity.project_id).bind(identity.requester_actor_id).bind(&identity.creation_operation_id)
        .fetch_optional(conn).await?.map(decode).transpose()
}
pub(crate) async fn load(conn: &mut PgConnection, id: Uuid) -> AppResult<StoredChallenge> {
    decode(
        sqlx::query("SELECT * FROM external_decision_challenges WHERE id=$1 FOR UPDATE")
            .bind(id)
            .fetch_optional(conn)
            .await?
            .ok_or(AppError::NotFound)?,
    )
}
pub(crate) async fn insert(
    conn: &mut PgConnection,
    identity: &SubmissionIdentity,
    request: &ExternalDecisionRequest,
    witness: &AdmissionWitness,
) -> AppResult<StoredChallenge> {
    let proposal =
        serde_json::to_value(&request.proposal).map_err(|e| AppError::Internal(e.into()))?;
    sqlx::query("INSERT INTO external_decision_challenges(id,org_id,project_id,requester_actor_id,creation_operation_id,thread_id,expected_version,respondent_id,action,payload,request_hash,normalized_request,origin_grant_id,auth_revision,source_versions,canonical_evidence,expires_in_seconds) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17) ON CONFLICT(org_id,project_id,requester_actor_id,creation_operation_id) DO NOTHING")
        .bind(Uuid::new_v4()).bind(identity.org_id).bind(identity.project_id).bind(identity.requester_actor_id).bind(&identity.creation_operation_id)
        .bind(request.thread_id).bind(request.expected_version).bind(request.respondent_id).bind(proposal["action"].as_str()).bind(&proposal["payload"])
        .bind(request.fingerprint()).bind(serde_json::to_value(request).map_err(|e| AppError::Internal(e.into()))?).bind(witness.origin_grant).bind(witness.auth_revision)
        .bind(serde_json::to_value(&witness.source_versions).map_err(|e| AppError::Internal(e.into()))?).bind(&witness.canonical_evidence).bind(request.expires_in_seconds as i32).execute(&mut *conn).await?;
    let stored = find_submission(conn, identity)
        .await?
        .ok_or(AppError::NotFound)?;
    same_request(&stored, request)?;
    Ok(stored)
}
pub(crate) fn same_request(
    stored: &StoredChallenge,
    request: &ExternalDecisionRequest,
) -> AppResult<()> {
    if stored.request.fingerprint() != request.fingerprint() {
        return Err(AppError::Conflict(
            "This operation ID already names a different decision request.".into(),
        ));
    }
    Ok(())
}
pub(crate) async fn expire(conn: &mut PgConnection, id: Uuid) -> AppResult<()> {
    sqlx::query("UPDATE external_decision_challenges SET state='expired' WHERE id=$1 AND state IN ('pending','approved') AND expires_at<=statement_timestamp()")
        .bind(id).execute(conn).await?;
    Ok(())
}

pub(crate) async fn run_lock(conn: &mut PgConnection, org: Uuid, thread: Uuid) -> AppResult<()> {
    sqlx::query("SELECT auth_revision FROM organizations WHERE id=$1 FOR UPDATE")
        .bind(org)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(AppError::NotFound)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("foundry-run-command:{thread}"))
        .execute(conn)
        .await?;
    Ok(())
}

pub(crate) async fn peek(conn: &mut PgConnection, id: Uuid) -> AppResult<StoredChallenge> {
    decode(
        sqlx::query("SELECT * FROM external_decision_challenges WHERE id=$1")
            .bind(id)
            .fetch_optional(conn)
            .await?
            .ok_or(AppError::NotFound)?,
    )
}
