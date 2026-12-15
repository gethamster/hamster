//! A review form binds the bytes the member saw to the same guarded decision
//! and build operation used by the one-click proposal card.
use super::*;
use crate::{
    chat::prompts,
    knowledge_files::{self, acceptance, build},
    system_mcp::links,
};

const CHANGED: &str =
    "This proposal changed or is already decided. Open Home to review the latest version.";

async fn target(
    state: &AppState,
    install: &Install,
    user: &str,
    action: &str,
    raw: &Value,
) -> AppResult<(Uuid, Uuid, Uuid)> {
    let mut parts = word(&raw["actions"][0]["value"])
        .ok_or(AppError::Forbidden)?
        .split(':');
    let mut next = || {
        parts
            .next()
            .and_then(|s| s.parse::<Uuid>().ok())
            .ok_or(AppError::Forbidden)
    };
    if action == REVIEW && raw["view"]["type"] == "home" {
        return Ok((next()?, next()?, next()?));
    }
    let click = prompts::Click {
        user: user.to_owned(),
        conversation: word(&raw["channel"]["id"])
            .ok_or(AppError::Forbidden)?
            .to_owned(),
        message_ts: word(&raw["message"]["ts"])
            .ok_or(AppError::Forbidden)?
            .to_owned(),
        prompt: next()?,
        option: String::new(),
    };
    let revision = next()?;
    let prompt = prompts::clicked(&state.pool, install.id, &click)
        .await?
        .filter(|p| p.kind == "proposal" && p.state == "open" && p.request == revision.to_string())
        .ok_or(AppError::NotFound)?;
    // A knowledge file need not have a resource of its own. Its published
    // revision identifies its project even for such proposals.
    let project: Uuid =
        sqlx::query_scalar("SELECT project_id FROM knowledge_file_publications WHERE revision=$1")
            .bind(revision)
            .fetch_one(&state.pool)
            .await?;
    Ok((project, prompt.target, revision))
}

fn proposal_body(text: &str) -> String {
    knowledge_files::okf::split(text)
        .map(|(_, body)| body)
        .unwrap_or_else(|_| text.to_owned())
}

fn changed_excerpt(old: &str, new: &str) -> Option<String> {
    let common = old
        .lines()
        .zip(new.lines())
        .take_while(|(a, b)| a == b)
        .count();
    let mut old = old.lines().skip(common).collect::<Vec<_>>();
    let mut new = new.lines().skip(common).collect::<Vec<_>>();
    while !old.is_empty() && old.last() == new.last() {
        old.pop();
        new.pop();
    }
    if old.is_empty() && new.is_empty() {
        return None;
    }
    let excerpt = |lines: Vec<&str>| {
        if lines.is_empty() {
            "—".to_owned()
        } else {
            cut(&lines.join("\n"), 500)
        }
    };
    Some(format!(
        "Before\n{}\n\nProposed\n{}",
        excerpt(old),
        excerpt(new)
    ))
}

