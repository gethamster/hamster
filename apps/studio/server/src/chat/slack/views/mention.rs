//! Modal form launched from the "Reply on thread" button on a `comment_mention` DM card.
use super::*;
use crate::chat::prompts;

pub(super) async fn form(
    state: &AppState,
    install: &Install,
    user: &str,
    person: &Member,
    raw: &Value,
) -> AppResult<Value> {
    let prompt_id = word(&raw["actions"][0]["value"])
        .and_then(|s| s.parse::<Uuid>().ok())
        .ok_or(AppError::Forbidden)?;
    let Some(prompt) = prompts::load_prompt(&state.pool, install.id, prompt_id).await? else {
        return Err(AppError::NotFound);
    };
    if prompt.kind != "comment_mention" || prompt.user != user {
        return Err(AppError::Forbidden);
    }
    if prompt.state != "open" {
        return Ok(notice(&prompts::already(&prompt.detail)));
    }
    let Some((org_id, project_id, title)): Option<(Uuid, Uuid, Option<String>)> = sqlx::query_as(
        "SELECT r.org_id, r.project_id, COALESCE(w.title, r.data->>'title') \
         FROM resources r \
         LEFT JOIN workspace_threads w ON w.id=r.id \
         WHERE r.id=$1 AND r.kind='thread'",
    )
    .bind(prompt.target)
    .fetch_optional(&state.pool)
    .await?
    else {
        return Err(AppError::NotFound);
    };
    if org_id != person.org {
        return Err(AppError::Forbidden);
    }
    state
        .authz
        .check(person.actor, person.org, prompt.target, "comment")
        .await?;
    let grant = grant(state, install.id, user, project_id, person.connection).await?;
    if !worker::slack_member_proven(state, install, &grant).await? {
        return Err(AppError::Forbidden);
    }
    let thread_title = title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            prompt.detail["card"]["thread"]["title"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("Thread");
    let mut blocks = vec![section(&format!("Thread · {}", cut(thread_title, 180)))];
    if let Some(quote) = word(&prompt.detail["card"]["quote"]) {
        let context = word(&prompt.detail["card"]["context"]).unwrap_or("Mentioned you");
        blocks.push(section(&format!("{context}: {}", cut(quote, 500))));
    }
    blocks.push(input(
        "Comment",
        json!({
            "type": "plain_text_input",
            "action_id": "comment",
            "multiline": true,
            "max_length": 3000,
            "placeholder": plain("Write a reply to post on the thread"),
        }),
        false,
    ));
    modal(
        Form {
            user: user.to_owned(),
            connection: grant.id,
            request: Request::MentionReply {
                project: project_id,
                prompt: prompt.id,
            },
        },
        "Reply on thread",
        "Post comment",
        blocks,
    )
}

async fn record_and_send_receipt(
    state: &AppState,
    install: &Install,
    event_id: &str,
    user: &str,
    message: &str,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE chat_events SET envelope=jsonb_set(envelope,'{receipt}',to_jsonb($3::text)) \
         WHERE install_id=$1 AND event_id=$2",
    )
    .bind(install.id)
    .bind(event_id)
    .bind(message)
    .execute(&state.pool)
    .await?;
    super::super::post_direct(&install.token, user, message).await?;
    Ok(())
}

pub(super) async fn submit(
    state: &AppState,
    install: &Install,
    event_id: &str,
    grant: &Grant,
    user: &str,
    prompt_id: Uuid,
    fields: &Value,
) -> AppResult<bool> {
    let text = word(&fields["text"]).ok_or(AppError::Forbidden)?;
    if !worker::slack_member_proven(state, install, grant).await? {
        let message =
            "Slack couldn't verify your workspace membership. Open the thread in Hamster to reply.";
        record_and_send_receipt(state, install, event_id, user, message).await?;
        return Ok(true);
    }
    let Some(prompt) = prompts::load_prompt(&state.pool, install.id, prompt_id).await? else {
        return Ok(false);
    };
    if prompt.kind != "comment_mention" || prompt.user != user {
        return Ok(false);
    }
    if prompt.state != "open" {
        let message = prompts::already(&prompt.detail);
        record_and_send_receipt(state, install, event_id, user, &message).await?;
        return Ok(true);
    }
    let Some((org_id, project_id)): Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT org_id, project_id FROM resources WHERE id=$1 AND kind='thread'",
    )
    .bind(prompt.target)
    .fetch_optional(&state.pool)
    .await?
    else {
        let message = "This thread is no longer available.";
        record_and_send_receipt(state, install, event_id, user, message).await?;
        return Ok(true);
    };
    if org_id != grant.org_id || project_id != grant.project_id {
        return Ok(false);
    }
    match state
        .authz
        .check(grant.actor_id, grant.org_id, prompt.target, "comment")
        .await
    {
        Ok(()) => {}
        Err(AppError::Forbidden | AppError::NotFound) => {
            let message =
                "Hamster couldn't post your comment. Check your access to this thread.";
            record_and_send_receipt(state, install, event_id, user, message).await?;
            return Ok(true);
        }
        Err(error) => return Err(error),
    }
    let message = prompts::answer(
        state,
        grant,
        &prompt,
        prompts::Given::Text(text.to_owned()),
        &format!("chat:{event_id}"),
    )
    .await?;
    let _ = prompts::show_prompt_outcome(state, install, prompt.id).await;
    record_and_send_receipt(state, install, event_id, user, &message).await?;
    Ok(true)
}
