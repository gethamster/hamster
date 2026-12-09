//! Project maintenance authority, settings and reversible repair receipts.
use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct MaintenanceSettings {
    enabled: bool,
    comparisons: i64,
}

pub(super) async fn settings(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
) -> AppResult<Json<Value>> {
    let org = authority(&state, &user, project).await?;
    state
        .authz
        .check(user.user_id, org, project, "manage_access")
        .await?;
    let row=sqlx::query("SELECT enabled,comparisons,next_review,last_review,model_calls FROM knowledge_maintenance_projects WHERE project_id=$1")
        .bind(project).fetch_optional(&state.pool).await?;
    let mut status=row.map_or_else(|| json!({"enabled":false,"comparisons":3,"modelCalls":0}), |r| json!({
        "modelCalls":r.get::<i64,_>("model_calls"),"enabled":r.get::<bool,_>("enabled"), "comparisons":r.get::<i64,_>("comparisons"),
        "nextReview":r.get::<chrono::DateTime<chrono::Utc>,_>("next_review"), "lastReview":r.get::<Option<chrono::DateTime<chrono::Utc>>,_>("last_review")
    }));
    status["canChange"] = json!(
        state
            .authz
            .check(user.user_id, org, project, "edit")
            .await
            .is_ok()
            && state
                .authz
                .check(user.user_id, org, project, "approve")
                .await
                .is_ok()
    );
    // Project-level counts do not expose subjects whose access changed after the review.
    let counts=sqlx::query("SELECT count(*) AS compared,count(result_revision) AS repaired,count(*) FILTER(WHERE model_used) AS calls FROM knowledge_maintenance_reviews WHERE project_id=$1").bind(project).fetch_one(&state.pool).await?;
    status["compared"] = json!(counts.get::<i64, _>("compared"));
    status["repaired"] = json!(counts.get::<i64, _>("repaired"));
    status["modelComparisons"] = json!(counts.get::<i64, _>("calls"));
    let repairs=sqlx::query("SELECT m.id,m.survivor,m.other_id,m.reason,m.reviewed_revision,m.undone_revision,r.data->>'title' AS title FROM knowledge_maintenance_reviews m LEFT JOIN resources r ON r.id=m.survivor WHERE m.project_id=$1 AND result_revision IS NOT NULL ORDER BY m.created_at DESC LIMIT 25")
        .bind(project).fetch_all(&state.pool).await?;
    let viewer = Authority {
        actor_id: user.user_id,
        org_id: org,
        project_id: project,
        grant: None,
        native: None,
    };
    let ids = repairs
        .iter()
        .flat_map(|r| [r.get("survivor"), r.get("other_id")])
        .collect();
    let visible = readable_files(&state, &viewer, ids).await?;
    status["repairs"]=json!(repairs.iter().filter(|r| visible.contains(&r.get("survivor")) && visible.contains(&r.get("other_id"))).map(|r| json!({
        "id":r.get::<Uuid,_>("id"),"survivor":r.get::<Uuid,_>("survivor"),"other":r.get::<Uuid,_>("other_id"),"title":r.get::<Option<String>,_>("title").unwrap_or_else(||"Current guidance".into()),
        "reviewedRevision":r.get::<Uuid,_>("reviewed_revision"),"reason":r.get::<String,_>("reason"),"undone":r.get::<Option<Uuid>,_>("undone_revision").is_some()
    })).collect::<Vec<_>>());
    Ok(Json(status))
}

pub(super) async fn update(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
    Json(input): Json<MaintenanceSettings>,
) -> AppResult<Json<Value>> {
    let org = authority(&state, &user, project).await?;
    if !(1..=12).contains(&input.comparisons) {
        return Err(invalid("Choose between 1 and 12 comparisons per review."));
    }
    let mut tx = state.pool.begin().await?;
    for action in ["approve", "edit", "manage_access"] {
        state
            .authz
            .check_in_tx(&mut tx, user.user_id, org, project, action)
            .await?;
    }
    sqlx::query("INSERT INTO knowledge_maintenance_projects(project_id,granted_by,enabled,comparisons) VALUES($1,$2,$3,$4) ON CONFLICT(project_id) DO UPDATE SET granted_by=EXCLUDED.granted_by,enabled=EXCLUDED.enabled,comparisons=EXCLUDED.comparisons")
        .bind(project).bind(user.user_id).bind(input.enabled).bind(input.comparisons).execute(&mut *tx).await?;
    tx.commit().await?;
    settings(State(state), user, Path(project)).await
}

pub(super) async fn undo(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((project, review)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let org = authority(&state, &user, project).await?;
    Ok(Json(
        super::super::maintenance::undo(&state, org, project, user.user_id, review).await?,
    ))
}
