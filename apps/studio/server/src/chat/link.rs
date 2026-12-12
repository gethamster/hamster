//! Linking a chat user to a member, for any provider. Studio sends the chat user a one-time link
//! privately; the member opens it while signed in to Studio, sees which chat account and
//! workspace it names, and confirms. Confirming creates the member's own agent connection for
//! the provider on the install's project, so an ask from the chat runs as that member with the
//! member's access, and revoking that connection stops it.
use crate::{
    AppState, agent_access,
    error::{AppError, AppResult},
};
use axum::{Json, Router, extract::State, routing::post};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use studio_identity::auth::CurrentUser;
use uuid::Uuid;

/// How long a link offer can be used.
const OFFER_MINUTES: i32 = 15;
/// A message is answered after linking only if it is at most this much older than the offer's
/// lifetime (the offer is made a moment after the message arrives).
const RESUME_GRACE_MINUTES: i32 = 5;

pub fn router() -> Router<AppState> {
    // The token travels in the body, never the path, so request logs do not hold it.
    Router::new()
        .route("/api/v1/chat/links/lookup", post(show))
        .route("/api/v1/chat/links/confirm", post(confirm))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Offer {
    token: String,
}

pub(super) fn digest(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// A one-time token: 32 random bytes, URL-safe. Only its [`digest`] is stored.
pub(super) fn one_time_token() -> AppResult<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| AppError::Unavailable("Hamster could not make a one-time link.".into()))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// A new offer for `chat_user`, as the Studio URL to send privately. `None` when an offer
/// went out in the last two minutes, so a burst of messages sends one link. `event` is the
/// message that needed the link: confirming the link answers it ([`resume`]). A retry of that
/// same event gets a new offer anyway, because its earlier send failed or its answer was lost;
/// the earlier link may have been shown after all, so it keeps working until it expires or
/// one of them is confirmed ([`use_offers`]).
pub(crate) async fn offer(
    state: &AppState,
    install: Uuid,
    chat_user: &str,
    event: Option<&str>,
) -> AppResult<Option<String>> {
    let token = one_time_token()?;
    let inserted = sqlx::query(
        "INSERT INTO chat_link_offers(token_hash,install_id,external_user_id,expires_at,event_id) SELECT $1,$2,$3,now()+make_interval(mins=>$4),$5 WHERE NOT EXISTS (SELECT 1 FROM chat_link_offers WHERE install_id=$2 AND external_user_id=$3 AND created_at>now()-interval '2 minutes' AND ($5::text IS NULL OR event_id IS DISTINCT FROM $5))",
    )
    .bind(digest(&token))
    .bind(install)
    .bind(chat_user)
    .bind(OFFER_MINUTES)
    .bind(event)
    .execute(&state.pool)
    .await?
    .rows_affected();
    Ok((inserted == 1).then(|| {
        format!(
            "{}/#chatLink={token}",
            state.config.origin().trim_end_matches('/')
        )
    }))
}

/// The live offer, its install and the install's project, or a refusal that says what to do.
async fn live_offer(
    conn: &mut sqlx::PgConnection,
    token: &str,
    lock: bool,
) -> AppResult<sqlx::postgres::PgRow> {
    let sql = format!(
        "SELECT o.install_id,o.external_user_id,o.event_id,o.used_at,o.expires_at<now() AS expired,i.org_id,i.workspace_id,i.workspace_name,i.provider,i.project_id,p.name AS project_name FROM chat_link_offers o JOIN chat_installs i ON i.id=o.install_id AND i.revoked_at IS NULL LEFT JOIN projects p ON p.id=i.project_id AND p.archived_at IS NULL WHERE o.token_hash=$1{}",
        if lock { " FOR UPDATE OF o" } else { "" }
    );
    let row = sqlx::query(&sql)
        .bind(digest(token))
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(AppError::NotFound)?;
    if row
        .get::<Option<chrono::DateTime<chrono::Utc>>, _>("used_at")
        .is_some()
        || row.get::<bool, _>("expired")
    {
        return Err(AppError::Conflict(
            "This link was used or has expired. Send the app a message in your chat to get a new link.".into(),
        ));
    }
    Ok(row)
}

/// Resolves the initial home project for linking a member: prefers `install_project` when
/// non-archived and readable by `actor_id`, otherwise the member's first readable non-archived
/// project in `org_id`.
async fn resolve_link_project(
    state: &AppState,
    actor_id: Uuid,
    org_id: Uuid,
    install_project: Option<Uuid>,
) -> AppResult<(Uuid, String)> {
    let candidates =
        super::project_routing::readable_candidates(state, actor_id, org_id, None).await?;
    if let Some(default_id) = install_project
        && let Some(found) = candidates.iter().find(|c| c.id == default_id)
    {
        return Ok((found.id, found.name.clone()));
    }
    if let Some(first) = candidates.first() {
        return Ok((first.id, first.name.clone()));
    }
    Err(AppError::Forbidden)
}

fn provider(row: &sqlx::postgres::PgRow) -> AppResult<super::Provider> {
    super::Provider::parse(row.get("provider")).ok_or(AppError::NotFound)
}

async fn show(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(Offer { token }): Json<Offer>,
) -> AppResult<Json<Value>> {
    let mut conn = state.pool.acquire().await?;
    let row = live_offer(&mut conn, &token, false).await?;
    drop(conn);
    let org: Uuid = row.get("org_id");
    let install_project: Option<Uuid> = row.get("project_id");
    let (_, project_name) =
        resolve_link_project(&state, user.user_id, org, install_project).await?;
    let chat_user: String = row.get("external_user_id");
    // The chat user's name, so the member sees whose account the link names, not only an id.
    let name = match super::install(&state, row.get("install_id")).await? {
        Some(install) => install
            .provider
            .user_name(&install, &chat_user)
            .await
            .unwrap_or_else(|error| {
                tracing::debug!(%error, "chat user name not read");
                None
            }),
        None => None,
    };
    Ok(Json(json!({
        "provider": provider(&row)?.label(),
        "externalUserId": chat_user,
        "userName": name,
        "workspaceId": row.get::<String, _>("workspace_id"),
        "workspaceName": row.get::<Option<String>, _>("workspace_name"),
        "projectName": project_name,
    })))
}

async fn confirm(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(Offer { token }): Json<Offer>,
) -> AppResult<Json<Value>> {
    let (install, org, chat_user, install_project, provider, event) = {
        let mut conn = state.pool.acquire().await?;
        let row = live_offer(&mut conn, &token, false).await?;
        (
            row.get::<Uuid, _>("install_id"),
            row.get::<Uuid, _>("org_id"),
            row.get::<String, _>("external_user_id"),
            row.get::<Option<Uuid>, _>("project_id"),
            provider(&row)?,
            row.get::<Option<String>, _>("event_id"),
        )
    };
    let (project, _) = resolve_link_project(&state, user.user_id, org, install_project).await?;
    // Checks `read` on the project for this member; a member without it gets no connection.
    let grant = agent_access::create_internal(
        &state,
        user.user_id,
        project,
        provider.as_str(),
        provider.label(),
    )
    .await?;
    let mut tx = state.pool.begin().await?;
    // The offer is used once: a second confirm racing this one finds it used and stops here.
    let row = live_offer(&mut tx, &token, true).await?;
    if row.get::<Uuid, _>("install_id") != install {
        return Err(AppError::Conflict(
            "This link no longer matches the chat app. Send the app a message to get a new link."
                .into(),
        ));
    }
    use_offers(&mut tx, &token, install, &chat_user, event.as_deref()).await?;
    // A chat user links to one member at a time; the earlier link's connection ends with it.
    sqlx::query("WITH ended AS (UPDATE chat_links SET revoked_at=now() WHERE install_id=$1 AND external_user_id=$2 AND revoked_at IS NULL RETURNING connection_id) UPDATE agent_connections SET revoked_at=now() WHERE id IN (SELECT connection_id FROM ended) AND revoked_at IS NULL")
        .bind(install)
        .bind(&chat_user)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,$3,$4,$5)")
        .bind(Uuid::new_v4())
        .bind(install)
        .bind(&chat_user)
        .bind(user.user_id)
        .bind(grant.id)
        .execute(&mut *tx)
        .await?;
    let resumed = match &event {
        Some(event) => resume(&mut tx, install, event).await?,
        None => false,
    };
    tx.commit().await?;
    tracing::info!(%install, provider = provider.as_str(), actor = %user.user_id, resumed, "chat user linked");
    let linked = if resumed {
        "You are linked. I am answering your message now.".to_owned()
    } else {
        format!(
            "You are linked. To ask your team's agent, {}.",
            provider.how_to_ask()
        )
    };
    if let Err(error) = super::worker::tell_direct(&state, install, &chat_user, &linked).await {
        tracing::warn!(%install, %error, "could not confirm the link in the chat");
    }
    Ok(Json(json!({"linked": true, "resumed": resumed})))
}

