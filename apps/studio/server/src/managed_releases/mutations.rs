use super::*;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::Component};

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Mode {
    Disabled,
    BuildOnly,
    Publish,
    Deploy,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Input {
    mode: Mode,
    recipe: String,
    platform: String,
    required_checks: Vec<String>,
    expected_revision: u64,
    #[serde(default)]
    environment: String,
    #[serde(default)]
    publication_method: PublicationMethod,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "snake_case")]
enum PublicationMethod {
    #[default]
    Destination,
    Recipe,
}

fn compact(mut value: Value) -> Value {
    if let Some(map) = value.as_object_mut() {
        map.retain(|_, value| value != &json!({}));
    }
    value
}

impl Input {
    fn validate(&self) -> AppResult<()> {
        if self.environment.len() > 128
            || !self
                .environment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            || self.expected_revision >= i64::MAX as u64
            || self.recipe.is_empty()
            || self.recipe.len() > 1024
            || self.recipe.chars().any(char::is_control)
            || !std::path::Path::new(&self.recipe)
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            || self.platform.is_empty()
            || self.platform.len() > 64
            || !self
                .platform
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"/_-".contains(&byte))
            || (self.required_checks.is_empty()
                && !matches!(self.mode, Mode::Publish | Mode::Disabled))
            || self.required_checks.len() > 64
            || self.required_checks.iter().collect::<BTreeSet<_>>().len()
                != self.required_checks.len()
            || self.required_checks.iter().any(|check| {
                check.is_empty() || check.len() > 256 || check.chars().any(char::is_control)
            })
        {
            return Err(AppError::Invalid("Provide a source-controlled recipe, platform, required checks, and current revision.".into()));
        }
        Ok(())
    }
}

