//! Incident posts in the project's chosen private channel (`chat_channel_posts`, kind
//! [`KIND`]). One row per incident per channel. Within [`STORM_MINUTES`] the first row leads:
//! later incidents are stored as `joined` rows pointing at it, and the leader's card is updated
//! in place with the count. A leader Slack has not taken yet holds every incident until it is
//! posted, so an outage delays incidents and loses none. A channel where someone may not read
//! the project gets a minimal card.
//!
//! The leader's `detail.size` counts its incidents and `detail.count` those its message shows;
//! the message is edited while they differ.

use super::{CHANNEL_PURPOSE, Facts, KEEP_DAYS, STORM_MINUTES, code};
use crate::{
    AppState,
    chat::{Install, alignment, slack::api, thread_list},
    error::AppResult,
    system_mcp::links::{self, ProjectSettingsPage},
};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use uuid::Uuid;

pub(super) const KIND: &str = "incident";
/// Kinds this code knows how to post. Claims filter on it, so an older pod never claims a kind
/// added later.
const KNOWN_KINDS: &[&str] = &[KIND];
const CLAIM_LEASE_SECS: f64 = 120.0;

/// Stores the incident for the channel, joined to an open bucket when there is one. True when
/// something new waits to be posted or refreshed.
pub(super) async fn queue(
    pool: &PgPool,
    install: Uuid,
    channel: &str,
    project: Uuid,
    facts: &Facts,
) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    let detail = json!({
        "what": facts.what,
        "projectName": facts.project_name,
        "openedAt": facts.opened_at,
    });
    let added = sqlx::query(
        "INSERT INTO chat_channel_posts(install_id,channel_id,kind,target_id,project_id,detail) \
         VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING",
    )
    .bind(install)
    .bind(channel)
    .bind(KIND)
    .bind(facts.incident)
    .bind(project)
    .bind(&detail)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if added == 0 {
        return Ok(false);
    }
    // The row lock orders this with `finish`: either it sees the new size, or the leader is
    // closed and this incident leads.
    let leader: Option<Uuid> = sqlx::query_scalar(
        "SELECT target_id FROM chat_channel_posts \
         WHERE install_id=$1 AND channel_id=$2 AND kind=$3 AND project_id=$4 AND target_id<>$5 \
           AND (state='open' OR (state='posted' \
             AND COALESCE((detail->>'postedAt')::timestamptz,created_at)>now()-make_interval(mins=>$6))) \
         ORDER BY created_at DESC LIMIT 1 FOR UPDATE",
    )
    .bind(install)
    .bind(channel)
    .bind(KIND)
    .bind(project)
    .bind(facts.incident)
    .bind(STORM_MINUTES)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(leader) = leader {
        sqlx::query(
            "UPDATE chat_channel_posts SET state='joined',detail=detail||jsonb_build_object('leader',$5::text),updated_at=now() \
             WHERE install_id=$1 AND channel_id=$2 AND kind=$3 AND target_id=$4",
        )
        .bind(install)
        .bind(channel)
        .bind(KIND)
        .bind(facts.incident)
        .bind(leader.to_string())
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE chat_channel_posts SET updated_at=now(), \
               detail=detail||jsonb_build_object('size',COALESCE((detail->>'size')::bigint,1)+1) \
             WHERE install_id=$1 AND channel_id=$2 AND kind=$3 AND target_id=$4",
        )
        .bind(install)
        .bind(channel)
        .bind(KIND)
        .bind(leader)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// The card: full, or minimal (nothing about the incident beyond its link).
