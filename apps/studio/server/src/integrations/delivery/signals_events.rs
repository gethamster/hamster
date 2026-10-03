//! Private event ingress reads canonical owning evidence; producer text grants no authority.
use super::*;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SignalEvent {
    pub event_id: Uuid,
    pub schema_version: i32,
    pub tenant_id: String,
    pub project_id: String,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub brief_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub run_id: String,
    pub event_type: String,
    pub payload: std::collections::BTreeMap<String, String>,
    pub idempotency_key: String,
    pub occurred_at: DateTime<Utc>,
}
pub(crate) struct SignalPage {
    pub events: Vec<Value>,
    pub next_cursor: Option<Uuid>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    items: Vec<Value>,
    next_cursor: Option<String>,
}

async fn owner_get(
    clients: &Clients,
    scope: &Scope,
    segments: &[&str],
    after: Option<Uuid>,
) -> AppResult<Value> {
    let base = clients
        .signals
        .as_ref()
        .ok_or_else(|| AppError::Unavailable("Signals event source is not configured.".into()))?;
    let token = clients
        .grant(&scope.backend_project, &scope.tenant)?
        .signals_token
        .as_ref()
        .ok_or(AppError::Forbidden)?;
    let mut request = clients
        .http
        .get(crate::integrations::clients::endpoint(base, segments)?)
        .bearer_auth(token)
        .header("X-Tenant-ID", &scope.tenant)
        .timeout(Duration::from_secs(2));
    if let Some(after) = after {
        request = request.query(&[("after", after.to_string())]);
    }
    crate::integrations::clients::json_response(request.send().await).await
}

pub(crate) fn signal_event_matches(event: &Value, binding: &Value) -> AppResult<bool> {
    let parsed: SignalEvent = serde_json::from_value(event.clone())
        .map_err(|_| AppError::Unavailable("Signals returned an invalid event.".into()))?;
    if parsed.schema_version != 1
        || parsed.tenant_id != binding["tenantId"]
        || parsed.event_type.is_empty()
        || parsed.event_type.len() > 100
        || parsed.idempotency_key.is_empty()
        || parsed.idempotency_key.len() > 256
        || parsed.payload.len() > 32
        || serde_json::to_vec(event).map_or(true, |bytes| bytes.len() > 128000)
        || parsed
            .payload
            .iter()
            .any(|(k, v)| k.len() > 100 || v.len() > 32000)
    {
        return Err(AppError::Unavailable(
            "Signals event identity is invalid.".into(),
        ));
    }
    if parsed.event_type != "signal.finding.created.v1"
        || parsed.project_id != binding["backendProjectId"]
        || parsed.thread_id != binding["targetId"]
        || parsed.run_id != binding["runId"]
        || (!parsed.brief_id.is_empty() && parsed.brief_id != binding["targetId"])
    {
        return Ok(false);
    }
    if parsed.payload.len() != 1
        || parsed
            .payload
            .get("finding_id")
            .and_then(|id| Uuid::parse_str(id).ok())
            .is_none()
    {
        return Err(AppError::Unavailable(
            "Signals finding event has no exact identity.".into(),
        ));
    }
    Ok(true)
}

async fn bound_scope(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    binding: &Value,
) -> AppResult<Scope> {
    let work = crate::intelligence::coordination::id(binding, "targetId")?;
    let scope = scope(state, context.actor_id, work, "read").await?;
    context_live(state, context).await?;
    if binding["orgId"] != scope.org.to_string()
        || scope.org != context.organization_id
        || binding["projectId"] != scope.project.to_string()
        || binding["tenantId"] != scope.tenant
        || binding["backendProjectId"] != scope.backend_project
        || binding["policyRevision"] != context.policy_revision
        || binding["audience"] != json!(context.audience)
        || binding["runId"] != run(state, &scope).await?
    {
        return Err(AppError::Forbidden);
    }
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2")
            .bind(work)
            .bind(scope.org)
            .fetch_one(&state.pool)
            .await?;
    if binding["targetVersion"] != version {
        return Err(AppError::Conflict(
            "The approved Signals target changed.".into(),
        ));
    }
    authorize(state, &scope, &context.audience).await?;
    Ok(scope)
}

