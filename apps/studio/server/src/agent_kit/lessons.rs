//! `GET /agent-kit/lesson-index?repository=<owner/name>[&revision=<revision>]`: the compact
//! lesson trigger index (decision 7fa5b838) for the agent kit's session-start hook, so local
//! lesson triggers work without the agent reading the index itself.
//!
//! The hook signs the request with the member's own Git connection token (`hog_`, as Bearer
//! or HTTP Basic), the credential the kit already keeps for the instance's Our Git. Studio runs
//! the checks of a Git read of that repository (live connection, tenant role, Read Git on each
//! project that connects it), then each project's knowledge read checks, so the member sees the
//! lessons their own MCP read would show. A `revision` equal to the current one returns
//! `unchanged` without the lessons, so a session start costs one small request when nothing
//! was published.
use axum::{
    Json,
    extract::{Query, Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;

use crate::{AppState, error::AppError};

pub const PATH: &str = "/agent-kit/lesson-index";
const MAX_REPOSITORY: usize = 256;

#[derive(Deserialize)]
pub(super) struct Ask {
    repository: String,
    revision: Option<String>,
}

pub(super) async fn lesson_index(
    State(state): State<AppState>,
    Query(ask): Query<Ask>,
    request: Request,
) -> Response {
    let (user, projects) = match reader(&state, &ask, request).await {
        Ok(found) => found,
        Err(response) => return *response,
    };
    let mut revisions = Vec::new();
    let mut seen = BTreeSet::new();
    let mut lessons = Vec::new();
    for (_, project) in projects {
        let graph = match crate::knowledge_files::current_graph(&state, user, project).await {
            Ok(graph) => graph,
            Err(AppError::Forbidden | AppError::NotFound | AppError::Unauthorized) => continue,
            Err(error) => {
                tracing::warn!(%error, %project, "agent kit lesson index read failed");
                let status = StatusCode::SERVICE_UNAVAILABLE;
                return refusal(status, message(status));
            }
        };
        revisions.push(graph.revision.to_string());
        let index = graph.lesson_index().json();
        for entry in index["lessons"].as_array().into_iter().flatten() {
            let id = entry["id"].as_str().unwrap_or_default().to_owned();
            if seen.insert(id) {
                lessons.push(entry.clone());
            }
        }
    }
    if revisions.is_empty() {
        let status = StatusCode::FORBIDDEN;
        return refusal(status, message(status));
    }
    let revision = revisions.join(",");
    let body = if ask.revision.as_deref() == Some(revision.as_str()) {
        json!({"revision": revision, "unchanged": true})
    } else {
        json!({"revision": revision, "count": lessons.len(), "lessons": lessons})
    };
    answer(StatusCode::OK, body)
}

fn message(status: StatusCode) -> &'static str {
    match status {
        StatusCode::UNAUTHORIZED => {
            "The Git sign-in is missing or expired. Sign in to Git for this instance again."
        }
        StatusCode::FORBIDDEN => {
            "You cannot read this repository's project. Ask an admin for Read Git on it."
        }
        StatusCode::TOO_MANY_REQUESTS => "Too many failed sign-ins. Try again in a minute.",
        _ => "The lesson index is not available now. Try again later.",
    }
}

fn refusal(status: StatusCode, text: &str) -> Response {
    answer(status, json!({"error": {"message": text}}))
}

fn answer(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

pub(super) async fn open_changes(
    State(state): State<AppState>,
    Query(ask): Query<Ask>,
    request: Request,
) -> Response {
    let (user, projects) = match reader(&state, &ask, request).await {
        Ok(found) => found,
        Err(response) => return *response,
    };
    let mut changes = Vec::new();
    for (org, project) in projects {
        match crate::workspace::open_changes(
            &state,
            user,
            org,
            project,
            Some(ask.repository.trim()),
            None,
        )
        .await
        {
            Ok(rows) => changes.extend(rows),
            Err(error) => {
                tracing::warn!(%project,%error,"Could not read open changes for the agent kit");
                return refusal(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Open changes are unavailable. Try again later.",
                );
            }
        }
    }
    answer(StatusCode::OK, json!({"changes":changes}))
}

async fn reader(
    state: &AppState,
    ask: &Ask,
    request: Request,
) -> Result<(uuid::Uuid, Vec<(uuid::Uuid, uuid::Uuid)>), Box<Response>> {
    let repository = ask.repository.trim();
    if repository.is_empty() || repository.len() > MAX_REPOSITORY || !repository.contains('/') {
        return Err(Box::new(refusal(
            StatusCode::BAD_REQUEST,
            "Give the repository as owner/name.",
        )));
    }
    let address = studio_core::http::client_address(&request).map(|ip| ip.to_string());
    crate::auth::our_git_token_reader(state, request.headers(), address.as_deref(), repository)
        .await
        .map_err(|status| Box::new(refusal(status, message(status))))
}
