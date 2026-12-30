//! Product vocabulary (ADR 0012): the project's own names for its concepts. Terms are
//! OKF knowledge files (`type: term`); this module owns what surrounds them: code
//! inventories that anchor terms, learning through project-mode dreaming, undo, and
//! the Studio and agent surfaces that read them.
mod code_runs;
pub mod dreaming;
pub mod evidence;
pub mod feed;
pub mod inventory;
pub mod record;
mod review;
mod run_snapshot;
pub mod seed;
pub mod settings;
mod shared;
pub mod status;
pub mod term_refs;
pub mod terminology;
pub mod terms;
#[cfg(test)]
mod tests;
pub mod verify;

use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

/// How often Studio checks project repositories for a new commit to scan.
const WATCH_SECONDS: u64 = 300;
/// Delay before the first background watch pass so pod startup and rolling deploys
/// prioritize live requests before running repository scans.
const WATCH_STARTUP_DELAY_SECONDS: u64 = 30;

/// Background loop: when a project's code moves, scan the new commit, and read what is new
/// in each project's shared record. Each scan is keyed by commit and each record item by its
/// source and digest, so concurrent replicas at worst repeat idempotent work.
pub async fn watch(state: AppState) {
    tokio::time::sleep(std::time::Duration::from_secs(WATCH_STARTUP_DELAY_SECONDS)).await;
    loop {
        // Boxed: the sweep loads the knowledge graph, a large future for a worker's stack.
        if let Err(error) = Box::pin(record::sweep_all(&state)).await {
            tracing::warn!(%error, "Vocabulary record sweep pending");
        }
        match inventory::watched_projects(&state).await {
            Ok(projects) => {
                for (org, project) in projects {
                    if let Err(error) =
                        rescan_and_learn(&state, org, project, inventory::ScanMode::Watch).await
                    {
                        tracing::warn!(%project, %error, "Vocabulary inventory scan pending");
                    }
                }
            }
            Err(error) => tracing::warn!(%error, "Vocabulary inventory watch pending"),
        }
        tokio::time::sleep(std::time::Duration::from_secs(WATCH_SECONDS)).await;
    }
}

/// Scans the project's code and, when a commit is new, records what changed as evidence
/// for the project's next run over its commits. After a first scan the project is due at once:
/// its vocabulary bootstraps.
pub async fn rescan_and_learn(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    mode: inventory::ScanMode,
) -> AppResult<Vec<inventory::Scanned>> {
    let scanned = inventory::scan_project(state, org, project, mode).await?;
    for change in scanned.iter().filter(|s| s.changed) {
        let previous = inventory::previous(state, project, &change.repo, &change.commit).await?;
        let current = match change.inventory.clone() {
            Some(inv) => inv,
            None => match inventory::latest(state, project)
                .await?
                .into_iter()
                .find(|i| i.repo == change.repo)
            {
                Some(inv) => inv,
                None => continue,
            },
        };
        let first = previous.is_none();
        if first {
            // First connection: learn the vocabulary area by area, plus any glossary the
            // operator approved as a research source for this project (ontology as code).
            seed::bootstrap_arc(
                state,
                org,
                project,
                std::sync::Arc::clone(&current.inventory),
            )
            .await?;
            seed::research_glossaries(state, org, project).await?;
            let mut tx = state.pool.begin().await?;
            evidence::requeue_held(&mut tx, project).await?;
            tx.commit().await?;
            settings::due_now(state, org, project, "bootstrap").await?;
        } else {
            let current_for_delta = std::sync::Arc::clone(&current);
            let previous_for_delta = previous.clone();
            let excerpt = tokio::task::spawn_blocking(move || {
                inventory_delta(
                    &current_for_delta.inventory,
                    previous_for_delta.as_deref().map(|p| &*p.inventory),
                )
            })
            .await
            .map_err(anyhow::Error::from)?;
            evidence::record(
                state,
                org,
                project,
                evidence::Source::Inventory,
                &format!("inventory:{}@{}", change.repo, change.commit),
                None,
                &excerpt,
            )
            .await?;
        }
    }
    Ok(scanned)
}

