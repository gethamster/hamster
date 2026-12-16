//! A decision and its public discussion share one Slack reply. The event is a wake-up:
//! always read current activity after claiming the reply, even on retries and late deliveries.
use super::{Origin, list};
use crate::chat::{Install, audience, public_origin, slack};
use crate::{
    AppState,
    error::{AppError, AppResult},
    integrations::conversations::summary::first_sentence,
    knowledge_files,
    system_mcp::links,
};
use serde_json::{Value, json};
use tokio::time::{Duration, Instant, timeout_at};
use uuid::Uuid;

struct Proposal {
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    document: Uuid,
}

impl Proposal {
    async fn readable(
        &self,
        state: &AppState,
        install: &Install,
        channel: &str,
        kind: slack::UnfurlChannel,
        user: &str,
    ) -> AppResult<bool> {
        let actors = match kind {
            slack::UnfurlChannel::DirectIm => audience::linked_actor(state, install.id, user)
                .await?
                .map(|actor| vec![actor]),
            slack::UnfurlChannel::ClosedPrivate => {
                audience::private_linked_actors_verified_closed(state, install, channel).await?
            }
            _ => None,
        };
        let Some(actors) = actors.filter(|actors| !actors.is_empty()) else {
            return Ok(false);
        };
        for actor in &actors {
            if !audience::reads_all(state, *actor, self.org, self.project, &[self.thread]).await? {
                return Ok(false);
            }
        }
        Ok(knowledge_files::readable_by_all(
            state,
            self.org,
            self.project,
            &actors,
            vec![self.document],
        )
        .await?
        .contains(&self.document))
    }

    // A pending replacement's revision is filed against the accepted document but
    // documentId identifies the new decision. Never mix it with the settled reply.
    async fn history(&self, pool: &sqlx::PgPool) -> AppResult<Vec<Line>> {
        Ok(sqlx::query_as(
            "WITH latest AS (
                SELECT e.*, row_number() OVER (
                    PARTITION BY CASE WHEN kind='proposal' THEN 'revision' ELSE kind END
                    ORDER BY created_at DESC,id DESC) AS n
                FROM thread_activity e
                WHERE e.org_id=$1 AND e.project_id=$2 AND e.thread_id=$3 AND e.subject_kind='document'
                  AND ((e.kind IN ('proposal','comment','decision') AND e.subject_id=$4)
                    OR (e.kind='revision' AND coalesce(e.data->>'documentId',e.subject_id)=$4
                        AND e.data->>'amended' IS DISTINCT FROM 'true'))
            )
            SELECT e.kind,e.body,e.data,u.name AS actor,c.label AS agent,
                ARRAY(SELECT d.name FROM users d JOIN memberships m ON m.user_id=d.id
                    WHERE m.org_id=e.org_id AND m.active AND d.active AND d.id::text IN
                    (SELECT jsonb_array_elements_text(e.data->'deciders')) ORDER BY d.name) AS deciders
            FROM latest e
            LEFT JOIN users u ON u.id=e.actor_id
            LEFT JOIN agent_connections c ON c.id::text=e.data->>'connection'
                AND c.org_id=e.org_id AND c.actor_id=e.actor_id
            WHERE n=1 OR (e.kind='comment' AND n<=3) ORDER BY e.created_at DESC,e.id DESC")
            .bind(self.org).bind(self.project).bind(self.thread).bind(self.document.to_string())
            .fetch_all(pool).await?)
    }
}

#[derive(sqlx::FromRow)]
struct Line {
    kind: String,
    body: Option<String>,
    data: Value,
    actor: Option<String>,
    agent: Option<String>,
    deciders: Vec<String>,
}

fn plain(text: &str, limit: usize) -> String {
    list::fit_slack(&list::slack_safe_link_label(text, ""), limit)
}

fn prose(text: &str) -> String {
    let text = text.trim_start_matches(|c: char| c.is_whitespace() || c == '>');
    slack::api::plain(text.strip_prefix("Why:").unwrap_or(text).trim())
}

