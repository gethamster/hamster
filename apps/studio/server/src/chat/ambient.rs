//! Ambient engagement (features/slack-and-teams-team-bots.md, Tier 2). No trial phase: every
//! channel the bot is in takes part, and people remove the bot from a channel to stop it. An
//! operator can leave a channel out with `chat_channels.ambient = 'off'`.
//!
//! Ingress buffers a channel's unaddressed messages (`buffer`). After a quiet window the worker takes the burst
//! (`step`), drops it if it is too short, searches the project's knowledge for items every
//! member of the organization may read, and, when something clears the retrieval floor, asks
//! the decision model whether a short note would help (`decide`). Every burst ends as one
//! `chat_decisions` row: the candidates with scores, the full answer vector, the thresholds and
//! the mode the bot would use. Posting is not built yet: this module never loads the bot token.
//!
//! Mentions, DMs and replies in a thread that holds an ask never reach here; ingress acts on
//! those first, so a message is either answered or buffered, never both.
pub mod decide;
mod provider;
mod settings;

use super::Provider;
use crate::{AppState, error::AppResult};
use axum::Router;
use decide::Candidate;
use serde_json::{Value, json};
use sqlx::Row;
use std::time::Instant;
use uuid::Uuid;

/// A burst is decided after this long without a new message in its thread…
const QUIET_SECS: i32 = 45;
/// …or once it holds this many messages.
const BURST_MAX: i64 = 8;
/// At most one decision per thread in this window.
const THREAD_GAP_SECS: i32 = 300;
/// A burst with fewer words than this is too short to judge (pre-filter).
const MIN_WORDS: usize = 12;
/// Prior thread messages given as context, and the cap on the state text.
const CONTEXT_MESSAGES: i64 = 20;
const STATE_MAX_CHARS: usize = 24_000;
/// Candidates searched, and kept for the model.
const SEARCH_LIMIT: usize = 12;
const KEEP: usize = 3;
// ponytail: floor 0 means any BM25 hit reaches the model. Scores scale with query length, so
// the floor is set from trial-mode data, not guessed (feature note §14).
const KNOWLEDGE_FLOOR: f64 = 0.0;

/// Ingress: keeps an unaddressed message when its channel is in trial mode. One statement, so
/// the provider's acknowledgement does not wait.
pub(crate) async fn buffer(
    state: &AppState,
    provider: Provider,
    install: Uuid,
    app_user: &str,
    event_id: &str,
    envelope: &Value,
) -> AppResult<()> {
    let Some((message, ts)) = provider.ambient_message(envelope, app_user) else {
        return Ok(());
    };
    if message.text.is_empty() {
        return Ok(());
    }
    let text: String = message.text.chars().take(40_000).collect();
    sqlx::query(
        "INSERT INTO chat_ambient_messages(install_id,event_id,conversation_id,thread_id,message_id,external_user_id,text) \
         SELECT $1,$2,$3,$4,$5,$6,$7 WHERE NOT EXISTS (SELECT 1 FROM chat_channels WHERE install_id=$1 AND conversation_id=$3 AND ambient='off') \
         ON CONFLICT DO NOTHING",
    )
    .bind(install)
    .bind(event_id)
    .bind(&message.conversation)
    .bind(&message.thread)
    .bind(&ts)
    .bind(&message.user)
    .bind(&text)
    .execute(&state.pool)
    .await?;
    Ok(())
}

/// Worker: decides one due burst. Returns whether there was one.
pub(crate) async fn step(state: &AppState) -> AppResult<bool> {
    let Some(burst) = claim(&state.pool).await? else {
        return Ok(false);
    };
    let row = decide_burst(state, &burst).await;
    record(&state.pool, &burst, row).await?;
    Ok(true)
}

/// Deletes buffered messages after a day (feature note §10).
pub(crate) async fn prune(pool: &sqlx::PgPool) -> AppResult<()> {
    sqlx::query("DELETE FROM chat_ambient_messages WHERE received_at<now()-interval '1 day'")
        .execute(pool)
        .await?;
    Ok(())
}