pub(super) fn card(
    origin: &str,
    project: Uuid,
    incident: Uuid,
    latest: &Value,
    count: i64,
    minimal: bool,
) -> (Value, String, String) {
    let one = count <= 1;
    let link = if one {
        links::incident(origin, project, &incident.to_string())
    } else {
        links::signals_incidents(origin, project)
    };
    let open = if one {
        "Open incident"
    } else {
        "Open incidents"
    };
    if minimal {
        let title = if one {
            "A production incident opened.".to_owned()
        } else {
            format!("{count} production incidents opened.")
        };
        return (
            json!({"kind": "notice", "title": title, "open": open}),
            title,
            link,
        );
    }
    let what = latest["what"].as_str().unwrap_or("A production incident");
    let project_name = latest["projectName"].as_str().unwrap_or("a project");
    let title = if one {
        what.to_owned()
    } else {
        format!("{count} production incidents opened. Latest: {what}")
    };
    let mut card = json!({
        "kind": "notice",
        "context": format!("New incident · {project_name}"),
        "title": title,
        "verbatim": true,
        "open": open,
        "footer": {
            "text": "Posted because of the incident alerts in",
            "label": "Settings → Telemetry",
            "url": links::project_settings(origin, project, ProjectSettingsPage::Telemetry),
        },
    });
    if let Some(at) = latest["openedAt"].as_i64() {
        card["at"] = json!(at);
    }
    let text = format!("New incident in {project_name}: {title}");
    (card, text, link)
}

struct Post {
    install: Uuid,
    channel: String,
    target: Uuid,
    project: Uuid,
    /// The posted message, when there is one: it is edited.
    message_ts: Option<String>,
    attempts: i32,
    /// Incidents this message stands for.
    size: i64,
}

/// Claims one post to send, or one posted card whose count changed.
async fn claim(pool: &PgPool) -> AppResult<Option<Post>> {
    let row = sqlx::query(
        "UPDATE chat_channel_posts SET claimed_until=now()+make_interval(secs=>$1),attempts=attempts+1,updated_at=now() \
         WHERE (install_id,channel_id,kind,target_id)=( \
           SELECT install_id,channel_id,kind,target_id FROM chat_channel_posts \
           WHERE kind=ANY($2) \
             AND (state='open' OR (state='posted' \
               AND COALESCE((detail->>'size')::bigint,1)>COALESCE((detail->>'count')::bigint,1))) \
             AND (claimed_until IS NULL OR claimed_until<=now()) \
             AND (next_attempt_at IS NULL OR next_attempt_at<=now()) \
           ORDER BY created_at FOR UPDATE SKIP LOCKED LIMIT 1) \
         RETURNING install_id,channel_id,target_id,project_id,message_ts,attempts, \
           COALESCE((detail->>'size')::bigint,1) AS size",
    )
    .bind(CLAIM_LEASE_SECS)
    .bind(KNOWN_KINDS)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| Post {
        install: row.get("install_id"),
        channel: row.get("channel_id"),
        target: row.get("target_id"),
        project: row.get("project_id"),
        message_ts: row.get("message_ts"),
        attempts: row.get("attempts"),
        size: row.get("size"),
    }))
}

/// Ends this claim. `detail.count` is the size that was claimed, so an incident that joined
/// since leaves the row due for an edit.
async fn finish(
    pool: &PgPool,
    post: &Post,
    state: &str,
    ts: Option<&str>,
    extra: Value,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE chat_channel_posts SET state=$5,message_ts=COALESCE($6,message_ts),attempts=0,claimed_until=NULL, \
           next_attempt_at=NULL,updated_at=now(), \
           detail=detail||jsonb_build_object('count',$7::bigint)||$8 \
             ||CASE WHEN $5='posted' AND message_ts IS NULL THEN jsonb_build_object('postedAt',now()) ELSE '{}'::jsonb END \
         WHERE install_id=$1 AND channel_id=$2 AND kind=$3 AND target_id=$4",
    )
    .bind(post.install)
    .bind(&post.channel)
    .bind(KIND)
    .bind(post.target)
    .bind(state)
    .bind(ts)
    .bind(post.size)
    .bind(extra)
    .execute(pool)
    .await?;
    Ok(())
}