fn summary(history: &[Line], current: &Line, body: &str, url: &str) -> String {
    let title = plain(current.data["title"].as_str().unwrap_or("Proposal"), 160);
    let mut text = format!("*{title}*");
    if let Some(line) = crate::chat::unfurl::first_prose_line(body) {
        let sentence = first_sentence(&prose(&line));
        text.push_str(&format!("\n{}", plain(&sentence, 220)));
    }
    let mut who = plain(current.actor.as_deref().unwrap_or("Someone"), 60);
    if let Some(agent) = &current.agent {
        who.push_str(&format!("'s {}", plain(agent, 60)));
    }
    let count = current.data["to"].as_u64().unwrap_or(1);
    let versions = if count == 1 { "version" } else { "versions" };
    text.push_str(&format!("\n{who}, {count} {versions}"));
    for e in history.iter().filter(|e| e.kind == "comment").take(3) {
        let name = plain(e.actor.as_deref().unwrap_or("A reviewer"), 60);
        let comment = plain(
            &prose(&super::super::slack::markdown::strip_quote_indents(
                e.body.as_deref().unwrap_or_default(),
            )),
            220,
        );
        if !comment.is_empty() {
            text.push_str(&format!("\n{name} wrote “{comment}”"));
        }
    }
    let last = history
        .iter()
        .find(|e| e.kind != "comment")
        .unwrap_or(current);
    let (action, label) = if last.kind == "decision" {
        let verb = match last.data["action"].as_str() {
            Some("accept") => "accepted",
            Some("reject") => "rejected",
            _ => "retired",
        };
        (
            format!(
                "{} {verb} this proposal.",
                plain(last.actor.as_deref().unwrap_or("The decider"), 60)
            ),
            "View decision",
        )
    } else {
        let who = if current.deciders.is_empty() {
            "the decider".to_owned()
        } else {
            plain(&current.deciders.join(", "), 150)
        };
        (format!("Waiting for {who}."), "Decide in Hamster")
    };
    let link = list::slack_media_link(url, label, "View decision in Hamster");
    let footer = format!("\n{action} {link}");
    let room = list::SLACK_FIT.saturating_sub(footer.chars().count());
    list::fit_slack(&text, room) + footer.as_str()
}

#[derive(sqlx::FromRow)]
struct ReplyClaim {
    reply_claim_until: chrono::DateTime<chrono::Utc>,
    reply_ts: Option<String>,
    reply_body_hash: Option<String>,
}

pub(super) async fn sync(
    state: &AppState,
    install: &Install,
    origin: &Origin,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    data: &Value,
) -> AppResult<()> {
    let id = if data["change"] == "revision" {
        data["data"]["documentId"].as_str()
    } else {
        None
    };
    let Some(document) = id
        .or_else(|| data["about"]["id"].as_str())
        .and_then(|id| id.parse().ok())
    else {
        return Ok(());
    };
    let proposal = Proposal {
        org,
        project,
        thread,
        document,
    };
    let key = format!(
        "origin_proposal:{}:{}:{document}",
        origin.channel, origin.thread
    );
    // Two single-statement transactions. The expiry also identifies this attempt.
    // Finish Slack I/O well before another worker can reclaim an abandoned send.
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut claim = sqlx::query_as::<_, ReplyClaim>(
        "INSERT INTO slack_thread_list_events AS e (install_id,resource_id,event_key,reply_claim_until)
         VALUES ($1,$2,$3,clock_timestamp() + interval '2 minutes')
         ON CONFLICT (install_id,resource_id,event_key) DO UPDATE
            SET reply_claim_until = excluded.reply_claim_until
            WHERE e.reply_claim_until IS NULL OR e.reply_claim_until <= clock_timestamp()
         RETURNING reply_claim_until,reply_ts,reply_body_hash",
    )
    .bind(install.id)
    .bind(thread)
    .bind(&key)
    .fetch_optional(&state.pool)
    .await?
    // Let the durable sweep retry. The racing event may contain a newer revision
    // or audience change that the active sender has not seen.
    .ok_or_else(|| {
        AppError::Unavailable("Another update to this Slack reply is in progress.".into())
    })?;
    let result = timeout_at(
        deadline,
        deliver(state, install, origin, &proposal, &mut claim),
    )
    .await
    .unwrap_or_else(|_| Err(AppError::Unavailable("The Slack reply timed out.".into())));

    // Release even after errors, skipped posts and replays. A late worker must
    // neither clear a newer claim nor overwrite its receipt.
    let saved = sqlx::query(
        "UPDATE slack_thread_list_events
         SET reply_ts=$5,reply_body_hash=$6,reply_claim_until=NULL
         WHERE install_id=$1 AND resource_id=$2 AND event_key=$3 AND reply_claim_until=$4",
    )
    .bind(install.id)
    .bind(thread)
    .bind(key)
    .bind(claim.reply_claim_until)
    .bind(claim.reply_ts)
    .bind(claim.reply_body_hash)
    .execute(&state.pool)
    .await?;
    if saved.rows_affected() != 1 {
        return Err(AppError::Unavailable(
            "Another update took over this Slack reply.".into(),
        ));
    }
    result
}

