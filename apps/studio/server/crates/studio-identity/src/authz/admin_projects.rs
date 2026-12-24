use super::{Authorization, lock_org, name, project_name_taken, unused_project_name};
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
#[serde(rename_all = "camelCase")]
pub struct ProjectInput {
    pub name: String,
    pub unit_id: Option<Uuid>,
    pub repository_id: Option<String>,
    // Retained for existing trusted operator scripts, never required by forms.
    pub slug: Option<String>,
    pub backend_tenant_id: Option<String>,
    pub backend_project_id: Option<String>,
}

fn slug(label: &str, id: Uuid) -> String {
    let mut stem = String::new();
    for character in label.chars() {
        if stem.len() >= 64 {
            break;
        }
        if character.is_ascii_alphanumeric() {
            stem.push(character.to_ascii_lowercase());
        } else if !stem.is_empty() && !stem.ends_with('-') {
            stem.push('-');
        }
    }
    let stem = stem.trim_end_matches('-');
    format!(
        "{}-{}",
        if stem.is_empty() { "project" } else { stem },
        id.simple()
    )
}

fn legacy_slug(value: &str) -> AppResult<String> {
    if value.is_empty()
        || value.len() > 100
        || !value.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err(AppError::Invalid(
            "The project slug is not allowed. Use letters, digits, and hyphens.".into(),
        ));
    }
    Ok(value.into())
}

impl ProjectInput {
    fn connection(&self, org: Uuid) -> AppResult<(Option<String>, Option<String>)> {
        match (
            &self.backend_tenant_id,
            &self.backend_project_id,
            self.repository_id.as_deref(),
        ) {
            (None, None, None) => Ok((None, None)),
            (None, None, Some(repository)) => {
                let (tenant, project) =
                    studio_core::project_bindings::resolve_repository(org, repository)?;
                Ok((Some(tenant), Some(project)))
            }
            (Some(tenant), Some(project), None) => {
                let tenant = name(tenant)?;
                let project = name(project)?;
                studio_core::project_bindings::validate(org, tenant, project)?;
                Ok((Some(tenant.into()), Some(project.into())))
            }
            _ => Err(AppError::Invalid(
                "Choose one repository connection.".into(),
            )),
        }
    }
}

pub(super) async fn create(
    State(s): State<AppState>,
    u: CurrentUser,
    Path(org): Path<Uuid>,
    Json(input): Json<ProjectInput>,
) -> AppResult<Json<Value>> {
    studio_core::onboarding::record_actor(Some(u.user_id), Some(org));
    let mut tx = s.pool.begin().await?;
    let prior_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM projects WHERE org_id=$1 AND archived_at IS NULL")
            .bind(org)
            .fetch_one(&mut *tx)
            .await
            .unwrap_or(0);
    let is_first_project = prior_count == 0;
    let result = create_project_in_tx(&s, &mut tx, u.user_id, org, input).await;
    match result {
        Ok(value) => {
            tx.commit().await?;
            let project_id = value["id"].as_str().unwrap_or("");
            tracing::info!(
                target: studio_core::onboarding::LOG_TARGET,
                event = "onboarding.project_created",
                channel = "browser",
                user_id = %u.user_id,
                org_id = %org,
                project_id = %project_id,
                is_first_project,
                outcome = "ok",
                "project created"
            );
            Ok(Json(value))
        }
        Err(error) => {
            let (outcome, error_code) = studio_core::onboarding::classify_error(&error);
            if outcome == "error" {
                tracing::error!(
                    target: studio_core::onboarding::LOG_TARGET,
                    event = "onboarding.project_created",
                    channel = "browser",
                    user_id = %u.user_id,
                    org_id = %org,
                    is_first_project,
                    outcome,
                    error_code,
                    "project creation failed"
                );
            } else {
                tracing::warn!(
                    target: studio_core::onboarding::LOG_TARGET,
                    event = "onboarding.project_created",
                    channel = "browser",
                    user_id = %u.user_id,
                    org_id = %org,
                    is_first_project,
                    outcome,
                    error_code,
                    "project creation rejected"
                );
            }
            Err(error)
        }
    }
}