pub(crate) async fn signal_event_page(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    binding: &Value,
    after: Option<Uuid>,
) -> AppResult<SignalPage> {
    let scope = bound_scope(state, context, binding).await?;
    let clients = Clients::configured(scope.org)?;
    let page: Page =
        serde_json::from_value(owner_get(&clients, &scope, &["v1", "events"], after).await?)
            .map_err(|_| AppError::Unavailable("Signals returned an invalid event page.".into()))?;
    if page.items.len() > 200 {
        return Err(AppError::Unavailable(
            "Signals event page exceeds its bound.".into(),
        ));
    }
    let cursor = page
        .next_cursor
        .filter(|s| !s.is_empty())
        .map(|s| Uuid::parse_str(&s))
        .transpose()
        .map_err(|_| AppError::Unavailable("Signals cursor is invalid.".into()))?;
    let mut ids = std::collections::BTreeSet::new();
    for event in &page.items {
        signal_event_matches(event, binding)?;
        let id = crate::intelligence::coordination::id(event, "event_id")?;
        if Some(id) == after || !ids.insert(id) {
            return Err(AppError::Unavailable(
                "Signals repeated an event cursor.".into(),
            ));
        }
    }
    let expected = page
        .items
        .last()
        .map(|e| crate::intelligence::coordination::id(e, "event_id"))
        .transpose()?
        .or(after);
    if cursor != expected {
        return Err(AppError::Unavailable(
            "Signals returned an inconsistent cursor.".into(),
        ));
    }
    bound_scope(state, context, binding).await?;
    Ok(SignalPage {
        events: page.items,
        next_cursor: cursor,
    })
}

async fn released_binding(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    work: Uuid,
) -> AppResult<Value> {
    let scope = scope(state, context.actor_id, work, "read").await?;
    if scope.org != context.organization_id {
        return Err(AppError::Forbidden);
    }
    context_live(state, context).await?;
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2")
            .bind(work)
            .bind(scope.org)
            .fetch_one(&state.pool)
            .await?;
    let inputs = authorize(state, &scope, &context.audience).await?;
    let clients = Clients::configured(scope.org)?;
    let current = summary(state, &scope, &clients).await?;
    let cp = checkpoint(&current)?;
    let (accepted, preview, release) =
        projection::released_merge_checkpoint(state, &scope, &clients, &cp, &inputs, &current)
            .await?
            .ok_or_else(|| {
                AppError::Conflict("Bind a Signals routine to the current verified release.".into())
            })?;
    let result = json!({"orgId":scope.org,"targetId":work,"targetVersion":version,
        "projectId":scope.project,"tenantId":scope.tenant,"backendProjectId":scope.backend_project,
        "runId":accepted["payload"]["run_id"],"branchRef":accepted["payload"]["branch_ref"],
        "acceptedValidationId":accepted["payload"]["validation_id"],
        "acceptedCommit":accepted["payload"]["commit_sha"],"validatedTreeSha":release["validated_tree_sha"],
        "previewId":preview["preview_id"],"artifactDigest":preview["artifact_digest"],
        "releaseKey":release["idempotency_key"],"artifactVersions":inputs["artifactVersions"],
        "policyRevision":context.policy_revision,"audience":context.audience});
    bound_scope(state, context, &result).await?;
    Ok(result)
}

async fn capture_trigger_binding(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    work: Uuid,
) -> AppResult<Value> {
    let mut binding = released_binding(state, context, work).await?;
    let mut cursor = None;
    // The owner has no tail endpoint. A bounded exhausted scan proves the original tail.
    for _ in 0..20 {
        let page = signal_event_page(state, context, &binding, cursor).await?;
        cursor = page.next_cursor;
        if page.events.len() < 200 {
            binding["startCursor"] = json!(cursor);
            return Ok(binding);
        }
    }
    Err(AppError::Unavailable(
        "Signals history exceeds the bounded trigger capture. Reconcile its cursor first.".into(),
    ))
}

