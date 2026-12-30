//! Durable human workspace. External workflow state is only accepted from services.
pub(crate) mod attachments;
#[cfg(test)]
mod attachments_smoke;
pub(crate) mod commands;
pub(crate) mod join;
#[cfg(test)]
pub(crate) mod join_smoke;
pub(crate) mod lifecycle;
#[cfg(test)]
mod lifecycle_smoke;
mod open_changes;
pub(crate) mod overlap;
#[cfg(test)]
mod overlap_smoke;
pub(crate) use open_changes::open_changes;
pub(crate) mod scope;
#[cfg(test)]
mod scope_smoke;
pub(crate) use commands::comment_operation;
pub use commands::{Command, execute as execute_command};
pub(crate) use commands::{by_person, from_agent};
mod list;
#[cfg(test)]
mod list_smoke;
#[cfg(test)]
mod message_stored_smoke;
#[cfg(test)]
mod open_page_smoke;
mod projection;
#[cfg(test)]
mod projection_perf_smoke;
mod reviews;
#[cfg(test)]
mod stored_reply_smoke;
pub use titles::end_cut_titles_at_a_word;
mod titles;
#[cfg(test)]
mod undelivered_message_smoke;
mod visibility;
mod wake;
#[cfg(test)]
mod wake_smoke;

use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
pub(crate) use list::summaries_in_tx;
pub(crate) use list::thread_titles;
pub use list::{MAX_PAGE, list_matching_page, list_thread_page, list_threads};
pub(crate) use projection::{OPEN, open_questions, state_key, thread_attention, thread_origin};
pub use projection::{project_thread, record_backend_state};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Row, Transaction};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};
use uuid::Uuid;
pub(crate) use visibility::source_access;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/organizations", get(organizations))
        .route("/api/v1/projects", get(projects))
        .route("/api/v1/organizations/{id}/users", get(directory))
        .route("/api/v1/threads", get(threads))
        .route("/api/v1/threads/{id}", get(thread))
        .route("/api/v1/threads/{id}/commands", post(commands::command))
        .route("/api/v1/threads/{id}/events", get(events))
        .route("/api/v1/artifacts/{id}", get(artifact))
        .merge(attachments::routes())
        .merge(wake::routes())
}

