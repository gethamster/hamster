//! Actor-private memory (ADR 0011). Facts are versioned OKF files owned by one person in
//! one organization; PostgreSQL holds heads, receipts, deletion controls, evidence and
//! dreaming jobs. Explicit commands are deterministic and never need model inference.
pub(crate) mod document;
pub mod dreaming;
pub(crate) mod evidence;
mod lessons;
mod run_snapshot;
pub mod store;
#[cfg(test)]
mod tests;

use super::{ExecutionContext, knowledge as records};
use crate::{
    AppState,
    agent_access::Grant,
    error::{AppError, AppResult},
    knowledge_files::Storage,
};
use chrono::{NaiveDate, Utc};
use document::{Attestation, Fact, Meta, Origin};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Postgres, Row, Transaction};
use store::{Change, Scope};
use uuid::Uuid;

/// Characters of fact bodies one recall may return.
pub const RECALL_BUDGET: usize = 12_000;

/// Who is acting and how System established it. Never derived from model input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Channel {
    /// Studio browser session or native call outside a conversation.
    Browser,
    /// Native conversation; explicit writes need a verified human message.
    Conversation(Uuid),
    /// The person's MCP client under their live grant.
    Client,
}

pub(crate) struct Caller<'a> {
    pub ctx: &'a ExecutionContext,
    pub channel: Channel,
    /// The conversation is the owner's own Chief session (`own_session`).
    pub own_session: bool,
}

impl Caller<'_> {
    pub fn scope(&self) -> Scope {
        Scope {
            org: self.ctx.organization_id,
            owner: self.ctx.actor_id,
        }
    }
    /// Private memory is only ever read or written for a destination of its owner alone.
    fn private(&self) -> bool {
        self.own_session || self.ctx.audience == [self.ctx.actor_id]
    }
}

/// A Chief session a person started for themselves, from the Chief panel or their own MCP
/// client, in one of their projects. Its agent works for them alone, so their private
/// memory (which spans every project in the organization) applies there even though the
/// session can write project files. A dreaming run's own conversation is the owner's too
/// (`dreaming::confine` limits it to the run's two tools). Thread work and Studio's other
/// isolated conversations are never a person's own session.
pub(crate) async fn own_session(
    state: &AppState,
    ctx: &ExecutionContext,
    conversation: Uuid,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_conversations c JOIN resources r ON r.id=c.id WHERE c.id=$1 AND c.org_id=$2 AND c.creator_id=$3 AND c.thread_id IS NULL AND c.project_id IS NOT NULL AND (NOT c.isolated OR c.creation_operation LIKE 'memory-dream:%') AND c.application_id='system-agent' AND r.private)")
        .bind(conversation).bind(ctx.organization_id).bind(ctx.actor_id)
        .fetch_one(&state.pool).await?)
}

pub async fn execute(
    state: &AppState,
    ctx: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    let channel = match ctx.conversation_id {
        Some(conversation) => Channel::Conversation(conversation),
        None if ctx.external_grant_id.is_none() => Channel::Browser,
        None => return Err(AppError::Forbidden),
    };
    let storage = Storage::configured()?;
    let own_session = match channel {
        Channel::Conversation(conversation) => own_session(state, ctx, conversation).await?,
        _ => false,
    };
    let caller = Caller {
        ctx,
        channel,
        own_session,
    };
    execute_with(state, &caller, operation, args, &storage).await
}

/// System MCP: the person's own client, under their current grant.
pub(crate) async fn execute_client(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    if matches!(operation, "memory.dream_snapshot" | "memory.dream_propose") {
        return Err(AppError::Forbidden);
    }
    let ctx = super::browser_context(state, grant.actor_id, grant.org_id, None).await?;
    let storage = Storage::configured()?;
    let caller = Caller {
        ctx: &ctx,
        channel: Channel::Client,
        own_session: false,
    };
    execute_with(state, &caller, operation, args.clone(), &storage).await
}