/// None means a known ineligible/resolved finding; unknown owner receipts stay queued.
pub(crate) async fn signal_event_ref(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    binding: &Value,
    event: &Value,
) -> AppResult<Option<Value>> {
    if !signal_event_matches(event, binding)? {
        return Ok(None);
    }
    let scope = bound_scope(state, context, binding).await?;
    let clients = Clients::configured(scope.org)?;
    let id = event["payload"]["finding_id"]
        .as_str()
        .ok_or(AppError::Forbidden)?;
    let mut finding = owner_get(&clients, &scope, &["v1", "findings", id], None).await?;
    if !scoped(&finding, &scope)
        || finding["id"] != id
        || finding["run_id"] != binding["runId"]
        || finding["brief_id"]
            .as_str()
            .is_some_and(|brief| !brief.is_empty() && brief != scope.id.to_string())
    {
        return Err(AppError::Unavailable(
            "Signals finding belongs to another event scope.".into(),
        ));
    }
    let resolutions = owner_get(
        &clients,
        &scope,
        &["v1", "findings", id, "resolutions"],
        None,
    )
    .await?;
    let items = resolutions["items"]
        .as_array()
        .filter(|items| items.len() <= 100)
        .ok_or_else(|| AppError::Unavailable("Signals resolution receipt is invalid.".into()))?;
    if items
        .iter()
        .any(|r| r["finding_id"] != id || !scoped_resolution(r, &scope))
    {
        return Err(AppError::Unavailable(
            "Signals resolution belongs to another finding.".into(),
        ));
    }
    bound_scope(state, context, binding).await?;
    if !items.is_empty()
        || finding["source_ref"]
            != format!(
                "foundry:{}:checkpoint:{}",
                scope.id,
                binding["acceptedValidationId"]
                    .as_str()
                    .ok_or(AppError::Forbidden)?
            )
    {
        return Ok(None);
    }
    let mut current = released_binding(state, context, scope.id).await?;
    current["startCursor"] = binding["startCursor"].clone();
    if current != *binding {
        return Err(AppError::Conflict(
            "The approved release evidence changed.".into(),
        ));
    }
    finding["status"] = json!("open");
    finding["artifactVersions"] = binding["artifactVersions"].clone();
    let run = binding["runId"].as_str().ok_or(AppError::Forbidden)?;
    let validation = binding["acceptedValidationId"]
        .as_str()
        .ok_or(AppError::Forbidden)?;
    let mut reference = repair_ref(&finding, &scope, run, validation)?;
    reference["providerEventId"] = event["event_id"].clone();
    reference["eventHash"] = json!(crate::intelligence::coordination::digest(event)?);
    reference["findingId"] = reference["id"].take();
    reference
        .as_object_mut()
        .ok_or(AppError::Forbidden)?
        .remove("id");
    // The private receipt has a closed camelCase authority schema, not provider prose.
    Ok(Some(
        json!({"providerEventId":reference["providerEventId"],"eventHash":reference["eventHash"],
        "findingId":reference["findingId"],"tenantId":scope.tenant,"backendProjectId":scope.backend_project,
        "threadId":scope.id,"runId":run,"validationId":validation,"sourceRef":reference["source_ref"],
        "artifactVersions":reference["artifactVersions"],"acceptedCommit":binding["acceptedCommit"],
        "artifactDigest":binding["artifactDigest"],"releaseOperationId":binding["releaseKey"]}),
    ))
}
fn scoped_resolution(item: &Value, scope: &Scope) -> bool {
    item["tenant_id"] == scope.tenant
        && item["project_id"] == scope.backend_project
        && item["thread_id"] == scope.id.to_string()
}

/// No authorization locks are retained while the owning tail/release is read.
pub(crate) async fn signal_trigger_binding(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    work: Uuid,
) -> AppResult<Value> {
    tokio::time::timeout(
        Duration::from_secs(8),
        capture_trigger_binding(state, context, work),
    )
    .await
    .map_err(|_| {
        AppError::Unavailable("Signals trigger capture reached its bounded deadline.".into())
    })?
}
