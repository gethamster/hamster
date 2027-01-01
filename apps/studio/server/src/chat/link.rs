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
use studio_identity::auth::{CurrentUser, identity::Account};
pub(super) use studio_identity::chat_links::{
    APP_DISCONNECTED, DISCONNECTED_BY_MEMBER, Ended, LINK_MAX_AGE_DAYS, REPLACED, audience_changed,
    end,
};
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
        let earlier: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM chat_links WHERE install_id=$1 AND external_user_id=$2 AND revoked_at IS NULL")
            .bind(install)
            .bind(&chat_user)
            .fetch_all(&mut *tx)
            .await?;
        end(&mut tx, &earlier, Some(REPLACED)).await?;
        sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,$3,$4,$5)")
            .bind(Uuid::new_v4())
            .bind(install)
            .bind(&chat_user)
            .bind(user.user_id)
            .bind(grant.id)
            .execute(&mut *tx)
            .await?;
        audience_changed(&mut tx, &[install]).await?;
        // That waited for a suspension under way, which did not see this link.
        let member: bool = sqlx::query_scalar("SELECT authz_member_valid($1,$2)")
            .bind(org)
            .bind(user.user_id)
            .fetch_one(&mut *tx)
            .await?;
        if !member {
            return Err(AppError::Forbidden);
        }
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

/// Ends a link the worker found it cannot use, for the reason its state gives.
pub(super) async fn end_unusable(state: &AppState, link: Uuid) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    let ended = end(&mut tx, &[link], None).await?;
    tx.commit().await?;
    watch(state, ended);
    Ok(())
}

/// Checks each link that ended by age for use ([`lost_in_use`]), beside the caller: it can wait
/// for the sign-in service.
pub(super) fn watch(state: &AppState, ended: Vec<Ended>) {
    for link in ended.into_iter().filter(|link| link.reason == "expired") {
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(error) = lost_in_use(&state, &link).await {
                tracing::warn!(link = %link.id, %error, "expired chat link not checked for use");
            }
        });
    }
}

/// The member behind a link just used the app: the link lives on. It runs beside the request,
/// so it never delays or fails one. Call it only for an action the provider signed as
/// `chat_user`'s own, in the install's workspace.
pub(super) fn used(state: &AppState, install: Uuid, chat_user: &str) {
    let (state, chat_user) = (state.clone(), chat_user.to_owned());
    tokio::spawn(async move {
        if let Err(error) = extend(&state, install, &chat_user).await {
            tracing::warn!(%install, %error, "chat link not extended; the next use tries again");
        }
    });
}

/// Gives the link 30 days again once it has fewer than 15 left, up to [`LINK_MAX_AGE_DAYS`],
/// when the person is still a member with access and can still sign in. Otherwise the link is
/// left as it is: a refusal never ends it.
async fn extend(state: &AppState, install: Uuid, chat_user: &str) -> AppResult<bool> {
    // Almost always none: the date is far off, or can move no further.
    let due: Option<(Uuid, Uuid, Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT l.id,l.actor_id,i.org_id,c.id,c.project_id FROM chat_links l
         JOIN chat_installs i ON i.id=l.install_id AND i.revoked_at IS NULL
         JOIN agent_connections c ON c.id=l.connection_id AND c.revoked_at IS NULL
         WHERE l.install_id=$1 AND l.external_user_id=$2 AND l.revoked_at IS NULL
           AND c.expires_at>now() AND c.expires_at<now()+interval '15 days'
           AND c.expires_at<c.created_at+make_interval(days=>$3)",
    )
    .bind(install)
    .bind(chat_user)
    .bind(LINK_MAX_AGE_DAYS)
    .fetch_optional(&state.pool)
    .await?;
    let Some((link, actor_id, org_id, connection_id, home_project_id)) = due else {
        return Ok(false);
    };
    // Before the update, which holds the link: reading the role can lock the organization.
    let active = super::worker::ActiveLink {
        link,
        actor_id,
        org_id,
        connection_id,
        home_project_id,
    };
    if may_extend(state, &active).await? != Some(true) {
        return Ok(false);
    }
    let extended = sqlx::query(
        "UPDATE agent_connections c
         SET expires_at=least(now()+interval '30 days',c.created_at+make_interval(days=>$2))
         FROM (SELECT l.connection_id AS id,l.actor_id,i.org_id FROM chat_links l
               JOIN chat_installs i ON i.id=l.install_id AND i.revoked_at IS NULL
               JOIN agent_connections d ON d.id=l.connection_id
               JOIN projects p ON p.id=d.project_id AND p.archived_at IS NULL
               WHERE l.id=$1 AND l.revoked_at IS NULL AND authz_member_valid(i.org_id,l.actor_id)
               FOR SHARE OF l) due
         WHERE c.id=due.id AND c.actor_id=due.actor_id AND c.org_id=due.org_id
           AND c.revoked_at IS NULL AND c.token_hash IS NOT NULL
           AND c.expires_at>now() AND c.expires_at<now()+interval '15 days'
           AND c.expires_at<c.created_at+make_interval(days=>$2)",
    )
    .bind(link)
    .bind(LINK_MAX_AGE_DAYS)
    .execute(&state.pool)
    .await?
    .rows_affected()
        == 1;
    if extended {
        tracing::info!(%link, "chat link extended");
    }
    Ok(extended)
}

