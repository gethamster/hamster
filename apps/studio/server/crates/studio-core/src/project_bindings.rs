use crate::credentials::Credentials;
use crate::error::{AppError, AppResult};
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path};
use uuid::Uuid;

fn configured() -> AppResult<HashMap<String, Credentials>> {
    serde_json::from_str(
        &crate::env::var("STUDIO_BACKEND_CREDENTIALS_JSON").unwrap_or_else(|_| "{}".into()),
    )
    .map_err(|_| AppError::Unavailable("Repository connections are unavailable.".into()))
}

fn scoped(organization: Uuid, entries: HashMap<String, Credentials>) -> Vec<(String, Credentials)> {
    entries
        .into_iter()
        .filter(|(_, grant)| grant.organization_id == organization)
        .collect()
}

pub fn repositories(organization: Uuid) -> AppResult<Vec<Value>> {
    let mut result: Vec<Value> = scoped(organization, configured()?)
        .into_iter()
        .filter_map(|(id, grant)| {
            let repository = grant
                .repo
                .as_deref()
                .filter(|repo| !repo.trim().is_empty())?;
            let name = Path::new(repository)
                .file_name()?
                .to_str()?
                .trim_end_matches(".git")
                .replace(['-', '_'], " ");
            Some(json!({"id":id,"name":name}))
        })
        .collect();
    result.sort_by(|a, b| {
        a["name"]
            .as_str()
            .cmp(&b["name"].as_str())
            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });
    Ok(result)
}

pub fn resolve_repository(organization: Uuid, repository: &str) -> AppResult<(String, String)> {
    resolve(organization, repository, configured()?, true)
}

fn resolve(
    organization: Uuid,
    project: &str,
    entries: HashMap<String, Credentials>,
    require_repo: bool,
) -> AppResult<(String, String)> {
    let grant = entries
        .get(project)
        .filter(|grant| grant.organization_id == organization)
        .filter(|grant| !grant.tenant_id.trim().is_empty())
        .filter(|grant| {
            !require_repo
                || grant
                    .repo
                    .as_deref()
                    .is_some_and(|repo| !repo.trim().is_empty())
        })
        .ok_or(AppError::Forbidden)?;
    Ok((grant.tenant_id.clone(), project.to_owned()))
}

