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
use studio_core::PRODUCT_NAME;
use studio_identity::auth::CurrentUser;
use uuid::Uuid;

/// How long a link offer can be used.
const OFFER_MINUTES: i32 = 15;
/// The longest conversation or thread id an offer stores (`chat_link_offers`).
const PLACE_MAX: usize = 512;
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
    Ok(offer_in(state, install, chat_user, event, None)
        .await?
        .map(|(url, _)| url))
}

/// [`offer`], for a message others can read in `place`: its conversation and thread. The place
/// is stored with the offer. The flag is `true` when no earlier offer to this person names the
/// same place, so the thread still gets its public line ([`public_offer_line`]).
pub(super) async fn offer_in(
    state: &AppState,
    install: Uuid,
    chat_user: &str,
    event: Option<&str>,
    place: Option<(&str, &str)>,
) -> AppResult<Option<(String, bool)>> {
    // A place the columns would refuse must not cost the person their link.
    let (conversation, thread) = place
        .filter(|(conversation, thread)| {
            [conversation, thread]
                .iter()
                .all(|id| (1..=PLACE_MAX).contains(&id.chars().count()))
        })
        .unzip();
    let token = one_time_token()?;
    let first_here: Option<bool> = sqlx::query_scalar(
        "INSERT INTO chat_link_offers(token_hash,install_id,external_user_id,expires_at,event_id,conversation_id,thread_id) SELECT $1,$2,$3,now()+make_interval(mins=>$4),$5,$6,$7 WHERE NOT EXISTS (SELECT 1 FROM chat_link_offers WHERE install_id=$2 AND external_user_id=$3 AND created_at>now()-interval '2 minutes' AND ($5::text IS NULL OR event_id IS DISTINCT FROM $5)) \
         RETURNING thread_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM chat_link_offers earlier WHERE earlier.install_id=$2 AND earlier.external_user_id=$3 AND earlier.conversation_id=$6 AND earlier.thread_id=$7 AND earlier.token_hash<>$1)",
    )
    .bind(digest(&token))
    .bind(install)
    .bind(chat_user)
    .bind(OFFER_MINUTES)
    .bind(event)
    .bind(conversation)
    .bind(thread)
    .fetch_optional(&state.pool)
    .await?;
    Ok(first_here.map(|first_here| {
        let url = format!(
            "{}/#chatLink={token}",
            state.config.origin().trim_end_matches('/')
        );
        (url, first_here)
    }))
}

/// The public line others in the thread see after a private link offer. It never includes the
/// link. The person chose `name`, so it is made plain: no link, mention or formatting.
pub(crate) fn public_offer_line(name: Option<&str>) -> String {
    let name = name
        .unwrap_or_default()
        .replace(['*', '_', '~', '`', '\\', '[', ']', '|'], " ");
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let who = if name.is_empty() {
        "them".to_owned()
    } else {
        // Slack also links a bare `site.example`; the invisible space after the dot stops that.
        super::thread_list::slack_safe(&name).replace('.', ".\u{200b}")
    };
    format!("Sent {who} a private link to connect their {PRODUCT_NAME} account.")
}