struct Burst {
    install: Uuid,
    org: Uuid,
    project: Option<Uuid>,
    conversation: String,
    thread: String,
    last_event: String,
    /// Speaker-labelled lines, oldest first; the burst's own lines are marked.
    lines: Vec<String>,
    burst_text: String,
}

/// Takes the oldest due burst and marks its messages decided, in one transaction.
// ponytail: a crash between this claim and `record` loses that one burst: silence, which is
// the fail-closed outcome. Re-running it would need a claimed-at column; add if bursts go missing.
async fn claim(pool: &sqlx::PgPool) -> AppResult<Option<Burst>> {
    let mut tx = pool.begin().await?;
    let due = sqlx::query(
        "SELECT m.install_id,m.conversation_id,m.thread_id FROM chat_ambient_messages m \
         WHERE m.decided_at IS NULL \
           AND NOT EXISTS (SELECT 1 FROM chat_channels c WHERE c.install_id=m.install_id AND c.conversation_id=m.conversation_id AND c.ambient='off') \
         GROUP BY m.install_id,m.conversation_id,m.thread_id \
         HAVING (max(m.received_at)<now()-make_interval(secs=>$1) OR count(*)>=$2) \
           AND NOT EXISTS (SELECT 1 FROM chat_decisions d WHERE d.install_id=m.install_id AND d.conversation_id=m.conversation_id AND d.thread_id=m.thread_id AND d.created_at>now()-make_interval(secs=>$3)) \
         ORDER BY min(m.received_at) LIMIT 1",
    )
    .bind(QUIET_SECS)
    .bind(BURST_MAX)
    .bind(THREAD_GAP_SECS)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(due) = due else {
        return Ok(None);
    };
    let (install, conversation, thread): (Uuid, String, String) = (
        due.get("install_id"),
        due.get("conversation_id"),
        due.get("thread_id"),
    );
    let claimed = sqlx::query(
        "UPDATE chat_ambient_messages SET decided_at=now() WHERE (install_id,event_id) IN (SELECT install_id,event_id FROM chat_ambient_messages WHERE install_id=$1 AND conversation_id=$2 AND thread_id=$3 AND decided_at IS NULL FOR UPDATE SKIP LOCKED) RETURNING event_id,message_id",
    )
    .bind(install)
    .bind(&conversation)
    .bind(&thread)
    .fetch_all(&mut *tx)
    .await?;
    let Some(last) = claimed
        .iter()
        .max_by(|a, b| a.get::<String, _>("message_id").cmp(&b.get("message_id")))
    else {
        tx.commit().await?;
        return Ok(None);
    };
    let last_event: String = last.get("event_id");
    let mine: Vec<String> = claimed.iter().map(|r| r.get("event_id")).collect();
    let context = sqlx::query(
        "SELECT * FROM (SELECT m.event_id,m.message_id,m.external_user_id,m.text,u.name FROM chat_ambient_messages m \
           LEFT JOIN chat_links l ON l.install_id=m.install_id AND l.external_user_id=m.external_user_id AND l.revoked_at IS NULL \
           LEFT JOIN users u ON u.id=l.actor_id \
         WHERE m.install_id=$1 AND m.conversation_id=$2 AND m.thread_id=$3 ORDER BY m.message_id DESC LIMIT $4) t ORDER BY message_id",
    )
    .bind(install)
    .bind(&conversation)
    .bind(&thread)
    .bind(CONTEXT_MESSAGES)
    .fetch_all(&mut *tx)
    .await?;
    let place = sqlx::query("SELECT org_id,project_id FROM chat_installs WHERE id=$1")
        .bind(install)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    let mut speakers: Vec<String> = Vec::new();
    let mut lines = Vec::new();
    let mut burst_text = String::new();
    for row in &context {
        let user: String = row.get("external_user_id");
        let name = match row.get::<Option<String>, _>("name") {
            Some(name) => name,
            None => {
                // Unlinked speakers get a stable stand-in; the prefix comes from identity, never text.
                let n = speakers.iter().position(|s| *s == user).unwrap_or_else(|| {
                    speakers.push(user.clone());
                    speakers.len() - 1
                });
                format!("Person {} (not linked)", n + 1)
            }
        };
        // A line inside a message that looks like a speaker prefix is quoted (anti-spoofing).
        let text: String = row
            .get::<String, _>("text")
            .lines()
            .map(|l| {
                if l.contains(':') {
                    format!("› {l}")
                } else {
                    l.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join(" / ");
        let new = mine.contains(&row.get("event_id"));
        if new {
            burst_text.push_str(&text);
            burst_text.push('\n');
        }
        lines.push(format!("{}{name}: {text}", if new { "(new) " } else { "" }));
    }
    Ok(Some(Burst {
        install,
        org: place.get("org_id"),
        project: place.get("project_id"),
        conversation,
        thread,
        last_event,
        lines,
        burst_text,
    }))
}

/// What one burst ended as.
struct Decided {
    outcome: &'static str,
    verdict: Option<decide::Verdict>,
    latency_ms: Option<i64>,
    input_tokens: Option<i64>,
    detail: Value,
    failure: Option<String>,
    /// The decision provider and model asked, or that the burst's settings named.
    provider: Option<(String, String)>,
}

impl Decided {
    fn vetoed(reason: &str, detail: Value) -> Self {
        let mut detail = detail;
        detail["reason"] = json!(reason);
        Self {
            outcome: "vetoed",
            verdict: None,
            latency_ms: None,
            input_tokens: None,
            detail,
            failure: None,
            provider: None,
        }
    }
}

/// Admin routes for the decision provider (`settings`).
pub fn router() -> Router<AppState> {
    settings::router()
}

async fn decide_burst(state: &AppState, burst: &Burst) -> Decided {
    if burst.burst_text.split_whitespace().count() < MIN_WORDS {
        return Decided::vetoed("too_short", json!({}));
    }
    let Some(project) = burst.project else {
        return Decided::vetoed("no_project", json!({}));
    };
    let candidates = match retrieve(state, burst.org, project, &burst.burst_text).await {
        Ok(c) => c,
        Err(error) => {
            tracing::warn!(install = %burst.install, %error, "ambient retrieval failed");
            return Decided {
                failure: Some(format!("retrieval: {error}").chars().take(500).collect()),
                ..Decided::vetoed("retrieval_failed", json!({}))
            };
        }
    };
    let scope = json!({"audience":"every organization member"});
    let listed: Vec<Value> = candidates
        .iter()
        .map(|c| json!({"ref":c.label,"source":"knowledge","id":c.id,"title":c.title,"standing":c.standing,"score":c.score}))
        .collect();
    if candidates.is_empty() {
        return Decided::vetoed("no_candidate", json!({"scope":scope}));
    }
    let mut conversation = burst.lines.join("\n");
    if conversation.len() > STATE_MAX_CHARS {
        let cut = conversation.len() - STATE_MAX_CHARS;
        let cut = (cut..conversation.len())
            .find(|i| conversation.is_char_boundary(*i))
            .unwrap_or(cut);
        conversation = conversation.split_off(cut);
    }
    // The provider is the burst's own: its project's choice, else the organization's, else the
    // default. A choice that cannot be built or read fails the burst. It never falls back to
    // another provider, so no channel text goes to a provider the organization did not pick.
    let resolved = match settings::resolve(&state.pool, burst.org, Some(project)).await {
        Ok(r) => r,
        Err(f) => {
            tracing::warn!(install = %burst.install, error = %f.message, "ambient decision provider unavailable; staying silent");
            return Decided {
                outcome: "failed",
                verdict: None,
                latency_ms: None,
                input_tokens: None,
                detail: json!({"scope": scope, "candidates": listed}),
                failure: Some(f.message.chars().take(500).collect()),
                provider: f.provider.zip(f.model),
            };
        }
    };
    let thresholds = resolved.provider.thresholds();
    let asked = decide::questions(&candidates);
    let started = Instant::now();
    let result = provider::decide(
        resolved.provider.as_ref(),
        resolved.key.as_ref().map(|k| k.as_str()),
        &decide::state(&conversation, &candidates),
        &asked,
    )
    .await;
    let latency = started.elapsed().as_millis().min(i64::MAX as u128) as i64;
    let who = Some((
        resolved.provider.kind().as_str().to_owned(),
        resolved.provider.model().to_owned(),
    ));
    let detail = json!({
        "scope": scope,
        "candidates": listed,
        "thresholds": {"engage": thresholds.engage, "reply": thresholds.reply, "addressee": thresholds.addressee},
    });
    match result {
        Ok(decision) => {
            let verdict = decide::combine(&decision.answers, &candidates, &thresholds);
            let mut detail = detail;
            detail["answers"] = decide::answers_json(&decision.answers);
            detail["engage_p"] = json!(verdict.engage_p);
            detail["cite"] = json!(verdict.best);
            detail["suppressed_reason"] = json!("posting_not_built");
            Decided {
                outcome: "decided",
                latency_ms: Some(latency),
                input_tokens: decision.input_tokens,
                verdict: Some(verdict),
                detail,
                failure: None,
                provider: who,
            }
        }
        Err(error) => {
            tracing::warn!(install = %burst.install, %error, "ambient decision failed; staying silent");
            Decided {
                outcome: "failed",
                verdict: None,
                latency_ms: Some(latency),
                input_tokens: None,
                detail,
                failure: Some(error.chars().take(500).collect()),
                provider: who,
            }
        }
    }
}

/// Knowledge items for the burst, kept only when every member of the organization may read
/// them: the floor the feature note sets while the channel's real audience is unknown.
// ponytail: members × candidates permission checks per burst, through the knowledge module's
// own per-file rule; fine for internal workspaces (D12). Cache per revision if bursts get frequent.
async fn retrieve(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    text: &str,
) -> AppResult<Vec<Candidate>> {
    let graph = crate::knowledge_files::system_graph(state, project).await?;
    let members: Vec<Uuid> = sqlx::query_scalar(
        "SELECT user_id FROM memberships WHERE org_id=$1 AND active AND authz_member_valid($1,user_id)",
    )
    .bind(org)
    .fetch_all(&state.pool)
    .await?;
    if members.is_empty() {
        return Ok(Vec::new());
    }
    let hits: Vec<(Uuid, f64)> = graph
        .search(text, None, &[], SEARCH_LIMIT)
        .into_iter()
        .filter(|(id, score)| {
            *score > KNOWLEDGE_FLOOR
                && !graph.summary(*id)["type"]
                    .as_str()
                    .unwrap_or_default()
                    .eq_ignore_ascii_case("term")
        })
        .collect();
    let readable = crate::knowledge_files::readable_by_all(
        state,
        org,
        project,
        &members,
        hits.iter().map(|(id, _)| *id).collect(),
    )
    .await?;
    let mut kept = Vec::new();
    for (id, score) in hits.into_iter().filter(|(id, _)| readable.contains(id)) {
        if kept.len() == KEEP {
            break;
        }
        let summary = graph.summary(id);
        kept.push(Candidate {
            label: format!("K{}", kept.len() + 1),
            id: id.to_string(),
            title: summary["title"].as_str().unwrap_or_default().to_owned(),
            kind: summary["type"].as_str().unwrap_or_default().to_owned(),
            standing: graph.standing(id).to_owned(),
            snippet: graph.snippet(id, text).chars().take(300).collect(),
            score,
        });
    }
    Ok(kept)
}

async fn record(pool: &sqlx::PgPool, burst: &Burst, d: Decided) -> AppResult<()> {
    let excerpt: String = burst.lines.join("\n").chars().take(8000).collect();
    let (engage, mode) = d
        .verdict
        .as_ref()
        .map_or((false, None), |v| (v.should_engage, Some(v.mode)));
    sqlx::query(
        "INSERT INTO chat_decisions(id,install_id,conversation_id,thread_id,last_event_id,kind,outcome,should_engage,suggested_mode,posted,provider,model,latency_ms,input_tokens,detail,excerpt,failure) \
         VALUES($1,$2,$3,$4,$5,'ambient_engagement',$6,$7,$8,false,$9,$10,$11,$12,$13,$14,$15) ON CONFLICT DO NOTHING",
    )
    .bind(Uuid::new_v4())
    .bind(burst.install)
    .bind(&burst.conversation)
    .bind(&burst.thread)
    .bind(&burst.last_event)
    .bind(d.outcome)
    .bind(engage)
    .bind(mode)
    .bind(d.provider.as_ref().map(|p| p.0.as_str()))
    .bind(d.provider.as_ref().map(|p| p.1.as_str()))
    .bind(d.latency_ms)
    .bind(d.input_tokens)
    .bind(&d.detail)
    .bind(&excerpt)
    .bind(&d.failure)
    .execute(pool)
    .await?;
    tracing::info!(install = %burst.install, outcome = d.outcome, engage, ?mode, "ambient decision recorded (not posted)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_quiet_burst_is_claimed_once_and_decided_once() -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_ambient", |pool| async move {
            let (_, install) = super::super::worker::tests::install(&pool).await?;
            sqlx::query("INSERT INTO chat_channels(install_id,conversation_id,ambient) VALUES($1,'C2','off')")
                .bind(install).execute(&pool).await?;
            for (event, channel, ts, age) in [("Ev1", "C1", "1.1", "2 minutes"), ("Ev2", "C1", "1.2", "1 minute"), ("Ev3", "C2", "1.3", "2 minutes"), ("Ev4", "C1", "9.9", "1 second")] {
                let thread = if ts == "9.9" { "9.9" } else { "1.1" };
                sqlx::query(&format!("INSERT INTO chat_ambient_messages(install_id,event_id,conversation_id,thread_id,message_id,external_user_id,text,received_at) VALUES($1,$2,$3,$4,$5,'U1','Name: hello there',now()-interval '{age}')"))
                    .bind(install).bind(event).bind(channel).bind(thread).bind(ts).execute(&pool).await?;
            }
            // Only the quiet thread in a channel with no setting is due; the off channel and the fresh thread wait.
            let burst = claim(&pool).await?.expect("a due burst");
            assert_eq!((burst.conversation.as_str(), burst.thread.as_str(), burst.last_event.as_str()), ("C1", "1.1", "Ev2"));
            assert_eq!(burst.lines.len(), 2);
            assert!(burst.lines[0].starts_with("(new) Person 1 (not linked): › Name:"), "{:?}", burst.lines);
            assert!(claim(&pool).await?.is_none());
            for _ in 0..2 {
                record(&pool, &burst, Decided::vetoed("too_short", json!({}))).await?;
            }
            let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM chat_decisions WHERE install_id=$1 AND outcome='vetoed' AND NOT posted")
                .bind(install).fetch_one(&pool).await?;
            assert_eq!(rows, 1);
            // A new message in the decided thread waits out the per-thread gap.
            sqlx::query("INSERT INTO chat_ambient_messages(install_id,event_id,conversation_id,thread_id,message_id,external_user_id,text,received_at) VALUES($1,'Ev5','C1','1.1','1.5','U1','x',now()-interval '2 minutes')")
                .bind(install).execute(&pool).await?;
            assert!(claim(&pool).await?.is_none());
            Ok(())
        })
        .await
    }
}
