use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::extract::{Path, State};
use axum::routing::get;
use axum::{
    Json, Router,
    http::{HeaderMap, header},
};
use serde::Serialize;
use studio_identity::settings::{Authority, Caller, Definition, Entry, Target};
use uuid::Uuid;

pub(crate) fn definitions() -> impl Iterator<Item = &'static Definition> {
    [crate::auth::identity_admin::SETTINGS]
        .into_iter()
        .flatten()
}

pub fn router() -> Router<AppState> {
    Router::new().route("/api/v1/settings/{scope}/{target}/{page}", get(page))
}

#[derive(Serialize)]
struct Page {
    entries: Vec<Entry>,
}

async fn page(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((scope, target, page)): Path<(String, String, String)>,
) -> AppResult<(HeaderMap, Json<Page>)> {
    let target = match (scope.as_str(), target.as_str()) {
        ("personal", "me") => Target::Personal,
        ("instance", "current") => Target::Instance,
        ("organization", id) => {
            Target::Organization(Uuid::parse_str(id).map_err(|_| AppError::NotFound)?)
        }
        ("project", id) => Target::Project(Uuid::parse_str(id).map_err(|_| AppError::NotFound)?),
        _ => return Err(AppError::NotFound),
    };
    let caller = Caller {
        authority: Authority::Browser(user),
        target,
    };
    let mut entries = Vec::new();
    for definition in definitions().filter(|definition| definition.page == page) {
        if let Some(entry) = definition.entry(&state, caller).await? {
            entries.push(entry);
        }
    }
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    Ok((headers, Json(Page { entries })))
}

#[cfg(test)]
mod tests;
