//! Project maintenance authority, settings and reversible repair receipts.
use super::*;
use std::collections::BTreeMap;
use studio_identity::settings::{
    Authority as SettingsAuthority, Caller, Definition, Entries, Field, Resolution, SafeValue,
    Scope, Target, ValueKind, Visibility,
};

const COMPARISON_LIMITS: &[&str] = &[
    "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12",
];

const MANUAL_REVIEW_STATES: &[&str] =
    &["queued", "running", "cooldown", "available", "unavailable"];

pub(crate) const DREAMING_SETTING: Definition = Definition {
    key: "knowledge/dreaming",
    scope: Scope::Project,
    page: "knowledge",
    label: "Knowledge dreaming",
    search_words: &[
        "knowledge maintenance",
        "comparisons",
        "manual review",
        "background review",
    ],
    entries: Entries::One {
        kind: ValueKind::Fields {
            fields: &[
                Field {
                    name: "enabled",
                    kind: ValueKind::Boolean,
                },
                Field {
                    name: "comparisons",
                    kind: ValueKind::Choice {
                        options: COMPARISON_LIMITS,
                    },
                },
                Field {
                    name: "manualReview",
                    kind: ValueKind::Choice {
                        options: MANUAL_REVIEW_STATES,
                    },
                },
                Field {
                    name: "cooldownUntil",
                    kind: ValueKind::Text { max_chars: None },
                },
                Field {
                    name: "lastReview",
                    kind: ValueKind::Text { max_chars: None },
                },
            ],
        },
        visibility: Visibility::Hidden,
        resolve: |state, caller| Box::pin(dreaming_setting(state, caller)),
        change: None,
    },
};

async fn dreaming_setting(state: &AppState, caller: Caller<'_>) -> AppResult<Resolution> {
    let Target::Project(project) = caller.target else {
        return Ok(Resolution::Refused);
    };
    if let SettingsAuthority::Agent(grant) = caller.authority
        && grant.project_id != project
    {
        return Ok(Resolution::Refused);
    }
    let view = match settings_view(state, caller.actor(), project).await {
        Ok(view) => view,
        Err(AppError::Forbidden | AppError::NotFound) => return Ok(Resolution::Refused),
        Err(error) => return Err(error),
    };
    let mut fields = BTreeMap::from([("enabled", SafeValue::Boolean(view.enabled))]);
    if view.enabled {
        let (active, cooldown_until) =
            super::super::maintenance::review_status(state, project).await?;
        let manual = match (&active, cooldown_until) {
            (Some(run), _) => run.state.as_str(),
            (None, Some(_)) => "cooldown",
            (None, None) if view.can_change => "available",
            (None, None) => "unavailable",
        };
        fields.extend([
            ("comparisons", SafeValue::Text(view.comparisons.to_string())),
            ("manualReview", SafeValue::Text(manual.to_owned())),
        ]);
        if let Some(until) = cooldown_until.filter(|_| active.is_none()) {
            fields.insert("cooldownUntil", SafeValue::Text(until.to_rfc3339()));
        }
        if let Some(last) = view
            .last_review
            .filter(|_| active.is_none() && cooldown_until.is_none())
        {
            fields.insert("lastReview", SafeValue::Text(last.to_rfc3339()));
        }
    }
    Ok(Resolution::NeedsPerson {
        value: SafeValue::Fields(fields),
        reason: "Change dreaming, set comparisons, or run a review in signed-in Studio.",
        url: crate::system_mcp::links::ProjectSettingsPage::Knowledge
            .url(state.config.origin(), project),
    })
}

#[derive(sqlx::FromRow)]
struct SettingsView {
    org: Uuid,
    enabled: bool,
    comparisons: i64,
    next_review: Option<chrono::DateTime<chrono::Utc>>,
    last_review: Option<chrono::DateTime<chrono::Utc>>,
    model_calls: i64,
    can_change: bool,
}