/// Read-only view of a linked OKF artifact at its bound exact revision.
async fn artifact(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        crate::knowledge_files::artifacts::project(&state, user.user_id, id).await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListQuery {
    org_id: Option<Uuid>,
    cursor: Option<i64>,
}

async fn organizations(State(state): State<AppState>, user: CurrentUser) -> AppResult<Json<Value>> {
    Ok(Json(json!(
        state.authz.accessible_organizations(user.user_id).await?
    )))
}
async fn projects(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<ListQuery>,
) -> AppResult<Json<Value>> {
    let items = state.authz.accessible_projects(user.user_id).await?;
    Ok(Json(json!(
        items
            .into_iter()
            .filter(|p| query
                .org_id
                .is_none_or(|id| p["orgId"].as_str() == Some(&id.to_string())))
            .collect::<Vec<_>>()
    )))
}
async fn directory(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
) -> AppResult<Json<Value>> {
    state.authz.check(user.user_id, org, org, "read").await?;
    let rows=sqlx::query("SELECT u.id,u.name,u.email,m.kind FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.org_id=$1 AND m.active AND u.active ORDER BY u.name,u.id LIMIT 500")
        .bind(org).fetch_all(&state.pool).await?;
    Ok(Json(json!(rows.into_iter().map(|r|json!({"id":r.get::<Uuid,_>("id"),"name":r.get::<String,_>("name"),"email":r.get::<Option<String>,_>("email"),"kind":r.get::<String,_>("kind")})).collect::<Vec<_>>())))
}
async fn threads(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Query(query): Query<ThreadListQuery>,
) -> AppResult<Response> {
    // A `limit` asks for one page and its cursor; without one the whole list answers as before.
    let body = match query.limit {
        None => list_threads(&state, user.user_id, query.org_id, query.project_id).await?,
        Some(limit) => {
            let (threads, next) = list::list_thread_page(
                &state,
                user.user_id,
                query.org_id,
                query.project_id,
                query.cursor.as_deref(),
                limit,
            )
            .await?;
            json!({"threads":threads,"nextCursor":next})
        }
    };
    let etag = thread_list_etag(user.user_id, &body)?;
    Ok(conditional_json_response(&headers, body, etag))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadListQuery {
    org_id: Option<Uuid>,
    project_id: Option<Uuid>,
    cursor: Option<String>,
    limit: Option<i64>,
}
async fn thread(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> AppResult<Response> {
    let stamp = projection::thread_fast_stamp(&state, user.user_id, id).await?;
    if let Some(stamp) = &stamp
        && let Some(tag) = known_tag(user.user_id, id, &stamp.key)
        && headers
            .get(header::IF_NONE_MATCH)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| etag_matches(value, &tag))
    {
        state
            .authz
            .check(user.user_id, stamp.org, id, "read")
            .await?;
        return Ok(not_modified_response(tag));
    }
    let body = project_thread(&state, user.user_id, id).await?;
    let etag = match stamp {
        Some(stamp) => {
            let tag = stamped_etag(user.user_id, stamp.own_writes, &body)?;
            remember_tag(user.user_id, id, stamp.key, tag.clone());
            tag
        }
        None => thread_etag(&body)?,
    };
    Ok(conditional_json_response(&headers, body, etag))
}

/// The tag of the last detail each viewer got of a thread, with the private key it was
/// projected under. The key covers everything on the thread, also what the viewer can't see, so
/// it never leaves the server: when it moves, the detail is projected again, and the tag moves
/// only when what the viewer sees did. Losing an entry (a restart, another server, a full map)
/// costs one projection, which gives an unchanged thread the same tag again.
static KNOWN_TAGS: LazyLock<Mutex<HashMap<(Uuid, Uuid), ([u8; 32], String)>>> =
    LazyLock::new(Mutex::default);
/// One entry per viewer and thread, under 200 bytes each.
const MAX_KNOWN_TAGS: usize = 4096;

fn known_tag(viewer: Uuid, thread: Uuid, key: &[u8; 32]) -> Option<String> {
    let tags = KNOWN_TAGS.lock().unwrap();
    let (known, tag) = tags.get(&(viewer, thread))?;
    (known == key).then(|| tag.clone())
}

fn remember_tag(viewer: Uuid, thread: Uuid, key: [u8; 32], tag: String) {
    let mut tags = KNOWN_TAGS.lock().unwrap();
    if tags.len() >= MAX_KNOWN_TAGS && !tags.contains_key(&(viewer, thread)) {
        tags.clear();
    }
    tags.insert((viewer, thread), (key, tag));
}

/// The tag of a detail as one viewer sees it, with how many changes and decisions of their own
/// are on the thread, so their own write is never answered with `304 Not Modified`.
///
/// Raise the number (`s2`) when the same detail has to be fetched again by a browser that
/// already holds it: `s1` pages could lack the conversation of a sleeping workspace.
fn stamped_etag(viewer: Uuid, own_writes: i64, body: &Value) -> AppResult<String> {
    let mut hasher = Sha256::new();
    hasher.update(viewer.as_bytes());
    hasher.update(own_writes.to_be_bytes());
    hasher.update(thread_etag(body)?);
    Ok(format!("W/\"s2:{:x}\"", hasher.finalize()))
}

fn attach_conditional_headers(response: &mut Response, etag: &str) {
    let response_headers = response.headers_mut();
    response_headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    response_headers.insert(
        header::VARY,
        HeaderValue::from_static("Cookie, Authorization"),
    );
    if let Ok(value) = HeaderValue::from_str(etag) {
        response_headers.insert(header::ETAG, value);
    }
}

fn not_modified_response(etag: String) -> Response {
    let mut response = StatusCode::NOT_MODIFIED.into_response();
    attach_conditional_headers(&mut response, &etag);
    response
}

fn ok_json_with_etag(body: Value, etag: String) -> Response {
    let mut response = Json(body).into_response();
    attach_conditional_headers(&mut response, &etag);
    response
}

fn conditional_json_response(headers: &HeaderMap, body: Value, etag: String) -> Response {
    let fresh = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| etag_matches(value, &etag));
    if fresh {
        not_modified_response(etag)
    } else {
        ok_json_with_etag(body, etag)
    }
}

fn strip_idle_observed_at(thread: &mut Value) {
    if let Some(activity) = thread
        .get_mut("teamWork")
        .and_then(|tw| tw.get_mut("activity"))
        .and_then(Value::as_object_mut)
        && matches!(
            activity.get("kind").and_then(Value::as_str),
            Some("none" | "restricted")
        )
    {
        activity.remove("observedAt");
    }
}

/// Computes a weak ETag (`W/"<sha256>"`) for a projected thread detail response.
/// When a thread has no delegated work (`kind` is `"none"` or `"restricted"`), the web UI
/// (`readThreadActivity` in `apps/studio/web/src/thread-activity.mjs`) returns early without
/// reading `teamWork.activity.observedAt`, so omitting it lets unchanged 3s polls match
/// `If-None-Match` (`304 Not Modified`). For any delegated execution (`active`, `starting`,
/// `waiting`, `asleep`, `queued`, `terminal`, `unknown`), `observedAt` is kept in the digest
/// so a 304 can never return an older timestamp behind `state.lastKnown.observedAt`.
fn thread_etag(body: &Value) -> AppResult<String> {
    let mut normalized = body.clone();
    strip_idle_observed_at(&mut normalized);
    let bytes = serde_json::to_vec(&normalized).map_err(anyhow::Error::from)?;
    let digest = Sha256::digest(&bytes);
    Ok(format!("W/\"{digest:x}\""))
}

/// Computes a per-viewer weak ETag (`W/"<sha256>"`) for a thread list response (either a paged
/// `{"threads": [...], "nextCursor": ...}` object or an unpaged `[...]` array), after per-viewer
/// authorization. Omits `teamWork.activity.observedAt` only for `"none"` / `"restricted"` rows so
/// active runs never appear stale behind a `304 Not Modified`.
fn thread_list_etag(viewer_id: Uuid, body: &Value) -> AppResult<String> {
    let mut normalized = body.clone();
    if let Some(rows) = normalized.as_array_mut() {
        for row in rows {
            strip_idle_observed_at(row);
        }
    } else if let Some(rows) = normalized.get_mut("threads").and_then(Value::as_array_mut) {
        for row in rows {
            strip_idle_observed_at(row);
        }
    }
    let bytes = serde_json::to_vec(&normalized).map_err(anyhow::Error::from)?;
    let mut hasher = Sha256::new();
    hasher.update(viewer_id.as_bytes());
    hasher.update(&bytes);
    let digest = hasher.finalize();
    Ok(format!("W/\"{digest:x}\""))
}

/// RFC 9110 §13.1.2 weak comparison for `If-None-Match`.
fn etag_matches(if_none_match: &str, current: &str) -> bool {
    fn strip_weak(tag: &str) -> &str {
        let trimmed = tag.trim();
        trimmed.strip_prefix("W/").unwrap_or(trimmed)
    }
    let current_opaque = strip_weak(current);
    if_none_match.split(',').any(|candidate| {
        let candidate = candidate.trim();
        candidate == "*" || strip_weak(candidate) == current_opaque
    })
}

#[cfg(test)]
mod etag_tests {
    use super::{ThreadListQuery, etag_matches, thread_etag, thread_list_etag, threads};
    use crate::{AppState, auth::CurrentUser};
    use axum::{
        body::to_bytes,
        extract::{Query, State},
        http::{HeaderMap, HeaderValue, StatusCode, header},
    };
    use serde_json::json;
    use std::sync::Arc;
    use uuid::Uuid;

    #[test]
    fn thread_etag_ignores_observed_at_for_idle_and_includes_it_for_active_work() {
        let idle_a = json!({
            "id": "t1",
            "version": 1,
            "teamWork": {"activity": {"kind": "none", "observedAt": "2026-12-04T00:00:00Z"}},
            "messages": [{"id": "m1", "text": "hello"}]
        });
        let idle_b = json!({
            "id": "t1",
            "version": 1,
            "teamWork": {"activity": {"kind": "none", "observedAt": "2026-12-04T00:00:03Z"}},
            "messages": [{"id": "m1", "text": "hello"}]
        });
        let restricted_a = json!({
            "id": "t1",
            "version": 1,
            "teamWork": {"activity": {"kind": "restricted", "observedAt": "2026-12-04T00:00:00Z"}},
            "messages": [{"id": "m1", "text": "hello"}]
        });
        let restricted_b = json!({
            "id": "t1",
            "version": 1,
            "teamWork": {"activity": {"kind": "restricted", "observedAt": "2026-12-04T00:00:03Z"}},
            "messages": [{"id": "m1", "text": "hello"}]
        });
        let mutated = json!({
            "id": "t1",
            "version": 1,
            "teamWork": {"activity": {"kind": "none", "observedAt": "2026-12-04T00:00:03Z"}},
            "messages": [{"id": "m1", "text": "updated"}]
        });
        let tag_a = thread_etag(&idle_a).unwrap();
        let tag_b = thread_etag(&idle_b).unwrap();
        let tag_c = thread_etag(&mutated).unwrap();
        assert!(tag_a.starts_with("W/\""));
        assert_eq!(tag_a, tag_b);
        assert_ne!(tag_a, tag_c);
        assert_eq!(
            thread_etag(&restricted_a).unwrap(),
            thread_etag(&restricted_b).unwrap()
        );
        assert!(etag_matches(&tag_a, &tag_b));
        assert!(etag_matches(&format!("\"other\", {tag_a}"), &tag_b));
        assert!(etag_matches("*", &tag_b));
        assert!(!etag_matches(&tag_c, &tag_b));

        // Delegated work kinds keep `observedAt` in the ETag so 304 never serves a stale
        // observation timestamp behind `state.lastKnown.observedAt`.
        for kind in [
            "active", "starting", "waiting", "asleep", "queued", "terminal", "unknown",
        ] {
            let act_a = json!({
                "id": "t1",
                "version": 1,
                "teamWork": {"activity": {"kind": kind, "observedAt": "2026-12-04T00:00:00Z"}},
            });
            let act_b = json!({
                "id": "t1",
                "version": 1,
                "teamWork": {"activity": {"kind": kind, "observedAt": "2026-12-04T00:00:03Z"}},
            });
            assert_ne!(
                thread_etag(&act_a).unwrap(),
                thread_etag(&act_b).unwrap(),
                "observedAt must affect ETag when activity.kind={kind}"
            );
        }
    }

    #[test]
    fn thread_list_etag_is_per_viewer_and_preserves_active_observed_at() {
        let viewer_a = Uuid::new_v4();
        let viewer_b = Uuid::new_v4();
        let page_a = json!({
            "threads": [
                {"id": "t1", "teamWork": {"activity": {"kind": "none", "observedAt": "2026-12-04T00:00:00Z"}}},
                {"id": "t2", "teamWork": {"activity": {"kind": "restricted", "observedAt": "2026-12-04T00:00:00Z"}}}
            ],
            "nextCursor": null
        });
        let page_b = json!({
            "threads": [
                {"id": "t1", "teamWork": {"activity": {"kind": "none", "observedAt": "2026-12-04T00:00:03Z"}}},
                {"id": "t2", "teamWork": {"activity": {"kind": "restricted", "observedAt": "2026-12-04T00:00:03Z"}}}
            ],
            "nextCursor": null
        });
        let tag_a1 = thread_list_etag(viewer_a, &page_a).unwrap();
        let tag_a2 = thread_list_etag(viewer_a, &page_b).unwrap();
        let tag_b1 = thread_list_etag(viewer_b, &page_a).unwrap();
        assert!(tag_a1.starts_with("W/\""));
        assert_eq!(tag_a1, tag_a2);
        assert_ne!(tag_a1, tag_b1, "distinct viewers must never share an ETag");

        // Unpaged array form also strips idle/restricted observedAt.
        let arr_a = json!([{"id": "t1", "teamWork": {"activity": {"kind": "none", "observedAt": "2026-12-04T00:00:00Z"}}}]);
        let arr_b = json!([{"id": "t1", "teamWork": {"activity": {"kind": "none", "observedAt": "2026-12-04T00:00:03Z"}}}]);
        assert_eq!(
            thread_list_etag(viewer_a, &arr_a).unwrap(),
            thread_list_etag(viewer_a, &arr_b).unwrap()
        );

        // Active run observedAt stays in the digest so active rows never look stale.
        let active_a = json!({
            "threads": [{"id": "t1", "teamWork": {"activity": {"kind": "active", "observedAt": "2026-12-04T00:00:00Z"}}}],
            "nextCursor": null
        });
        let active_b = json!({
            "threads": [{"id": "t1", "teamWork": {"activity": {"kind": "active", "observedAt": "2026-12-04T00:00:03Z"}}}],
            "nextCursor": null
        });
        assert_ne!(
            thread_list_etag(viewer_a, &active_a).unwrap(),
            thread_list_etag(viewer_a, &active_b).unwrap()
        );
    }

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real policy and projections"]
    async fn postgres_thread_list_etag_per_viewer_and_304_on_unchanged_polls() -> anyhow::Result<()>
    {
        let scratch = studio_db::test_util::TestSchema::create("thread_list_etag", 8).await?;
        let pool = scratch.pool();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(60),
            exercise_thread_list_etag(pool.clone()),
        )
        .await?;
        scratch.drop().await?;
        result
    }

    async fn exercise_thread_list_etag(pool: sqlx::PgPool) -> anyhow::Result<()> {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        studio_db::migrate(&pool).await?;
        let state = AppState {
            pool: pool.clone(),
            authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
            config: Arc::new(crate::config::Config {
                local_auth: Default::default(),
                federation: Default::default(),
                bind: "127.0.0.1:0".parse()?,
                database_url: String::new(),
                public_origin: "http://localhost".into(),
                web_dir: "web/dist".into(),
                google_client_id: None,
                google_client_secret: None,
                bootstrap_subject: None,
                installation: "thread-list-etag-smoke".into(),
                smoke_token: Some("synthetic-isolated-token".into()),
                local_container: false,
                agent_oauth_clients: vec![],
                harness_service_secret: None,
            }),
        };
        let (viewer_a, viewer_b, project) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let (shared_thread, private_thread) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Viewer A'),($2,'Viewer B')")
            .bind(viewer_a)
            .bind(viewer_b)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, viewer_a).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org)
            .bind(viewer_b)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'ETag Project','etag-project')",
        )
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
            .bind(project)
            .bind(org)
            .bind(viewer_a)
            .execute(&mut *tx)
            .await?;
        // Shared thread visible to both viewers.
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',false,$4)")
            .bind(shared_thread)
            .bind(org)
            .bind(project)
            .bind(viewer_a)
            .execute(&mut *tx)
            .await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, shared_thread, viewer_a)
            .await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, shared_thread, viewer_b)
            .await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Shared thread','Visible to all')")
            .bind(shared_thread)
            .execute(&mut *tx)
            .await?;
        // Private thread visible only to viewer_a.
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',true,$4)")
            .bind(private_thread)
            .bind(org)
            .bind(project)
            .bind(viewer_a)
            .execute(&mut *tx)
            .await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, private_thread, viewer_a)
            .await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Private thread','Viewer A only')")
            .bind(private_thread)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        let query = || {
            Query(ThreadListQuery {
                org_id: Some(org),
                project_id: Some(project),
                cursor: None,
                limit: Some(25),
            })
        };
        let as_user = |user_id: Uuid| CurrentUser {
            user_id,
            session_id: Uuid::new_v4(),
        };

        // 1. Initial 200 OK for Viewer A and Viewer B produce distinct ETags and cache headers.
        let res_a = threads(
            State(state.clone()),
            as_user(viewer_a),
            HeaderMap::new(),
            query(),
        )
        .await?;
        assert_eq!(res_a.status(), StatusCode::OK);
        assert_eq!(
            res_a
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("private, no-cache")
        );
        assert_eq!(
            res_a
                .headers()
                .get(header::VARY)
                .and_then(|v| v.to_str().ok()),
            Some("Cookie, Authorization")
        );
        let etag_a = res_a
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .expect("Viewer A ETag header")
            .to_string();
        assert!(etag_a.starts_with("W/\""));
        let bytes_a = to_bytes(res_a.into_body(), usize::MAX).await?;
        let json_a: serde_json::Value = serde_json::from_slice(&bytes_a)?;
        assert_eq!(json_a["threads"].as_array().unwrap().len(), 2);

        let res_b = threads(
            State(state.clone()),
            as_user(viewer_b),
            HeaderMap::new(),
            query(),
        )
        .await?;
        assert_eq!(res_b.status(), StatusCode::OK);
        let etag_b = res_b
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .expect("Viewer B ETag header")
            .to_string();
        assert_ne!(
            etag_a, etag_b,
            "Viewer A and Viewer B must receive distinct ETags"
        );
        let bytes_b = to_bytes(res_b.into_body(), usize::MAX).await?;
        let json_b: serde_json::Value = serde_json::from_slice(&bytes_b)?;
        assert_eq!(json_b["threads"].as_array().unwrap().len(), 1);

        // 2. Unchanged poll with matching If-None-Match returns 304 Not Modified with 0-byte body.
        let mut headers_a = HeaderMap::new();
        headers_a.insert(header::IF_NONE_MATCH, HeaderValue::from_str(&etag_a)?);
        let poll_a = threads(
            State(state.clone()),
            as_user(viewer_a),
            headers_a.clone(),
            query(),
        )
        .await?;
        assert_eq!(poll_a.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(
            poll_a
                .headers()
                .get(header::ETAG)
                .and_then(|v| v.to_str().ok()),
            Some(etag_a.as_str())
        );
        let poll_a_bytes = to_bytes(poll_a.into_body(), usize::MAX).await?;
        assert_eq!(poll_a_bytes.len(), 0);

        // 3. Viewer B sending Viewer A's ETag gets 200 OK (never 304 across viewers).
        let cross_b = threads(
            State(state.clone()),
            as_user(viewer_b),
            headers_a.clone(),
            query(),
        )
        .await?;
        assert_eq!(cross_b.status(), StatusCode::OK);

        // 4. Viewer B sending its own ETag gets 304 Not Modified with 0-byte body.
        let mut headers_b = HeaderMap::new();
        headers_b.insert(header::IF_NONE_MATCH, HeaderValue::from_str(&etag_b)?);
        let poll_b = threads(State(state.clone()), as_user(viewer_b), headers_b, query()).await?;
        assert_eq!(poll_b.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(to_bytes(poll_b.into_body(), usize::MAX).await?.len(), 0);

        // 5. After mutating a thread, Viewer A polling with old ETag gets 200 OK and a fresh ETag.
        sqlx::query("UPDATE workspace_threads SET title = 'Shared thread (edited)' WHERE id = $1")
            .bind(shared_thread)
            .execute(&pool)
            .await?;
        let after_mut =
            threads(State(state.clone()), as_user(viewer_a), headers_a, query()).await?;
        assert_eq!(after_mut.status(), StatusCode::OK);
        let etag_a_fresh = after_mut
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .expect("fresh ETag")
            .to_string();
        assert_ne!(etag_a, etag_a_fresh);
        let fresh_bytes = to_bytes(after_mut.into_body(), usize::MAX).await?;
        let fresh_json: serde_json::Value = serde_json::from_slice(&fresh_bytes)?;
        assert!(
            fresh_json["threads"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["title"] == "Shared thread (edited)")
        );
        Ok(())
    }
}
pub(crate) async fn events(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<ListQuery>,
) -> AppResult<Json<Value>> {
    let org = resource_org(&state, id).await?;
    state.authz.check(user.user_id, org, id, "read").await?;
    let items=sqlx::query("SELECT id,action,data,created_at FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND id>$3 ORDER BY id LIMIT 100")
        .bind(org).bind(id).bind(query.cursor.unwrap_or(0)).fetch_all(&state.pool).await?;
    let mut visible = Vec::new();
    for row in items {
        let mut data: Value = row.get("data");
        // A storage reference (a screenshot's object key and version) stays inside Studio.
        if let Some(fields) = data.as_object_mut() {
            fields.remove("object");
        }
        let scope = data["artifactId"]
            .as_str()
            .or_else(|| data["resourceId"].as_str())
            .and_then(|id| Uuid::parse_str(id).ok());
        if let Some(scope) = scope
            && state
                .authz
                .check(user.user_id, org, scope, "read")
                .await
                .is_err()
        {
            continue;
        }
        visible.push(json!({"id":row.get::<i64,_>("id"),"action":row.get::<String,_>("action"),"data":data,"at":row.get::<chrono::DateTime<chrono::Utc>,_>("created_at")}));
    }
    Ok(Json(json!(visible)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateThread {
    pub org_id: Uuid,
    pub project_id: Option<Uuid>,
    pub idea: String,
    pub operation_id: String,
    /// Files uploaded on the new-thread page, linked to the opening message.
    #[serde(default)]
    pub attachment_ids: Vec<Uuid>,
}

const TITLE_CHARS: usize = 85;

/// A thread's title from its idea: the idea itself when it fits, else cut at a word and ended with `…`.
fn idea_title(idea: &str) -> String {
    let idea = idea.trim();
    if idea.chars().count() <= TITLE_CHARS {
        return idea.to_owned();
    }
    let cut: String = idea.chars().take(TITLE_CHARS).collect();
    let words = cut
        .rsplit_once(char::is_whitespace)
        .map_or(cut.as_str(), |(head, _)| head);
    format!(
        "{}…",
        words.trim_end_matches(|c: char| c.is_whitespace() || ",;:.-".contains(c))
    )
}

#[cfg(test)]
mod idea_title_tests {
    use super::idea_title;

    #[test]
    fn short_ideas_stay_whole_and_long_ones_end_at_a_word() {
        assert_eq!(idea_title("  Fix login  "), "Fix login");
        let long = "Redesign the version-history picker, and make the release record show who approved it and when";
        let title = idea_title(long);
        assert!(
            title.ends_with("and make the release record show who approved…"),
            "{title}"
        );
        assert!(title.chars().count() <= 86);
        assert_eq!(idea_title(&"x".repeat(200)).chars().count(), 86);
    }
}

/// Creates a thread record as `actor`, with `actor`'s own create permission. Threads start
/// from Chief (its `create_thread` tool) and Studio's own flows; there is no HTTP route for it.
/// The `studio threads create` operator command uses it to seed eval fixtures.
pub async fn create_thread_as(
    state: &AppState,
    actor: Uuid,
    input: CreateThread,
) -> AppResult<Value> {
    create_thread_in_context(state, actor, input, None).await
}

/// Native work inherits its already-authorized parent audience; no new grants.
pub async fn create_thread_in_context(
    state: &AppState,
    actor: Uuid,
    input: CreateThread,
    parent: Option<Uuid>,
) -> AppResult<Value> {
    let org_id = input.org_id;
    let project_id = input.project_id;
    let mut tx = state.pool.begin().await?;
    let id = create_thread_in_tx(state, &mut tx, actor, input, parent, None).await?;
    tx.commit().await?;
    log_thread_created(actor, org_id, project_id, id);
    project_thread(state, actor, id).await
}

pub(crate) fn log_thread_created(
    actor: Uuid,
    org_id: Uuid,
    project_id: Option<Uuid>,
    thread_id: Uuid,
) {
    tracing::info!(
        target: studio_core::onboarding::LOG_TARGET,
        event = "onboarding.first_work",
        work_kind = "thread_created",
        user_id = %actor,
        org_id = %org_id,
        project_id = project_id.map(|p| p.to_string()).unwrap_or_default(),
        thread_id = %thread_id,
        outcome = "ok",
        "thread created"
    );
}

pub(crate) async fn create_thread_in_tx(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    actor: Uuid,
    input: CreateThread,
    parent: Option<Uuid>,
    title: Option<&str>,
) -> AppResult<Uuid> {
    if title.is_none() {
        validate_text(
            &input.idea,
            IDEA_MAX,
            "Add an idea of up to 4,000 characters.",
        )?;
    }
    attachments::check_ids(&input.attachment_ids)?;
    if let Some(parent) = parent {
        let project: Option<Uuid> = sqlx::query_scalar(
            "SELECT project_id FROM resources WHERE id=$1 AND org_id=$2 AND kind IN ('organization','business_unit','project','thread','conversation')",
        ).bind(parent).bind(input.org_id).fetch_optional(&mut **tx).await?.ok_or(AppError::Forbidden)?;
        if project != input.project_id {
            return Err(AppError::Forbidden);
        }
    }
    // A thread belongs to its team even when started from private Discovery.
    let scope = input.project_id.unwrap_or(input.org_id);
    state
        .authz
        .check_in_tx(tx, actor, input.org_id, scope, "create")
        .await?;
    let mut request = json!({"orgId":input.org_id,"projectId":input.project_id,"idea":input.idea});
    if let Some(title) = title {
        request["title"] = json!(title);
    }
    request["scopeParentId"] = json!(scope);
    if !input.attachment_ids.is_empty() {
        request["attachmentIds"] = json!(input.attachment_ids);
    }
    if let Some(result) = claim_operation(
        tx,
        input.org_id,
        actor,
        &input.operation_id,
        "thread_create",
        &request,
    )
    .await?
    {
        return payload_id(&result, "id");
    }
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$5,'thread',false,$4)").bind(id).bind(input.org_id).bind(input.project_id).bind(actor).bind(scope).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,$3)")
        .bind(id)
        .bind(title.map_or_else(|| idea_title(&input.idea), str::to_owned))
        .bind(input.idea.trim())
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'owner')",
    )
    .bind(id)
    .bind(actor)
    .execute(&mut **tx)
    .await?;
    // Whoever starts a thread follows it.
    crate::thread_conversation::subscribe(
        tx,
        input.org_id,
        id,
        &[actor],
        crate::thread_conversation::Reason::Started,
    )
    .await?;
    // The brief is the thread text; documents are agent-authored OKF files (ADR 0007).
    let opening = Uuid::new_v4();
    sqlx::query("INSERT INTO workspace_messages(id,thread_id,author_id,text,operation_id) VALUES($1,$2,$3,$4,$5)").bind(opening).bind(id).bind(actor).bind(input.idea.trim()).bind(&input.operation_id).execute(&mut **tx).await?;
    attachments::link(
        tx,
        input.org_id,
        id,
        actor,
        opening,
        &input.attachment_ids,
        false,
    )
    .await?;
    audit(tx, input.org_id, actor, id, "thread_create", json!({})).await?;
    finish_operation(
        tx,
        input.org_id,
        actor,
        &input.operation_id,
        &json!({"id":id}),
    )
    .await?;
    Ok(id)
}

