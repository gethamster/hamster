//! Per-request switch onto one of this person's existing API-key connections when the
//! team's model fails for a long time. One person's connection never runs another
//! person's request. Subscriptions are never offered. Keys are never created here.

use super::*;
use crate::auth::CurrentUser;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use serde::Deserialize;
use sqlx::Row;

use super::endpoints;

pub(crate) const TRY_AGAIN: &str = "Try again";
pub(crate) const CHOOSE_ANOTHER: &str = "Choose another provider";
const SUBSCRIPTION_LINE: &str =
    "A subscription can't be used here. Add an API-key connection on that page.";

const LONG_LASTING: &[&str] = &[
    "team_model_out_of_credit",
    "team_model_key_invalid",
    "team_model_not_offered",
];

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/conversations/{id}/model-fallback",
            get(conversation_offer),
        )
        .route(
            "/api/v1/conversations/{id}/model-fallback/answer",
            post(conversation_answer),
        )
        .route(
            "/api/v1/conversations/{id}/model-fallback/retry",
            post(conversation_retry),
        )
        .route(
            "/api/v1/conversations/{id}/model-outage",
            get(conversation_outage),
        )
}

pub(crate) fn long_lasting_reason(reason: &str) -> bool {
    LONG_LASTING.contains(&reason)
}

pub(crate) fn provider_label(library: &str) -> &'static str {
    match library {
        "anthropic" => "Anthropic",
        "openai" => "OpenAI",
        "openrouter" => "OpenRouter",
        "tuara" => "Tuara",
        "openai-compatible" => "OpenAI-compatible",
        _ => "API",
    }
}

pub(crate) fn settings_url(origin: &str) -> String {
    crate::system_mcp::links::SettingsPage::PersonalInference.url(origin)
}

pub(crate) fn choose_another_link(origin: &str) -> String {
    format!("[{CHOOSE_ANOTHER}]({})", settings_url(origin))
}

pub(crate) fn connection_button(library: &str, label: &str, same_library: usize) -> String {
    let provider = provider_label(library);
    if same_library > 1 && !label.is_empty() && label != provider {
        format!("Use my {provider} connection ({label})")
    } else {
        format!("Use my {provider} connection")
    }
}

pub(crate) fn switch_sentence(origin: &str, subscription_only: bool) -> String {
    let mut text = choose_another_link(origin);
    if subscription_only {
        text.push('\n');
        text.push_str(SUBSCRIPTION_LINE);
    }
    text
}

/// Slack shows a Markdown link as `<url|label>`.
pub(crate) fn slack_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('[') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(mid) = after.find("](") else {
            out.push('[');
            rest = after;
            continue;
        };
        let label = &after[..mid];
        let after_url = &after[mid + 2..];
        let Some(end) = after_url.find(')') else {
            out.push('[');
            rest = after;
            continue;
        };
        let url = &after_url[..end];
        out.push_str(&format!("<{url}|{label}>"));
        rest = &after_url[end + 1..];
    }
    out.push_str(rest);
    out
}

/// API-key connections this person owns that the hosted transport can run.
pub(crate) async fn api_keys(
    pool: &sqlx::PgPool,
    user: Uuid,
) -> AppResult<Vec<(Uuid, String, String)>> {
    let rows = sqlx::query(
        "SELECT id, library_id, label FROM provider_connections \
         WHERE tenant_id=$1 AND scope='personal' AND owner_user_id=$2 \
           AND method='api-key' AND state='active' AND selected \
           AND library_id IN ('openrouter','tuara','openai','anthropic','openai-compatible') \
         ORDER BY label, id",
    )
    .bind(tenant()?)
    .bind(user)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            (
                row.get("id"),
                row.get::<String, _>("library_id"),
                row.get::<String, _>("label"),
            )
        })
        .collect())
}