pub(crate) async fn execute_with(
    state: &AppState,
    caller: &Caller<'_>,
    operation: &str,
    args: Value,
    storage: &Storage,
) -> AppResult<Value> {
    match operation {
        "memory.recall" | "memory.search" => recall(state, caller, operation, &args, storage).await,
        "memory.remember" => remember(state, caller, args, storage).await,
        "memory.forget" => forget(state, caller, args, storage).await,
        "memory.dreaming" => dreaming::control(state, caller, &args).await,
        "memory.dream_snapshot" => dreaming::snapshot(state, caller, &args, storage).await,
        "memory.dream_propose" => dreaming::propose(state, caller, &args, storage).await,
        "memory.lesson_share" => lessons::share(state, caller, &args, storage).await,
        _ => Err(AppError::Invalid("Unsupported memory operation.".into())),
    }
}

/// Current membership and policy revision, rechecked inside the operation's transaction.
pub(crate) async fn admit(
    tx: &mut Transaction<'_, Postgres>,
    caller: &Caller<'_>,
) -> AppResult<()> {
    let revision: Option<i64> = sqlx::query_scalar("SELECT o.auth_revision FROM organizations o JOIN memberships m ON m.org_id=o.id JOIN users u ON u.id=m.user_id WHERE o.id=$1 AND m.user_id=$2 AND m.active AND u.active AND authz_member_valid(o.id,u.id) FOR SHARE OF m")
        .bind(caller.ctx.organization_id).bind(caller.ctx.actor_id).fetch_optional(&mut **tx).await?;
    match revision {
        // The member is gone or no longer valid: no retry can help.
        None => Err(AppError::Forbidden),
        // Only the access rules moved since the context was built: a read retries under
        // the current rules (`RETRIED_READS`), and anything else reports it as a conflict.
        Some(revision) if revision != caller.ctx.policy_revision => Err(AppError::Conflict(
            crate::intelligence::knowledge::ACCESS_RULES_CHANGED.into(),
        )),
        Some(_) => Ok(()),
    }
}

