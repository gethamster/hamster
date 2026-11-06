use super::*;
/// Transport reply authorship remains on the input receipt. These attributes authorize execution.
#[derive(Clone, Debug)]
pub struct ResumeIdentity {
    pub actor_id: Uuid,
    /// When execution resumes as the asker, the asker's own agent connection (or none), which
    /// replaces the caller's: a teammate's connection never acts in the asker's session.
    pub asker_external_grant: Option<Option<Uuid>>,
}
pub async fn resume_identity_in_tx(
    state: &AppState,
    conn: &mut PgConnection,
    input: Uuid,
    respondent: Uuid,
) -> AppResult<Option<ResumeIdentity>> {
    let row = sqlx::query("SELECT * FROM intelligence_native_inputs WHERE id=$1")
        .bind(input)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(AppError::NotFound)?;
    let request: Value = row.get("native_request");
    let Some(id) = route_id(&request)? else {
        return Ok(None);
    };
    let route = routed(state, conn, id).await?;
    let ctx = &route.context;
    let link = attached_in(conn, id, ctx.organization_id).await?;
    if link.input_id != input
        || respondent != route.respondent_id
        || row.get::<Uuid, _>("respondent_id") != respondent
        || Some(row.get::<Uuid, _>("conversation_id")) != ctx.conversation_id
        || row.get::<String, _>("session_id") != route.session_id
        || c::digest(&request)? != link.question_digest
        || !["pending", "submitted", "resolved"].contains(&row.get::<String, _>("state").as_str())
    {
        return Err(AppError::Forbidden);
    }
    let destination = ExecutionContext {
        audience: vec![respondent],
        ..ctx.clone()
    };
    if !presentation::snapshot_valid(state, conn, &destination, &row.get("source_snapshot")).await?
    {
        return Err(AppError::Forbidden);
    }
    // The private conversation is the asker's: the answer resumes it as the asker.
    Ok(Some(ResumeIdentity {
        actor_id: ctx.actor_id,
        asker_external_grant: Some(ctx.external_grant_id),
    }))
}