/// The grant for this request, if the asker accepted one. Bound to the asker, never the
/// conversation creator.
pub(crate) async fn grant_selection(
    conn: &mut sqlx::PgConnection,
    context: &ExecutionContext,
) -> AppResult<Option<Selection>> {
    let Some(conversation) = context.conversation_id else {
        return Ok(None);
    };
    let Some(connection_id) = accepted_connection(conn, conversation, context.actor_id).await?
    else {
        return Ok(None);
    };
    selection_for_key(conn, context, connection_id).await
}

async fn accepted_connection(
    conn: &mut sqlx::PgConnection,
    conversation: Uuid,
    asker: Uuid,
) -> AppResult<Option<Uuid>> {
    if let Some(id) = sqlx::query_scalar::<_, Uuid>(
        "SELECT (detail->>'connectionId')::uuid FROM chat_prompts \
         WHERE kind='model_fallback' AND state='answered' AND target_id=$1 \
           AND detail->>'askerId'=$2 AND detail->>'connectionId' IS NOT NULL \
         ORDER BY updated_at DESC LIMIT 1",
    )
    .bind(conversation)
    .bind(asker.to_string())
    .fetch_optional(&mut *conn)
    .await?
    {
        return Ok(Some(id));
    }
    sqlx::query_scalar(
        "SELECT (reply_value->>'connectionId')::uuid FROM intelligence_native_inputs i \
         WHERE conversation_id=$1 AND respondent_id=$2 \
           AND native_request->>'kind'='model_fallback' AND state='resolved' \
           AND reply_value->>'accept'='true' AND reply_value->>'connectionId' IS NOT NULL \
           AND NOT EXISTS (SELECT 1 FROM conversation_question_endings e \
                           WHERE e.conversation_id=i.conversation_id \
                             AND e.input_request_id=i.input_request_id) \
         ORDER BY replied_at DESC NULLS LAST LIMIT 1",
    )
    .bind(conversation)
    .bind(asker)
    .fetch_optional(&mut *conn)
    .await
    .map_err(Into::into)
}