fn scope_json(scope: Scope) -> Value {
    json!({"kind":"private","organizationId":scope.org,"ownerId":scope.owner})
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecallArgs {
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    offset: Option<i64>,
}

async fn recall(
    state: &AppState,
    caller: &Caller<'_>,
    operation: &str,
    args: &Value,
    storage: &Storage,
) -> AppResult<Value> {
    let input: RecallArgs = serde_json::from_value(args.clone())
        .map_err(|_| AppError::Invalid("Provide query, limit and offset only.".into()))?;
    let query = input.query.unwrap_or_default();
    if query.len() > 2000 {
        return Err(AppError::Invalid("Query is too long.".into()));
    }
    if operation == "memory.search" && query.trim().is_empty() {
        return Err(AppError::Invalid("Provide a search query.".into()));
    }
    let limit = input.limit.unwrap_or(10);
    let offset = input.offset.unwrap_or(0);
    if !(1..=50).contains(&limit) || !(0..=10_000).contains(&offset) {
        return Err(AppError::Invalid(
            "Limit must be 1-50 and offset 0-10000.".into(),
        ));
    }
    let scope = caller.scope();
    if !caller.private() {
        // A shared audience never receives private facts, not even their count.
        return Ok(
            json!({"items":[],"scope":"actor_private","excluded":"shared_audience",
            "complete":false,"total":null,"retrieval":"lexical","characterBudget":RECALL_BUDGET}),
        );
    }
    let mut tx = state.pool.begin().await?;
    admit(&mut tx, caller).await?;
    let revision: Option<Uuid> = sqlx::query_scalar(
        "SELECT revision FROM memory_heads WHERE org_id=$1 AND owner_id=$2 FOR SHARE",
    )
    .bind(scope.org)
    .bind(scope.owner)
    .fetch_optional(&mut *tx)
    .await?
    .flatten();
    let filter =
        "org_id=$1 AND owner_id=$2 AND ($3='' OR search @@ websearch_to_tsquery('english',$3))";
    let total: i64 = sqlx::query_scalar(&format!(
        "SELECT count(*) FROM memory_fact_index WHERE {filter}"
    ))
    .bind(scope.org)
    .bind(scope.owner)
    .bind(&query)
    .fetch_one(&mut *tx)
    .await?;
    // Deterministic: protected first, then relevance, current before past-dated, newest, id.
    let rows = sqlx::query(&format!("SELECT fact_id,version,origin,protected,object_ref,valid_until FROM memory_fact_index WHERE {filter} ORDER BY protected DESC, CASE WHEN $3='' THEN 0 ELSE ts_rank(search,websearch_to_tsquery('english',$3)) END DESC, (valid_until IS NOT NULL AND valid_until<current_date) ASC, updated_at DESC, fact_id LIMIT $4 OFFSET $5"))
        .bind(scope.org).bind(scope.owner).bind(&query).bind(limit).bind(offset).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    let objects: Vec<Value> = rows.iter().map(|r| r.get("object_ref")).collect();
    let facts = store::read_many(storage, &objects).await?;
    let today = Utc::now().date_naive();
    let mut items = Vec::new();
    let mut remaining = RECALL_BUDGET;
    for fact in facts {
        let length = fact.body.chars().count() + fact.title.chars().count();
        if length > remaining {
            break;
        }
        remaining -= length;
        items.push(item(&fact, revision, today));
    }
    let returned = items.len() as i64;
    let next = offset + returned;
    Ok(json!({
        "items": items,
        "scope": "actor_private",
        "owner": scope_json(scope),
        "revision": revision,
        "retrieval": "lexical",
        "characterBudget": RECALL_BUDGET,
        "total": total,
        "offset": offset,
        "returned": returned,
        "complete": offset == 0 && returned == total,
        "nextOffset": (next < total).then_some(next),
    }))
}

fn item(fact: &Fact, revision: Option<Uuid>, today: NaiveDate) -> Value {
    json!({
        "factId": fact.meta.fact,
        "version": fact.meta.version,
        "revision": revision,
        "citation": format!("memory:{}@{}", fact.meta.fact, fact.meta.version),
        "title": fact.title,
        "body": fact.body,
        "origin": fact.meta.origin.as_str(),
        "protected": fact.meta.protected,
        "attestation": fact.meta.attestation,
        "validUntil": fact.meta.valid_until,
        "dated": fact.meta.valid_until.map(|d| if d < today { "past" } else { "current" }),
        "updatedAt": fact.meta.updated,
    })
}

fn explicit_origin() -> String {
    "explicit".into()
}

#[derive(Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RememberArgs {
    operation_id: String,
    body: String,
    #[serde(default, alias = "key")]
    title: Option<String>,
    /// `explicit` unless stated: a fact a person, or their own client, tells System. An
    /// explicit fact still needs the person behind it (a Studio session, their grant, or
    /// their own message), so the default grants nothing.
    #[serde(default = "explicit_origin")]
    origin: String,
    #[serde(default)]
    fact_id: Option<Uuid>,
    #[serde(default)]
    expected_version: Option<i64>,
    #[serde(default)]
    source_message_operation_id: Option<String>,
    #[serde(default)]
    source_id: Option<Uuid>,
    #[serde(default)]
    source_version: Option<i64>,
    #[serde(default)]
    valid_until: Option<NaiveDate>,
}

fn title_of(body: &str) -> String {
    let first = body.lines().next().unwrap_or(body).trim();
    let title: String = first.chars().take(80).collect();
    if title.is_empty() {
        "Remembered fact".into()
    } else {
        title
    }
}

/// An explicit fact told in conversation must come from the person: their newest message
/// in this conversation, typed by them (no forwarded provenance), must support it. Studio
/// finds that message itself, so the model needs no message identifier, and the fact may
/// restate the person's words rather than copy them exactly. Quoted or fenced text in the
/// message is pasted material and supports nothing. Returns the message's operation ID.
/// The person's newest message in this conversation that they typed themselves (human
/// source, no forwarded provenance, not a message from Slack that Try again sent once more): its
/// operation ID and text. Other turns stand behind nothing a person is said to have stated.
pub(crate) async fn newest_human_message(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    actor: Uuid,
    conversation: Uuid,
) -> AppResult<Option<(String, String)>> {
    Ok(sqlx::query_as("SELECT b.operation_id,b.request->>'text' FROM backend_operations b WHERE b.org_id=$1 AND b.resource_id=$2 AND b.actor_id=$3 AND b.action='agent_message' AND b.request->>'sourceKind'='human' AND b.state IN ('pending','dispatching','complete') AND COALESCE(b.request->'provenance','null'::jsonb)='null'::jsonb AND (jsonb_typeof(b.request->'chat') IS DISTINCT FROM 'object' OR b.request->'chat'->>'place'='hamster') AND NOT EXISTS(SELECT 1 FROM backend_operations newer WHERE newer.org_id=b.org_id AND newer.resource_id=b.resource_id AND newer.actor_id=b.actor_id AND newer.action='agent_message' AND newer.updated_at>b.updated_at)")
        .bind(org).bind(conversation).bind(actor).fetch_optional(&mut **tx).await?)
}