/// The message a thread was created with: its id and text. The agent is shown its text as
/// the thread's opening context on every turn, and its files with the first delivered turn.
pub(crate) async fn opening_message(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    thread: Uuid,
) -> AppResult<Option<(Uuid, String)>> {
    Ok(sqlx::query_as("SELECT m.id,m.text FROM workspace_threads t JOIN resources r ON r.id=t.id JOIN commands c ON c.org_id=r.org_id AND c.kind='thread_create' AND c.state='complete' AND c.result->>'id'=t.id::text JOIN workspace_messages m ON m.thread_id=t.id AND m.operation_id=c.operation_id AND m.author_id=c.actor_id AND m.context_id IS NULL AND m.provenance='{}'::jsonb WHERE t.id=$1 AND r.org_id=$2 AND r.kind='thread' ORDER BY m.created_at,m.id LIMIT 1")
        .bind(thread).bind(org).fetch_optional(conn).await?)
}
pub(crate) async fn resource_org(state: &AppState, id: Uuid) -> AppResult<Uuid> {
    sqlx::query_scalar("SELECT org_id FROM resources WHERE id=$1")
        .bind(id)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)
}
/// The most a thread's idea holds, in bytes, as [`validate_text`] measures it.
pub(crate) const IDEA_MAX: usize = 4000;

