//! Resolve only the frozen secrets of a currently authorized, running build.
use super::*;
use axum::http::{HeaderMap, header};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    build_id: String,
}

pub(super) async fn lease(
    State(state): State<AppState>,
    Path((tenant, backend)): Path<(String, String)>,
    headers: HeaderMap,
    Json(input): Json<Request>,
) -> AppResult<(HeaderMap, Json<Value>)> {
    if input.build_id.len() != 64 || !input.build_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::Forbidden);
    }
    let scope = source_credentials::authorize_service(&state, &tenant, &backend, &headers).await?;
    let project = scope.credentials_project;
    let client =
        client::Client::configured(scope.org, &tenant, &backend)?.ok_or(AppError::Forbidden)?;
    let detail = client.get_segments(&["builds", &input.build_id]).await?;
    let build = &detail["build"];
    let configuration = client.get("configuration").await?;
    if build["state"] != "running"
        || scope
            .repository_id
            .as_deref()
            .is_some_and(|id| build["configuration"]["source"]["repository_id"] != id)
        || configuration["mode"] == "disabled"
        || build["configuration"]["revision"] != configuration["revision"]
    {
        return Err(AppError::Forbidden);
    }
    let bindings = build["configuration"]["secrets"]
        .as_object()
        .ok_or(AppError::Forbidden)?;
    let mut tx = state.pool.begin().await?;
    let current = crate::variables::build_secrets_snapshot(
        &mut tx,
        project,
        build["configuration"]["environment"].as_str().unwrap_or(""),
    )
    .await?;
    if current != build["configuration"]["secrets"] {
        return Err(AppError::Conflict(
            "Build secret bindings changed. Save Releases settings again.".into(),
        ));
    }
    let mut values = BTreeMap::new();
    let mut size = 0;
    for (name, binding) in bindings {
        let id: Uuid =
            serde_json::from_value(binding["id"].clone()).map_err(|_| AppError::Forbidden)?;
        let revision = binding["revision"].as_i64().ok_or(AppError::Forbidden)?;
        let reference: Option<String> = sqlx::query_scalar("SELECT secret_reference FROM project_variables WHERE id=$1 AND project_id=$2 AND revision=$3 AND kind='secret' AND 'build'=ANY(consumers) FOR SHARE")
            .bind(id).bind(project).bind(revision).fetch_optional(&mut *tx).await?;
        let value =
            crate::variables::secret_store::read(project, &reference.ok_or(AppError::Forbidden)?)
                .await?;
        size += value.len();
        if size > 65_536 {
            return Err(AppError::Invalid("Build secrets exceed 64 KiB.".into()));
        }
        values.insert(name.clone(), value);
    }
    tx.commit().await?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    Ok((headers, Json(json!(values))))
}