async fn verify_human_message(
    tx: &mut Transaction<'_, Postgres>,
    ctx: &ExecutionContext,
    conversation: Uuid,
    proof: Option<&str>,
    body: &str,
) -> AppResult<String> {
    let newest = newest_human_message(tx, ctx.organization_id, ctx.actor_id, conversation).await?;
    let Some((operation, text)) =
        newest.filter(|(operation, _)| proof.is_none_or(|p| p == operation))
    else {
        // No human message to stand behind it (a System or forwarded turn).
        return Err(AppError::Forbidden);
    };
    if document::support(body, &text) < document::SUPPORTED {
        return Err(AppError::Invalid(
            "An explicit memory from a conversation must state what the person said in their latest message. Restate it in their words, or ask them to confirm it first.".into(),
        ));
    }
    Ok(operation)
}

async fn remember(
    state: &AppState,
    caller: &Caller<'_>,
    args: Value,
    storage: &Storage,
) -> AppResult<Value> {
    let input: RememberArgs = serde_json::from_value(args.clone())
        .map_err(|_| AppError::Invalid("Invalid memory.remember arguments.".into()))?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    document::bounded(&input.body, document::MAX_BODY, "body")?;
    let title = input.title.clone().unwrap_or_else(|| title_of(&input.body));
    document::bounded(&title, document::MAX_TITLE, "title")?;
    let origin = match input.origin.as_str() {
        "explicit" => Origin::Explicit,
        "inferred" => Origin::Inferred,
        _ => return Err(AppError::Invalid("Invalid memory origin.".into())),
    };
    if !caller.private() {
        return Err(AppError::Forbidden);
    }
    let ctx = caller.ctx;
    let scope = caller.scope();
    let mut tx = state.pool.begin().await?;
    admit(&mut tx, caller).await?;
    // `message`: the person's message that established an explicit fact told in conversation.
    let (attestation, message) = match (origin, caller.channel) {
        (Origin::Explicit, Channel::Browser) => (Attestation::Browser, None),
        (Origin::Explicit, Channel::Client) => (Attestation::DelegatedClient, None),
        (Origin::Explicit, Channel::Conversation(conversation)) => {
            let proof = verify_human_message(
                &mut tx,
                ctx,
                conversation,
                input.source_message_operation_id.as_deref(),
                &input.body,
            )
            .await?;
            (Attestation::HumanMessage, Some(proof))
        }
        _ => (Attestation::AgentSource, None),
    };
    let mut evidence = Vec::new();
    if let Some(proof) = &message
        && let Channel::Conversation(conversation) = caller.channel
    {
        evidence.push(format!("message:{conversation}/{proof}"));
        // Bind to the same message's dreaming evidence, so forgetting this fact also
        // stops a dream from re-learning it from that message.
        let captured: Option<Uuid> = sqlx::query_scalar("SELECT id FROM memory_evidence WHERE org_id=$1 AND owner_id=$2 AND conversation_id=$3 AND source_operation_id=$4")
            .bind(scope.org).bind(scope.owner).bind(conversation).bind(proof).fetch_optional(&mut *tx).await?;
        evidence.extend(captured.map(|id| format!("evidence:{id}")));
    }
    match (input.source_id, input.source_version) {
        (Some(source), Some(version)) => {
            records::guard(state, &mut tx, ctx, source, "read", true).await?;
            if !records::valid_source(state, &mut tx, ctx, source).await? {
                return Err(AppError::Forbidden);
            }
            let actual: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
                .bind(source)
                .fetch_one(&mut *tx)
                .await?;
            if actual != version {
                return Err(AppError::Conflict("The memory source changed.".into()));
            }
            evidence.push(format!("resource:{source}@{version}"));
        }
        (None, None) if origin == Origin::Explicit => {}
        _ => {
            return Err(AppError::Invalid(
                "Inferred memories need a source identity and version.".into(),
            ));
        }
    }
    if let Some(replay) = records::receipt(&mut tx, ctx, "memory.remember", &args).await? {
        tx.commit().await?;
        return Ok(replay);
    }
    let head = store::lock(&mut tx, scope).await?;
    let now = Utc::now();
    let protected = origin == Origin::Explicit;
    let digest = document::digest(&input.body);
    let mut outcome = "created";
    let fact = if let Some(fact_id) = input.fact_id {
        let current = store::indexed(&mut tx, scope, fact_id)
            .await?
            .ok_or(AppError::NotFound)?;
        if input.expected_version != Some(current.version) {
            return Err(AppError::Conflict(
                "The fact changed. Read its current version first.".into(),
            ));
        }
        if current.protected && origin == Origin::Inferred {
            return Err(AppError::Conflict(
                "Inferred facts cannot replace explicit memories.".into(),
            ));
        }
        let mut fact = store::read(storage, &current.object).await?;
        fact.meta.version += 1;
        fact.meta.updated = now;
        fact.meta.origin = if protected {
            Origin::Explicit
        } else {
            fact.meta.origin
        };
        fact.meta.protected = fact.meta.protected || protected;
        fact.meta.attestation = attestation;
        fact.meta.evidence.extend(evidence);
        fact.meta.valid_until = input.valid_until.or(fact.meta.valid_until);
        fact.title = title;
        fact.body = input.body.clone();
        outcome = "updated";
        Some(fact)
    } else if let Some(same) = store::all(&mut tx, scope)
        .await?
        .into_iter()
        .find(|f| f.digest == digest)
    {
        let mut fact = store::read(storage, &same.object).await?;
        if protected && !fact.meta.protected {
            fact.meta.version += 1;
            fact.meta.updated = now;
            fact.meta.origin = Origin::Explicit;
            fact.meta.protected = true;
            fact.meta.attestation = attestation;
            fact.meta.evidence.extend(evidence);
            outcome = "confirmed";
            Some(fact)
        } else {
            // Already remembered: the receipt identifies the existing fact.
            let result = receipt(
                scope,
                &fact,
                head.revision,
                "unchanged",
                attestation,
                &input.operation_id,
            );
            records::finish(&mut tx, ctx, "memory.remember", &args, scope.org, &result).await?;
            tx.commit().await?;
            return Ok(result);
        }
    } else {
        if let Some(found) = store::suppressed(&mut tx, scope, &input.body, &evidence).await? {
            if origin != Origin::Explicit {
                return Err(AppError::Conflict(
                    "The person forgot this fact. Only they can deliberately remember it again."
                        .into(),
                ));
            }
            store::restore(&mut tx, scope, found.id, ctx.actor_id, &input.operation_id).await?;
            outcome = "restored";
        }
        Some(Fact {
            meta: Meta {
                schema: document::SCHEMA,
                fact: Uuid::new_v4(),
                version: 1,
                organization: scope.org,
                owner: scope.owner,
                origin,
                protected,
                attestation,
                evidence,
                supersedes: vec![],
                created: now,
                updated: now,
                valid_until: input.valid_until,
            },
            title,
            body: input.body.clone(),
        })
    };
    let fact = fact.ok_or_else(|| AppError::Internal(anyhow::anyhow!("no fact")))?;
    let publication = format!("remember:{}:{}", ctx.actor_id, input.operation_id);
    let fingerprint = store::fingerprint(&input)?;
    let revision = store::publish(
        &mut tx,
        storage,
        scope,
        ctx.actor_id,
        &head,
        &publication,
        &fingerprint,
        vec![Change::Put(fact.clone())],
    )
    .await?;
    let result = receipt(
        scope,
        &fact,
        Some(revision),
        outcome,
        attestation,
        &input.operation_id,
    );
    records::finish(&mut tx, ctx, "memory.remember", &args, scope.org, &result).await?;
    tx.commit().await?;
    Ok(result)
}