pub fn validate(organization: Uuid, tenant: &str, project: &str) -> AppResult<()> {
    let (configured_tenant, _) = resolve(organization, project, configured()?, false)?;
    if configured_tenant != tenant {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

pub fn required(tenant: Option<String>, project: Option<String>) -> AppResult<(String, String)> {
    match (tenant, project) {
        (Some(tenant), Some(project))
            if !tenant.trim().is_empty() && !project.trim().is_empty() =>
        {
            Ok((tenant, project))
        }
        _ => Err(AppError::Invalid(
            "Connect a repository to this project before starting an agent or Run.".into(),
        )),
    }
}

/// The key of this instance's own Signals operator connection in
/// `STUDIO_BACKEND_CREDENTIALS_JSON`, written by the installer or the tenant manager.
pub const INSTANCE_SIGNALS: &str = "system-operations";

/// This instance's own Signals connection: the organization it serves and its tenant.
pub struct InstanceSignals {
    organization: Uuid,
    tenant: String,
}

impl InstanceSignals {
    pub fn configured() -> AppResult<Option<Self>> {
        Ok(configured()?.remove(INSTANCE_SIGNALS).and_then(|grant| {
            (!grant.tenant_id.trim().is_empty()).then_some(Self {
                organization: grant.organization_id,
                tenant: grant.tenant_id,
            })
        }))
    }

    /// A project's telemetry scope: the one its first application credential was issued
    /// under (`stored`); else its explicit binding; else, for a project of the instance's
    /// organization, the instance's tenant and the project's own UUID, so each project is its
    /// own Signals project. With none of them, `required`'s refusal.
    pub fn scope(
        instance: Option<&Self>,
        organization: Uuid,
        project: Uuid,
        stored: Option<(String, String)>,
        tenant: Option<String>,
        backend: Option<String>,
    ) -> AppResult<(String, String)> {
        if let Some(stored) = stored {
            return Ok(stored);
        }
        let derived = instance.filter(|instance| {
            tenant.is_none() && backend.is_none() && instance.organization == organization
        });
        match derived {
            Some(instance) => Ok((instance.tenant.clone(), project.to_string())),
            None => required(tenant, backend),
        }
    }
}

/// A project's binding columns joined with the scope stored for it, as
/// `InstanceSignals::scope` reads them: `backend_tenant_id`, `backend_project_id`,
/// `stored_tenant_id`, `stored_project_id`.
pub const SCOPE_COLUMNS: &str = "p.backend_tenant_id,p.backend_project_id,s.backend_tenant_id AS stored_tenant_id,s.backend_project_id AS stored_project_id FROM projects p LEFT JOIN project_telemetry_scopes s ON s.project_id=p.id";

/// The stored scope of a row selected with `SCOPE_COLUMNS`.
pub fn stored(row: &sqlx::postgres::PgRow) -> Option<(String, String)> {
    use sqlx::Row;
    row.get::<Option<String>, _>("stored_tenant_id")
        .zip(row.get::<Option<String>, _>("stored_project_id"))
}

/// `InstanceSignals::scope` for one project of `organization`, with the instance's
/// configured connection. A project that is not the organization's is not found.
pub async fn telemetry_scope(
    pool: &sqlx::PgPool,
    organization: Uuid,
    project: Uuid,
) -> AppResult<(String, String)> {
    use sqlx::Row;
    let row = sqlx::query(&format!(
        "SELECT {SCOPE_COLUMNS} WHERE p.id=$1 AND p.org_id=$2"
    ))
    .bind(project)
    .bind(organization)
    .fetch_optional(pool)
    .await?
    .ok_or(AppError::NotFound)?;
    let instance = InstanceSignals::configured()?;
    InstanceSignals::scope(
        instance.as_ref(),
        organization,
        project,
        stored(&row),
        row.get("backend_tenant_id"),
        row.get("backend_project_id"),
    )
}

/// Keeps the scope an application credential was just issued under. A project with no
/// binding keeps the scope it has from the instance, so connecting a repository later does
/// not move it away from the credentials already writing there (`project_telemetry_scopes`).
/// Call it only once Signals has issued the credential: a failed attempt keeps nothing.
pub async fn keep_telemetry_scope(
    pool: &sqlx::PgPool,
    project: Uuid,
    tenant: &str,
    backend: &str,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO project_telemetry_scopes(project_id,backend_tenant_id,backend_project_id)
         SELECT id,$2,$3 FROM projects WHERE id=$1 AND backend_project_id IS NULL
         ON CONFLICT DO NOTHING",
    )
    .bind(project)
    .bind(tenant)
    .bind(backend)
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repository_resolution_preserves_organization_scope() {
        let organization = Uuid::new_v4();
        let project = "repository-with-an-opaque-key".to_string();
        let entries = HashMap::from([(
            project.clone(),
            Credentials {
                organization_id: organization,
                tenant_id: "tenant".into(),
                horde_token: None,
                releases_token: None,
                releases_scope: Some(crate::credentials::ReleaseScope {
                    tenant_id: "release-tenant".into(),
                    project_id: "release-project".into(),
                }),
                signals_token: None,
                signals_diagnosis_token: None,
                signals_connection: None,
                repo: Some("/private/repos/welcome".into()),
            },
        )]);
        assert_eq!(
            resolve(organization, &project, entries.clone(), true).unwrap(),
            ("tenant".into(), project.clone())
        );
        assert!(resolve(Uuid::new_v4(), &project, entries, true).is_err());
        assert!(required(None, None).is_err());
        assert!(required(Some("tenant".into()), None).is_err());
    }

    #[test]
    fn a_project_without_a_binding_is_its_own_project_in_the_instance_signals() {
        let (organization, project) = (Uuid::new_v4(), Uuid::new_v4());
        let instance = InstanceSignals {
            organization,
            tenant: "workspace".into(),
        };
        let scope = |instance: Option<&InstanceSignals>, organization, binding: (_, _)| {
            InstanceSignals::scope(instance, organization, project, None, binding.0, binding.1)
        };
        let unbound = (None, None);
        assert_eq!(
            scope(Some(&instance), organization, unbound).unwrap(),
            ("workspace".into(), project.to_string())
        );
        let explicit = (Some("tenant".to_owned()), Some("repository".to_owned()));
        assert_eq!(
            scope(Some(&instance), organization, explicit.clone()).unwrap(),
            ("tenant".into(), "repository".into())
        );
        let kept = ("workspace".to_owned(), project.to_string());
        assert_eq!(
            InstanceSignals::scope(
                None,
                organization,
                project,
                Some(kept.clone()),
                explicit.0,
                explicit.1
            )
            .unwrap(),
            kept,
            "the scope a credential was issued under outlives a later binding"
        );
        let refused = required(None, None).unwrap_err().to_string();
        for (instance, organization) in [(Some(&instance), Uuid::new_v4()), (None, organization)] {
            let error = scope(instance, organization, (None, None)).unwrap_err();
            assert_eq!(error.to_string(), refused);
        }
        let partial = (Some("tenant".to_owned()), None);
        assert!(scope(Some(&instance), organization, partial).is_err());
    }
}