pub(crate) fn validate_text(value: &str, max: usize, message: &str) -> AppResult<()> {
    if value.trim().is_empty() || value.len() > max {
        Err(AppError::Invalid(message.into()))
    } else {
        Ok(())
    }
}
pub(crate) fn payload_id(value: &Value, key: &str) -> AppResult<Uuid> {
    value[key]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or_else(|| AppError::Invalid(format!("Provide a valid {key}.")))
}
/// The content hash an operation is claimed with.
pub(crate) fn request_hash(request: &Value) -> AppResult<String> {
    Ok(hex::encode(Sha256::digest(
        serde_json::to_vec(request).map_err(anyhow::Error::from)?,
    )))
}
pub(crate) async fn claim_operation(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    actor: Uuid,
    operation: &str,
    kind: &str,
    request: &Value,
) -> AppResult<Option<Value>> {
    validate_text(operation, 200, "Provide a stable operation ID.")?;
    let hash = request_hash(request)?;
    let inserted=sqlx::query("INSERT INTO commands(org_id,actor_id,operation_id,kind,payload_hash,request) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING").bind(org).bind(actor).bind(operation).bind(kind).bind(&hash).bind(request).execute(&mut **tx).await?.rows_affected();
    if inserted == 1 {
        return Ok(None);
    }
    let row=sqlx::query("SELECT kind,payload_hash,result,state FROM commands WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 FOR UPDATE").bind(org).bind(actor).bind(operation).fetch_one(&mut **tx).await?;
    if row.get::<String, _>("kind") != kind || row.get::<String, _>("payload_hash") != hash {
        return Err(AppError::Conflict(
            "Studio already used this request with different content. Reload the page and try again.".into(),
        ));
    }
    if let Some(result) = row.get::<Option<Value>, _>("result") {
        return Ok(Some(result));
    }
    if kind.starts_with("external:") {
        return Ok(Some(json!({"__pending":true})));
    }
    Err(AppError::Conflict(
        "This operation is awaiting a confirmed result. Retry with the same operation ID.".into(),
    ))
}
pub(crate) async fn finish_operation(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    actor: Uuid,
    operation: &str,
    result: &Value,
) -> AppResult<()> {
    sqlx::query("UPDATE commands SET result=$4,state='complete' WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3").bind(org).bind(actor).bind(operation).bind(result).execute(&mut **tx).await?;
    Ok(())
}
pub(crate) async fn audit(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    actor: Uuid,
    id: Uuid,
    action: &str,
    data: Value,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,$2,$3,$4,$5)",
    )
    .bind(org)
    .bind(actor)
    .bind(id)
    .bind(action)
    .bind(data)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