/// Whether the member still has access and can still sign in. `None` when the sign-in service
/// gave no answer.
async fn may_extend(
    state: &AppState,
    active: &super::worker::ActiveLink,
) -> AppResult<Option<bool>> {
    let link = active.link;
    if super::worker::member_base_grant(state, active)
        .await?
        .is_none()
    {
        tracing::info!(%link, reason = "no access", "chat link cannot be extended");
        return Ok(Some(false));
    }
    let account = studio_identity::auth::identity::account(state, active.actor_id).await?;
    if account != Account::Active {
        tracing::info!(%link, reason = ?account, "chat link cannot be extended");
    }
    Ok((account != Account::NoAnswer).then_some(account == Account::Active))
}

/// The option on the message that says everyone links again.
const AGAIN: &str = "link";
/// The option on the message about an unused link. The press is a use, so it keeps the link.
const KEEP: &str = "keep";

/// The day the connection `c` ends, as the request id of the message about it: one message for
/// each end date.
const END_DAY: &str = "(c.expires_at AT TIME ZONE 'UTC')::date::text";
/// Why the connection `c` is about to end, as a message's `detail.before`.
static BEFORE: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        "CASE WHEN c.expires_at>=c.created_at+make_interval(days=>{LINK_MAX_AGE_DAYS}) THEN 'max_age' ELSE 'unused' END"
    )
});
/// Whether the person behind the link `l` was told, before it, that the link ends when its
/// connection `c` just did.
pub(super) static TOLD: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        "EXISTS(SELECT 1 FROM chat_prompts told WHERE told.kind='relink' AND told.target_id=l.id AND told.message_ts IS NOT NULL AND told.request_id={END_DAY} AND told.detail->>'before'={})",
        *BEFORE
    )
});

/// Records one message for each live link that ends in the next three days. Everyone gets it,
/// also on Home only or with direct messages off: nothing else tells them before the link ends.
/// [`ending`] decides, when it is sent, whether it is still true.
///
/// A `quiet` row is one that an earlier version never sends: it would say "your link ended".
pub(super) async fn warn(conn: &mut sqlx::PgConnection) -> AppResult<()> {
    sqlx::query(&format!(
        "INSERT INTO chat_prompts(id,install_id,external_user_id,kind,target_id,request_id,detail)
         SELECT gen_random_uuid(),l.install_id,l.external_user_id,'relink',l.id,{END_DAY},jsonb_build_object('before',{},'quiet',true)
         FROM chat_links l JOIN chat_installs i ON i.id=l.install_id AND i.revoked_at IS NULL
         JOIN agent_connections c ON c.id=l.connection_id AND c.revoked_at IS NULL AND c.token_hash IS NOT NULL
         WHERE l.revoked_at IS NULL AND c.expires_at>now() AND c.expires_at<=now()+interval '3 days'
           AND authz_member_valid(i.org_id,l.actor_id)
         ON CONFLICT DO NOTHING",
        *BEFORE
    ))
    .execute(conn)
    .await?;
    Ok(())
}

