//! Modal forms launched from Slack's Work Object Flexpane (Thread Comment and Close Incident).
use super::*;
use crate::integrations::conversations::MESSAGE_MAX;

const INCIDENT_REASON_MAX: usize = 2048;

pub(super) async fn comment_form(
    state: &AppState,
    install: &Install,
    user: &str,
    person: &Member,
    raw: &Value,
) -> AppResult<Value> {
    let thread = word(&raw["actions"][0]["value"])
        .and_then(|s| s.parse::<Uuid>().ok())
        .ok_or(AppError::Forbidden)?;
    let Some((org_id, project_id, title)): Option<(Uuid, Uuid, Option<String>)> = sqlx::query_as(
        "SELECT r.org_id, r.project_id, COALESCE(w.title, r.data->>'title') \
         FROM resources r \
         LEFT JOIN workspace_threads w ON w.id=r.id \
         WHERE r.id=$1 AND r.kind='thread'",
    )
    .bind(thread)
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
        .check(person.actor, person.org, thread, "comment")
        .await?;
    let grant = grant(state, install.id, user, project_id, person.connection).await?;
    let thread_title = title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Thread");
    let blocks = vec![
        section(&format!("Thread · {}", cut(thread_title, 180))),
        input(
            "Comment",
            json!({
                "type": "plain_text_input",
                "action_id": "comment",
                "multiline": true,
                "max_length": 3000,
                "placeholder": plain("Add a comment to this thread"),
            }),
            false,
        ),
    ];
    modal(
        Form {
            user: user.to_owned(),
            connection: grant.id,
            request: Request::ThreadComment {
                project: project_id,
                thread,
            },
        },
        "Comment on thread",
        "Post comment",
        blocks,
    )
}

pub(super) fn comment_fields(values: &Value) -> Fields {
    let text = word(&values["comment"]["comment"]["value"]).unwrap_or_default();
    if text.is_empty() {
        return Err(("comment", "Enter a comment."));
    }
    if text.len() > MESSAGE_MAX {
        return Err(("comment", "Your comment is too long."));
    }
    Ok(json!({ "text": text }))
}

pub(super) async fn submit_comment(
    state: &AppState,
    install: &Install,
    event_id: &str,
    grant: &Grant,
    user: &str,
    thread: Uuid,
    fields: &Value,
) -> AppResult<bool> {
    let text = word(&fields["text"]).ok_or(AppError::Forbidden)?;
    let mut payload = json!({
        "text": text,
        "mediaIds": [],
        "via": "slack",
    });
    if worker::slack_member_proven(state, install, grant).await? {
        payload["chatProven"] = json!(true);
    }
    let result = crate::workspace::execute_command(
        state,
        grant.actor_id,
        thread,
        crate::workspace::Command {
            operation_id: format!("flexpane-comment-{event_id}"),
            expected_version: None,
            action: "comment".into(),
            payload,
        },
    )
    .await;
    let message = match &result {
        Ok(_) => "Comment posted to thread.",
        Err(AppError::Forbidden | AppError::NotFound) => {
            "Hamster couldn't post your comment. Check your access to this thread."
        }
        Err(AppError::Conflict(_) | AppError::ConflictWithRecovery { .. } | AppError::Invalid(_)) => {
            "Hamster couldn't post your comment to this thread."
        }
        Err(_) => return result.map(|_| false),
    };
    sqlx::query("UPDATE chat_events SET envelope=jsonb_set(envelope,'{receipt}',to_jsonb($3::text)) WHERE install_id=$1 AND event_id=$2")
        .bind(install.id)
        .bind(event_id)
        .bind(message)
        .execute(&state.pool)
        .await?;
    super::super::post_direct(&install.token, user, message).await?;
    Ok(true)
}

