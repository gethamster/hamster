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

    /// A project's telemetry scope: its explicit binding when it has one; otherwise, for a
    /// project of the instance's organization, the instance's tenant and the project's own
    /// UUID, so each project is its own Signals project. With neither, `required`'s refusal.
    pub fn scope(
        instance: Option<&Self>,
        organization: Uuid,
        project: Uuid,
        tenant: Option<String>,
        backend: Option<String>,
    ) -> AppResult<(String, String)> {
        let derived = instance.filter(|instance| {
            tenant.is_none() && backend.is_none() && instance.organization == organization
        });
        match derived {
            Some(instance) => Ok((instance.tenant.clone(), project.to_string())),
            None => required(tenant, backend),
        }
    }
}

/// `InstanceSignals::scope` with the instance's configured connection.
pub fn telemetry_scope(
    organization: Uuid,
    project: Uuid,
    tenant: Option<String>,
    backend: Option<String>,
) -> AppResult<(String, String)> {
    let instance = InstanceSignals::configured()?;
    InstanceSignals::scope(instance.as_ref(), organization, project, tenant, backend)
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
            InstanceSignals::scope(instance, organization, project, binding.0, binding.1)
        };
        let unbound = (None, None);
        assert_eq!(
            scope(Some(&instance), organization, unbound).unwrap(),
            ("workspace".into(), project.to_string())
        );
        let explicit = (Some("tenant".to_owned()), Some("repository".to_owned()));
        assert_eq!(
            scope(Some(&instance), organization, explicit).unwrap(),
            ("tenant".into(), "repository".into())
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
