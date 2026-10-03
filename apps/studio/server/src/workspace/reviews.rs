use super::*;

pub(super) async fn review(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
    action: &str,
    payload: &Value,
) -> AppResult<()> {
    let document =
        super::commands::artifact(state, tx, actor, org, thread, payload, "approve").await?;
    let version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 FOR UPDATE")
        .bind(document)
        .fetch_one(&mut **tx)
        .await?;
    let withdraw = action == "withdraw_review";
    if !withdraw && payload["version"].as_i64() != Some(version) {
        return Err(AppError::Conflict(
            "Review the current document version and include its version number.".into(),
        ));
    }
    let reviewer = if withdraw {
        payload
            .get("reviewerId")
            .map(|_| payload_id(payload, "reviewerId"))
            .transpose()?
            .unwrap_or(actor)
    } else {
        actor
    };
    if reviewer != actor {
        state
            .authz
            .check_in_tx(&mut **tx, actor, org, document, "manage_access")
            .await?;
        state
            .authz
            .require_delegation_in_tx(
                &mut **tx,
                actor,
                org,
                document,
                &["review".into(), "approve".into()],
            )
            .await?;
    }
    let review=sqlx::query("SELECT id,status FROM workspace_reviews WHERE document_id=$1 AND document_version=$2 AND reviewer_id=$3 AND status<>'cancelled' ORDER BY created_at DESC LIMIT 1 FOR UPDATE").bind(document).bind(version).bind(reviewer).fetch_optional(&mut **tx).await?.ok_or_else(||AppError::Conflict("No review is assigned for this document version.".into()))?;
    let decision = if withdraw {
        if reviewer == actor {
            "withdrawn"
        } else {
            "cancelled"
        }
    } else {
        payload["decision"].as_str().unwrap_or("")
    };
    if !withdraw && !["approved", "changes_requested"].contains(&decision) {
        return Err(AppError::Invalid(
            "Select approve or request changes.".into(),
        ));
    }
    let comment = payload["comment"].as_str().unwrap_or("");
    if comment.len() > 4000 {
        return Err(AppError::Invalid("The review comment is too long.".into()));
    }
    if decision == "changes_requested" {
        validate_text(comment, 4000, "Explain the requested changes.")?;
    }
    sqlx::query("UPDATE workspace_reviews SET status=$2,comment=$3,decided_at=now() WHERE id=$1")
        .bind(review.get::<Uuid, _>("id"))
        .bind(decision)
        .bind(comment)
        .execute(&mut **tx)
        .await?;
    audit(tx,org,actor,document,"document_review",json!({"reviewId":review.get::<Uuid,_>("id"),"version":version,"decision":decision,"comment":comment})).await?;
    Ok(())
}

pub(super) async fn validate_release_reviews(
    tx: &mut Transaction<'_, Postgres>,
    thread: Uuid,
) -> AppResult<()> {
    let incomplete:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workspace_artifacts a JOIN resources r ON r.id=a.document_id WHERE a.thread_id=$1 AND a.kind IN ('brief','criteria','plan') AND NOT EXISTS(SELECT 1 FROM workspace_reviews v WHERE v.document_id=a.document_id AND v.document_version=r.version AND v.status='approved')) OR EXISTS(SELECT 1 FROM workspace_reviews v JOIN resources r ON r.id=v.document_id WHERE v.thread_id=$1 AND v.document_version=r.version AND v.status NOT IN ('approved','cancelled'))").bind(thread).fetch_one(&mut **tx).await?;
    if incomplete {
        return Err(AppError::Conflict("Approve the current primary artifact versions and complete pending reviews before accepting a release.".into()));
    }
    Ok(())
}
