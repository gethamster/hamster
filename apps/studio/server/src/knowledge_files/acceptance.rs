//! Human acceptance of an exact published concept, separate from release acceptance.
use super::*;
use sqlx::PgConnection;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Acceptance {
    pub file_id: Uuid,
    pub revision: Uuid,
    pub expected_accepted_revision: Option<Uuid>,
    pub applicability: String,
}
/// Called only from the authenticated human workspace command transaction.
pub(crate) async fn accept(
    state: &AppState,
    conn: &mut PgConnection,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
    operation: &str,
    args: &Value,
) -> AppResult<()> {
    if state.authz.external_grant_id().is_some() {
        return Err(AppError::Forbidden);
    }
    if args.get("expectedAcceptedRevision").is_none() {
        return Err(invalid("Provide expectedAcceptedRevision explicitly."));
    }
    let input: Acceptance = serde_json::from_value(args.clone())
        .map_err(|_| invalid("Invalid knowledge acceptance."))?;
    if input.applicability.trim().is_empty()
        || input.applicability.len() > 128
        || input.applicability.chars().any(char::is_control)
    {
        return Err(invalid("Provide a bounded applicability key."));
    }
    let project: Uuid = sqlx::query_scalar(
        "SELECT project_id FROM resources WHERE id=$1 AND org_id=$2 AND kind='thread'",
    )
    .bind(thread)
    .bind(org)
    .fetch_one(&mut *conn)
    .await?;
    state
        .authz
        .check_in_tx(conn, actor, org, project, "approve")
        .await?;
    let head: Option<Uuid> = sqlx::query_scalar(
        "SELECT revision FROM knowledge_file_heads WHERE project_id=$1 FOR UPDATE",
    )
    .bind(project)
    .fetch_optional(&mut *conn)
    .await?
    .flatten();
    if head != Some(input.revision) {
        return Err(AppError::Conflict(
            "Review the current published proposal before accepting.".into(),
        ));
    }
    let prior: Option<Uuid> = sqlx::query_scalar("SELECT a.revision FROM knowledge_file_accepted_heads h JOIN knowledge_file_acceptances a ON a.id=h.acceptance_id WHERE h.project_id=$1 AND h.file_id=$2")
        .bind(project).bind(input.file_id).fetch_optional(&mut *conn).await?;
    if prior != input.expected_accepted_revision {
        return Err(AppError::Conflict("The accepted decision changed.".into()));
    }
    let reference: Value = sqlx::query_scalar(
        "SELECT manifest_ref FROM knowledge_file_publications WHERE project_id=$1 AND revision=$2",
    )
    .bind(project)
    .bind(input.revision)
    .fetch_one(&mut *conn)
    .await?;
    let reference: ObjectRef = serde_json::from_value(reference).map_err(anyhow::Error::from)?;
    let storage = Storage::configured()?;
    let manifest: Manifest =
        serde_json::from_slice(&storage.read(&reference).await?).map_err(anyhow::Error::from)?;
    if manifest.project_id != project
        || manifest.revision != input.revision
        || !manifest.files.iter().any(|f| f.id == input.file_id)
    {
        return Err(AppError::NotFound);
    }
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO knowledge_file_acceptances(id,project_id,thread_id,file_id,revision,previous_revision,applicability,actor_id,operation_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(id).bind(project).bind(thread).bind(input.file_id).bind(input.revision).bind(prior).bind(input.applicability).bind(actor).bind(operation).execute(&mut *conn).await?;
    sqlx::query("INSERT INTO knowledge_file_accepted_heads(project_id,file_id,acceptance_id) VALUES($1,$2,$3) ON CONFLICT(project_id,file_id) DO UPDATE SET acceptance_id=excluded.acceptance_id")
        .bind(project).bind(input.file_id).bind(id).execute(&mut *conn).await?;
    sqlx::query(
        "DELETE FROM knowledge_file_proposals WHERE thread_id=$1 AND file_id=$2 AND revision=$3",
    )
    .bind(thread)
    .bind(input.file_id)
    .bind(input.revision)
    .execute(&mut *conn)
    .await?;
    Ok(())
}
/// Scoped operational references only; content is resolved through the publication reader.
pub(crate) async fn current(
    state: &AppState,
    project: Uuid,
    applicability: Option<&str>,
) -> AppResult<Value> {
    let rows = sqlx::query("SELECT a.* FROM knowledge_file_accepted_heads h JOIN knowledge_file_acceptances a ON a.id=h.acceptance_id WHERE h.project_id=$1 AND ($2::text IS NULL OR a.applicability=$2) ORDER BY a.file_id LIMIT 128")
        .bind(project).bind(applicability).fetch_all(&state.pool).await?;
    Ok(json!(rows.iter().map(|r| json!({"acceptanceId":r.get::<Uuid,_>("id"),"fileId":r.get::<Uuid,_>("file_id"),"revision":r.get::<Uuid,_>("revision"),"previousRevision":r.get::<Option<Uuid>,_>("previous_revision"),"applicability":r.get::<String,_>("applicability"),"actorId":r.get::<Uuid,_>("actor_id"),"acceptedAt":r.get::<chrono::DateTime<chrono::Utc>,_>("accepted_at")})).collect::<Vec<_>>()))
}

/// An agent can propose an exact file for human review, but cannot accept it.
pub(crate) async fn propose(
    state: &AppState,
    conn: &mut PgConnection,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
    args: &Value,
) -> AppResult<()> {
    if args.get("expectedAcceptedRevision").is_none() {
        return Err(invalid("Provide expectedAcceptedRevision explicitly."));
    }
    let input: Acceptance =
        serde_json::from_value(args.clone()).map_err(|_| invalid("Invalid knowledge proposal."))?;
    if input.applicability.trim().is_empty()
        || input.applicability.len() > 128
        || input.applicability.chars().any(char::is_control)
    {
        return Err(invalid("Provide a bounded applicability key."));
    }
    let project: Uuid = sqlx::query_scalar(
        "SELECT project_id FROM resources WHERE id=$1 AND org_id=$2 AND kind='thread'",
    )
    .bind(thread)
    .bind(org)
    .fetch_one(&mut *conn)
    .await?;
    state
        .authz
        .check_in_tx(conn, actor, org, project, "read")
        .await?;
    let authority = Authority {
        actor_id: actor,
        org_id: org,
        project_id: project,
        grant: None,
        native: None,
    };
    let snapshot = read(
        state,
        &authority,
        Some(input.revision),
        &Storage::configured()?,
    )
    .await?;
    if !snapshot["files"]
        .as_array()
        .is_some_and(|files| files.iter().any(|f| f["id"] == json!(input.file_id)))
    {
        return Err(AppError::NotFound);
    }
    sqlx::query("INSERT INTO knowledge_file_proposals(thread_id,file_id,revision,project_id,expected_accepted_revision,applicability) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(thread_id,file_id) DO UPDATE SET revision=excluded.revision,expected_accepted_revision=excluded.expected_accepted_revision,applicability=excluded.applicability")
        .bind(thread).bind(input.file_id).bind(input.revision).bind(project).bind(input.expected_accepted_revision).bind(input.applicability).execute(&mut *conn).await?;
    Ok(())
}

pub(crate) async fn proposals(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
) -> AppResult<Value> {
    let rows = sqlx::query(
        "SELECT * FROM knowledge_file_proposals WHERE thread_id=$1 ORDER BY file_id LIMIT 128",
    )
    .bind(thread)
    .fetch_all(&state.pool)
    .await?;
    let mut proposals = Vec::new();
    for row in rows {
        let project = row.get("project_id");
        state.authz.check(actor, org, project, "read").await?;
        let authority = Authority {
            actor_id: actor,
            org_id: org,
            project_id: project,
            grant: None,
            native: None,
        };
        let revision: Uuid = row.get("revision");
        let file_id: Uuid = row.get("file_id");
        let snapshot = read(state, &authority, Some(revision), &Storage::configured()?).await?;
        let file = snapshot["files"]
            .as_array()
            .and_then(|files| files.iter().find(|f| f["id"] == json!(file_id)))
            .ok_or(AppError::NotFound)?;
        proposals.push(json!({"fileId":file_id,"revision":revision,"expectedAcceptedRevision":row.get::<Option<Uuid>,_>("expected_accepted_revision"),"applicability":row.get::<String,_>("applicability"),"file":file}));
    }
    Ok(json!(proposals))
}