async fn selection_for_key(
    conn: &mut sqlx::PgConnection,
    context: &ExecutionContext,
    connection_id: Uuid,
) -> AppResult<Option<Selection>> {
    let row = sqlx::query(
        "SELECT id, library_id, public_config, revision, scope, owner_user_id, method, state, selected, tenant_id \
         FROM provider_connections WHERE id=$1",
    )
    .bind(connection_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let owner: Option<Uuid> = row.get("owner_user_id");
    if row.get::<String, _>("tenant_id") != tenant()?
        || row.get::<String, _>("scope") != "personal"
        || owner != Some(context.actor_id)
        || row.get::<String, _>("method") != "api-key"
        || row.get::<String, _>("state") != "active"
        || !row.get::<bool, _>("selected")
    {
        return Ok(None);
    }
    let library: String = row.get("library_id");
    if super::selection::hosted_provider_unusable_reason(&library)?.is_some() {
        return Ok(None);
    }
    let Some(provider) = compatible(&library) else {
        return Ok(None);
    };
    let model = model_for_connection(
        conn,
        context,
        connection_id,
        &library,
        &row.get("public_config"),
    )
    .await?;
    let Some(model) = model else {
        return Ok(None);
    };
    let config: Value = row.get("public_config");
    let transport = if library == "openai-compatible" {
        Some(endpoints::transport(&config)?.to_owned())
    } else {
        None
    };
    let base_url = if library == "openai-compatible" {
        let endpoint = config["endpoint"].as_str().unwrap_or_default();
        system_provider_library::sandbox_base_url(endpoint, crate::providers::endpoint_reach()?)
    } else {
        None
    };
    Ok(Some(Selection {
        provider: provider.into(),
        base_url,
        transport,
        context_window_tokens: None,
        model_id: model,
        connection_id,
        connection_revision: row.get("revision"),
        work: "discovery",
        personal: true,
        reasoning_effort: None,
        max_output_tokens: None,
    }))
}

async fn model_for_connection(
    conn: &mut sqlx::PgConnection,
    context: &ExecutionContext,
    connection_id: Uuid,
    library: &str,
    config: &Value,
) -> AppResult<Option<String>> {
    if let Some(model) = sqlx::query_scalar::<_, String>(
        "SELECT model_id FROM provider_model_defaults \
         WHERE connection_id=$1 AND scope='personal' AND owner_user_id=$2 \
         ORDER BY CASE role WHEN 'discovery' THEN 0 WHEN 'system' THEN 1 ELSE 2 END LIMIT 1",
    )
    .bind(connection_id)
    .bind(context.actor_id)
    .fetch_optional(&mut *conn)
    .await?
    {
        return Ok(Some(model));
    }
    if library == "openai-compatible" {
        let models = endpoints::configured_models(config)?;
        return Ok(models
            .first()
            .map(|entry| entry["id"].as_str().unwrap_or("").to_owned())
            .filter(|id| !id.is_empty()));
    }
    // Reuse the team's chosen model id when this library can serve that shape.
    if let Some(team) = sqlx::query_scalar::<_, String>(
        "SELECT model_id FROM provider_model_defaults \
         WHERE tenant_id=$1 AND scope='instance' AND role IN ('discovery','system') \
         ORDER BY CASE role WHEN 'discovery' THEN 0 ELSE 1 END LIMIT 1",
    )
    .bind(tenant()?)
    .fetch_optional(&mut *conn)
    .await?
        && super::selection::model_for_library(library, &team)
    {
        return Ok(Some(team));
    }
    Ok(match library {
        "anthropic" => Some("claude-sonnet-4-5".into()),
        "openai" => Some("gpt-4.1".into()),
        _ => None,
    })
}

/// Drop a grant when a later ordinary message starts, so the next request uses the team key.
pub(crate) async fn clear_grant_unless_retry(
    pool: &sqlx::PgPool,
    conversation: Uuid,
    actor: Uuid,
    operation: &str,
) -> AppResult<()> {
    if operation.starts_with("fallback:") {
        return Ok(());
    }
    sqlx::query(
        "UPDATE chat_prompts SET state='closed', updated_at=now() \
         WHERE kind='model_fallback' AND state='answered' AND target_id=$1 \
           AND detail->>'askerId'=$2",
    )
    .bind(conversation)
    .bind(actor.to_string())
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO conversation_question_endings(conversation_id, input_request_id, reason) \
         SELECT conversation_id, input_request_id, 'ask_cancelled' \
         FROM intelligence_native_inputs \
         WHERE conversation_id=$1 AND respondent_id=$2 \
           AND native_request->>'kind'='model_fallback' AND state='resolved' \
           AND reply_value->>'accept'='true' \
         ON CONFLICT DO NOTHING",
    )
    .bind(conversation)
    .bind(actor)
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(Clone, Debug)]
pub(crate) struct Offer {
    pub ask_id: Uuid,
    pub text: String,
    pub kind: OfferKind,
    pub choices: Vec<(Uuid, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OfferKind {
    Switch,
    NoKey,
}

/// Build or reuse the pending offer for this asker after a long-lasting team-model failure.
pub(crate) async fn offer(
    state: &AppState,
    org: Uuid,
    conversation: Uuid,
    asker: Uuid,
    invocation: Option<Uuid>,
    prompt: &str,
    reason: &str,
    reason_sentence: &str,
    shared_channel: bool,
) -> AppResult<Option<Offer>> {
    if shared_channel || !long_lasting_reason(reason) {
        return Ok(None);
    }
    let _ = prompt;
    {
        let mut conn = state.pool.acquire().await?;
        if accepted_connection(&mut conn, conversation, asker)
            .await?
            .is_some()
        {
            return Ok(None);
        }
    }
    if let Some(existing) = pending_offer(state, conversation, asker, reason_sentence).await? {
        return Ok(Some(existing));
    }
    let keys = api_keys(&state.pool, asker).await?;
    let origin = state.config.origin();
    let subscription_only = subscription_only(&state.pool, asker).await?;
    let text = switch_sentence(origin, subscription_only && keys.is_empty());
    let _ = (reason, reason_sentence);
    if keys.is_empty() {
        return Ok(Some(Offer {
            ask_id: Uuid::nil(),
            text,
            kind: OfferKind::NoKey,
            choices: vec![],
        }));
    }
    let ask_id = insert_ask(state, org, conversation, asker, invocation, reason, None).await?;
    Ok(Some(Offer {
        ask_id,
        text,
        kind: OfferKind::Switch,
        choices: connection_choices(&keys),
    }))
}

fn connection_choices(keys: &[(Uuid, String, String)]) -> Vec<(Uuid, String)> {
    let mut counts = std::collections::HashMap::<&str, usize>::new();
    for (_, library, _) in keys {
        *counts.entry(library.as_str()).or_default() += 1;
    }
    keys.iter()
        .map(|(id, library, label)| {
            (
                *id,
                connection_button(library, label, counts[library.as_str()]),
            )
        })
        .collect()
}

async fn subscription_only(pool: &sqlx::PgPool, user: Uuid) -> AppResult<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM provider_connections \
         WHERE tenant_id=$1 AND scope='personal' AND owner_user_id=$2 \
           AND state='active' AND method<>'api-key')",
    )
    .bind(tenant()?)
    .bind(user)
    .fetch_one(pool)
    .await
    .map_err(Into::into)
}