/// Shared owning operation; the caller controls the transaction and receipt.
pub async fn create_project_in_tx(
    s: &AppState,
    conn: &mut PgConnection,
    actor: Uuid,
    org: Uuid,
    input: ProjectInput,
) -> AppResult<Value> {
    let label = name(&input.name)?;
    let id = Uuid::new_v4();
    let slug = input
        .slug
        .as_deref()
        .map(legacy_slug)
        .transpose()?
        .unwrap_or_else(|| slug(label, id));
    lock_org(conn, org).await?;
    s.authz
        .check_in_tx(conn, actor, org, org, "manage_org")
        .await?;
    if let Some(unit) = input.unit_id {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM business_units WHERE org_id=$1 AND id=$2)",
        )
        .bind(org)
        .bind(unit)
        .fetch_one(&mut *conn)
        .await?;
        if !exists {
            return Err(AppError::NotFound);
        }
    }
    unused_project_name(conn, org, label, None).await?;
    let (tenant, backend_project) = input.connection(org)?;
    sqlx::query("INSERT INTO projects(id,org_id,unit_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,$3,$4,$5,$6,$7)").bind(id).bind(org).bind(input.unit_id).bind(label).bind(slug).bind(&tenant).bind(&backend_project).execute(&mut *conn).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$3,'project',$4)").bind(id).bind(org).bind(input.unit_id.unwrap_or(org)).bind(actor).execute(&mut *conn).await?;
    Authorization::bump_in_tx(
        conn,
        org,
        actor,
        id,
        "project.create",
        json!({"name":label,"executionConfigured":tenant.is_some()}),
    )
    .await?;
    Ok(json!({"id":id,"executionConfigured":tenant.is_some()}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ConnectionInput {
    repository_id: String,
}

pub(super) async fn connect(
    State(s): State<AppState>,
    u: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<ConnectionInput>,
) -> AppResult<Json<Value>> {
    let mut tx = s.pool.begin().await?;
    lock_org(&mut tx, org).await?;
    s.authz
        .check_in_tx(&mut tx, u.user_id, org, org, "manage_org")
        .await?;
    let row = sqlx::query("SELECT backend_tenant_id,backend_project_id FROM projects WHERE org_id=$1 AND id=$2 AND archived_at IS NULL FOR UPDATE").bind(org).bind(project).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let (tenant, backend_project) =
        studio_core::project_bindings::resolve_repository(org, &input.repository_id)?;
    let current: Option<String> = row.get("backend_project_id");
    if let Some(current) = current {
        if current != backend_project
            || row.get::<Option<String>, _>("backend_tenant_id").as_deref() != Some(&tenant)
        {
            return Err(AppError::Conflict(
                "This project is already connected to a different repository.".into(),
            ));
        }
    } else {
        sqlx::query("UPDATE projects SET backend_tenant_id=$3,backend_project_id=$4 WHERE org_id=$1 AND id=$2").bind(org).bind(project).bind(tenant).bind(backend_project).execute(&mut *tx).await?;
        Authorization::bump_in_tx(
            &mut tx,
            org,
            u.user_id,
            project,
            "project.connect",
            json!({"repositoryId":input.repository_id}),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"id":project,"executionConfigured":true})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ArchivedInput {
    archived: bool,
}

/// Archives a project, or restores an archived one. Only `archived_at` changes here: the
/// project's threads, knowledge, slug and grants stay, and team work stops an archived project's
/// running sandboxes by itself (`team_work::delivery_archive`). A project already as asked
/// changes nothing. `lock_org` keeps two archives from taking the last two live projects at once.
pub(super) async fn set_archived(
    State(s): State<AppState>,
    u: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<ArchivedInput>,
) -> AppResult<Json<Value>> {
    let mut tx = s.pool.begin().await?;
    lock_org(&mut tx, org).await?;
    s.authz
        .check_in_tx(&mut tx, u.user_id, org, org, "manage_org")
        .await?;
    let (label, archived): (String, bool) = sqlx::query_as(
        "SELECT name,archived_at IS NOT NULL FROM projects WHERE org_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(org)
    .bind(project)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound)?;
    if archived != input.archived {
        if input.archived {
            let another_live: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE org_id=$1 AND id<>$2 AND archived_at IS NULL)")
                .bind(org).bind(project).fetch_one(&mut *tx).await?;
            if !another_live {
                return Err(AppError::Invalid(
                    "This is the only live project, so it can't be archived. Add or restore another project first.".into(),
                ));
            }
        } else if project_name_taken(&mut tx, org, &label, Some(project)).await? {
            return Err(AppError::Invalid(
                "Another project now uses this name. Rename one of them, then restore this project.".into(),
            ));
        }
        sqlx::query(
            "UPDATE projects SET archived_at=CASE WHEN $3 THEN now() END WHERE org_id=$1 AND id=$2",
        )
        .bind(org)
        .bind(project)
        .bind(input.archived)
        .execute(&mut *tx)
        .await?;
        Authorization::bump_in_tx(
            &mut tx,
            org,
            u.user_id,
            project,
            if input.archived {
                "project.archive"
            } else {
                "project.restore"
            },
            json!({"name":label}),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(Json(
        json!({"id":project,"name":label,"archived":input.archived}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generated_slugs_support_names_and_are_distinct() {
        let first = slug("  Research & Development / 2026  ", Uuid::new_v4());
        assert!(first.starts_with("research-development-2026-"));
        assert!(first.len() <= 100);
        assert!(first.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
        assert_ne!(first, slug("Research & Development / 2026", Uuid::new_v4()));
        assert!(slug("研究", Uuid::new_v4()).starts_with("project-"));
        let input: ProjectInput = serde_json::from_value(json!({"name":"Research"})).unwrap();
        assert_eq!(input.connection(Uuid::new_v4()).unwrap(), (None, None));
    }
}
