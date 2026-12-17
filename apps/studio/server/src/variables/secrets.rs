//! Authorized secret replacement and revocation, with metadata-only responses.
use super::*;

pub(super) async fn save(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Input>,
) -> AppResult<Json<Value>> {
    input.validate()?;
    if input.value.is_empty()
        || input.consumers.is_empty()
        || input.consumers.contains(&Consumer::Delivery)
    {
        return Err(AppError::Invalid(
            "Choose build, publication, or deployment for this secret.".into(),
        ));
    }
    authorize(&state, user.user_id, org, project).await?;
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, user.user_id, org, org, "manage_org")
        .await?;
    // Serialize the absent-row case too, before writing to the credential owner.
    sqlx::query("SELECT id FROM projects WHERE id=$1 FOR UPDATE")
        .bind(project)
        .fetch_one(&mut *tx)
        .await?;
    let prior = sqlx::query("SELECT id,kind,revision FROM project_variables WHERE project_id=$1 AND environment=$2 AND name=$3 FOR UPDATE")
        .bind(project).bind(&input.environment).bind(&input.name).fetch_optional(&mut *tx).await?;
    let (id, revision) = if let Some(prior) = prior {
        if prior.get::<String, _>("kind") != "secret" {
            return Err(AppError::Forbidden);
        }
        let revision = prior.get::<i64, _>("revision");
        if Some(revision) != input.expected_revision {
            return Err(AppError::Conflict(
                "Reload the secret before replacing it.".into(),
            ));
        }
        (prior.get::<Uuid, _>("id"), revision + 1)
    } else {
        if input.expected_revision.is_some() {
            return Err(AppError::Conflict("The secret no longer exists.".into()));
        }
        (Uuid::new_v4(), 1)
    };
    let consumers: Vec<&str> = input.consumers.iter().map(Consumer::name).collect();
    let reference = secret_store::store(project, Uuid::new_v4(), &input.value).await?;
    let row = sqlx::query("INSERT INTO project_variables(id,project_id,environment,name,kind,secret_reference,consumers,revision,updated_by) VALUES($1,$2,$3,$4,'secret',$5,$8,$6,$7) ON CONFLICT(id) DO UPDATE SET secret_reference=excluded.secret_reference,consumers=excluded.consumers,revision=excluded.revision,updated_by=excluded.updated_by,updated_at=now() RETURNING id,name,environment,kind,value,consumers,revision")
        .bind(id).bind(project).bind(&input.environment).bind(&input.name).bind(reference).bind(revision).bind(user.user_id).bind(&consumers).fetch_one(&mut *tx).await?;
    Authorization::bump_in_tx(&mut tx, org, user.user_id, project, "project.secret.save", json!({"id":id,"name":input.name,"environment":input.environment,"revision":revision,"consumers":consumers})).await?;
    tx.commit().await?;
    Ok(Json(projection(&row)))
}

pub(super) async fn remove(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, Uuid)>,
    Query(expected): Query<Revision>,
) -> AppResult<StatusCode> {
    remove_in(
        &state,
        user.user_id,
        org,
        project,
        id,
        expected.revision,
        None,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Revokes the secret in the credential service and deletes its row, at `revision`.
pub(super) async fn remove_in(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    revision: i64,
    grant: Option<WriteGrant<'_>>,
) -> AppResult<()> {
    authorize(state, actor, org, project).await?;
    let rechecked = recheck_variable_grant(state, grant).await?;
    let mut tx = state.pool.begin().await?;
    check_write_authority(state, &mut tx, actor, org, project, rechecked.as_ref()).await?;
    let row = sqlx::query("SELECT secret_reference FROM project_variables WHERE id=$1 AND project_id=$2 AND revision=$3 AND kind='secret' FOR UPDATE")
        .bind(id).bind(project).bind(revision).fetch_optional(&mut *tx).await?
        .ok_or_else(|| AppError::Conflict("The secret changed or no longer exists; reload it.".into()))?;
    if !secret_store::available() {
        return Err(AppError::Unavailable(
            "Project credential storage is unavailable.".into(),
        ));
    }
    audit_settings_write(&mut tx, grant, id, true).await?;
    let reference: String = row.get("secret_reference");
    if sealed::is_reference(&reference) {
        sealed::revoke_with(&mut *tx, project, &reference).await?;
    } else {
        secret_store::revoke(project, &reference).await?;
    }
    sqlx::query("DELETE FROM project_variables WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    Authorization::bump_in_tx(
        &mut tx,
        org,
        actor,
        project,
        "project.secret.delete",
        json!({"id":id,"revision":revision}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}