pub(super) async fn save(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Query(query): Query<RepositoryQuery>,
    Json(input): Json<Input>,
) -> AppResult<Json<Value>> {
    input.validate()?;
    let resolution = resolve(&state, &user, org, project, &query).await?;
    let (client, scope) = resolution.configured(org)?.ok_or_else(unavailable)?;
    if !client.configuration_editable {
        return Err(AppError::Forbidden);
    }
    let mut configuration = client.get("configuration").await?;
    let creating = configuration.is_null();
    if creating {
        if input.expected_revision != 0 {
            return Err(AppError::Conflict(
                "Release settings changed. Reload before saving.".into(),
            ));
        }
        let source = selected_source(&state, org, project, scope.repository_id.as_deref())
            .await?
            .ok_or_else(|| {
                AppError::Invalid(
                    "Choose the repository whose Releases settings you want to configure.".into(),
                )
            })?;
        configuration = json!({"revision":0,"source":{
            "provider":source["provider"],"tenant_id":client.tenant,"project_id":client.project,
            "repository_id":source["repositoryId"],"remote":source["remote"],"branch":source["branch"],
            "credential_env":null,"credential_broker":"studio"
        }});
    }
    if let Some(repository) = &scope.repository_id
        && configuration["source"]["repository_id"] != repository.as_str()
    {
        return Err(AppError::Conflict(
            "The configured release source does not match the repository.".into(),
        ));
    }
    if configuration["revision"].as_u64() != Some(input.expected_revision) {
        return Err(AppError::Conflict(
            "Release settings changed. Reload before saving.".into(),
        ));
    }
    if matches!(input.mode, Mode::Publish | Mode::Deploy)
        && matches!(input.publication_method, PublicationMethod::Destination)
        && client.get("capabilities").await?["publication"] != true
    {
        return Err(AppError::Invalid(
            "Configure an artifact destination before enabling publication.".into(),
        ));
    }
    let project = scope.credentials_project_id;
    let (variables, secrets, publication, deployment) = if matches!(input.mode, Mode::Disabled) {
        (
            configuration
                .get("variables")
                .cloned()
                .unwrap_or_else(|| json!({})),
            configuration
                .get("secrets")
                .cloned()
                .unwrap_or_else(|| json!({})),
            configuration
                .get("publication")
                .cloned()
                .unwrap_or(Value::Null),
            configuration
                .get("deployment")
                .cloned()
                .unwrap_or(Value::Null),
        )
    } else {
        let mut tx = state.pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .execute(&mut *tx)
            .await?;
        let variables =
            json!(crate::variables::build_snapshot(&mut tx, project, &input.environment).await?);
        let secrets =
            crate::variables::build_secrets_snapshot(&mut tx, project, &input.environment).await?;
        let publication = if matches!(input.mode, Mode::Publish | Mode::Deploy)
            && matches!(input.publication_method, PublicationMethod::Recipe)
        {
            compact(
                crate::variables::binding_snapshot(
                    &mut tx,
                    project,
                    &input.environment,
                    "publication",
                )
                .await?,
            )
        } else {
            Value::Null
        };
        let deployment = if matches!(input.mode, Mode::Deploy) {
            compact(
                crate::variables::binding_snapshot(
                    &mut tx,
                    project,
                    &input.environment,
                    "deployment",
                )
                .await?,
            )
        } else {
            Value::Null
        };
        tx.commit().await?;
        (variables, secrets, publication, deployment)
    };
    let mode = serde_json::to_value(&input.mode).map_err(|e| AppError::Internal(e.into()))?;
    if !creating
        && configuration["mode"] == mode
        && configuration["recipe"] == json!(input.recipe)
        && configuration["platform"] == json!(input.platform)
        && configuration["required_checks"] == json!(input.required_checks)
        && configuration["environment"].as_str().unwrap_or("") == input.environment
        && configuration
            .get("variables")
            .cloned()
            .unwrap_or_else(|| json!({}))
            == variables
        && configuration
            .get("secrets")
            .cloned()
            .unwrap_or_else(|| json!({}))
            == secrets
        && configuration.get("publication").unwrap_or(&Value::Null) == &publication
        && configuration.get("deployment").unwrap_or(&Value::Null) == &deployment
    {
        return Ok(Json(projection(&configuration)));
    }
    if !input.environment.is_empty() {
        configuration["environment"] = json!(input.environment);
    } else {
        configuration
            .as_object_mut()
            .expect("configuration object")
            .remove("environment");
    }
    if variables != json!({}) {
        configuration["variables"] = variables;
    } else {
        configuration
            .as_object_mut()
            .expect("configuration object")
            .remove("variables");
    }
    if secrets != json!({}) {
        configuration["secrets"] = secrets;
    } else {
        configuration
            .as_object_mut()
            .expect("configuration object")
            .remove("secrets");
    }
    for (name, value) in [("publication", publication), ("deployment", deployment)] {
        if value.is_null() {
            configuration
                .as_object_mut()
                .expect("configuration object")
                .remove(name);
        } else {
            configuration[name] = value;
        }
    }
    configuration["mode"] = mode;
    configuration["recipe"] = json!(input.recipe);
    configuration["platform"] = json!(input.platform);
    configuration["required_checks"] = json!(input.required_checks);
    configuration["revision"] = json!(input.expected_revision + 1);
    // Record the authorized intent before the external write. The source and
    // its credential reference stay exactly as read from the owning service.
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, user.user_id, org, org, "manage_org")
        .await?;
    crate::authz::Authorization::bump_in_tx(&mut tx, org, user.user_id, project, "project.release.configure_requested", json!({"revision":input.expected_revision + 1,"mode":input.mode,"recipe":input.recipe,"platform":input.platform,"requiredChecks":input.required_checks,"environment":input.environment})).await?;
    tx.commit().await?;
    client.configure(&configuration).await?;
    Ok(Json(projection(&configuration)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn build_settings_reject_unsafe_recipes_and_source_overrides() {
        let mut value = json!({"mode":"build_only","recipe":"ci/release.json","platform":"linux/amd64","requiredChecks":["test"],"expectedRevision":1});
        assert!(
            serde_json::from_value::<Input>(value.clone())
                .unwrap()
                .validate()
                .is_ok()
        );
        value["requiredChecks"] = json!([]);
        assert!(
            serde_json::from_value::<Input>(value.clone())
                .unwrap()
                .validate()
                .is_err()
        );
        value["requiredChecks"] = json!(["test"]);
        value["recipe"] = json!("../release.json");
        assert!(
            serde_json::from_value::<Input>(value.clone())
                .unwrap()
                .validate()
                .is_err()
        );
        value["recipe"] = json!("ci/release.json");
        value["source"] = json!({"credential_env":"OTHER_PROJECT_SECRET"});
        assert!(serde_json::from_value::<Input>(value).is_err());
    }
}