async fn pending_offer(
    state: &AppState,
    conversation: Uuid,
    asker: Uuid,
    reason_sentence: &str,
) -> AppResult<Option<Offer>> {
    let Some((ask_id, _)) = pending_ask(&state.pool, conversation, asker).await? else {
        return Ok(None);
    };
    let _ = reason_sentence;
    let keys = api_keys(&state.pool, asker).await?;
    if keys.is_empty() {
        return Ok(None);
    }
    let origin = state.config.origin();
    Ok(Some(Offer {
        ask_id,
        text: switch_sentence(origin, false),
        kind: OfferKind::Switch,
        choices: connection_choices(&keys),
    }))
}

async fn pending_ask(
    pool: &sqlx::PgPool,
    conversation: Uuid,
    asker: Uuid,
) -> AppResult<Option<(Uuid, Option<Uuid>)>> {
    if let Some(row) = sqlx::query(
        "SELECT id, detail->>'connectionId' AS connection_id FROM chat_prompts \
         WHERE kind='model_fallback' AND state='open' AND target_id=$1 \
           AND detail->>'askerId'=$2 \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(conversation)
    .bind(asker.to_string())
    .fetch_optional(pool)
    .await?
    {
        let chosen = row
            .get::<Option<String>, _>("connection_id")
            .and_then(|value| Uuid::parse_str(&value).ok());
        return Ok(Some((row.get("id"), chosen)));
    }
    let row = sqlx::query(
        "SELECT id, native_request->>'connectionId' AS connection_id \
         FROM intelligence_native_inputs \
         WHERE conversation_id=$1 AND respondent_id=$2 \
           AND native_request->>'kind'='model_fallback' AND state='pending' \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(conversation)
    .bind(asker)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| {
        let chosen = row
            .get::<Option<String>, _>("connection_id")
            .and_then(|value| Uuid::parse_str(&value).ok());
        (row.get("id"), chosen)
    }))
}

async fn insert_ask(
    state: &AppState,
    org: Uuid,
    conversation: Uuid,
    asker: Uuid,
    invocation: Option<Uuid>,
    reason: &str,
    connection_id: Option<Uuid>,
) -> AppResult<Uuid> {
    if let Some((existing, _)) = pending_ask(&state.pool, conversation, asker).await? {
        return Ok(existing);
    }
    let id = Uuid::new_v4();
    let detail = json!({
        "askerId": asker,
        "conversationId": conversation,
        "invocationId": invocation,
        "reason": reason,
        "connectionId": connection_id,
    });
    if let Some((install, slack_user)) = slack_link(&state.pool, org, asker).await? {
        sqlx::query(
            "INSERT INTO chat_prompts \
             (id, install_id, external_user_id, kind, target_id, request_id, detail) \
             VALUES ($1,$2,$3,'model_fallback',$4,$5,$6)",
        )
        .bind(id)
        .bind(install)
        .bind(slack_user)
        .bind(conversation)
        .bind(id.to_string())
        .bind(&detail)
        .execute(&state.pool)
        .await?;
        return Ok(id);
    }
    insert_native_ask(state, org, conversation, asker, id, &detail).await?;
    Ok(id)
}