fn receipt(
    scope: Scope,
    fact: &Fact,
    revision: Option<Uuid>,
    outcome: &str,
    attestation: Attestation,
    operation: &str,
) -> Value {
    json!({
        "factId": fact.meta.fact,
        "version": fact.meta.version,
        "revision": revision,
        "citation": format!("memory:{}@{}", fact.meta.fact, fact.meta.version),
        "scope": scope_json(scope),
        "origin": fact.meta.origin.as_str(),
        "protected": fact.meta.protected,
        "attestation": attestation,
        "outcome": outcome,
        "committed": true,
        "operationId": operation,
    })
}

#[derive(Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ForgetArgs {
    operation_id: String,
    #[serde(alias = "id")]
    fact_id: Uuid,
    expected_version: i64,
}

async fn forget(
    state: &AppState,
    caller: &Caller<'_>,
    args: Value,
    storage: &Storage,
) -> AppResult<Value> {
    let input: ForgetArgs = serde_json::from_value(args.clone()).map_err(|_| {
        AppError::Invalid(
            "Forget an exact factId at its expectedVersion with an operationId.".into(),
        )
    })?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    if !caller.private() {
        return Err(AppError::Forbidden);
    }
    let ctx = caller.ctx;
    let scope = caller.scope();
    let mut tx = state.pool.begin().await?;
    admit(&mut tx, caller).await?;
    if let Some(replay) = records::receipt(&mut tx, ctx, "memory.forget", &args).await? {
        tx.commit().await?;
        return Ok(replay);
    }
    let head = store::lock(&mut tx, scope).await?;
    // Only the owner's own active fact resolves; another person's ID is indistinguishable.
    let current = store::indexed(&mut tx, scope, input.fact_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if current.version != input.expected_version {
        return Err(AppError::Conflict(
            "The fact changed. Read its current version first.".into(),
        ));
    }
    let fact = store::read(storage, &current.object).await?;
    let publication = format!("forget:{}:{}", ctx.actor_id, input.operation_id);
    let revision = store::publish(
        &mut tx,
        storage,
        scope,
        ctx.actor_id,
        &head,
        &publication,
        &store::fingerprint(&input)?,
        vec![Change::Remove(input.fact_id)],
    )
    .await?;
    let suppression = store::suppress(
        &mut tx,
        scope,
        ctx.actor_id,
        &input.operation_id,
        store::Suppression {
            fact: Some(input.fact_id),
            digest: Some(fact.digest()),
            words: document::word_hashes(scope.owner, &fact.body),
            evidence: fact.meta.evidence.clone(),
        },
    )
    .await?;
    // Earlier receipts keep replay identity but lose the forgotten content.
    sqlx::query("UPDATE commands SET request='{}'::jsonb,result=jsonb_build_object('factId',$3::uuid,'forgotten',true) WHERE org_id=$1 AND actor_id=$2 AND kind='memory.remember' AND result->>'factId'=$3::text")
        .bind(scope.org).bind(scope.owner).bind(input.fact_id).execute(&mut *tx).await?;
    evidence::forget_cited(&mut tx, scope, &fact.meta.evidence).await?;
    let result = json!({
        "factId": input.fact_id,
        "version": input.expected_version,
        "revision": revision,
        "scope": scope_json(scope),
        "suppressionId": suppression,
        "outcome": "forgotten",
        "committed": true,
        "operationId": input.operation_id,
        "retention": "Removed from recall, search, new context and automated re-learning. Earlier object versions and delivered transcripts are retained history, not erased.",
    });
    // The messages this fact came from stop counting as private vocabulary evidence too
    // (ADR 0012): a term resting only on them is retired by the next review.
    let mut messages: Vec<String> = fact
        .meta
        .evidence
        .iter()
        .filter(|r| r.starts_with("message:"))
        .cloned()
        .collect();
    let ids: Vec<Uuid> = fact
        .meta
        .evidence
        .iter()
        .filter_map(|r| r.strip_prefix("evidence:")?.parse().ok())
        .collect();
    if !ids.is_empty() {
        let sources: Vec<(Uuid, String)> = sqlx::query_as("SELECT conversation_id,source_operation_id FROM memory_evidence WHERE org_id=$1 AND owner_id=$2 AND id=ANY($3)")
            .bind(scope.org).bind(scope.owner).bind(&ids).fetch_all(&mut *tx).await?;
        messages.extend(sources.into_iter().map(|(c, o)| format!("message:{c}/{o}")));
    }
    records::finish(&mut tx, ctx, "memory.forget", &args, scope.org, &result).await?;
    tx.commit().await?;
    if !messages.is_empty()
        && let Err(error) =
            crate::vocabulary::evidence::withdraw(state, scope.owner, &messages).await
    {
        tracing::warn!(%error, "Withdrawing forgotten vocabulary evidence is pending");
    }
    Ok(result)
}
