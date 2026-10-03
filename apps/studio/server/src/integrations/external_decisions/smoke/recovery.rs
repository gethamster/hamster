//! Transport faults surround the real workspace owner; no completed receipt is fabricated.
use super::*;
use crate::{
    agent_access::Grant,
    auth::CurrentUser,
    error::{AppError, AppResult},
    integrations::external_decisions::{
        admission::{DecisionOwner, DispatchResult},
        contracts::{AdmissionWitness, ExternalDecisionRequest, HumanResponse, ProposedAction},
        handlers,
        owner::WorkspaceDecisionOwner,
        store::StoredChallenge,
    },
};
use axum::{
    Json,
    extract::{Path, State},
    routing::post,
};
use sqlx::{Postgres, Row, Transaction};

#[derive(Clone, Copy)]
enum Fault {
    LostReturn,
    ReceiptReadFailure,
    StaleSourceBeforeOwner,
    StaleDenialAfterCommit,
    CompletionWinsStaleDenial,
}
struct DelegatingOwner {
    fault: Fault,
    app: Router,
    cookie: String,
    csrf: String,
}
#[async_trait::async_trait]
impl DecisionOwner for DelegatingOwner {
    async fn capture(
        &self,
        state: &AppState,
        tx: &mut Transaction<'_, Postgres>,
        grant: &Grant,
        request: &ExternalDecisionRequest,
    ) -> AppResult<AdmissionWitness> {
        WorkspaceDecisionOwner
            .capture(state, tx, grant, request)
            .await
    }
    async fn validate_visibility(
        &self,
        state: &AppState,
        tx: &mut Transaction<'_, Postgres>,
        challenge: &StoredChallenge,
        actor: Uuid,
    ) -> AppResult<()> {
        WorkspaceDecisionOwner
            .validate_visibility(state, tx, challenge, actor)
            .await
    }
    async fn validate(
        &self,
        state: &AppState,
        tx: &mut Transaction<'_, Postgres>,
        challenge: &StoredChallenge,
        human: CurrentUser,
    ) -> AppResult<()> {
        WorkspaceDecisionOwner
            .validate(state, tx, challenge, human)
            .await
    }
    async fn recover_receipt(
        &self,
        state: &AppState,
        tx: &mut Transaction<'_, Postgres>,
        challenge: &StoredChallenge,
        human: CurrentUser,
    ) -> AppResult<Option<Value>> {
        if matches!(self.fault, Fault::ReceiptReadFailure) {
            // A real PostgreSQL error while reading the actual committed command.
            // The enclosing recovery transaction rolls back; its durable admission must survive.
            let _:i32=sqlx::query_scalar("SELECT CASE WHEN result IS NOT NULL THEN 1/(length(operation_id)-length(operation_id)) ELSE 0 END FROM commands WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3")
                .bind(challenge.org_id).bind(human.user_id).bind(&challenge.owning_operation_id).fetch_one(&mut **tx).await?;
        }
        WorkspaceDecisionOwner
            .recover_receipt(state, tx, challenge, human)
            .await
    }
    async fn dispatch(
        &self,
        state: &AppState,
        challenge: &StoredChallenge,
        human: CurrentUser,
    ) -> DispatchResult {
        if matches!(self.fault, Fault::StaleSourceBeforeOwner) {
            let document = match &challenge.request.proposal {
                ProposedAction::Review(payload) => payload.artifact_id,
                _ => return DispatchResult::Rejected(AppError::Forbidden),
            };
            if let Err(error) =
                sqlx::query("UPDATE resources SET version=version+1 WHERE id=$1 AND org_id=$2")
                    .bind(document)
                    .bind(challenge.org_id)
                    .execute(&state.pool)
                    .await
            {
                return DispatchResult::Reconciling(error.into());
            }
            return WorkspaceDecisionOwner
                .dispatch(state, challenge, human)
                .await;
        }
        // Execute the real authenticated canonical review before injecting a transport outcome.
        match WorkspaceDecisionOwner
            .dispatch(state, challenge, human)
            .await
        {
            DispatchResult::Completed(_) => {}
            other => return other,
        }
        match self.fault {
            Fault::LostReturn => DispatchResult::Reconciling(AppError::Unavailable(
                "The committed owner return was lost in the test transport.".into(),
            )),
            Fault::ReceiptReadFailure | Fault::StaleDenialAfterCommit => {
                DispatchResult::Rejected(AppError::Conflict(
                    "A delayed test transport denial arrived after the owner committed.".into(),
                ))
            }
            Fault::CompletionWinsStaleDenial => {
                // A second real authenticated HTTP retry publishes completion first.
                let answer =
                    json!({"operationId":challenge.response_operation_id,"decision":"approve"});
                let request = browser(
                    "POST",
                    &format!("/api/v1/decision-requests/{}/respond", challenge.id),
                    answer,
                    &self.cookie,
                    &self.csrf,
                    true,
                );
                let response = self
                    .app
                    .clone()
                    .oneshot(request)
                    .await
                    .unwrap_or_else(|never| match never {});
                if response.status() != StatusCode::OK {
                    return DispatchResult::Reconciling(AppError::Unavailable(
                        "The competing authenticated completion did not finish.".into(),
                    ));
                }
                DispatchResult::Rejected(AppError::Conflict(
                    "A stale transport denial arrived after competing completion.".into(),
                ))
            }
            Fault::StaleSourceBeforeOwner => unreachable!(),
        }
    }
}
fn fault_router(f: &Fixture, fault: Fault) -> Router {
    let owner = Arc::new(DelegatingOwner {
        fault,
        app: f.app.clone(),
        cookie: f.cookie.clone(),
        csrf: f.csrf.clone(),
    });
    Router::new()
        .route(
            "/__recovery-test/{id}/respond",
            post(
                move |State(state): State<AppState>,
                      human: CurrentUser,
                      Path(id): Path<Uuid>,
                      Json(response): Json<HumanResponse>| {
                    let owner = owner.clone();
                    async move {
                        Ok::<_, AppError>(Json(
                            handlers::respond(&state, human, id, response, owner.as_ref()).await?,
                        ))
                    }
                },
            ),
        )
        .with_state(f.state.clone())
}
async fn injected_response(f: &Fixture, id: Uuid, operation: &str, fault: Fault) -> Response {
    fault_router(f, fault)
        .oneshot(browser(
            "POST",
            &format!("/__recovery-test/{id}/respond"),
            json!({"operationId":operation,"decision":"approve"}),
            &f.cookie,
            &f.csrf,
            true,
        ))
        .await
        .unwrap_or_else(|never| match never {})
}
async fn canonical(f: &Fixture, id: Uuid) -> anyhow::Result<Value> {
    let operation = format!("external-decision:{id}");
    Ok(sqlx::query_scalar("SELECT result FROM commands WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND state='complete'").bind(f.org).bind(f.actor).bind(operation).fetch_one(&f.pool).await?)
}
async fn count_review_audits(f: &Fixture) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE action='document_review' AND resource_id=$1",
    )
    .bind(f.document)
    .fetch_one(&f.pool)
    .await?)
}
async fn assert_admitted(f: &Fixture, id: Uuid, operation: &str) -> anyhow::Result<()> {
    let row=sqlx::query("SELECT state,response_operation_id,owning_operation_id,owning_receipt FROM external_decision_challenges WHERE id=$1").bind(id).fetch_one(&f.pool).await?;
    assert_eq!(row.get::<String, _>("state"), "admitted");
    assert_eq!(row.get::<String, _>("response_operation_id"), operation);
    assert_eq!(
        row.get::<String, _>("owning_operation_id"),
        format!("external-decision:{id}")
    );
    assert!(row.get::<Option<Value>, _>("owning_receipt").is_none());
    let read = body(
        f.app
            .clone()
            .oneshot(browser(
                "GET",
                &format!("/api/v1/decision-requests/{id}"),
                Value::Null,
                &f.cookie,
                "",
                true,
            ))
            .await?,
    )
    .await;
    assert_eq!(read["state"], "admitted");
    assert_eq!(read["canResume"], true);
    assert_eq!(read["responseOperationId"], operation);
    assert!(read["receipt"].is_null());
    Ok(())
}
async fn lost_then_recovered(
    pool: PgPool,
    fault: Fault,
    expected: StatusCode,
) -> anyhow::Result<()> {
    let f = fixture(pool).await?;
    let challenge = f.create("loss-proposal").await?;
    let id: Uuid = challenge["id"].as_str().unwrap().parse()?;
    let response = injected_response(&f, id, "loss-response", fault).await;
    assert_eq!(response.status(), expected);
    assert_admitted(&f, id, "loss-response").await?;
    let receipt = canonical(&f, id).await?;
    assert_eq!(receipt["decision"], "approved");
    assert_eq!(count_review_audits(&f).await?, 1);
    let thread_version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
        .bind(f.thread)
        .fetch_one(&f.pool)
        .await?;
    assert_eq!(thread_version, 2);
    assert_eq!(
        f.respond(&id.to_string(), "changed-response", "decline")
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_admitted(&f, id, "loss-response").await?;
    let retry = f.respond(&id.to_string(), "loss-response", "approve").await;
    assert_eq!(retry.status(), StatusCode::OK);
    let completed = body(retry).await;
    assert_eq!(completed["state"], "completed");
    assert_eq!(completed["receipt"], receipt);
    let replay = body(f.respond(&id.to_string(), "loss-response", "approve").await).await;
    assert_eq!(completed, replay);
    assert_eq!(count_review_audits(&f).await?, 1);
    assert_eq!(canonical(&f, id).await?, receipt);
    Ok(())
}
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; real owner in an isolated schema"]
async fn postgres_external_decision_lost_owner_return_recovery() -> anyhow::Result<()> {
    isolated(|pool| lost_then_recovered(pool, Fault::LostReturn, StatusCode::SERVICE_UNAVAILABLE))
        .await
}
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; real owner in an isolated schema"]
async fn postgres_external_decision_failed_receipt_read_recovery() -> anyhow::Result<()> {
    isolated(|pool| {
        lost_then_recovered(
            pool,
            Fault::ReceiptReadFailure,
            StatusCode::INTERNAL_SERVER_ERROR,
        )
    })
    .await
}
async fn completion_beats_denial(pool: PgPool, fault: Fault) -> anyhow::Result<()> {
    let f = fixture(pool).await?;
    let challenge = f.create("completion-proposal").await?;
    let id: Uuid = challenge["id"].as_str().unwrap().parse()?;
    let response = injected_response(&f, id, "completion-response", fault).await;
    assert_eq!(response.status(), StatusCode::OK);
    let completed = body(response).await;
    assert_eq!(completed["state"], "completed");
    assert_eq!(completed["receipt"], canonical(&f, id).await?);
    assert_eq!(count_review_audits(&f).await?, 1);
    let replay = body(
        f.respond(&id.to_string(), "completion-response", "approve")
            .await,
    )
    .await;
    assert_eq!(completed, replay);
    assert_eq!(count_review_audits(&f).await?, 1);
    Ok(())
}
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; real owner in an isolated schema"]
async fn postgres_external_decision_committed_receipt_beats_stale_denial() -> anyhow::Result<()> {
    isolated(|pool| completion_beats_denial(pool, Fault::StaleDenialAfterCommit)).await
}
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; real owner in an isolated schema"]
async fn postgres_external_decision_competing_completion_beats_stale_denial() -> anyhow::Result<()>
{
    isolated(|pool| completion_beats_denial(pool, Fault::CompletionWinsStaleDenial)).await
}
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; real owner in an isolated schema"]
async fn postgres_external_decision_authoritative_denial_before_effect() -> anyhow::Result<()> {
    isolated(|pool| async move {
        let f = fixture(pool).await?;
        let challenge = f.create("denial-proposal").await?;
        let id: Uuid = challenge["id"].as_str().unwrap().parse()?;
        let response =
            injected_response(&f, id, "denial-response", Fault::StaleSourceBeforeOwner).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let state: String =
            sqlx::query_scalar("SELECT state FROM external_decision_challenges WHERE id=$1")
                .bind(id)
                .fetch_one(&f.pool)
                .await?;
        assert_eq!(state, "rejected");
        assert_eq!(count_review_audits(&f).await?, 0);
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM commands WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3",
        )
        .bind(f.org)
        .bind(f.actor)
        .bind(format!("external-decision:{id}"))
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(count, 0);
        let version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
            .bind(f.thread)
            .fetch_one(&f.pool)
            .await?;
        assert_eq!(version, 1);
        let replay = body(
            f.respond(&id.to_string(), "denial-response", "approve")
                .await,
        )
        .await;
        assert_eq!(replay["state"], "rejected");
        assert!(replay["receipt"].is_null());
        Ok(())
    })
    .await
}