async fn slack_link(
    pool: &sqlx::PgPool,
    org: Uuid,
    asker: Uuid,
) -> AppResult<Option<(Uuid, String)>> {
    let row = sqlx::query(
        "SELECT i.id, l.external_user_id FROM chat_links l \
         JOIN chat_installs i ON i.id=l.install_id \
         WHERE l.actor_id=$1 AND i.org_id=$2 AND i.provider='slack' \
           AND l.revoked_at IS NULL AND i.revoked_at IS NULL \
         ORDER BY i.id LIMIT 1",
    )
    .bind(asker)
    .bind(org)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| (row.get("id"), row.get("external_user_id"))))
}

async fn insert_native_ask(
    state: &AppState,
    org: Uuid,
    conversation: Uuid,
    asker: Uuid,
    id: Uuid,
    detail: &Value,
) -> AppResult<()> {
    let request_id = id.to_string();
    let session = format!("model-fallback:{conversation}");
    let target_id: Uuid = sqlx::query_scalar(
        "SELECT COALESCE(thread_id, id) FROM agent_conversations WHERE id=$1 AND org_id=$2",
    )
    .bind(conversation)
    .bind(org)
    .fetch_one(&state.pool)
    .await?;
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM resources WHERE org_id=$1 AND id=$2")
            .bind(org)
            .bind(target_id)
            .fetch_optional(&state.pool)
            .await?
            .unwrap_or(1);
    let revision: i64 = sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
        .bind(org)
        .fetch_one(&state.pool)
        .await?;
    let native_request = json!({
        "requestId": request_id,
        "kind": "model_fallback",
        "reason": detail["reason"],
        "connectionId": detail["connectionId"],
        "invocationId": detail["invocationId"],
    });
    sqlx::query(
        "INSERT INTO intelligence_native_inputs(\
            id, org_id, conversation_id, session_id, input_request_id, respondent_id, \
            target_id, target_version, audience, policy_revision, native_request, \
            source_snapshot, input_event_id, delivery_ids) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,'[]',$5,'{}')",
    )
    .bind(id)
    .bind(org)
    .bind(conversation)
    .bind(&session)
    .bind(&request_id)
    .bind(asker)
    .bind(target_id)
    .bind(version)
    .bind(&[asker][..])
    .bind(revision)
    .bind(&native_request)
    .execute(&state.pool)
    .await?;
    Ok(())
}

async fn mark_answered(
    pool: &sqlx::PgPool,
    ask_id: Uuid,
    actor: Uuid,
    accept: bool,
    connection_id: Option<Uuid>,
) -> AppResult<()> {
    let slack = sqlx::query(
        "UPDATE chat_prompts SET state=$3, updated_at=now(), \
                detail=detail || jsonb_build_object('connectionId', $4::text, 'accept', $5) \
         WHERE id=$1 AND kind='model_fallback' AND state='open' AND detail->>'askerId'=$2",
    )
    .bind(ask_id)
    .bind(actor.to_string())
    .bind(if accept { "answered" } else { "closed" })
    .bind(connection_id.map(|id| id.to_string()))
    .bind(accept)
    .execute(pool)
    .await?
    .rows_affected();
    if slack == 1 {
        return Ok(());
    }
    let native = sqlx::query(
        "UPDATE intelligence_native_inputs \
         SET state='resolved', reply_value=$3, replied_by=$2, replied_at=now() \
         WHERE id=$1 AND respondent_id=$2 AND native_request->>'kind'='model_fallback' \
           AND state='pending'",
    )
    .bind(ask_id)
    .bind(actor)
    .bind(json!({
        "accept": accept,
        "connectionId": connection_id,
    }))
    .execute(pool)
    .await?
    .rows_affected();
    if native == 1 {
        if !accept {
            sqlx::query(
                "INSERT INTO conversation_question_dismissals(\
                    conversation_id, input_request_id, reason, dismissed_by) \
                 SELECT conversation_id, input_request_id, 'dismissed', $2 \
                 FROM intelligence_native_inputs WHERE id=$1 \
                 ON CONFLICT DO NOTHING",
            )
            .bind(ask_id)
            .bind(actor)
            .execute(pool)
            .await?;
        }
        return Ok(());
    }
    Err(AppError::Conflict(
        "That question is already answered.".into(),
    ))
}

