//! Incident posts in the project's chosen private channel (`chat_channel_posts`, kind
//! [`KIND`]). One row per incident per channel. Within [`STORM_MINUTES`] the first row leads:
//! later incidents are stored as `joined` rows pointing at it, and the leader's card is updated
//! in place with the count. A channel where someone may not read the project gets a minimal card.

use super::{CHANNEL_PURPOSE, Facts, STORM_MINUTES};
use crate::{
    AppState,
    chat::{Install, alignment, thread_list},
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
const MAX_POST_ATTEMPTS: i64 = 5;
const CLAIM_LEASE_SECS: f64 = 120.0;
const PRUNE_DAYS: i32 = 30;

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
    let leader: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT target_id,state FROM chat_channel_posts \
         WHERE install_id=$1 AND channel_id=$2 AND kind=$3 AND project_id=$4 AND target_id<>$5 \
           AND state IN ('open','posted') AND NOT detail ? 'leader' \
           AND created_at>now()-make_interval(mins=>$6) \
         ORDER BY created_at LIMIT 1 FOR UPDATE",
    )
    .bind(install)
    .bind(channel)
    .bind(KIND)
    .bind(project)
    .bind(facts.incident)
    .bind(STORM_MINUTES as i32)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((leader, state)) = leader {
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
        // A leader not posted yet shows the count when it is posted.
        if state == "posted" {
            sqlx::query(
                "UPDATE chat_channel_posts SET detail=detail||'{\"dirty\":true}'::jsonb,updated_at=now() \
                 WHERE install_id=$1 AND channel_id=$2 AND kind=$3 AND target_id=$4",
            )
            .bind(install)
            .bind(channel)
            .bind(KIND)
            .bind(leader)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    Ok(true)
}

/// The card: full, or minimal (nothing about the incident beyond its link).
pub(super) fn card(origin: &str, project: Uuid, incident: Uuid, latest: &Value, count: i64, minimal: bool) -> (Value, String, String) {
    let one = count <= 1;
    let link = if one {
        links::incident(origin, project, &incident.to_string())
    } else {
        links::signals_incidents(origin, project)
    };
    let open = if one { "Open incident" } else { "Open incidents" };
    if minimal {
        let title = if one {
            "A production incident opened.".to_owned()
        } else {
            format!("{count} production incidents opened.")
        };
        return (json!({"kind": "notice", "title": title, "open": open}), title, link);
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
    state: String,
    message_ts: Option<String>,
    attempts: i64,
}

/// Claims one post to send, or one posted card whose count changed.
async fn claim(pool: &PgPool) -> AppResult<Option<Post>> {
    let kinds: Vec<String> = KNOWN_KINDS.iter().map(|k| k.to_string()).collect();
    let row = sqlx::query(
        "UPDATE chat_channel_posts SET claimed_until=now()+make_interval(secs=>$2), \
           attempts=attempts+CASE WHEN state='open' THEN 1 ELSE 0 END, \
           detail=detail-'dirty',updated_at=now() \
         WHERE (install_id,channel_id,kind,target_id)=( \
           SELECT install_id,channel_id,kind,target_id FROM chat_channel_posts \
           WHERE kind=ANY($3) \
             AND ((state='open' AND attempts<$1) OR (state='posted' AND detail ? 'dirty')) \
             AND (claimed_until IS NULL OR claimed_until<=now()) \
             AND (next_attempt_at IS NULL OR next_attempt_at<=now()) \
           ORDER BY created_at FOR UPDATE SKIP LOCKED LIMIT 1) \
         RETURNING install_id,channel_id,target_id,project_id,state,message_ts,attempts",
    )
    .bind(MAX_POST_ATTEMPTS)
    .bind(CLAIM_LEASE_SECS)
    .bind(&kinds)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| Post {
        install: row.get("install_id"),
        channel: row.get("channel_id"),
        target: row.get("target_id"),
        project: row.get("project_id"),
        state: row.get("state"),
        message_ts: row.get("message_ts"),
        attempts: row.get("attempts"),
    }))
}

async fn finish(pool: &PgPool, post: &Post, state: &str, ts: Option<&str>, extra: Value) -> AppResult<()> {
    sqlx::query(
        "UPDATE chat_channel_posts SET state=$5,message_ts=COALESCE($6,message_ts),claimed_until=NULL, \
           next_attempt_at=NULL,detail=detail||$7,updated_at=now() \
         WHERE install_id=$1 AND channel_id=$2 AND kind=$3 AND target_id=$4",
    )
    .bind(post.install)
    .bind(&post.channel)
    .bind(KIND)
    .bind(post.target)
    .bind(state)
    .bind(ts)
    .bind(extra)
    .execute(pool)
    .await?;
    Ok(())
}

/// The bucket's size and newest incident's facts.
async fn bucket(pool: &PgPool, post: &Post) -> AppResult<(i64, Value)> {
    let (count, latest): (i64, Value) = sqlx::query_as(
        "SELECT count(*), (array_agg(detail ORDER BY created_at DESC))[1] FROM chat_channel_posts \
         WHERE install_id=$1 AND channel_id=$2 AND kind=$3 \
           AND (target_id=$4 OR detail->>'leader'=$4::text)",
    )
    .bind(post.install)
    .bind(&post.channel)
    .bind(KIND)
    .bind(post.target)
    .fetch_one(pool)
    .await?;
    Ok((count, latest))
}