async fn settings_view(state: &AppState, actor: Uuid, project: Uuid) -> AppResult<SettingsView> {
    let org = actor_authority(state, actor, project).await?;
    let permissions = state
        .authz
        .permissions(actor, org, project, &["manage_access", "edit", "approve"])
        .await?;
    if !permissions.allows("manage_access") {
        return Err(AppError::Forbidden);
    }
    let can_change = permissions.allows("edit") && permissions.allows("approve");
    let settings = sqlx::query_as::<_, SettingsView>(
        "SELECT enabled,comparisons,next_review,last_review,model_calls,$2 AS can_change,$3 AS org
         FROM knowledge_maintenance_projects WHERE project_id=$1",
    )
    .bind(project)
    .bind(can_change)
    .bind(org)
    .fetch_optional(&state.pool)
    .await?;
    Ok(settings.unwrap_or(SettingsView {
        org,
        enabled: false,
        comparisons: 3,
        next_review: None,
        last_review: None,
        model_calls: 0,
        can_change,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct MaintenanceSettings {
    enabled: bool,
    comparisons: i64,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct MaintenanceView {
    #[serde(default)]
    permission_only: bool,
    document: Option<Uuid>,
    revision: Option<Uuid>,
}

pub(super) async fn settings(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
    Query(view): Query<MaintenanceView>,
) -> AppResult<Json<Value>> {
    let settings = settings_view(&state, user.user_id, project).await?;
    let mut status = json!({
        "enabled": settings.enabled,
        "comparisons": settings.comparisons,
        "modelCalls": settings.model_calls,
        "canChange": settings.can_change,
    });
    if let Some(next_review) = settings.next_review {
        status["nextReview"] = json!(next_review);
        status["lastReview"] = json!(settings.last_review);
    }
    let (active_run, cooldown_until) =
        super::super::maintenance::active_and_cooldown(&state, project).await?;
    status["activeRun"] = json!(active_run);
    status["cooldownUntil"] = json!(cooldown_until);
    if view.permission_only {
        return Ok(Json(status));
    }
    if view.document.is_some() != view.revision.is_some() {
        return Err(invalid("Choose a document and version to see its repair."));
    }
    if view.document.is_none() {
        // Project-level counts do not expose subjects whose access changed after the review.
        let counts=sqlx::query("SELECT count(*) AS compared,count(result_revision) AS repaired,count(*) FILTER(WHERE model_used) AS calls FROM knowledge_maintenance_reviews WHERE project_id=$1").bind(project).fetch_one(&state.pool).await?;
        status["compared"] = json!(counts.get::<i64, _>("compared"));
        status["repaired"] = json!(counts.get::<i64, _>("repaired"));
        status["modelComparisons"] = json!(counts.get::<i64, _>("calls"));
    }
    let repairs=sqlx::query("SELECT m.id,m.action,m.run_id,m.survivor,m.other_id,m.reason,m.reviewed_revision,m.result_revision,m.undone_revision,r.data->>'title' AS title FROM knowledge_maintenance_reviews m LEFT JOIN resources r ON r.id=m.survivor WHERE m.project_id=$1 AND result_revision IS NOT NULL AND ($2::uuid IS NULL OR $2 IN (m.survivor,m.other_id)) AND ($3::uuid IS NULL OR m.result_revision=$3) ORDER BY m.created_at DESC LIMIT 25")
        .bind(project).bind(view.document).bind(view.revision).fetch_all(&state.pool).await?;
    let viewer = Authority {
        actor_id: user.user_id,
        org_id: settings.org,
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
        "id":r.get::<Uuid,_>("id"),"action":r.get::<Option<String>,_>("action"),"runId":r.get::<Option<Uuid>,_>("run_id"),"survivor":r.get::<Uuid,_>("survivor"),"other":r.get::<Uuid,_>("other_id"),"title":r.get::<Option<String>,_>("title").unwrap_or_else(||"Current guidance".into()),
        "resultRevision":r.get::<Uuid,_>("result_revision"),"reviewedRevision":r.get::<Uuid,_>("reviewed_revision"),"reason":r.get::<String,_>("reason"),"undone":r.get::<Option<Uuid>,_>("undone_revision").is_some()
    })).collect::<Vec<_>>());
    Ok(Json(status))
}

pub(super) async fn update(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
    Query(view): Query<MaintenanceView>,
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
    sqlx::query("INSERT INTO knowledge_maintenance_projects(project_id,granted_by,enabled,comparisons) VALUES($1,$2,$3,$4) ON CONFLICT(project_id) DO UPDATE SET granted_by=EXCLUDED.granted_by,enabled=EXCLUDED.enabled,comparisons=CASE WHEN $5 THEN knowledge_maintenance_projects.comparisons ELSE EXCLUDED.comparisons END")
        .bind(project).bind(user.user_id).bind(input.enabled).bind(input.comparisons).bind(view.permission_only).execute(&mut *tx).await?;
    tx.commit().await?;
    settings(State(state), user, Path(project), Query(view)).await
}

pub(super) async fn run_now(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
) -> AppResult<Json<Value>> {
    let org = authority(&state, &user, project).await?;
    for action in ["approve", "edit", "manage_access"] {
        state
            .authz
            .check(user.user_id, org, project, action)
            .await?;
    }
    let result = super::super::maintenance::request_run_now(&state, project, user.user_id).await?;
    Ok(Json(json!(result)))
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