/// The live offer, its install and the install's project, or a refusal that says what to do.
async fn live_offer(
    conn: &mut sqlx::PgConnection,
    token: &str,
    lock: bool,
) -> AppResult<sqlx::postgres::PgRow> {
    let sql = format!(
        "SELECT o.install_id,o.external_user_id,o.event_id,o.used_at,o.expires_at<now() AS expired,i.org_id,i.workspace_id,i.workspace_name,i.provider FROM chat_link_offers o JOIN chat_installs i ON i.id=o.install_id AND i.revoked_at IS NULL WHERE o.token_hash=$1{}",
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

/// The project the member's Slack grant starts in: their first readable non-archived project in
/// `org_id`. It is not a routing default: each message is routed to a project the member can read
/// (`project_routing`), and the grant covers it after a live read check.
async fn resolve_link_project(
    state: &AppState,
    actor_id: Uuid,
    org_id: Uuid,
) -> AppResult<(Uuid, String)> {
    let candidates =
        super::project_routing::readable_candidates(state, actor_id, org_id, None).await?;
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
    let (_, project_name) = resolve_link_project(&state, user.user_id, org).await?;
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
    let (install, org, chat_user, provider, event) = {
        let mut conn = state.pool.acquire().await?;
        let row = live_offer(&mut conn, &token, false).await?;
        (
            row.get::<Uuid, _>("install_id"),
            row.get::<Uuid, _>("org_id"),
            row.get::<String, _>("external_user_id"),
            provider(&row)?,
            row.get::<Option<String>, _>("event_id"),
        )
    };
    let (project, _) = resolve_link_project(&state, user.user_id, org).await?;
    // Checks `read` on the project for this member; a member without it gets no connection.
    let grant = agent_access::create_internal(
        &state,
        user.user_id,
        project,
        provider.as_str(),
        provider.label(),
    )
    .await?;
    let linked = async {
        let mut tx = state.pool.begin().await?;
        // One confirm at a time per chat user, so confirms of two links for one message queue
        // here instead of locking each other's offers.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!("chat-link:{install}:{chat_user}"))
            .execute(&mut *tx)
            .await?;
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
        audience_changed(&mut tx, &[install]).await?;
        let resumed = match &event {
            Some(event) => resume(&mut tx, install, event).await?,
            None => false,
        };
        tx.commit().await?;
        AppResult::Ok(resumed)
    }
    .await;
    let resumed = match linked {
        Ok(resumed) => resumed,
        Err(error) => {
            // The connection made for this confirm links nothing, so it ends here.
            let ended = async {
                agent_access::end_internal(
                    &mut *state.pool.acquire().await?,
                    grant.id,
                    provider.as_str(),
                )
                .await
            };
            if let Err(end) = ended.await {
                tracing::warn!(%install, error = %end, "could not end an unused chat link connection");
            }
            return Err(error);
        }
    };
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

/// Invalidate once per organization affected by this batch, in the writer's transaction.
pub(super) async fn audience_changed(
    tx: &mut sqlx::PgConnection,
    installs: &[Uuid],
) -> AppResult<()> {
    if !installs.is_empty() {
        sqlx::query("WITH changed AS (
            UPDATE organizations SET auth_revision=auth_revision+1
            WHERE id IN (SELECT org_id FROM chat_installs WHERE id=ANY($1))
            RETURNING id,auth_revision
        ) INSERT INTO authz_invalidation_outbox(org_id,revision) SELECT id,auth_revision FROM changed")
            .bind(installs).execute(tx).await?;
    }
    Ok(())
}

pub(super) async fn revoke(pool: &sqlx::PgPool, link: Uuid) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    let installs = sqlx::query_scalar("UPDATE chat_links SET revoked_at=now() WHERE id=$1 AND revoked_at IS NULL RETURNING install_id")
        .bind(link).fetch_all(&mut *tx).await?;
    audience_changed(&mut tx, &installs).await?;
    tx.commit().await?;
    Ok(())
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

    /// Two links for one message, opened by two members and confirmed at the same moment.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_two_links_for_one_message_confirmed_at_once_link_one_member()
    -> anyhow::Result<()> {
        confirm_at_once("retry").await
    }

    /// One link confirmed by two members at the same moment.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_one_link_confirmed_twice_at_once_links_once() -> anyhow::Result<()> {
        confirm_at_once("first").await
    }

    /// The owner confirms the link "first" while a teammate confirms `second`. Two outside
    /// transactions hold the message's two links, so both confirms are waiting before either
    /// moves. Releasing them in turn is the order in which, without one confirm at a time per
    /// chat user, each confirm would hold one link and wait for the other.
    async fn confirm_at_once(second: &'static str) -> anyhow::Result<()> {
        let _env_guard = crate::chat::slack::api::SLACK_API_URL_LOCK.lock().await;
        let stub = axum::Router::new().fallback(|| async {
            axum::Json(serde_json::json!({"ok": false, "error": "not_authed"}))
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        tokio::spawn(async move {
            let _ = axum::serve(listener, stub).await;
        });
        // SAFETY: serialized by SLACK_API_URL_LOCK across chat tests.
        unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &url) };
        let result = studio_db::test_util::isolated("chat_link_race", |pool| async move {
            let state = crate::chat::thread_list::tests::test_state(pool.clone()).await;
            let (owner, teammate, project) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            for (id, name) in [(owner, "Owner"), (teammate, "Teammate")] {
                sqlx::query("INSERT INTO users(id,name,email) VALUES($1,$2,$3)")
                    .bind(id).bind(name).bind(format!("{id}@example.test")).execute(&pool).await?;
            }
            let org = state.authz.bootstrap_org(owner).await?;
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Chat',$3)")
                .bind(project).bind(org).bind(format!("chat-{project}")).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{}',$3)")
                .bind(project).bind(org).bind(owner).execute(&pool).await?;
            let mut tx = pool.begin().await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                .bind(org).bind(teammate).execute(&mut *tx).await?;
            state.authz.grant_invited_member_in_tx(&mut tx, org, teammate).await?;
            tx.commit().await?;
            let install = Uuid::new_v4();
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id) VALUES($1,$2,'slack','T1','UBOT','token-ref',8,$3)")
                .bind(install).bind(org).bind(project).execute(&pool).await?;
            sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope,state,attempts) VALUES($1,'Ev1','{}','done',2)")
                .bind(install).execute(&pool).await?;
            for token in ["first", "retry"] {
                sqlx::query("INSERT INTO chat_link_offers(token_hash,install_id,external_user_id,expires_at,event_id) VALUES($1,$2,'U1',now()+interval '15 minutes','Ev1')")
                    .bind(super::digest(token)).bind(install).execute(&pool).await?;
            }
            let hold = |token: &'static str| {
                let pool = pool.clone();
                async move {
                    let mut tx = pool.begin().await?;
                    sqlx::query("SELECT 1 FROM chat_link_offers WHERE token_hash=$1 FOR UPDATE")
                        .bind(super::digest(token)).execute(&mut *tx).await?;
                    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *tx).await?;
                    anyhow::Ok((tx, pid))
                }
            };
            // Counts only sessions waiting, directly or through another waiter, on the two holds.
            let waiting = |holders: Vec<i32>, count: i64| {
                let pool = pool.clone();
                async move {
                    for _ in 0..500 {
                        let now: i64 = sqlx::query_scalar("WITH RECURSIVE blocked(pid) AS (SELECT unnest($1::int[]) UNION SELECT a.pid FROM pg_stat_activity a JOIN blocked b ON b.pid = ANY(pg_blocking_pids(a.pid))) SELECT count(*) - cardinality($1::int[]) FROM blocked")
                            .bind(&holders).fetch_one(&pool).await?;
                        if now >= count {
                            return anyhow::Ok(());
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                    anyhow::bail!("fewer than {count} confirms waiting on a lock")
                }
            };
            let confirm = |user: Uuid, token: &'static str| {
                let state = state.clone();
                tokio::spawn(async move {
                    super::confirm(
                        axum::extract::State(state),
                        super::CurrentUser { user_id: user, session_id: Uuid::new_v4() },
                        axum::Json(super::Offer { token: token.into() }),
                    )
                    .await
                    .map(|axum::Json(body)| body)
                })
            };
            let ((hold_first, first_pid), (hold_retry, retry_pid)) =
                (hold("first").await?, hold("retry").await?);
            let holders = vec![first_pid, retry_pid];
            let policy = || sqlx::query_scalar::<_,i64>("SELECT auth_revision FROM organizations WHERE id=$1").bind(org).fetch_one(&pool);
            let before=policy().await?;
            let owner_confirm = confirm(owner, "first");
            waiting(holders.clone(), 1).await?;
            let teammate_confirm = confirm(teammate, second);
            waiting(holders, 2).await?;
            hold_first.commit().await?;
            waiting(vec![retry_pid], 2).await?;
            hold_retry.commit().await?;
            let results = [(owner, owner_confirm.await?), (teammate, teammate_confirm.await?)];
            let winners: Vec<Uuid> = results.iter().filter(|(_, r)| r.is_ok()).map(|(user, _)| *user).collect();
            assert_eq!(winners.len(), 1, "one confirm links the chat user: {results:?}");
            let links: Vec<(Uuid, Uuid)> = sqlx::query_as("SELECT actor_id,connection_id FROM chat_links WHERE install_id=$1 AND external_user_id='U1' AND revoked_at IS NULL")
                .bind(install).fetch_all(&pool).await?;
            assert_eq!(links.len(), 1);
            assert_eq!(links[0].0, winners[0], "the chat user acts as the member who confirmed");
            let live: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM agent_connections WHERE revoked_at IS NULL")
                .fetch_all(&pool).await?;
            assert_eq!(live, vec![links[0].1], "no connection is left without its link");
            for (_, outcome) in &results {
                if let Err(error) = outcome {
                    assert!(
                        matches!(error, super::AppError::Conflict(_)),
                        "the other confirm is told its link was used, not a server error: {error:?}"
                    );
                }
            }
            let (state_now, attempts): (String, i64) = sqlx::query_as("SELECT state,attempts FROM chat_events WHERE event_id='Ev1'")
                .fetch_one(&pool).await?;
            assert_eq!((state_now.as_str(), attempts), ("queued", 0), "the message is queued to be answered once");
            let unused: i64 = sqlx::query_scalar("SELECT count(*) FROM chat_link_offers WHERE used_at IS NULL")
                .fetch_one(&pool).await?;
            assert_eq!(unused, 0);
            let linked = policy().await?;
            assert!(linked > before);
            let link = sqlx::query_scalar("SELECT id FROM chat_links WHERE install_id=$1 AND revoked_at IS NULL").bind(install).fetch_one(&pool).await?;
            super::revoke(&pool,link).await?;
            assert!(policy().await? > linked);
            Ok(())
        })
        .await;
        // SAFETY: restore process environment after the stub calls complete.
        unsafe { std::env::remove_var("STUDIO_SLACK_API_URL") };
        result
    }
}