/// Posts one waiting channel card, or updates one whose count changed. True when a row was handled.
pub(crate) async fn post_channel_next(state: &AppState) -> AppResult<bool> {
    let Some(post) = claim(&state.pool).await? else {
        return Ok(false);
    };
    let Some(install) = crate::chat::install(state, post.install).await? else {
        finish(&state.pool, &post, "closed", None, json!({"closedReason": "install_unavailable"})).await?;
        return Ok(true);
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
        finish(&state.pool, &post, "closed", None, json!({"closedReason": "project_unavailable"})).await?;
        return Ok(true);
    };
    let full = match alignment::check_post_audience(state, &install, org, post.project, &post.channel).await? {
        alignment::AudienceVerdict::Allow => true,
        alignment::AudienceVerdict::Refused(_) => false,
        alignment::AudienceVerdict::Stopped(stop) => {
            if post.state == "open" {
                finish(&state.pool, &post, "closed", None, json!({"closedReason": "channel_stopped"})).await?;
            }
            stopped(state, &install, post.project, &post.channel, &stop).await?;
            return Ok(true);
        }
    };
    let (count, latest) = bucket(&state.pool, &post).await?;
    let origin = state.config.origin().trim_end_matches('/').to_owned();
    let (card, text, link) = card(&origin, post.project, post.target, &latest, count, !full);
    let blocks = crate::chat::slack::prompt_card_blocks(&card, post.target, &[], &link);
    let sent = match post.message_ts.as_deref().filter(|_| post.state == "posted") {
        Some(ts) => crate::chat::slack::api::update_blocks(&install.token, &post.channel, ts, &text, blocks)
            .await
            .map(|_| ts.to_owned()),
        None => crate::chat::slack::api::post_blocks(&install.token, &post.channel, None, &text, blocks)
            .await
            .map(|(_, ts)| ts),
    };
    match sent {
        Ok(ts) => finish(&state.pool, &post, "posted", Some(&ts), json!({"full": full, "count": count})).await?,
        Err(error) => {
            tracing::warn!(project = %post.project, %error, "incident channel post failed");
            let permanent = alignment::is_permanent_slack_error(&error.to_string());
            if post.state == "posted" {
                // A count update that fails leaves the posted card as it was.
                finish(&state.pool, &post, "posted", None, json!({})).await?;
            } else if permanent || post.attempts >= MAX_POST_ATTEMPTS {
                finish(&state.pool, &post, "closed", None, json!({"closedReason": "post_failed"})).await?;
                if let Ok(Some(stop)) = thread_list::channel_stopped(&install.token, &post.channel).await {
                    stopped(state, &install, post.project, &post.channel, &stop).await?;
                }
            } else {
                sqlx::query(
                    "UPDATE chat_channel_posts SET claimed_until=NULL,next_attempt_at=now()+make_interval(secs=>$5),updated_at=now() \
                     WHERE install_id=$1 AND channel_id=$2 AND kind=$3 AND target_id=$4",
                )
                .bind(post.install)
                .bind(&post.channel)
                .bind(KIND)
                .bind(post.target)
                .bind(alignment::backoff_secs(post.attempts.min(i32::MAX.into()) as i32) as f64)
                .execute(&state.pool)
                .await?;
            }
        }
    }
    Ok(true)
}

/// Removes posts older than 30 days that are no longer waiting.
pub(crate) async fn prune(pool: &PgPool) -> AppResult<u64> {
    Ok(sqlx::query(
        "DELETE FROM chat_channel_posts WHERE created_at<now()-make_interval(days=>$1) AND state<>'open'",
    )
    .bind(PRUNE_DAYS)
    .execute(pool)
    .await?
    .rows_affected())
}

/// Hamster can no longer post in the channel: mark it on the setting, and when the channel was
/// the only destination, tell the admins once.
async fn stopped(
    state: &AppState,
    install: &Install,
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
    tracing::info!(%project, channel, reason = stop.reason.key(), "incident channel stopped");
    let Some(at) = at else { return Ok(()) };
    let choices = super::dm_choices(&state.pool, project).await?;
    if choices.admins || choices.adders {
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
        .map(|n| format!("#{n}"))
        .unwrap_or_else(|| "its incident channel".into());
    let title = format!(
        "Hamster can no longer post incidents for {project_name} in {name}, so nobody is told about them. Add Hamster back or choose another channel."
    );
    let detail = json!({
        "notice": true,
        "card": {"kind": "notice", "context": format!("Incident alerts · {project_name}"), "title": title,
                 "open": "Open Settings → Telemetry"},
        "text": title,
        "link": settings,
    });
    for user in crate::chat::slack::update_notice::linked_org_admins(&state.pool, install.id).await? {
        let item = crate::chat::prompts::Item {
            kind: "notice",
            target: project,
            request: format!("channel-stopped:{}", at.timestamp()),
            detail: detail.clone(),
        };
        crate::chat::prompts::insert(&state.pool, install.id, &user, &item).await?;
    }
    crate::chat::worker::wake_prompts();
    Ok(())
}