pub(crate) async fn answer(
    state: &AppState,
    conversation: Uuid,
    actor: Uuid,
    ask_id: Uuid,
    accept: bool,
    connection_id: Option<Uuid>,
) -> AppResult<Value> {
    let Some((pending_id, stored)) = pending_ask(&state.pool, conversation, actor).await? else {
        return Err(AppError::NotFound);
    };
    if pending_id != ask_id {
        let owner = lookup_asker(&state.pool, ask_id, conversation).await?;
        if owner != Some(actor) {
            return Err(AppError::Forbidden);
        }
        return Err(AppError::Conflict(
            "That question is already answered.".into(),
        ));
    }
    if !accept {
        mark_answered(&state.pool, ask_id, actor, false, None).await?;
        return Ok(json!({"answered":"declined"}));
    }
    let chosen = connection_id
        .or(stored)
        .ok_or_else(|| AppError::Invalid("Choose which connection to use.".into()))?;
    let keys = api_keys(&state.pool, actor).await?;
    if !keys.iter().any(|(id, _, _)| *id == chosen) {
        return Err(AppError::Forbidden);
    }
    mark_answered(&state.pool, ask_id, actor, true, Some(chosen)).await?;
    let prompt = last_prompt(&state.pool, conversation).await?;
    crate::integrations::conversations::send(
        state,
        actor,
        conversation,
        &format!("fallback:{ask_id}"),
        &prompt,
    )
    .await?;
    Ok(json!({"answered":"accepted"}))
}

async fn lookup_asker(
    pool: &sqlx::PgPool,
    ask_id: Uuid,
    conversation: Uuid,
) -> AppResult<Option<Uuid>> {
    if let Some(asker) = sqlx::query_scalar::<_, String>(
        "SELECT detail->>'askerId' FROM chat_prompts \
         WHERE id=$1 AND kind='model_fallback' AND target_id=$2",
    )
    .bind(ask_id)
    .bind(conversation)
    .fetch_optional(pool)
    .await?
    {
        return Ok(Uuid::parse_str(&asker).ok());
    }
    sqlx::query_scalar(
        "SELECT respondent_id FROM intelligence_native_inputs \
         WHERE id=$1 AND conversation_id=$2 AND native_request->>'kind'='model_fallback'",
    )
    .bind(ask_id)
    .bind(conversation)
    .fetch_optional(pool)
    .await
    .map_err(Into::into)
}

pub(crate) async fn lookup_click(
    pool: &sqlx::PgPool,
    ask_id: Uuid,
) -> AppResult<Option<(Uuid, Uuid)>> {
    if let Some(row) = sqlx::query(
        "SELECT target_id, detail->>'askerId' AS asker FROM chat_prompts \
         WHERE id=$1 AND kind='model_fallback'",
    )
    .bind(ask_id)
    .fetch_optional(pool)
    .await?
    {
        let asker = row
            .get::<Option<String>, _>("asker")
            .and_then(|value| Uuid::parse_str(&value).ok());
        if let Some(asker) = asker {
            return Ok(Some((row.get("target_id"), asker)));
        }
    }
    let row = sqlx::query(
        "SELECT conversation_id, respondent_id FROM intelligence_native_inputs \
         WHERE id=$1 AND native_request->>'kind'='model_fallback'",
    )
    .bind(ask_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| (row.get("conversation_id"), row.get("respondent_id"))))
}