/// What a `relink` prompt says now, with its buttons, or `None` when it is no longer true. Its
/// `detail.before` is `unused` or `max_age` for a link that is about to end on the date in its
/// request id ([`warn`]); without it, the link ended.
pub(super) async fn ending(
    state: &AppState,
    install: &super::Install,
    prompt: &super::prompts::Prompt,
) -> AppResult<Option<(String, Vec<Value>)>> {
    let app = install.provider.label();
    let Some(before) = prompt.detail["before"].as_str() else {
        let linked_again = live(&state.pool, install.id, &prompt.user).await?.is_some();
        // A person who lost access, or cannot sign in, could not use a new link. Without a
        // sign-in service to ask, or when it stays silent until the last try, access alone
        // decides: nobody gets neither message.
        let (actor_id, org_id, last_try): (Uuid, Uuid, bool) = sqlx::query_as(
            "SELECT l.actor_id,i.org_id,EXISTS(SELECT 1 FROM chat_prompts p WHERE p.id=$2 AND p.attempts>=$3)
             FROM chat_links l JOIN chat_installs i ON i.id=l.install_id WHERE l.id=$1",
        )
        .bind(prompt.target)
        .bind(prompt.id)
        .bind(super::prompts::MAX_POSTS)
        .fetch_one(&state.pool)
        .await?;
        let (reads, account) = standing(state, actor_id, org_id).await?;
        if account == Account::NoAnswer && !last_try {
            return Err(no_answer());
        }
        let can_link = !linked_again && reads && account != Account::Disabled;
        return Ok(can_link.then(|| {
            (
                format!("Your {app} link to {PRODUCT_NAME} ended. Send me any message and I will give you a new link."),
                Vec::new(),
            )
        }));
    };
    // The same link, still good, still ending on the day this message is for.
    let due: Option<(Uuid, Uuid, Uuid, Uuid, chrono::DateTime<chrono::Utc>)> =
        sqlx::query_as(&format!(
            "SELECT l.actor_id,i.org_id,c.id,c.project_id,c.expires_at
         FROM chat_links l JOIN chat_installs i ON i.id=l.install_id AND i.revoked_at IS NULL
         JOIN agent_connections c ON c.id=l.connection_id AND c.revoked_at IS NULL
         JOIN projects p ON p.id=c.project_id AND p.archived_at IS NULL
         WHERE l.id=$1 AND l.revoked_at IS NULL AND c.expires_at>now()
           AND {END_DAY}=$2 AND {}=$3
           AND authz_member_valid(i.org_id,l.actor_id)",
            *BEFORE
        ))
        .bind(prompt.target)
        .bind(&prompt.request)
        .bind(before)
        .fetch_optional(&state.pool)
        .await?;
    let Some((actor_id, org_id, connection_id, home_project_id, ends)) = due else {
        return Ok(None);
    };
    let active = super::worker::ActiveLink {
        link: prompt.target,
        actor_id,
        org_id,
        connection_id,
        home_project_id,
    };
    // A person who lost access, or cannot sign in, can neither keep the link nor link again.
    match may_extend(state, &active).await? {
        Some(true) => {}
        Some(false) => return Ok(None),
        None => return Err(no_answer()),
    }
    let day = ends.format("%-d %B");
    // An older app, or one made by hand, can lack buttons and Home.
    let buttons = install.app_version >= super::slack::MANIFEST_VERSION_ACTIONS;
    let (text, id, label) = if before == "max_age" {
        let how = if buttons {
            ""
        } else {
            " Send me any message after that day and I will give you a new link."
        };
        (
            format!(
                "Your {app} link to {PRODUCT_NAME} ends on {day}. For safety, everyone links again every {LINK_MAX_AGE_DAYS} days.{how}"
            ),
            AGAIN,
            "Link again",
        )
    } else {
        let how = if install.app_version >= super::slack::MANIFEST_VERSION_HOME {
            "press the button or open my Home tab"
        } else if buttons {
            "press the button"
        } else {
            "send me any message"
        };
        (
            format!(
                "Your {app} link to {PRODUCT_NAME} ends on {day}, because you have not used {PRODUCT_NAME} here for a while. To keep it, {how}."
            ),
            KEEP,
            "Keep my link",
        )
    };
    let options = if buttons {
        vec![json!({"id": id, "label": label})]
    } else {
        Vec::new()
    };
    Ok(Some((text, options)))
}

/// The sign-in service was silent: the message is tried again later.
fn no_answer() -> AppError {
    AppError::Unavailable("The sign-in service did not answer.".into())
}

/// Whether the member can read a project, and what the sign-in service says about them. It needs
/// no live link.
async fn standing(state: &AppState, actor: Uuid, org: Uuid) -> AppResult<(bool, Account)> {
    let readable = super::project_routing::readable_rows(state, actor, org, None).await?;
    let account = studio_identity::auth::identity::account(state, actor).await?;
    Ok((!readable.is_empty(), account))
}

/// The chat user's live link.
async fn live(pool: &sqlx::PgPool, install: Uuid, chat_user: &str) -> AppResult<Option<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT l.id FROM chat_links l JOIN agent_connections c ON c.id=l.connection_id
         WHERE l.install_id=$1 AND l.external_user_id=$2 AND l.revoked_at IS NULL
           AND c.revoked_at IS NULL AND c.expires_at>now()",
    )
    .bind(install)
    .bind(chat_user)
    .fetch_optional(pool)
    .await?)
}