pub(super) async fn close_incident_form(
    state: &AppState,
    install: &Install,
    user: &str,
    person: &Member,
    raw: &Value,
) -> AppResult<Value> {
    let mut parts = word(&raw["actions"][0]["value"])
        .ok_or(AppError::Forbidden)?
        .split(':');
    let project = parts
        .next()
        .and_then(|s| s.parse::<Uuid>().ok())
        .ok_or(AppError::Forbidden)?;
    let incident = parts
        .next()
        .and_then(|s| s.parse::<Uuid>().ok())
        .ok_or(AppError::Forbidden)?;
    if parts.next().is_some() {
        return Err(AppError::Forbidden);
    }
    let Some(org_id): Option<Uuid> =
        sqlx::query_scalar("SELECT org_id FROM projects WHERE id=$1")
            .bind(project)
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
        .check(person.actor, person.org, project, "manage_access")
        .await?;
    let grant = grant(state, install.id, user, project, person.connection).await?;
    let inc =
        crate::telemetry::read_incident(state, person.actor, person.org, project, incident).await?;
    let status = inc
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("open")
        .to_ascii_lowercase();
    if matches!(status.as_str(), "closed" | "resolved") {
        return Ok(notice("This incident is already closed."));
    }
    let title = inc
        .get("title")
        .or_else(|| inc.get("summary"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Incident");
    let blocks = vec![
        section(&format!("Incident · {}", cut(title, 180))),
        input(
            "Reason",
            json!({
                "type": "plain_text_input",
                "action_id": "reason",
                "multiline": true,
                "max_length": INCIDENT_REASON_MAX,
                "placeholder": plain("Explain why this incident is being closed"),
            }),
            false,
        ),
    ];
    modal(
        Form {
            user: user.to_owned(),
            connection: grant.id,
            request: Request::CloseIncident { project, incident },
        },
        "Close incident",
        "Close incident",
        blocks,
    )
}

pub(super) fn close_incident_fields(values: &Value) -> Fields {
    let reason = word(&values["reason"]["reason"]["value"]).unwrap_or_default();
    if reason.is_empty() {
        return Err(("reason", "Enter a reason for closing this incident."));
    }
    if reason.chars().count() > INCIDENT_REASON_MAX {
        return Err(("reason", "Use up to 2,048 characters."));
    }
    Ok(json!({ "reason": reason }))
}

pub(super) async fn submit_close_incident(
    state: &AppState,
    install: &Install,
    event_id: &str,
    grant: &Grant,
    user: &str,
    incident: Uuid,
    fields: &Value,
) -> AppResult<bool> {
    let reason = word(&fields["reason"]).ok_or(AppError::Forbidden)?;
    if !worker::slack_member_proven(state, install, grant).await? {
        let message = "Slack couldn't verify your workspace membership. Close this incident in Hamster.";
        sqlx::query("UPDATE chat_events SET envelope=jsonb_set(envelope,'{receipt}',to_jsonb($3::text)) WHERE install_id=$1 AND event_id=$2")
            .bind(install.id)
            .bind(event_id)
            .bind(message)
            .execute(&state.pool)
            .await?;
        super::super::post_direct(&install.token, user, message).await?;
        return Ok(true);
    }
    let operation = crate::system_mcp::change_operation("incidents.close", grant, event_id);
    let result = crate::telemetry::close(
        state,
        grant.actor_id,
        grant.org_id,
        grant.project_id,
        incident,
        operation,
        reason,
    )
    .await;
    let message = match &result {
        Ok(_) => "Incident closed.",
        Err(AppError::Conflict(_) | AppError::ConflictWithRecovery { .. }) => {
            "This incident is already closed."
        }
        Err(AppError::Forbidden | AppError::NotFound | AppError::Invalid(_)) => {
            "Hamster couldn't close this incident. Open it in Hamster and check your access."
        }
        Err(_) => return result.map(|_| false),
    };
    sqlx::query("UPDATE chat_events SET envelope=jsonb_set(envelope,'{receipt}',to_jsonb($3::text)) WHERE install_id=$1 AND event_id=$2")
        .bind(install.id)
        .bind(event_id)
        .bind(message)
        .execute(&state.pool)
        .await?;
    super::super::post_direct(&install.token, user, message).await?;
    Ok(true)
}