pub(crate) async fn retry(state: &AppState, conversation: Uuid, actor: Uuid) -> AppResult<Value> {
    let prompt = last_prompt(&state.pool, conversation).await?;
    crate::integrations::conversations::send(
        state,
        actor,
        conversation,
        &format!("fallback-retry:{}", Uuid::new_v4()),
        &prompt,
    )
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OfferQuery {
    reason: String,
    reason_sentence: String,
}

async fn conversation_offer(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<OfferQuery>,
) -> AppResult<Json<Value>> {
    crate::integrations::conversations::authorized(&state, user.user_id, id, "comment").await?;
    Ok(Json(offer_json(
        offer_for_conversation(
            &state,
            id,
            user.user_id,
            &query.reason,
            &query.reason_sentence,
        )
        .await?,
    )))
}

// The conversation offer is completed by `offer_for_conversation`, which the web handler
// calls with the failed turn's reason. Kept as a thin wrapper so the route stays small.
pub(crate) async fn offer_for_conversation(
    state: &AppState,
    conversation: Uuid,
    asker: Uuid,
    reason: &str,
    reason_sentence: &str,
) -> AppResult<Option<Offer>> {
    let org: Uuid = sqlx::query_scalar("SELECT org_id FROM agent_conversations WHERE id=$1")
        .bind(conversation)
        .fetch_one(&state.pool)
        .await?;
    let prompt = last_prompt(&state.pool, conversation).await?;
    offer(
        state,
        org,
        conversation,
        asker,
        None,
        &prompt,
        reason,
        reason_sentence,
        false,
    )
    .await
}

async fn last_prompt(pool: &sqlx::PgPool, conversation: Uuid) -> AppResult<String> {
    let text: Option<String> = sqlx::query_scalar(
        "SELECT event->'data'->>'message' FROM conversation_events \
         WHERE conversation_id=$1 AND event->>'type'='message.received' \
         ORDER BY generation DESC, harness_index DESC LIMIT 1",
    )
    .bind(conversation)
    .fetch_optional(pool)
    .await?;
    Ok(text
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "Continue.".into()))
}