/// What changed between two inventories, as evidence text: new identifier phrases and
/// anchors, and anchors that disappeared. The first inventory lists its most frequent.
fn inventory_delta(
    current: &system_product_inventory::Inventory,
    previous: Option<&system_product_inventory::Inventory>,
) -> String {
    let mut identifiers: Vec<(&String, &u32)> = current
        .identifiers
        .iter()
        .filter(|(p, _)| previous.is_none_or(|old| !old.identifiers.contains_key(*p)))
        .collect();
    identifiers.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    let added: Vec<String> = current
        .anchors
        .iter()
        .filter(|a| previous.is_none_or(|old| !old.anchors.contains(a)))
        .filter(|a| {
            !matches!(
                a,
                system_product_inventory::Anchor::Code { symbol: None, .. }
                    | system_product_inventory::Anchor::Doc { heading: None, .. }
            )
        })
        .take(80)
        .map(ToString::to_string)
        .collect();
    let removed: Vec<String> = previous
        .map(|old| {
            old.anchors
                .iter()
                .filter(|a| !current.anchors.contains(a))
                .take(40)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    format!(
        "Code {} in {} at {}.\nIdentifiers: {}\nNew anchors: {}\nRemoved anchors: {}",
        if previous.is_some() {
            "changed"
        } else {
            "first scanned"
        },
        current.repo,
        current.commit,
        identifiers
            .iter()
            .take(60)
            .map(|(p, _)| p.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        added.join(", "),
        removed.join(", "),
    )
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/projects/{project}/vocabulary", get(status))
        .route(
            "/api/v1/projects/{project}/vocabulary/settings",
            axum::routing::patch(update_settings),
        )
        .route(
            "/api/v1/projects/{project}/vocabulary/changes",
            get(changes),
        )
        .route(
            "/api/v1/projects/{project}/vocabulary/changes/{change}/undo",
            post(undo),
        )
        .route(
            "/api/v1/projects/{project}/vocabulary/terms/{term}/not-a-term",
            post(not_a_term),
        )
        .route(
            "/api/v1/projects/{project}/vocabulary/terms/{term}/correct",
            post(correct),
        )
        .route(
            "/api/v1/projects/{project}/vocabulary/inventory",
            get(inventories).post(rescan),
        )
        .route(
            "/api/v1/projects/{project}/vocabulary/terms/{term}/anchors",
            get(anchors),
        )
}

/// The project's organization, after checking the person may take `action` on it.
pub(crate) async fn project_org(
    state: &AppState,
    actor: Uuid,
    project: Uuid,
    action: &str,
) -> AppResult<Uuid> {
    let org: Uuid =
        sqlx::query_scalar("SELECT org_id FROM resources WHERE id=$1 AND kind='project'")
            .bind(project)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::NotFound)?;
    state.authz.check(actor, org, project, action).await?;
    Ok(org)
}

async fn inventories(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
) -> AppResult<Json<Value>> {
    project_org(&state, user.user_id, project, "read").await?;
    Ok(Json(
        json!({"inventories": inventory::receipts(&state, project).await?}),
    ))
}

/// Scans the project's code now, rather than waiting for the next change check.
async fn rescan(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
) -> AppResult<Json<Value>> {
    let org = project_org(&state, user.user_id, project, "edit").await?;
    let scanned = rescan_and_learn(&state, org, project, inventory::ScanMode::Manual).await?;
    Ok(Json(json!({
        "scanned": scanned.iter().map(|s| json!({"repo":s.repo,"commit":s.commit,"changed":s.changed,"anchors":s.anchors,"incomplete":s.incomplete})).collect::<Vec<_>>(),
    })))
}

/// Whether each code anchor a term names exists in the newest inventories.
async fn anchors(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((project, term)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    project_org(&state, user.user_id, project, "read").await?;
    let written = term_anchors(&state, user.user_id, project, term).await?;
    let inventories = inventory::latest(&state, project).await?;
    Ok(Json(json!({
        "anchors": inventory::resolve(&inventories, &written),
        "inventories": inventories.iter().map(|i| json!({"repo":i.repo,"commit":i.commit,"incomplete":i.incomplete})).collect::<Vec<_>>(),
    })))
}

/// The anchors a term names at the current revision, as its reader may see it.
async fn term_anchors(
    state: &AppState,
    actor: Uuid,
    project: Uuid,
    term: Uuid,
) -> AppResult<Vec<String>> {
    let graph = crate::knowledge_files::current_graph(state, actor, project).await?;
    let node = graph.nodes.get(&term).ok_or(AppError::NotFound)?;
    Ok(node
        .concept
        .as_ref()
        .and_then(|c| c.term.as_ref())
        .map(|t| t.represents.clone())
        .unwrap_or_default())
}

async fn status(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
) -> AppResult<Json<Value>> {
    project_org(&state, user.user_id, project, "read").await?;
    Ok(Json(dreaming::status(&state, project).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SettingsInput {
    paused: Option<bool>,
    capture: Option<bool>,
}

/// The operator pause and capture switch belong to people who manage the project.
async fn update_settings(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
    Json(input): Json<SettingsInput>,
) -> AppResult<Json<Value>> {
    let org = project_org(&state, user.user_id, project, "approve").await?;
    Ok(Json(
        settings::update(
            &state,
            org,
            project,
            user.user_id,
            input.paused,
            input.capture,
        )
        .await?,
    ))
}

/// The "Vocabulary changed" feed: newest first, with who or what made each change.
async fn changes(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<Value>> {
    project_org(&state, user.user_id, project, "read").await?;
    let limit: i64 = query
        .get("limit")
        .and_then(|l| l.parse().ok())
        .unwrap_or(50)
        .clamp(1, 200);
    let can_edit = state
        .authz
        .check(
            user.user_id,
            project_org(&state, user.user_id, project, "read").await?,
            project,
            "edit",
        )
        .await
        .is_ok();
    Ok(Json(json!({
        "canEdit": can_edit,
        "changes": feed::read(&state, project, limit).await?,
    })))
}

async fn undo(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((project, change)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let org = project_org(&state, user.user_id, project, "edit").await?;
    Ok(Json(
        terms::undo(&state, org, project, user.user_id, change).await?,
    ))
}

async fn not_a_term(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((project, term)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let org = project_org(&state, user.user_id, project, "edit").await?;
    Ok(Json(
        terms::not_a_term(&state, org, project, user.user_id, term).await?,
    ))
}

/// A person's correction from Studio: human-made, applied immediately.
async fn correct(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((project, term)): Path<(Uuid, Uuid)>,
    Json(draft): Json<terms::Draft>,
) -> AppResult<Json<Value>> {
    let org = project_org(&state, user.user_id, project, "edit").await?;
    let source = format!("studio:{}", user.user_id);
    let operation = format!(
        "vocabulary-correct:{}:{}",
        term,
        crate::evidence_support::digest(&serde_json::to_string(&draft).unwrap_or_default())
    );
    Ok(Json(
        terms::correct(
            &state,
            org,
            project,
            user.user_id,
            Some(term),
            &draft,
            &source,
            &operation,
        )
        .await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Correction {
    operation_id: String,
    /// The term being corrected; omit to name a new concept.
    term_id: Option<Uuid>,
    #[serde(flatten)]
    draft: terms::Draft,
}

/// Agent capabilities: Chief's in-turn correction, the run's two tools, and status.
pub async fn execute(
    state: &AppState,
    ctx: &crate::intelligence::ExecutionContext,
    capability: &str,
    args: Value,
) -> AppResult<Value> {
    match capability {
        "vocabulary.dream_snapshot" => dreaming::snapshot(state, ctx, &args).await,
        "vocabulary.dream_propose" => dreaming::propose(state, ctx, &args).await,
        "vocabulary.status" => {
            let project = ctx.project_id.ok_or(AppError::Forbidden)?;
            project_org(state, ctx.actor_id, project, "read").await?;
            let graph = match crate::knowledge_files::head(state, project).await? {
                Some(_) => {
                    Some(crate::knowledge_files::current_graph(state, ctx.actor_id, project).await?)
                }
                None => None,
            };
            status::read(state, project, graph.as_deref()).await
        }
        "vocabulary.correct" => correct_from_conversation(state, ctx, args).await,
        _ => Err(AppError::Invalid("Unknown vocabulary capability.".into())),
    }
}

/// A correction Chief records for the person it is talking to. It is human-made only
/// when the person's newest typed message supports it: every name it introduces appears
/// there and any new definition is supported by it. Otherwise the message (already
/// captured as evidence) is learned from by the next run instead.
async fn correct_from_conversation(
    state: &AppState,
    ctx: &crate::intelligence::ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    let input: Correction = serde_json::from_value(args)
        .map_err(|error| AppError::Invalid(format!("Provide operationId, the termId (an ID) of the term to correct or none for a new concept, preferred, definition (may be empty for an existing term) and optional aliases and avoid: {error}.")))?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    let (Some(conversation), Some(project)) = (ctx.conversation_id, ctx.project_id) else {
        return Err(AppError::Forbidden);
    };
    let org = project_org(state, ctx.actor_id, project, "edit").await?;
    let mut tx = state.pool.begin().await?;
    let message = crate::intelligence::memory::newest_human_message(
        &mut tx,
        ctx.organization_id,
        ctx.actor_id,
        conversation,
    )
    .await?;
    tx.commit().await?;
    let Some((operation, text)) = message else {
        // No message the person typed themselves (an ask their agent relayed is evidence
        // only): queue it for learning, which never writes an instruction or a relation.
        settings::due_now(state, org, project, "code").await?;
        return Ok(json!({"applied":false,"queued":true,
            "detail":"This conversation has no message the person typed themselves, so the correction was not applied as theirs. Their words are evidence; the next vocabulary run learns names from them. An instruction or relation needs the person's own message in Studio or a chat app, or Correct on the term."}));
    };
    let trusted = crate::evidence_support::trusted_text(&text);
    let graph = crate::knowledge_files::system_graph(state, project).await?;
    // Only a current (accepted or proposed) term can be corrected; a retired or
    // superseded one is history, so naming it again is a new term.
    let current_term = input.term_id.filter(|id| {
        graph
            .nodes
            .get(id)
            .and_then(|n| n.concept.as_ref())
            .is_some_and(|c| {
                c.term.is_some()
                    && matches!(
                        c.status,
                        Some(
                            crate::knowledge_files::okf::Status::Accepted
                                | crate::knowledge_files::okf::Status::Proposed
                        )
                    )
            })
    });
    if input.term_id.is_some() && current_term.is_none() {
        return Err(AppError::Conflict(
            "That term is retired or superseded; omit termId to name the concept as a new term."
                .into(),
        ));
    }
    let previous = current_term
        .and_then(|id| graph.nodes.get(&id))
        .and_then(|n| n.concept.as_ref())
        .and_then(|c| c.term.clone());
    let mut draft = input.draft.clone();
    if draft.definition.trim().is_empty()
        && let Some(previous) = &previous
    {
        draft.definition = previous.definition.clone();
    }
    // Only names the person's message introduces need its support; kept names do not.
    let fresh: Vec<String> = draft
        .names()
        .into_iter()
        .filter(|n| {
            previous.as_ref().is_none_or(|p| {
                !p.names()
                    .chain(p.avoid.iter().map(|a| a.name.as_str()))
                    .any(|m| verify::phrase_in(m, n))
            })
        })
        .collect();
    let named = fresh.iter().all(|n| verify::phrase_in(&trusted, n));
    let defined = previous
        .as_ref()
        .is_some_and(|p| p.definition == draft.definition)
        || crate::evidence_support::support(
            &draft.definition,
            &format!("{trusted}\n{}", draft.names().join(" ")),
        ) >= crate::evidence_support::SUPPORTED;
    // An instruction or a relation is the person's only when their latest message states
    // it too: the instruction in their words, and the other term of each new relation by name.
    let instructed = attested_instruction(&draft, previous.as_ref(), &trusted);
    let related = attested_relations(state, &graph, &draft, previous.as_ref(), &trusted).await?;
    if !(named && defined && instructed && related) {
        settings::due_now(state, org, project, "code").await?;
        return Ok(json!({"applied":false,"queued":true,
            "detail":"The person's latest message does not state every name, the definition, the instruction and each related term in this correction, so it was not applied as theirs. Their message is evidence; the next vocabulary run learns from it. Use their words, or ask them to confirm."}));
    }
    // A brand-new term named only where not every reader of the project can read it, a person's
    // own private session or a closed thread, waits for shared corroboration, as learning does
    // (ADR 0012): a private nickname never becomes team vocabulary because one person used it.
    // Corrections to existing terms are theirs.
    if input.term_id.is_none() && closed_conversation(state, project, conversation).await? {
        let names: Vec<String> = std::iter::once(draft.preferred.clone())
            .chain(draft.aliases.clone())
            .collect();
        if !corroborated(state, project, &graph, &names).await? {
            settings::due_now(state, org, project, "code").await?;
            return Ok(json!({"applied":false,"held":true,
                "detail":"This name is new and only this conversation, which not everyone in the project can read, uses it, so it waits until the project's shared material (code, docs or a thread everyone can read) uses it too. Nothing was published; tell the person it will be added once the team uses the name."}));
        }
    }
    let source = format!("message:{conversation}/{operation}");
    let mut result = terms::correct(
        state,
        org,
        project,
        ctx.actor_id,
        input.term_id,
        &draft,
        &source,
        &format!("vocabulary-correct:{}", input.operation_id),
    )
    .await?;
    result["applied"] = json!(true);
    Ok(result)
}

/// A new or changed instruction must be supported by the person's own latest message.
fn attested_instruction(
    draft: &terms::Draft,
    previous: Option<&crate::knowledge_files::okf::TermSpec>,
    trusted: &str,
) -> bool {
    let Some(instruction) = draft
        .instruction
        .as_deref()
        .map(str::trim)
        .filter(|i| !i.is_empty())
    else {
        return true;
    };
    previous.and_then(|p| p.instruction.as_deref()) == Some(instruction)
        || crate::evidence_support::support(instruction, trusted)
            >= crate::evidence_support::SUPPORTED
}

/// Each relation the correction adds must name, in the person's latest message, a term it
/// points at by one of that term's names.
async fn attested_relations(
    state: &AppState,
    graph: &crate::knowledge_files::graph::Graph,
    draft: &terms::Draft,
    previous: Option<&crate::knowledge_files::okf::TermSpec>,
    trusted: &str,
) -> AppResult<bool> {
    for relation in draft.relations.as_deref().unwrap_or_default() {
        if previous.is_some_and(|p| p.relations.contains(relation)) {
            continue;
        }
        let names: Vec<String> = match relation.project {
            None => graph
                .vocabulary()
                .entries
                .get(&relation.term)
                .map(|e| e.spec.names().map(str::to_owned).collect())
                .unwrap_or_default(),
            Some(other) => crate::knowledge_files::system_graph(state, other)
                .await?
                .vocabulary()
                .entries
                .get(&relation.term)
                .map(|e| e.spec.names().map(str::to_owned).collect())
                .unwrap_or_default(),
        };
        if !names.iter().any(|n| verify::phrase_in(trusted, n)) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether not every reader of the project can read a conversation: someone's own private Chief
/// session, or one on a [closed](shared::closed) thread.
async fn closed_conversation(
    state: &AppState,
    project: Uuid,
    conversation: Uuid,
) -> AppResult<bool> {
    let (thread, private): (Option<Uuid>, bool) = sqlx::query_as(
        "SELECT c.thread_id,r.private FROM agent_conversations c JOIN resources r ON r.id=c.id WHERE c.id=$1",
    )
    .bind(conversation)
    .fetch_optional(&state.pool)
    .await?
    .unwrap_or_default();
    Ok(match thread {
        Some(thread) => shared::closed(&state.pool, project)
            .await?
            .contains(&thread),
        None => private,
    })
}

/// Whether the project's shared material uses one of the names: its code, its
/// published non-term knowledge, or a shared message.
async fn corroborated(
    state: &AppState,
    project: Uuid,
    graph: &crate::knowledge_files::graph::Graph,
    names: &[String],
) -> AppResult<bool> {
    let inventories = inventory::latest(state, project).await?;
    if names.iter().any(|n| inventories.iter().any(|i| i.names(n))) {
        return Ok(true);
    }
    let closed = shared::closed(&state.pool, project).await?;
    let documents = graph.nodes.values().filter(|n| {
        !closed.contains(&n.id)
            && !n
                .concept
                .as_ref()
                .is_some_and(|c| crate::knowledge_files::okf::is_term(&c.kind))
    });
    for node in documents {
        if names.iter().any(|n| verify::phrase_in(&node.content, n)) {
            return Ok(true);
        }
    }
    shared::withdraw(&state.pool, project, &closed).await?;
    let messages: Vec<String> = sqlx::query_scalar("SELECT excerpt FROM vocabulary_evidence WHERE project_id=$1 AND NOT private AND excerpt IS NOT NULL ORDER BY captured_at DESC LIMIT 500")
        .bind(project).fetch_all(&state.pool).await?;
    Ok(messages
        .iter()
        .any(|text| names.iter().any(|n| verify::phrase_in(text, n))))
}

#[cfg(test)]
mod instruction_tests {
    use super::*;

    #[test]
    fn chief_records_an_instruction_only_when_the_persons_message_states_it() {
        let draft = |instruction: Option<&str>| terms::Draft {
            preferred: "Delivery sandbox".into(),
            instruction: instruction.map(str::to_owned),
            ..terms::Draft::default()
        };
        let said = "When you write about a Delivery sandbox, always name the thread it serves.";
        assert!(attested_instruction(&draft(None), None, said));
        assert!(attested_instruction(
            &draft(Some("Always name the thread a delivery sandbox serves.")),
            None,
            said
        ));
        assert!(!attested_instruction(
            &draft(Some(
                "Never mention the size or the runtime of a sandbox in release notes."
            )),
            None,
            said
        ));
    }
}