async fn deliver(
    state: &AppState,
    install: &Install,
    origin: &Origin,
    proposal: &Proposal,
    claim: &mut ReplyClaim,
) -> AppResult<()> {
    let Proposal {
        project,
        thread,
        document,
        ..
    } = *proposal;
    let history = proposal.history(&state.pool).await?;
    let public = public_origin(state);
    let Some(current) = history
        .iter()
        .find(|e| matches!(e.kind.as_str(), "proposal" | "revision"))
    else {
        return Ok(());
    };

    let info = slack::api::call(
        &install.token,
        "conversations.info",
        json!({"channel":origin.channel}),
    )
    .await?;
    let channel = &info["channel"];
    let user = channel["user"].as_str().unwrap_or_default();
    let kind = slack::unfurl_channel_kind(channel, user);
    if kind == slack::UnfurlChannel::Ineligible {
        return Ok(());
    }
    let readable = proposal
        .readable(state, install, &origin.channel, kind, user)
        .await
        .unwrap_or(false);
    let text = if readable {
        // Activity contains an edit note, not the proposal. Read only the version
        // named by this activity, after everyone has passed the document check.
        let revision = serde_json::from_value(current.data["revision"].clone())
            .map_err(anyhow::Error::from)?;
        let body = knowledge_files::artifacts::body_at(state, document, revision).await?;
        let url = links::document(&public, project, &document.to_string());
        summary(&history, current, &body, &url)
    } else {
        let link = list::thread_url_for_origin(&public, thread);
        format!(
            "A proposal changed. {}",
            list::slack_media_link(&link, "Sign in to view the thread", "Sign in to Hamster")
        )
    };
    let blocks = if readable {
        let target = crate::chat::decision_view::DecisionRef::ProjectDoc {
            project_id: project,
            doc_id: document,
        };
        vec![
            json!({
                "type": "section",
                "text": {"type": "mrkdwn", "text": slack::api::bounded_section(&text)},
            }),
            json!({
                "type": "actions",
                "elements": [crate::chat::decision_view::read_document_button(
                    &target,
                    "Read proposal",
                    slack::OPEN_DECISION_ACTION_ID,
                )],
            }),
        ]
    } else {
        Vec::new()
    };
    let hash = list::body_hash(&text);
    if claim.reply_body_hash.as_ref() == Some(&hash) {
        return Ok(());
    }
    match &claim.reply_ts {
        Some(ts) => {
            let updated = if blocks.is_empty() {
                slack::api::update_mrkdwn(&install.token, &origin.channel, ts, &text).await?
            } else {
                match slack::api::update_blocks(&install.token, &origin.channel, ts, &text, blocks)
                    .await
                {
                    Ok(ok) => ok,
                    Err(error) if slack::refused_blocks(&error) => {
                        slack::api::update_mrkdwn(&install.token, &origin.channel, ts, &text)
                            .await?
                    }
                    Err(error) => return Err(error),
                }
            };
            if !updated {
                tracing::warn!(%thread, %document, "Slack could not edit the proposal reply");
                return Ok(());
            }
        }
        None => {
            let posted_ts = if blocks.is_empty() {
                slack::api::post_in_thread_raw_mrkdwn_ts(
                    &install.token,
                    &origin.channel,
                    &origin.thread,
                    &text,
                )
                .await?
            } else {
                match slack::api::post_in_thread_mrkdwn(
                    &install.token,
                    &origin.channel,
                    &origin.thread,
                    &text,
                    blocks,
                )
                .await
                {
                    Ok(ts) => ts,
                    Err(error) if slack::refused_blocks(&error) => {
                        slack::api::post_in_thread_raw_mrkdwn_ts(
                            &install.token,
                            &origin.channel,
                            &origin.thread,
                            &text,
                        )
                        .await?
                    }
                    Err(error) => return Err(error),
                }
            };
            claim.reply_ts = Some(posted_ts);
        }
    };
    claim.reply_body_hash = Some(hash);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_latest_proposal_and_three_comments_precede_the_decision() {
        let mut history = Vec::new();
        for version in (1..=6).rev() {
            for kind in ["comment", "revision"] {
                history.push(Line {
                    kind: kind.into(),
                    actor: Some("A very long name ".repeat(10)),
                    agent: Some("Grok Bot".into()),
                    body: Some(format!(
                        "{kind} {version} <!channel> @here {}",
                        "👋".repeat(500)
                    )),
                    data: json!({"to":version,"title":"Imports"}),
                    deciders: vec!["Priya".into()],
                });
            }
        }
        let url = "https://example.test/decision";
        let text = summary(
            &history,
            &history[1],
            "# Imports\nRetry **once**. More detail.",
            url,
        );
        assert_eq!(
            crate::chat::slack::markdown::find_quote_indent(&json!({"text": text})),
            None
        );
        assert!(text.chars().count() <= list::SLACK_FIT);
        assert!(text.starts_with("*Imports*\nRetry once.\n"));
        assert!(text.contains("Grok Bot, 6 versions"));
        assert!(!text.contains("revision") && !text.contains("More detail"));
        assert!(text.contains("comment 6") && text.contains("comment 4"));
        assert!(!text.contains("comment 3") && !text.contains("\n>"));
        assert!(!text.contains("<!channel>") && !text.contains("@here"));
        assert!(
            text.ends_with("Waiting for Priya. <https://example.test/decision|Decide in Hamster>")
        );
        history.insert(
            0,
            Line {
                kind: "decision".into(),
                actor: Some("Priya".into()),
                agent: None,
                body: None,
                data: json!({"action":"accept"}),
                deciders: vec![],
            },
        );
        let text = summary(&history, &history[2], "Retry once.", url);
        assert!(text.contains("Priya accepted this proposal."));
        assert!(!text.contains("Decide in Hamster"));
    }
}