/// After a failed Discovery ask, attach this person's provider-switch offer.
pub(crate) async fn attach_to_failed_ask(
    state: &AppState,
    conversation: Uuid,
    asker: Uuid,
    result: &mut Value,
) -> AppResult<()> {
    if result["status"] != "failed" {
        return Ok(());
    }
    let reason = result["error"]["failure"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let sentence = result["error"]["failure"]["reason"]
        .as_str()
        .or_else(|| result["error"]["message"].as_str())
        .unwrap_or("I can't run this right now: I can't reach the team's model.")
        .to_owned();
    let org: Uuid = sqlx::query_scalar("SELECT org_id FROM agent_conversations WHERE id=$1")
        .bind(conversation)
        .fetch_one(&state.pool)
        .await?;
    if let Some(notice) =
        crate::provider_models::outage::notice_for(state, org, &reason, false).await?
        && let Some(text) = result["error"]["message"].as_str()
    {
        let told = format!("{text} {notice}");
        result["error"]["message"] = json!(told);
        result["outageNotice"] = json!(notice);
    }
    let Some(offer) =
        offer_for_conversation(state, conversation, asker, &reason, &sentence).await?
    else {
        return Ok(());
    };
    result["modelFallback"] = offer_json(Some(offer.clone()));
    if let Some(text) = result["error"]["message"].as_str() {
        result["error"]["message"] = json!(format!("{text} {}", offer.text));
    } else {
        result["error"]["message"] = json!(offer.text);
    }
    Ok(())
}

#[derive(Deserialize)]
struct OutageQuery {
    reason: String,
}

async fn conversation_outage(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<OutageQuery>,
) -> AppResult<Json<Value>> {
    crate::integrations::conversations::authorized(&state, user.user_id, id, "comment").await?;
    let org: Uuid = sqlx::query_scalar("SELECT org_id FROM agent_conversations WHERE id=$1")
        .bind(id)
        .fetch_one(&state.pool)
        .await?;
    let notice = crate::provider_models::outage::notice_for(&state, org, &query.reason, false)
        .await?
        .unwrap_or_default();
    Ok(Json(json!({ "notice": notice })))
}

pub(crate) async fn mcp_answer(
    state: &AppState,
    conversation: Uuid,
    actor: Uuid,
    args: &Value,
) -> AppResult<Value> {
    let parsed = args["answer"]
        .as_str()
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .unwrap_or_else(|| args.clone());
    let ask_id = parsed["askId"]
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(|| AppError::Invalid("askId is required.".into()))?;
    let connection_id = parsed["connectionId"]
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(|| AppError::Invalid("connectionId is required.".into()))?;
    crate::integrations::conversations::authorized(state, actor, conversation, "comment").await?;
    answer(
        state,
        conversation,
        actor,
        ask_id,
        true,
        Some(connection_id),
    )
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnswerBody {
    ask_id: Uuid,
    connection_id: Uuid,
}

async fn conversation_retry(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    crate::integrations::conversations::authorized(&state, user.user_id, id, "comment").await?;
    Ok(Json(retry(&state, id, user.user_id).await?))
}

async fn conversation_answer(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(input): Json<AnswerBody>,
) -> AppResult<Json<Value>> {
    crate::integrations::conversations::authorized(&state, user.user_id, id, "comment").await?;
    Ok(Json(
        answer(
            &state,
            id,
            user.user_id,
            input.ask_id,
            true,
            Some(input.connection_id),
        )
        .await?,
    ))
}

pub(crate) fn offer_json(offer: Option<Offer>) -> Value {
    match offer {
        Some(offer) => json!({
            "askId": offer.ask_id,
            "text": offer.text,
            "kind": match offer.kind {
                OfferKind::Switch => "switch",
                OfferKind::NoKey => "no_key",
            },
            "choices": offer.choices.into_iter().map(|(id, label)| json!({"id": id, "label": label})).collect::<Vec<_>>(),
            "tryAgain": TRY_AGAIN,
            "chooseAnother": CHOOSE_ANOTHER,
        }),
        None => json!(null),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lasting_classes_are_the_ones_the_question_follows() {
        assert!(long_lasting_reason("team_model_out_of_credit"));
        assert!(long_lasting_reason("team_model_key_invalid"));
        assert!(long_lasting_reason("team_model_not_offered"));
        assert!(!long_lasting_reason("team_model_busy"));
        assert!(!long_lasting_reason("installation_model_billing"));
    }

    #[test]
    fn the_switch_copy_links_settings_and_never_asks_or_provisions_a_key() {
        let text = switch_sentence("https://studio.example", true);
        assert!(text.contains("https://studio.example/#settings/personal-inference"));
        assert!(text.contains(CHOOSE_ANOTHER));
        assert!(text.contains("A subscription can't be used here"));
        assert!(text.contains("Add an API-key connection on that page"));
        let with_keys = switch_sentence("https://studio.example", false);
        assert!(!with_keys.contains("subscription"));
        assert!(!text.contains("May I"));
        assert!(!text.contains("I'll ask"));
        assert!(!text.contains("Get an API key"));
        assert!(!text.contains("console.anthropic.com"));
        assert!(!text.contains("platform.openai.com"));
        assert!(!text.contains("foundry.tryhamster.com"));
        assert!(!text.contains("Chief"));
        let slack = slack_text(&text);
        assert!(slack.contains(
            "<https://studio.example/#settings/personal-inference|Choose another provider>"
        ));
        assert!(!slack.contains("]("));
        assert_eq!(
            connection_button("anthropic", "Work", 1),
            "Use my Anthropic connection"
        );
        assert_eq!(
            connection_button("anthropic", "Work", 2),
            "Use my Anthropic connection (Work)"
        );
    }

    #[test]
    fn a_subscription_library_is_never_named_as_an_api_key() {
        assert_eq!(provider_label("chatgpt"), "API");
        assert_eq!(provider_label("anthropic"), "Anthropic");
    }
}
