//! Transaction-bound organization structure operations shared by UI and agents.
use super::{Authorization, lock_org, name, unused_project_name};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json,
    extract::{Path, State},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UnitInput {
    pub name: String,
    pub parent_id: Option<Uuid>,
}

pub async fn create_unit_in_tx(
    state: &AppState,
    conn: &mut PgConnection,
    actor: Uuid,
    org: Uuid,
    input: UnitInput,
) -> AppResult<Value> {
    lock_org(conn, org).await?;
    state
        .authz
        .check_in_tx(conn, actor, org, org, "manage_org")
        .await?;
    let label = name(&input.name)?;
    if let Some(parent) = input.parent_id {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM business_units WHERE org_id=$1 AND id=$2)",
        )
        .bind(org)
        .bind(parent)
        .fetch_one(&mut *conn)
        .await?;
        if !exists {
            return Err(AppError::NotFound);
        }
    }
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO business_units(id,org_id,parent_id,name) VALUES($1,$2,$3,$4)")
        .bind(id)
        .bind(org)
        .bind(input.parent_id)
        .bind(label)
        .execute(&mut *conn)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$3,'business_unit',$4)")
        .bind(id).bind(org).bind(input.parent_id.unwrap_or(org)).bind(actor).execute(&mut *conn).await?;
    Authorization::bump_in_tx(conn, org, actor, id, "unit.create", json!({"name":label})).await?;
    Ok(json!({"id":id}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RenameInput {
    pub name: String,
    pub expected_version: i64,
}

/// Renaming preserves the resource identity, slug, parent, repository and permissions.
pub async fn rename_in_tx(
    state: &AppState,
    conn: &mut PgConnection,
    actor: Uuid,
    org: Uuid,
    resource: Uuid,
    kind: &str,
    input: RenameInput,
) -> AppResult<Value> {
    let label = name(&input.name)?;
    lock_org(conn, org).await?;
    state
        .authz
        .check_in_tx(conn, actor, org, org, "manage_org")
        .await?;
    let row =
        sqlx::query("SELECT kind,version,COALESCE((SELECT name FROM projects WHERE id=r.id),(SELECT name FROM business_units WHERE id=r.id)) AS name,EXISTS(SELECT 1 FROM projects WHERE id=r.id AND archived_at IS NOT NULL) AS archived FROM resources r WHERE org_id=$1 AND id=$2 FOR UPDATE OF r")
            .bind(org)
            .bind(resource)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(AppError::NotFound)?;
    if !["project", "business_unit"].contains(&kind) || row.get::<String, _>("kind") != kind {
        return Err(AppError::NotFound);
    }
    if input.expected_version != row.get::<i64, _>("version") {
        return Err(AppError::Conflict(
            "This changed since you opened it. Check its current name, then try again.".into(),
        ));
    }
    let previous: String = row.get("name");
    if kind == "project" {
        unused_project_name(conn, org, label, Some(resource)).await?;
    }
    let query = if kind == "project" {
        "UPDATE projects SET name=$3 WHERE org_id=$1 AND id=$2"
    } else {
        "UPDATE business_units SET name=$3 WHERE org_id=$1 AND id=$2"
    };
    sqlx::query(query)
        .bind(org)
        .bind(resource)
        .bind(label)
        .execute(&mut *conn)
        .await?;
    let version: i64 = sqlx::query_scalar("UPDATE resources SET version=version+1,updated_at=now() WHERE org_id=$1 AND id=$2 RETURNING version")
        .bind(org).bind(resource).fetch_one(&mut *conn).await?;
    Authorization::bump_in_tx(
        conn,
        org,
        actor,
        resource,
        "organization.rename",
        json!({"name":label,"previousName":previous,"kind":kind,"version":version}),
    )
    .await?;
    let archived: bool = row.get("archived");
    Ok(
        json!({"id":resource,"version":version,"name":label,"previousName":previous,"kind":kind,"archived":archived}),
    )
}

async fn rename(
    state: AppState,
    actor: Uuid,
    org: Uuid,
    resource: Uuid,
    input: RenameInput,
    kind: &str,
) -> AppResult<Json<Value>> {
    let mut tx = state.pool.begin().await?;
    let result = rename_in_tx(&state, &mut tx, actor, org, resource, kind, input).await?;
    tx.commit().await?;
    Ok(Json(result))
}
pub(super) async fn rename_project(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, resource)): Path<(Uuid, Uuid)>,
    Json(input): Json<RenameInput>,
) -> AppResult<Json<Value>> {
    rename(state, user.user_id, org, resource, input, "project").await
}
pub(super) async fn rename_unit(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, resource)): Path<(Uuid, Uuid)>,
    Json(input): Json<RenameInput>,
) -> AppResult<Json<Value>> {
    rename(state, user.user_id, org, resource, input, "business_unit").await
}
