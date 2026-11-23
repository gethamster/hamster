//! Media for a signed-in Studio session: the Evidence sections on the change review screen
//! and on a Releases build (decision 622a0587, sections 4.2 and 6.2–6.3).
//!
//! - `GET /api/v1/admin/organizations/{org}/projects/{project}/media?target=<target>` lists
//!   the target's ready items, with whether the member may add more. A target the member
//!   cannot read is 404.
//! - `POST` on the same path records an item for one target and returns its upload link;
//!   the page then sends the file to that link, as an MCP client does.
use super::{Item, NewMedia, Side, Source, Target, TargetRef, listing};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State as Extract},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) fn routes() -> Router<AppState> {
    Router::new().route(
        "/api/v1/admin/organizations/{org}/projects/{project}/media",
        get(list).post(create),
    )
}

#[derive(Deserialize)]
struct Listed {
    target: String,
}

async fn list(
    Extract(state): Extract<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Query(query): Query<Listed>,
) -> AppResult<Json<Value>> {
    let target = TargetRef::parse(query.target.trim())?;
    let media = listing::on_target(&state, user.user_id, org, project, &target).await?;
    let can_add = listing::can_add(&state, user.user_id, org, project, &target).await?;
    Ok(Json(
        json!({ "target": target.to_string(), "media": media, "canAdd": can_add }),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Create {
    media_type: String,
    size: u64,
    sha256: String,
    caption: String,
    target: String,
    side: Option<String>,
    pair: Option<String>,
}

async fn create(
    Extract(state): Extract<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(body): Json<Create>,
) -> AppResult<Json<Value>> {
    let mut target = Target::new(TargetRef::parse(body.target.trim())?, Source::Upload);
    target.side = body.side.as_deref().map(Side::parse).transpose()?;
    target.pair = body
        .pair
        .map(|pair| pair.trim().to_owned())
        .filter(|pair| !pair.is_empty());
    if target.pair.is_some() != target.side.is_some() {
        return Err(AppError::Invalid(
            "Give a before or after item a pair name, or leave both out.".into(),
        ));
    }
    let item = super::create(
        &state,
        NewMedia {
            org,
            project,
            uploader: user.user_id,
            media_type: body.media_type,
            size: body.size,
            sha256: body.sha256,
            caption: body.caption,
            poster: None,
            targets: vec![target],
        },
    )
    .await?;
    created(&state, item).await.map(Json)
}

async fn created(state: &AppState, item: Item) -> AppResult<Value> {
    let link = super::link(&item)?;
    let attachments = super::attachments(state, item.id).await?;
    Ok(json!({
        "media": item,
        "attachments": attachments,
        "uploadUrl": link.path,
        "expiresAt": link.expires_at,
    }))
}
