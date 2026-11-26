//! The project's opt-in to a preview link on its delivery threads.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Setting {
    enabled: bool,
}

#[cfg(test)]
impl Setting {
    pub(super) fn from_enabled(enabled: bool) -> Self {
        Self { enabled }
    }
}

pub(super) async fn set(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Setting>,
) -> AppResult<Json<Value>> {
    authorize(&state, user.user_id, org, project).await?;
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, user.user_id, org, org, "manage_org")
        .await?;
    let before: bool = sqlx::query_scalar(
        "SELECT preview_links FROM projects WHERE id=$1 AND org_id=$2 FOR UPDATE",
    )
    .bind(project)
    .bind(org)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound)?;
    if before != input.enabled {
        sqlx::query("UPDATE projects SET preview_links=$2 WHERE id=$1")
            .bind(project)
            .bind(input.enabled)
            .execute(&mut *tx)
            .await?;
        Authorization::bump_in_tx(
            &mut tx,
            org,
            user.user_id,
            project,
            "project.preview_links",
            json!({"enabled":input.enabled}),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(Json(
        json!({"enabled":input.enabled,"offered":crate::team_work::preview::offered(),
            "sizePage":crate::team_work::instance_settings_page(&state)}),
    ))
}