pub(super) async fn form(
    state: &AppState,
    install: &Install,
    user: &str,
    person: &Member,
    action: &str,
    raw: &Value,
) -> AppResult<Value> {
    let (project, document, revision) = target(state, install, user, action, raw).await?;
    let grant = grant(state, install.id, user, project, person.connection).await?;
    let found = worker::run(state, &grant, "knowledge.get", json!({"id":document})).await?;
    let doc = &found["document"];
    if doc["standing"] != "proposed" {
        return Ok(notice(CHANGED));
    }
    if !knowledge_files::can_approve(state, grant.actor_id, grant.org_id, project, document).await?
    {
        return Err(AppError::Forbidden);
    }
    // An unrelated publication can advance the project head without changing this proposal.
    if id(&found["revision"]) != Some(revision) {
        let reviewed = worker::run(
            state,
            &grant,
            "knowledge.get",
            json!({"id":document,"revision":revision}),
        )
        .await?;
        if reviewed["document"]["content"] != doc["content"] {
            return Ok(notice(CHANGED));
        }
    }
    // Keep the reviewed revision so acceptance also checks any document it replaces.
    let mut blocks = vec![section(word(&doc["title"]).unwrap_or("Proposal"))];
    blocks[0]["accessory"] = json!({"type":"button","action_id":"open_link","text":plain("Full proposal"),
        "url":links::document(state.config.origin(),project,&document.to_string())});
    let text = word(&doc["content"]).ok_or(AppError::NotFound)?;
    let body = proposal_body(text);
    let mut compared = false;
    if let Some(entry) = found["discussion"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .find(|item| {
            item["kind"] == "revision" && id(&item["data"]["documentId"]) == Some(document)
        })
    {
        let data = &entry["data"];
        if let Some(change) = word(&data["changed"]) {
            blocks.push(section(&format!("Last revision · {change}")));
        }
        // Read the earlier version through the same permission checks. History can
        // be unavailable even when the current proposal is readable.
        if let (Some(previous), Some(at)) = (
            id(&data["previousDocumentId"]),
            id(&data["previousRevision"]),
        ) && let Ok(prior) = worker::run(
            state,
            &grant,
            "knowledge.get",
            json!({"id":previous,"revision":at}),
        )
        .await
            && let Some(old) = word(&prior["document"]["content"])
            && let Some(preview) = changed_excerpt(&proposal_body(old), &body)
        {
            blocks.push(section(&preview));
            compared = true;
        }
    }
    if !compared && !body.trim().is_empty() {
        blocks.push(section(body.trim()));
    }
    let mut options = vec![option("Accept", "accept")];
    let mut cloud = None;
    let mut local = false;
    if let Some((thread, title)) = crate::thread_conversation::document_thread_summary(
        state,
        grant.actor_id,
        grant.org_id,
        document,
    )
    .await?
    {
        let choices = build::choices(state, grant.actor_id, grant.org_id, project, thread).await?;
        cloud = id(&choices["threadId"]);
        if cloud.is_some() {
            blocks.push(section(&format!("Build on this thread · {title}")));
            options.push(option("Accept & build", "build"));
            local = choices["local"] == true
                && worker::slack_member_proven(state, install, &grant).await?;
            if local {
                options.push(option("Accept & build locally", "local"));
            }
        }
    }
    options.push(option("Reject", "reject"));
    blocks.push(input("Decision", select("choice", options, None), false));
    blocks.push(input(
        "Reason",
        json!({"type":"plain_text_input","action_id":"reason",
        "multiline":true,"max_length":1000,"placeholder":plain("If you reject this proposal, explain why.")}),
        true,
    ));
    modal(
        Form {
            user: user.to_owned(),
            connection: grant.id,
            request: Request::Decide {
                project,
                document,
                revision,
                cloud,
                local,
            },
        },
        "Review proposal",
        "Confirm decision",
        blocks,
    )
}

pub(super) fn fields(values: &Value, cloud: Option<Uuid>, local: bool) -> Fields {
    let action = match selection(values, "choice") {
        Some(action @ ("accept" | "reject")) => action,
        Some("build") if cloud.is_some() => "build",
        Some("local") if cloud.is_some() && local => "local",
        _ => return Err(("choice", "Choose an available decision.")),
    };
    let reason = word(&values["reason"]["reason"]["value"]).unwrap_or_default();
    if action == "reject" && reason.is_empty() {
        return Err((
            "reason",
            "Give the team a reason for rejecting this proposal.",
        ));
    }
    if reason.len() > acceptance::RATIONALE_MAX_BYTES
        || reason.chars().any(|c| c.is_control() && c != '\n')
    {
        return Err(("reason", "Use plain text up to 1,000 characters."));
    }
    Ok(json!({"action":action,"reason":reason}))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn submit(
    state: &AppState,
    install: &Install,
    event_id: &str,
    grant: &Grant,
    user: &str,
    document: Uuid,
    revision: Uuid,
    cloud: Option<Uuid>,
    fields: &Value,
) -> AppResult<bool> {
    let action = word(&fields["action"]).ok_or(AppError::Forbidden)?;
    let destination = match action {
        "build" => Some(build::Destination::Cloud),
        "local" if worker::slack_member_proven(state, install, grant).await? => {
            Some(build::Destination::Local)
        }
        "local" => {
            return super::super::post_direct(
                &install.token,
                user,
                "Slack couldn't verify workspace membership. Review the proposal in Hamster.",
            )
            .await
            .map(|_| true);
        }
        "accept" | "reject" => None,
        _ => return Err(AppError::Forbidden),
    };
    let request = match destination {
        Some(destination) => Some(build::Request {
            thread_id: cloud.ok_or(AppError::Forbidden)?,
            destination,
        }),
        None => None,
    };
    let result = prompts::decide_reviewed(
        state,
        grant,
        &format!("chat:{event_id}"),
        acceptance::Decide {
            file_id: document,
            revision,
            action: if action == "reject" {
                "reject"
            } else {
                "accept"
            }
            .to_owned(),
            rationale: word(&fields["reason"]).unwrap_or_default().to_owned(),
        },
        request,
    )
    .await;
    let message = match &result {
        Ok(receipt) => word(&receipt["buildStatus"]).unwrap_or(if action == "reject" {
            "Proposal rejected."
        } else {
            "Proposal accepted."
        }),
        Err(AppError::Conflict(_) | AppError::ConflictWithRecovery { .. }) => CHANGED,
        Err(AppError::Invalid(message)) if message == build::DISCONNECTED => build::DISCONNECTED,
        Err(AppError::Forbidden | AppError::NotFound | AppError::Invalid(_)) => {
            "Hamster couldn't record your decision. Open the proposal and check your access."
        }
        Err(_) => return result.map(|_| false),
    };
    // A transient Slack refusal retries only the receipt. Re-running a successful
    // decision would find a settled proposal and send a misleading conflict.
    sqlx::query("UPDATE chat_events SET envelope=jsonb_set(envelope,'{receipt}',to_jsonb($3::text)) WHERE install_id=$1 AND event_id=$2")
        .bind(install.id).bind(event_id).bind(message).execute(&state.pool).await?;
    super::super::post_direct(&install.token, user, message).await?;
    Ok(true)
}