/// A message that will not be sent or edited: an unposted row closes, a posted one stays as it is.
async fn give_up(pool: &PgPool, post: &Post, reason: &str) -> AppResult<()> {
    let state = if post.message_ts.is_some() {
        "posted"
    } else {
        "closed"
    };
    finish(pool, post, state, None, json!({"closedReason": reason})).await
}

/// Tries again later (5 s, then longer, at most 5 minutes apart) until [`prune`] removes the row.
async fn retry_later(pool: &PgPool, post: &Post) -> AppResult<()> {
    sqlx::query(
        "UPDATE chat_channel_posts SET claimed_until=NULL,next_attempt_at=now()+make_interval(secs=>$5),updated_at=now() \
         WHERE install_id=$1 AND channel_id=$2 AND kind=$3 AND target_id=$4",
    )
    .bind(post.install)
    .bind(&post.channel)
    .bind(KIND)
    .bind(post.target)
    .bind(alignment::backoff_secs(post.attempts) as f64)
    .execute(pool)
    .await?;
    Ok(())
}

/// The newest incident's facts in this bucket.
async fn latest(pool: &PgPool, post: &Post) -> AppResult<Value> {
    Ok(sqlx::query_scalar(
        "SELECT detail FROM chat_channel_posts \
         WHERE install_id=$1 AND channel_id=$2 AND kind=$3 \
           AND (target_id=$4 OR detail->>'leader'=$4::text) \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(post.install)
    .bind(&post.channel)
    .bind(KIND)
    .bind(post.target)
    .fetch_one(pool)
    .await?)
}

/// Posts one waiting channel card, or updates one whose count changed. True when a row was handled.
pub(crate) async fn post_channel_next(state: &AppState) -> AppResult<bool> {
    let Some(post) = claim(&state.pool).await? else {
        return Ok(false);
    };
    if let Err(error) = deliver(state, &post).await {
        tracing::warn!(project = %post.project, %error, "incident channel post failed; tried again later");
        retry_later(&state.pool, &post).await?;
    }
    Ok(true)
}

/// Any error returned here is tried again.
async fn deliver(state: &AppState, post: &Post) -> AppResult<()> {
    let Some(install) = crate::chat::install(state, post.install).await? else {
        return give_up(&state.pool, post, "install_unavailable").await;
    };
    let org: Option<Uuid> = sqlx::query_scalar(
        "SELECT p.org_id FROM projects p JOIN chat_installs i ON i.org_id=p.org_id AND i.id=$2 AND i.revoked_at IS NULL \
         WHERE p.id=$1 AND p.archived_at IS NULL",
    )
    .bind(post.project)
    .bind(install.id)
    .fetch_optional(&state.pool)
    .await?;
    let Some(org) = org else {
        return give_up(&state.pool, post, "project_unavailable").await;
    };
    let full =
        match alignment::check_post_audience(state, &install, org, post.project, &post.channel)
            .await?
        {
            alignment::AudienceVerdict::Allow => true,
            alignment::AudienceVerdict::Refused(_) => false,
            alignment::AudienceVerdict::Stopped(stop) => {
                stopped(state, &install, org, post.project, &post.channel, &stop).await?;
                return give_up(&state.pool, post, "channel_stopped").await;
            }
        };
    let origin = state.config.origin().trim_end_matches('/').to_owned();
    let latest = latest(&state.pool, post).await?;
    let (card, text, link) = card(
        &origin,
        post.project,
        post.target,
        &latest,
        post.size,
        !full,
    );
    let blocks = crate::chat::slack::prompt_card_blocks(&card, post.target, &[], &link);
    let id = post.target.to_string();
    // An earlier try may have reached Slack before its answer was saved: edit that message.
    let posted = match &post.message_ts {
        Some(ts) => Some(ts.clone()),
        None if post.attempts > 1 => {
            api::find_alignment_card_in_history(&install.token, &post.channel, &id)
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(project = %post.project, %error, "incident channel history did not load");
                    None
                })
        }
        None => None,
    };
    let sent = match posted {
        Some(ts) => api::update_blocks(&install.token, &post.channel, &ts, &text, blocks)
            .await
            .map(|_| ts),
        None => {
            let metadata =
                json!({"event_type": "hamster_incident_post", "event_payload": {"card_id": id}});
            api::post_blocks_with_metadata(
                &install.token,
                &post.channel,
                None,
                &text,
                blocks,
                metadata,
            )
            .await
            .map(|(_, ts)| ts)
        }
    };
    match sent {
        Ok(ts) => {
            finish(
                &state.pool,
                post,
                "posted",
                Some(&ts),
                json!({"full": full}),
            )
            .await
        }
        Err(error) if alignment::is_permanent_slack_error(&error.to_string()) => {
            tracing::warn!(project = %post.project, %error, "Slack refused an incident channel post");
            if let Some(stop) = thread_list::channel_stopped(&install.token, &post.channel).await? {
                stopped(state, &install, org, post.project, &post.channel, &stop).await?;
            }
            give_up(&state.pool, post, "post_failed").await
        }
        Err(error) => Err(error),
    }
}

