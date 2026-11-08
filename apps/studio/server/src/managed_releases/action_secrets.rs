use super::*;
use axum::http::{HeaderMap, header};
use serde::Deserialize;
use std::collections::BTreeMap;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    action_id: String,
}
pub(super) async fn lease(
    State(state): State<AppState>,
    Path((tenant, backend)): Path<(String, String)>,
    headers: HeaderMap,
    Json(input): Json<Request>,
) -> AppResult<(HeaderMap, Json<Value>)> {
    if input.action_id.len() != 64 || !input.action_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::Forbidden);
    }
    let scope = source_credentials::authorize_service(&state, &tenant, &backend, &headers).await?;
    let project = scope.credentials_project;
    let client =
        client::Client::configured(scope.org, &tenant, &backend)?.ok_or(AppError::Forbidden)?;
    let detail = client.get_segments(&["actions", &input.action_id]).await?;
    let action = &detail["action"];
    let build = &detail["build"];
    let configuration = client.get("configuration").await?;
    let phase = action["phase"]
        .as_str()
        .filter(|phase| ["publication", "deployment"].contains(phase))
        .ok_or(AppError::Forbidden)?;
    if action["state"] != "running"
        || build["state"] != "succeeded"
        || scope
            .repository_id
            .as_deref()
            .is_some_and(|id| build["configuration"]["source"]["repository_id"] != id)
        || configuration["mode"] == "disabled"
        || configuration["revision"] != build["configuration"]["revision"]
    {
        return Err(AppError::Forbidden);
    }
    let bindings = build["configuration"][phase]["secrets"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let mut tx = state.pool.begin().await?;
    let current = crate::variables::binding_snapshot(
        &mut tx,
        project,
        build["configuration"]["environment"].as_str().unwrap_or(""),
        phase,
    )
    .await?;
    if current["secrets"] != json!(bindings) {
        return Err(AppError::Conflict(
            "Step secret bindings changed. Save Releases settings again.".into(),
        ));
    }
    let mut values = BTreeMap::new();
    let mut size = 0;
    for (name, binding) in bindings {
        let id: Uuid =
            serde_json::from_value(binding["id"].clone()).map_err(|_| AppError::Forbidden)?;
        let revision = binding["revision"].as_i64().ok_or(AppError::Forbidden)?;
        let reference:Option<String>=sqlx::query_scalar("SELECT secret_reference FROM project_variables WHERE id=$1 AND project_id=$2 AND revision=$3 AND kind='secret' AND $4=ANY(consumers) FOR SHARE").bind(id).bind(project).bind(revision).bind(phase).fetch_optional(&mut *tx).await?;
        let value =
            crate::variables::secret_store::read(project, &reference.ok_or(AppError::Forbidden)?)
                .await?;
        size += value.len();
        if size > 65_536 {
            return Err(AppError::Invalid("Step secrets exceed 64 KiB.".into()));
        }
        values.insert(name, value);
    }
    tx.commit().await?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    Ok((headers, Json(json!(values))))
}
