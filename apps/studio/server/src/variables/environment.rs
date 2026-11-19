//! Logical variable environment selection; changes apply to new generations.
use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Selection {
    name: String,
    expected_revision: i64,
}

pub(super) async fn select(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Selection>,
) -> AppResult<Json<Value>> {
    if input.expected_revision < 1
        || input.name.len() > 128
        || !input
            .name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(AppError::Invalid(
            "Provide a valid delivery variable environment and revision.".into(),
        ));
    }
    authorize(&state, user.user_id, org, project).await?;
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, user.user_id, org, org, "manage_org")
        .await?;
    let row = sqlx::query("SELECT delivery_variable_environment,delivery_variable_revision FROM projects WHERE id=$1 AND org_id=$2 FOR UPDATE")
        .bind(project).bind(org).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let revision: i64 = row.get("delivery_variable_revision");
    if revision != input.expected_revision {
        return Err(AppError::Conflict(
            "Reload the delivery environment before changing it.".into(),
        ));
    }
    let next = if row.get::<String, _>("delivery_variable_environment") == input.name {
        revision
    } else {
        let next = revision
            .checked_add(1)
            .ok_or_else(|| AppError::Invalid("Delivery environment revision exhausted.".into()))?;
        sqlx::query("UPDATE projects SET delivery_variable_environment=$2,delivery_variable_revision=$3 WHERE id=$1")
            .bind(project).bind(&input.name).bind(next).execute(&mut *tx).await?;
        Authorization::bump_in_tx(
            &mut tx,
            org,
            user.user_id,
            project,
            "project.delivery_environment",
            json!({"name":input.name,"revision":next}),
        )
        .await?;
        next
    };
    tx.commit().await?;
    Ok(Json(json!({"name":input.name,"revision":next})))
}
