//! What a delivery sandbox writes on its own thread (accepted decision "A delivery sandbox
//! reports on its thread first-hand", studio-agent-api level 17). Its coding session writes
//! comments, lessons and decision proposals into an outbox; `delivery_run` checks each item's
//! shape and sends it here through the sandbox's thread grant, with no model call.
//!
//! - `team.comment`: a comment on the thread's timeline, written as the member the delivery acts
//!   for and marked as the delivery sandbox's (`data.agent`). The member hears of it, as they
//!   would of a teammate's, though it carries their name (`thread_conversation::changed`).
//! - `team.knowledge`: a lesson or a decision proposal published with the thread. A proposal is
//!   always proposed (`knowledge.create` publishes proposals only); a lesson whose title an
//!   existing lesson has revises that one when the member wrote it, and otherwise puts it on the
//!   thread.
//!
//! Both act only on the sandbox's own thread, under the member's live rights.
use crate::{
    AppState,
    error::{AppError, AppResult},
    intelligence::ExecutionContext,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

/// The agent a sandbox's entries name, as pickups name it (`thread_conversation::pickups`).
pub(crate) const AGENT: &str = "delivery-sandbox";
/// The longest comment a sandbox posts: a few sentences (thread-writing rules).
pub(crate) const COMMENT_CHARS: usize = 600;
const TITLE_CHARS: usize = 200;
const BODY_CHARS: usize = 20_000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Comment {
    operation_id: String,
    body: String,
    /// `requester`: the comment is for the member who asked for the work, who hears of it as
    /// addressed to them. Used when a proposal goes up while the work carries on.
    #[serde(default)]
    notify: Option<String>,
    /// An explicit delivery milestone for the original conversation. Older clients omit it.
    #[serde(default)]
    milestone: bool,
}

/// Records the sandbox's comment on `thread`.
pub(super) async fn comment(
    state: &AppState,
    context: &ExecutionContext,
    thread: Uuid,
    args: &Value,
) -> AppResult<Value> {
    let input: Comment = serde_json::from_value(args.clone())
        .map_err(|_| AppError::Invalid("Provide operationId and body.".into()))?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    let body = input.body.trim();
    if body.is_empty() || body.chars().count() > COMMENT_CHARS {
        return Err(AppError::Invalid(format!(
            "Write the comment in 1 to {COMMENT_CHARS} characters."
        )));
    }
    // The sandbox knows no Studio address, so a Settings page it names is linked here.
    let body = crate::system_mcp::links::linkify_settings(body, state.config.origin());
    let addressed = match input.notify.as_deref() {
        None => Vec::new(),
        Some("requester") => vec![requester(state, thread, context.actor_id).await?],
        Some(_) => {
            return Err(AppError::Invalid(
                "notify is requester, or leave it out.".into(),
            ));
        }
    };
    let mut tx = state.pool.begin().await?;
    if crate::workspace::lifecycle::closed_as(&mut tx, thread)
        .await?
        .is_some()
    {
        return Err(AppError::Conflict(
            "This thread is closed, so nothing more goes on it.".into(),
        ));
    }
    let mut data = json!({"agent": AGENT, "mediaIds": []});
    if input.milestone {
        data["milestone"] = json!(true);
    }
    let id = crate::thread_conversation::record(
        &mut tx,
        crate::thread_conversation::Entry {
            org: context.organization_id,
            project: context.project_id,
            thread: Some(thread),
            actor: Some(context.actor_id),
            kind: "comment",
            subject: None,
            addressed,
            body: Some(body.as_str()),
            data,
            operation: format!("sandbox-comment:{thread}:{}", input.operation_id),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(json!({"entryId": id, "threadId": thread}))
}

/// The name people see for a size the lifecycle owner reports (decision "Delivery sandboxes
/// have a size and a Docker setting"). Unknown sizes have none.
fn size_label(size: &str) -> Option<&'static str> {
    match size {
        "small" => Some("Small"),
        "standard" => Some("Standard"),
        "large" => Some("Large"),
        "extra-large" => Some("Extra large"),
        _ => None,
    }
}

/// The plain comment for a step-up the lifecycle owner reported with a lost generation:
/// `{"from":"standard","to":"large","because":"out_of_memory"}`. None for any other shape.
pub(super) fn step_up_comment(step_up: &Value) -> Option<String> {
    let to = size_label(step_up["to"].as_str()?)?;
    (step_up["because"] == "out_of_memory")
        .then(|| format!("Moved this sandbox up to {to} because the work ran out of memory."))
}

/// Records the step-up comment on `thread`, written as the member the delivery acts for and
/// marked as the delivery sandbox's, once per lost generation. A closed thread gets none, and
/// neither does finished work: a completed or stopped thread is never moved to a new sandbox.
pub(super) async fn record_step_up(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    env: &sqlx::postgres::PgRow,
    thread: Uuid,
    generation: i64,
    step_up: &Value,
) -> AppResult<()> {
    let Some(body) = step_up_comment(step_up) else {
        return Ok(());
    };
    if matches!(
        env.get::<String, _>("work_state").as_str(),
        "completed" | "stopped"
    ) {
        return Ok(());
    }
    if crate::workspace::lifecycle::closed_as(tx, thread)
        .await?
        .is_some()
    {
        return Ok(());
    }
    crate::thread_conversation::record(
        tx,
        crate::thread_conversation::Entry {
            org: env.get("org_id"),
            project: Some(env.get("project_id")),
            thread: Some(thread),
            actor: Some(env.get("actor_id")),
            kind: "comment",
            subject: None,
            addressed: Vec::new(),
            body: Some(body.as_str()),
            data: json!({"agent": AGENT, "mediaIds": [], "stepUp": step_up}),
            operation: format!("sandbox-step-up:{thread}:{generation}"),
        },
    )
    .await?;
    Ok(())
}

/// The member who asked for the thread's latest work: the author of its newest message to the
/// delivery sandbox, or the member the delivery acts for.
async fn requester(state: &AppState, thread: Uuid, member: Uuid) -> AppResult<Uuid> {
    let latest: Option<Uuid> = sqlx::query_scalar(
        "SELECT origin_actor_id FROM team_deliveries WHERE thread_id=$1 AND origin_actor_id IS NOT NULL ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread)
    .fetch_optional(&state.pool)
    .await?;
    Ok(latest.unwrap_or(member))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Knowledge {
    operation_id: String,
    kind: String,
    title: String,
    body: String,
    #[serde(default)]
    applies_to: Vec<String>,
    #[serde(default)]
    triggers: Option<crate::knowledge_files::okf::Triggers>,
}

/// One line of at most [`TITLE_CHARS`], or what is wrong with it.
fn title(text: &str) -> AppResult<&str> {
    let line = text.trim();
    if line.is_empty() || line.contains(['\n', '\r']) || line.chars().count() > TITLE_CHARS {
        return Err(AppError::Invalid(format!(
            "Give the title as one line of 1 to {TITLE_CHARS} characters."
        )));
    }
    Ok(line)
}

/// A path segment from `title`: lowercase letters, digits and hyphens.
pub(crate) fn slug(title: &str) -> String {
    let mut slug = String::new();
    for c in title.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= 60 {
            break;
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        "untitled".into()
    } else {
        slug.to_owned()
    }
}

/// The OKF document for a sandbox's lesson or proposal. The title is a JSON string, which YAML
/// reads as a double-quoted scalar.
pub(crate) fn document(
    kind: &str,
    title: &str,
    body: &str,
    member: &str,
    applies_to: &[String],
    triggers: Option<&crate::knowledge_files::okf::Triggers>,
) -> String {
    let quoted = serde_json::to_string(title).unwrap_or_else(|_| "\"Untitled\"".into());
    let (okf_type, status, why, recorded_line) = match kind {
        "proposal" => (
            "decision",
            "  status: proposed\n",
            format!(
                "Proposed by the delivery sandbox on this thread, for {member}, while it worked. The work carries on with the option it recommends; steer the thread to change it."
            ),
            String::new(),
        ),
        _ => (
            "lesson",
            "",
            format!(
                "Saved by the delivery sandbox on this thread, for {member}, when this cost it time."
            ),
            format!("  recorded: '{}'\n", chrono::Utc::now().format("%Y-%m-%d")),
        ),
    };
    let why = serde_json::to_string(&why).unwrap_or_else(|_| "\"\"".into());
    let applies_line = if applies_to.is_empty() {
        String::new()
    } else {
        let items: Vec<String> = applies_to
            .iter()
            .map(|k| k.trim())
            .filter(|k| !k.is_empty())
            .take(6)
            .filter_map(|k| serde_json::to_string(k).ok())
            .collect();
        if items.is_empty() {
            String::new()
        } else {
            format!("  applies_to: [{}]\n", items.join(", "))
        }
    };
    let triggers_block = triggers
        .filter(|t| !t.is_empty())
        .map(|t| {
            let mut block = String::from("triggers:\n");
            for (name, list) in [
                ("paths", &t.paths),
                ("errors", &t.errors),
                ("commands", &t.commands),
            ] {
                let items: Vec<String> = list
                    .iter()
                    .map(|v| v.trim())
                    .filter(|v| !v.is_empty())
                    .take(12)
                    .filter_map(|v| serde_json::to_string(v).ok())
                    .collect();
                if !items.is_empty() {
                    block.push_str(&format!("  {name}: [{}]\n", items.join(", ")));
                }
            }
            block
        })
        .unwrap_or_default();
    format!(
        "---\ntype: {okf_type}\ntitle: {quoted}\n{triggers_block}supabuild:\n{status}{applies_line}{recorded_line}  rationale: {why}\n---\n\n# {title}\n\n{}\n",
        body.trim()
    )
}

/// Publishes the sandbox's lesson or decision proposal with `thread`.
pub(super) async fn knowledge(
    state: &AppState,
    context: &ExecutionContext,
    thread: Uuid,
    args: &Value,
) -> AppResult<Value> {
    let input: Knowledge = serde_json::from_value(args.clone()).map_err(|_| {
        AppError::Invalid("Provide operationId, kind (lesson or proposal), title and body.".into())
    })?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    if !matches!(input.kind.as_str(), "lesson" | "proposal") {
        return Err(AppError::Invalid("kind is lesson or proposal.".into()));
    }
    let title = title(&input.title)?;
    let body = input.body.trim();
    if body.is_empty() || body.chars().count() > BODY_CHARS || body.starts_with("---") {
        return Err(AppError::Invalid(format!(
            "Write the body as Markdown of 1 to {BODY_CHARS} characters, with no front matter."
        )));
    }
    let member: String = sqlx::query("SELECT name FROM users WHERE id=$1")
        .bind(context.actor_id)
        .fetch_optional(&state.pool)
        .await?
        .map(|row| row.get("name"))
        .unwrap_or_else(|| "a teammate".into());
    let content = document(
        &input.kind,
        title,
        body,
        &member,
        &input.applies_to,
        input.triggers.as_ref(),
    );
    let operation = format!("sandbox-{}:{thread}:{}", input.kind, input.operation_id);
    if input.kind == "lesson"
        && let Some(found) = same_lesson(state, context, title).await?
    {
        return again(state, context, thread, &found, &operation, &content).await;
    }
    let folder = if input.kind == "proposal" {
        "decisions"
    } else {
        "lessons"
    };
    let short = &thread.simple().to_string()[..8];
    let path = format!("{folder}/{}-{short}.md", slug(title));
    let mut published = crate::knowledge_files::create_for_delivery(
        state,
        context,
        &json!({"operationId": operation, "path": path, "content": content, "threadId": thread}),
    )
    .await?;
    published["published"] = json!(true);
    Ok(published)
}

/// The published lesson whose title matches `title` (exact or high word overlap), so a
/// delivery sandbox revises an existing lesson instead of publishing a near-duplicate.
async fn same_lesson(
    state: &AppState,
    context: &ExecutionContext,
    title: &str,
) -> AppResult<Option<Value>> {
    let norm = |text: &str| {
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    let want_tokens: std::collections::BTreeSet<String> =
        crate::knowledge_files::graph::tokens(title)
            .into_iter()
            .collect();
    let found = crate::knowledge_files::execute_native(
        state,
        context,
        "knowledge.search",
        &json!({"query": title, "types": ["lesson"], "limit": 8}),
    )
    .await?;
    Ok(found["results"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|hit| {
            let Some(other) = hit["title"].as_str() else {
                return false;
            };
            if norm(other) == norm(title) {
                return true;
            }
            if want_tokens.len() < 4 {
                return false;
            }
            let other_tokens: std::collections::BTreeSet<String> =
                crate::knowledge_files::graph::tokens(other)
                    .into_iter()
                    .collect();
            let shared = want_tokens.intersection(&other_tokens).count() as f64;
            let union = want_tokens.union(&other_tokens).count() as f64;
            union > 0.0 && shared >= 4.0 && (shared / union) >= 0.72
        })
        .cloned())
}

/// A lesson the team already has: revised with the sandbox's words when the member wrote it,
/// otherwise put on the thread as it is.
async fn again(
    state: &AppState,
    context: &ExecutionContext,
    thread: Uuid,
    found: &Value,
    operation: &str,
    content: &str,
) -> AppResult<Value> {
    let id = found["id"].clone();
    let revised = crate::knowledge_files::execute_native(
        state,
        context,
        "knowledge.revise",
        &json!({"operationId": operation, "id": id, "revision": found["revision"], "content": content,
            "reason": "The delivery sandbox learned it again on another thread."}),
    )
    .await;
    let outcome = match revised {
        Ok(_) => "revised",
        Err(AppError::Forbidden | AppError::Invalid(_) | AppError::Conflict(_)) => "existing",
        Err(error) => return Err(error),
    };
    let attached = crate::knowledge_files::execute_native(
        state,
        context,
        "knowledge.attach",
        &json!({"threadId": thread, "documentId": id}),
    )
    .await;
    if let Err(error) = &attached {
        // A lesson on another thread stays there; this thread still learned it.
        tracing::info!(%thread, %error, "A lesson the delivery sandbox found again stays on its own thread");
    }
    Ok(json!({"documentId": id, "path": found["path"], "lesson": outcome}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slug_keeps_letters_digits_and_single_hyphens() {
        assert_eq!(
            slug("Studio tests run out of memory — use opt-level 1!"),
            "studio-tests-run-out-of-memory-use-opt-level-1"
        );
        assert_eq!(slug("¿?"), "untitled");
        assert!(slug(&"word ".repeat(40)).len() <= 61);
    }

    #[test]
    fn a_proposal_is_proposed_and_a_lesson_is_reference_text() {
        let proposal = document("proposal", "Use \"SQLite\" here", "Body.", "Max", &[], None);
        assert!(proposal.contains("type: decision\n"));
        assert!(proposal.contains("  status: proposed\n"));
        assert!(proposal.contains("title: \"Use \\\"SQLite\\\" here\"\n"));
        let triggers = crate::knowledge_files::okf::Triggers {
            paths: vec!["apps/studio/server/src".into()],
            errors: vec!["out of memory".into()],
            commands: vec!["cargo test".into()],
        };
        let lesson = document(
            "lesson",
            "Builds run out of memory",
            "Body.",
            "Max",
            &["studio".into()],
            Some(&triggers),
        );
        assert!(lesson.contains("type: lesson\n"));
        assert!(!lesson.contains("status:"));
        assert!(lesson.contains("recorded:"));
        assert!(lesson.contains("applies_to: [\"studio\"]"));
        assert!(lesson.contains("triggers:\n"));
        let parsed = crate::knowledge_files::okf::parse(&lesson).expect("valid OKF lesson");
        assert_eq!(parsed.triggers, triggers);
        assert_eq!(parsed.applies_to, vec!["studio"]);
        assert!(parsed.recorded.is_some());
        assert!(crate::knowledge_files::okf::split(&proposal).is_ok());
    }

    #[test]
    fn a_step_up_reads_as_one_plain_sentence() {
        assert_eq!(
            step_up_comment(&json!({"from":"standard","to":"large","because":"out_of_memory"}))
                .as_deref(),
            Some("Moved this sandbox up to Large because the work ran out of memory.")
        );
        assert_eq!(
            step_up_comment(&json!({"to":"extra-large","because":"out_of_memory"})).as_deref(),
            Some("Moved this sandbox up to Extra large because the work ran out of memory.")
        );
        assert!(step_up_comment(&json!({"to":"huge","because":"out_of_memory"})).is_none());
        assert!(step_up_comment(&json!({"to":"large","because":"docker"})).is_none());
        assert!(step_up_comment(&json!("large")).is_none());
    }

    #[test]
    fn a_title_is_one_short_line() {
        assert!(title("Fine").is_ok());
        assert!(title("Two\nlines").is_err());
        assert!(title(" ").is_err());
        assert!(title(&"x".repeat(201)).is_err());
    }
}