/// Marks the confirmed offer used, with every other offer sent for the same message, so a
/// second confirm for that message cannot replace the link or answer the message again.
async fn use_offers(
    conn: &mut sqlx::PgConnection,
    token: &str,
    install: Uuid,
    chat_user: &str,
    event: Option<&str>,
) -> AppResult<()> {
    sqlx::query("UPDATE chat_link_offers SET used_at=now() WHERE token_hash=$1 OR (install_id=$2 AND external_user_id=$3 AND event_id=$4 AND used_at IS NULL)")
        .bind(digest(token))
        .bind(install)
        .bind(chat_user)
        .bind(event)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Queues the message that needed the link again, so the worker answers it as the member who
/// just linked. Only a message received within the offer's lifetime, and handled already (the
/// link offer was its answer), is queued; anything older needs a new message.
async fn resume(conn: &mut sqlx::PgConnection, install: Uuid, event: &str) -> AppResult<bool> {
    Ok(sqlx::query("UPDATE chat_events SET state='queued',attempts=0,failure_code=NULL,next_attempt_at=now(),updated_at=now() WHERE install_id=$1 AND event_id=$2 AND state='done' AND received_at>now()-make_interval(mins=>$3)")
        .bind(install)
        .bind(event)
        .bind(OFFER_MINUTES + RESUME_GRACE_MINUTES)
        .execute(&mut *conn)
        .await?
        .rows_affected()
        == 1)
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_confirming_a_link_answers_only_a_recent_handled_message() -> anyhow::Result<()>
    {
        studio_db::test_util::isolated("chat_link_resume", |pool| async move {
            let (_, install) = crate::chat::worker::tests::install(&pool).await?;
            for (id, state, age) in [("fresh", "done", "1 minute"), ("old", "done", "30 minutes"), ("failed", "failed", "1 minute")] {
                sqlx::query(&format!("INSERT INTO chat_events(install_id,event_id,envelope,state,attempts,received_at) VALUES($1,$2,'{{}}',$3,1,now()-interval '{age}')"))
                    .bind(install).bind(id).bind(state).execute(&pool).await?;
            }
            let mut conn = pool.acquire().await?;
            assert!(super::resume(&mut conn, install, "fresh").await?, "the message that got the link is answered");
            assert!(!super::resume(&mut conn, install, "fresh").await?, "and only once");
            assert!(!super::resume(&mut conn, install, "old").await?, "a message older than the link's lifetime is not");
            assert!(!super::resume(&mut conn, install, "failed").await?, "a failed message is not");
            assert!(!super::resume(&mut conn, Uuid::new_v4(), "fresh").await?, "another install's event is not");
            let (state, attempts): (String, i64) = sqlx::query_as("SELECT state,attempts FROM chat_events WHERE event_id='fresh'")
                .fetch_one(&pool).await?;
            assert_eq!((state.as_str(), attempts), ("queued", 0));
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_confirming_a_link_uses_up_the_other_links_for_that_message()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_link_use", |pool| async move {
            let (_, install) = crate::chat::worker::tests::install(&pool).await?;
            for (token, user, event) in [
                ("first", "U1", Some("Ev1")),
                ("retry", "U1", Some("Ev1")),
                ("other", "U1", Some("Ev2")),
                ("plain", "U1", None),
                ("someone", "U2", Some("Ev1")),
            ] {
                sqlx::query("INSERT INTO chat_link_offers(token_hash,install_id,external_user_id,expires_at,event_id) VALUES($1,$2,$3,now()+interval '15 minutes',$4)")
                    .bind(super::digest(token)).bind(install).bind(user).bind(event).execute(&pool).await?;
            }
            let used = || async {
                let rows: Vec<(String,)> = sqlx::query_as("SELECT token_hash FROM chat_link_offers WHERE used_at IS NOT NULL")
                    .fetch_all(&pool).await?;
                let mut names: Vec<&str> = ["first", "retry", "other", "plain", "someone"]
                    .into_iter()
                    .filter(|name| rows.iter().any(|(hash,)| *hash == super::digest(name)))
                    .collect();
                names.sort_unstable();
                anyhow::Ok(names)
            };
            let mut conn = pool.acquire().await?;
            super::use_offers(&mut conn, "retry", install, "U1", Some("Ev1")).await?;
            assert_eq!(used().await?, ["first", "retry"], "only the links sent for that message are used up");
            super::use_offers(&mut conn, "plain", install, "U1", None).await?;
            assert_eq!(used().await?, ["first", "plain", "retry"], "a link without a message uses up only itself");
            Ok(())
        })
        .await
    }
}