/// A button was pressed on the message about `link`. "Keep my link" extends the link and says
/// until when. "Link again", or a link that ended since, gets a fresh link.
pub(super) async fn pressed(
    state: &AppState,
    install: &super::Install,
    message: &super::Message,
    link: Uuid,
    option: &str,
) -> AppResult<()> {
    if option != KEEP {
        return again(state, install, message, link).await;
    }
    // The press itself may have extended the link already ([`used`]).
    extend(state, install.id, &message.user).await?;
    let now: Option<(chrono::DateTime<chrono::Utc>, bool)> = sqlx::query_as(&format!(
        "SELECT c.expires_at,c.expires_at>now()+interval '15 days' OR {}='max_age'
         FROM chat_links l JOIN agent_connections c ON c.id=l.connection_id
         WHERE l.install_id=$1 AND l.external_user_id=$2 AND l.revoked_at IS NULL
           AND c.revoked_at IS NULL AND c.expires_at>now()",
        *BEFORE
    ))
    .bind(install.id)
    .bind(&message.user)
    .fetch_optional(&state.pool)
    .await?;
    let Some((ends, kept)) = now else {
        return again(state, install, message, link).await;
    };
    let text = if kept {
        format!(
            "I kept your {} link to {PRODUCT_NAME}. It now ends on {}.",
            install.provider.label(),
            ends.format("%-d %B")
        )
    } else {
        "I could not keep your link now. Press the button again in a few minutes. If that does not help, ask an admin of this instance.".to_owned()
    };
    super::worker::tell_private(install, message, &text).await
}

/// "Link again" was pressed on the message about `link`: a fresh link, shown only to them. The
/// message itself never holds one.
async fn again(
    state: &AppState,
    install: &super::Install,
    message: &super::Message,
    link: Uuid,
) -> AppResult<()> {
    let app = install.provider.label();
    if live(&state.pool, install.id, &message.user)
        .await?
        .is_some_and(|now| now != link)
    {
        let text = format!("Your {app} account is already linked again. You need to do nothing.");
        return super::worker::tell_private(install, message, &text).await;
    }
    let Some(url) = offer(state, install.id, &message.user, None).await? else {
        let text = "I gave you a link a moment ago. Use that link, or press the button again in two minutes.";
        return super::worker::tell_private(install, message, text).await;
    };
    let text = format!(
        "Open this link while signed in to {PRODUCT_NAME} to link again. It works once, for {OFFER_MINUTES} minutes."
    );
    let button = super::Button::Link {
        label: "Link my account",
        url: &url,
    };
    super::worker::tell_button(install, message, &text, button).await
}

/// Whether the person behind an `expired` link used the app in its last three days and would
/// still pass [`extend`]'s checks. Use should have kept such a link, so this is a fault. Use
/// after the end does not count: the message of a person who comes back can be what ends the
/// link. Home and commands are not stored, so a person who only uses those is not seen here.
async fn lost_in_use(state: &AppState, link: &Ended) -> AppResult<bool> {
    let used: Vec<Value> = sqlx::query_scalar(
        "SELECT e.envelope FROM chat_events e JOIN chat_installs i ON i.id=e.install_id
         JOIN chat_links l ON l.id=$3 JOIN agent_connections c ON c.id=l.connection_id
         WHERE e.install_id=$1 AND e.received_at>now()-interval '3 days' AND e.received_at<c.expires_at AND (
           (e.envelope->'event'->>'user'=$2 AND e.envelope->>'team_id'=i.workspace_id
             AND e.envelope->'event'->>'type' IN ('message','app_mention'))
           OR (e.envelope->>'user'=$2 AND e.envelope->>'team'=i.workspace_id))",
    )
    .bind(link.install_id)
    .bind(&link.external_user_id)
    .bind(link.id)
    .fetch_all(&state.pool)
    .await?;
    let in_use = used
        .iter()
        .any(|envelope| !super::slack::posted_by_app(&envelope["event"]));
    if !in_use || link.reason != "expired" {
        return Ok(false);
    }
    let (reads, account) = standing(state, link.actor_id, link.org_id).await?;
    let lost = reads && account == Account::Active;
    if lost {
        tracing::error!(link = %link.id, install = %link.install_id, "chat link expired while its member was using it");
    } else {
        tracing::info!(link = %link.id, ?account, "chat link of a recent user expired; it could not be extended");
    }
    Ok(lost)
}

#[cfg(test)]
mod life_tests;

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
            let mut tx = pool.begin().await?;
            super::end(&mut tx, &[link], Some(super::DISCONNECTED_BY_MEMBER)).await?;
            tx.commit().await?;
            assert!(policy().await? > linked);
            Ok(())
        })
        .await;
        // SAFETY: restore process environment after the stub calls complete.
        unsafe { std::env::remove_var("STUDIO_SLACK_API_URL") };
        result
    }
}