/// Removes posts older than [`KEEP_DAYS`].
pub(crate) async fn prune(pool: &PgPool) -> AppResult<u64> {
    Ok(
        sqlx::query(
            "DELETE FROM chat_channel_posts WHERE created_at<now()-make_interval(days=>$1)",
        )
        .bind(KEEP_DAYS)
        .execute(pool)
        .await?
        .rows_affected(),
    )
}

/// Hamster can no longer post in the channel: mark it on the setting, and when nobody gets a DM
/// about incidents either, tell the admins who read the project once.
async fn stopped(
    state: &AppState,
    install: &Install,
    org: Uuid,
    project: Uuid,
    channel: &str,
    stop: &thread_list::ChannelStop,
) -> AppResult<()> {
    let at: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
        "UPDATE chat_project_channels SET stopped_at=now(),updated_at=now() \
         WHERE install_id=$1 AND project_id=$2 AND purpose=$3 AND channel_id=$4 AND stopped_at IS NULL \
         RETURNING stopped_at",
    )
    .bind(install.id)
    .bind(project)
    .bind(CHANNEL_PURPOSE)
    .bind(channel)
    .fetch_optional(&state.pool)
    .await?;
    let Some(at) = at else { return Ok(()) };
    tracing::info!(%project, channel, reason = stop.reason.key(), "incident channel stopped");
    if !super::recipients(&state.pool, org, project)
        .await?
        .is_empty()
    {
        return Ok(());
    }
    let project_name: String = sqlx::query_scalar("SELECT name FROM projects WHERE id=$1")
        .bind(project)
        .fetch_one(&state.pool)
        .await?;
    let origin = state.config.origin().trim_end_matches('/').to_owned();
    let settings = links::project_settings(&origin, project, ProjectSettingsPage::Telemetry);
    let name = stop
        .channel_name
        .as_deref()
        .map(|n| code(&format!("#{n}")))
        .unwrap_or_else(|| "its incident channel".into());
    let title = format!(
        "Hamster can no longer post incidents for {} in {name}, so nobody is told about them. Add Hamster back or choose another channel.",
        code(&project_name)
    );
    let detail = json!({
        "notice": true,
        "channelStopped": true,
        "card": {"kind": "notice", "context": format!("Incident alerts · {project_name}"), "title": title,
                 "verbatim": true, "open": "Open Settings → Telemetry"},
        "text": title,
        "link": settings,
    });
    let admins = super::reading_admins(&state.pool, org, project).await?;
    if admins.is_empty() {
        tracing::warn!(%project, "incident channel stopped and no admin can be told in Slack");
    }
    for (install, user, _) in admins {
        let item = crate::chat::prompts::Item {
            kind: "notice",
            target: project,
            request: format!("channel-stopped:{}", at.timestamp()),
            detail: detail.clone(),
        };
        crate::chat::prompts::insert(&state.pool, install, &user, &item).await?;
    }
    crate::chat::worker::wake_prompts();
    Ok(())
}
