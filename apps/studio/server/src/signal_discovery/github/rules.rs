//! A rule survives deselection, but only the selected repository under the
//! installation the member approved can produce findings.
use super::{Event, writer};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
    signal_discovery::private,
};
use axum::{
    Json,
    extract::{Path, State},
    response::Response,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgConnection;
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Route {
    Open,
    Push,
    Off,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Routes {
    issues: Route,
    comments: Route,
    pulls: Route,
    reviews: Route,
    failures: Route,
    bugs_only: bool,
}

impl Default for Routes {
    fn default() -> Self {
        Self {
            issues: Route::Open,
            comments: Route::Push,
            pulls: Route::Open,
            reviews: Route::Push,
            failures: Route::Open,
            bugs_only: false,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Rule {
    pub actor: Uuid,
    pub installation: i64,
    name: String,
    enabled: bool,
    routes: Routes,
}

impl Rule {
    pub(super) fn route(&self, event: Event, bug: bool) -> Route {
        if !self.enabled {
            return Route::Off;
        }
        match event {
            Event::Issue if self.routes.bugs_only && !bug => Route::Off,
            Event::Issue => self.routes.issues,
            Event::Comment => self.routes.comments,
            Event::Pull => self.routes.pulls,
            Event::Review => self.routes.reviews,
            Event::Check | Event::Workflow => self.routes.failures,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Selection {
    repository_id: String,
    enabled: bool,
    routes: Routes,
}

// Keep one definition of a connected selection for settings and the receiver.
const CONNECTED: &str = "FROM project_repositories r JOIN github_installations i
    ON i.org_id=r.org_id AND i.installation_id=r.installation_id
    JOIN projects p ON p.id=r.project_id AND p.org_id=r.org_id
    WHERE p.archived_at IS NULL AND NOT EXISTS (
        SELECT 1 FROM our_git_repositories g WHERE g.project_id=p.id AND g.selected
    )";

pub(super) async fn targets(
    pool: &sqlx::PgPool,
    repository: i64,
    installation: i64,
) -> AppResult<Vec<(Uuid, Uuid)>> {
    Ok(sqlx::query_as(&format!(
        "SELECT p.org_id,p.id {CONNECTED}
        AND r.repository_id=$1 AND r.installation_id=$2
        AND p.github_intake -> r.repository_id::text -> 'enabled' = 'true'::jsonb"
    ))
    .bind(repository)
    .bind(installation)
    .fetch_all(pool)
    .await?)
}

pub(super) async fn selected(
    conn: &mut PgConnection,
    org: Uuid,
    project: Uuid,
    repository: i64,
) -> AppResult<Option<(String, i64)>> {
    Ok(sqlx::query_as(&format!(
        "SELECT r.full_name,r.installation_id {CONNECTED}
        AND p.org_id=$1 AND p.id=$2 AND r.repository_id=$3 FOR SHARE OF r,i"
    ))
    .bind(org)
    .bind(project)
    .bind(repository)
    .fetch_optional(conn)
    .await?)
}

type Rules = BTreeMap<String, Rule>;

pub(super) async fn locked(conn: &mut PgConnection, org: Uuid, project: Uuid) -> AppResult<Rules> {
    let rules: sqlx::types::Json<Rules> = sqlx::query_scalar(
        "SELECT github_intake FROM projects WHERE org_id=$1 AND id=$2 AND archived_at IS NULL FOR UPDATE")
        .bind(org).bind(project).fetch_optional(conn).await?.ok_or(AppError::NotFound)?;
    Ok(rules.0)
}

pub(in crate::signal_discovery) async fn read(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    view(&state, user.user_id, org, project).await
}

pub(crate) async fn view(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> AppResult<Response> {
    state.authz.check(actor, org, project, "read").await?;
    let can_manage = state
        .authz
        .check(actor, org, project, "manage_access")
        .await
        .is_ok();
    let sqlx::types::Json(mut rules): sqlx::types::Json<Rules> = sqlx::query_scalar(
        "SELECT github_intake FROM projects WHERE org_id=$1 AND id=$2 AND archived_at IS NULL",
    )
    .bind(org)
    .bind(project)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::NotFound)?;
    let connected: Vec<(String, String, i64)> = sqlx::query_as(&format!(
        "SELECT r.repository_id::text,r.full_name,r.installation_id {CONNECTED}
         AND p.org_id=$1 AND p.id=$2 ORDER BY r.full_name"
    ))
    .bind(org)
    .bind(project)
    .fetch_all(&state.pool)
    .await?;
    let mut repositories = Vec::new();
    for (id, name, installation) in connected {
        let rule = rules.remove(&id);
        let enabled = rule
            .as_ref()
            .is_some_and(|r| r.enabled && r.installation == installation);
        repositories.push(
            json!({"repositoryId":id,"name":name,"enabled":enabled,"paused":false,
            "routes":rule.map(|r|r.routes).unwrap_or_default()}),
        );
    }
    for (id, rule) in rules {
        if rule.enabled {
            repositories.push(json!({"repositoryId":id,"name":rule.name,"enabled":true,
                "paused":true,"routes":rule.routes}));
        }
    }
    Ok(private(
        json!({"canManage":can_manage,"repositories":repositories}),
    ))
}

pub(in crate::signal_discovery) async fn save(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Selection>,
) -> AppResult<Response> {
    update(&state, user.user_id, org, project, input).await?;
    view(&state, user.user_id, org, project).await
}

pub(crate) async fn update(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    input: Selection,
) -> AppResult<()> {
    state
        .authz
        .check(actor, org, project, "manage_access")
        .await?;
    let id = input
        .repository_id
        .parse::<i64>()
        .map_err(|_| AppError::NotFound)?;
    if input.enabled {
        writer(state,org,project).await.map_err(|_|AppError::Conflict(
            "GitHub intake needs a Signals grant for this project. Ask your operator to configure it.".into()
        ))?;
    }
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, org, project, "manage_access")
        .await?;
    let mut rules = locked(&mut tx, org, project).await?;
    let key = id.to_string();
    let previous = rules.remove(&key);
    let (name, installation) = match selected(&mut tx, org, project, id).await? {
        Some(selection) => selection,
        None if !input.enabled => previous
            .as_ref()
            .map(|r| (r.name.clone(), r.installation))
            .ok_or(AppError::NotFound)?,
        None => return Err(AppError::NotFound),
    };
    if input.enabled {
        state
            .authz
            .check_in_tx(&mut tx, actor, org, project, "create")
            .await?;
    }
    // Saving enabled routes delegates future Threads and comments to the editor.
    let owner = previous
        .filter(|r| !input.enabled && r.enabled && r.installation == installation)
        .map_or(actor, |r| r.actor);
    rules.insert(
        key,
        Rule {
            actor: owner,
            installation,
            name,
            enabled: input.enabled,
            routes: input.routes,
        },
    );
    sqlx::query("UPDATE projects SET github_intake=$2 WHERE id=$1")
        .bind(project)
        .bind(sqlx::types::Json(rules))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}
