//! Network and build connections share provider identity without using OpenShell.
use super::*;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, header},
    routing::get,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/infrastructure/{kind}", get(list).post(save))
        .route(
            "/api/v1/infrastructure/builds/{id}",
            axum::routing::put(update_capacity),
        )
        .route(
            "/api/v1/infrastructure/{kind}/{id}/revoke",
            axum::routing::post(revoke),
        )
        .route(
            "/api/v1/organizations/{org}/projects/{project}/build-connection",
            get(selection).put(select),
        )
        .route(
            "/internal/managed-releases/{tenant}/{project}/execution",
            get(execution),
        )
        .layer(axum::extract::DefaultBodyLimit::max(65_536))
}
fn library(kind: &str) -> AppResult<&'static str> {
    match kind {
        "networks" => Ok("tailcat"),
        "builds" => Ok("dagger"),
        _ => Err(AppError::NotFound),
    }
}
async fn admin(state: &AppState, user: &CurrentUser) -> AppResult<()> {
    if !instance_admin(state, user).await? {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
async fn list(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(kind): Path<String>,
) -> AppResult<Json<Value>> {
    admin(&state, &user).await?;
    let rows = sqlx::query("SELECT * FROM provider_connections WHERE tenant_id=$1 AND library_id=$2 AND state<>'revoked' ORDER BY label,id")
        .bind(tenant()?).bind(library(&kind)?).fetch_all(&state.pool).await?;
    Ok(Json(
        json!({"connections":rows.iter().map(|row|repository::projection(row,true)).collect::<Vec<_>>()}),
    ))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    operation_id: Uuid,
    name: String,
    configuration: Value,
    #[serde(default)]
    secrets: Value,
    #[serde(default)]
    projects: Vec<Uuid>,
}
fn configuration(kind: &str, value: &Value) -> AppResult<()> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid("Provide connection settings."))?;
    let allowed: &[&str] = if kind == "networks" {
        &[]
    } else {
        &[
            "concurrency",
            "platforms",
            "network",
            "daggerPort",
            "nativePort",
            "sshUser",
            "sshHostAlias",
            "workRoot",
            "workerPath",
            "workerSha256",
            "adapter",
            "adapterSha256",
            "nativeCache",
        ]
    };
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid("Unknown connection setting."));
    }
    if kind == "builds" {
        validate_capacity(value)?;
        Uuid::parse_str(value["network"].as_str().unwrap_or(""))
            .map_err(|_| invalid("Choose a Network."))?;
        if !value["daggerPort"]
            .as_u64()
            .is_some_and(|p| (1..=65535).contains(&p))
        {
            return Err(invalid("Enter a Dagger port."));
        }
        if let Some(port) = value.get("nativePort") {
            if !port.as_u64().is_some_and(|p| (1..=65535).contains(&p)) {
                return Err(invalid("Enter a native SSH port."));
            }
            for field in [
                "sshUser",
                "sshHostAlias",
                "workRoot",
                "workerPath",
                "workerSha256",
                "adapter",
                "adapterSha256",
                "nativeCache",
            ] {
                let text = value[field]
                    .as_str()
                    .filter(|v| {
                        !v.is_empty() && v.len() <= 1024 && !v.chars().any(char::is_control)
                    })
                    .ok_or_else(|| invalid(format!("Provide {field}.")))?;
                if matches!(field, "workRoot" | "workerPath" | "adapter" | "nativeCache")
                    && (!text.starts_with('/') || text.split('/').any(|part| part == ".."))
                {
                    return Err(invalid("Use absolute native worker paths."));
                }
                if field.ends_with("Sha256")
                    && (text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()))
                {
                    return Err(invalid("Pin the native executable digest."));
                }
            }
        }
    }
    Ok(())
}
fn platforms(config: &Value) -> Vec<String> {
    config
        .get("platforms")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_else(|| {
            let mut values = vec!["linux/amd64".to_owned()];
            if config.get("nativePort").is_some() {
                values.push("darwin/arm64".to_owned());
            }
            values
        })
}
fn validate_capacity(config: &Value) -> AppResult<()> {
    if config
        .get("concurrency")
        .is_some_and(|value| !value.as_u64().is_some_and(|n| (1..=32).contains(&n)))
    {
        return Err(invalid("Choose between 1 and 32 concurrent jobs."));
    }
    if let Some(values) = config.get("platforms") {
        let values = values
            .as_array()
            .ok_or_else(|| invalid("Choose supported target platforms."))?;
        if values.is_empty()
            || values.len() > 3
            || values.iter().any(|value| {
                !matches!(
                    value.as_str(),
                    Some("linux/amd64" | "linux/arm64" | "darwin/arm64")
                ) || value == "darwin/arm64" && config.get("nativePort").is_none()
            })
            || values
                .iter()
                .enumerate()
                .any(|(index, value)| values[..index].contains(value))
        {
            return Err(invalid(
                "Choose each supported target once; macOS requires a native worker.",
            ));
        }
    }
    Ok(())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Capacity {
    revision: i64,
    concurrency: u8,
    platforms: Vec<String>,
}
async fn update_capacity(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(input): Json<Capacity>,
) -> AppResult<Json<Value>> {
    admin(&state, &user).await?;
    let _guard = mutations::guard().await?;
    let row = sqlx::query("SELECT * FROM provider_connections WHERE id=$1 AND tenant_id=$2 AND library_id='dagger' AND scope='instance' AND state='active' AND revision=$3")
        .bind(id).bind(tenant()?).bind(input.revision).fetch_optional(&state.pool).await?
        .ok_or_else(|| AppError::Conflict("The connection changed. Reload Settings.".into()))?;
    let mut config: Value = row.get("public_config");
    config["concurrency"] = json!(input.concurrency);
    config["platforms"] = json!(input.platforms);
    configuration("builds", &config)?;
    let row = sqlx::query("UPDATE provider_connections SET public_config=$4,revision=revision+1,updated_at=now() WHERE id=$1 AND tenant_id=$2 AND revision=$3 RETURNING *")
        .bind(id).bind(tenant()?).bind(input.revision).bind(config).fetch_optional(&state.pool).await?
        .ok_or_else(|| AppError::Conflict("The connection changed. Reload Settings.".into()))?;
    Ok(Json(repository::projection(&row, true)))
}
fn secret_input(kind: &str, value: &Value, native: bool) -> AppResult<()> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid("Provide connection credentials."))?;
    if kind == "networks" {
        if object.len() != 2
            || !value["address"].as_str().is_some_and(|s| {
                s.starts_with("tc")
                    && s.len() < 8192
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            })
            || !value["client_key"].is_object()
        {
            return Err(invalid("Provide a Tailcat address and client key JSON."));
        }
    } else if native {
        if object.len() != 2
            || !["ssh_key", "known_hosts"].iter().all(|k| {
                value[*k]
                    .as_str()
                    .is_some_and(|s| !s.is_empty() && s.len() < 65536)
            })
        {
            return Err(invalid(
                "Provide the SSH private key and known-hosts entry.",
            ));
        }
    } else if !object.is_empty() {
        return Err(invalid("Dagger credentials belong to its Network."));
    }
    Ok(())
}
async fn save(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(kind): Path<String>,
    Json(input): Json<Input>,
) -> AppResult<Json<Value>> {
    admin(&state, &user).await?;
    let library = library(&kind)?;
    configuration(&kind, &input.configuration)?;
    secret_input(
        &kind,
        &input.secrets,
        input.configuration.get("nativePort").is_some(),
    )?;
    if input.name.trim().is_empty() || input.name.len() > 120 {
        return Err(invalid("Enter a connection name."));
    }
    if input.projects.len() > 1024
        || input
            .projects
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != input.projects.len()
        || kind == "networks" && !input.projects.is_empty()
    {
        return Err(invalid("Choose each project once."));
    }
    let _guard = mutations::guard().await?;
    if let Some(row) = sqlx::query("SELECT * FROM provider_connections WHERE id=$1")
        .bind(input.operation_id)
        .fetch_optional(&state.pool)
        .await?
    {
        let allowed: Vec<Uuid> = sqlx::query_scalar("SELECT project_id FROM build_connection_projects WHERE connection_id=$1 ORDER BY project_id")
            .bind(input.operation_id).fetch_all(&state.pool).await?;
        let mut expected = input.projects.clone();
        expected.sort_unstable();
        if allowed == expected
            && row.get::<String, _>("tenant_id") == tenant()?
            && row.get::<Option<Uuid>, _>("created_by") == Some(user.user_id)
            && row.get::<String, _>("library_id") == library
            && row.get::<String, _>("label") == input.name.trim()
            && row.get::<Value, _>("public_config") == input.configuration
            && row.get::<String, _>("state") == "active"
        {
            return Ok(Json(repository::projection(&row, true)));
        }
        return Err(AppError::Conflict(
            "This request already saved a different connection. Reload Settings.".into(),
        ));
    }
    if kind == "builds" {
        let network = Uuid::parse_str(input.configuration["network"].as_str().unwrap())
            .map_err(|_| AppError::Forbidden)?;
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM provider_connections WHERE id=$1 AND tenant_id=$2 AND library_id='tailcat' AND scope='instance' AND state='active')").bind(network).bind(tenant()?).fetch_one(&state.pool).await?;
        if !exists {
            return Err(invalid("The selected Network is unavailable."));
        }
    }
    for project in &input.projects {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND archived_at IS NULL)",
        )
        .bind(project)
        .fetch_one(&state.pool)
        .await?;
        if !exists {
            return Err(invalid("Choose an active project."));
        }
    }
    if input.secrets.to_string().len() > 60_000 {
        return Err(invalid(
            "Connection credentials exceed 60 KB. Use a smaller key file.",
        ));
    }
    // The existing secret owner stores opaque references, never key bytes in PostgreSQL.
    let reference = if kind == "networks" || input.configuration.get("nativePort").is_some() {
        Some(
            crate::variables::secret_store::store(
                input.operation_id,
                Uuid::new_v4(),
                &input.secrets.to_string(),
            )
            .await?,
        )
    } else {
        None
    };
    let mut tx = state.pool.begin().await?;
    let row=sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,created_by,label,provider_name,profile_name,public_config,state,secret_reference) VALUES($1,$2,$3,'connection',$3,'instance',$4,$5,$6,'',$7,'active',$8) RETURNING *")
        .bind(input.operation_id).bind(tenant()?).bind(library).bind(user.user_id).bind(input.name.trim())
        .bind(format!("system-connection-{}",input.operation_id.simple())).bind(input.configuration).bind(reference).fetch_one(&mut *tx).await?;
    for project in input.projects {
        sqlx::query(
            "INSERT INTO build_connection_projects(connection_id,project_id) VALUES($1,$2)",
        )
        .bind(input.operation_id)
        .bind(project)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Json(repository::projection(&row, true)))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revision {
    revision: i64,
}
async fn revoke(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((kind, id)): Path<(String, Uuid)>,
    Json(input): Json<Revision>,
) -> AppResult<Json<Value>> {
    admin(&state, &user).await?;
    let _guard = mutations::guard().await?;
    let reference: Option<String> = sqlx::query_scalar("SELECT secret_reference FROM provider_connections WHERE id=$1 AND tenant_id=$2 AND library_id=$3 AND revision=$4")
        .bind(id).bind(tenant()?).bind(library(&kind)?).bind(input.revision).fetch_optional(&state.pool).await?
        .ok_or_else(|| AppError::Conflict("The connection changed. Reload Settings.".into()))?;
    if let Some(reference) = reference {
        crate::variables::secret_store::revoke(id, &reference).await?;
    }
    let row=sqlx::query("UPDATE provider_connections SET state='revoked',revision=revision+1,updated_at=now() WHERE id=$1 AND tenant_id=$2 AND library_id=$3 AND revision=$4 RETURNING *")
        .bind(id).bind(tenant()?).bind(library(&kind)?).bind(input.revision).fetch_optional(&state.pool).await?.ok_or_else(||AppError::Conflict("The connection changed. Reload Settings.".into()))?;
    Ok(Json(repository::projection(&row, true)))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Selection {
    #[serde(default, deserialize_with = "selected_connection")]
    connection_id: Option<Option<Uuid>>,
    #[serde(default, deserialize_with = "selected_connections")]
    connection_ids: Option<Vec<Uuid>>,
}
fn selected_connections<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<Uuid>>, D::Error> {
    Vec::<Uuid>::deserialize(deserializer).map(Some)
}
fn selected_connection<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<Uuid>>, D::Error> {
    Option::<Uuid>::deserialize(deserializer).map(Some)
}
impl Selection {
    fn ids(&self) -> AppResult<Vec<Uuid>> {
        if self.connection_ids.is_some() && self.connection_id.is_some() {
            return Err(invalid("Use connectionIds or connectionId, not both."));
        }
        let ids = self
            .connection_ids
            .clone()
            .unwrap_or_else(|| self.connection_id.flatten().into_iter().collect());
        if ids.len() > 32
            || ids.iter().collect::<std::collections::BTreeSet<_>>().len() != ids.len()
        {
            return Err(invalid(
                "Choose each build provider once, up to 32 providers.",
            ));
        }
        Ok(ids)
    }
}
async fn selected_ids(pool: &sqlx::PgPool, project: Uuid) -> AppResult<Vec<Uuid>> {
    let first: Option<Uuid> = sqlx::query_scalar(
        "SELECT connection_id FROM project_build_connections WHERE project_id=$1",
    )
    .bind(project)
    .fetch_optional(pool)
    .await?;
    let Some(first) = first else {
        return Ok(Vec::new());
    };
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT connection_id FROM project_build_candidates WHERE project_id=$1 ORDER BY position",
    )
    .bind(project)
    .fetch_all(pool)
    .await?;
    // A previous Studio can still update the single selection during a rolling upgrade.
    Ok(if ids.first() == Some(&first) {
        ids
    } else {
        vec![first]
    })
}
async fn project_access(
    state: &AppState,
    user: &CurrentUser,
    org: Uuid,
    project: Uuid,
) -> AppResult<()> {
    state
        .authz
        .check(user.user_id, org, org, "manage_org")
        .await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2 AND archived_at IS NULL)",
    )
    .bind(project)
    .bind(org)
    .fetch_one(&state.pool)
    .await?;
    if !exists {
        return Err(AppError::NotFound);
    }
    Ok(())
}
async fn selection(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    project_access(&state, &user, org, project).await?;
    let rows=sqlx::query("SELECT p.id,p.label,p.state FROM provider_connections p JOIN build_connection_projects a ON a.connection_id=p.id WHERE a.project_id=$1 AND p.tenant_id=$2 AND p.library_id='dagger' ORDER BY p.label,p.id").bind(project).bind(tenant()?).fetch_all(&state.pool).await?;
    let ids = selected_ids(&state.pool, project).await?;
    Ok(Json(
        json!({"connectionId":ids.first(),"connectionIds":ids,"connections":rows.iter().map(|r|json!({"id":r.get::<Uuid,_>("id"),"name":r.get::<String,_>("label"),"state":r.get::<String,_>("state")})).collect::<Vec<_>>()}),
    ))
}
async fn select(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Selection>,
) -> AppResult<Json<Value>> {
    project_access(&state, &user, org, project).await?;
    let ids = input.ids()?;
    let mut tx = state.pool.begin().await?;
    // Serialize edits for this project, including an initially empty pool.
    sqlx::query("SELECT id FROM projects WHERE id=$1 FOR UPDATE")
        .bind(project)
        .fetch_one(&mut *tx)
        .await?;
    let previous = if input.connection_ids.is_some() {
        selected_ids(&state.pool, project).await?
    } else {
        Vec::new()
    };
    for id in &ids {
        let allowed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM build_connection_projects a JOIN provider_connections p ON p.id=a.connection_id WHERE a.project_id=$1 AND p.id=$2 AND p.tenant_id=$3 AND p.library_id='dagger' AND p.scope='instance' AND (p.state='active' OR p.id=ANY($4)))").bind(project).bind(id).bind(tenant()?).bind(&previous).fetch_one(&mut *tx).await?;
        if !allowed {
            return Err(AppError::Forbidden);
        }
    }
    sqlx::query("DELETE FROM project_build_candidates WHERE project_id=$1")
        .bind(project)
        .execute(&mut *tx)
        .await?;
    if let Some(id) = ids.first() {
        sqlx::query("INSERT INTO project_build_connections(project_id,connection_id,updated_by) VALUES($1,$2,$3) ON CONFLICT(project_id) DO UPDATE SET connection_id=$2,updated_by=$3,updated_at=now()")
            .bind(project).bind(id).bind(user.user_id).execute(&mut *tx).await?;
        for (position, id) in ids.iter().enumerate() {
            sqlx::query("INSERT INTO project_build_candidates(project_id,connection_id,position) VALUES($1,$2,$3)")
                .bind(project).bind(id).bind(position as i32).execute(&mut *tx).await?;
        }
    } else {
        sqlx::query("DELETE FROM project_build_connections WHERE project_id=$1")
            .bind(project)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    selection(State(state), user, Path((org, project))).await
}
async fn execution(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, backend)): Path<(String, String)>,
) -> AppResult<impl axum::response::IntoResponse> {
    let scope = crate::managed_releases::source_credentials::authorize_source_service(
        &state, &tenant_id, &backend, &headers, true,
    )
    .await?;
    let answer = execution_connections(&state, scope.project).await;
    // Releases sees only the status, and a 503 here stops every dependency preparation of
    // the project, so the reason is logged where an operator reads it.
    if let Err(error) = &answer {
        tracing::warn!(
            tenant = %tenant_id,
            backend = %backend,
            project = %scope.project,
            %error,
            "Build execution connections could not be read"
        );
    }
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(answer?)))
}
async fn execution_connections(state: &AppState, project: Uuid) -> AppResult<Value> {
    let ids = selected_ids(&state.pool, project).await?;
    if ids.is_empty() {
        return Ok(Value::Null);
    }
    let mut connections = Vec::new();
    for id in ids {
        let row = sqlx::query("SELECT p.* FROM provider_connections p JOIN build_connection_projects a ON a.connection_id=p.id WHERE p.id=$1 AND a.project_id=$2 AND p.tenant_id=$3 AND p.library_id='dagger' AND p.scope='instance' AND p.state='active'")
            .bind(id).bind(project).bind(tenant()?).fetch_optional(&state.pool).await?;
        let Some(row) = row else {
            continue;
        };
        if let Some(candidate) = execution_candidate(state, &row).await? {
            connections.push(candidate);
        }
    }
    let mut response = connections.first().cloned().unwrap_or_else(|| json!({}));
    response["connections"] = json!(connections);
    Ok(response)
}
async fn execution_candidate(
    state: &AppState,
    row: &sqlx::postgres::PgRow,
) -> AppResult<Option<Value>> {
    let config: Value = row.get("public_config");
    let network_id = Uuid::parse_str(config["network"].as_str().unwrap_or(""))
        .map_err(|_| AppError::Forbidden)?;
    let network=sqlx::query("SELECT * FROM provider_connections WHERE id=$1 AND tenant_id=$2 AND library_id='tailcat' AND state='active'").bind(network_id).bind(tenant()?).fetch_optional(&state.pool).await?;
    let Some(network) = network else {
        return Ok(None);
    };
    let secret = |id, reference: String| async move {
        crate::variables::secret_store::read(id, &reference).await
    };
    let network_secret: Value =
        serde_json::from_str(&secret(network_id, network.get("secret_reference")).await?)
            .map_err(|_| AppError::Forbidden)?;
    let native = if config.get("nativePort").is_some() {
        let keys: Value =
            serde_json::from_str(&secret(row.get("id"), row.get("secret_reference")).await?)
                .map_err(|_| AppError::Forbidden)?;
        json!({"port":config["nativePort"],"ssh_user":config["sshUser"],"ssh_host_alias":config["sshHostAlias"],"work_root":config["workRoot"],"worker_path":config["workerPath"],"worker_sha256":config["workerSha256"],"dagger":config["adapter"],"adapter_sha256":config["adapterSha256"],"engine":format!("native://{}",config["nativeCache"].as_str().unwrap_or("")),"ssh_key":keys["ssh_key"],"known_hosts":keys["known_hosts"]})
    } else {
        Value::Null
    };
    let address = network_secret["address"]
        .as_str()
        .ok_or(AppError::Forbidden)?;
    let capacity_key = format!("{:x}", Sha256::digest(address.as_bytes()));
    Ok(Some(
        json!({"binding":format!("{}:{}:{}:{}",row.get::<Uuid,_>("id"),row.get::<i64, _>("revision"),network_id,network.get::<i64,_>("revision")),"capacity_key":capacity_key,"concurrency":config.get("concurrency").and_then(Value::as_u64).unwrap_or(1),"platforms":platforms(&config),"network":network_secret,"dagger":{"port":config["daggerPort"]},"native":native}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn network_secrets_and_native_paths_are_bounded() {
        assert!(configuration("networks", &json!({})).is_ok());
        assert!(configuration("networks", &json!({"address":"secret"})).is_err());
        assert!(
            secret_input(
                "networks",
                &json!({"address":"tcExample_123", "client_key":{}}),
                false
            )
            .is_ok()
        );
        assert!(
            secret_input(
                "networks",
                &json!({"address":"https://example.com", "client_key":{}}),
                false
            )
            .is_err()
        );
        assert!(configuration("builds", &json!({"network":Uuid::nil(),"daggerPort":2345})).is_ok());
        assert!(
            configuration("builds", &json!({"network":Uuid::nil(),"daggerPort":65536})).is_err()
        );
    }
    #[test]
    fn provider_pool_and_capacity_validation() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let selection: Selection = serde_json::from_value(json!({"connectionIds":[b,a]})).unwrap();
        assert_eq!(selection.ids().unwrap(), vec![b, a]);
        for value in [
            json!({"connectionId":null,"connectionIds":[a]}),
            json!({"connectionId":a,"connectionIds":[b]}),
            json!({"connectionIds":[a,a]}),
        ] {
            assert!(
                serde_json::from_value::<Selection>(value)
                    .unwrap()
                    .ids()
                    .is_err()
            );
        }
        assert!(validate_capacity(&json!({"concurrency":32,"platforms":["linux/arm64"]})).is_ok());
        for value in [
            json!({"concurrency":0}),
            json!({"concurrency":33}),
            json!({"platforms":[]}),
            json!({"platforms":["darwin/arm64"]}),
            json!({"platforms":["linux/amd64","linux/amd64"]}),
        ] {
            assert!(validate_capacity(&value).is_err());
        }
        assert_eq!(platforms(&json!({})), vec!["linux/amd64"]);
        assert_eq!(
            platforms(&json!({"nativePort":22})),
            vec!["linux/amd64", "darwin/arm64"]
        );
    }
    #[tokio::test]
    #[ignore = "requires isolated TEST_DATABASE_URL"]
    async fn postgres_networks_require_instance_authority() -> anyhow::Result<()> {
        use crate::model_access::smoke::{get, http, seed};
        let scratch = studio_db::test_util::TestSchema::create("network_authority", 4).await?;
        let result=async {
            let pool = scratch.pool();
            let (state,_app,cookie,session)=seed(pool.clone()).await?;
            let app=router().with_state(state.clone());
            let csrf=session["csrfToken"].as_str().unwrap();
            assert_eq!(get(&app,"/api/v1/infrastructure/networks",&cookie).await.status(), axum::http::StatusCode::FORBIDDEN);
            assert_eq!(http(&app,"/api/v1/infrastructure/networks",json!({"operationId":Uuid::new_v4(),"name":"Private","configuration":{},"secrets":{"address":"tcExample", "client_key":{}}}),None,&cookie,csrf).await.status(), axum::http::StatusCode::FORBIDDEN);
            // Selecting a build connection uses project authority and its explicit allowlist.
            unsafe { std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "network-fixture"); }
            let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Network fixture','network-fixture')")
                .bind(project).bind(org).execute(&pool).await?;
            let connection = Uuid::new_v4();
            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,created_by,label,provider_name,profile_name,state) VALUES($1,'network-fixture','dagger','connection','dagger','instance',$2,'Mac','fixture','', 'active')")
                .bind(connection).bind(actor).execute(&pool).await?;
            let user = CurrentUser { user_id: actor, session_id: Uuid::nil() };
            assert!(select(State(state.clone()),user,Path((org,project)),Json(Selection {connection_id:Some(Some(connection)),connection_ids:None})).await.is_err());
            sqlx::query("INSERT INTO build_connection_projects(connection_id,project_id) VALUES($1,$2)")
                .bind(connection).bind(project).execute(&pool).await?;
            let selected=select(State(state.clone()),user,Path((org,project)),Json(Selection {connection_id:Some(Some(connection)),connection_ids:None})).await?.0;
            assert_eq!(selected["connectionId"],json!(connection));
            let other = Uuid::new_v4();
            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,created_by,label,provider_name,profile_name,state) VALUES($1,'network-fixture','dagger','connection','dagger','instance',$2,'Linux','fixture-linux','', 'active')")
                .bind(other).bind(actor).execute(&pool).await?;
            sqlx::query("INSERT INTO build_connection_projects(connection_id,project_id) VALUES($1,$2)").bind(other).bind(project).execute(&pool).await?;
            let ordered=select(State(state.clone()),user,Path((org,project)),Json(Selection {connection_id:None,connection_ids:Some(vec![other,connection])})).await?.0;
            assert_eq!(ordered["connectionIds"],json!([other,connection]));
            assert_eq!(ordered["connectionId"],json!(other));
            // An older server changing the single selection supersedes a stale pool.
            sqlx::query("UPDATE project_build_connections SET connection_id=$2 WHERE project_id=$1").bind(project).bind(connection).execute(&pool).await?;
            assert_eq!(selected_ids(&pool,project).await?,vec![connection]);
            sqlx::query("UPDATE provider_connections SET state='revoked' WHERE id=$1").bind(connection).execute(&pool).await?;
            let disconnected=selection(State(state.clone()),user,Path((org,project))).await?.0;
            assert_eq!(disconnected["connectionId"],json!(connection));
            assert!(disconnected["connections"].as_array().unwrap().iter().any(|row| row["id"] == json!(connection) && row["state"] == "revoked"));
            assert!(select(State(state.clone()),user,Path((org,project)),Json(Selection {connection_id:Some(Some(connection)),connection_ids:None})).await.is_err());
            let reset=select(State(state),user,Path((org,project)),Json(Selection {connection_id:None,connection_ids:None})).await?.0;
            assert!(reset["connectionId"].is_null());
            Ok::<_,anyhow::Error>(())
        }.await;
        scratch.drop().await?;
        result
    }
}
